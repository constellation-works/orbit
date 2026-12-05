use axum::http::{HeaderValue, StatusCode, header};
use orbit_common::test_fixtures::TEST_CODEX_MODEL;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::OrbitRuntime;
use orbit_core::test_support::fixture_store;
use orbit_types::task::TaskStatus;
use orbit_types::task::{
    ArtifactManifestV2, TASK_ARTIFACT_MANIFEST_FILE_NAME, TASK_ARTIFACTS_DIR_NAME, TaskArtifact,
};
use orbit_types::workspace::{Workspace, WorkspaceCheckout};
use reqwest::blocking::Response;
use serde_json::{Value, json};
use std::io::Read;
use std::sync::Arc;

use super::support::{Fixture, Server, isolated};

const SECRET_CONTENT: &str = "TOP-SECRET-OUTSIDE-ARTIFACT-ROOT";

fn seed_backlog_task(runtime: &OrbitRuntime, title: &str) -> orbit_types::task::Task {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.to_string(),
            description: format!("Fixture task: {title}."),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .expect("seed backlog task")
}

fn seed_task_with_artifact(runtime: &OrbitRuntime) -> orbit_types::task::Task {
    seed_task_with_artifact_payload(
        runtime,
        "subdir/file.json",
        "application/json",
        br#"{"ok":true}"#.to_vec(),
    )
}

fn seed_task_with_artifact_payload(
    runtime: &OrbitRuntime,
    path: &str,
    media_type: &str,
    content: Vec<u8>,
) -> orbit_types::task::Task {
    let task = task::add_task(
        runtime,
        TaskAddParams {
            title: "Artifact task".to_string(),
            description: "Fixture task with an artifact.".to_string(),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .expect("create task");
    task::update_task_with_identity(
        runtime,
        &task.id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact {
                path: path.to_string(),
                media_type: media_type.to_string(),
                content,
                created_by: None,
            }],
            ..Default::default()
        },
        Some("codex".to_string()),
        Some(TEST_CODEX_MODEL.to_string()),
    )
    .expect("upsert artifact")
}

#[test]
fn get_task_artifact_serves_subdirectory_bytes_and_media_type() {
    isolated(
        "task_contracts::get_task_artifact_serves_subdirectory_bytes_and_media_type",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let runtime = fixture.runtime.clone();
            let task = seed_task_with_artifact(&runtime);

            let response = request(
                &server,
                &format!("/tasks/{}/artifacts/subdir/file.json", task.id),
            );

            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers().get(header::CONTENT_TYPE),
                Some(&HeaderValue::from_static("application/json"))
            );
            assert_eq!(
                response.headers().get("x-content-type-options"),
                Some(&HeaderValue::from_static("nosniff"))
            );
            assert_eq!(
                response.headers().get(header::CONTENT_SECURITY_POLICY),
                Some(&HeaderValue::from_static("sandbox; default-src 'none'")),
                "artifact bytes are task-author content and must be sandboxed"
            );
            assert!(
                response
                    .headers()
                    .get(header::CONTENT_DISPOSITION)
                    .is_none()
            );
            let bytes = response.bytes().expect("read response body");
            assert_eq!(&bytes[..], br#"{"ok":true}"#);

            // [ORB-17784] The download reads the artifact without resolving the
            // task first, so a missing task and a missing artifact share the
            // artifact-not-found response.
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
                    body_json(response),
                    json!({ "error": format!("artifact not found: {missing}") }),
                    "{uri}"
                );
            }
        },
    );
}

#[test]
fn get_task_artifact_downloads_unsafe_media_types() {
    isolated(
        "task_contracts::get_task_artifact_downloads_unsafe_media_types",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let cases: [(&str, &str, &[u8]); 3] = [
                (
                    "reports/payload.html",
                    "text/html; charset=utf-8",
                    br#"<script>fetch("/api/tasks")</script>"#,
                ),
                (
                    "reports/payload.js",
                    "application/javascript",
                    b"fetch('/api/tasks')",
                ),
                (
                    "reports/payload.custom",
                    "application/x-orbit-preview",
                    b"custom artifact",
                ),
            ];

            for (path, media_type, expected_body) in cases {
                let runtime = fixture.runtime.clone();
                let task = seed_task_with_artifact_payload(
                    &runtime,
                    path,
                    media_type,
                    expected_body.to_vec(),
                );

                let response = request(&server, &format!("/tasks/{}/artifacts/{path}", task.id));

                assert_eq!(response.status(), StatusCode::OK, "{media_type}");
                assert_eq!(
                    response.headers().get(header::CONTENT_TYPE),
                    Some(&HeaderValue::from_static("application/octet-stream")),
                    "{media_type}"
                );
                assert_eq!(
                    response.headers().get("x-content-type-options"),
                    Some(&HeaderValue::from_static("nosniff")),
                    "{media_type}"
                );
                assert_eq!(
                    response.headers().get(header::CONTENT_DISPOSITION),
                    Some(&HeaderValue::from_static("attachment")),
                    "{media_type}"
                );
                let bytes = response.bytes().expect("read response body");
                assert_eq!(&bytes[..], expected_body, "{media_type}");
            }
        },
    );
}

/// Plants a secret file *outside* the artifact root (next to the runtime's
/// data root) and returns its absolute path, so adversarial requests have a
/// concrete escape target whose bytes must never appear in a response.
fn plant_secret_outside_artifact_root(runtime: &OrbitRuntime) -> std::path::PathBuf {
    let secret_path = runtime.data_root().join("secret-fixture.txt");
    std::fs::write(&secret_path, SECRET_CONTENT).expect("write secret fixture");
    secret_path
}

/// A GET sent byte for byte: an HTTP client normalizes `..` segments out of a
/// URL before sending, so the router would never see a raw traversal.
fn raw_get(server: &Server, target: &str) -> (u16, String) {
    use std::io::{Read, Write};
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
    isolated(
        "task_contracts::get_task_artifact_rejects_adversarial_paths",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let runtime = fixture.runtime.clone();
            let task = seed_task_with_artifact(&runtime);
            plant_secret_outside_artifact_root(&runtime);

            let workspace = "workspace=ws_http_fixture";
            let cases: &[(&str, String, &str)] = &[
                (
                    "encoded dot-dot traversal",
                    format!(
                        "/api/tasks/{}/artifacts/subdir/%2e%2e%2f%2e%2e%2fsecret-fixture.txt?{workspace}",
                        task.id
                    ),
                    "must not contain '..'",
                ),
                (
                    "encoded absolute path",
                    format!(
                        "/api/tasks/{}/artifacts/%2Fetc%2Fpasswd?{workspace}",
                        task.id
                    ),
                    "must be relative",
                ),
                (
                    "backslash separators",
                    format!(
                        "/api/tasks/{}/artifacts/subdir%5C..%5C..%5Csecret-fixture.txt?{workspace}",
                        task.id
                    ),
                    "must use slash separators",
                ),
                (
                    "leading current-dir component",
                    format!(
                        "/api/tasks/{}/artifacts/.%2Fsubdir%2Ffile.json?{workspace}",
                        task.id
                    ),
                    "must not contain '.' components",
                ),
                (
                    "double-slash absolute",
                    format!("/api/tasks/{}/artifacts//etc/passwd?{workspace}", task.id),
                    "must be relative",
                ),
            ];
            for (label, uri, reason) in cases {
                let response = server.get(uri);
                let status = response.status().as_u16();
                let body = response.text().expect("read response body");
                assert_artifact_path_refused(status, &body, reason, label);
            }

            // Sent unnormalized, as a client that does not collapse dot
            // segments would; the HTTP client cannot send this one.
            let (status, body) = raw_get(
                &server,
                &format!(
                    "/api/tasks/{}/artifacts/../../../../secret-fixture.txt?{workspace}",
                    task.id
                ),
            );
            assert_artifact_path_refused(status, &body, "must not contain '..'", "raw dot-dot");
        },
    );
}

