use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_types::task::ExternalRef;
use orbit_types::task::TaskStatus;
use orbit_types::telemetry::AuditEventStatus;
use serde_json::json;

use super::support::{Fixture, Server, error_code, isolated, sent};

fn send_raw_json(server: &Server, path: &str, body: &str) -> reqwest::blocking::Response {
    sent(
        "POST",
        path,
        server
            .request("POST", path)
            .header("origin", &server.origin)
            .header("content-type", "application/json")
            .body(body.to_string()),
    )
}

fn dashboard_denials(
    fixture: &Fixture,
    operation: &str,
) -> Vec<orbit_types::telemetry::AuditEvent> {
    orbit_core::app::audit::list_audit_events_with_kind(
        fixture.runtime.stored(),
        None,
        None,
        Some(operation.into()),
        Some(AuditEventStatus::Denied),
        None,
        50,
    )
    .unwrap()
    .into_iter()
    .filter(|event| event.command == "dashboard.operations")
    .collect()
}

fn dashboard_audits_total(fixture: &Fixture) -> usize {
    orbit_core::app::audit::list_audit_events_with_kind(
        fixture.runtime.stored(),
        None,
        None,
        None,
        None,
        None,
        100,
    )
    .unwrap()
    .into_iter()
    .filter(|event| event.command == "dashboard.operations")
    .count()
}

fn task_mutation_audits(
    fixture: &Fixture,
    verb: &str,
    status: AuditEventStatus,
) -> Vec<orbit_types::telemetry::AuditEvent> {
    orbit_core::app::audit::list_audit_events(
        fixture.runtime.stored(),
        None,
        Some("task.mutation".into()),
        Some(status),
        None,
        50,
    )
    .unwrap()
    .into_iter()
    .filter(|event| event.subcommand.as_deref() == Some(verb))
    .collect()
}

