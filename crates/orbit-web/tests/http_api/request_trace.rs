//! One trace ID for each request: in the answer, in the log line of every host
//! the request reached, and in the audit rows of what it did.

use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
use orbit_types::task::TaskStatus;
use orbit_types::telemetry::AuditEvent;
use reqwest::blocking::Response;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::guards::{body, concrete, registered_paths, write_methods};
use super::host_forward::{StubSsh, port, write_hosts};
use super::support::{
    Fixture, PRESS_TOKEN_HEADER, REQUEST_LOG, Server, error_code, isolated, json_ok,
};

const WS: &str = "?workspace=ws_http_fixture";

const HEADER: &str = "x-orbit-trace-id";

/// Words that only the page sends in a next-step press.
const NEXT_STEP_MARKERS: [&str; 5] = [
    "marker-step",
    "marker-tool",
    "marker-key",
    "marker-name",
    "marker-value",
];

/// The `n`th ID a page might send.
pub(super) fn page_id(n: usize) -> String {
    format!("tr_{n:024x}")
}

fn is_trace_id(id: &str) -> bool {
    id.strip_prefix("tr_").is_some_and(|digits| {
        digits.len() == 24
            && digits
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// A dashboard that logs as the program does, on a machine named `host`. It is
/// the operator's own launch, so it names no agent.
pub(super) fn logged_server(fixture: &Fixture, host: &str, bin: Option<&Path>) -> Server {
    logged_session(fixture, host, bin, true)
}

/// [`logged_server`], with or without the operator session.
pub(super) fn logged_session(
    fixture: &Fixture,
    host: &str,
    bin: Option<&Path>,
    operator: bool,
) -> Server {
    let home = fixture.path(".orbit");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("config.toml"),
        format!("[machine]\nname = \"{host}\"\n"),
    )
    .unwrap();
    let env = [
        (REQUEST_LOG, OsStr::new("1")),
        ("ORBIT_AGENT_NAME", OsStr::new("")),
        ("ORBIT_AGENT_MODEL", OsStr::new("")),
    ];
    match bin {
        Some(bin) => fixture.server_with_path_envs(operator, bin, &env),
        None => fixture.server_with_envs(operator, &env),
    }
}

fn log_path(fixture: &Fixture) -> PathBuf {
    fixture.path(".orbit/state/logs/orbit.jsonl")
}

fn lines(fixture: &Fixture) -> Vec<Value> {
    fs::read_to_string(log_path(fixture))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn lines_of(fixture: &Fixture, id: &str) -> Vec<Value> {
    lines(fixture)
        .into_iter()
        .filter(|line| line["trace_id"] == id)
        .collect()
}

/// The request line of `id`. The feed is written by a worker thread, so this
/// waits for it.
pub(super) fn request_line(fixture: &Fixture, id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let found = lines_of(fixture, id)
            .into_iter()
            .find(|line| line["target"] == "orbit.http");
        if let Some(line) = found {
            return line;
        }
        assert!(Instant::now() < deadline, "no request line for {id}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn press(server: &Server, method: &str, path: &str, id: &str, body: &Value) -> Response {
    server
        .request(method, path)
        .header("origin", &server.origin)
        .header(HEADER, id)
        .json(body)
        .send()
        .unwrap()
}

fn header_id(response: &Response) -> String {
    response.headers()[HEADER].to_str().unwrap().to_string()
}

pub(super) fn add_task(fixture: &Fixture, title: &str, crew: Option<&str>) -> String {
    task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: title.into(),
            crew: crew.map(str::to_string),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string()
}

pub(super) fn audit_rows(fixture: &Fixture, id: &str) -> Vec<AuditEvent> {
    orbit_core::app::audit::list_audit_events(fixture.runtime.stored(), None, None, None, None, 200)
        .unwrap()
        .into_iter()
        .filter(|row| row.trace_id.as_deref() == Some(id))
        .collect()
}

/// Every place a request could leave its words: the log files, stderr and the
/// audit store, as the bytes on disk.
fn traces_on_disk(fixture: &Fixture, server: &Server) -> Vec<(String, Vec<u8>)> {
    let mut found = vec![("stderr".to_string(), server.output().into_bytes())];
    let audit = orbit_config::resolved_audit_db_path(
        &orbit_common::Env::capture(),
        &orbit_config::ConfigRoots::global_only(&fixture.global),
    )
    .unwrap();
    assert!(audit.is_file(), "the audit store exists");
    let name = audit.file_name().unwrap().to_str().unwrap().to_string();
    for (dir, prefix) in [
        (log_path(fixture).parent().unwrap().to_path_buf(), ""),
        (audit.parent().unwrap().to_path_buf(), name.as_str()),
    ] {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let file = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_file() && file.starts_with(prefix) {
                found.push((file, fs::read(&path).unwrap()));
            }
        }
    }
    found
}

pub(super) fn assert_absent(fixture: &Fixture, server: &Server, words: &[&str]) {
    for (place, bytes) in traces_on_disk(fixture, server) {
        for word in words {
            assert!(
                !bytes
                    .windows(word.len())
                    .any(|window| window == word.as_bytes()),
                "`{word}` was written to {place}"
            );
        }
    }
}

#[test]
fn a_forwarded_press_is_followed_by_one_id_over_both_hosts() {
    isolated(
        "request_trace::a_forwarded_press_is_followed_by_one_id_over_both_hosts",
        || {
            let b = Fixture::host("hostb", "HB")
                .with_workspace_config("\n[crews.dk]\nkind = \"human\"\n");
            if !b.has_forward_socket() {
                return;
            }
            let holder = add_task(&b, "Withdraw the design", Some("dk"));
            let target = add_task(&b, "Design part one", None);
            let raised = orbit_core::adapter::tool_execution::run_tool(
                &b.runtime,
                "orbit.decision.raise",
                json!({
                    "model": "codex",
                    "task_id": holder,
                    "question": "Withdraw the design?",
                    "options": [
                        {"label": "Withdraw it", "consequence": "The design ends.",
                         "recommended": true, "acts": [
                            {"kind": "orbit", "tool": "orbit.task.update",
                             "input": {"id": target, "status": "rejected"},
                             "reason": "Another proposal replaced it."}]},
                        {"label": "Leave it", "consequence": "The task stays queued."},
                    ],
                }),
            )
            .unwrap();
            let request = raised["id"].as_str().unwrap();

            let a = Fixture::new();
            let mut b_server = logged_server(&b, "machine-b", None);
            write_hosts(&a, &[("hostb", &b.machine_id(), "hostb-ssh", "HB")]);
            let stub = StubSsh::new(json!({"hostb-ssh": {"attach": port(&b_server)}}));
            let mut a_server = logged_server(&a, "machine-a", Some(stub.bin()));

            // The caller names another source, which changes nothing.
            let id = page_id(1);
            let response = a_server
                .request(
                    "POST",
                    &format!("/api/on/hostb/decisions/{request}/answer{WS}"),
                )
                .header("origin", &a_server.origin)
                .header(HEADER, &id)
                .header("x-orbit-source", "cli")
                .json(&json!({"answer": "1"}))
                .send()
                .unwrap();
            assert_eq!(header_id(&response), id);
            let pressed = json_ok(response);
            let applied = &pressed["request"]["resolution"]["act_apply"]["rows"][0];
            assert_eq!(applied["state"], "applied", "{pressed}");

            for (fixture, host, route, forward_host) in [
                (
                    &a,
                    "machine-a",
                    "/api/on/{host}/decisions/{id}/answer",
                    json!("hostb"),
                ),
                (&b, "machine-b", "/api/decisions/{id}/answer", Value::Null),
            ] {
                let line = request_line(fixture, &id);
                assert_eq!(line["host"], host, "{line}");
                assert_eq!(line["level"], "INFO", "{line}");
                let fields = &line["fields"];
                assert_eq!(fields["route"], route, "{line}");
                assert_eq!(fields["action"], "choose_first_option", "{line}");
                assert_eq!(fields["status"], 200, "{line}");
                assert_eq!(fields["forward_host"], forward_host, "{line}");
                for line in lines_of(fixture, &id) {
                    assert_eq!(line["source"], "dashboard", "{line}");
                }
            }

            // The answer's own row and the row of the call it ran.
            let rows = audit_rows(&b, &id);
            assert!(
                rows.iter()
                    .any(|row| row.tool_name.as_deref() == Some("orbit.task.update")),
                "{rows:?}"
            );
            assert!(
                rows.iter()
                    .any(|row| row.tool_name.as_deref() != Some("orbit.task.update")
                        && row.target_id.as_deref() != Some(target.as_str())),
                "{rows:?}"
            );

            // A line that follows from a press keeps its ID and source.
            let id = page_id(2);
            let report = json!({"body": "A friction", "source": "cli"});
            let path = format!("/api/on/hostb/frictions{WS}");
            json_ok(press(
                &a_server,
                "POST",
                &path,
                &id,
                &json!({"body": "A friction"}),
            ));
            request_line(&b, &id);
            let reported: Vec<Value> = lines_of(&b, &id)
                .into_iter()
                .filter(|line| line["target"] == "orbit.friction.reported")
                .collect();
            assert_eq!(reported.len(), 1, "{reported:?}");
            assert_eq!(reported[0]["source"], "dashboard");
            assert_eq!(reported[0]["host"], "machine-b");
            let id = page_id(3);
            let _ = press(&a_server, "POST", &path, &id, &report);
            for fixture in [&a, &b] {
                assert_eq!(request_line(fixture, &id)["source"], "dashboard");
            }

            // A read over the limit and a read that failed leave one line each.
            let stopped = b_server.pid() as libc::pid_t;
            // SAFETY: signalling this fixture's own direct child.
            unsafe { libc::kill(stopped, libc::SIGSTOP) };
            let wake = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(5_400));
                // SAFETY: as above; the child is not reaped before the join.
                unsafe { libc::kill(stopped, libc::SIGCONT) };
            });
            let slow = page_id(4);
            let answer = a_server
                .request("GET", &format!("/api/on/hostb/tasks{WS}"))
                .header(HEADER, &slow)
                .timeout(Duration::from_secs(40))
                .send()
                .unwrap();
            wake.join().unwrap();
            let status = answer.status();
            assert!(status.is_success(), "{status}: {}", answer.text().unwrap());
            let line = request_line(&a, &slow);
            assert_eq!(line["level"], "WARN", "{line}");
            assert_eq!(
                line["message"], "GET /api/on/{host}/{*rest}: slow",
                "{line}"
            );
            assert!(
                line["fields"]["duration_ms"].as_u64() > Some(5_000),
                "{line}"
            );
            assert!(line["fields"].get("action").is_none(), "{line}");

            assert!(b_server.terminate().success());
            let failed = page_id(5);
            let answer = a_server
                .request("GET", &format!("/api/on/hostb/tasks{WS}"))
                .header(HEADER, &failed)
                .timeout(Duration::from_secs(40))
                .send()
                .unwrap();
            assert!(answer.status().is_server_error());
            let status = answer.status().as_u16();
            let answer: Value = answer.json().unwrap();
            assert_eq!(answer["trace_id"], failed, "{answer}");
            let line = request_line(&a, &failed);
            assert_eq!(line["level"], "WARN", "{line}");
            assert_eq!(line["fields"]["status"], status, "{line}");
            assert_eq!(line["fields"]["code"], answer["code"], "{line}");
            for id in [&slow, &failed] {
                let requests = lines_of(&a, id)
                    .iter()
                    .filter(|line| line["target"] == "orbit.http")
                    .count();
                assert_eq!(requests, 1);
            }
            assert!(a_server.terminate().success());
        },
    );
}

