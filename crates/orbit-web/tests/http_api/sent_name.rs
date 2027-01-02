//! What a dashboard press leaves of the names the page sent with it: a name
//! Orbit matched stays in the audit row, any other is `unknown` there, and no
//! log line, audit row or stderr line holds its text.

use orbit_core::app::task;
use orbit_types::telemetry::AuditEvent;
use orbit_types::telemetry::incident::{FailureClass, classify};
use reqwest::blocking::Response;
use serde_json::{Value, json};
use std::fs;
use std::time::Duration;

use super::host_forward::{StubSsh, write_hosts};
use super::request_trace::{
    add_task, assert_absent, audit_rows, logged_server, logged_session, page_id, press,
    request_line,
};
use super::support::{Fixture, Server, isolated, json_ok};

const QUERY: &str = "workspace=ws_http_fixture&q=marker-query";

const TOOL: &str = "orbit.task.update";

/// Every word below that Orbit cannot match.
const MARKERS: [&str; 13] = [
    "marker-address",
    "marker-answer",
    "marker-author",
    "marker-check",
    "marker-decision",
    "marker-input",
    "marker-key",
    "marker-kind",
    "marker-name",
    "marker-note",
    "marker-query",
    "marker-tool",
    "marker-value",
];

/// The one row the press itself is owed, beside those of the calls it ran.
fn owed_row(fixture: &Fixture, id: &str) -> AuditEvent {
    let mut rows: Vec<AuditEvent> = audit_rows(fixture, id)
        .into_iter()
        .filter(|row| {
            row.command == "dashboard.operations"
                || matches!(
                    row.subcommand.as_deref(),
                    Some("decision_answer" | "next_step_run" | "comment")
                )
        })
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows.remove(0)
}

/// The press's row names its failure by `code` and the operation alone, in
/// words that Health › Incidents still reads as `class`.
fn assert_fixed_failure(row: &AuditEvent, code: &str, operation: &str, class: FailureClass) {
    let error = row.error_message.as_deref().unwrap();
    assert!(
        error.starts_with(&format!("{code}: {operation} ")),
        "{error}"
    );
    assert_eq!(classify(row), class, "{error}");
}

/// Press `path` as request `n` and check its status; the press's own row and
/// that row's arguments.
fn pressed(
    fixture: &Fixture,
    server: &Server,
    (n, path, body): (usize, &str, &Value),
    status: u16,
) -> (AuditEvent, Value) {
    let id = page_id(n);
    let response = press(server, "POST", &format!("{path}?{QUERY}"), &id, body);
    let actual = response.status().as_u16();
    let answer = response.text().unwrap();
    assert_eq!(actual, status, "request {n}: {answer}");
    request_line(fixture, &id);
    let row = owed_row(fixture, &id);
    let arguments = serde_json::from_str(row.arguments_json.as_deref().unwrap()).unwrap();
    (row, arguments)
}

/// Send each press to a host that does not answer.
fn fail_on_dead_host(fixture: &Fixture, paths: &[String], body: &Value) {
    write_hosts(fixture, &[("deadhost", "hm_deadhost", "dead-ssh", "HD")]);
    let stub = StubSsh::new(json!({"dead-ssh": {"exit": 255}}));
    let server = logged_server(fixture, "machine-a", Some(stub.bin()));
    for (n, path) in paths.iter().enumerate() {
        let id = page_id(900 + n);
        let path = path.replacen("/api/", "/api/on/deadhost/", 1);
        let failed: Response = server
            .request("POST", &format!("{path}?{QUERY}"))
            .header("origin", &server.origin)
            .header("x-orbit-trace-id", &id)
            .timeout(Duration::from_secs(40))
            .json(body)
            .send()
            .unwrap();
        assert!(failed.status().is_server_error(), "{path}: {failed:?}");
        request_line(fixture, &id);
    }
    assert_absent(fixture, &server, &MARKERS);
}

fn marked() -> Value {
    json!({
        "answer": "marker-answer",
        "author": "marker-author",
        "confirmation": "marker-value",
        "input": {"marker-input": "marker-value"},
        "kind": "marker-kind",
        "marker-key": "marker-value",
        "message": "A message.",
        "note": "marker-note",
        "tool": "marker-tool",
        "values": {"marker-name": "marker-value"},
    })
}

