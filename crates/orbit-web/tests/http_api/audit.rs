//! Audit counts through the HTTP API and real runtime dispatch, in isolated children.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::test_support::fixture_store::contract::AuditInvocationFields;
use orbit_core::test_support::fixture_store::{AuditEventFilter, AuditEventInsertParams};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::telemetry::incident::{FailureClass, FailureIncidentQuery};
use orbit_types::workflow::JobRunState;
use serde_json::json;

use super::figure_coverage::assert_reconciles;
use super::support::{Fixture, isolated, json_ok, walk_audit_pages};

/// The feed's per-message cap, as documented on the dashboard API.
const LIST_MESSAGE_MAX_BYTES: usize = 2048;

#[test]
fn failed_runs_tile_matches_filtered_terminal_runs() {
    isolated(
        "audit::failed_runs_tile_matches_filtered_terminal_runs",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            for (index, (id, state)) in [
                ("success", JobRunState::Success),
                ("failed", JobRunState::Failed),
                ("timeout", JobRunState::Timeout),
                ("cancelled", JobRunState::Cancelled),
                ("interrupted", JobRunState::Interrupted),
            ]
            .into_iter()
            .enumerate()
            {
                let mut run = fixture.seed_run(id, "terminal", state);
                let timestamp = now - Duration::seconds(5 - index as i64);
                run.created_at = timestamp;
                run.started_at = Some(timestamp);
                run.finished_at = Some(timestamp);
                fixture.save_run(&run);
            }
            // A known job with no runs, so the job filter is an empty match
            // rather than an unknown-job refusal.
            fixture.job("other");

            let server = fixture.server(false);
            let summary =
                json_ok(server.get("/api/audit/summary?since=24h&workspace=ws_http_fixture"));
            let filtered = json_ok(
                server
                    .request("GET", "/api/job-runs")
                    .query(&[
                        ("workspace", "ws_http_fixture"),
                        ("state", "failed"),
                        ("since", summary["since"].as_str().unwrap()),
                    ])
                    .send()
                    .unwrap(),
            );
            assert_eq!(summary["failed_runs"], 3);
            assert_eq!(summary["failed_runs"], filtered["total"]);
            let ids = |page: &serde_json::Value| {
                page["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|run| run["run_id"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            };
            assert_eq!(ids(&filtered), ["interrupted", "timeout", "failed"]);
            assert_eq!(filtered["truncated"], false);
            let bounded = json_ok(server.get(
                "/api/job-runs?state=failed&limit=2&job_id=terminal&workspace=ws_http_fixture",
            ));
            assert_eq!(bounded["total"], 3);
            assert_eq!(bounded["truncated"], true);
            assert_eq!(ids(&bounded), ["interrupted", "timeout"]);
            let aggregate = json_ok(server.get("/api/job-runs/all?state=failed&limit=2"));
            assert_eq!(ids(&aggregate), ids(&bounded));
            let all_failures = json_ok(server.get("/api/job-runs/all?state=failed"));
            assert_eq!(ids(&all_failures), ids(&filtered));
            let unrelated = json_ok(
                server.get("/api/job-runs?state=failed&job_id=other&workspace=ws_http_fixture"),
            );
            assert_eq!(unrelated["total"], 0);
            assert!(ids(&unrelated).is_empty());
            let future = (now + Duration::hours(1)).to_rfc3339();
            let future_page = json_ok(
                server
                    .request(
                        "GET",
                        "/api/job-runs?state=failed&workspace=ws_http_fixture",
                    )
                    .query(&[("since", future)])
                    .send()
                    .unwrap(),
            );
            assert_eq!(future_page["total"], 0);
            assert!(ids(&future_page).is_empty());
        },
    );
}

pub(super) fn row(
    id: &str,
    tool: Option<&str>,
    status: AuditEventStatus,
) -> AuditEventInsertParams {
    AuditEventInsertParams {
        execution_id: id.into(),
        command: "tool".into(),
        subcommand: Some("run-mcp".into()),
        tool_name: tool.map(str::to_string),
        target_type: None,
        target_id: None,
        role: "codex".into(),
        status,
        exit_code: i32::from(status != AuditEventStatus::Success),
        duration_ms: 1,
        working_directory: ".".into(),
        arguments_json: None,
        stdout_truncated: None,
        stderr_truncated: None,
        error_message: None,
        host: None,
        pid: 1,
        session_id: None,
        workspace_id: Some("ws_http_fixture".into()),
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

#[test]
fn audit_list_pages_through_the_window_by_cursor_and_keeps_filters() {
    isolated(
        "audit::audit_list_pages_through_the_window_by_cursor_and_keeps_filters",
        || {
            let fixture = Fixture::new();
            use AuditEventStatus::{Failure, Success};
            // Oldest first: probe traffic from the unconfirmed caller, a few
            // of its failures, then agent calls newer than all of it.
            let seeded: Vec<(String, &str, AuditEventStatus)> = (0..12)
                .map(|i| (format!("probe-{i}"), "orbit.drain.probe", Success))
                .chain((0..3).map(|i| (format!("probe-fail-{i}"), "orbit.drain.probe", Failure)))
                .chain((0..20).map(|i| (format!("agent-{i}"), "orbit.task.show", Success)))
                .collect();
            for (id, tool, status) in &seeded {
                let mut event = row(id, Some(tool), *status);
                if id.starts_with("probe") {
                    event.role = "unverified".into();
                }
                orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                    .unwrap();
            }
            let server = fixture.server(false);
            // Every page's execution ids, in the order the cursor yields them.
            let walk = |query: &str, limit: usize| {
                walk_audit_pages(|path| server.get(path), "/api/audit", query, limit)
                    .into_iter()
                    .flat_map(|(ids, _)| ids)
                    .collect::<Vec<_>>()
            };
            let expected = |keep: &dyn Fn(&str, AuditEventStatus) -> bool| {
                seeded
                    .iter()
                    .rev()
                    .filter(|(id, _, status)| keep(id, *status))
                    .map(|(id, _, _)| id.clone())
                    .collect::<Vec<_>>()
            };

            assert_eq!(walk("", 8), expected(&|_, _| true), "the whole window");
            assert_eq!(walk("", 200).len(), 35, "a page larger than the window");
            assert_eq!(
                walk("hide_unverified=true", 8),
                expected(&|id, status| !id.starts_with("probe") || status != Success),
                "only unconfirmed-caller successes are hidden"
            );
            assert_eq!(
                walk("status=success&hide_unverified=true", 5),
                expected(&|id, _| id.starts_with("agent")),
            );
            assert_eq!(
                walk("status=failure", 2),
                expected(&|_, status| status == Failure),
                "a status filter holds on every page"
            );
            assert_eq!(
                walk("q=probe", 4),
                expected(&|id, _| id.starts_with("probe")),
                "free text is a Rust-side predicate and still pages"
            );
            assert_eq!(
                walk("q=probe&hide_unverified=true", 4),
                expected(&|id, _| id.starts_with("probe-fail")),
            );
        },
    );
}

#[test]
fn family_drilldown_includes_model_roles_and_denials_before_paging() {
    isolated(
        "audit::family_drilldown_includes_model_roles_and_denials_before_paging",
        || {
            let fixture = Fixture::new();
            use AuditEventStatus::{Denied, Failure, Success};
            for (id, role, status) in [
                ("model-failure", "claude-sonnet-4-5", Failure),
                ("model-denied", "claude-opus-4-1", Denied),
                ("model-success", "claude-sonnet-4-5", Success),
                ("family-failure", "claude", Failure),
            ] {
                let mut event = row(id, Some("orbit.task.show"), status);
                event.role = role.into();
                orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                    .unwrap();
            }
            // A whole newer SQL batch belongs to another family. Family and
            // status must be evaluated before offset/limit, across batches.
            for index in 0..225 {
                orbit_core::app::audit::record_audit_event(
                    fixture.runtime.stored(),
                    &row(
                        &format!("other-family-{index}"),
                        Some("orbit.task.show"),
                        Failure,
                    ),
                )
                .unwrap();
            }
            let server = fixture.server(false);
            let events = |query: &str| {
                json_ok(server.get(&format!(
                    "/api/audit?workspace=ws_http_fixture&since=24h&{query}"
                )))
                .as_array()
                .unwrap()
                .clone()
            };
            let all = events("agent_family=claude");
            assert_eq!(all.len(), 4, "family view includes model and native roles");
            let non_success = events("agent_family=claude&status=non_success");
            assert_eq!(non_success.len(), 3);
            assert!(non_success.iter().any(|event| event["status"] == "denied"));
            assert!(non_success.iter().all(|event| event["status"] != "success"));
            let page = events("agent_family=claude&status=non_success&limit=1&offset=1");
            assert_eq!(page, non_success[1..2]);
            assert_eq!(events("agent_family=claude&status=failure").len(), 2);
            assert_eq!(events("role=claude").len(), 1, "exact roles stay exact");
            assert_eq!(events("role=claude-sonnet-4-5").len(), 2);
            assert_eq!(
                events("agent_family=claude&role=claude-sonnet-4-5&status=non_success&q=sonnet")
                    .len(),
                1,
                "free text still composes with family, role and status predicates"
            );
            assert_eq!(
                events("agent_family=claude&role=claude-sonnet-4-5&status=non_success&tool=orbit.task.show")
                    .len(),
                1
            );
        },
    );
}

#[test]
fn incident_audit_ids_return_all_requested_rows_with_workspace_scope() {
    isolated(
        "audit::incident_audit_ids_return_all_requested_rows_with_workspace_scope",
        || {
            let fixture = Fixture::new();
            for index in 0..65 {
                let mut event = row(
                    &format!("incident-{index}"),
                    None,
                    AuditEventStatus::Failure,
                );
                event.command = "task".into();
                event.subcommand = Some("add".into());
                orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                    .unwrap();
            }
            orbit_core::app::audit::record_audit_event(
                fixture.runtime.stored(),
                &row(
                    "unrelated",
                    Some("orbit.task.show"),
                    AuditEventStatus::Success,
                ),
            )
            .unwrap();
            let mut foreign = row(
                "foreign-workspace",
                Some("orbit.task.show"),
                AuditEventStatus::Success,
            );
            foreign.workspace_id = Some("ws_other".into());
            orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &foreign).unwrap();

            let stored = orbit_core::app::audit::list_audit_events_filtered(
                fixture.runtime.stored(),
                &AuditEventFilter {
                    limit: 100,
                    ..AuditEventFilter::default()
                },
            )
            .unwrap();
            let target_ids = stored
                .iter()
                .filter(|event| event.execution_id.starts_with("incident-"))
                .map(|event| event.id)
                .collect::<Vec<_>>();
            let foreign_id = stored
                .iter()
                .find(|event| event.execution_id == "foreign-workspace")
                .unwrap()
                .id;
            assert_eq!(target_ids.len(), 65);

            let requested_ids = target_ids
                .iter()
                .chain(std::iter::once(&foreign_id))
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let url = format!(
                "/api/audit?workspace=ws_http_fixture&workspace_id=ws_http_fixture&ids={requested_ids}"
            );
            let returned = json_ok(fixture.server(false).get(&url));
            let returned = returned.as_array().unwrap();
            assert_eq!(
                returned.len(),
                65,
                "exact IDs bypass the default 50-row page"
            );
            let returned_ids = returned
                .iter()
                .map(|event| event["id"].as_i64().unwrap())
                .collect::<std::collections::HashSet<_>>();
            assert_eq!(returned_ids, target_ids.into_iter().collect());
            assert!(returned.iter().all(|event| event["status"] == "failure"));
            assert!(!returned_ids.contains(&foreign_id));
        },
    );
}

#[test]
fn incidents_carry_the_cause_one_failure_shares_across_surfaces() {
    isolated(
        "audit::incidents_carry_the_cause_one_failure_shares_across_surfaces",
        || {
            let fixture = Fixture::new();
            let message = "execution failed: action `fixture_validate` failed: check exited 2";
            for (id, tool, role, run) in [
                ("wait", Some("fixture.wait"), "admin", "run-wait"),
                ("worker", None, "human", "run-worker"),
            ] {
                let mut event = row(id, tool, AuditEventStatus::Failure);
                event.role = role.into();
                event.job_run_id = Some(run.into());
                event.error_message = Some(message.into());
                orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                    .unwrap();
            }

            let payload = json_ok(
                fixture
                    .server(false)
                    .get("/api/audit/incidents?since=24h&workspace=ws_http_fixture"),
            );
            let incidents = payload["incidents"].as_array().unwrap();
            assert_eq!(incidents.len(), 2, "{payload}");
            assert_ne!(incidents[0]["signature"], incidents[1]["signature"]);
            assert_eq!(
                incidents[0]["cause"], incidents[1]["cause"],
                "one action failure reported at two surfaces shares a cause"
            );
            let cause = &incidents[0]["cause"];
            assert_eq!(cause["basis"], "step_message");
            assert_eq!(cause["label"], "action `fixture_validate`");
            assert!(cause["key"].as_str().unwrap().starts_with("cause-"));
        },
    );
}

/// A failure message of a few hundred KB, as a failed validation records,
/// with a bare token straddling the cap: cutting before redacting would leave
/// its first bytes in the excerpt.
fn long_failure_message(head: &str) -> String {
    let mut message = format!("{head}: ");
    message.push_str(&"x".repeat(LIST_MESSAGE_MAX_BYTES - 8 - message.len()));
    message.push_str(&format!(" ghp_{} ", "b".repeat(36)));
    message.push_str(&"y".repeat(300_000));
    message.push_str(" tail-marker");
    message
}

/// Every `message` in the payload, with the object that carries it.
fn messages(value: &serde_json::Value, out: &mut Vec<serde_json::Value>) {
    match value {
        serde_json::Value::Object(map) => {
            if map.get("message").is_some_and(serde_json::Value::is_string) {
                out.push(value.clone());
            }
            map.values().for_each(|child| messages(child, out));
        }
        serde_json::Value::Array(items) => items.iter().for_each(|child| messages(child, out)),
        _ => {}
    }
}

#[test]
fn incident_messages_are_bounded_and_the_full_text_loads_by_audit_row() {
    isolated(
        "audit::incident_messages_are_bounded_and_the_full_text_loads_by_audit_row",
        || {
            let fixture = Fixture::new();
            let root = long_failure_message(
                "validation failed. Candidate log: `validation/observed/0.json`; base log: `validation/observed/0.baseline.json`.",
            );
            let child = long_failure_message("child run failed");
            // Three sightings of one failure, then another surface in the same
            // run: the incidents, each event and each sample repeat a long
            // message, as do propagation links where the grouping makes them.
            for (index, tool, message) in [
                (0, "fixture.validate", &root),
                (1, "fixture.validate", &root),
                (2, "fixture.validate", &root),
                (3, "fixture.wait", &child),
            ] {
                let mut event = row(
                    &format!("long-{index}"),
                    Some(tool),
                    AuditEventStatus::Failure,
                );
                event.job_run_id = Some("run-long".into());
                event.error_message = Some(message.clone());
                orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                    .unwrap();
            }
            let server = fixture.server(false);
            let response = server.get("/api/audit/incidents?since=24h&workspace=ws_http_fixture");
            let body = response.text().unwrap();
            let payload: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert!(
                body.len() < 64 * 1024,
                "one long message no longer multiplies the payload: {} bytes",
                body.len()
            );
            assert!(!body.contains("ghp_"), "redaction precedes the cut");

            let incident = payload["incidents"]
                .as_array()
                .unwrap()
                .iter()
                .find(|incident| incident["surface"] == "fixture.validate")
                .unwrap();
            assert_eq!(
                incident["events"].as_array().unwrap().len(),
                3,
                "{incident}"
            );
            let mut carried = Vec::new();
            messages(&payload, &mut carried);
            assert!(
                carried.len() >= 10,
                "incidents, events, samples: {}",
                carried.len()
            );
            for object in &carried {
                let text = object["message"].as_str().unwrap();
                assert!(text.len() <= LIST_MESSAGE_MAX_BYTES, "{} bytes", text.len());
                assert_eq!(object["truncated"], true, "a cut message says so");
            }

            let id = incident["message_event_id"].as_i64().unwrap();
            let full = json_ok(server.get(&format!(
                "/api/audit/events/{id}/message?workspace=ws_http_fixture"
            )));
            assert_eq!(full["id"], id);
            let full = full["message"].as_str().unwrap();
            assert!(full.ends_with("tail-marker"), "the whole message loads");
            for path in [
                "validation/observed/0.json",
                "validation/observed/0.baseline.json",
            ] {
                assert!(
                    full.contains(path),
                    "Incidents retains validation evidence {path}"
                );
            }
            assert!(!full.contains("ghp_"), "the full text is redacted too");
            assert!(full.starts_with(incident["message"].as_str().unwrap()));

            for (path, status) in [
                ("/api/audit/events/999999/message", 404),
                ("/api/audit/events/0/message", 400),
            ] {
                let response = server.get(&format!("{path}?workspace=ws_http_fixture"));
                assert_eq!(response.status().as_u16(), status, "{path}");
            }
        },
    );
}

#[test]
fn failure_incident_scan_coverage_reports_truncation_against_the_cap() {
    isolated(
        "audit::failure_incident_scan_coverage_reports_truncation_against_the_cap",
        || {
            const BULK: &str = "orbit.workflow.run.list";
            const OLD: &str = "orbit.task.show";
            let fixture = Fixture::new();
            let record = |id: String, tool, status| {
                orbit_core::app::audit::record_audit_event(
                    fixture.runtime.stored(),
                    &row(&id, Some(tool), status),
                )
                .unwrap();
            };
            // The scan reads newest first, so these two failures are the ones
            // it drops once the cap's worth of later rows lands.
            record("old-only".into(), OLD, AuditEventStatus::Failure);
            record("scan-0".into(), BULK, AuditEventStatus::Failure);
            for index in 0..5 {
                record(format!("old-ok-{index}"), OLD, AuditEventStatus::Success);
                record(format!("bulk-ok-{index}"), BULK, AuditEventStatus::Success);
            }
            let server = fixture.server(false);
            let complete =
                json_ok(server.get("/api/audit/summary?since=1h&workspace=ws_http_fixture"));
            let cap = complete["failure_incidents_scan_limit"].as_u64().unwrap();
            assert!(cap > 0);
            assert_eq!(complete["failure_incidents_truncated"], false);
            assert_eq!(complete["failed_events"], 2);
            // Every known reason is stated, at zero when nothing matches it.
            let mut excluded = json!({
                "below_minimum_calls": 0,
                "diagnostic_surface": 0,
                "no_success": 0,
                "no_tool_name": 0,
                "no_unexpected_failure": 0,
                "not_callable": 0,
                "not_scanned": 0,
                "other_outcome": 0,
                "tool_not_scanned": 0,
            });
            let coverage = &complete["coverage"];
            assert_eq!(coverage["failure_rate_by_tool"]["excluded"], excluded);
            for key in ["failures_by_tool", "affected_runs_by_class"] {
                assert_eq!(coverage[key].get("partial"), None, "{key}");
            }

            // Exceed the advertised production cap, without pinning its value
            // or adding a test-only query path. Use another summary window to
            // avoid the first response's memoized bundle.
            for index in 1..=cap {
                record(format!("scan-{index}"), BULK, AuditEventStatus::Failure);
            }
            let partial =
                json_ok(server.get("/api/audit/summary?since=24h&workspace=ws_http_fixture"));
            assert_eq!(partial["failure_incidents_truncated"], true);
            assert_eq!(partial["failure_incidents_scan_limit"], cap);
            assert_eq!(partial["events"], cap + 12, "SQL total remains uncapped");
            assert_eq!(partial["failed_events"], cap);

            // Unread events are reported as unread: not as another outcome, and
            // not as a tool without an unexpected failure.
            let coverage = &partial["coverage"];
            excluded["not_scanned"] = json!(1);
            excluded["tool_not_scanned"] = json!(6);
            assert_eq!(coverage["failure_rate_by_tool"]["excluded"], excluded);
            assert_reconciles(&coverage["failure_rate_by_tool"], 1);
            let classes = &coverage["failed_events_by_class"];
            assert_eq!(classes["excluded"], json!({"not_scanned": 2}));
            assert_eq!(classes["population"], cap + 2);
            for key in ["failures_by_tool", "affected_runs_by_class"] {
                assert_eq!(coverage[key]["partial"], true, "{key}");
            }
        },
    );
}

#[test]
fn callable_failures_reconcile_raw_classified_and_denied_rows_with_events() {
    isolated(
        "audit::callable_failures_reconcile_raw_classified_and_denied_rows_with_events",
        || {
            use AuditEventStatus::{Denied, Failure, Success};
            const TOOL: &str = "orbit.workflow.run.list";
            let fixture = Fixture::new();
            for index in 0..12 {
                let status = match index {
                    0..=6 => Success,
                    7..=8 => Failure,
                    _ => Denied,
                };
                let mut event = row(&format!("mixed-{index}"), Some(TOOL), status);
                event.subcommand = Some(if index % 2 == 0 { "run" } else { "run-mcp" }.into());
                event.error_message = match index {
                    7 => Some("execution failed: Invalid input: unknown field".into()),
                    8 => Some("I/O error: disk unavailable".into()),
                    9..=11 => Some("operator capability required".into()),
                    _ => None,
                };
                // Workspace routing is deliberately distinct from the stored-ID filter:
                // both summary and Events read host-global history unless explicitly filtered.
                if index == 0 {
                    event.workspace_id = Some("ws_other".into());
                }
                orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                    .unwrap();
            }
            for (id, tool, status, message) in [
                ("denied-only", Some("orbit.friction.list"), Denied, None),
                ("success-only", Some("orbit.task.list"), Success, None),
                (
                    "expected-only",
                    Some("orbit.task.show"),
                    Failure,
                    Some("not found: task"),
                ),
                ("empty-message", Some("github.run.list"), Failure, None),
                (
                    "diagnostic",
                    Some("pipeline.worker.exit"),
                    Failure,
                    Some("worker exited"),
                ),
                ("unnamed", None, Failure, None),
                ("blank-name", Some(" "), Failure, None),
                ("old", Some(TOOL), Failure, Some("old I/O error")),
            ] {
                let mut event = row(id, tool, status);
                event.error_message = message.map(str::to_string);
                orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                    .unwrap();
            }
            for (id, command, subcommand) in [
                ("authorization", "authorization", "run-mcp"),
                ("not-a-call", "tool", "show"),
            ] {
                let mut event = row(id, Some(TOOL), Failure);
                event.command = command.into();
                event.subcommand = Some(subcommand.into());
                orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                    .unwrap();
            }
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .with_transaction(|tx| {
                    tx.connection()
                        .execute(
                            "UPDATE audit_events SET timestamp = ?1 WHERE execution_id = 'old'",
                            [(Utc::now() - Duration::days(2)).to_rfc3339()],
                        )
                        .map_err(|error| OrbitError::Store(error.to_string()))?;
                    Ok(())
                })
                .unwrap();

            let server = fixture.server(false);
            let summary =
                json_ok(server.get("/api/audit/summary?since=24h&workspace=ws_http_fixture"));
            let rows = summary["tool_call_failures_by_tool"].as_array().unwrap();
            let mixed = rows.iter().find(|item| item["tool"] == TOOL).unwrap();
            assert_eq!(mixed["failed"], 2);
            assert_eq!(
                mixed["total"], 9,
                "denied calls must not dilute the raw failure rate"
            );
            assert_eq!(mixed["rate"], json!(2.0 / 9.0));
            assert_eq!(mixed["unexpected"], 1);
            assert_eq!(mixed["denied"], 3);
            assert_eq!(
                rows.len(),
                4,
                "success-only, unnamed and diagnostic tools do not enter the ranking"
            );
            assert_eq!(
                rows.iter()
                    .find(|item| item["tool"] == "orbit.friction.list")
                    .unwrap(),
                &json!({"tool":"orbit.friction.list","failed":0,"total":0,"rate":0.0,"unexpected":0,"denied":1})
            );
            assert_eq!(
                rows.iter()
                    .find(|item| item["tool"] == "orbit.task.show")
                    .unwrap()["unexpected"],
                0
            );
            assert_eq!(
                rows.iter()
                    .find(|item| item["tool"] == "github.run.list")
                    .unwrap()["unexpected"],
                1,
                "empty messages retain conservative classification"
            );
            let rate = &summary["tool_call_failure_rate"];
            assert_eq!(rate["failed"], 4);
            assert_eq!(
                rate["total"], 12,
                "success-only tools remain in the overall population"
            );
            assert_eq!(rate["unexpected"], 2);
            assert_eq!(rate["denied"], 4);
            assert_eq!(rate["rate"], json!(4.0 / 12.0));

            let since = DateTime::parse_from_rfc3339(summary["since"].as_str().unwrap())
                .unwrap()
                .with_timezone(&Utc);
            let incidents = orbit_core::app::audit::audit_failure_incidents(
                fixture.runtime.stored(),
                &FailureIncidentQuery {
                    since: Some(since),
                    ..Default::default()
                },
            )
            .unwrap();
            for counts in rows {
                let tool = counts["tool"].as_str().unwrap();
                let events = json_ok(
                    server
                        .request("GET", "/api/audit")
                        .query(&[
                            ("workspace", "ws_http_fixture"),
                            ("since", summary["since"].as_str().unwrap()),
                            ("tool", tool),
                            ("limit", "100"),
                        ])
                        .send()
                        .unwrap(),
                );
                let calls: Vec<_> = events
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|event| {
                        event["command"] == "tool"
                            && matches!(event["subcommand"].as_str(), Some("run" | "run-mcp"))
                    })
                    .collect();
                let count = |status| {
                    calls
                        .iter()
                        .filter(|event| event["status"] == status)
                        .count() as u64
                };
                assert_eq!(
                    counts["failed"],
                    count("failure"),
                    "raw Events failures for {tool}"
                );
                assert_eq!(
                    counts["total"],
                    count("success") + count("failure"),
                    "comparable Events calls for {tool}"
                );
                assert_eq!(
                    counts["denied"],
                    count("denied"),
                    "Events denials for {tool}"
                );
                let unexpected = calls
                    .iter()
                    .filter(|event| {
                        incidents.incidents.iter().any(|incident| {
                            incident.class == FailureClass::Unexpected
                                && incident
                                    .events
                                    .iter()
                                    .any(|reference| event["id"] == reference.id)
                        })
                    })
                    .count() as u64;
                assert_eq!(
                    counts["unexpected"], unexpected,
                    "shared incident classifier for {tool}"
                );
            }
        },
    );
}

fn record_modeled(
    fixture: &Fixture,
    id: &str,
    tool: &str,
    status: AuditEventStatus,
    role: &str,
    session_model: Option<&str>,
) {
    let mut event = row(id, Some(tool), status);
    event.role = role.into();
    fixture
        .runtime
        .stored()
        .record_audit_event_with_invocation(
            &event,
            AuditInvocationFields {
                session_model,
                ..Default::default()
            },
        )
        .unwrap();
}

#[test]
fn tool_call_failures_break_down_by_session_model() {
    isolated(
        "audit::tool_call_failures_break_down_by_session_model",
        || {
            let fixture = Fixture::new();
            use AuditEventStatus::{Failure, Success};
            record_modeled(
                &fixture,
                "sol-fail",
                "orbit.task.add",
                Failure,
                "unverified",
                Some("gpt-6-sol"),
            );
            record_modeled(
                &fixture,
                "sol-ok",
                "orbit.task.add",
                Success,
                "unverified",
                Some("gpt-6-sol"),
            );
            record_modeled(
                &fixture,
                "client-fail",
                "orbit.task.add",
                Failure,
                "unverified",
                Some("orbit-mcp-roundtrip-test"),
            );
            // A row from before session_model existed groups by the role-derived
            // actor family. `codex` is a family, so the model bucket is `codex`.
            record_modeled(
                &fixture,
                "historical",
                "orbit.task.show",
                Failure,
                "codex",
                None,
            );
            let server = fixture.server(false);
            let summary =
                json_ok(server.get("/api/audit/summary?since=24h&workspace=ws_http_fixture"));
            let by_tool = summary["tool_call_failures_by_tool"].as_array().unwrap();
            let add = by_tool
                .iter()
                .find(|row| row["tool"] == "orbit.task.add")
                .unwrap();
            assert_eq!(add["failed"], 2, "per-tool rates stay unsplit: {add}");
            assert_eq!(add["total"], 3);
            let by_model = summary["tool_call_failures_by_model"]
                .as_array()
                .expect("model breakdown");
            let find = |tool: &str, model: &str| {
                by_model
                    .iter()
                    .find(|row| row["tool"] == tool && row["model"] == model)
                    .unwrap_or_else(|| panic!("missing {tool} / {model} in {by_model:?}"))
                    .clone()
            };
            let sol = find("orbit.task.add", "gpt-6-sol");
            assert_eq!(sol["failed"], 1);
            assert_eq!(sol["total"], 2);
            assert_eq!(sol["rate"], json!(0.5));
            let client = find("orbit.task.add", "orbit-mcp-roundtrip-test");
            assert_eq!(client["failed"], 1);
            assert_eq!(client["total"], 1);
            let historical = find("orbit.task.show", "codex");
            assert_eq!(historical["failed"], 1);
            assert_eq!(historical["total"], 1);
        },
    );
}

#[test]
fn inactive_tool_calls_are_denied_by_registry_and_audit_classifier() {
    isolated(
        "audit::inactive_tool_calls_are_denied_by_registry_and_audit_classifier",
        || {
            let fixture = Fixture::new();
            let error = orbit_core::adapter::command::execute_tool_command(
                &fixture.runtime,
                "orbit.friction.list",
                json!({"model":"codex"}),
                None,
                None,
            )
            .unwrap_err();
            assert!(
                matches!(error, OrbitError::PolicyDenied(_)),
                "inactive tool is a policy refusal: {error}"
            );
            // The second registry refusal site is the already-set inactive toggle.
            let error = orbit_core::adapter::command::enable_tool(
                fixture.runtime.host(),
                "orbit.friction.list",
            )
            .unwrap_err();
            assert!(
                matches!(error, OrbitError::PolicyDenied(_)),
                "inactive no-op toggle is a policy refusal: {error}"
            );
            let events = orbit_core::app::audit::list_audit_events(
                fixture.runtime.stored(),
                None,
                Some("orbit.friction.list".into()),
                None,
                None,
                100,
            )
            .unwrap();
            assert_eq!(
                events.len(),
                1,
                "one runtime tool attempt produces one audit row"
            );
            assert_eq!(events[0].status, AuditEventStatus::Denied);
            let report = orbit_core::app::audit::audit_failure_incidents(
                fixture.runtime.stored(),
                &FailureIncidentQuery::default(),
            )
            .unwrap();
            assert_eq!(report.incidents.len(), 1);
            assert_eq!(report.incidents[0].class, FailureClass::Denied);
            assert_eq!(report.raw_events_by_class["denied"], 1);
        },
    );
}

#[test]
fn duration_ranking_excludes_unnamed_events_before_selecting_top_tools() {
    isolated(
        "audit::duration_ranking_excludes_unnamed_events_before_selecting_top_tools",
        || {
            let fixture = Fixture::new();
            for index in 0..8 {
                let tool = format!("fixture.tool.{index}");
                let mut event = row(&tool, Some(&tool), AuditEventStatus::Success);
                event.duration_ms = (index + 1) * 100;
                orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                    .unwrap();
            }
            for (index, tool) in [None, Some(""), Some(" "), Some("unknown")]
                .into_iter()
                .enumerate()
            {
                let mut event = row(&format!("unnamed-{index}"), tool, AuditEventStatus::Success);
                event.command = "job-run".into();
                event.duration_ms = 90_000;
                orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                    .unwrap();
            }
            let server = fixture.server(false);
            let summary =
                json_ok(server.get("/api/audit/summary?since=24h&workspace=ws_http_fixture"));
            let durations = summary["duration_by_tool"].as_array().unwrap();
            assert_eq!(
                durations.len(),
                8,
                "unnamed buckets must not consume top-N slots"
            );
            for (rank, duration) in durations.iter().enumerate() {
                assert_eq!(duration["tool"], format!("fixture.tool.{}", 7 - rank));
                assert_eq!(duration["count"], 1);
                assert_eq!(duration["avg"].as_f64().unwrap(), ((8 - rank) * 100) as f64);
                assert_eq!(duration["p95"], (8 - rank) * 100);
            }
        },
    );
}

#[test]
fn zero_limit_returns_an_empty_page_with_and_without_predicates() {
    isolated(
        "audit::zero_limit_returns_an_empty_page_with_and_without_predicates",
        || {
            let fixture = Fixture::new();
            // More than the 200-row HTTP maximum, so a fallthrough to the
            // store's internal default is visible as more than one page.
            for index in 0..250 {
                orbit_core::app::audit::record_audit_event(
                    fixture.runtime.stored(),
                    &row(
                        &format!("zero-{index}"),
                        Some("orbit.task.show"),
                        AuditEventStatus::Success,
                    ),
                )
                .unwrap();
            }
            let server = fixture.server(false);
            let response = server.get("/api/audit?workspace=ws_http_fixture&since=24h&limit=0");
            assert!(
                response.headers().get("x-audit-next-before").is_none(),
                "an empty zero-limit page carries no resume cursor"
            );
            let plain = json_ok(response);
            let plain = plain.as_array().unwrap();
            assert!(
                plain.is_empty(),
                "limit=0 is an empty ordinary page, got {} rows",
                plain.len()
            );
            // `q` is a Rust-side predicate, so this exercises the scan path;
            // it must agree with the direct store window above.
            let filtered = json_ok(
                server.get("/api/audit?workspace=ws_http_fixture&since=24h&limit=0&q=codex"),
            );
            let filtered = filtered.as_array().unwrap();
            assert!(
                filtered.is_empty(),
                "limit=0 with a Rust-side predicate is also empty, got {} rows",
                filtered.len()
            );
            assert_eq!(
                filtered.len(),
                plain.len(),
                "zero-limit pages are consistent with and without predicates"
            );
            let huge =
                json_ok(server.get("/api/audit?workspace=ws_http_fixture&since=24h&limit=100000"));
            assert_eq!(
                huge.as_array().unwrap().len(),
                200,
                "a huge limit is still clamped to the HTTP maximum"
            );
            let omitted = json_ok(server.get("/api/audit?workspace=ws_http_fixture&since=24h"));
            assert_eq!(
                omitted.as_array().unwrap().len(),
                50,
                "an omitted limit keeps the default page"
            );
            let positive =
                json_ok(server.get("/api/audit?workspace=ws_http_fixture&since=24h&limit=5"));
            assert_eq!(positive.as_array().unwrap().len(), 5);
        },
    );
}

#[test]
fn audit_summary_limits_distinct_cached_windows() {
    isolated(
        "audit::audit_summary_limits_distinct_cached_windows",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(false);
            let base = Utc::now() - Duration::hours(1);
            let path = |index| {
                format!(
                    "/api/audit/summary?workspace=ws_http_fixture&since={}",
                    (base + Duration::milliseconds(index))
                        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                )
            };
            for index in 0..129 {
                assert_eq!(server.get(&path(index)).status(), 200);
            }
            std::thread::sleep(std::time::Duration::from_millis(1100));
            let cached = server.get(&path(0));
            assert!(
                cached.headers()["age"]
                    .to_str()
                    .unwrap()
                    .parse::<u64>()
                    .unwrap()
                    >= 1
            );
            let overflow = server.get(&path(128));
            assert_eq!(overflow.headers()["age"], "0");
        },
    );
}