/// A new write route fails here until it has a name of its own.
#[test]
fn every_write_route_has_its_own_action() {
    isolated(
        "request_trace::every_write_route_has_its_own_action",
        || {
            let fixture = Fixture::new();
            let task = add_task(&fixture, "Named in a line", None);
            let server = logged_server(&fixture, "machine-a", None);
            let refused = |method: &str, path: &str, id: &str, body: &Value| {
                // No press token, so nothing below changes anything.
                let status = server
                    .unenrolled_request(method, path)
                    .header("origin", &server.origin)
                    .header(HEADER, id)
                    .json(body)
                    .send()
                    .unwrap()
                    .status();
                assert!(status.is_client_error(), "{method} {path}: {status}");
            };

            let mut sent = Vec::new();
            for path in registered_paths() {
                let uri = format!("/api{}{WS}", concrete(path, &task));
                for method in write_methods(&server, path, &uri) {
                    let id = page_id(sent.len() + 1);
                    refused(&method, &uri, &id, &body(path));
                    sent.push((method, path, id));
                }
            }
            let mut names: BTreeMap<String, String> = BTreeMap::new();
            let mut reads = Vec::new();
            for (method, path, id) in &sent {
                // The one unsafe method that only reads, and the forwarder, whose
                // line names the write it forwards.
                if *path == "/plugins/{namespace}/pages/{page}/call" {
                    reads.push(id);
                    continue;
                }
                let line = request_line(&fixture, id);
                let fields = &line["fields"];
                let action = fields["action"].as_str().unwrap_or_default();
                let message = line["message"].as_str().unwrap();
                assert_eq!(line["level"], "WARN", "{line}");
                assert_eq!(fields["method"], method.as_str(), "{line}");
                assert!(message.ends_with(": refused"), "{line}");
                if path.starts_with("/on") {
                    let expected = if method == "POST" {
                        "create_task"
                    } else {
                        "other_write"
                    };
                    assert_eq!(action, expected, "{line}");
                    continue;
                }
                assert_eq!(fields["route"], format!("/api{path}"), "{line}");
                assert_ne!(action, "other_write", "{method} {path} has no name");
                assert!(
                    action
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte == b'_'),
                    "{line}"
                );
                assert!(
                    message.starts_with(|first: char| first.is_ascii_uppercase()),
                    "{line}"
                );
                let words = message.replace(&format!(" {task}"), "");
                for name in [action.to_string(), words] {
                    let here = format!("{method} {path}");
                    if let Some(other) = names.insert(name.clone(), here) {
                        panic!("`{name}` names {method} {path} and {other}");
                    }
                }
            }
            assert!(names.len() > 100, "the table ran: {}", names.len());

            // Buttons that share a route, and text that is no button.
            let forged = "approve everything";
            let patch = format!("/api/tasks/{task}{WS}");
            let answer = format!("/api/decisions/{task}/answer{WS}");
            let rows = [
                (
                    "POST",
                    format!("/api/tasks/{task}/approve{WS}"),
                    json!({}),
                    "approve_task",
                    format!("Approve task {task}: refused"),
                ),
                (
                    "PATCH",
                    patch.clone(),
                    json!({"status": "backlog"}),
                    "move_task_to_backlog",
                    format!("Move task {task} to backlog: refused"),
                ),
                (
                    "PATCH",
                    patch.clone(),
                    json!({"title": "A title"}),
                    "edit_task",
                    format!("Edit task {task}: refused"),
                ),
                (
                    "POST",
                    answer.clone(),
                    json!({"answer": "approve"}),
                    "approve_decision",
                    "Approve a decision: refused".into(),
                ),
                (
                    "POST",
                    answer.clone(),
                    json!({"answer": "reject"}),
                    "reject_decision",
                    "Reject a decision: refused".into(),
                ),
                (
                    "POST",
                    format!("/api/routines/clock{WS}"),
                    json!({"action": "enable"}),
                    "start_clock",
                    "Start the clock: refused".into(),
                ),
                (
                    "PATCH",
                    patch,
                    json!({"status": forged}),
                    "set_task_status",
                    format!("Set the status of task {task}: refused"),
                ),
                (
                    "POST",
                    answer,
                    json!({"answer": forged, "action": forged}),
                    "answer_decision",
                    "Answer a decision: refused".into(),
                ),
                (
                    "POST",
                    format!("/api/{}{WS}", forged.replace(' ', "-")),
                    json!({"action": forged}),
                    "other_write",
                    "Other write: refused".into(),
                ),
            ];
            for (n, (method, path, body, action, message)) in rows.iter().enumerate() {
                let id = page_id(10_000 + n);
                refused(method, path, &id, body);
                let line = request_line(&fixture, &id);
                assert_eq!(line["fields"]["action"], *action, "{line}");
                assert_eq!(line["message"], message.as_str(), "{line}");
            }
            for id in reads {
                assert!(lines_of(&fixture, id).is_empty());
            }
            assert_absent(&fixture, &server, &[forged, "approve-everything"]);
        },
    );
}

