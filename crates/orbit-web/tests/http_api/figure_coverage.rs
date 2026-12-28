//! Grouped figures report what they cover: over the HTTP API, the records in
//! groups plus the excluded ones equal the population, and the listed groups
//! plus the omitted ones equal the groups found.

use chrono::Utc;
use orbit_core::app::audit::record_audit_event;
use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
use orbit_core::test_support::fixture_store::InvocationInsertParams;
use orbit_types::task::TaskStatus;
use orbit_types::telemetry::{AuditEventStatus, InvocationTrace};
use orbit_types::workflow::{JobRunState, KnowledgeRunMetrics};
use serde_json::{Value, json};

use super::audit::row;
use super::support::{Fixture, isolated, json_ok};

const WS: &str = "workspace=ws_http_fixture";

fn sum(counts: &Value) -> u64 {
    counts
        .as_object()
        .unwrap()
        .values()
        .map(|count| count.as_u64().unwrap())
        .sum()
}

/// Both reconciliations of `coverage`, for a figure listing `listed` groups.
pub(super) fn assert_reconciles(coverage: &Value, listed: usize) {
    assert_eq!(
        coverage["population"].as_u64().unwrap(),
        coverage["counted"].as_u64().unwrap() + sum(&coverage["excluded"]),
        "records: {coverage}"
    );
    assert_eq!(
        coverage["groups"].as_u64().unwrap(),
        listed as u64 + sum(&coverage["groups_omitted"]),
        "groups: {coverage}"
    );
}

fn column_sum(rows: &Value, key: &str) -> u64 {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|row| row[key].as_u64().unwrap())
        .sum()
}

#[test]
fn audit_figures_reconcile_with_the_window_events() {
    isolated(
        "figure_coverage::audit_figures_reconcile_with_the_window_events",
        || {
            use AuditEventStatus::{Denied, Failure, Success};
            let fixture = Fixture::new();
            let record = |id: &str, tool: Option<&str>, status, message: Option<&str>, run| {
                let mut event = row(id, tool, status);
                event.error_message = message.map(str::to_string);
                event.job_run_id = run;
                record_audit_event(fixture.runtime.stored(), &event).unwrap();
            };
            // Ten ranked tools of six events each: two past the row limit.
            for tool in 0..10 {
                let name = format!("fixture.tool.{tool}");
                for call in 0..4 {
                    record(
                        &format!("ok-{tool}-{call}"),
                        Some(&name),
                        Success,
                        None,
                        None,
                    );
                }
                // One run fails in two classes, so it counts in both.
                let run = Some("jrun-two-classes".to_string());
                let id = format!("unexpected-{tool}");
                record(
                    &id,
                    Some(&name),
                    Failure,
                    Some("I/O error: disk"),
                    run.clone(),
                );
                let id = format!("denied-{tool}");
                record(&id, Some(&name), Denied, Some("capability required"), run);
            }
            record("quiet", Some("orbit.task.list"), Success, None, None);
            record("unnamed", None, Failure, Some("I/O error: disk"), None);
            let diagnostic = Some("pipeline.worker.exit");
            record("diagnostic", diagnostic, Failure, Some("exited"), None);

            let server = fixture.server(false);
            let summary = json_ok(server.get(&format!("/api/audit/summary?since=24h&{WS}")));
            let coverage = &summary["coverage"];
            let listed = |key: &str| summary[key].as_array().unwrap().len();
            for key in [
                "failures_by_tool",
                "duration_by_tool",
                "failure_rate_by_tool",
                "tool_call_failures_by_tool",
                "tool_call_failures_by_model",
                "actor_split",
                "attribution_split",
            ] {
                assert_reconciles(&coverage[key], listed(key));
            }
            for key in ["failed_events_by_class", "affected_runs_by_class"] {
                assert_reconciles(&coverage[key], summary[key].as_object().unwrap().len());
            }

            let events = summary["events"].as_u64().unwrap();
            assert_eq!(events, 63);
            for key in ["duration_by_tool", "failure_rate_by_tool", "actor_split"] {
                assert_eq!(coverage[key]["population"], events, "{key}");
            }
            let duration = &coverage["duration_by_tool"];
            assert_eq!(duration["excluded"], json!({"no_tool_name": 1}));
            // Ten ranked tools, the quiet one and the diagnostic surface.
            assert_eq!(duration["groups_omitted"], json!({"row_limit": 4}));

            let rate = &coverage["failure_rate_by_tool"];
            assert_eq!(rate["groups_omitted"]["row_limit"], 2);
            assert_eq!(rate["counted"], 50);
            assert_eq!(rate["excluded"]["other_outcome"], 10);

            let failures = &coverage["failures_by_tool"];
            assert_eq!(
                failures["population"],
                summary["failed_events_by_class"]["unexpected"]
            );
            assert_eq!(failures["groups_omitted"], json!({"row_limit": 2}));

            for key in ["tool_call_failures_by_tool", "tool_call_failures_by_model"] {
                assert_eq!(coverage[key]["population"], 63, "{key}");
                assert_eq!(coverage[key]["groups_omitted"], json!({"no_failure": 1}));
                assert_eq!(
                    coverage[key]["counted"],
                    column_sum(&summary[key], "total") + 1,
                    "the listed rows and the quiet tool's call: {key}"
                );
            }
            assert_eq!(
                coverage["tool_call_failures_by_tool"]["counted"],
                summary["tool_call_failure_rate"]["total"]
            );

            let runs = &coverage["affected_runs_by_class"];
            assert_eq!(runs["groups_overlap"], true);
            assert_eq!(runs["population"], 1);
            assert_eq!(sum(&summary["affected_runs_by_class"]), 2);
        },
    );
}