/// Replace the on-disk blob backing `subdir/file.json` with a symlink to
/// `target`, returning the blob path that was swapped.
#[cfg(unix)]
fn swap_artifact_blob_for_symlink(
    runtime: &OrbitRuntime,
    task_id: &str,
    target: &std::path::Path,
) -> std::path::PathBuf {
    let blob_path = find_artifact_blob(&runtime.global_root(), task_id, "subdir/file.json")
        .expect("artifact blob exists on disk");
    assert!(
        blob_path.components().any(|c| c.as_os_str() == "artifacts"),
        "blob must live under the artifact directory: {}",
        blob_path.display()
    );
    std::fs::remove_file(&blob_path).expect("remove artifact blob");
    std::os::unix::fs::symlink(target, &blob_path).expect("plant escaping symlink");
    blob_path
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
    isolated(
        "task_contracts::get_task_artifact_refuses_symlink_escaping_artifact_root",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let runtime = fixture.runtime.clone();
            let task = seed_task_with_artifact(&runtime);
            // Byte-identical to the seeded artifact, so size and digest would pass
            // and only the containment check can refuse the link.
            let outside_twin = runtime.data_root().join("outside-twin.json");
            std::fs::write(&outside_twin, br#"{"ok":true}"#).expect("write outside twin");
            swap_artifact_blob_for_symlink(&runtime, &task.id, &outside_twin);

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
fn find_artifact_blob(
    root: &std::path::Path,
    task_id: &str,
    logical_path: &str,
) -> Option<std::path::PathBuf> {
    let workspaces = root.join("tasks/workspaces");
    for workspace in std::fs::read_dir(workspaces).ok()?.flatten() {
        let bundle_dir = workspace.path().join(task_id);
        let artifact_dir = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
        let manifest_path = artifact_dir.join(TASK_ARTIFACT_MANIFEST_FILE_NAME);
        let Ok(raw_manifest) = std::fs::read_to_string(manifest_path) else {
            continue;
        };
        let Ok(manifest) = serde_yaml::from_str::<ArtifactManifestV2>(&raw_manifest) else {
            continue;
        };
        manifest.validate().ok()?;
        if let Some(artifact) = manifest
            .files
            .iter()
            .find(|artifact| artifact.path == logical_path)
        {
            return Some(artifact_dir.join(&artifact.blob));
        }
    }
    None
}

fn seed_task_with_status(
    runtime: &OrbitRuntime,
    title: &str,
    status: TaskStatus,
) -> orbit_types::task::Task {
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

/// [ORB-12245] The dashboard is an attributed operator surface, so its status
/// edits obey the same lifecycle table as every other one: delivered work is
/// not reopened from a PATCH, and completion still comes from `review`.
#[test]
fn update_task_refuses_to_fabricate_or_reopen_a_completion() {
    isolated(
        "task_contracts::update_task_refuses_to_fabricate_or_reopen_a_completion",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let runtime = Arc::new(fixture.runtime.clone());
            let task = seed_backlog_task(&runtime, "Dashboard status governance");

            let proposed = seed_task_with_status(
                &runtime,
                "Proposed dashboard status governance",
                TaskStatus::Proposed,
            );
            let skipped = patch_task(&server, &proposed.id, json!({ "status": "done" }));
            assert_eq!(skipped.status(), StatusCode::BAD_REQUEST);

            let missing_plan =
                patch_task(&server, &proposed.id, json!({ "status": "in-progress" }));
            assert_eq!(missing_plan.status(), StatusCode::BAD_REQUEST);
            assert!(
                body_json(missing_plan)["error"]
                    .as_str()
                    .expect("error message")
                    .contains("execution plan")
            );

            let skipped = patch_task(&server, &task.id, json!({ "status": "done" }));
            assert_eq!(skipped.status(), StatusCode::BAD_REQUEST);
            assert!(
                body_json(skipped)["error"]
                    .as_str()
                    .expect("error message")
                    .contains("'done' is reachable only from 'review'")
            );

            for (status, body) in [
                (
                    "in-progress",
                    json!({ "status": "in-progress", "plan": "1) do it" }),
                ),
                ("review", json!({ "status": "review" })),
            ] {
                let response = patch_task(&server, &task.id, body);
                assert_eq!(response.status(), StatusCode::OK, "{status}");
                assert_eq!(body_json(response)["status"], json!(status));
            }

            let missing_summary = patch_task(&server, &task.id, json!({ "status": "done" }));
            assert_eq!(missing_summary.status(), StatusCode::BAD_REQUEST);
            assert!(
                body_json(missing_summary)["error"]
                    .as_str()
                    .expect("error message")
                    .contains("execution summary")
            );

            let completed = patch_task(
                &server,
                &task.id,
                json!({ "status": "done", "execution_summary": "did it" }),
            );
            assert_eq!(completed.status(), StatusCode::OK);
            assert_eq!(body_json(completed)["status"], json!("done"));

            let reopened = patch_task(&server, &task.id, json!({ "status": "backlog" }));
            assert_eq!(reopened.status(), StatusCode::BAD_REQUEST);
            assert!(
                body_json(reopened)["error"]
                    .as_str()
                    .expect("error message")
                    .contains("regression_from")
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
fn creation_grant(runtime: &OrbitRuntime, task_id: &str) -> Option<Value> {
    let history = task::get_task_history(runtime, task_id).expect("task history");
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
    isolated(
        "task_contracts::dashboard_allow_missing_context_records_durable_creation_intent",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let runtime = Arc::new(fixture.runtime.clone());
            let repo_root = runtime.paths().repo_root.clone();
            std::fs::write(repo_root.join("existing.rs"), "pub fn fixture() {}\n")
                .expect("fixture file");

            let created = server.send("POST", "/api/tasks?workspace=ws_http_fixture", json!({
        "title": "Dashboard-declared module", "description": "Creates src/future.rs.",
        "complexity": "low", "context_files": ["file:existing.rs", "file:src/future.rs"],
        "allow_missing_context": true,
    }));
            assert_eq!(created.status(), StatusCode::OK);
            let id = body_json(created)["id"]
                .as_str()
                .expect("task id")
                .to_string();
            assert_eq!(
                creation_grant(&runtime, &id),
                Some(json!(["file:src/future.rs"]))
            );

            let resent = patch_task(
                &server,
                &id,
                json!({"context_files": ["file:src/future.rs", "file:existing.rs"]}),
            );
            assert_eq!(resent.status(), StatusCode::OK);
            assert_eq!(
                creation_grant(&runtime, &id),
                Some(json!(["file:src/future.rs"]))
            );

            let undeclared = patch_task(
                &server,
                &id,
                json!({"context_files": ["file:existing.rs", "file:src/other.rs"]}),
            );
            assert_eq!(undeclared.status(), StatusCode::BAD_REQUEST);

            let declared = patch_task(
                &server,
                &id,
                json!({
                    "context_files": ["file:existing.rs", "file:src/other.rs"],
                    "allow_missing_context": true,
                }),
            );
            assert_eq!(declared.status(), StatusCode::OK);
            assert_eq!(
                creation_grant(&runtime, &id),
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
    isolated(
        "task_contracts::task_list_and_detail_carry_readiness_for_proposed_and_backlog_only",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let runtime = Arc::new(fixture.runtime.clone());
            let proposed =
                seed_task_with_status(&runtime, "Unprepared proposal", TaskStatus::Proposed);
            let backlog = task::add_task(
                &runtime,
                TaskAddParams {
                    title: "Assessed backlog task".to_string(),
                    description: "Fixture task without context selectors.".to_string(),
                    status: Some(TaskStatus::Backlog),
                    complexity: orbit_types::task::TaskComplexity::Low,
                    ..Default::default()
                },
            )
            .expect("seed backlog task");
            let review = seed_task_with_status(&runtime, "Under review", TaskStatus::Review);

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

fn body_json(response: Response) -> Value {
    response.json().expect("JSON body")
}

#[test]
fn pilot_warnings_are_observational_in_task_displays() {
    isolated(
        "task_contracts::pilot_warnings_are_observational_in_task_displays",
        || {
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
            let audit = json!({"assessment": {"blocked_by": [
                format!("Wait for {} to land", leaf.id),
                "Confirm the operator workflow"
            ]}});
            let content = serde_json::to_vec(&audit).unwrap();
            let digest = orbit_common::security::release::sha256_hex(&content);
            let path = "pilot/assessment.json";
            task::update_task_as_human(
                runtime,
                &proposal.id,
                TaskUpdateParams {
                    comment: Some(format!(
                        "operation_id={}\n{}",
                        "a".repeat(64),
                        json!({"assessment_artifact": path, "assessment_sha256": digest}),
                    )),
                    upsert_artifacts: vec![TaskArtifact {
                        path: path.into(),
                        media_type: "application/json".into(),
                        content,
                        created_by: None,
                    }],
                    ..Default::default()
                },
                "task-pilot".into(),
            )
            .unwrap();

            let server = fixture.server(true);
            // Warm the independent riskiness model before trapping task-store reads.
            let list = "/tasks?status=proposed";
            assert_eq!(request(&server, list).status(), StatusCode::OK);
            let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
                &fixture_store::maintenance::task_registry::task_registry_path(&fixture.global),
            )
            .unwrap();
            let binding = registry.find_task_binding(&proposal.id).unwrap().unwrap();
            let partition = binding.canonical_path.parent().unwrap();
            let connection = rusqlite::Connection::open(fixture.global.join("orbit.db")).unwrap();
            connection
                .execute(
                    "INSERT INTO task_commit_journal \
                 (journal_id, workspace_id, task_id, state, intent_json, created_at) \
                 VALUES ('pilot-display', ?1, ?2, 'prepared', '{}', ?3)",
                    rusqlite::params![
                        runtime.workspace_id().unwrap(),
                        leaf.id,
                        chrono::Utc::now().to_rfc3339()
                    ],
                )
                .unwrap();
            let client = reqwest::blocking::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(2))
                .build()
                .unwrap();
            let get = |path: &str, sep: char| -> Value {
                let response = client
                    .get(format!(
                        "{}/api{path}{sep}workspace=ws_http_fixture",
                        server.origin
                    ))
                    .send()
                    .unwrap_or_else(|error| panic!("{path} waited on the task writer: {error}"));
                assert_eq!(response.status(), StatusCode::OK, "{path}");
                body_json(response)
            };
            let expected = json!([{"kind": "blocked_by", "text": "Confirm the operator workflow"}]);
            orbit_common::fs::io::with_exclusive_file_lock::<_, orbit_common::OrbitError, _>(
                &partition.join("task-commit"),
                "HTTP pilot warning observation",
                || {
                    let page = get(list, '&');
                    let items = page["items"].as_array().unwrap();
                    let row = |id: &str| items.iter().find(|row| row["id"] == id).unwrap();
                    assert_eq!(row(&unpiloted.id)["pilot_warnings"], json!([]));
                    assert_eq!(row(&proposal.id)["pilot_warnings"], expected);
                    let detail = get(&format!("/tasks/{}", proposal.id), '?');
                    assert_eq!(detail["pilot_warnings"], expected);
                    assert_eq!(detail["escalation_triage"]["subject"], "pilot_warning");
                    assert_eq!(detail["escalation_triage"]["available"], true);
                    assert_eq!(detail["escalation_triage"]["reason"], "qualifies");
                    let filtered = get("/tasks?pilot=warnings", '&');
                    assert_eq!(filtered["total"], 1);
                    assert_eq!(filtered["items"][0]["id"], proposal.id);
                    Ok(())
                },
            )
            .unwrap();
            let state = || {
                connection
                    .query_row(
                        "SELECT state FROM task_commit_journal WHERE journal_id = 'pilot-display'",
                        [],
                        |row| row.get::<_, String>(0),
                    )
                    .unwrap()
            };
            assert_eq!(state(), "prepared");
            task::get_task(runtime, &leaf.id).unwrap();
            assert_eq!(state(), "aborted");
        },
    );
}

#[test]
fn backlog_open_decisions_are_observational_in_task_detail() {
    isolated(
        "task_contracts::backlog_open_decisions_are_observational_in_task_detail",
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
            let content = serde_json::to_vec(&audit).unwrap();
            let digest = orbit_common::security::release::sha256_hex(&content);
            let path = "pilot/assessment.json";
            task::update_task_as_human(
                runtime,
                &backlog.id,
                TaskUpdateParams {
                    comment: Some(format!(
                        "operation_id={operation_id}\n{}",
                        json!({"assessment_artifact": path, "assessment_sha256": digest}),
                    )),
                    upsert_artifacts: vec![TaskArtifact {
                        path: path.into(),
                        media_type: "application/json".into(),
                        content,
                        created_by: None,
                    }],
                    ..Default::default()
                },
                "task-pilot".into(),
            )
            .unwrap();
            let decision = DecisionRequest::new(
                backlog.id.clone(),
                DecisionGate::PilotAdmission,
                PilotAdmissionVerdict::decision_answers(),
                DecisionBinding::PilotOperation { operation_id },
                "task_pilot".into(),
                chrono::Utc::now(),
            );
            let request_id = decision.id.clone();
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
            let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
                &fixture_store::maintenance::task_registry::task_registry_path(&fixture.global),
            )
            .unwrap();
            let binding = registry.find_task_binding(&backlog.id).unwrap().unwrap();
            let partition = binding.canonical_path.parent().unwrap();
            let connection = rusqlite::Connection::open(fixture.global.join("orbit.db")).unwrap();
            connection
                .execute(
                    "INSERT INTO task_commit_journal \
                 (journal_id, workspace_id, task_id, state, intent_json, created_at) \
                 VALUES ('backlog-open-decisions', ?1, ?2, 'prepared', '{}', ?3)",
                    rusqlite::params![
                        runtime.workspace_id().unwrap(),
                        backlog.id,
                        chrono::Utc::now().to_rfc3339()
                    ],
                )
                .unwrap();
            let client = reqwest::blocking::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(2))
                .build()
                .unwrap();
            orbit_common::fs::io::with_exclusive_file_lock::<_, orbit_common::OrbitError, _>(
                &partition.join("task-commit"),
                "HTTP backlog open_decisions observation",
                || {
                    let response = client
                        .get(format!(
                            "{}/api/tasks/{}?workspace=ws_http_fixture",
                            server.origin, backlog.id
                        ))
                        .send()
                        .unwrap_or_else(|error| {
                            panic!(
                                "GET /api/tasks/{} waited on the task writer: {error}",
                                backlog.id
                            )
                        });
                    assert_eq!(response.status(), StatusCode::OK);
                    let detail = body_json(response);
                    assert_eq!(detail["id"], backlog.id);
                    assert_eq!(detail["resolvable_pilot_admission_hold"], true);
                    assert_eq!(detail["open_decisions"][0]["id"], request_id, "{detail}");
                    assert_eq!(
                        detail["open_decisions"][0]["gate"], "pilot_admission",
                        "{detail}"
                    );
                    Ok(())
                },
            )
            .unwrap();
            let state = || {
                connection
                    .query_row(
                        "SELECT state FROM task_commit_journal WHERE journal_id = 'backlog-open-decisions'",
                        [],
                        |row| row.get::<_, String>(0),
                    )
                    .unwrap()
            };
            assert_eq!(state(), "prepared");
            task::get_task(runtime, &backlog.id).unwrap();
            assert_eq!(state(), "aborted");
        },
    );
}

#[test]
fn blocked_open_decisions_are_observational_in_task_detail() {
    isolated(
        "task_contracts::blocked_open_decisions_are_observational_in_task_detail",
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
            let blocked = task::update_task_as_human(
                runtime,
                &task.id,
                TaskUpdateParams {
                    upsert_artifacts: vec![TaskArtifact {
                        path: REVIEW_REPORT_ARTIFACT.into(),
                        media_type: "application/json".into(),
                        content: serde_json::to_vec(&report).unwrap(),
                        created_by: None,
                    }],
                    ..Default::default()
                },
                "codex".into(),
            )
            .unwrap();

            let now = chrono::Utc::now();
            let answers = decision_option_answers(
                &[
                    DecisionOptionInput {
                        summary: "Narrow the task".into(),
                        consequence: "Narrow the task lands.".into(),
                        rewrite: Some(DecisionRewrite {
                            description: Some("Repair only the remaining error.".into()),
                            acceptance_criteria: None,
                        }),
                        action: None,
                    },
                    DecisionOptionInput {
                        summary: "Resume the candidate as it is".into(),
                        consequence: "Resume the candidate lands.".into(),
                        rewrite: None,
                        action: Some(DecisionAction::Requeue),
                    },
                ],
                1,
            )
            .unwrap();
            orbit_core::test_support::EngineHost::new(runtime)
                .apply_task_automation_update(
                    &blocked.id,
                    TaskAutomationUpdate {
                        status: Some(TaskStatus::Blocked),
                        status_note: Some("blocked with open findings".into()),
                        ..Default::default()
                    },
                )
                .unwrap();
            let blocked_at = task::get_task_history(runtime, &blocked.id)
                .unwrap()
                .into_iter()
                .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
                .expect("blocked status history entry")
                .at;
            let decision = DecisionRequest::new(
                blocked.id.clone(),
                DecisionGate::BlockTriage,
                answers,
                DecisionBinding::BlockEpisode {
                    episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
                },
                "block_triage".into(),
                now,
            );
            let request_id = decision.id.clone();
            orbit_core::test_support::EngineHost::new(runtime)
                .apply_task_automation_update(
                    &blocked.id,
                    TaskAutomationUpdate {
                        append_history: vec![decision.history_entry("system")],
                        ..Default::default()
                    },
                )
                .unwrap();
            let blocked = task::get_task(runtime, &blocked.id).unwrap();

            let machine_id = fixture.machine_id();
            let claim = fixture_store::contract::ExecutionClaim {
                claim_id: "claim-blocked-open-decisions".into(),
                task_id: blocked.id.clone(),
                request_id: "req-blocked-open-decisions".into(),
                executed_on: ExecutionLocation {
                    machine_id: machine_id.clone(),
                    machine_name: Some("http-fixture".into()),
                },
                run_context: fixture_store::contract::AdmissionRunContext {
                    run_id: "jrun-leaf-1".into(),
                    job_name: "task_claimed_pr_pipeline".into(),
                    machine_name: Some("http-fixture".into()),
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
                    },
                    task_spec_digest: blocked.spec_digest(),
                    recorded_at: now.to_rfc3339(),
                }),
                settlement: None,
                steering: None,
                leaf_run_evidence: None,
                late_leaf_effort: None,
                late_leaf_model: None,
            };

            let server = fixture.server(true);
            // Warm the riskiness model before holding the partition's commit lock.
            assert_eq!(
                request(&server, "/tasks?status=blocked").status(),
                StatusCode::OK
            );
            let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
                &fixture_store::maintenance::task_registry::task_registry_path(&fixture.global),
            )
            .unwrap();
            let binding = registry.find_task_binding(&blocked.id).unwrap().unwrap();
            let partition = binding.canonical_path.parent().unwrap();
            let connection = rusqlite::Connection::open(fixture.global.join("orbit.db")).unwrap();
            let workspace_id = runtime.workspace_id().unwrap();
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
                            workspace_id,
                            kind,
                            claim.claim_id,
                            payload,
                            now.to_rfc3339()
                        ],
                    )
                    .unwrap();
            }
            connection
                .execute(
                    "INSERT INTO task_commit_journal \
                     (journal_id, workspace_id, task_id, state, intent_json, created_at) \
                     VALUES ('blocked-open-decisions', ?1, ?2, 'prepared', '{}', ?3)",
                    rusqlite::params![workspace_id, blocked.id, now.to_rfc3339()],
                )
                .unwrap();

            let client = reqwest::blocking::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(2))
                .build()
                .unwrap();
            orbit_common::fs::io::with_exclusive_file_lock::<_, orbit_common::OrbitError, _>(
                &partition.join("task-commit"),
                "HTTP blocked open_decisions observation",
                || {
                    let response = client
                        .get(format!(
                            "{}/api/tasks/{}?workspace=ws_http_fixture",
                            server.origin, blocked.id
                        ))
                        .send()
                        .unwrap_or_else(|error| {
                            panic!(
                                "GET /api/tasks/{} waited on the task writer: {error}",
                                blocked.id
                            )
                        });
                    assert_eq!(response.status(), StatusCode::OK);
                    let detail = body_json(response);
                    assert_eq!(detail["id"], blocked.id);
                    assert_eq!(detail["open_decisions"][0]["id"], request_id, "{detail}");
                    assert_eq!(
                        detail["open_decisions"][0]["gate"], "block_triage",
                        "{detail}"
                    );
                    let answers = detail["open_decisions"][0]["answers"]
                        .as_array()
                        .expect("answers array");
                    assert!(
                        answers
                            .iter()
                            .any(|answer| answer == ACCEPT_FINDINGS_ANSWER_ID),
                        "accept_findings offered from observational review report: {detail}"
                    );
                    let rewrite_option = detail["open_decisions"][0]["options"]
                        .as_array()
                        .expect("options array")
                        .iter()
                        .find(|option| option["id"] == "1")
                        .expect("rewrite option");
                    assert!(
                        rewrite_option["label"]
                            .as_str()
                            .is_some_and(|label| label.contains("candidate is discarded")),
                        "rewrite option discloses candidate discard: {rewrite_option}"
                    );
                    Ok(())
                },
            )
            .unwrap();
            let state = || {
                connection
                    .query_row(
                        "SELECT state FROM task_commit_journal WHERE journal_id = 'blocked-open-decisions'",
                        [],
                        |row| row.get::<_, String>(0),
                    )
                    .unwrap()
            };
            assert_eq!(state(), "prepared");
            task::get_task(runtime, &blocked.id).unwrap();
            assert_eq!(state(), "aborted");
        },
    );
}