#[test]
fn each_refusal_and_success_leaves_one_line_and_fast_reads_none() {
    isolated(
        "request_trace::each_refusal_and_success_leaves_one_line_and_fast_reads_none",
        || {
            let fixture = Fixture::new();
            let task = add_task(&fixture, "Pressed", None);
            let server = logged_server(&fixture, "machine-a", None);
            let comment = format!("/api/tasks/{task}/comments{WS}");
            let message = json!({"message": "A comment"});

            // Quiet: a healthy read and a stream.
            let read = server.get(&format!("/api/tasks{WS}"));
            let read_id = header_id(&read);
            assert!(read.status().is_success() && is_trace_id(&read_id));
            let stream = server.get("/api/log/stream?from=0");
            assert_eq!(stream.headers()["content-type"], "text/event-stream");
            let stream_id = header_id(&stream);
            drop(stream);

            let gate = server
                .unenrolled_request("POST", &comment)
                .header("origin", &server.origin)
                .json(&message)
                .send()
                .unwrap();
            let origin = server
                .request("POST", &comment)
                .header("origin", "https://attacker.example")
                .json(&message)
                .send()
                .unwrap();
            let handler = server.send(
                "POST",
                &format!("/api/decisions/missing/answer{WS}"),
                json!({"answer": "approve"}),
            );
            for (response, status, code, route) in [
                (
                    gate,
                    403,
                    "press_token_required",
                    "/api/tasks/{id}/comments",
                ),
                (
                    origin,
                    403,
                    "cross_origin_refused",
                    "/api/tasks/{id}/comments",
                ),
                (
                    handler,
                    404,
                    "request_not_found",
                    "/api/decisions/{id}/answer",
                ),
            ] {
                let id = header_id(&response);
                assert!(is_trace_id(&id), "{id}");
                let answer = error_code(response, status, code);
                assert_eq!(answer["trace_id"], id, "{answer}");
                let line = request_line(&fixture, &id);
                assert_eq!(line["level"], "WARN", "{line}");
                assert_eq!(line["source"], "dashboard", "{line}");
                let fields = &line["fields"];
                assert_eq!(fields["method"], "POST", "{line}");
                assert_eq!(fields["route"], route, "{line}");
                assert_eq!(fields["status"], status, "{line}");
                assert_eq!(fields["code"], code, "{line}");
                let requests = lines_of(&fixture, &id)
                    .iter()
                    .filter(|line| line["target"] == "orbit.http")
                    .count();
                assert_eq!(requests, 1);
            }

            let id = page_id(1);
            json_ok(press(&server, "POST", &comment, &id, &message));
            let line = request_line(&fixture, &id);
            assert_eq!(line["level"], "INFO", "{line}");
            assert_eq!(line["task_id"], task, "{line}");
            assert_eq!(
                line["message"],
                format!("Comment on task {task}: done"),
                "{line}"
            );
            assert!(!audit_rows(&fixture, &id).is_empty(), "the write's row");
            let allowed = BTreeSet::from([
                "action",
                "method",
                "route",
                "status",
                "code",
                "duration_ms",
                "forward_host",
                "aborted",
            ]);
            for line in lines(&fixture)
                .iter()
                .filter(|line| line["target"] == "orbit.http")
            {
                for field in line["fields"].as_object().unwrap().keys() {
                    assert!(allowed.contains(field.as_str()), "{line}");
                }
            }

            // The lines above were written after the quiet requests ended.
            for id in [read_id, stream_id] {
                assert!(lines_of(&fixture, &id).is_empty(), "{id} left a line");
            }

            // An ID of another form is replaced, and its text goes nowhere.
            let marker = "feedfacefeedface";
            let overlong = format!("tr_{}", marker.repeat(40));
            let upper = format!("tr_{}", "FEEDFACEFEEDFACEFEEDFACE");
            for (n, sent) in [
                format!("tr_{marker}"),
                overlong,
                upper,
                format!("tr_{marker}feedfacg"),
                format!("{marker}feedfacefee"),
                format!("tr_{marker}feedface approve"),
            ]
            .iter()
            .enumerate()
            {
                let accepted = press(&server, "POST", &comment, sent, &message);
                let accepted_id = header_id(&accepted);
                json_ok(accepted);
                let refused = press(&server, "POST", "/api/nowhere", sent, &message);
                let refused_id = header_id(&refused);
                let answer: Value = refused.json().unwrap();
                assert_eq!(answer["trace_id"], refused_id, "row {n}");
                for id in [accepted_id, refused_id] {
                    assert!(is_trace_id(&id), "row {n}: {id}");
                    request_line(&fixture, &id);
                }
            }
            assert_absent(&fixture, &server, &[marker, "FEEDFACEFEEDFACE", "feedfacg"]);
        },
    );
}