/// `marked` with some fields replaced.
fn marked_but(fields: Value) -> Value {
    let mut body = marked();
    for (name, value) in fields.as_object().unwrap() {
        body[name] = value.clone();
    }
    body
}

#[test]
fn a_denied_press_keeps_only_names_orbit_knows() {
    isolated(
        "sent_name::a_denied_press_keeps_only_names_orbit_knows",
        || {
            let fixture = Fixture::new();
            let task = super::task_next_step::run_blocked(&fixture, "Denied press");
            let asked = super::decisions::blocked_task_with_request(&fixture.runtime, "Asked").id;
            let server = logged_session(&fixture, "machine-a", None, false);
            let body = marked();
            let item = "/api/attention/items/att_notice_open_1/next/run";
            let kind = marked_but(json!({"kind": "notice_open"}));
            let step = format!("/api/tasks/{task}/next-steps/requeue/run");
            let page = "/api/plugins/acts/pages/overview/actions/run";
            let doctor = |check: &str| format!("/api/doctor/remediations/{check}/run");
            let unknown_tool = json!({"tool": "unknown"});
            for (n, path, body, target, expected) in [
                (
                    1,
                    step,
                    &body,
                    Some(task.as_str()),
                    json!({"step": "requeue", "tool": "unknown"}),
                ),
                (
                    2,
                    item.into(),
                    &body,
                    None,
                    json!({"kind": "unknown", "tool": "unknown"}),
                ),
                (
                    3,
                    item.into(),
                    &kind,
                    None,
                    json!({"kind": "notice_open", "tool": "unknown"}),
                ),
                (
                    4,
                    doctor("marker-check"),
                    &body,
                    Some("unknown"),
                    unknown_tool.clone(),
                ),
                (5, doctor("review"), &body, Some("review"), unknown_tool),
                (
                    6,
                    page.into(),
                    &body,
                    Some("acts"),
                    json!({"page": "overview", "tool": "unknown"}),
                ),
            ] {
                let (row, arguments) = pressed(&fixture, &server, (n, &path, body), 403);
                assert_eq!(arguments, expected, "{path}");
                if target.is_some() {
                    assert_eq!(row.target_id.as_deref(), target, "{path}");
                }
            }
            assert_eq!(request_line(&fixture, &page_id(1))["task_id"], task);
            // An address that has no ID's form, on two routes of one helper.
            for (n, press) in [(8, "next-steps/requeue/run"), (9, "requeue")] {
                let path = format!("/api/tasks/marker-address%20x/{press}");
                let (row, arguments) = pressed(&fixture, &server, (n, &path, &body), 403);
                assert_eq!(row.target_id.as_deref(), Some("unknown"), "{path}");
                assert_eq!(arguments, json!({}), "{path}");
            }
            // The decision is found before the session is judged.
            let answer = format!("/api/decisions/{asked}/answer");
            let (row, arguments) = pressed(&fixture, &server, (7, &answer, &body), 403);
            assert_eq!(arguments["decision_id"], asked, "{arguments}");
            assert!(arguments["answer"].is_null(), "{arguments}");
            assert_eq!(row.role, "human");
            assert_absent(&fixture, &server, &MARKERS);
        },
    );
}