#[test]
fn audit_list_normalizes_family_action_tool_filter() {
    isolated(
        "audit::audit_list_normalizes_family_action_tool_filter",
        || {
            let fixture = Fixture::new();
            use AuditEventStatus::{Denied, Success};
            for (id, tool, status) in [
                ("friction-add-1", "orbit.friction.add", Success),
                ("friction-add-2", "orbit.friction.add", Denied),
                ("friction-list-1", "orbit.friction.list", Success),
                ("task-show-1", "orbit.task.show", Success),
            ] {
                orbit_core::app::audit::record_audit_event(
                    fixture.runtime.stored(),
                    &row(id, Some(tool), status),
                )
                .unwrap();
            }
            let server = fixture.server(false);
            let by_family = json_ok(
                server
                    .request("GET", "/api/audit")
                    .query(&[
                        ("workspace", "ws_http_fixture"),
                        ("tool", "orbit.friction:add"),
                    ])
                    .send()
                    .unwrap(),
            );
            let by_operation = json_ok(
                server
                    .request("GET", "/api/audit")
                    .query(&[
                        ("workspace", "ws_http_fixture"),
                        ("tool", "orbit.friction.add"),
                    ])
                    .send()
                    .unwrap(),
            );
            assert_eq!(by_family, by_operation);
            let rows = by_family.as_array().unwrap();
            assert_eq!(rows.len(), 2);
            assert!(
                rows.iter()
                    .all(|event| event["tool_name"] == "orbit.friction.add")
            );
            let execution_ids: Vec<&str> = rows
                .iter()
                .map(|event| event["execution_id"].as_str().unwrap())
                .collect();
            assert_eq!(execution_ids, ["friction-add-2", "friction-add-1"]);

            // An empty `?tool=` query parameter remains unfiltered.
            let empty_tool = json_ok(
                server
                    .request("GET", "/api/audit")
                    .query(&[("workspace", "ws_http_fixture"), ("tool", "")])
                    .send()
                    .unwrap(),
            );
            assert_eq!(empty_tool.as_array().unwrap().len(), 4);

            let unknown = json_ok(
                server
                    .request("GET", "/api/audit")
                    .query(&[
                        ("workspace", "ws_http_fixture"),
                        ("tool", "orbit.friction:nonexistent"),
                    ])
                    .send()
                    .unwrap(),
            );
            assert_eq!(unknown.as_array().unwrap().len(), 0);
        },
    );
}