#[test]
fn a_refused_decision_press_names_the_task_it_was_about() {
    isolated(
        "request_trace::a_refused_decision_press_names_the_task_it_was_about",
        || {
            let fixture = Fixture::new();
            let asked = super::decisions::blocked_task_with_request(&fixture.runtime, "Asked");
            let server = logged_server(&fixture, "machine-a", None);
            let path = format!("/api/decisions/{}/answer{WS}", asked.id);
            let refused = press(
                &server,
                "POST",
                &path,
                &page_id(1),
                &json!({"answer": "not-a-choice"}),
            );
            assert_eq!(refused.status().as_u16(), 400);
            let line = request_line(&fixture, &page_id(1));
            assert_eq!(line["task_id"], asked.task_id, "{line}");
        },
    );
}

/// The step and tool that the one row of a next-step press records.
fn recorded_next_step(fixture: &Fixture, id: &str) -> (String, String) {
    let rows = audit_rows(fixture, id);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let recorded: Value = serde_json::from_str(rows[0].arguments_json.as_deref().unwrap()).unwrap();
    let text = |field: &str| recorded[field].as_str().unwrap_or_default().to_string();
    (text("step"), text("tool"))
}

#[test]
fn a_denied_next_step_press_records_no_sent_step_or_tool() {
    isolated(
        "request_trace::a_denied_next_step_press_records_no_sent_step_or_tool",
        || {
            let fixture = Fixture::new();
            let task = super::task_next_step::run_blocked(&fixture, "Denied press");
            let server = logged_session(&fixture, "machine-a", None, false);
            for (n, step, recorded) in [(1, "requeue", "requeue"), (2, "marker-step", "unknown")] {
                let path = format!("/api/tasks/{task}/next-steps/{step}/run{WS}");
                let body = json!({
                    "tool": "marker-tool",
                    "input": {"marker-key": "marker-value"},
                    "values": {"marker-name": "marker-value"},
                });
                let denied = press(&server, "POST", &path, &page_id(n), &body);
                error_code(denied, 403, "authorization_denied");
                request_line(&fixture, &page_id(n));
                assert_eq!(
                    recorded_next_step(&fixture, &page_id(n)),
                    (recorded.to_string(), "unknown".to_string())
                );
            }
            assert_absent(&fixture, &server, &NEXT_STEP_MARKERS);
        },
    );
}