fn blocked(fixture: &Fixture, title: &str) -> String {
    task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: title.into(),
            description: "recovery fixture".into(),
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

#[test]
fn recovery_routes_gate_and_requeue_and_settle_refusal() {
    isolated(
        "task_recovery::recovery_routes_gate_and_requeue_and_settle_refusal",
        || {
            let fixture = Fixture::new();
            let resume_id = blocked(&fixture, "resume me");
            let discard_id = blocked(&fixture, "discard me");
            let settle_id = blocked(&fixture, "settle me");
            let ws = "?workspace=ws_http_fixture";
            let requeue = |id: &str| format!("/api/tasks/{id}/requeue{ws}");
            let settle = |id: &str| format!("/api/tasks/{id}/settle-merged{ws}");

            // Without operator session: 403 with unchanged body plus one Denied
            // dashboard.operations row per refused request, and 403 before 400
            // on a malformed id.
            let anon = fixture.server(false);
            let denied_requeue = error_code(
                anon.send("POST", &requeue(&resume_id), json!({"reason":"x"})),
                403,
                "authorization_denied",
            );
            assert_eq!(denied_requeue["operation"], json!("task.requeue"));
            assert_eq!(denied_requeue["provenance"], json!("unknown"));
            assert!(
                denied_requeue["error"]
                    .as_str()
                    .is_some_and(|message| !message.is_empty()),
                "{denied_requeue}"
            );
            let denied_settle = error_code(
                anon.send("POST", &settle(&settle_id), json!({})),
                403,
                "authorization_denied",
            );
            assert_eq!(denied_settle["operation"], json!("task.settle_merged"));
            assert_eq!(denied_settle["provenance"], json!("unknown"));
            assert!(
                denied_settle["error"]
                    .as_str()
                    .is_some_and(|message| !message.is_empty()),
                "{denied_settle}"
            );
            let bad_id_requeue = error_code(
                anon.send("POST", &requeue("bad!id"), json!({"reason":"x"})),
                403,
                "authorization_denied",
            );
            assert_eq!(bad_id_requeue["operation"], json!("task.requeue"));
            assert_eq!(bad_id_requeue["provenance"], json!("unknown"));
            let bad_id_settle = error_code(
                anon.send("POST", &settle("bad!id"), json!({})),
                403,
                "authorization_denied",
            );
            assert_eq!(bad_id_settle["operation"], json!("task.settle_merged"));
            assert_eq!(bad_id_settle["provenance"], json!("unknown"));

            let requeue_denials = dashboard_denials(&fixture, "task.requeue");
            assert_eq!(requeue_denials.len(), 2, "{requeue_denials:?}");
            assert!(
                requeue_denials
                    .iter()
                    .any(|row| row.target_id.as_deref() == Some(resume_id.as_str()))
            );
            assert!(
                requeue_denials
                    .iter()
                    .any(|row| row.target_id.as_deref() == Some("unknown"))
            );
            assert!(
                requeue_denials
                    .iter()
                    .all(|row| row.error_message.is_some())
            );
            let settle_denials = dashboard_denials(&fixture, "task.settle_merged");
            assert_eq!(settle_denials.len(), 2, "{settle_denials:?}");
            assert!(
                settle_denials
                    .iter()
                    .any(|row| row.target_id.as_deref() == Some(settle_id.as_str()))
            );
            assert!(
                settle_denials
                    .iter()
                    .any(|row| row.target_id.as_deref() == Some("unknown"))
            );
            assert!(settle_denials.iter().all(|row| row.error_message.is_some()));
            assert!(task_mutation_audits(&fixture, "requeue", AuditEventStatus::Denied).is_empty());
            assert!(
                task_mutation_audits(&fixture, "settle_merged", AuditEventStatus::Denied)
                    .is_empty()
            );
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &resume_id)
                    .unwrap()
                    .status,
                TaskStatus::Blocked
            );

            let dashboard_audits_before_operator = dashboard_audits_total(&fixture);
            let operator = fixture.server(true);
            // Operator still gets 400 on a malformed id.
            assert_eq!(
                operator
                    .send("POST", &requeue("bad!id"), json!({"reason":"x"}))
                    .status()
                    .as_u16(),
                400
            );
            assert_eq!(
                operator
                    .send("POST", &settle("bad!id"), json!({}))
                    .status()
                    .as_u16(),
                400
            );
            // Missing reason.
            error_code(
                operator.send("POST", &requeue(&resume_id), json!({})),
                400,
                "requeue_reason_required",
            );
            // Resume keeping candidate (none recorded: next run fresh, still requeues).
            let resp = operator.send(
                "POST",
                &requeue(&resume_id),
                json!({"reason":"operator verified fix","discard_candidate":false}),
            );
            assert_eq!(resp.status().as_u16(), 200);
            let task = task::get_task(fixture.runtime.stored(), &resume_id).unwrap();
            assert_eq!(task.status, TaskStatus::Backlog);
            let history = task::get_task_history(fixture.runtime.stored(), &resume_id).unwrap();
            assert!(
                history.iter().any(|e| e.by == "dashboard"
                    && e.event == "operator_requeued"
                    && e.note
                        .as_deref()
                        .unwrap_or_default()
                        .contains("operator verified fix")),
                "history should name dashboard and reason: {history:?}"
            );
            // Discard path.
            let body: serde_json::Value = operator
                .send(
                    "POST",
                    &requeue(&discard_id),
                    json!({"reason":"start over","discard_candidate":true}),
                )
                .json()
                .unwrap();
            assert_eq!(body["candidate_discarded"], json!(true));
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &discard_id)
                    .unwrap()
                    .status,
                TaskStatus::Backlog
            );
            let history = task::get_task_history(fixture.runtime.stored(), &discard_id).unwrap();
            assert!(history.iter().any(|e| e.by == "dashboard"));

            // Settle on unmerged/no-PR task: typed refusal, unchanged.
            let payload = error_code(
                operator.send("POST", &settle(&settle_id), json!({})),
                409,
                "settle_merged_refused",
            );
            assert!(
                payload["error"]
                    .as_str()
                    .unwrap()
                    .contains("does not settle")
            );
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &settle_id)
                    .unwrap()
                    .status,
                TaskStatus::Blocked
            );
            // Operator path keeps task.mutation audit rows (success and failure)
            // and writes no additional dashboard.operations rows.
            assert_eq!(
                task_mutation_audits(&fixture, "requeue", AuditEventStatus::Failure).len(),
                1
            );
            assert_eq!(
                task_mutation_audits(&fixture, "requeue", AuditEventStatus::Success).len(),
                2
            );
            assert_eq!(
                task_mutation_audits(&fixture, "settle_merged", AuditEventStatus::Failure).len(),
                1
            );
            assert_eq!(
                dashboard_audits_total(&fixture),
                dashboard_audits_before_operator
            );
        },
    );
}

