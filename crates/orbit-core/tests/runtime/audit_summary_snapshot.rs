//! An audit summary is read from one snapshot: a row written while it is
//! being read is in every figure or in none.

use chrono::{Duration, Utc};
use orbit_core::app::audit::{
    AuditSummary, Command, Outcome, exec, record_audit_event, with_change_after_incident_scan,
};
use orbit_core::composition::core_for_service;
use orbit_store::contract::AuditEventInsertParams;
use orbit_types::telemetry::AuditEventStatus;

use super::audit_commit_report::test_runtime;

fn failure(execution_id: &str, duration_ms: i64) -> AuditEventInsertParams {
    AuditEventInsertParams {
        execution_id: execution_id.to_string(),
        command: "tool".to_string(),
        subcommand: Some("run-mcp".to_string()),
        tool_name: Some("fixture.tool".to_string()),
        target_type: None,
        target_id: None,
        role: "codex".to_string(),
        status: AuditEventStatus::Failure,
        exit_code: 1,
        duration_ms,
        working_directory: ".".to_string(),
        arguments_json: None,
        stdout_truncated: None,
        stderr_truncated: None,
        error_message: Some("I/O error: disk".to_string()),
        host: None,
        pid: 1,
        session_id: None,
        workspace_id: None,
        caller_machine_id: None,
        caller_machine_name: None,
        process_machine_id: None,
        process_machine_name: None,
        transport: None,
        effective_capabilities: Default::default(),
        origin_session_id: None,
        mcp_call_id: None,
        lease_id: None,
        task_id: None,
        job_run_id: None,
        activity_id: None,
        step_index: None,
    }
}

/// Every count of the window's events that the summary's figures carry.
fn event_counts(summary: &AuditSummary) -> [(&'static str, i64); 7] {
    [
        ("total", summary.total),
        (
            "incident scan",
            i64::try_from(summary.incidents.raw_failed_events).unwrap(),
        ),
        (
            "hourly buckets",
            summary.buckets.iter().map(|(_, count)| count).sum(),
        ),
        (
            "tools",
            summary
                .callable_failures_by_tool
                .rows
                .iter()
                .map(|row| row.calls.failed)
                .sum(),
        ),
        (
            "models",
            summary
                .callable_failures_by_model
                .rows
                .iter()
                .map(|row| row.calls.failed)
                .sum(),
        ),
        (
            "actors",
            summary
                .actor_split
                .rows
                .iter()
                .map(|actor| actor.total)
                .sum(),
        ),
        (
            "attribution",
            summary
                .attribution_split
                .rows
                .iter()
                .map(|row| i64::try_from(row.total).unwrap())
                .sum(),
        ),
    ]
}

fn a_failure_recorded_mid_summary_is_in_no_figure() {
    let (_root, runtime, _repo_root, _database) = test_runtime();
    record_audit_event(runtime.stored(), &failure("before", 1)).unwrap();
    let core = core_for_service(runtime.clone());
    let since = Utc::now() - Duration::hours(1);
    let summarize = || {
        let command = Command::Summary {
            since,
            incident_scan_limit: 100,
        };
        match exec(&core, command).unwrap() {
            Outcome::Summary(summary) => *summary,
            _ => panic!("audit summary answered with another command's outcome"),
        }
    };

    let writer = runtime.clone();
    let during = with_change_after_incident_scan(
        move || record_audit_event(writer.stored(), &failure("during", 500)).unwrap(),
        summarize,
    );

    assert!(!during.incidents.truncated);
    for (figure, count) in event_counts(&during) {
        assert_eq!(count, 1, "{figure}");
    }
    assert_eq!(during.duration_by_tool.rows[0].p95, 1);

    // The write did land: the next summary counts it everywhere.
    let after = summarize();
    for (figure, count) in event_counts(&after) {
        assert_eq!(count, 2, "{figure}");
    }
    assert_eq!(after.duration_by_tool.rows[0].p95, 500);
}

crate::scenario_table!(
    audit_summary_snapshot_scenarios,
    a_failure_recorded_mid_summary_is_in_no_figure
);