#[test]
fn a_refused_next_step_press_records_only_the_tool_its_step_calls() {
    isolated(
        "request_trace::a_refused_next_step_press_records_only_the_tool_its_step_calls",
        || {
            let fixture = Fixture::new();
            let task = super::task_next_step::run_blocked(&fixture, "Refused press");
            let queued = add_task(&fixture, "No next step", None);
            let server = logged_server(&fixture, "machine-a", None);
            let tool = "orbit.task.update";
            let call = json!({"id": task, "status": "backlog"});
            let other = json!({"marker-key": "marker-value"});
            let none = json!({});
            let extra = json!({"marker-name": "marker-value"});
            let rows = [
                // (task, step, tool, input, values, recorded step and tool)
                (
                    &task,
                    "requeue",
                    "marker-tool",
                    &call,
                    &none,
                    ("requeue", "unknown"),
                ),
                (
                    &task,
                    "marker-step",
                    tool,
                    &call,
                    &none,
                    ("unknown", "unknown"),
                ),
                (
                    &task,
                    "resume",
                    "marker-tool",
                    &call,
                    &none,
                    ("resume", "unknown"),
                ),
                (
                    &queued,
                    "requeue",
                    "marker-tool",
                    &other,
                    &extra,
                    ("requeue", "unknown"),
                ),
                (&task, "requeue", tool, &other, &none, ("requeue", tool)),
                (&task, "requeue", tool, &call, &extra, ("requeue", tool)),
            ];
            for (n, (task, step, sent, input, values, recorded)) in rows.into_iter().enumerate() {
                let path = format!("/api/tasks/{task}/next-steps/{step}/run{WS}");
                let body = json!({"tool": sent, "input": input, "values": values});
                let refused = press(&server, "POST", &path, &page_id(n + 1), &body);
                error_code(refused, 409, "next_step_refused");
                request_line(&fixture, &page_id(n + 1));
                let (step, tool) = recorded_next_step(&fixture, &page_id(n + 1));
                assert_eq!((step.as_str(), tool.as_str()), recorded, "row {n}");
            }
            assert_absent(&fixture, &server, &NEXT_STEP_MARKERS);
        },
    );
}

