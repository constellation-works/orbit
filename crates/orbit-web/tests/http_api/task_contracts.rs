use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use orbit_common::test_fixtures::TEST_CODEX_MODEL;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_core::test_support::fixture_store;
use orbit_core::test_support::fixture_store::maintenance::task_registry::{
    TaskRegistryStore, task_registry_path,
};
use orbit_types::task::{
    ArtifactManifestV2, TASK_ARTIFACT_MANIFEST_FILE_NAME, TASK_ARTIFACTS_DIR_NAME, Task,
    TaskArtifact, TaskStatus,
};
use orbit_types::workflow::JobRunState;
use orbit_types::workspace::{Workspace, WorkspaceCheckout};
use reqwest::blocking::Response;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::support::{Fixture, HOLD_PROJECTION, Server, isolated, json_ok, refusal_body};

const SECRET_CONTENT: &str = "TOP-SECRET-OUTSIDE-ARTIFACT-ROOT";

type Headers<'a> = Vec<(&'a str, &'a str)>;

/// Runs the test body in the isolated child that `isolated` re-executes by
/// its full path, `task_contracts::<name>`.
fn contract(name: &str, body: impl FnOnce()) {
    isolated(&format!("task_contracts::{name}"), body);
}

fn seed_task_with_status(runtime: &Run, title: &str, status: TaskStatus) -> Task {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.to_string(),
            description: format!("Fixture task: {title}."),
            status: Some(status),
            ..Default::default()
        },
    )
    .expect("seed task")
}

fn seed_backlog_task(runtime: &Run, title: &str) -> Task {
    seed_task_with_status(runtime, title, TaskStatus::Backlog)
}

/// A task with `selectors` as its context files; the files they name must exist.
fn seed_context_task(
    runtime: &Run,
    title: &str,
    status: TaskStatus,
    selectors: &[&str],
    tags: &[&str],
) -> Task {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.into(),
            description: "Context selector fixture".into(),
            plan: "Validate the lock projection".into(),
            status: Some(status),
            context_files: selectors
                .iter()
                .map(|selector| (*selector).into())
                .collect(),
            tags: tags.iter().map(|tag| (*tag).into()).collect(),
            ..Default::default()
        },
    )
    .expect("seed context task")
}

fn artifact(path: &str, media_type: &str, content: Vec<u8>) -> TaskArtifact {
    TaskArtifact {
        path: path.into(),
        media_type: media_type.into(),
        content,
        created_by: None,
    }
}

fn seed_task_with_artifact_payload(
    runtime: &Run,
    path: &str,
    media_type: &str,
    content: Vec<u8>,
) -> Task {
    let task = seed_backlog_task(runtime, "Artifact task");
    task::update_task_with_identity(
        runtime,
        &task.id,
        TaskUpdateParams {
            upsert_artifacts: vec![artifact(path, media_type, content)],
            ..Default::default()
        },
        Some("codex".to_string()),
        Some(TEST_CODEX_MODEL.to_string()),
    )
    .expect("upsert artifact")
}

/// A server over a fixture whose one task carries `subdir/file.json`.
fn artifact_fixture() -> (Fixture, Server, Task) {
    let fixture = Fixture::new();
    let server = fixture.server(true);
    let task = seed_task_with_artifact_payload(
        &fixture.runtime,
        "subdir/file.json",
        "application/json",
        br#"{"ok":true}"#.to_vec(),
    );
    (fixture, server, task)
}

fn body_json(response: Response) -> Value {
    response.json().expect("JSON body")
}

/// The body of a 200 response; a failure names the status and the body.
fn ok_json(response: Response) -> Value {
    ok_json_with_label(response, "HTTP request")
}

/// The body of a 200 response; a failure names the request, status and body.
fn ok_json_with_label(response: Response, label: &str) -> Value {
    let status = response.status();
    let text = response.text().expect("response body");
    assert_eq!(
        status,
        StatusCode::OK,
        "{label}: unexpected HTTP status {status}; response body: {text}"
    );
    serde_json::from_str(&text).expect("JSON body")
}

/// A 400 whose `error` contains `fragment`.
fn assert_refused(response: Response, fragment: &str) {
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{fragment}");
    let body = body_json(response);
    assert!(
        body["error"]
            .as_str()
            .expect("error message")
            .contains(fragment),
        "{fragment}: {body}"
    );
}

fn assert_headers(response: &Response, expected: &[(&str, &str)], label: &str) {
    for (name, value) in expected {
        let actual = response
            .headers()
            .get(*name)
            .map(|header_value| header_value.to_str().unwrap());
        assert_eq!(actual, Some(*value), "{label}: {name}");
    }
}

fn request(server: &Server, uri: &str) -> Response {
    let sep = if uri.contains('?') { '&' } else { '?' };
    server.get(&format!("/api{uri}{sep}workspace=ws_http_fixture"))
}

fn patch_task(server: &Server, task_id: &str, body: Value) -> Response {
    server.send(
        "PATCH",
        &format!("/api/tasks/{task_id}?workspace=ws_http_fixture"),
        body,
    )
}

fn post_task(server: &Server, body: Value) -> Response {
    server.send("POST", "/api/tasks?workspace=ws_http_fixture", body)
}