#[test]
fn delivery_attention_survives_unrelated_run_history() {
    isolated(
        "task_contracts::delivery_attention_survives_unrelated_run_history",
        || {
            use orbit_types::workflow::JobRunState;
            let fixture = Fixture::new();
            let seed_task = |title: &str| {
                task::add_task(
                    &fixture.runtime,
                    TaskAddParams {
                        title: title.into(),
                        description: "Delivery history regression".into(),
                        status: Some(TaskStatus::Review),
                        ..Default::default()
                    },
                )
                .expect("seed review task")
            };
            let tasks = [
                seed_task("Failed review"),
                seed_task("Timeout review"),
                seed_task("Interrupted review"),
            ];
            let unrelated = seed_task("Healthy unrelated review");
            let base = chrono::Utc::now();
            let seed_run = |id: &str, task_ids: &[&str], state, offset| {
                let mut run = fixture.seed_run(id, "task_pr_pipeline", state);
                let at = base + chrono::Duration::seconds(offset);
                run.input = Some(json!({"task_ids": task_ids}));
                run.created_at = at;
                run.started_at = Some(at);
                run.finished_at = state.is_terminal().then_some(at);
                fixture.save_run(&run);
            };
            for (task, state) in tasks.iter().zip([
                JobRunState::Failed,
                JobRunState::Timeout,
                JobRunState::Interrupted,
            ]) {
                seed_run(&format!("jrun-old-{}", task.id), &[&task.id], state, 0);
            }
            let server = fixture.server(true);
            let attention = |page: &Value, id: &str| {
                page["items"]
                    .as_array()
                    .expect("items")
                    .iter()
                    .find(|row| row["id"] == id)
                    .expect("task row")["delivery_attention"]
                    .clone()
            };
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
                seed_run(
                    &format!("jrun-unrelated-{index:04}"),
                    &[&unrelated.id],
                    JobRunState::Success,
                    index,
                );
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
            seed_run(
                "jrun-live-repair",
                &[&tasks[0].id, &unrelated.id],
                JobRunState::Running,
                501,
            );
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
                seed_run(
                    &format!("jrun-recovered-{}", task.id),
                    &[&task.id],
                    JobRunState::Success,
                    503,
                );
            }
            check(&[Value::Null, Value::Null, Value::Null]);
        },
    );
}