#[test]
fn what_a_request_carries_reaches_no_log_and_no_audit_row() {
    isolated(
        "request_trace::what_a_request_carries_reaches_no_log_and_no_audit_row",
        || {
            let fixture = Fixture::new();
            let task = add_task(&fixture, "Marked", None);
            let asked = super::decisions::blocked_task_with_request(&fixture.runtime, "Asked").id;
            write_hosts(&fixture, &[("deadhost", "hm_deadhost", "dead-ssh", "HD")]);
            let stub = StubSsh::new(json!({"dead-ssh": {"exit": 255}}));
            let server = logged_server(&fixture, "machine-a", Some(stub.bin()));
            let body = json!({"message": "marker-body", "marker-key": "marker-value"});
            let query = "workspace=ws_http_fixture&q=marker-query";
            let mark = |request: reqwest::blocking::RequestBuilder, id: &str| {
                request
                    .header("origin", &server.origin)
                    .header("cookie", "session=marker-cookie")
                    .header("x-marker", "marker-header")
                    .header(HEADER, id)
                    .timeout(Duration::from_secs(40))
            };
            let comment = format!("/api/tasks/{task}/comments?{query}");
            let forward = format!("/api/on/deadhost/tasks/{task}/comments?{query}");
            // Requests that refuse before they look at the answer: superseded,
            // expired and already answered.
            let superseded =
                super::decisions::blocked_task_with_request(&fixture.runtime, "Superseded");
            task::update_task_as_human(
                &fixture.runtime,
                &superseded.task_id,
                TaskUpdateParams {
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
                "operator".into(),
            )
            .unwrap();
            let expired = super::decisions::expired_block_request(&fixture.runtime, "Expired");
            let answered =
                super::decisions::blocked_task_with_request(&fixture.runtime, "Answered");
            let answer_path = |id: &str| format!("/api/decisions/{id}/answer?{query}");
            let choice = json!({"answer": "dismiss"});
            let first = press(
                &server,
                "POST",
                &answer_path(&answered.id),
                &page_id(20),
                &choice,
            );
            assert!(first.status().is_success(), "{}", first.status());
            // A registered choice is kept, also when the press is refused.
            let late = press(
                &server,
                "POST",
                &answer_path(&expired.id),
                &page_id(21),
                &choice,
            );
            assert_eq!(late.status().as_u16(), 400);
            for n in [20, 21] {
                let rows = audit_rows(&fixture, &page_id(n));
                assert!(
                    rows.iter().any(|row| row
                        .arguments_json
                        .as_deref()
                        .is_some_and(|raw| raw.contains(r#""answer":"dismiss""#))),
                    "{rows:?}"
                );
            }
            let refused_early = |id: &str, n: usize| {
                (
                    "refused",
                    mark(server.request("POST", &answer_path(id)), &page_id(n))
                        .json(&json!({"answer": "marker-value", "note": "marker-body"})),
                )
            };
            let rows = [
                (
                    "succeeded",
                    mark(server.request("POST", &comment), &page_id(1))
                        .json(&json!({"message": "marker-body"})),
                ),
                (
                    "refused",
                    mark(server.unenrolled_request("POST", &comment), &page_id(2))
                        .header(PRESS_TOKEN_HEADER, "marker-token")
                        .json(&body),
                ),
                (
                    "refused",
                    mark(
                        server.request("POST", &format!("/api/session?{query}")),
                        &page_id(3),
                    )
                    .json(&json!({"ticket": "marker-ticket"})),
                ),
                (
                    "refused",
                    mark(
                        server.request("POST", &format!("/api/marker-path?{query}")),
                        &page_id(4),
                    )
                    .json(&body),
                ),
                (
                    "refused",
                    mark(
                        server.request(
                            "POST",
                            &format!("/api/decisions/marker-path/answer?{query}"),
                        ),
                        &page_id(5),
                    )
                    .json(&json!({"answer": "marker-value", "note": "marker-body"})),
                ),
                (
                    "refused",
                    mark(
                        server.request("POST", &format!("/api/decisions/{asked}/answer?{query}")),
                        &page_id(6),
                    )
                    .json(&json!({"answer": "marker-value", "note": "marker-body"})),
                ),
                (
                    "failed",
                    mark(server.request("POST", &forward), &page_id(7)).json(&body),
                ),
                (
                    "failed",
                    mark(
                        server.request("GET", &forward.replace("/comments", "")),
                        &page_id(8),
                    ),
                ),
                refused_early(&superseded.id, 9),
                refused_early(&expired.id, 10),
                refused_early(&answered.id, 11),
            ];
            for (n, (outcome, request)) in rows.into_iter().enumerate() {
                let status = request.send().unwrap().status();
                let seen = if status.is_success() {
                    "succeeded"
                } else if status.is_client_error() {
                    "refused"
                } else {
                    "failed"
                };
                assert_eq!(seen, outcome, "row {n}: {status}");
                request_line(&fixture, &page_id(n + 1));
            }
            assert_absent(
                &fixture,
                &server,
                &[
                    "marker-body",
                    "marker-key",
                    "marker-value",
                    "marker-query",
                    "marker-cookie",
                    "marker-header",
                    "marker-token",
                    "marker-ticket",
                    server.press_token(),
                ],
            );
            let log = fs::read_to_string(log_path(&fixture)).unwrap();
            assert!(!log.contains("marker"), "{log}");
        },
    );
}
