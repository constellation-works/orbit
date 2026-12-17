//! Regressions for bounded incident evidence and complete message recovery.

use orbit_types::telemetry::AuditEventStatus;
use orbit_types::telemetry::incident::FailureIncidentQuery;
use serde_json::{Value, json};

use super::audit;
use super::support::{Fixture, isolated, json_ok};

#[test]
fn incident_message_recovers_a_complete_copy_outside_the_evidence_preview() {
    isolated(
        "incident_lists::incident_message_recovers_a_complete_copy_outside_the_evidence_preview",
        || {
            let fixture = Fixture::new();
            let stem = format!("validation failed: {}", "diagnostic context ".repeat(12));
            let mut cases = Vec::new();
            for (run, ellipsis, suffix) in [
                ("unicode", "…", Some("complete diagnostic tail".to_string())),
                ("ascii", "...", Some("complete diagnostic tail".to_string())),
                ("capped", "…", Some("complete diagnostic tail ".repeat(120))),
                ("unrecoverable", "…", None),
            ] {
                let cut = format!("{stem}{ellipsis}");
                let complete = suffix.map(|suffix| format!("{stem}{suffix}"));
                for index in 0..7 {
                    let mut event = audit::row(
                        &format!("{run}-{index}"),
                        Some("fixture.validate"),
                        AuditEventStatus::Failure,
                    );
                    event.job_run_id = Some(run.into());
                    event.error_message = Some(if index == 1 {
                        complete.clone().unwrap_or_else(|| cut.clone())
                    } else {
                        cut.clone()
                    });
                    orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                        .unwrap();
                }
                cases.push((run, cut, complete));
            }
            let report = orbit_core::app::audit::audit_failure_incidents(
                fixture.runtime.stored(),
                &FailureIncidentQuery::default(),
            )
            .unwrap();
            let server = fixture.server(false);
            let payload =
                json_ok(server.get("/api/audit/incidents?since=24h&workspace=ws_http_fixture"));
            assert_eq!(payload["incidents"].as_array().unwrap().len(), cases.len());
            for (run, cut, complete) in cases {
                let stored = report
                    .incidents
                    .iter()
                    .find(|incident| incident.run_ids == [run])
                    .unwrap();
                assert_eq!(stored.message.as_deref(), Some(cut.as_str()));
                assert_eq!(stored.events.len(), 7);
                let omitted_id = stored.events[5].id;
                let incident = payload["incidents"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|incident| incident["run_ids"] == json!([run]))
                    .unwrap();
                let preview = incident["events"].as_array().unwrap();
                assert_eq!(preview.len(), 5);
                assert_eq!(incident["events_omitted"], 2);
                assert_eq!(incident["event_count"], 7);
                assert!(preview.iter().all(|event| event["message"] == cut));
                assert!(preview.iter().all(|event| event["id"] != omitted_id));
                let expected = complete.as_deref().unwrap_or(&cut);
                let message_id = if complete.is_some() {
                    omitted_id
                } else {
                    stored.events[0].id
                };
                // Equal cut messages choose the newest matching row, as before.
                assert_eq!(incident["message_event_id"], message_id, "{run}");
                assert_eq!(
                    incident["message"],
                    &expected[..expected.len().min(2048)],
                    "recover from all audit rows before bounding the preview: {run}"
                );
                assert_eq!(incident["truncated"], expected.len() > 2048, "{run}");
                let full = json_ok(server.get(&format!(
                    "/api/audit/events/{message_id}/message?workspace=ws_http_fixture"
                )));
                assert_eq!(full["message"], expected, "{run}");
            }
        },
    );
}