#[test]
fn friction_rates_state_untagged_multi_tag_and_unattributed_records() {
    isolated(
        "figure_coverage::friction_rates_state_untagged_multi_tag_and_unattributed_records",
        || {
            let fixture = Fixture::new();
            for implementer in [Some("grok"), None] {
                let task = task::add_task(
                    &fixture.runtime,
                    TaskAddParams {
                        title: format!("Completed by {implementer:?}"),
                        description: "Completed task fixture".into(),
                        status: Some(TaskStatus::Backlog),
                        ..Default::default()
                    },
                )
                .unwrap();
                task::force_update_task_with_identity(
                    &fixture.runtime,
                    &task.id,
                    TaskUpdateParams {
                        status: Some(TaskStatus::Done),
                        implemented_by: Some(implementer.map(str::to_string)),
                        ..Default::default()
                    },
                    None,
                    None,
                )
                .unwrap();
            }
            for (body, tags) in [
                ("two tags", json!(["tooling", "docs"])),
                ("one tag", json!(["tooling"])),
                ("loses its tag", json!(["tooling"])),
                ("loses its model", json!(["tooling"])),
            ] {
                orbit_core::adapter::tool_execution::run_tool(
                    &fixture.runtime,
                    "orbit.friction.add",
                    json!({"body": body, "tags": tags, "model": "grok"}),
                )
                .unwrap();
            }
            // A stored row can lack a tag or carry a blank model.
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .with_transaction(|tx| {
                    for sql in [
                        "DELETE FROM friction_record_tags WHERE friction_id IN
                         (SELECT friction_id FROM friction_records WHERE body LIKE 'loses its tag%')",
                        "UPDATE friction_records SET model = ' ' WHERE body LIKE 'loses its model%'",
                    ] {
                        let changed = tx
                            .connection()
                            .execute(sql, [])
                            .map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
                        assert_eq!(changed, 1, "{sql}");
                    }
                    Ok(())
                })
                .unwrap();

            let server = fixture.server(false);
            for query in ["", "&scope=shared", "&from=2020-01-01T00:00:00Z"] {
                let stats = json_ok(server.get(&format!("/api/frictions/stats?{WS}{query}")));
                let coverage = &stats["coverage"];
                assert_eq!(stats["total"], 4, "{query}: {stats}");

                // Every listed row is a group, so the listed count is the row count.
                // The known families with no record are rows too.
                let rows = stats["by_family"].as_object().unwrap();
                assert!(
                    rows.values().any(|row| row["frictions"] == 0),
                    "{query}: {stats}"
                );
                let by_family = &coverage["by_family"];
                assert_reconciles(by_family, rows.len());
                assert_eq!(by_family["population"], stats["total"]);
                assert_eq!(by_family["excluded"], json!({"no_model": 1}));
                assert_eq!(
                    by_family["counted"],
                    stats["by_family"]["grok"]["frictions"]
                );

                let by_tag = &coverage["by_tag"];
                assert_reconciles(by_tag, stats["by_tag"].as_object().unwrap().len());
                assert_eq!(by_tag["population"], stats["total"]);
                assert_eq!(by_tag["excluded"], json!({"no_model": 1, "no_tag": 1}));
                assert_eq!(by_tag["groups_overlap"], true);
                let tagged: u64 = ["tooling", "docs"]
                    .iter()
                    .map(|tag| stats["by_tag"][tag]["grok"]["frictions"].as_u64().unwrap())
                    .sum();
                assert_eq!((tagged, &by_tag["counted"]), (3, &json!(2)));

                let done = &coverage["tasks_done"];
                assert_reconciles(done, rows.len());
                assert_eq!(done["population"], 2);
                assert_eq!(
                    done["excluded"],
                    json!({"no_completion_date": 0, "no_implementer": 1})
                );
                assert_eq!(done["counted"], stats["by_family"]["grok"]["tasks_done"]);
            }
        },
    );
}