#[test]
fn delivery_attention_flags_failed_review_and_omits_healthy() {
    isolated(
        "task_contracts::delivery_attention_flags_failed_review_and_omits_healthy",
        || {
            use orbit_types::task::ExternalRef;
            use orbit_types::workflow::PipelineState;
            use orbit_types::workflow::{JobRun, JobRunState};

            let fixture = Fixture::new();
            let runtime = fixture.runtime.clone();
            let seed = |title: &str, status: TaskStatus, pr: Option<&str>| {
                task::add_task(
                    &runtime,
                    TaskAddParams {
                        title: title.to_string(),
                        description: "Delivery attention fixture".to_string(),
                        status: Some(status),
                        external_refs: pr
                            .map(|id| {
                                vec![ExternalRef {
                                    system: "github-pr".to_string(),
                                    id: id.to_string(),
                                    url: Some(format!("https://github.com/o/r/pull/{id}")),
                                }]
                            })
                            .unwrap_or_default(),
                        ..Default::default()
                    },
                )
                .expect("seed task")
            };
            let failed = seed("Failed review", TaskStatus::Review, Some("42"));
            let healthy = seed("Healthy review", TaskStatus::Review, Some("43"));
            let blocked = seed("Blocked with PR", TaskStatus::Blocked, Some("44"));
            let recovered = seed("Recovered review", TaskStatus::Review, Some("45"));
            let stale = seed("Stale success review", TaskStatus::Review, Some("46"));
            let base = chrono::Utc::now();

            let seed_run = |task_id: &str,
                            run_id: &str,
                            state: JobRunState,
                            now: chrono::DateTime<chrono::Utc>| {
                let input = json!({ "task_ids": [task_id] });
                let run = JobRun {
                    build: None,
                    executed_on: None,
                    run_id: run_id.to_string(),
                    job_id: "task_pr_pipeline".to_string(),
                    attempt: 1,
                    state,
                    scheduled_at: now,
                    started_at: Some(now),
                    finished_at: Some(now),
                    duration_ms: None,
                    created_at: now,
                    pid: None,
                    pid_start_time: None,
                    input: Some(input.clone()),
                    retry_source_run_id: None,
                    knowledge_metrics: None,
                    resolved_crew: None,
                    crew_model: None,
                    steps: Vec::new(),
                };
                fixture.save_run(&run);
                let mut state_doc =
                    PipelineState::new(run_id.to_string(), "task_pr_pipeline".to_string(), input);
                state_doc.record_failure_activity(
                    "pr_complete".to_string(),
                    "complete_pr".to_string(),
                    json!({}),
                );
                orbit_core::app::run::write_run_state(&fixture.runtime, run_id, &state_doc)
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
                base - chrono::Duration::hours(4),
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
                base - chrono::Duration::hours(4),
            );
            {
                use orbit_core::test_support::fixture_engine::{
                    RunLifecycle, TaskAutomationUpdate,
                };
                use orbit_types::task::TaskHistoryEntry;
                let entry = |at: chrono::DateTime<chrono::Utc>, event: &str, note: Value| {
                    TaskHistoryEntry {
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
                    }
                };
                orbit_core::test_support::EngineHost::new(&runtime)
                    .apply_task_automation_update(
                        &recovered.id,
                        TaskAutomationUpdate {
                            append_history: vec![
                                entry(
                                    base - chrono::Duration::hours(3),
                                    "pr_auto_fix_admitted",
                                    json!({"pr_number":"45","head_sha":"old-failed-head","blocker":"failed_checks","attempt":1,"budget":3,"run_id":"jrun-delivery-old-failed","crew":"c","crew_source":"s"}),
                                ),
                                entry(
                                    base - chrono::Duration::hours(2),
                                    "pr_auto_fix_pushed",
                                    json!({"pr_number":"45","from_head_sha":"old-failed-head","to_head_sha":"repaired-head","blocker":"failed_checks","run_id":"jrun-delivery-old-failed"}),
                                ),
                            ],
                            ..Default::default()
                        },
                    )
                    .expect("record recovered repair history");
                orbit_core::test_support::EngineHost::new(&runtime)
                    .apply_task_automation_update(
                        &stale.id,
                        TaskAutomationUpdate {
                            append_history: vec![entry(
                                base - chrono::Duration::hours(3),
                                "pr_auto_fix_admitted",
                                json!({"pr_number":"46","head_sha":"conflict-head","blocker":"conflict","attempt":1,"budget":3,"run_id":"jrun-stale-success","crew":"c","crew_source":"s"}),
                            )],
                            ..Default::default()
                        },
                    )
                    .expect("record stale repair history");
            }

            let server = fixture.server(true);
            let page = body_json(request(&server, "/tasks"));
            let items = page["items"].as_array().expect("items");
            let row = |id: &str| {
                items
                    .iter()
                    .find(|item| item["id"] == id)
                    .unwrap_or_else(|| panic!("row {id}"))
            };
            let attention = &row(&failed.id)["delivery_attention"];
            assert_eq!(attention["run_id"], "jrun-delivery-failed", "{attention}");
            assert_eq!(attention["run_state"], "failed", "{attention}");
            assert_eq!(attention["failed_step_id"], "complete_pr", "{attention}");
            assert_eq!(attention["pr_number"], "42", "{attention}");
            assert_eq!(attention["repairing"], false, "{attention}");
            assert!(
                row(&healthy.id).get("delivery_attention").is_none(),
                "healthy review row must omit delivery_attention"
            );
            let blocked_attention = &row(&blocked.id)["delivery_attention"];
            assert_eq!(
                blocked_attention["run_state"], "timeout",
                "{blocked_attention}"
            );

            let detail = body_json(request(&server, &format!("/tasks/{}", failed.id)));
            assert_eq!(
                detail["delivery_attention"], *attention,
                "detail matches list"
            );
            let healthy_detail = body_json(request(&server, &format!("/tasks/{}", healthy.id)));
            assert!(healthy_detail.get("delivery_attention").is_none());

            assert!(
                row(&recovered.id).get("delivery_attention").is_none(),
                "recovered review row must omit superseded delivery_attention: {}",
                row(&recovered.id)
            );
            let recovered_detail = body_json(request(&server, &format!("/tasks/{}", recovered.id)));
            assert!(
                recovered_detail.get("delivery_attention").is_none(),
                "recovered detail must omit superseded delivery_attention: {recovered_detail}"
            );
            // The retained ledger is unchanged: admission and push remain,
            // with their original attempt and budget.
            let history =
                task::get_task_history(&runtime, &recovered.id).expect("recovered history");
            let admitted: Vec<_> = history
                .iter()
                .filter(|entry| entry.event == "pr_auto_fix_admitted")
                .collect();
            let pushed: Vec<_> = history
                .iter()
                .filter(|entry| entry.event == "pr_auto_fix_pushed")
                .collect();
            assert_eq!(admitted.len(), 1, "{history:?}");
            assert_eq!(pushed.len(), 1, "{history:?}");
            let attempt: Value =
                serde_json::from_str(admitted[0].note.as_deref().expect("attempt note"))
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
            let stale_detail = body_json(request(&server, &format!("/tasks/{}", stale.id)));
            assert_eq!(stale_detail["delivery_attention"], *stale_attention);
        },
    );
}