#[test]
fn malformed_requeue_bodies_are_authorized_before_json_rejection() {
    isolated(
        "task_recovery::malformed_requeue_bodies_are_authorized_before_json_rejection",
        || {
            let fixture = Fixture::new();
            let id = blocked(&fixture, "malformed requeue body");
            let path = format!("/api/tasks/{id}/requeue?workspace=ws_http_fixture");
            let cases = [
                ("{", "malformed JSON"),
                (r#"{"discard_candidate":"yes"}"#, "wrong field type"),
            ];

            let anon = fixture.server(false);
            for (body, case) in cases {
                let before = dashboard_denials(&fixture, "task.requeue").len();
                let denied = error_code(
                    send_raw_json(&anon, &path, body),
                    403,
                    "authorization_denied",
                );
                assert_eq!(
                    denied["operation"],
                    json!("task.requeue"),
                    "{case}: {denied}"
                );
                let rows = dashboard_denials(&fixture, "task.requeue");
                assert_eq!(rows.len(), before + 1, "{case}: {rows:?}");
                assert_eq!(rows.last().unwrap().target_id.as_deref(), Some(id.as_str()));
                assert!(rows.last().unwrap().error_message.is_some());
            }
            assert_eq!(dashboard_denials(&fixture, "task.requeue").len(), 2);
            assert!(task_mutation_audits(&fixture, "requeue", AuditEventStatus::Denied).is_empty());

            let operator = fixture.server(true);
            for (body, case) in cases {
                let before = dashboard_denials(&fixture, "task.requeue").len();
                assert_eq!(
                    send_raw_json(&operator, &path, body).status().as_u16(),
                    400,
                    "{case}"
                );
                assert_eq!(
                    dashboard_denials(&fixture, "task.requeue").len(),
                    before,
                    "operator {case} added a Denied dashboard.operations row"
                );
            }
        },
    );
}

#[cfg(unix)]
#[test]
fn settle_merged_settles_only_when_pr_merged() {
    isolated(
        "task_recovery::settle_merged_settles_only_when_pr_merged",
        || {
            let fixture = Fixture::new();
            let mk = |title: &str, pr: u64| {
                task::add_task(
                    &fixture.runtime,
                    TaskAddParams {
                        title: title.into(),
                        description: "settle fixture".into(),
                        status: Some(TaskStatus::Blocked),
                        external_refs: vec![ExternalRef::github_pr(pr.to_string()).unwrap()],
                        ..Default::default()
                    },
                )
                .unwrap()
                .id
            };
            let merged_id = mk("merged", 42);
            let open_id = mk("open", 43);
            // Stub `gh`: PR 42 merged, PR 43 open, login orbit-bot.
            let bin = fixture.path("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let script = format!(
                "#!/bin/sh\ncase \"$*\" in\n*\"api user\"*) echo orbit-bot ;;\n*\"pr view 42\"*) cat <<'JSON'\n{{\"number\":42,\"url\":\"https://github.com/owner/repository/pull/42\",\"state\":\"MERGED\",\"mergedAt\":\"2026-11-20T02:41:33Z\",\"headRefName\":\"orbit/{merged_id}-47642870\",\"baseRefName\":\"agent-main\",\"headRefOid\":\"9b4c1e0f2d3a4b5c6d7e8f9091a2b3c4d5e6f708\",\"body\":\"Delivers {merged_id}.\",\"author\":{{\"login\":\"orbit-bot\"}},\"mergeCommit\":{{\"oid\":\"03f7af7d6a1b2c3d4e5f60718293a4b5c6d7e8f9\"}},\"statusCheckRollup\":[]}}\nJSON\n;;\n*\"pr view 43\"*) cat <<'JSON'\n{{\"number\":43,\"state\":\"OPEN\",\"headRefName\":\"orbit/{open_id}-47642870\",\"baseRefName\":\"agent-main\",\"body\":\"Delivers {open_id}.\",\"author\":{{\"login\":\"orbit-bot\"}}}}\nJSON\n;;\n*) echo '[]' ;;\nesac\n"
            );
            std::fs::write(bin.join("gh"), script).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            let operator = fixture.server_with_path(true, &bin);
            let ws = "?workspace=ws_http_fixture";
            let settle = |id: &str| format!("/api/tasks/{id}/settle-merged{ws}");
            let payload = error_code(
                operator.send("POST", &settle(&open_id), json!({})),
                409,
                "settle_merged_refused",
            );
            assert!(
                payload["error"]
                    .as_str()
                    .unwrap()
                    .contains("does not settle")
            );
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &open_id)
                    .unwrap()
                    .status,
                TaskStatus::Blocked
            );
            let body: serde_json::Value = operator
                .send("POST", &settle(&merged_id), json!({}))
                .json()
                .unwrap();
            assert_eq!(body["status"], json!("done"));
            assert_eq!(body["pr_number"], json!(42));
            assert_eq!(
                body["merge_commit"],
                json!("03f7af7d6a1b2c3d4e5f60718293a4b5c6d7e8f9")
            );
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &merged_id)
                    .unwrap()
                    .status,
                TaskStatus::Done
            );
            let history = task::get_task_history(fixture.runtime.stored(), &merged_id).unwrap();
            assert!(
                history.iter().any(|e| e.by == "dashboard"),
                "settle history names dashboard: {history:?}"
            );
            assert_eq!(
                task_mutation_audits(&fixture, "settle_merged", AuditEventStatus::Failure).len(),
                1
            );
            assert_eq!(
                task_mutation_audits(&fixture, "settle_merged", AuditEventStatus::Success).len(),
                1
            );
            assert_eq!(dashboard_audits_total(&fixture), 0);
        },
    );
}

/// Which pull requests wait only for a person is judged in core; the route says
/// so with the time of the read, and a task it does not know is no answer.
#[test]
fn the_awaited_approval_read_says_when_it_looked() {
    isolated(
        "task_recovery::the_awaited_approval_read_says_when_it_looked",
        || {
            let fixture = Fixture::new();
            let id = blocked(&fixture, "Waits for nobody");
            let server = fixture.server(false);
            let read =
                super::support::json_ok(server.get(&format!("/api/tasks/{id}/awaited-approval")));
            assert_eq!(read["awaited"], json!(null), "{read}");
            assert!(read["checked_at"].is_string(), "{read}");
            // A card opened again soon after shares the answer and its time.
            let again =
                super::support::json_ok(server.get(&format!("/api/tasks/{id}/awaited-approval")));
            assert_eq!(again["checked_at"], read["checked_at"], "{again}");
            error_code(
                server.get("/api/tasks/ORB-99999/awaited-approval"),
                404,
                "task_not_found",
            );
        },
    );
}