fn tasks_all(server: &Server) -> Value {
    let response = server.get("/api/tasks/all");
    let status = response.status();
    let body: Value = response.json().expect("tasks/all JSON");
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The task's bundle directory; its parent is the partition whose
/// `task-commit` lock serializes writers.
fn task_bundle_dir(fixture: &Fixture, task_id: &str) -> PathBuf {
    TaskRegistryStore::open(&task_registry_path(&fixture.global))
        .unwrap()
        .find_task_binding(task_id)
        .unwrap()
        .unwrap()
        .canonical_path
}

/// Runs `read` while `task_id`'s partition commit lock is held exclusively, so
/// a read that enters the commit boundary misses the 2 s client timeout and
/// panics naming `label`. `read` gets a GET over an `/api`-relative path.
fn while_writer_blocked<R>(
    fixture: &Fixture,
    server: &Server,
    task_id: &str,
    label: &str,
    read: impl FnOnce(&dyn Fn(&str) -> Response) -> R,
) -> R {
    let lock = task_bundle_dir(fixture, task_id)
        .parent()
        .unwrap()
        .join("task-commit");
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap();
    let get = |path: &str| {
        let sep = if path.contains('?') { '&' } else { '?' };
        client
            .get(format!(
                "{}/api{path}{sep}workspace=ws_http_fixture",
                server.origin
            ))
            .send()
            .unwrap_or_else(|error| {
                panic!("{label}: GET {path} waited on the task writer: {error}")
            })
    };
    orbit_common::fs::io::with_exclusive_file_lock::<_, orbit_common::OrbitError, _>(
        &lock,
        label,
        || Ok(read(&get)),
    )
    .unwrap()
}

fn journal_connection(fixture: &Fixture) -> rusqlite::Connection {
    rusqlite::Connection::open(fixture.global.join("orbit.db")).unwrap()
}

fn insert_prepared_journal(fixture: &Fixture, journal_id: &str, task_id: &str) {
    journal_connection(fixture)
        .execute(
            "INSERT INTO task_commit_journal \
             (journal_id, workspace_id, task_id, state, intent_json, created_at) \
             VALUES (?1, ?2, ?3, 'prepared', '{}', ?4)",
            rusqlite::params![
                journal_id,
                fixture.runtime.base().workspace_id().unwrap(),
                task_id,
                Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
}

/// The HTTP reads left the prepared journal row alone; only a core read of the
/// task aborts it.
fn assert_journal_aborted_by_core_read(fixture: &Fixture, journal_id: &str, task_id: &str) {
    let connection = journal_connection(fixture);
    let state = || {
        connection
            .query_row(
                "SELECT state FROM task_commit_journal WHERE journal_id = ?1",
                [journal_id],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };
    assert_eq!(state(), "prepared");
    task::get_task(fixture.runtime.stored(), task_id).unwrap();
    assert_eq!(state(), "aborted");
}

/// Records a task-pilot assessment artifact and its operation comment.
fn record_pilot_assessment(runtime: &Run, task_id: &str, operation_id: &str, audit: Value) {
    let content = serde_json::to_vec(&audit).unwrap();
    let digest = orbit_common::security::release::sha256_hex(&content);
    let path = "pilot/assessment.json";
    task::update_task_as_human(
        runtime,
        task_id,
        TaskUpdateParams {
            comment: Some(format!(
                "operation_id={operation_id}\n{}",
                json!({"assessment_artifact": path, "assessment_sha256": digest}),
            )),
            upsert_artifacts: vec![artifact(path, "application/json", content)],
            ..Default::default()
        },
        "task-pilot".into(),
    )
    .unwrap();
}

#[test]
fn get_task_artifact_serves_subdirectory_bytes_and_media_type() {
    contract(
        "get_task_artifact_serves_subdirectory_bytes_and_media_type",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let nosniff = ("x-content-type-options", "nosniff");
            // Artifact bytes are task-author content and must be sandboxed.
            let sandbox = ("content-security-policy", "sandbox; default-src 'none'");
            let octet = ("content-type", "application/octet-stream");
            // A safe type is served inline and sandboxed; a script-capable or
            // unknown type is served as a download.
            let cases: [(&str, &str, &[u8], Headers); 4] = [
                (
                    "subdir/file.json",
                    "application/json",
                    br#"{"ok":true}"#,
                    vec![("content-type", "application/json"), nosniff, sandbox],
                ),
                (
                    "reports/payload.html",
                    "text/html; charset=utf-8",
                    br#"<script>fetch("/api/tasks")</script>"#,
                    vec![octet, nosniff, ("content-disposition", "attachment")],
                ),
                (
                    "reports/payload.js",
                    "application/javascript",
                    b"fetch('/api/tasks')",
                    vec![octet, nosniff, ("content-disposition", "attachment")],
                ),
                (
                    "reports/payload.custom",
                    "application/x-orbit-preview",
                    b"custom artifact",
                    vec![octet, nosniff, ("content-disposition", "attachment")],
                ),
            ];
            let mut served = None;
            for (path, media_type, expected_body, headers) in cases {
                let task = seed_task_with_artifact_payload(
                    &fixture.runtime,
                    path,
                    media_type,
                    expected_body.to_vec(),
                );
                let response = request(&server, &format!("/tasks/{}/artifacts/{path}", task.id));

                assert_eq!(response.status(), StatusCode::OK, "{media_type}");
                assert_headers(&response, &headers, media_type);
                if media_type == "application/json" {
                    assert!(response.headers().get("content-disposition").is_none());
                }
                let bytes = response.bytes().expect("read response body");
                assert_eq!(&bytes[..], expected_body, "{media_type}");
                served.get_or_insert(task);
            }

            // [ORB-17784] The download reads the artifact without resolving the
            // task first, so a missing task and a missing artifact share the
            // artifact-not-found response.
            let task = served.expect("a served task");
            let prefix = task.id.split_once('-').map_or("ORB", |(prefix, _)| prefix);
            for (uri, missing) in [
                (
                    format!("/tasks/{}/artifacts/subdir/nope.json", task.id),
                    format!("{}/subdir/nope.json", task.id),
                ),
                (
                    format!("/tasks/{prefix}-99999/artifacts/subdir/file.json"),
                    format!("{prefix}-99999/subdir/file.json"),
                ),
            ] {
                let response = request(&server, &uri);
                assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
                assert_eq!(
                    refusal_body(response),
                    json!({ "error": format!("artifact not found: {missing}") }),
                    "{uri}"
                );
            }
        },
    );
}

/// A GET sent byte for byte: an HTTP client normalizes `..` segments out of a
/// URL before sending, so the router would never see a raw traversal.
fn raw_get(server: &Server, target: &str) -> (u16, String) {
    use std::io::Write;
    let authority = server
        .origin
        .strip_prefix("http://")
        .expect("plain-http fixture origin");
    let mut stream = std::net::TcpStream::connect(authority).expect("connect to server");
    // HTTP/1.0 keeps the response un-chunked and closes after it.
    write!(
        stream,
        "GET {target} HTTP/1.0\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
    )
    .expect("send raw request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read raw response");
    let (head, body) = response.split_once("\r\n\r\n").expect("response head");
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("status code");
    (status, body.to_string())
}

/// The artifact-path validator's refusal: a 400 whose `error` names `reason`,
/// and no byte of the out-of-root secret.
fn assert_artifact_path_refused(status: u16, body: &str, reason: &str, label: &str) {
    assert_eq!(status, 400, "{label}: the validator refuses with a 400");
    let body_json: Value = serde_json::from_str(body).expect("error body is JSON");
    let error = body_json["error"].as_str().expect("error message");
    assert!(
        error.contains(reason),
        "{label}: expected the validator's `{reason}` refusal, got {error}"
    );
    assert!(
        !body.contains(SECRET_CONTENT),
        "{label}: response leaked out-of-root file content"
    );
}

/// ORB-10008: adversarial path shapes against the artifact validator. Every
/// case must be the validator's own 400, naming why, and must never serve
/// bytes from outside the task's artifact root. A request that only reached
/// the router's or the store's 404 would not count.
#[test]
fn get_task_artifact_rejects_adversarial_paths() {
    contract("get_task_artifact_rejects_adversarial_paths", || {
        let (fixture, server, task) = artifact_fixture();
        // A concrete escape target outside the artifact root, whose bytes
        // must never appear in a response.
        std::fs::write(
            orbit_core::runtime::data_root(fixture.runtime.base()).join("secret-fixture.txt"),
            SECRET_CONTENT,
        )
        .expect("write secret fixture");

        let uri = |tail: &str| {
            format!(
                "/api/tasks/{}/artifacts/{tail}?workspace=ws_http_fixture",
                task.id
            )
        };
        let cases = [
            (
                "encoded dot-dot traversal",
                "subdir/%2e%2e%2f%2e%2e%2fsecret-fixture.txt",
                "must not contain '..'",
            ),
            (
                "encoded absolute path",
                "%2Fetc%2Fpasswd",
                "must be relative",
            ),
            (
                "backslash separators",
                "subdir%5C..%5C..%5Csecret-fixture.txt",
                "must use slash separators",
            ),
            (
                "leading current-dir component",
                ".%2Fsubdir%2Ffile.json",
                "must not contain '.' components",
            ),
            ("double-slash absolute", "/etc/passwd", "must be relative"),
        ];
        for (label, tail, reason) in cases {
            let response = server.get(&uri(tail));
            let status = response.status().as_u16();
            let body = response.text().expect("read response body");
            assert_artifact_path_refused(status, &body, reason, label);
        }

        // Sent unnormalized, as a client that does not collapse dot
        // segments would; the HTTP client cannot send this one.
        let (status, body) = raw_get(&server, &uri("../../../../secret-fixture.txt"));
        assert_artifact_path_refused(status, &body, "must not contain '..'", "raw dot-dot");
    });
}

/// ORB-10008: a manifest-listed blob replaced on disk by a symlink pointing
/// outside the artifact root must be refused, not followed.
///
/// The v2 bundle read resolves each manifest blob through the path-containment
/// check (canonicalize + `starts_with`) before it checks size and sha256. A
/// target with different bytes would therefore fail the digest check whether
/// or not containment held, so this test plants a target that is byte-identical
/// to the recorded artifact. Then only containment can refuse the escaping
/// link, and a regression that followed it would serve the artifact.
#[cfg(unix)]
#[test]
fn get_task_artifact_refuses_symlink_escaping_artifact_root() {
    contract(
        "get_task_artifact_refuses_symlink_escaping_artifact_root",
        || {
            let (fixture, server, task) = artifact_fixture();
            // Byte-identical to the seeded artifact, so size and digest would pass
            // and only the containment check can refuse the link.
            let outside_twin =
                orbit_core::runtime::data_root(fixture.runtime.base()).join("outside-twin.json");
            std::fs::write(&outside_twin, br#"{"ok":true}"#).expect("write outside twin");
            let blob_path = find_artifact_blob(
                &fixture.runtime.base().global_root(),
                &task.id,
                "subdir/file.json",
            )
            .expect("artifact blob exists on disk");
            assert!(
                blob_path.components().any(|c| c.as_os_str() == "artifacts"),
                "blob must live under the artifact directory: {}",
                blob_path.display()
            );
            std::fs::remove_file(&blob_path).expect("remove artifact blob");
            std::os::unix::fs::symlink(&outside_twin, &blob_path).expect("plant escaping symlink");

            let response = request(
                &server,
                &format!("/tasks/{}/artifacts/subdir/file.json", task.id),
            );

            let status = response.status();
            let body = body_json(response);
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "unexpected response: {body}"
            );
            assert!(
                body["error"]
                    .as_str()
                    .is_some_and(|m| m.contains("outside the task artifact directory")),
                "unexpected error body: {body}"
            );
        },
    );
}

/// Resolve the blob for a logical artifact path through its task manifest.
fn find_artifact_blob(root: &Path, task_id: &str, logical_path: &str) -> Option<PathBuf> {
    for workspace in std::fs::read_dir(root.join("tasks/workspaces"))
        .ok()?
        .flatten()
    {
        let artifact_dir = workspace.path().join(task_id).join(TASK_ARTIFACTS_DIR_NAME);
        let Ok(raw_manifest) =
            std::fs::read_to_string(artifact_dir.join(TASK_ARTIFACT_MANIFEST_FILE_NAME))
        else {
            continue;
        };
        let Ok(manifest) = serde_yaml::from_str::<ArtifactManifestV2>(&raw_manifest) else {
            continue;
        };
        manifest.validate().ok()?;
        if let Some(artifact) = manifest.files.iter().find(|file| file.path == logical_path) {
            return Some(artifact_dir.join(&artifact.blob));
        }
    }
    None
}

/// [ORB-12245] The dashboard is an attributed operator surface, so its status
/// edits obey the same lifecycle table as every other one: delivered work is
/// not reopened from a PATCH, and completion still comes from `review`.
#[test]
fn update_task_refuses_to_fabricate_or_reopen_a_completion() {
    contract(
        "update_task_refuses_to_fabricate_or_reopen_a_completion",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let runtime = &fixture.runtime;
            let task = seed_backlog_task(runtime, "Dashboard status governance");
            let proposed = seed_task_with_status(
                runtime,
                "Proposed dashboard status governance",
                TaskStatus::Proposed,
            );
            let patch = |id: &str, body: Value| patch_task(&server, id, body);

            let skipped = patch(&proposed.id, json!({ "status": "done" }));
            assert_eq!(skipped.status(), StatusCode::BAD_REQUEST);
            assert_refused(
                patch(&proposed.id, json!({ "status": "in-progress" })),
                "execution plan",
            );
            assert_refused(
                patch(&task.id, json!({ "status": "done" })),
                "'done' is reachable only from 'review'",
            );
            for (status, body) in [
                (
                    "in-progress",
                    json!({ "status": "in-progress", "plan": "1) do it" }),
                ),
                ("review", json!({ "status": "review" })),
            ] {
                assert_eq!(
                    ok_json_with_label(
                        patch(&task.id, body),
                        &format!("task status transition to {status}")
                    )["status"],
                    json!(status),
                    "{status}"
                );
            }
            assert_refused(
                patch(&task.id, json!({ "status": "done" })),
                "execution summary",
            );
            let completed = patch(
                &task.id,
                json!({ "status": "done", "execution_summary": "did it" }),
            );
            assert_eq!(ok_json(completed)["status"], json!("done"));
            assert_refused(
                patch(&task.id, json!({ "status": "backlog" })),
                "regression_from",
            );

            let fetched = body_json(request(&server, &format!("/tasks/{}", task.id)));
            assert_eq!(fetched["status"], json!("done"));
            let history = fetched["history"].as_array().expect("history array");
            assert!(
                history.iter().any(|entry| {
                    entry["from_status"] == "review" && entry["to_status"] == "done"
                })
            );
        },
    );
}

/// Selectors the task's latest creation grant names, `None` when it has none.
fn creation_grant(runtime: &Run, task_id: &str) -> Option<Value> {
    let history = task::get_task_history(runtime.stored(), task_id).expect("task history");
    let grant = history
        .iter()
        .rev()
        .find(|entry| entry.event == "context_creation_authorized")?;
    let note: Value =
        serde_json::from_str(grant.note.as_deref().expect("grant note")).expect("grant JSON");
    Some(note["selectors"].clone())
}

/// The dashboard's `allow_missing_context` records the same durable creation
/// intent as the CLI and tool surfaces, and an ordinary dashboard edit
/// re-sends a declared target without it while staying strict for any other
/// missing selector.
#[test]
fn dashboard_allow_missing_context_records_durable_creation_intent() {
    contract(
        "dashboard_allow_missing_context_records_durable_creation_intent",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let runtime = &fixture.runtime;
            std::fs::write(
                runtime.base().paths().repo_root.join("existing.rs"),
                "pub fn fixture() {}\n",
            )
            .expect("fixture file");

            let created = post_task(
                &server,
                json!({
                    "title": "Dashboard-declared module",
                    "description": "Creates src/future.rs.",
                    "complexity": "low",
                    "context_files": ["file:existing.rs", "file:src/future.rs"],
                    "allow_missing_context": true,
                }),
            );
            let id = ok_json(created)["id"]
                .as_str()
                .expect("task id")
                .to_string();
            let grant = |id: &str| creation_grant(runtime, id);
            assert_eq!(grant(&id), Some(json!(["file:src/future.rs"])));

            let resent = patch_task(
                &server,
                &id,
                json!({"context_files": ["file:src/future.rs", "file:existing.rs"]}),
            );
            assert_eq!(resent.status(), StatusCode::OK);
            assert_eq!(grant(&id), Some(json!(["file:src/future.rs"])));

            let other = json!(["file:existing.rs", "file:src/other.rs"]);
            let undeclared = patch_task(&server, &id, json!({"context_files": other}));
            assert_eq!(undeclared.status(), StatusCode::BAD_REQUEST);

            let declared = json!({"context_files": other, "allow_missing_context": true});
            assert_eq!(patch_task(&server, &id, declared).status(), StatusCode::OK);
            assert_eq!(
                grant(&id),
                Some(json!(["file:src/other.rs"])),
                "replacing the scope revokes the dropped target's grant"
            );
        },
    );
}

/// The list and detail projections carry `readiness: {ready, gaps, preparing}`
/// for proposed and backlog tasks only, each gap as
/// `{code, severity, message, fix}`.
#[test]
fn task_list_and_detail_carry_readiness_for_proposed_and_backlog_only() {
    contract(
        "task_list_and_detail_carry_readiness_for_proposed_and_backlog_only",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let runtime = &fixture.runtime;
            let proposed =
                seed_task_with_status(runtime, "Unprepared proposal", TaskStatus::Proposed);
            let backlog = task::add_task(
                runtime,
                TaskAddParams {
                    title: "Assessed backlog task".to_string(),
                    description: "Fixture task without context selectors.".to_string(),
                    status: Some(TaskStatus::Backlog),
                    complexity: orbit_types::task::TaskComplexity::Low,
                    ..Default::default()
                },
            )
            .expect("seed backlog task");
            let review = seed_task_with_status(runtime, "Under review", TaskStatus::Review);

            let list = body_json(request(&server, "/tasks?status=proposed,backlog,review"));
            let row = |id: &str| {
                list["items"]
                    .as_array()
                    .expect("items")
                    .iter()
                    .find(|row| row["id"] == id)
                    .cloned()
                    .unwrap_or_else(|| panic!("{id} listed"))
            };
            let readiness = &row(&proposed.id)["readiness"];
            assert_eq!(readiness["ready"], false);
            assert_eq!(readiness["preparing"], false);
            let gaps = readiness["gaps"].as_array().expect("gaps");
            let codes: Vec<_> = gaps
                .iter()
                .map(|gap| {
                    let mut keys: Vec<_> = gap.as_object().expect("gap object").keys().collect();
                    keys.sort();
                    assert_eq!(keys, ["code", "fix", "message", "severity"]);
                    assert!(gap["message"].as_str().is_some_and(|text| !text.is_empty()));
                    assert!(gap["fix"].as_str().is_some_and(|text| !text.is_empty()));
                    (gap["code"].clone(), gap["severity"].clone())
                })
                .collect();
            assert_eq!(
                codes,
                [
                    (json!("missing_context_files"), json!("blocking")),
                    (json!("unassessed_complexity"), json!("blocking")),
                ]
            );

            let readiness = &row(&backlog.id)["readiness"];
            assert_eq!(
                readiness["ready"], true,
                "missing context is advisory in the backlog"
            );
            assert_eq!(readiness["gaps"][0]["code"], "missing_context_files");
            assert_eq!(readiness["gaps"][0]["severity"], "advisory");

            assert!(row(&review.id).get("readiness").is_none());

            let detail = body_json(request(&server, &format!("/tasks/{}", proposed.id)));
            assert_eq!(detail["readiness"], row(&proposed.id)["readiness"]);
            let detail = body_json(request(&server, &format!("/tasks/{}", review.id)));
            assert!(detail.get("readiness").is_none());
        },
    );
}