#[test]
fn an_answer_or_comment_keeps_no_unmatched_name() {
    isolated(
        "sent_name::an_answer_or_comment_keeps_no_unmatched_name",
        || {
            let fixture = Fixture::new();
            let task = add_task(&fixture, "Commented", None);
            let asked = super::decisions::blocked_task_with_request(&fixture.runtime, "Asked").id;
            let server = logged_server(&fixture, "machine-a", None);
            let body = marked();
            let good = marked_but(json!({"answer": "dismiss"}));
            let answer = |id: &str| format!("/api/decisions/{id}/answer");
            let comment = |id: &str| format!("/api/tasks/{id}/comments");

            let (row, arguments) = pressed(
                &fixture,
                &server,
                (1, &answer("marker-decision"), &good),
                404,
            );
            assert_eq!(arguments["decision_id"], "unknown", "{arguments}");
            assert_fixed_failure(
                &row,
                "request_not_found",
                "decision.answer",
                FailureClass::Expected,
            );

            let (row, arguments) = pressed(&fixture, &server, (2, &answer(&asked), &body), 400);
            assert_eq!(arguments["decision_id"], asked, "{arguments}");
            assert_eq!(row.role, "human");
            assert_fixed_failure(
                &row,
                "answer_not_allowed",
                "decision.answer",
                FailureClass::Unexpected,
            );

            // An author of a class that may not answer: the person reads the
            // name in the answer, the row does not hold it.
            let reserved = marked_but(json!({"answer": "dismiss", "author": "hm_marker-author"}));
            let path = format!("{}?{QUERY}", answer(&asked));
            let id = page_id(6);
            let refused = press(&server, "POST", &path, &id, &reserved);
            assert_eq!(refused.status().as_u16(), 403);
            assert!(refused.text().unwrap().contains("hm_marker-author"));
            request_line(&fixture, &id);
            let row = owed_row(&fixture, &id);
            assert_fixed_failure(
                &row,
                "caller_not_allowed",
                "decision.answer",
                FailureClass::Denied,
            );

            let (row, arguments) = pressed(&fixture, &server, (3, &answer(&asked), &good), 200);
            assert_eq!(arguments["decision_id"], asked, "{arguments}");
            assert_eq!(arguments["answer"], "dismiss", "{arguments}");
            assert_eq!(row.role, "human");

            let (row, _) = pressed(&fixture, &server, (4, &comment("ORB-99999"), &body), 404);
            assert_eq!(row.role, "human");
            assert_fixed_failure(&row, "not_found", "task.comment", FailureClass::Expected);
            let (row, _) = pressed(&fixture, &server, (5, &comment(&task), &body), 200);
            assert_eq!(row.role, "human");
            // The records themselves keep the author.
            let comments = task::get_task_comments(fixture.runtime.stored(), &task).unwrap();
            assert_eq!(comments.last().unwrap().by, "marker-author");
            let decided =
                json_ok(server.get(&format!("/api/decisions/{asked}?workspace=ws_http_fixture")));
            assert_eq!(
                decided["resolution"]["answered_by"], "marker-author",
                "{decided}"
            );

            assert_absent(&fixture, &server, &MARKERS);
            fail_on_dead_host(&fixture, &[answer(&asked), comment(&task)], &body);
        },
    );
}

#[test]
fn a_list_answer_keeps_only_decisions_it_found() {
    isolated(
        "sent_name::a_list_answer_keeps_only_decisions_it_found",
        || {
            use super::listed_answer::{ask, assessed, delivering_locally, git, stored};
            let fixture = delivering_locally();
            fs::write(
                fixture.work.parent().unwrap().join(".gitignore"),
                ".orbit/\n",
            )
            .unwrap();
            git(&fixture, &["init", "-q", "-b", "main"]);
            git(&fixture, &["add", ".gitignore"]);
            git(&fixture, &["commit", "-q", "-m", "seed"]);
            let id = assessed(&fixture, "Listed");
            let request = ask(&fixture, &id);
            let list = |request: &str| {
                let version = stored(&fixture, &id).updated_at;
                json!({
                    "answer": "start_proposal",
                    "tasks": [{"id": id, "version": version, "request": request}],
                })
            };
            let path = "/api/tasks/answer";
            let marked = list("marker-decision");

            let agent = logged_session(&fixture, "machine-a", None, false);
            let (row, arguments) = pressed(&fixture, &agent, (1, path, &marked), 403);
            assert_eq!(row.target_id.unwrap_or_default(), "");
            assert_eq!(arguments, json!({}));
            assert_absent(&fixture, &agent, &MARKERS);

            let server = logged_server(&fixture, "machine-a", None);
            let (row, arguments) = pressed(&fixture, &server, (2, path, &marked), 200);
            assert_eq!(arguments["decision_id"], "unknown", "{arguments}");
            assert_fixed_failure(
                &row,
                "request_not_found",
                "task.answer_list",
                FailureClass::Expected,
            );
            let (_, arguments) = pressed(&fixture, &server, (3, path, &list(&request)), 200);
            assert_eq!(arguments["decision_id"], request, "{arguments}");
            assert_eq!(arguments["answer"], "approve", "{arguments}");
            assert_absent(&fixture, &server, &MARKERS);
            fail_on_dead_host(&fixture, &[path.to_string()], &marked);
        },
    );
}