#[test]
fn aggregate_tasks_name_inactive_and_unopenable_workspaces_as_unavailable() {
    isolated(
        "task_contracts::aggregate_tasks_name_inactive_and_unopenable_workspaces_as_unavailable",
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

fn tasks_all(server: &Server) -> Value {
    let response = server.get("/api/tasks/all");
    let status = response.status();
    let body: Value = response.json().expect("tasks/all JSON");
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn push_checkout(
    registry: &mut orbit_types::workspace::WorkspaceRegistry,
    id: &str,
    name: &str,
    repo: std::path::PathBuf,
    orbit_dir: std::path::PathBuf,
) {
    let mut workspace: Workspace = registry.workspaces[0].clone();
    workspace.id = id.to_string();
    workspace.name = name.to_string();
    registry.workspaces.push(workspace);
    registry
        .checkouts
        .push(WorkspaceCheckout::owner(id.to_string(), repo, orbit_dir));
}

/// HTTP observes admission surfaces without expiring grants or entering coordination.
#[test]
fn task_locks_matches_shared_listing_and_excludes_non_holding_contenders() {
    isolated(
        "task_contracts::task_locks_matches_shared_listing_and_excludes_non_holding_contenders",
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
                std::fs::write(runtime.paths().repo_root.join(file), "").unwrap();
            }
            let seed = |title: &str, status, files: &[&str], tags: &[&str]| {
                task::add_task(
                    runtime,
                    TaskAddParams {
                        title: title.into(),
                        description: "Shared lock HTTP regression".into(),
                        plan: "Check admission parity".into(),
                        status: Some(status),
                        context_files: files.iter().map(|file| format!("file:{file}")).collect(),
                        tags: tags.iter().map(|tag| (*tag).into()).collect(),
                        ..Default::default()
                    },
                )
                .unwrap()
            };
            let active = seed(
                "Holding task",
                TaskStatus::InProgress,
                &["held.rs", "notes.md"],
                &[],
            );
            let review = seed("Review holder", TaskStatus::Review, &["review.rs"], &[]);
            let docs_holder = seed("Docs holder", TaskStatus::InProgress, &["notes.md"], &[]);
            let docs_waiter = seed("Docs waiter", TaskStatus::Backlog, &["notes.md"], &[]);
            let no_diff = seed(
                "Audit only",
                TaskStatus::InProgress,
                &["audit.rs"],
                &["no-diff-expected"],
            );
            let no_diff_review = seed(
                "Review audit",
                TaskStatus::Review,
                &["review-audit.rs"],
                &["no-diff-expected"],
            );
            let waiting = seed(
                "Waiting",
                TaskStatus::Backlog,
                &[
                    "held.rs",
                    "notes.md",
                    "audit.rs",
                    "review.rs",
                    "reserved.rs",
                ],
                &[],
            );
            // A legacy bundle can predate write-time selector validation. Seed
            // that persisted input here; the public HTTP read must canonicalize
            // aliases and omit declarations escaping the workspace.
            let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
                &fixture_store::maintenance::task_registry::task_registry_path(&fixture.global),
            )
            .unwrap();
            let binding = registry.find_task_binding(&active.id).unwrap().unwrap();
            let envelope_path = binding.canonical_path.join("task.yaml");
            let mut envelope: orbit_types::task::TaskEnvelopeV2 =
                serde_yaml::from_str(&std::fs::read_to_string(&envelope_path).unwrap()).unwrap();
            envelope
                .context_files
                .extend(["file:./held.rs".into(), "file:../escape.rs".into()]);
            std::fs::write(&envelope_path, serde_yaml::to_string(&envelope).unwrap()).unwrap();
            let reserve = |task_ids: Vec<String>, file: &str| {
                json!(
                    runtime
                        .stores()
                        .task_reservations()
                        .reserve_task_reservation(
                            fixture_store::contract::TaskReservationReserveParams {
                                workspace_orbit_dir: runtime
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
            runtime.sqlite_store().unwrap().with_transaction(|tx| {
                tx.connection().execute(
                    "UPDATE task_reservations SET expires_at = '2000-01-01T00:00:00Z' WHERE reservation_id = ?1",
                    [expired["reservation_id"].as_str().unwrap()],
                ).map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
                Ok(())
            }).unwrap();
            let server = fixture.counted_task_server();
            let registry_connection = rusqlite::Connection::open(
                fixture_store::maintenance::task_registry::task_registry_path(&fixture.global),
            )
            .unwrap();
            let version = |connection: &rusqlite::Connection| {
                connection
                    .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
                    .unwrap()
            };
            let registry_before = version(&registry_connection);
            let store_before =
                version(&runtime.sqlite_store().unwrap().connection().lock().unwrap());
            let envelope_before = std::fs::read(&envelope_path).unwrap();
            let trace_before = server.task_query_trace().len();
            let http = body_json(request(&server, "/tasks/locks"));
            assert_eq!(
                version(&registry_connection),
                registry_before,
                "GET never repairs the index or records envelope stamps"
            );
            assert_eq!(
                version(&runtime.sqlite_store().unwrap().connection().lock().unwrap()),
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
                7,
                "only backlog, active and review envelopes are hydrated"
            );
            assert!(
                runtime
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
                    runtime,
                    None,
                    Some("orbit.task.locks.reserve".into()),
                    None,
                    None,
                    100,
                )
                .unwrap()
                .into_iter()
                .filter(|event| event.command == "task.locks.reserve.expired")
                .collect::<Vec<_>>()
            };
            assert_eq!(
                expiry_events().len(),
                0,
                "HTTP must not expire reservations or record expiry events"
            );
            let shared = runtime.run_tool("orbit.task.locks", json!({})).unwrap();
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
            assert_eq!(
                http["by_task"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["id"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                vec![
                    active.id.as_str(),
                    docs_holder.id.as_str(),
                    review.id.as_str()
                ]
            );
            assert_eq!(http["by_task"][0]["context_files"], json!(["file:held.rs"]));
            for task in [&no_diff, &no_diff_review] {
                assert!(
                    !http["by_task"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|holder| holder["id"] == task.id)
                );
            }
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
                expiry_events().len(),
                1,
                "the CLI listing still expires and audits once"
            );
            // A deterministic boundary trap: the GET must complete while the
            // partition is exclusively held. A boundary-entering read cannot.
            let partition = binding.canonical_path.parent().unwrap();
            orbit_common::fs::io::with_exclusive_file_lock::<_, orbit_common::OrbitError, _>(
                &partition.join("task-commit"),
                "HTTP observational regression",
                || {
                    let response = reqwest::blocking::Client::builder()
                        .no_proxy()
                        .timeout(std::time::Duration::from_secs(2))
                        .build()
                        .unwrap()
                        .get(format!(
                            "{}/api/tasks/locks?workspace=ws_http_fixture",
                            server.origin
                        ))
                        .send()
                        .expect("HTTP read never enters the held mutation boundary");
                    assert_eq!(response.status(), StatusCode::OK);
                    assert_eq!(response.json::<Value>().unwrap(), http);
                    Ok(())
                },
            )
            .unwrap();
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
    isolated(
        "task_contracts::task_locks_reports_per_selector_active_contention_and_refreshes",
        || {
            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            std::fs::create_dir_all(runtime.paths().repo_root.join("src"))
                .expect("source directory");
            std::fs::write(
                runtime.paths().repo_root.join("src/shared.rs"),
                "pub fn one() {}\n",
            )
            .expect("source file");
            std::fs::write(runtime.paths().repo_root.join("other.rs"), "").expect("unrelated file");
            let seed = |title: &str, status, selectors: &[&str]| {
                task::add_task(
                    runtime,
                    TaskAddParams {
                        title: title.to_string(),
                        description: "Context contention API fixture".to_string(),
                        plan: "Validate the lock projection".to_string(),
                        status: Some(status),
                        context_files: selectors
                            .iter()
                            .map(|selector| selector.to_string())
                            .collect(),
                        ..Default::default()
                    },
                )
                .expect("seed context task")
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
            let changed = patch_task(
                &server,
                &second.id,
                json!({"context_files": ["file:other.rs"]}),
            );
            let changed_status = changed.status();
            assert_eq!(
                changed_status,
                StatusCode::OK,
                "{}",
                changed.text().expect("mutation response")
            );
            let locks = body_json(request(&server, "/tasks/locks"));
            assert_eq!(
                locks["context_contention"][&active.id]["entries"][0]["contenders"],
                json!([]),
                "context refresh removes stale matches"
            );
            assert_eq!(
                patch_task(&server, &active.id, json!({"status": "review"})).status(),
                StatusCode::OK
            );
            let locks = body_json(request(&server, "/tasks/locks"));
            assert_eq!(
                locks["context_contention"][&backlog.id]["entries"][0]["contenders"],
                json!([]),
                "status refresh removes the former active contender"
            );
        },
    );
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

/// The REST task surface records, corrects and filters the typed origin, and
/// refuses a value outside the closed set.
#[test]
fn task_origin_round_trips_and_filters_over_http() {
    isolated(
        "task_contracts::task_origin_round_trips_and_filters_over_http",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let create = |title: &str, origin: Option<&str>| {
                let mut body =
                    json!({"title": title, "description": "Origin fixture", "complexity": "low"});
                if let Some(origin) = origin {
                    body["origin"] = json!(origin);
                }
                server.send("POST", "/api/tasks?workspace=ws_http_fixture", body)
            };
            let asked = super::support::json_ok(create("Operator asked", Some("operator_request")));
            let unstated = super::support::json_ok(create("Origin unstated", None));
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
            let updated = super::support::json_ok(server.send(
                "PATCH",
                &format!("/api/tasks/{id}?workspace=ws_http_fixture"),
                json!({"origin": "orchestrator_initiative"}),
            ));
            assert_eq!(updated["origin"], "orchestrator_initiative");

            let page = super::support::json_ok(
                server.get("/api/tasks?workspace=ws_http_fixture&origin=operator_request"),
            );
            assert_eq!(page["total"], 1);
            assert_eq!(page["items"][0]["id"], asked["id"]);
            assert_eq!(page["items"][0]["origin"], "operator_request");
            let invalid = server.get("/api/tasks?workspace=ws_http_fixture&origin=human");
            assert!(invalid.status().is_client_error());
        },
    );
}

/// The REST task surface records a `regression_from` link's typed nature and
/// escape, returns it on the task detail, and refuses a value outside the
/// closed set with the allowed list.
#[test]
fn regression_classification_round_trips_over_http() {
    isolated(
        "task_contracts::regression_classification_round_trips_over_http",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let create = |title: &str, relations: Value| {
                server.send(
                    "POST",
                    "/api/tasks?workspace=ws_http_fixture",
                    json!({"title": title, "description": "Regression fixture",
                           "complexity": "low", "relations": relations}),
                )
            };
            let culprit = super::support::json_ok(create("Culprit", json!([])))["id"]
                .as_str()
                .unwrap()
                .to_string();
            let link = |nature: &str| {
                json!([{"type": "regression_from", "target": culprit,
                        "regression": {"nature": nature, "escape": "platform_only",
                                       "severity": "medium"}}])
            };
            let filed = super::support::json_ok(create("Regression", link("broke_existing")));
            let id = filed["id"].as_str().unwrap();
            let detail = super::support::json_ok(
                server.get(&format!("/api/tasks/{id}?workspace=ws_http_fixture")),
            );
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
        },
    );
}

/// Opt-in, paced real-server measurement; never exercises a live store.
#[test]
#[ignore = "6600-task latency probe; set ORBIT_LOCK_PERF_OUTPUT to an absolute scratch JSON path"]
fn task_locks_paced_history_probe() {
    isolated("task_contracts::task_locks_paced_history_probe", || {
        use std::fs;
        let fixture = Fixture::new();
        let runtime = &fixture.runtime;
        fs::write(runtime.paths().repo_root.join("held.rs"), "").unwrap();
        let seed = |status, title: &str| {
            task::add_task(
                runtime,
                TaskAddParams {
                    title: title.into(),
                    description: "Lock latency fixture".into(),
                    plan: "Measure observational reads".into(),
                    status: Some(status),
                    context_files: vec!["file:held.rs".into()],
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let template = seed(TaskStatus::Done, "Historical template");
        let holder = seed(TaskStatus::InProgress, "Active holder");
        seed(TaskStatus::Review, "Review holder");
        let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
            &fixture_store::maintenance::task_registry::task_registry_path(&fixture.global),
        )
        .unwrap();
        let template_path = registry
            .find_task_binding(&template.id)
            .unwrap()
            .unwrap()
            .canonical_path;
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
        let mut child = std::process::Command::new("python3")
            .args(["-c", script, &uri])
            .envs(
                [
                    "HTTP_PROXY",
                    "http_proxy",
                    "HTTPS_PROXY",
                    "https_proxy",
                    "ALL_PROXY",
                    "all_proxy",
                ]
                .map(|name| (name, proxy.as_str())),
            )
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // 21 requests at a 5 s timeout each, paced 250 ms apart, end inside the
        // step deadline. That deadline still bounds the wait, so a stuck child
        // cannot hang the suite.
        let deadline = std::time::Instant::now() + orbit_common::test_env::FIXTURE_STEP_DEADLINE;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "the paced history probe ran past its {:?} deadline",
                    orbit_common::test_env::FIXTURE_STEP_DEADLINE
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        // Reports are a few kilobytes, far below a pipe buffer, so reading after exit cannot block.
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        child
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut stdout)
            .unwrap();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_end(&mut stderr)
            .unwrap();
        assert!(status.success(), "{}", String::from_utf8_lossy(&stderr));
        let mut report: Value = serde_json::from_slice(&stdout).unwrap();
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

#[test]
fn scheduled_task_patch_sets_clears_and_reports_actual_start() {
    isolated(
        "task_contracts::scheduled_task_patch_sets_clears_and_reports_actual_start",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let task = seed_backlog_task(&fixture.runtime, "Scheduled HTTP task");
            let response = patch_task(
                &server,
                &task.id,
                json!({"not_before":"2099-02-01T10:00:00+01:00"}),
            );
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(body_json(response)["not_before"], "2099-02-01T09:00:00Z");
            let preserved = patch_task(&server, &task.id, json!({"not_before":null}));
            assert_eq!(preserved.status(), StatusCode::OK);
            assert_eq!(body_json(preserved)["not_before"], "2099-02-01T09:00:00Z");
            let bad = patch_task(&server, &task.id, json!({"not_before":"tomorrow"}));
            assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
            let error = body_json(bad).to_string();
            assert!(
                error.contains("not_before") && error.contains("tomorrow"),
                "{error}"
            );
            assert_eq!(
                patch_task(&server, &task.id, json!({"not_before": ""})).status(),
                StatusCode::OK
            );
            let shown = body_json(request(&server, &format!("/tasks/{}", task.id)));
            assert!(shown["not_before"].is_null());
            assert!(shown["started_at"].is_null());
            let response = patch_task(&server, &task.id, json!({"status":"in-progress"}));
            assert_eq!(response.status(), StatusCode::OK);
            let shown = body_json(request(&server, &format!("/tasks/{}", task.id)));
            assert!(shown["started_at"].as_str().is_some(), "{shown}");
        },
    );
}

#[test]
fn task_hold_validation_over_http() {
    isolated("task_contracts::task_hold_validation_over_http", || {
        let fixture = Fixture::new();
        let server = fixture.server(true);
        let task = seed_backlog_task(&fixture.runtime, "Hold validation");
        for hold in [
            json!({"reason": "waiting", "until": "tomorrow"}),
            json!(["waiting", "tomorrow"]),
        ] {
            let response = patch_task(&server, &task.id, json!({"hold": hold}));
            assert_eq!(response.status(), StatusCode::OK);
            let body = body_json(response);
            assert_eq!(body["hold"]["reason"], "waiting");
            assert_eq!(body["hold"]["until"], "tomorrow");
        }
        for hold in [
            json!({"reason": "waiting"}),
            json!({"reason": "waiting", "until": "tomorrow", "extra": true}),
            json!({"reason": 1, "until": "tomorrow"}),
            json!(["waiting"]),
            json!({"reason": " ", "until": "tomorrow"}),
            json!({"reason": "waiting\nnow", "until": "tomorrow"}),
        ] {
            assert_eq!(
                patch_task(&server, &task.id, json!({"hold": hold})).status(),
                StatusCode::BAD_REQUEST
            );
        }
        let released = patch_task(&server, &task.id, json!({"hold": {}}));
        assert_eq!(released.status(), StatusCode::OK);
        assert!(body_json(released)["hold"].is_null());
    });
}

#[test]
fn task_creation_shares_hold_tags_schedule_defaults_and_refusals_over_http() {
    isolated(
        "task_contracts::task_creation_shares_hold_tags_schedule_defaults_and_refusals_over_http",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let post =
                |body: Value| server.send("POST", "/api/tasks?workspace=ws_http_fixture", body);

            // Valid hold (object or 2-element array) plus an unrelated explicit tag
            // appends `no-drain` without discarding the explicit tag.
            for hold in [
                json!({"reason": "waiting", "until": "tomorrow"}),
                json!(["waiting", "tomorrow"]),
            ] {
                let response = post(json!({
                    "title": "Held HTTP task",
                    "description": "Created with hold and unrelated tag.",
                    "complexity": "low",
                    "tags": ["docs"],
                    "hold": hold,
                }));
                assert_eq!(response.status(), StatusCode::OK);
                let created = body_json(response);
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
            let scheduled = post(json!({
                "title": "Scheduled HTTP task",
                "description": "Created with RFC 3339 offset.",
                "complexity": "low",
                "not_before": "2099-01-01T11:00:00+02:00",
                "status": "backlog",
            }));
            assert_eq!(scheduled.status(), StatusCode::OK);
            let scheduled_body = body_json(scheduled);
            assert_eq!(
                scheduled_body["not_before"], "2099-01-01T09:00:00Z",
                "{scheduled_body}"
            );
            assert_eq!(scheduled_body["status"], "backlog", "{scheduled_body}");
            let scheduled_id = scheduled_body["id"].as_str().expect("id");
            let fetched = body_json(request(&server, &format!("/tasks/{scheduled_id}")));
            assert_eq!(fetched["not_before"], "2099-01-01T09:00:00Z", "{fetched}");

            // Null `not_before`, null `priority`, `someday` status, and retired `comment` ignored.
            let unscheduled = post(json!({
                "title": "Null fields and retired comment",
                "description": "Exercises defaults and legacy comment handling.",
                "complexity": "low",
                "priority": null,
                "not_before": null,
                "status": "someday",
                "comment": "retired comment should be ignored",
            }));
            assert_eq!(unscheduled.status(), StatusCode::OK);
            let unscheduled_body = body_json(unscheduled);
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

            let count_before = task::list_tasks(&fixture.runtime).expect("tasks").len();

            // Invalid holds, malformed/local schedules, invalid status/complexity,
            // body workspace, and unauthorized operator-only fields write nothing.
            let invalid_cases = [
                ("Release hold", json!({"hold": {}})),
                ("Missing until", json!({"hold": {"reason": "waiting"}})),
                (
                    "Extra hold key",
                    json!({"hold": {"reason": "waiting", "until": "tomorrow", "extra": true}}),
                ),
                (
                    "Non-string hold",
                    json!({"hold": {"reason": 1, "until": "tomorrow"}}),
                ),
                ("Short array hold", json!({"hold": ["waiting"]})),
                (
                    "Blank hold",
                    json!({"hold": {"reason": " ", "until": "tomorrow"}}),
                ),
                (
                    "Newline hold",
                    json!({"hold": {"reason": "waiting\nnow", "until": "tomorrow"}}),
                ),
                ("Bad schedule", json!({"not_before": "tomorrow"})),
                ("Local schedule", json!({"not_before": "2099-01-01T18:00"})),
                ("Invalid status", json!({"status": "done"})),
                ("Unassessed", json!({"complexity": "unassessed"})),
                ("Body workspace", json!({"workspace": "ws_http_fixture"})),
                ("HTTP grant", json!({"granted_tools": ["orbit.task.show"]})),
                ("HTTP labels", json!({"requires_labels": ["gpu"]})),
            ];
            for (title, extra) in invalid_cases {
                let mut body = json!({
                    "title": title,
                    "description": "x",
                    "complexity": "low",
                });
                for (key, value) in extra.as_object().expect("extra object") {
                    body[key] = value.clone();
                }
                let response = post(body.clone());
                assert!(
                    response.status().is_client_error(),
                    "expected 4xx for {body}, got {}",
                    response.status()
                );
            }

            let count_after = task::list_tasks(&fixture.runtime).expect("tasks").len();
            assert_eq!(
                count_after, count_before,
                "refused HTTP creates must not write tasks"
            );
        },
    );
}