#[test]
fn activity_metrics_count_invocations_without_a_model() {
    isolated(
        "figure_coverage::activity_metrics_count_invocations_without_a_model",
        || {
            let fixture = Fixture::new();
            for (run, model) in [
                ("first", Some("model-a")),
                ("second", Some("model-a")),
                ("other", Some("model-b")),
                ("absent", None),
                ("blank", Some(" ")),
            ] {
                fixture
                    .runtime
                    .stored()
                    .insert_invocation_trace_record(&InvocationInsertParams {
                        agent_execution_id: None,
                        job_run_id: run.into(),
                        activity_id: "shared-activity".into(),
                        agent: "agent-a".into(),
                        provider: None,
                        account: None,
                        model: model.map(str::to_string),
                        // Two linked tasks do not count the invocation twice.
                        task_ids: vec!["ONE".into(), "TWO".into()],
                        trace: InvocationTrace::default(),
                    })
                    .unwrap();
            }
            let server = fixture.server(false);
            let response = server.get(&format!("/api/metrics/activity?{WS}"));
            let coverage: Value =
                serde_json::from_str(response.headers()["x-figure-coverage"].to_str().unwrap())
                    .unwrap();
            let rows = json_ok(response);
            assert_reconciles(&coverage, rows.as_array().unwrap().len());
            assert_eq!(coverage["population"], 5);
            assert_eq!(coverage["excluded"], json!({"no_model": 2}));
            assert_eq!(coverage["counted"], column_sum(&rows, "invocation_count"));
        },
    );
}

#[test]
fn knowledge_summary_counts_runs_without_metrics() {
    isolated(
        "figure_coverage::knowledge_summary_counts_runs_without_metrics",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(false);
            let read = || json_ok(server.get(&format!("/api/metrics/knowledge?{WS}")));
            let metrics = |pack: bool, ratio: Option<f64>| KnowledgeRunMetrics {
                raw_read_token_baseline: 0,
                knowledge_pack_tokens: None,
                compression_ratio: ratio,
                actual_fs_read_tokens_during_run: 0,
                double_read_rate: None,
                knowledge_pack_used: pack,
                knowledge_pack_unresolved_count: 0,
                total_llm_input_tokens: 10,
            };
            for (id, recorded) in [
                ("fallback", Some(metrics(false, None))),
                ("unmeasured", None),
                ("pack", Some(metrics(true, Some(0.5)))),
            ] {
                if id == "pack" {
                    let savings = &read()["total_llm_input_tokens"]["estimated_savings"];
                    assert!(savings.is_null(), "no pack run to compare: {savings}");
                }
                let mut run = fixture.seed_run(id, "knowledge", JobRunState::Success);
                run.finished_at = Some(Utc::now());
                run.knowledge_metrics = recorded;
                fixture.save_run(&run);
            }
            let summary = read();
            assert_eq!(summary["total_llm_input_tokens"]["estimated_savings"], 0.0);
            let coverage = &summary["coverage"];
            assert_reconciles(&coverage["runs"], 2);
            assert_eq!(coverage["runs"]["population"], 3);
            assert_eq!(
                coverage["runs"]["excluded"],
                json!({"no_knowledge_metrics": 1})
            );
            assert_eq!(coverage["runs"]["counted"], summary["total_runs"]);
            assert_eq!(
                summary["pack_runs"].as_u64().unwrap() + summary["fallback_runs"].as_u64().unwrap(),
                2
            );
            assert_reconciles(&coverage["compression"], 1);
            assert_eq!(
                coverage["compression"]["excluded"]["no_compression_ratio"],
                1
            );
            assert_reconciles(&coverage["double_read"], 1);
            assert_eq!(coverage["double_read"]["counted"], 0);
        },
    );
}