#[test]
fn a_next_step_press_keeps_only_the_tool_its_step_calls() {
    isolated(
        "sent_name::a_next_step_press_keeps_only_the_tool_its_step_calls",
        || {
            let fixture = Fixture::new();
            let task = super::task_next_step::run_blocked(&fixture, "Pressed step");
            let server = logged_server(&fixture, "machine-a", None);
            let path = format!("/api/tasks/{task}/next-steps/requeue/run");
            let call = json!({"id": task, "status": "backlog"});
            let stale = marked_but(json!({"tool": TOOL}));
            let good = json!({
                "tool": TOOL, "input": call, "values": {}, "marker-key": "marker-value",
            });
            for (n, body, status, tool) in [
                (1, &marked(), 409, "unknown"),
                (2, &stale, 409, TOOL),
                (3, &good, 200, TOOL),
                (4, &good, 409, "unknown"),
            ] {
                let (row, arguments) = pressed(&fixture, &server, (n, &path, body), status);
                if status != 200 {
                    assert_fixed_failure(
                        &row,
                        "invalid_input",
                        "task.next_step_run",
                        FailureClass::Expected,
                    );
                }
                assert_eq!(arguments["tool"], tool, "request {n}: {arguments}");
                assert_eq!(arguments["step"], "requeue", "request {n}: {arguments}");
            }
            assert_absent(&fixture, &server, &MARKERS);
            fail_on_dead_host(&fixture, &[path], &marked());
        },
    );
}

#[test]
fn an_attention_press_keeps_only_the_kind_and_tool_of_its_item() {
    isolated(
        "sent_name::an_attention_press_keeps_only_the_kind_and_tool_of_its_item",
        || {
            let fixture = Fixture::new();
            let server = logged_server(&fixture, "machine-a", None);
            let notice = super::attention::post_warn_notice(&server, "Disk warning");
            let item = super::attention::attention_notice_item(&server, &notice).unwrap();
            let path = format!(
                "/api/attention/items/{}/next/run",
                item["id"].as_str().unwrap()
            );
            let call = &item["next"]["also"][0];
            let tool = call["tool"].as_str().unwrap();
            let with = |tool: &str, input: &Value, values: Value| {
                marked_but(json!({
                    "kind": "notice_open", "also": 0, "tool": tool, "input": input,
                    "values": values,
                }))
            };
            let marker = json!({"marker-name": "marker-value"});
            let input = &call["input"];
            for (n, body, status, kind, recorded) in [
                (1, marked(), 409, "unknown", "unknown"),
                (
                    2,
                    with("marker-tool", input, marker.clone()),
                    409,
                    "notice_open",
                    "unknown",
                ),
                (
                    3,
                    with(tool, &marker, marker.clone()),
                    409,
                    "notice_open",
                    tool,
                ),
                (
                    4,
                    with(tool, input, marker.clone()),
                    409,
                    "notice_open",
                    tool,
                ),
                (
                    5,
                    with(tool, input, json!({"reason": "cleared"})),
                    200,
                    "notice_open",
                    tool,
                ),
            ] {
                let (row, arguments) = pressed(&fixture, &server, (n, &path, &body), status);
                if status != 200 {
                    assert_fixed_failure(
                        &row,
                        "invalid_input",
                        "attention.next_run",
                        FailureClass::Expected,
                    );
                }
                let expected = json!({"kind": kind, "tool": recorded});
                assert_eq!(arguments, expected, "request {n}");
            }
            assert_absent(&fixture, &server, &MARKERS);
            fail_on_dead_host(&fixture, &[path], &marked());
        },
    );
}