#[test]
fn pilot_warnings_are_observational_in_task_displays() {
    contract("pilot_warnings_are_observational_in_task_displays", || {
        let fixture = Fixture::new();
        let runtime = &fixture.runtime;
        let leaf = seed_backlog_task(runtime, "Transitive prerequisite");
        let add = |title: &str, status, dependency: &str| {
            task::add_task(
                runtime,
                TaskAddParams {
                    title: title.into(),
                    status: Some(status),
                    dependencies: vec![dependency.into()],
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let middle = add("Direct prerequisite", TaskStatus::Backlog, &leaf.id);
        let proposal = add("Assessed proposal", TaskStatus::Proposed, &middle.id);
        let unpiloted = add("Unpiloted proposal", TaskStatus::Proposed, &middle.id);
        let blocked_by = [
            format!("Wait for {} to land", leaf.id),
            "Confirm the operator workflow".to_string(),
        ];
        let audit = json!({"assessment": {"blocked_by": blocked_by}});
        record_pilot_assessment(runtime, &proposal.id, &"a".repeat(64), audit);

        let server = fixture.server(true);
        // Warm the independent riskiness model before trapping task-store reads.
        let list = "/tasks?status=proposed";
        assert_eq!(request(&server, list).status(), StatusCode::OK);
        insert_prepared_journal(&fixture, "pilot-display", &leaf.id);
        let expected = json!([{"kind": "blocked_by", "text": "Confirm the operator workflow"}]);
        while_writer_blocked(
            &fixture,
            &server,
            &proposal.id,
            "HTTP pilot warning observation",
            |get| {
                let page = ok_json_with_label(get(list), &format!("pilot-warning list GET {list}"));
                let items = page["items"].as_array().unwrap();
                let row = |id: &str| items.iter().find(|row| row["id"] == id).unwrap();
                assert_eq!(row(&unpiloted.id)["pilot_warnings"], json!([]));
                assert_eq!(row(&proposal.id)["pilot_warnings"], expected);
                let detail_path = format!("/tasks/{}", proposal.id);
                let detail = ok_json_with_label(
                    get(&detail_path),
                    &format!("pilot-warning detail GET {detail_path}"),
                );
                assert_eq!(detail["pilot_warnings"], expected);
                assert_eq!(detail["escalation_triage"]["subject"], "pilot_warning");
                assert_eq!(detail["escalation_triage"]["available"], true);
                assert_eq!(detail["escalation_triage"]["reason"], "qualifies");
                let filtered_path = "/tasks?pilot=warnings";
                let filtered = ok_json_with_label(
                    get(filtered_path),
                    &format!("pilot-warning filtered GET {filtered_path}"),
                );
                assert_eq!(filtered["total"], 1);
                assert_eq!(filtered["items"][0]["id"], proposal.id);
            },
        );
        assert_journal_aborted_by_core_read(&fixture, "pilot-display", &leaf.id);
    });
}

#[test]
fn backlog_open_decisions_are_observational_in_task_detail() {
    contract(
        "backlog_open_decisions_are_observational_in_task_detail",
        || {
            use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
            use orbit_types::task::{
                DecisionBinding, DecisionGate, DecisionRequest, PilotAdmissionVerdict,
            };

            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            let duplicate = seed_backlog_task(runtime, "Existing duplicate target");
            let backlog = seed_backlog_task(runtime, "Backlog task with pilot decision");
            let operation_id = "b".repeat(64);
            let audit = json!({"assessment": {"duplicate_of": duplicate.id}});
            record_pilot_assessment(runtime, &backlog.id, &operation_id, audit);
            let decision = DecisionRequest::new(
                backlog.id.clone(),
                DecisionGate::PilotAdmission,
                PilotAdmissionVerdict::decision_answers(),
                DecisionBinding::PilotOperation { operation_id },
                "task_pilot".into(),
                Utc::now(),
            );
            orbit_core::test_support::EngineHost::new(runtime)
                .apply_task_automation_update(
                    &backlog.id,
                    TaskAutomationUpdate {
                        append_history: vec![decision.history_entry("task-pilot")],
                        ..Default::default()
                    },
                )
                .unwrap();

            let server = fixture.server(true);
            // Warm the riskiness model before holding the partition's commit lock.
            assert_eq!(
                request(&server, "/tasks?status=backlog").status(),
                StatusCode::OK
            );
            insert_prepared_journal(&fixture, "backlog-open-decisions", &backlog.id);
            while_writer_blocked(
                &fixture,
                &server,
                &backlog.id,
                "HTTP backlog open_decisions observation",
                |get| {
                    let detail = ok_json(get(&format!("/tasks/{}", backlog.id)));
                    assert_eq!(detail["id"], backlog.id);
                    assert_eq!(detail["resolvable_pilot_admission_hold"], true);
                    assert_eq!(detail["open_decisions"][0]["id"], decision.id, "{detail}");
                    assert_eq!(
                        detail["open_decisions"][0]["gate"], "pilot_admission",
                        "{detail}"
                    );
                },
            );
            assert_journal_aborted_by_core_read(&fixture, "backlog-open-decisions", &backlog.id);
        },
    );
}

#[test]
fn blocked_open_decisions_are_observational_in_task_detail() {
    contract(
        "blocked_open_decisions_are_observational_in_task_detail",
        || {
            use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
            use orbit_types::task::{
                ACCEPT_FINDINGS_ANSWER_ID, DecisionAction, DecisionBinding, DecisionGate,
                DecisionOptionInput, DecisionRequest, DecisionRewrite, ExecutionLocation,
                decision_option_answers,
            };
            use orbit_types::workflow::{
                FindingDisposition, REVIEW_CONTRACT_VERSION, REVIEW_REPORT_ARTIFACT, ReviewFinding,
                ReviewReport, ReviewVerdict,
            };

            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            let engine = orbit_core::test_support::EngineHost::new(runtime);
            let task = seed_backlog_task(runtime, "Blocked task with candidate decision");
            let report = ReviewReport {
                external_evidence: Vec::new(),
                schema_version: REVIEW_CONTRACT_VERSION,
                attempt_id: "attempt-blocked-open-decisions".into(),
                verdict: ReviewVerdict::Reject,
                summary: "One low finding remains open".into(),
                findings: vec![ReviewFinding {
                    id: "low-1".into(),
                    severity: "low".into(),
                    summary: "one low finding remains open".into(),
                    paths: Vec::new(),
                    disposition: FindingDisposition::Open,
                    change: None,
                }],
                validation: Vec::new(),
                retired_validation: Vec::new(),
                escalation: None,
            };
            task::update_task_as_human(
                runtime,
                &task.id,
                TaskUpdateParams {
                    upsert_artifacts: vec![artifact(
                        REVIEW_REPORT_ARTIFACT,
                        "application/json",
                        serde_json::to_vec(&report).unwrap(),
                    )],
                    ..Default::default()
                },
                "codex".into(),
            )
            .unwrap();

            let option = |summary: &str, rewrite, action| DecisionOptionInput {
                summary: summary.into(),
                consequence: format!("{summary} lands."),
                rewrite,
                action,
            };
            let answers = decision_option_answers(
                &[
                    option(
                        "Narrow the task",
                        Some(DecisionRewrite {
                            description: Some("Repair only the remaining error.".into()),
                            acceptance_criteria: None,
                        }),
                        None,
                    ),
                    option(
                        "Resume the candidate as it is",
                        None,
                        Some(DecisionAction::Requeue),
                    ),
                ],
                1,
            )
            .unwrap();
            engine
                .apply_task_automation_update(
                    &task.id,
                    TaskAutomationUpdate {
                        status: Some(TaskStatus::Blocked),
                        status_note: Some("blocked with open findings".into()),
                        ..Default::default()
                    },
                )
                .unwrap();
            let blocked_at = task::get_task_history(runtime.stored(), &task.id)
                .unwrap()
                .into_iter()
                .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
                .expect("blocked status history entry")
                .at;
            let now = Utc::now();
            let decision = DecisionRequest::new(
                task.id.clone(),
                DecisionGate::BlockTriage,
                answers,
                DecisionBinding::BlockEpisode {
                    episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
                },
                "block_triage".into(),
                now,
            );
            engine
                .apply_task_automation_update(
                    &task.id,
                    TaskAutomationUpdate {
                        append_history: vec![decision.history_entry("system")],
                        ..Default::default()
                    },
                )
                .unwrap();
            let blocked = task::get_task(runtime.stored(), &task.id).unwrap();

            let machine_name = Some("http-fixture".to_string());
            let claim = fixture_store::contract::ExecutionClaim {
                claim_id: "claim-blocked-open-decisions".into(),
                task_id: blocked.id.clone(),
                request_id: "req-blocked-open-decisions".into(),
                executed_on: ExecutionLocation {
                    machine_id: fixture.machine_id(),
                    machine_name: machine_name.clone(),
                },
                run_context: fixture_store::contract::AdmissionRunContext {
                    run_id: "jrun-leaf-1".into(),
                    job_name: "task_claimed_pr_pipeline".into(),
                    machine_name,
                },
                footprint: Vec::new(),
                reservation_id: "res-blocked-open-decisions".into(),
                reservation_expires_at: now.to_rfc3339(),
                phase: fixture_store::contract::ExecutionClaimPhase::Failed,
                repair: None,
            };
            let lifecycle = fixture_store::contract::ClaimInspection {
                claim: claim.clone(),
                bound_run: None,
                created_at: now.to_rfc3339(),
                updated_at: now.to_rfc3339(),
                last_event: "failed".into(),
                age_seconds: Some(1),
                unresolved_merge_intent: None,
                landing_invalidated: false,
                release: None,
                preserved_candidate: Some(fixture_store::contract::PreservedClaimCandidate {
                    candidate: fixture_store::contract::ClaimCandidateRef {
                        branch: format!("orbit/{}-kept", blocked.id),
                        head_sha: "a".repeat(40),
                        pull_request: None,
                        pull_request_head: None,
                        source_run_id: Some("jrun-leaf-1".into()),
                        failed_step_id: Some("review".into()),
                        published: false,
                        durable_ref: Some(format!(
                            "refs/orbit/candidates/{}/jrun-leaf-1",
                            blocked.id
                        )),
                        carry_failure: None,
                        interrupted_review: None,
                        landing_stop: None,
                        source_claim_id: None,
                        source_machine_id: None,
                        landing_handoff_id: None,
                    },
                    task_spec_digest: blocked.spec_digest(),
                    recorded_at: now.to_rfc3339(),
                }),
                settlement: None,
                steering: None,
                leaf_run_evidence: None,
                late_leaf_effort: None,
                late_leaf_model: None,
                leaf_observation: None,
                leaf_invocations: None,
            };

            let server = fixture.server(true);
            // Warm the riskiness model before holding the partition's commit lock.
            assert_eq!(
                request(&server, "/tasks?status=blocked").status(),
                StatusCode::OK
            );
            let connection = journal_connection(&fixture);
            for (kind, payload) in [
                (
                    "distributed-execution-claim-v1",
                    serde_json::to_string(&claim).unwrap(),
                ),
                (
                    "distributed-claim-lifecycle-v1",
                    serde_json::to_string(&lifecycle).unwrap(),
                ),
            ] {
                connection
                    .execute(
                        "INSERT INTO task_coordination_rows \
                         (workspace_id, kind, row_id, payload_json, journal_id, created_at) \
                         VALUES (?1, ?2, ?3, ?4, 'sql-only', ?5)",
                        rusqlite::params![
                            runtime.base().workspace_id().unwrap(),
                            kind,
                            claim.claim_id,
                            payload,
                            now.to_rfc3339()
                        ],
                    )
                    .unwrap();
            }
            insert_prepared_journal(&fixture, "blocked-open-decisions", &blocked.id);

            while_writer_blocked(
                &fixture,
                &server,
                &blocked.id,
                "HTTP blocked open_decisions observation",
                |get| {
                    let detail = ok_json(get(&format!("/tasks/{}?projection=board", blocked.id)));
                    assert_eq!(detail["id"], blocked.id);
                    let open = &detail["open_decisions"][0];
                    assert_eq!(open["id"], decision.id, "{detail}");
                    assert_eq!(open["gate"], "block_triage", "{detail}");
                    // The board's summary defers the answers to the
                    // request's own read; it derives no eligibility.
                    assert_eq!(open["options_state"], "deferred", "{detail}");
                    assert!(open.get("answers").is_none(), "{detail}");
                    assert!(open.get("options").is_none(), "{detail}");
                },
            );
            assert_journal_aborted_by_core_read(&fixture, "blocked-open-decisions", &blocked.id);
            // The "Waiting on you" chip's list is the same summary.
            let waiting = ok_json(request(&server, "/decisions?projection=board"));
            let row = waiting["items"]
                .as_array()
                .and_then(|items| items.iter().find(|row| row["id"] == decision.id))
                .unwrap_or_else(|| panic!("board list omits the request: {waiting}"));
            assert_eq!(row["task_id"], blocked.id, "{waiting}");
            assert_eq!(row["options_state"], "deferred", "{waiting}");
            assert!(row.get("answers").is_none(), "{waiting}");
            // Opening the decision reads its answers at the owner, verifying
            // the row's task as the lookup hint.
            let shown = ok_json(request(
                &server,
                &format!("/decisions/{}?task_id={}", decision.id, blocked.id),
            ));
            assert_eq!(shown["id"], decision.id, "{shown}");
            assert_eq!(shown["task_id"], blocked.id, "{shown}");
            let answers = shown["answers"].as_array().expect("answers array");
            assert!(
                answers
                    .iter()
                    .any(|answer| answer["id"] == ACCEPT_FINDINGS_ANSWER_ID),
                "accept_findings offered from the review report: {shown}"
            );
            let rewrite_option = answers
                .iter()
                .find(|answer| answer["id"] == "1")
                .expect("rewrite option");
            assert!(
                rewrite_option["label"]
                    .as_str()
                    .is_some_and(|label| label.contains("candidate is discarded")),
                "rewrite option discloses candidate discard: {rewrite_option}"
            );
            // A hint naming another task is verified, not trusted: the owner
            // finds the request itself.
            let unrelated = seed_backlog_task(runtime, "Unrelated task");
            let misdirected = ok_json(request(
                &server,
                &format!("/decisions/{}?task_id={}", decision.id, unrelated.id),
            ));
            assert_eq!(misdirected["task_id"], blocked.id, "{misdirected}");
        },
    );
}

/// A task in `status` with an optional `github-pr` reference.
fn seed_delivery_task(runtime: &Run, title: &str, status: TaskStatus, pr: Option<&str>) -> Task {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.into(),
            description: "Delivery attention fixture".into(),
            status: Some(status),
            external_refs: pr
                .map(|id| {
                    vec![orbit_types::task::ExternalRef {
                        system: "github-pr".into(),
                        id: id.into(),
                        url: Some(format!("https://github.com/o/r/pull/{id}")),
                    }]
                })
                .unwrap_or_default(),
            ..Default::default()
        },
    )
    .expect("seed delivery task")
}

/// Saves a `task_pr_pipeline` run over `task_ids`, created and started at `at`.
/// `finished_at` is also `at`, but only when `state` is terminal: a nonterminal
/// run, such as `JobRunState::Running`, is saved with no finish timestamp.
fn seed_delivery_run(
    fixture: &Fixture,
    run_id: &str,
    task_ids: &[&str],
    state: JobRunState,
    at: DateTime<Utc>,
) -> orbit_types::workflow::JobRun {
    let mut run = fixture.seed_run(run_id, "task_pr_pipeline", state);
    run.input = Some(json!({"task_ids": task_ids}));
    run.created_at = at;
    run.started_at = Some(at);
    run.finished_at = state.is_terminal().then_some(at);
    fixture.save_run(&run);
    run
}

fn attention(page: &Value, id: &str) -> Value {
    page["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("row {id}"))["delivery_attention"]
        .clone()
}

#[test]
fn delivery_attention_survives_unrelated_run_history() {
    contract("delivery_attention_survives_unrelated_run_history", || {
        let fixture = Fixture::new();
        let seed_task =
            |title: &str| seed_delivery_task(&fixture.runtime, title, TaskStatus::Review, None);
        let tasks = [
            seed_task("Failed review"),
            seed_task("Timeout review"),
            seed_task("Interrupted review"),
        ];
        let unrelated = seed_task("Healthy unrelated review");
        let base = Utc::now();
        let seed_run = |id: &str, task_ids: &[&str], state, offset| {
            let at = base + chrono::Duration::seconds(offset);
            seed_delivery_run(&fixture, id, task_ids, state, at);
        };
        for (task, state) in tasks.iter().zip([
            JobRunState::Failed,
            JobRunState::Timeout,
            JobRunState::Interrupted,
        ]) {
            seed_run(&format!("jrun-old-{}", task.id), &[&task.id], state, 0);
        }
        let server = fixture.server_with_envs(true, &[(HOLD_PROJECTION, OsStr::new("1"))]);
        let before = body_json(request(&server, "/tasks"));
        let expected: Vec<_> = tasks
            .iter()
            .map(|task| {
                let value = attention(&before, &task.id);
                assert!(value.is_object(), "old failure must be visible");
                value
            })
            .collect();
        for index in 1..=500 {
            let id = format!("jrun-unrelated-{index:04}");
            seed_run(&id, &[&unrelated.id], JobRunState::Success, index);
        }
        let check = |expected: &[Value]| {
            for page in [body_json(request(&server, "/tasks")), tasks_all(&server)] {
                assert!(
                    attention(&page, &unrelated.id).is_null(),
                    "successful unrelated task stays healthy"
                );
                for (task, expected) in tasks.iter().zip(expected) {
                    assert_eq!(
                        attention(&page, &task.id),
                        *expected,
                        "list retains old delivery for {}",
                        task.id
                    );
                    let detail = body_json(request(&server, &format!("/tasks/{}", task.id)));
                    assert_eq!(
                        detail["delivery_attention"], *expected,
                        "detail/list parity"
                    );
                }
            }
        };
        check(&expected);
        // A multi-task live repair must preserve detail/list repairing parity.
        let both = [tasks[0].id.as_str(), unrelated.id.as_str()];
        seed_run("jrun-live-repair", &both, JobRunState::Running, 501);
        let mut repairing = expected.clone();
        repairing[0]["repairing"] = json!(true);
        check(&repairing);
        // Updating a run's ownership and recency must update the lookup too.
        seed_run(
            "jrun-live-repair",
            &[&unrelated.id],
            JobRunState::Success,
            502,
        );
        check(&expected);
        for task in &tasks {
            let id = format!("jrun-recovered-{}", task.id);
            seed_run(&id, &[&task.id], JobRunState::Success, 503);
        }
        check(&[Value::Null, Value::Null, Value::Null]);
    });
}

#[test]
fn delivery_attention_isolates_one_unreadable_history_on_board_and_detail() {
    contract(
        "delivery_attention_isolates_one_unreadable_history_on_board_and_detail",
        || {
            use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};

            let fixture = Fixture::new();
            let good = seed_delivery_task(
                &fixture.runtime,
                "Readable review",
                TaskStatus::Review,
                None,
            );
            let bad = seed_delivery_task(
                &fixture.runtime,
                "Unreadable review",
                TaskStatus::Review,
                None,
            );
            let at = Utc::now();
            for (run, task) in [
                ("jrun-readable-leaf", &good),
                ("jrun-unreadable-leaf", &bad),
            ] {
                seed_delivery_run(&fixture, run, &[&task.id], JobRunState::Failed, at);
                orbit_core::test_support::EngineHost::new(&fixture.runtime)
                    .apply_task_automation_update(
                        &task.id,
                        TaskAutomationUpdate {
                            job_run_id: Some(run.into()),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                journal_connection(&fixture)
                    .execute(
                        "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type, target_id, state, error_code, error_message) VALUES (?1, ?2, 0, 'activity', 'worktree_setup', 'failed', 'step_failed', 'boom')",
                        rusqlite::params![fixture.runtime.base().workspace_id().unwrap(), run],
                    )
                    .unwrap();
            }
            let server = fixture.server_with_envs(true, &[(HOLD_PROJECTION, OsStr::new("1"))]);
            let healthy = body_json(request(&server, "/tasks"));
            let expected = attention(&healthy, &good.id);
            assert!(expected.is_object(), "readable leaf must flag attention");
            assert_eq!(expected["run_id"], "jrun-readable-leaf");
            journal_connection(&fixture)
                .execute(
                    "UPDATE job_run_steps SET agent_response_json='{' WHERE run_id='jrun-unreadable-leaf'",
                    [],
                )
                .unwrap();

            let row = |page: &Value, id: &str| -> Value {
                page["items"]
                    .as_array()
                    .expect("items")
                    .iter()
                    .find(|row| row["id"] == id)
                    .unwrap_or_else(|| panic!("row {id} retained: {page}"))
                    .clone()
            };
            let assert_unavailable = |value: &Value, label: &str| {
                assert!(
                    value.get("delivery_attention").is_none(),
                    "{label}: unknown attention must not be reported as attention: {value}"
                );
                assert_eq!(
                    value["delivery_attention_error"]["task_id"], bad.id,
                    "{label}"
                );
                assert!(
                    !value["delivery_attention_error"]["error"]
                        .as_str()
                        .unwrap_or_default()
                        .is_empty(),
                    "{label}: cause is named: {value}"
                );
            };
            for page in [body_json(request(&server, "/tasks")), tasks_all(&server)] {
                assert_eq!(
                    attention(&page, &good.id),
                    expected,
                    "readable attention kept"
                );
                assert!(
                    row(&page, &good.id)
                        .get("delivery_attention_error")
                        .is_none()
                );
                assert_unavailable(&row(&page, &bad.id), "board row");
            }
            let detail = body_json(request(&server, &format!("/tasks/{}", bad.id)));
            assert_eq!(detail["id"], bad.id, "{detail}");
            assert_unavailable(&detail, "detail");
            assert_eq!(detail["job_run_id"], "jrun-unreadable-leaf");
            assert_eq!(
                detail["job_run_stage_error"]["run_id"],
                "jrun-unreadable-leaf"
            );
            assert!(detail.get("job_run_stage").is_none());
            let done = detail["status_transitions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|transition| transition["status"] == "done")
                .unwrap();
            assert!(done.get("required_field").is_none());
            assert!(done["required_field_error"].is_string());
            let board = body_json(request(&server, &format!("/tasks?detail={}", bad.id)));
            assert_eq!(board["detail"]["id"], bad.id);
            assert_unavailable(&board["detail"], "selected detail");
            assert_eq!(
                board["detail"]["job_run_stage_error"],
                detail["job_run_stage_error"]
            );
            assert_eq!(attention(&board, &good.id), expected);
            let good_detail = body_json(request(&server, &format!("/tasks/{}", good.id)));
            assert_eq!(good_detail["delivery_attention"], expected);
            assert!(good_detail.get("delivery_attention_error").is_none());
            assert_eq!(good_detail["job_run_stage"]["step_id"], "worktree_setup");
            assert!(good_detail.get("job_run_stage_error").is_none());
        },
    );
}

#[test]
fn delivery_attention_flags_failed_review_and_omits_healthy() {
    contract(
        "delivery_attention_flags_failed_review_and_omits_healthy",
        || {
            use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
            use orbit_types::task::TaskHistoryEntry;
            use orbit_types::workflow::PipelineState;

            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            let review = TaskStatus::Review;
            let failed = seed_delivery_task(runtime, "Failed review", review, Some("42"));
            let healthy = seed_delivery_task(runtime, "Healthy review", review, Some("43"));
            let blocked =
                seed_delivery_task(runtime, "Blocked with PR", TaskStatus::Blocked, Some("44"));
            let recovered = seed_delivery_task(runtime, "Recovered review", review, Some("45"));
            let stale = seed_delivery_task(runtime, "Stale success review", review, Some("46"));
            let base = Utc::now();
            let hours_ago = |hours| base - chrono::Duration::hours(hours);

            let seed_run = |task_id: &str, run_id: &str, state, at| {
                let run = seed_delivery_run(&fixture, run_id, &[task_id], state, at);
                let mut doc = PipelineState::new(
                    run_id.to_string(),
                    run.job_id.clone(),
                    run.input.clone().unwrap(),
                );
                doc.record_failure_activity(
                    "pr_complete".to_string(),
                    "complete_pr".to_string(),
                    json!({}),
                );
                orbit_core::app::run::write_run_state(runtime.stored(), run_id, &doc)
                    .expect("write run state");
            };
            seed_run(
                &failed.id,
                "jrun-delivery-failed",
                JobRunState::Failed,
                base,
            );
            seed_run(&healthy.id, "jrun-delivery-ok", JobRunState::Success, base);
            seed_run(
                &blocked.id,
                "jrun-delivery-timeout",
                JobRunState::Timeout,
                base,
            );
            // Recovered: old failed delivery, admitted failed_checks repair,
            // a published repaired head, then a newer successful delivery.
            seed_run(
                &recovered.id,
                "jrun-delivery-old-failed",
                JobRunState::Failed,
                hours_ago(4),
            );
            seed_run(
                &recovered.id,
                "jrun-recovered-success",
                JobRunState::Success,
                base,
            );
            // Stale: a successful delivery that predates a later conflict
            // admission is not recovery from that admission.
            seed_run(
                &stale.id,
                "jrun-stale-success",
                JobRunState::Success,
                hours_ago(4),
            );
            let entry = |at, event: &str, note: Value| TaskHistoryEntry {
                actor: None,
                at,
                by: "system".to_string(),
                event: event.to_string(),
                note: Some(note.to_string()),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: None,
                surface: None,
                caller: None,
            };
            let engine = orbit_core::test_support::EngineHost::new(runtime);
            let append = |task_id: &str, entries| {
                let update = TaskAutomationUpdate {
                    append_history: entries,
                    ..Default::default()
                };
                engine
                    .apply_task_automation_update(task_id, update)
                    .expect("record repair history");
            };
            let admitted = |pr: &str, head: &str, blocker: &str, run: &str| {
                json!({"pr_number": pr, "head_sha": head, "blocker": blocker, "attempt": 1,
                       "budget": 3, "run_id": run, "crew": "c", "crew_source": "s"})
            };
            let old_run = "jrun-delivery-old-failed";
            let pushed = json!({"pr_number": "45", "from_head_sha": "old-failed-head",
                                "to_head_sha": "repaired-head", "blocker": "failed_checks",
                                "run_id": old_run});
            append(
                &recovered.id,
                vec![
                    entry(
                        hours_ago(3),
                        "pr_auto_fix_admitted",
                        admitted("45", "old-failed-head", "failed_checks", old_run),
                    ),
                    entry(hours_ago(2), "pr_auto_fix_pushed", pushed),
                ],
            );
            let conflict = admitted("46", "conflict-head", "conflict", "jrun-stale-success");
            append(
                &stale.id,
                vec![entry(hours_ago(3), "pr_auto_fix_admitted", conflict)],
            );

            let server = fixture.server(true);
            let page = body_json(request(&server, "/tasks"));
            let row = |id: &str| {
                page["items"]
                    .as_array()
                    .expect("items")
                    .iter()
                    .find(|item| item["id"] == id)
                    .unwrap_or_else(|| panic!("row {id}"))
            };
            let detail = |id: &str| body_json(request(&server, &format!("/tasks/{id}")));
            let flagged = &row(&failed.id)["delivery_attention"];
            assert_eq!(flagged["run_id"], "jrun-delivery-failed", "{flagged}");
            assert_eq!(flagged["run_state"], "failed", "{flagged}");
            assert_eq!(flagged["failed_step_id"], "complete_pr", "{flagged}");
            assert_eq!(flagged["pr_number"], "42", "{flagged}");
            assert_eq!(flagged["repairing"], false, "{flagged}");
            assert!(
                row(&healthy.id).get("delivery_attention").is_none(),
                "healthy review row must omit delivery_attention"
            );
            let blocked_attention = &row(&blocked.id)["delivery_attention"];
            assert_eq!(
                blocked_attention["run_state"], "timeout",
                "{blocked_attention}"
            );

            assert_eq!(
                detail(&failed.id)["delivery_attention"],
                *flagged,
                "detail matches list"
            );
            assert!(detail(&healthy.id).get("delivery_attention").is_none());

            assert!(
                row(&recovered.id).get("delivery_attention").is_none(),
                "recovered review row must omit superseded delivery_attention: {}",
                row(&recovered.id)
            );
            let recovered_detail = detail(&recovered.id);
            assert!(
                recovered_detail.get("delivery_attention").is_none(),
                "recovered detail must omit superseded delivery_attention: {recovered_detail}"
            );
            // The retained ledger is unchanged: admission and push remain,
            // with their original attempt and budget.
            let history = task::get_task_history(runtime.stored(), &recovered.id).expect("history");
            let events = |name: &str| {
                history
                    .iter()
                    .filter(|history_entry| history_entry.event == name)
                    .count()
            };
            assert_eq!(events("pr_auto_fix_admitted"), 1, "{history:?}");
            assert_eq!(events("pr_auto_fix_pushed"), 1, "{history:?}");
            let admitted = history
                .iter()
                .find(|entry| entry.event == "pr_auto_fix_admitted")
                .unwrap();
            let attempt: Value =
                serde_json::from_str(admitted.note.as_deref().expect("attempt note"))
                    .expect("attempt json");
            assert_eq!(attempt["head_sha"], "old-failed-head");
            assert_eq!(attempt["attempt"], 1);
            assert_eq!(attempt["budget"], 3);

            let stale_attention = &row(&stale.id)["delivery_attention"];
            assert_eq!(stale_attention["blocker"], "conflict", "{stale_attention}");
            assert_eq!(
                stale_attention["head_sha"], "conflict-head",
                "{stale_attention}"
            );
            assert_eq!(
                stale_attention["run_id"], "jrun-stale-success",
                "{stale_attention}"
            );
            assert_eq!(detail(&stale.id)["delivery_attention"], *stale_attention);
        },
    );
}

fn push_checkout(
    registry: &mut orbit_types::workspace::WorkspaceRegistry,
    id: &str,
    name: &str,
    repo: PathBuf,
    orbit_dir: PathBuf,
) {
    let mut workspace: Workspace = registry.workspaces[0].clone();
    workspace.id = id.to_string();
    workspace.name = name.to_string();
    registry.workspaces.push(workspace);
    registry
        .checkouts
        .push(WorkspaceCheckout::owner(id.to_string(), repo, orbit_dir));
}

#[test]
fn aggregate_tasks_name_inactive_and_unopenable_workspaces_as_unavailable() {
    contract(
        "aggregate_tasks_name_inactive_and_unopenable_workspaces_as_unavailable",
        || {
            let fixture = Fixture::new();
            let task = seed_backlog_task(&fixture.runtime, "Visible task");
            let server = fixture.server(false);
            let healthy = tasks_all(&server);
            drop(server);

            assert_eq!(
                healthy["unavailable"],
                json!([]),
                "a healthy aggregate reports availability as an empty list"
            );
            let mut keys: Vec<_> = healthy
                .as_object()
                .expect("object")
                .keys()
                .cloned()
                .collect();
            keys.sort();
            assert_eq!(
                keys,
                [
                    "items",
                    "limit",
                    "next_cursor",
                    "offset",
                    "total",
                    "truncated",
                    "unavailable",
                ]
                .map(str::to_string)
            );
            assert!(
                healthy["items"]
                    .as_array()
                    .expect("items")
                    .iter()
                    .any(|row| row["id"].as_str() == Some(task.id.as_str()))
            );

            let path = orbit_registry::workspace_registry::registry_path_for(&fixture.global);
            let mut registry =
                orbit_registry::workspace_registry::load_registry_from(&path).expect("registry");
            let missing = fixture.path("missing-repo");
            push_checkout(
                &mut registry,
                "ws_stale",
                "stale",
                missing.clone(),
                missing.join(".orbit"),
            );
            let unreadable = fixture.path("unreadable");
            let unreadable_orbit = unreadable.join(".orbit");
            std::fs::create_dir_all(&unreadable_orbit).expect("unreadable checkout");
            push_checkout(
                &mut registry,
                "ws_unopenable",
                "unopenable",
                unreadable,
                unreadable_orbit,
            );
            orbit_registry::workspace_registry::save_registry_to(&registry, &path)
                .expect("save registry");

            let server = fixture.server(false);
            let body = tasks_all(&server);
            let unavailable = body["unavailable"].as_array().expect("unavailable");
            let mut ids: Vec<_> = unavailable
                .iter()
                .map(|entry| {
                    assert_eq!(entry["error"], "workspace is unavailable");
                    assert!(entry["workspace_name"].is_string());
                    entry["workspace_id"]
                        .as_str()
                        .expect("workspace id")
                        .to_string()
                })
                .collect();
            ids.sort();
            assert_eq!(ids, ["ws_stale", "ws_unopenable"]);
            assert!(
                body["items"].as_array().expect("items").iter().any(|row| {
                    row["id"].as_str() == Some(task.id.as_str())
                        && row["workspace_id"].as_str() == Some("ws_http_fixture")
                }),
                "the readable workspace stays in the aggregate"
            );
        },
    );
}

/// HTTP observes admission surfaces without expiring grants or entering coordination.
#[test]
fn task_locks_matches_shared_listing_and_excludes_non_holding_contenders() {
    contract(
        "task_locks_matches_shared_listing_and_excludes_non_holding_contenders",
        || {
            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            for file in [
                "held.rs",
                "review.rs",
                "audit.rs",
                "review-audit.rs",
                "notes.md",
                "reserved.rs",
                "expired.rs",
            ] {
                std::fs::write(runtime.base().paths().repo_root.join(file), "").unwrap();
            }
            let seed = |title: &str, status, selectors: &[&str], tags: &[&str]| {
                seed_context_task(runtime, title, status, selectors, tags)
            };
            let in_progress = TaskStatus::InProgress;
            let active = seed(
                "Holding task",
                in_progress,
                &["file:held.rs", "file:notes.md"],
                &[],
            );
            let review = seed(
                "Review holder",
                TaskStatus::Review,
                &["file:review.rs"],
                &[],
            );
            let docs_holder = seed("Docs holder", in_progress, &["file:notes.md"], &[]);
            let docs_waiter = seed("Docs waiter", TaskStatus::Backlog, &["file:notes.md"], &[]);
            let no_diff = seed(
                "Audit only",
                in_progress,
                &["file:audit.rs"],
                &["no-diff-expected"],
            );
            let no_diff_waiter = seed(
                "Read-only waiter",
                TaskStatus::Backlog,
                &["file:held.rs"],
                &["no-diff-expected"],
            );
            let no_diff_review = seed(
                "Review audit",
                TaskStatus::Review,
                &["file:review-audit.rs"],
                &["no-diff-expected"],
            );
            let waiting = seed(
                "Waiting",
                TaskStatus::Backlog,
                &[
                    "file:held.rs",
                    "file:notes.md",
                    "file:audit.rs",
                    "file:review.rs",
                    "file:reserved.rs",
                ],
                &[],
            );
            // A legacy bundle can predate write-time selector validation. Seed
            // that persisted input here; the public HTTP read must canonicalize
            // aliases and omit declarations escaping the workspace.
            let envelope_path = task_bundle_dir(&fixture, &active.id).join("task.yaml");
            let mut envelope: orbit_types::task::TaskEnvelopeV2 =
                serde_yaml::from_str(&std::fs::read_to_string(&envelope_path).unwrap()).unwrap();
            envelope
                .context_files
                .extend(["file:./held.rs".into(), "file:../escape.rs".into()]);
            std::fs::write(&envelope_path, serde_yaml::to_string(&envelope).unwrap()).unwrap();
            let reserve = |task_ids: Vec<String>, file: &str| {
                json!(
                    runtime
                        .stored()
                        .stores()
                        .task_reservations()
                        .reserve_task_reservation(
                            fixture_store::contract::TaskReservationReserveParams {
                                workspace_orbit_dir: runtime
                                    .base()
                                    .paths()
                                    .orbit_dir
                                    .display()
                                    .to_string(),
                                workspace_id: Some("ws_http_fixture".into()),
                                task_ids,
                                requested_files: vec![format!("file:{file}")],
                                stored_files: vec![format!("file:{file}")],
                                actor: "fixture".into(),
                                ttl_seconds: 120,
                                owner_run_id: None,
                                owner_metadata: None,
                            }
                        )
                        .unwrap()
                )
            };
            let reserved = reserve(vec![waiting.id.to_string()], "reserved.rs");
            assert_eq!(reserved["reserved"], true, "{reserved}");
            let expired = reserve(vec![], "expired.rs");
            assert_eq!(expired["reserved"], true, "{expired}");
            // Deterministically expire the fixture grant without sleeping or racing a TTL.
            runtime.stored().sqlite_store().unwrap().with_transaction(|tx| {
                tx.connection().execute(
                    "UPDATE task_reservations SET expires_at = '2000-01-01T00:00:00Z' WHERE reservation_id = ?1",
                    [expired["reservation_id"].as_str().unwrap()],
                ).map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
                Ok(())
            }).unwrap();
            let server = fixture.counted_task_server();
            let registry_connection =
                rusqlite::Connection::open(task_registry_path(&fixture.global)).unwrap();
            let version = |connection: &rusqlite::Connection| {
                connection
                    .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
                    .unwrap()
            };
            let store_version = || {
                version(
                    &runtime
                        .stored()
                        .sqlite_store()
                        .unwrap()
                        .connection()
                        .lock()
                        .unwrap(),
                )
            };
            let registry_before = version(&registry_connection);
            let store_before = store_version();
            let envelope_before = std::fs::read(&envelope_path).unwrap();
            let trace_before = server.task_query_trace().len();
            let http = body_json(request(&server, "/tasks/locks"));
            assert_eq!(
                version(&registry_connection),
                registry_before,
                "GET never repairs the index or records envelope stamps"
            );
            assert_eq!(
                store_version(),
                store_before,
                "GET never writes the operational store or dispatch audit"
            );
            assert_eq!(std::fs::read(&envelope_path).unwrap(), envelope_before);
            let trace = server.task_query_trace();
            let count = |name| {
                trace[trace_before..]
                    .iter()
                    .filter(|row| row["span"]["name"] == name)
                    .count()
            };
            assert_eq!(
                count("task_index_freshness"),
                1,
                "one population covers holders and contention"
            );
            assert_eq!(
                count("task_envelope_selection"),
                8,
                "only backlog, active and review envelopes are hydrated"
            );
            assert!(
                runtime
                    .stored()
                    .stores()
                    .task_reservations()
                    .list_task_reservation_history(
                        &fixture.work.display().to_string(),
                        Some("ws_http_fixture")
                    )
                    .unwrap()
                    .iter()
                    .find(|row| row.reservation_id == expired["reservation_id"].as_str().unwrap())
                    .unwrap()
                    .released_at
                    .is_none()
            );
            let expiry_events = || {
                orbit_core::app::audit::list_audit_events(
                    runtime.stored(),
                    None,
                    Some("orbit.task.locks.reserve".into()),
                    None,
                    None,
                    100,
                )
                .unwrap()
                .into_iter()
                .filter(|event| event.command == "task.locks.reserve.expired")
                .count()
            };
            assert_eq!(
                expiry_events(),
                0,
                "HTTP must not expire reservations or record expiry events"
            );
            let shared = orbit_core::adapter::tool_execution::run_tool(
                runtime,
                "orbit.task.locks",
                json!({}),
            )
            .unwrap();
            for field in [
                "locked_files",
                "by_task",
                "by_reservation",
                "total_tasks",
                "total_locked",
                "total_reservations",
            ] {
                assert_eq!(
                    http[field], shared[field],
                    "HTTP preserves the shared {field}"
                );
            }
            assert_eq!(
                http["locked_files"],
                json!([
                    "file:held.rs",
                    "file:notes.md",
                    "file:reserved.rs",
                    "file:review.rs"
                ])
            );
            assert_eq!(
                http["total_tasks"], 4,
                "reservation-only tasks count once beside active/review holders"
            );
            assert_eq!(http["total_reservations"], 1);
            assert_eq!(
                http["by_reservation"][0]["reservation_id"],
                reserved["reservation_id"]
            );
            let holder_ids: Vec<_> = http["by_task"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["id"].as_str().unwrap())
                .collect();
            assert_eq!(
                holder_ids,
                [
                    active.id.as_str(),
                    docs_holder.id.as_str(),
                    review.id.as_str()
                ]
            );
            assert_eq!(http["by_task"][0]["context_files"], json!(["file:held.rs"]));
            for task in [&no_diff, &no_diff_review] {
                assert!(!holder_ids.contains(&task.id.as_str()));
            }
            assert_eq!(
                http["context_contention"][&no_diff_waiter.id]["entries"],
                json!([{"selector": "file:held.rs", "known": true, "contenders": []}])
            );
            let entries = http["context_contention"][&waiting.id]["entries"]
                .as_array()
                .unwrap();
            assert_eq!(
                entries[0]["contenders"],
                json!([{"id": active.id, "status": "in-progress", "selector": "file:held.rs"}])
            );
            for entry in &entries[1..] {
                assert_eq!(
                    entry["contenders"],
                    json!([]),
                    "unlocked paths, no-diff, review and reservations never cause highlights"
                );
            }
            assert_eq!(
                http["context_contention"][&docs_waiter.id]["entries"][0]["contenders"],
                json!([{"id": docs_holder.id, "status": "in-progress", "selector": "file:notes.md"}]),
                "docs-only requesters retain the fallback lock, mixed requesters leave docs unlocked"
            );
            assert!(http["context_contention"].get(&review.id).is_none());
            assert_eq!(
                body_json(request(&server, "/tasks/locks")),
                http,
                "repeated reads are stable"
            );
            assert_eq!(
                expiry_events(),
                1,
                "the CLI listing still expires and audits once"
            );
            // A deterministic boundary trap: the GET must complete while the
            // partition is exclusively held. A boundary-entering read cannot.
            while_writer_blocked(
                &fixture,
                &server,
                &active.id,
                "HTTP observational regression",
                |get| assert_eq!(ok_json(get("/tasks/locks")), http),
            );
            // A stale index must be observed without attempting a repair.
            registry_connection
                .execute(
                    "DELETE FROM task_bundle_index WHERE task_id = ?1",
                    [&review.id],
                )
                .unwrap();
            let before = version(&registry_connection);
            assert_eq!(body_json(request(&server, "/tasks/locks")), http);
            assert_eq!(
                version(&registry_connection),
                before,
                "fallback never repairs a stale index"
            );
        },
    );
}

#[test]
fn task_locks_reports_per_selector_active_contention_and_refreshes() {
    contract(
        "task_locks_reports_per_selector_active_contention_and_refreshes",
        || {
            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            let repo_root = &runtime.base().paths().repo_root;
            std::fs::create_dir_all(repo_root.join("src")).expect("source directory");
            std::fs::write(repo_root.join("src/shared.rs"), "pub fn one() {}\n")
                .expect("source file");
            std::fs::write(repo_root.join("other.rs"), "").expect("unrelated file");
            let seed = |title: &str, status, selectors: &[&str]| {
                seed_context_task(runtime, title, status, selectors, &[])
            };
            let backlog = seed(
                "Waiting",
                TaskStatus::Backlog,
                &[
                    "file:src/shared.rs",
                    "dir:src",
                    "symbol:src/shared.rs#two:function",
                    "file:other.rs",
                ],
            );
            let active = seed(
                "Active",
                TaskStatus::InProgress,
                &["symbol:src/shared.rs#one:function"],
            );
            let review = seed("Review", TaskStatus::Review, &["dir:."]);
            let server = fixture.server(true);
            let locks = body_json(request(&server, "/tasks/locks"));
            let entries = locks["context_contention"][&backlog.id]["entries"]
                .as_array()
                .expect("selector entries");
            for entry in &entries[..3] {
                assert_eq!(entry["known"], true);
                assert_eq!(
                    entry["contenders"],
                    json!([{"id": active.id, "status": "in-progress", "selector": "symbol:src/shared.rs#one:function"}])
                );
            }
            assert_eq!(
                entries[3]["contenders"],
                json!([]),
                "review holders and unrelated selectors do not cause highlights"
            );
            assert_eq!(
                locks["context_contention"][&active.id]["entries"][0]["contenders"],
                json!([]),
                "self-overlap is excluded"
            );
            assert!(
                locks["context_contention"].get(&review.id).is_none(),
                "review details are not highlighted"
            );
            assert_eq!(
                locks["total_tasks"], 2,
                "existing lock population still includes review, excludes backlog"
            );
            assert_eq!(
                server
                    .get("/api/tasks/locks?workspace=unknown-workspace")
                    .status(),
                StatusCode::NOT_FOUND
            );
            let second = seed(
                "Also active",
                TaskStatus::InProgress,
                &["file:src/shared.rs"],
            );
            let locks = body_json(request(&server, "/tasks/locks"));
            assert_eq!(
                locks["context_contention"][&active.id]["entries"][0]["contenders"][0]["id"],
                second.id,
                "active-active overlap names the other task"
            );
            ok_json(patch_task(
                &server,
                &second.id,
                json!({"context_files": ["file:other.rs"]}),
            ));
            let locks = body_json(request(&server, "/tasks/locks"));
            assert_eq!(
                locks["context_contention"][&active.id]["entries"][0]["contenders"],
                json!([]),
                "context refresh removes stale matches"
            );
            ok_json(patch_task(&server, &active.id, json!({"status": "review"})));
            let locks = body_json(request(&server, "/tasks/locks"));
            assert_eq!(
                locks["context_contention"][&backlog.id]["entries"][0]["contenders"],
                json!([]),
                "status refresh removes the former active contender"
            );
        },
    );
}

/// The REST task surface records, corrects and filters the typed origin, and
/// refuses a value outside the closed set.
#[test]
fn task_origin_round_trips_and_filters_over_http() {
    contract("task_origin_round_trips_and_filters_over_http", || {
        let fixture = Fixture::new();
        let server = fixture.server(true);
        let create = |title: &str, origin: Option<&str>| {
            let mut body =
                json!({"title": title, "description": "Origin fixture", "complexity": "low"});
            if let Some(origin) = origin {
                body["origin"] = json!(origin);
            }
            post_task(&server, body)
        };
        let asked = json_ok(create("Operator asked", Some("operator_request")));
        let unstated = json_ok(create("Origin unstated", None));
        assert_eq!(asked["origin"], "operator_request");
        assert_eq!(unstated["origin"], Value::Null);

        let refused = create("Bad origin", Some("human"));
        assert!(
            refused.status().is_client_error(),
            "unknown origin must be refused, got {}",
            refused.status()
        );
        assert!(
            refused.text().unwrap().contains("orchestrator_initiative"),
            "refusal must name the allowed origins"
        );

        let id = unstated["id"].as_str().unwrap();
        let updated = json_ok(patch_task(
            &server,
            id,
            json!({"origin": "orchestrator_initiative"}),
        ));
        assert_eq!(updated["origin"], "orchestrator_initiative");

        let page = json_ok(request(&server, "/tasks?origin=operator_request"));
        assert_eq!(page["total"], 1);
        assert_eq!(page["items"][0]["id"], asked["id"]);
        assert_eq!(page["items"][0]["origin"], "operator_request");
        assert!(
            request(&server, "/tasks?origin=human")
                .status()
                .is_client_error()
        );
    });
}

/// The REST task surface records a `regression_from` link's typed nature and
/// escape, returns it on the task detail, and refuses a value outside the
/// closed set with the allowed list.
#[test]
fn regression_classification_round_trips_over_http() {
    contract("regression_classification_round_trips_over_http", || {
        let fixture = Fixture::new();
        let server = fixture.server(true);
        let create = |title: &str, relations: Value| {
            post_task(
                &server,
                json!({"title": title, "description": "Regression fixture",
                           "complexity": "low", "relations": relations}),
            )
        };
        let culprit = json_ok(create("Culprit", json!([])))["id"]
            .as_str()
            .unwrap()
            .to_string();
        let link = |nature: &str| {
            json!([{"type": "regression_from", "target": culprit,
                        "regression": {"nature": nature, "escape": "platform_only",
                                       "severity": "medium"}}])
        };
        let filed = json_ok(create("Regression", link("broke_existing")));
        let detail = json_ok(request(
            &server,
            &format!("/tasks/{}", filed["id"].as_str().unwrap()),
        ));
        assert_eq!(
            detail["relations"],
            json!([{"type": "regression_from", "target": culprit,
                        "regression": {"nature": "broke_existing", "escape": "platform_only",
                                       "severity": "medium", "severity_source": "filer"}}])
        );

        let refused = create("Bad nature", link("regressed"));
        assert!(
            refused.status().is_client_error(),
            "unknown nature must be refused, got {}",
            refused.status()
        );
        assert!(
            refused.text().unwrap().contains("merge_reintroduced"),
            "refusal must name the allowed natures"
        );
    });
}

/// Opt-in, paced real-server measurement; never exercises a live store.
#[test]
#[ignore = "6600-task latency probe; set ORBIT_LOCK_PERF_OUTPUT to an absolute scratch JSON path"]
fn task_locks_paced_history_probe() {
    contract("task_locks_paced_history_probe", || {
        use std::fs;
        let fixture = Fixture::new();
        let runtime = &fixture.runtime;
        fs::write(runtime.base().paths().repo_root.join("held.rs"), "").unwrap();
        let seed =
            |status, title: &str| seed_context_task(runtime, title, status, &["file:held.rs"], &[]);
        let template = seed(TaskStatus::Done, "Historical template");
        let holder = seed(TaskStatus::InProgress, "Active holder");
        seed(TaskStatus::Review, "Review holder");
        let registry = TaskRegistryStore::open(&task_registry_path(&fixture.global)).unwrap();
        let template_path = task_bundle_dir(&fixture, &template.id);
        let template_envelope: orbit_types::task::TaskEnvelopeV2 =
            serde_yaml::from_str(&fs::read_to_string(template_path.join("task.yaml")).unwrap())
                .unwrap();
        let mut envelopes = Vec::new();
        let mut bindings = Vec::new();
        // 6500 historical tasks, 98 backlog, one in-progress and one review.
        for n in 3..6600 {
            let id = format!("HF-{}", 10000 + n);
            let path = registry
                .canonical_task_bundle_path("ws_http_fixture", &id)
                .unwrap();
            fs::create_dir_all(&path).unwrap();
            for entry in fs::read_dir(&template_path).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_file() {
                    let content = fs::read_to_string(entry.path())
                        .unwrap()
                        .replace(&template.id, &id);
                    fs::write(path.join(entry.file_name()), content).unwrap();
                }
            }
            let mut envelope = template_envelope.clone();
            envelope.id = id.clone();
            if n >= 6502 {
                envelope.status = TaskStatus::Backlog;
                // Keep the event log coherent with the cloned envelope.
                let events = path.join("events.jsonl");
                let content = fs::read_to_string(&events)
                    .unwrap()
                    .replace("done", "backlog");
                fs::write(events, content).unwrap();
            }
            fs::write(
                path.join("task.yaml"),
                serde_yaml::to_string(&envelope).unwrap(),
            )
            .unwrap();
            bindings.push((id, path));
            envelopes.push(envelope);
        }
        registry
            .register_task_bundles("ws_http_fixture", &bindings)
            .unwrap();
        registry
            .replace_task_indexes("ws_http_fixture", &envelopes)
            .unwrap();
        let reserved = runtime
            .stored()
            .stores()
            .task_reservations()
            .reserve_task_reservation(fixture_store::contract::TaskReservationReserveParams {
                workspace_orbit_dir: fixture.work.display().to_string(),
                workspace_id: Some("ws_http_fixture".into()),
                task_ids: vec![holder.id],
                requested_files: vec!["file:reserved.rs".into()],
                stored_files: vec!["file:reserved.rs".into()],
                actor: "perf fixture".into(),
                ttl_seconds: 120,
                owner_run_id: None,
                owner_metadata: None,
            })
            .unwrap();
        assert!(reserved.reserved);
        // Tracing is a separate request, so its per-envelope log writes do not
        // contaminate the timed requests. Both servers use the production router.
        let server = fixture.server(false);
        let uri = format!(
            "{}/api/tasks/locks?workspace=ws_http_fixture",
            server.origin
        );
        // The probe's opener has no proxy handler, and every proxy variable names
        // a closed loopback port, so a request that consulted the host proxy
        // would fail instead of reaching the fixture. Only reachability and the
        // transport are checked here; the latency assertion below is unchanged.
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let proxy = format!("http://{closed}");
        let script = r#"import urllib.request,time,json,sys
opener=urllib.request.build_opener(urllib.request.ProxyHandler({}))
samples=[]
for i in range(21):
    if i: time.sleep(.250)
    start=time.perf_counter()
    with opener.open(sys.argv[1], timeout=5) as response: body=response.read()
    samples.append({'ms':(time.perf_counter()-start)*1000,'bytes':len(body)})
warm=sorted(x['ms'] for x in samples[1:])
print(json.dumps({'first':samples[0],'samples':samples[1:],'p50_ms':warm[9],'p95_ms':warm[18]}))
"#;
        let proxy_names = [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ];
        let mut child = std::process::Command::new("python3")
            .args(["-c", script, &uri])
            .envs(proxy_names.map(|name| (name, proxy.as_str())))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // 21 requests at a 5 s timeout each, paced 250 ms apart, end inside the
        // step deadline. That deadline still bounds the wait, so a stuck child
        // cannot hang the suite.
        let deadline = std::time::Instant::now() + orbit_common::test_env::FIXTURE_STEP_DEADLINE;
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "the paced history probe ran past its {:?} deadline",
                    orbit_common::test_env::FIXTURE_STEP_DEADLINE
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // Reports are a few kilobytes, far below a pipe buffer, so reading after exit cannot block.
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut report: Value = serde_json::from_slice(&output.stdout).unwrap();
        drop(server);
        let server = fixture.counted_task_server();
        let start = server.task_query_trace().len();
        let body = body_json(request(&server, "/tasks/locks"));
        let trace = server.task_query_trace();
        let counts = trace[start..].iter().fold(
            std::collections::BTreeMap::<String, usize>::new(),
            |mut counts, row| {
                if let Some(name) = row["span"]["name"].as_str() {
                    *counts.entry(name.into()).or_default() += 1;
                }
                counts
            },
        );
        report["profile_span_counts"] = json!(counts);
        report["fixture"] = json!({"total":6600,"done":6500,"backlog":98,"in_progress":1,"review":1,"reservations":1});
        report["returned_holders"] = body["total_tasks"].clone();
        report["executable"] = json!(std::env::current_exe().unwrap());
        let output =
            std::env::var_os("ORBIT_LOCK_PERF_OUTPUT").expect("scratch report destination");
        fs::write(output, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        assert!(
            report["p95_ms"].as_f64().unwrap() <= 250.0,
            "warm GET exceeds 250ms: {report}"
        );
        assert_eq!(report["profile_span_counts"]["task_index_freshness"], 1);
        assert_eq!(
            report["profile_span_counts"]["task_envelope_selection"], 100,
            "only the live/backlog population is hydrated, once"
        );
    });
}

/// Hold shapes the task surface accepts (converged on the object form).
fn valid_holds() -> [Value; 1] {
    [json!({"reason": "waiting", "until": "tomorrow"})]
}

/// Hold shapes the task surface refuses, each with the case it names.
fn invalid_holds() -> Vec<(&'static str, Value)> {
    vec![
        ("Array hold", json!(["waiting", "tomorrow"])),
        ("Missing until", json!({"reason": "waiting"})),
        (
            "Extra hold key",
            json!({"reason": "waiting", "until": "tomorrow", "extra": true}),
        ),
        ("Non-string hold", json!({"reason": 1, "until": "tomorrow"})),
        ("Short array hold", json!(["waiting"])),
        ("Blank hold", json!({"reason": " ", "until": "tomorrow"})),
        (
            "Newline hold",
            json!({"reason": "waiting\nnow", "until": "tomorrow"}),
        ),
    ]
}

#[test]
fn scheduled_task_patch_sets_clears_and_reports_actual_start() {
    contract(
        "scheduled_task_patch_sets_clears_and_reports_actual_start",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let task = seed_backlog_task(&fixture.runtime, "Scheduled HTTP task");
            let patch = |body: Value| patch_task(&server, &task.id, body);
            let set = patch(json!({"not_before":"2099-02-01T10:00:00+01:00"}));
            assert_eq!(ok_json(set)["not_before"], "2099-02-01T09:00:00Z");
            let preserved = patch(json!({"not_before":null}));
            assert_eq!(ok_json(preserved)["not_before"], "2099-02-01T09:00:00Z");
            let bad = patch(json!({"not_before":"tomorrow"}));
            assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
            let error = body_json(bad).to_string();
            assert!(
                error.contains("not_before") && error.contains("tomorrow"),
                "{error}"
            );
            ok_json(patch(json!({"not_before": ""})));
            let shown = body_json(request(&server, &format!("/tasks/{}", task.id)));
            assert!(shown["not_before"].is_null());
            assert!(shown["started_at"].is_null());
            ok_json(patch(json!({"status":"in-progress"})));
            let shown = body_json(request(&server, &format!("/tasks/{}", task.id)));
            assert!(shown["started_at"].as_str().is_some(), "{shown}");
        },
    );
}

#[test]
fn task_hold_validation_over_http() {
    contract("task_hold_validation_over_http", || {
        let fixture = Fixture::new();
        let server = fixture.server(true);
        let task = seed_backlog_task(&fixture.runtime, "Hold validation");
        let patch = |hold: Value| patch_task(&server, &task.id, json!({"hold": hold}));
        for hold in valid_holds() {
            let body = ok_json(patch(hold));
            assert_eq!(body["hold"]["reason"], "waiting");
            assert_eq!(body["hold"]["until"], "tomorrow");
        }
        for (label, hold) in invalid_holds() {
            let response = patch(hold);
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{label}");
            let body = body_json(response);
            let error = body["error"].as_str().expect("error message");
            if matches!(label, "Blank hold" | "Newline hold") {
                assert!(error.contains("hold.reason"), "{label}: {error}");
            } else {
                assert_eq!(
                    error, "hold must be an object with string fields reason and until",
                    "{label}: {body}"
                );
            }
        }
        assert!(ok_json(patch(json!({})))["hold"].is_null());
    });
}

#[test]
fn task_update_shares_input_rules_and_keeps_http_surface_contracts() {
    contract(
        "task_update_shares_input_rules_and_keeps_http_surface_contracts",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let task = seed_backlog_task(&fixture.runtime, "HTTP update parity");
            let patch = |body: Value| patch_task(&server, &task.id, body);

            // Complexity: HTTP refuses aliases via serde enum and refuses
            // `unassessed` via shared assembly.
            for alias in ["easy", "small", "trivial", "large", "big"] {
                let response = patch(json!({"complexity": alias}));
                assert!(
                    response.status().is_client_error(),
                    "HTTP PATCH must refuse complexity alias {alias}, got {}",
                    response.status()
                );
            }
            assert_refused(patch(json!({"complexity": "unassessed"})), "unassessed");
            let hard = ok_json(patch(json!({"complexity": "hard"})));
            assert_eq!(hard["complexity"], "hard", "{hard}");

            // `force` without `status` returns the shared task-app error message.
            let force_only = patch(json!({"force": true}));
            assert_eq!(force_only.status(), StatusCode::BAD_REQUEST);
            assert_eq!(
                body_json(force_only)["error"],
                "`force` overrides the lifecycle table for a status change, so it requires \
                 `status`; send the target status or drop `force`"
            );

            // HTTP wire name stays `task_type`; `type` is refused as unsupported.
            let typed = ok_json(patch(json!({"task_type": "bug"})));
            assert_eq!(typed["type"], "bug", "{typed}");
            assert_refused(patch(json!({"type": "feature"})), "`type`");

            // Dashboard-disallowed fields remain refused with 400 and write nothing.
            for (field, value) in [
                ("granted_tools", json!(["orbit.task.show"])),
                ("requires_labels", json!(["gpu"])),
                ("source_task_id", json!("TST-1")),
                ("planned_by", json!("codex")),
                ("implemented_by", json!("codex")),
                ("job_run_id", json!("jrun-test")),
            ] {
                assert_refused(patch(json!({ field: value })), &format!("`{field}`"));
            }
        },
    );
}

#[test]
fn task_creation_shares_hold_tags_schedule_defaults_and_refusals_over_http() {
    contract(
        "task_creation_shares_hold_tags_schedule_defaults_and_refusals_over_http",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);

            // Valid hold (object form) plus an unrelated explicit tag
            // appends `no-drain` without discarding the explicit tag.
            for hold in valid_holds() {
                let created = ok_json(post_task(
                    &server,
                    json!({
                        "title": "Held HTTP task",
                        "description": "Created with hold and unrelated tag.",
                        "complexity": "low",
                        "tags": ["docs"],
                        "hold": hold,
                    }),
                ));
                let tags: Vec<&str> = created["tags"]
                    .as_array()
                    .expect("tags")
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                assert!(tags.contains(&"docs"), "{created}");
                assert!(tags.contains(&"no-drain"), "{created}");
                assert_eq!(created["hold"]["reason"], "waiting", "{created}");
                assert_eq!(created["hold"]["until"], "tomorrow", "{created}");
                assert_eq!(created["priority"], "medium", "{created}");
                assert_eq!(created["status"], "proposed", "{created}");
            }

            // RFC 3339 offset persists in UTC; null and absent stay unscheduled.
            let scheduled_body = ok_json(post_task(
                &server,
                json!({
                    "title": "Scheduled HTTP task",
                    "description": "Created with RFC 3339 offset.",
                    "complexity": "low",
                    "not_before": "2099-01-01T11:00:00+02:00",
                    "status": "backlog",
                }),
            ));
            assert_eq!(
                scheduled_body["not_before"], "2099-01-01T09:00:00Z",
                "{scheduled_body}"
            );
            assert_eq!(scheduled_body["status"], "backlog", "{scheduled_body}");
            let scheduled_id = scheduled_body["id"].as_str().expect("id");
            let fetched = body_json(request(&server, &format!("/tasks/{scheduled_id}")));
            assert_eq!(fetched["not_before"], "2099-01-01T09:00:00Z", "{fetched}");

            // Null `not_before`, null `priority`, `someday` status, and retired `comment` ignored.
            let unscheduled_body = ok_json(post_task(
                &server,
                json!({
                    "title": "Null fields and retired comment",
                    "description": "Exercises defaults and legacy comment handling.",
                    "complexity": "low",
                    "priority": null,
                    "not_before": null,
                    "status": "someday",
                    "comment": "retired comment should be ignored",
                }),
            ));
            assert!(
                unscheduled_body["not_before"].is_null(),
                "{unscheduled_body}"
            );
            assert_eq!(unscheduled_body["priority"], "medium", "{unscheduled_body}");
            assert_eq!(unscheduled_body["status"], "someday", "{unscheduled_body}");
            assert_eq!(
                unscheduled_body["comments"].as_array().map(Vec::len),
                Some(0),
                "retired POST comment must be ignored: {unscheduled_body}"
            );

            let count_before = task::list_tasks(fixture.runtime.stored())
                .expect("tasks")
                .len();

            // Invalid holds, malformed/local schedules, invalid status/complexity,
            // body workspace, and unauthorized operator-only fields write nothing.
            let release = ("Release hold", json!({}));
            let hold_cases = invalid_holds()
                .into_iter()
                .chain([release])
                .map(|(title, hold)| (title, json!({"hold": hold})));
            let other_cases = [
                ("Bad schedule", json!({"not_before": "tomorrow"})),
                ("Local schedule", json!({"not_before": "2099-01-01T18:00"})),
                ("Invalid status", json!({"status": "done"})),
                ("Unassessed", json!({"complexity": "unassessed"})),
                ("Body workspace", json!({"workspace": "ws_http_fixture"})),
                ("HTTP grant", json!({"granted_tools": ["orbit.task.show"]})),
                ("HTTP labels", json!({"requires_labels": ["gpu"]})),
            ];
            for (title, extra) in hold_cases.chain(other_cases) {
                let mut body = json!({
                    "title": title,
                    "description": "x",
                    "complexity": "low",
                });
                for (key, value) in extra.as_object().expect("extra object") {
                    body[key] = value.clone();
                }
                let response = post_task(&server, body.clone());
                assert!(
                    response.status().is_client_error(),
                    "expected 4xx for {body}, got {}",
                    response.status()
                );
            }

            let count_after = task::list_tasks(fixture.runtime.stored())
                .expect("tasks")
                .len();
            assert_eq!(
                count_after, count_before,
                "refused HTTP creates must not write tasks"
            );
        },
    );
}
