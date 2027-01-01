//! A deferred infra requeue records the redacted authentication error.

use chrono::Utc;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::TaskReservationReleaseReason;
use orbit_types::task::{RecordedFinalRecovery, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    FailureActivityCheckpoint, JobRunState, TRANSIENT_INFRA_BLOCKED_EVENT,
    TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT, TRANSIENT_INFRA_REQUEUED_EVENT, TransientInfraBlock,
    TransientInfraRequeue, TransientInfrastructure,
};
use serde_json::json;

use super::task::{enter_isolated_child, test_runtime};
use crate::app::run::finalize_job_run_with_reservation_cleanup;
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::app::task::TaskAddParams;
use crate::app::task::params::TaskRecordUpdateParams;
use crate::app::task::records::TaskRecords;
use crate::app::task::transient_infra::PRESERVATION_FAULT;

const SECRET_PASSWORD: &str = "supersecretpassword";

const SECRET_TOKEN: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

#[test]
fn transient_infra_deferral_redacts_the_authentication_error() {
    if !enter_isolated_child(
        module_path!(),
        "transient_infra_deferral_redacts_the_authentication_error",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Infra blocked".into(),
            description: "The publication could not be authenticated.".into(),
            acceptance_criteria: vec!["The history note is redacted.".into()],
            ..Default::default()
        },
    )
    .expect("add task");
    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
        .expect("insert run");
    finalize_job_run_with_reservation_cleanup(
        &runtime,
        &run.run_id,
        JobRunState::Interrupted,
        Utc::now(),
        Some(1),
        TaskReservationReleaseReason::RunTerminal,
    )
    .expect("stop the run");
    let mut state = orbit_types::workflow::PipelineState::new(
        run.run_id.clone(),
        run.job_id.clone(),
        json!({}),
    );
    state.failure_activity_checkpoint = Some(FailureActivityCheckpoint {
        activity_name: "pr_failure_handoff".into(),
        failed_step_id: "git_push".into(),
        output: json!({
            "decision": "blocked_failure_pr",
            "pr_number": "17",
            "branch": "task/infra",
            "head_sha": "a".repeat(40),
            "task_spec_digest": "b".repeat(64),
        }),
    });
    runtime
        .stored()
        .stores()
        .jobs()
        .write_run_state(&run.run_id, &state)
        .expect("handoff receipt");
    RunLifecycle::apply_task_automation_update(
        &runtime.engine_host(),
        &task.id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            job_run_id: Some(run.run_id.clone()),
            ..Default::default()
        },
    )
    .expect("block the task");
    let blocked = TransientInfraBlock {
        schema_version: 1,
        run_id: run.run_id.clone(),
        failed_step_id: "git_push".into(),
        class: TransientInfrastructure::StoreLocked,
    };
    let legacy = TaskHistoryEntry::new(Utc::now(), "system", TRANSIENT_INFRA_BLOCKED_EVENT)
        .with_note(Some(serde_json::to_string(&blocked).expect("block note")));
    let foreign_retry =
        TaskHistoryEntry::new(Utc::now(), "operator", TRANSIENT_INFRA_REQUEUED_EVENT)
            .with_decision(Some(TaskDecision::TransientInfraRequeue(
                TransientInfraRequeue {
                    schema_version: 1,
                    run_id: run.run_id.clone(),
                    class: blocked.class,
                    pull_request: Some("17".into()),
                },
            )));
    let wrong_run = TransientInfraBlock {
        run_id: "another-run".into(),
        failed_step_id: "other".into(),
        ..blocked.clone()
    };
    let unsupported = TransientInfraBlock {
        schema_version: 2,
        failed_step_id: "unsupported".into(),
        ..blocked.clone()
    };
    runtime
        .stored()
        .stores()
        .task_records()
        .update(
            &task.id,
            TaskRecordUpdateParams {
                actor: "system".into(),
                append_history: vec![
                    foreign_retry,
                    legacy.clone(),
                    legacy
                        .clone()
                        .with_decision(Some(TaskDecision::TransientInfraBlock(wrong_run))),
                    legacy.with_decision(Some(TaskDecision::TransientInfraBlock(unsupported))),
                    TaskHistoryEntry {
                        actor: None,
                        at: Utc::now(),
                        by: "system".into(),
                        event: "final_recovery_decided".into(),
                        note: Some(format!("outcome=escalated (run_id={})", run.run_id)),
                        from_status: None,
                        to_status: None,
                        operation_id: None,
                        decision: Some(TaskDecision::FinalRecovery {
                            run_id: run.run_id.clone(),
                            decision: "escalate".into(),
                            outcome: RecordedFinalRecovery::Escalated {
                                reason: None,
                                escalation: None,
                            },
                            fault: Default::default(),
                            fault_evidence: String::new(),
                            fault_judged_by: None,
                        }),
                        surface: None,
                        caller: None,
                    },
                ],
                expected_status: Some(vec![TaskStatus::Blocked]),
                ..Default::default()
            },
        )
        .expect("record the block");

    let scanned = task::transient_infra_blocked_tasks(&runtime)
        .expect("classify")
        .into_iter()
        .find(|block| block.task_id == task.id)
        .expect("the task is transient-infra blocked");
    assert_eq!(scanned.failed_step_id, blocked.failed_step_id);
    assert_eq!(scanned.requeues, 0);
    assert!(scanned.cleared, "{scanned:?}");
    assert!(scanned.held.is_none(), "{scanned:?}");
    assert!(scanned.pull_request.is_some(), "{scanned:?}");

    let secret = format!(
        "authentication failed for https://user:{SECRET_PASSWORD}@github.com/org/repo.git ({SECRET_TOKEN})"
    );
    PRESERVATION_FAULT.with(|fault| *fault.borrow_mut() = Some(secret));
    task::requeue_cleared_transient_infra_blocks(&runtime)
        .expect("deferral is recorded, not fatal");

    let history = task::get_task_history(runtime.stored(), &task.id).expect("history");
    let note = history
        .iter()
        .rev()
        .find(|entry| entry.event == TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT)
        .and_then(|entry| entry.note.clone())
        .expect("a deferral note");
    assert!(!note.contains(SECRET_PASSWORD), "{note}");
    assert!(!note.contains(SECRET_TOKEN), "{note}");
    assert!(note.contains("[REDACTED"), "{note}");

    let held = task::transient_infra_blocked_tasks(&runtime)
        .expect("rescan")
        .into_iter()
        .find(|block| block.task_id == task.id)
        .and_then(|block| block.held)
        .expect("the deferral holds the block");
    assert!(!held.contains(SECRET_PASSWORD), "{held}");
    assert!(!held.contains(SECRET_TOKEN), "{held}");
    assert!(held.contains("[REDACTED"), "{held}");
}