#[test]
fn a_doctor_press_keeps_only_a_registered_check_and_its_tool() {
    isolated(
        "sent_name::a_doctor_press_keeps_only_a_registered_check_and_its_tool",
        || {
            let fixture = super::listed_answer::delivering_locally();
            fs::write(
                fixture.work.join("config.toml"),
                "[review]\ntiming = \"before_pr\"\n",
            )
            .unwrap();
            let server = logged_server(&fixture, "machine-a", None);
            let path = |check: &str| format!("/api/doctor/remediations/{check}/run");
            let card =
                json_ok(server.get("/api/doctor/remediations/review?workspace=ws_http_fixture"));
            let tool = card["tool"].as_str().unwrap();
            let stale = marked_but(json!({"tool": tool}));
            let good = marked_but(json!({"tool": tool, "input": card["input"]}));
            for (n, check, body, status, target, recorded) in [
                (1, "marker-check", &marked(), 409, "unknown", "unknown"),
                (2, "review", &marked(), 409, "review", "unknown"),
                (3, "review", &stale, 409, "review", tool),
                (4, "review", &good, 200, "review", tool),
            ] {
                let (row, arguments) = pressed(&fixture, &server, (n, &path(check), body), status);
                if status != 200 {
                    assert_fixed_failure(
                        &row,
                        "invalid_input",
                        "doctor.remediation_run",
                        FailureClass::Expected,
                    );
                }
                assert_eq!(row.target_id.as_deref(), Some(target), "request {n}");
                assert_eq!(arguments, json!({"tool": recorded}), "request {n}");
            }
            assert_absent(&fixture, &server, &MARKERS);
            fail_on_dead_host(&fixture, &[path("marker-check")], &marked());
        },
    );
}

#[test]
fn a_page_action_keeps_only_a_tool_of_its_plugin() {
    isolated(
        "sent_name::a_page_action_keeps_only_a_tool_of_its_plugin",
        || {
            let fixture = Fixture::new();
            let control = super::plugin_page_action::install(&fixture);
            let server = logged_server(&fixture, "machine-a", None);
            let path = "/api/plugins/acts/pages/overview/actions/run";
            let input = json!({"value": 1});
            let confirmed = super::plugin_page_action::confirmation(&server, input.clone());
            let good = marked_but(json!({
                "tool": "mutate", "input": input, "confirmation": confirmed,
            }));
            for (n, body, status, tool) in [
                (1, &marked(), 403, "unknown"),
                (
                    2,
                    &marked_but(json!({"tool": "other.marker-tool"})),
                    403,
                    "unknown",
                ),
                (
                    3,
                    &marked_but(json!({"tool": "acts.marker-tool"})),
                    403,
                    "unknown",
                ),
                (4, &marked_but(json!({"tool": "mutate"})), 403, "mutate"),
                (5, &good, 200, "mutate"),
                // The confirmation was spent.
                (6, &good, 403, "mutate"),
            ] {
                let (row, arguments) = pressed(&fixture, &server, (n, path, body), status);
                if status != 200 {
                    assert_fixed_failure(
                        &row,
                        "policy_denied",
                        "plugin.page_action",
                        FailureClass::Denied,
                    );
                }
                let expected = json!({"page": "overview", "tool": tool});
                assert_eq!(arguments, expected, "request {n}");
            }
            assert_absent(&fixture, &server, &MARKERS);
            fail_on_dead_host(&fixture, &[path.to_string()], &marked());

            // A tool that fails once it runs is still named. Its error repeats
            // the input to the person, not to the press's row; the tool's own
            // row is another record.
            fs::write(control.join("fail"), "").unwrap();
            let input = json!({"value": 1, "note": "marker-echo"});
            let confirmed = super::plugin_page_action::confirmation(&server, input.clone());
            let failing = json!({"tool": "mutate", "input": input, "confirmation": confirmed});
            let id = page_id(7);
            let failed = press(&server, "POST", &format!("{path}?{QUERY}"), &id, &failing);
            assert!(!failed.status().is_success(), "{failed:?}");
            assert!(failed.text().unwrap().contains("marker-echo"));
            let line = request_line(&fixture, &id).to_string();
            let row = owed_row(&fixture, &id);
            assert_fixed_failure(
                &row,
                "remote_tool_failed",
                "plugin.page_action",
                FailureClass::Unexpected,
            );
            let row = format!("{row:?}");
            for word in ["marker-echo", "marker-code"] {
                assert!(!row.contains(word), "{row}");
                assert!(!line.contains(word), "{line}");
            }
        },
    );
}