#[test]
fn incident_list_bounds_repeated_evidence_and_keeps_exact_raw_drilldown() {
    isolated(
        "incident_lists::incident_list_bounds_repeated_evidence_and_keeps_exact_raw_drilldown",
        || {
            let fixture = Fixture::new();
            let message = format!(
                "cargo test crashed: {} tail-marker",
                "diagnostic context ".repeat(30)
            );
            for run in ["burst-alpha", "burst-beta"] {
                for index in 0..41 {
                    let mut event = audit::row(
                        &format!("{run}-{index}"),
                        Some(if index == 40 {
                            "fixture.wait"
                        } else {
                            "fixture.validate"
                        }),
                        AuditEventStatus::Failure,
                    );
                    event.job_run_id = Some(run.into());
                    event.error_message = Some(if index == 40 {
                        "child run failed".into()
                    } else {
                        message.clone()
                    });
                    orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                        .unwrap();
                }
            }
            let report = orbit_core::app::audit::audit_failure_incidents(
                fixture.runtime.stored(),
                &FailureIncidentQuery::default(),
            )
            .unwrap();
            assert_eq!(report.incidents.len(), 2);
            let server = fixture.server(false);
            let payload = json_ok(server.get("/api/audit/incidents?since=24h&class=unexpected&limit=50&workspace=ws_http_fixture"));
            assert_eq!(payload["raw_failed_events"], 82);
            assert_eq!(payload["matching_incident_count"], 2);
            for (incident, expected) in payload["incidents"]
                .as_array()
                .unwrap()
                .iter()
                .zip(&report.incidents)
            {
                let preview = incident["events"].as_array().unwrap();
                assert!(
                    preview.len() <= 5,
                    "repeated evidence must not expand polled lists: {} references",
                    preview.len()
                );
                assert_eq!(
                    incident["events_omitted"],
                    expected.events.len() - preview.len()
                );
                let ids = expected
                    .events
                    .iter()
                    .map(|event| event.id)
                    .collect::<Vec<_>>();
                assert_eq!(incident["event_ids"], json!(ids));
                assert_eq!(
                    preview
                        .iter()
                        .map(|event| event["id"].as_i64().unwrap())
                        .collect::<Vec<_>>(),
                    ids[..preview.len()]
                );
                assert_eq!(incident["incident_id"], expected.incident_id);
                assert_eq!(incident["event_count"], expected.event_count);
                assert_eq!(incident["root_event_count"], expected.root_event_count);
                assert_eq!(incident["propagated_event_count"], 1);
                assert_eq!(incident["class"], "unexpected");
                assert_eq!(incident["first_ts"], expected.first_ts.to_rfc3339());
                assert_eq!(incident["last_ts"], expected.last_ts.to_rfc3339());
                assert_eq!(incident["run_ids"], json!(expected.run_ids));
                let propagation = incident["propagation"].as_array().unwrap();
                assert_eq!(propagation.len(), expected.propagation.len());
                assert_eq!(
                    propagation[0]["signature"],
                    expected.propagation[0].signature
                );
                assert_eq!(propagation[0]["event_count"], 1);

                let requested = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
                let raw = json_ok(server.get(&format!(
                    "/api/audit?workspace=ws_http_fixture&ids={requested}"
                )));
                let raw = raw.as_array().unwrap();
                assert_eq!(
                    raw.len(),
                    ids.len(),
                    "all evidence remains accessible on explicit drilldown"
                );
                assert_eq!(
                    raw.iter()
                        .map(|event| event["id"].as_i64().unwrap())
                        .collect::<Vec<_>>(),
                    ids
                );
                let omitted_root = expected.events.last().unwrap();
                let full: Value = json_ok(server.get(&format!(
                    "/api/audit/events/{}/message?workspace=ws_http_fixture",
                    omitted_root.id
                )));
                assert_eq!(full["message"], message);
            }
        },
    );
}

#[test]
fn plugin_failure_quoting_a_pilot_refusal_code_stays_unexpected() {
    isolated(
        "incident_lists::plugin_failure_quoting_a_pilot_refusal_code_stays_unexpected",
        || {
            let fixture = Fixture::new();
            for (run, tool, message) in [
                (
                    "quoted",
                    "pilot.refresh",
                    "execution failed: plugin tool 'pilot.refresh' exited with 1: retry after task_pilot_already_running: refresh worker failed",
                ),
                (
                    "refusal",
                    "orbit.task.repilot",
                    "task_pilot_already_running: task ORB-1 is already held by a pilot run",
                ),
            ] {
                let mut event = audit::row(run, Some(tool), AuditEventStatus::Failure);
                event.job_run_id = Some(run.into());
                event.error_message = Some(message.into());
                orbit_core::app::audit::record_audit_event(fixture.runtime.stored(), &event)
                    .unwrap();
            }
            let server = fixture.server(false);
            let payload =
                json_ok(server.get("/api/audit/incidents?since=24h&workspace=ws_http_fixture"));
            let class_of = |run: &str| {
                payload["incidents"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|incident| incident["run_ids"] == json!([run]))
                    .unwrap()["class"]
                    .clone()
            };
            assert_eq!(class_of("quoted"), "unexpected");
            assert_eq!(class_of("refusal"), "expected");
            let summary =
                json_ok(server.get("/api/audit/summary?since=24h&workspace=ws_http_fixture"));
            assert_eq!(summary["failed_events_by_class"]["unexpected"], 1);
            assert_eq!(summary["failed_events_by_class"]["expected"], 1);
            let rows = summary["tool_call_failures_by_tool"].as_array().unwrap();
            let unexpected_of = |tool: &str| {
                rows.iter().find(|item| item["tool"] == tool).unwrap()["unexpected"].clone()
            };
            assert_eq!(unexpected_of("pilot.refresh"), 1);
            assert_eq!(unexpected_of("orbit.task.repilot"), 0);
        },
    );
}
