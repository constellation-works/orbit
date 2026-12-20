//! Public proposed-only capture, retry and live authority guarantees.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_core::test_support::fixture_store;
use orbit_types::workspace::WorkspaceCheckoutRole;
use serde_json::{Value, json};

use super::support::{Fixture, Server, error_code, isolated, json_ok};

const ACTION: &str = "/api/tasks/create?workspace=ws_http_fixture";

#[test]
fn workspace_listing_redacts_source_remote_credentials_and_local_paths() {
    isolated(
        "task_create::workspace_listing_redacts_source_remote_credentials_and_local_paths",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);

            // Legacy credentialed URL: userinfo is stripped through the shared
            // listing projection rather than leaked or silently dropped.
            edit_registry(&fixture, |registry| {
                registry.workspaces[0].git_remote =
                    Some("https://operator:fixture-secret@github.com/example/orbit.git".into());
            });
            let workspaces = json_ok(server.get("/api/workspaces"));
            let rows = workspaces.as_array().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows[0]["git_remote"],
                "https://***@github.com/example/orbit.git"
            );
            assert!(!workspaces.to_string().contains("fixture-secret"));

            // Local filesystem path: redacted to `<local-path>` instead of
            // exposing host paths on the HTTP API.
            edit_registry(&fixture, |registry| {
                registry.workspaces[0].git_remote = Some("/Users/operator/private-repo".into());
            });
            let workspaces = json_ok(server.get("/api/workspaces"));
            assert_eq!(workspaces[0]["git_remote"], "<local-path>");
            assert!(!workspaces.to_string().contains("private-repo"));

            // Ambiguous or delimiter-bearing credentials stay on the wire as
            // the shared placeholder, with no credential text.
            for (remote, leaked) in [
                (
                    "https://deploy:abc/def@github.com/example/tasks.git",
                    "abc/def",
                ),
                ("https://deploy:ab?cd@host/repo", "ab?cd"),
                ("deploy:p@ss:word@github.com:example/tasks.git", "p@ss:word"),
            ] {
                edit_registry(&fixture, |registry| {
                    registry.workspaces[0].git_remote = Some(remote.into());
                });
                let workspaces = json_ok(server.get("/api/workspaces"));
                assert_eq!(workspaces[0]["git_remote"], "***", "{remote}");
                assert!(
                    !workspaces.to_string().contains(leaked),
                    "{remote} leaked {leaked} in {workspaces}"
                );
            }

            // A malformed scp credential keeps the redacted fragment and drops
            // the password. The field stays present so callers can tell a
            // redacted remote from an omitted one.
            edit_registry(&fixture, |registry| {
                registry.workspaces[0].git_remote = Some("deploy:hunter2@github.com:".into());
            });
            let workspaces = json_ok(server.get("/api/workspaces"));
            assert_eq!(workspaces[0]["git_remote"], "***@github.com:");
            assert!(!workspaces.to_string().contains("hunter2"));

            // Credential-free portable remote is preserved verbatim.
            edit_registry(&fixture, |registry| {
                registry.workspaces[0].git_remote =
                    Some("https://github.com/example/orbit.git".into());
            });
            let workspaces = json_ok(server.get("/api/workspaces"));
            assert_eq!(
                workspaces[0]["git_remote"],
                "https://github.com/example/orbit.git"
            );

            // Absent remote omits the `git_remote` field.
            edit_registry(&fixture, |registry| {
                registry.workspaces[0].git_remote = None;
            });
            let workspaces = json_ok(server.get("/api/workspaces"));
            assert!(workspaces[0].get("git_remote").is_none());
        },
    );
}

#[test]
fn workspace_listing_revalidates_removed_checkout_without_persisting_status() {
    isolated(
        "task_create::workspace_listing_revalidates_removed_checkout_without_persisting_status",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let initial = json_ok(server.get("/api/workspaces"));
            assert_eq!(initial[0]["status"], "active");
            let registry_path = fixture.global.join("workspaces.json");
            let before = std::fs::read(&registry_path).unwrap();
            let moved = fixture.work.with_extension("removed");
            std::fs::rename(&fixture.work, &moved).unwrap();
            let missing = json_ok(server.get("/api/workspaces"));
            assert_eq!(missing[0]["id"], initial[0]["id"]);
            assert_eq!(missing[0]["status"], "invalid");
            assert!(
                !server
                    .get("/api/tasks?workspace=ws_http_fixture")
                    .status()
                    .is_success()
            );
            assert_eq!(std::fs::read(&registry_path).unwrap(), before);
            std::fs::rename(&moved, &fixture.work).unwrap();
            let restored = json_ok(server.get("/api/workspaces"));
            assert_eq!(restored[0]["status"], "active");
            assert_eq!(std::fs::read(&registry_path).unwrap(), before);
        },
    );
}

/// The listing used to persist a pending registry migration on every reload.
/// It lists one row per local checkout (replicas included, checkoutless
/// catalog entries omitted) with each status validated in memory.
#[test]
fn workspace_listing_keeps_bindings_and_never_migrates_the_registry() {
    isolated(
        "task_create::workspace_listing_keeps_bindings_and_never_migrates_the_registry",
        || {
            let fixture = Fixture::new();
            let registry_path = fixture.global.join("workspaces.json");
            let mut registry: Value =
                serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
            let owner = registry["workspaces"][0].clone();
            let replica_dir = fixture.path("replica/.orbit");
            orbit_common::fs::io::create_private_dir_all(&replica_dir).unwrap();
            orbit_common::fs::io::atomic_write_text(
                &replica_dir.join("config.yaml"),
                "schema_version: 1\nworkspace_id: ws_replica\n",
            )
            .unwrap();
            let gone = fixture.path("gone");
            for (id, owner_machine_id) in [
                ("replica", json!("hm_remote_owner")),
                ("catalog", json!("hm_remote_owner")),
                ("gone", owner["owner_machine_id"].clone()),
            ] {
                let mut row = owner.clone();
                row["id"] = json!(format!("ws_{id}"));
                row["name"] = json!(id);
                row["owner_machine_id"] = owner_machine_id;
                registry["workspaces"].as_array_mut().unwrap().push(row);
            }
            let checkouts = registry["checkouts"].as_array_mut().unwrap();
            checkouts.push(json!({
                "workspace_id": "ws_replica", "repo_root": fixture.path("replica"),
                "orbit_dir": replica_dir, "role": "replica", "owner_machine_id": "hm_remote_owner",
            }));
            checkouts.push(json!({
                "workspace_id": "ws_gone", "repo_root": gone,
                "orbit_dir": gone.join(".orbit"), "role": "owner",
            }));
            // A legacy owner row without its owner id, which a migrating load
            // would canonicalize and save.
            registry["workspaces"][0]
                .as_object_mut()
                .unwrap()
                .remove("owner_machine_id");
            let before = serde_json::to_vec_pretty(&registry).unwrap();
            orbit_common::fs::io::atomic_write_bytes(&registry_path, &before).unwrap();

            let server = fixture.server(true);
            let listed = json_ok(server.get("/api/workspaces"));
            let rows = listed.as_array().unwrap();
            let ids = rows.iter().map(|row| row["id"].clone()).collect::<Vec<_>>();
            assert_eq!(
                ids,
                [
                    json!("ws_http_fixture"),
                    json!("ws_replica"),
                    json!("ws_gone")
                ]
            );
            let mut keys = rows[0]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>();
            keys.sort();
            assert_eq!(
                keys,
                [
                    "checkout_role",
                    "creation_binding",
                    "id",
                    "is_default",
                    "name",
                    "orbit_dir",
                    "owner_machine_id",
                    "root",
                    "status",
                ]
            );
            assert_eq!(rows[0]["owner_machine_id"], json!(fixture.machine_id()));
            assert_eq!(rows[0]["checkout_role"], "owner");
            assert_eq!(rows[1]["checkout_role"], "replica");
            assert_eq!(rows[1]["owner_machine_id"], "hm_remote_owner");
            for (row, status) in rows.iter().zip(["active", "active", "invalid"]) {
                assert_eq!(row["status"], status, "{listed}");
            }
            assert!(
                std::fs::read(&registry_path).unwrap() == before,
                "listing must leave workspaces.json byte-for-byte unchanged"
            );

            // A malformed registry is reported, never served as an empty list:
            // the dashboard keeps the snapshot it already validated.
            orbit_common::fs::io::atomic_write_text(&registry_path, "{").unwrap();
            assert_eq!(json_ok(server.get("/api/workspaces")), listed);
        },
    );
}

fn proposal(server: &Server) -> Value {
    let workspaces = json_ok(server.get("/api/workspaces"));
    json!({
        "request_id": "proposal-recovery-1", "binding": workspaces[0]["creation_binding"],
        "title": "Capture a proposed task", "description": "Human-authored description",
        "complexity": "low", "acceptance_criteria": ["One task survives retries"],
    })
}

fn edit_registry(
    fixture: &Fixture,
    edit: impl FnOnce(&mut orbit_types::workspace::WorkspaceRegistry),
) {
    let path = orbit_registry::workspace_registry::registry_path_for(&fixture.global);
    let mut registry = orbit_registry::workspace_registry::load_registry_from(&path).unwrap();
    edit(&mut registry);
    orbit_registry::workspace_registry::save_registry_to(&registry, &path).unwrap();
}

fn task_registry(
    fixture: &Fixture,
) -> fixture_store::maintenance::task_registry::TaskRegistryStore {
    use orbit_core::test_support::fixture_store::maintenance::task_registry::{
        TaskRegistryStore, task_registry_path,
    };
    TaskRegistryStore::open(&task_registry_path(&fixture.global)).unwrap()
}

#[test]
fn receipt_recovery_does_not_read_or_repair_damaged_sidecars() {
    isolated(
        "task_create::receipt_recovery_does_not_read_or_repair_damaged_sidecars",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let body = proposal(&server);
            let receipt = json_ok(server.send("POST", ACTION, body.clone()));
            assert_eq!(receipt.as_object().unwrap().len(), 3);
            let id = receipt["id"].as_str().unwrap();
            let binding = task_registry(&fixture)
                .find_task_binding(id)
                .unwrap()
                .unwrap();
            let comments = binding.canonical_path.join("comments.jsonl");
            let original = std::fs::read(&comments).unwrap();
            let damaged = b"not a JSON comment\n{}\n";
            std::fs::write(&comments, damaged).unwrap();
            let detail = format!("/api/tasks/{id}?workspace=ws_http_fixture");
            assert_eq!(server.get(&detail).status().as_u16(), 500);
            // Restart rules out recovery from an in-memory successful response.
            drop(server);
            let server = fixture.server(true);
            std::thread::scope(|scope| {
                let requests: Vec<_> = (0..2)
                    .map(|_| scope.spawn(|| json_ok(server.send("POST", ACTION, body.clone()))))
                    .collect();
                for request in requests {
                    assert_eq!(request.join().unwrap(), receipt);
                }
            });
            let mut changed = body.clone();
            changed["title"] = json!("Changed input with damaged comments");
            let response = server.send("POST", ACTION, changed);
            assert_eq!(response.status().as_u16(), 400);
            assert!(response.json::<Value>().unwrap().get("id").is_none());
            assert_eq!(server.get(&detail).status().as_u16(), 500);
            assert_eq!(std::fs::read(&comments).unwrap(), damaged);
            std::fs::write(&comments, original).unwrap();
            task::update_task_as_human(
                &fixture.runtime,
                id,
                TaskUpdateParams {
                    upsert_artifacts: vec![orbit_types::task::TaskArtifact {
                        path: "receipt-evidence.txt".into(),
                        media_type: "text/plain".into(),
                        content: b"original evidence".to_vec(),
                        created_by: None,
                    }],
                    ..Default::default()
                },
                "human".into(),
            )
            .unwrap();
            let manifest: orbit_types::task::ArtifactManifestV2 = serde_yaml::from_str(
                &std::fs::read_to_string(binding.canonical_path.join("artifacts/manifest.yaml"))
                    .unwrap(),
            )
            .unwrap();
            let blob = binding
                .canonical_path
                .join("artifacts")
                .join(&manifest.files[0].blob);
            let artifact_path =
                format!("/api/tasks/{id}/artifacts/receipt-evidence.txt?workspace=ws_http_fixture");
            let response = server.get(&artifact_path);
            assert!(response.status().is_success());
            assert_eq!(response.text().unwrap(), "original evidence");
            std::fs::rename(&blob, binding.canonical_path.join("saved-evidence.txt")).unwrap();
            assert_eq!(json_ok(server.send("POST", ACTION, body)), receipt);
            assert_eq!(server.get(&detail).status().as_u16(), 500);
            assert!(!server.get(&artifact_path).status().is_success());
            assert!(
                !blob.exists(),
                "replay must not repair or conceal missing payloads"
            );
            assert_eq!(
                task_registry(&fixture)
                    .tasks_for_workspace("ws_http_fixture")
                    .unwrap()
                    .len(),
                1
            );
        },
    );
}

#[test]
fn receipt_recovery_requires_committed_matching_identity_and_reuses_reservation() {
    isolated(
        "task_create::receipt_recovery_requires_committed_matching_identity_and_reuses_reservation",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let mut body = proposal(&server);
            let template = json_ok(server.send("POST", ACTION, body.clone()));
            let registry = task_registry(&fixture);
            let template_binding = registry
                .find_task_binding(template["id"].as_str().unwrap())
                .unwrap()
                .unwrap();
            let mut envelope: orbit_types::task::TaskEnvelopeV2 = serde_yaml::from_str(
                &std::fs::read_to_string(template_binding.canonical_path.join("task.yaml"))
                    .unwrap(),
            )
            .unwrap();
            body["request_id"] = json!("interrupted-proposal");
            let mut input: orbit_core::app::task::ProposedTaskInput =
                serde_json::from_value(body.clone()).unwrap();
            input.task_type = Some(orbit_types::task::TaskType::Chore);
            let digest =
                orbit_common::security::release::sha256_hex(serde_json::to_vec(&input).unwrap());
            let id = registry.allocate_task_id("ws_http_fixture").unwrap();
            let connection = rusqlite::Connection::open(
                fixture_store::maintenance::task_registry::task_registry_path(&fixture.global),
            )
            .unwrap();
            connection
                .execute(
                    "INSERT INTO task_action_keys VALUES (?1, ?2, ?3, ?4)",
                    rusqlite::params![
                        "ws_http_fixture",
                        "dashboard-create:interrupted-proposal",
                        id,
                        digest
                    ],
                )
                .unwrap();
            let path = registry
                .canonical_task_bundle_path("ws_http_fixture", &id)
                .unwrap();
            std::fs::create_dir_all(&path).unwrap();
            envelope.id = id.clone();
            std::fs::write(
                path.join("task.yaml"),
                serde_yaml::to_string(&envelope).unwrap(),
            )
            .unwrap();
            let assert_refused = || {
                let response = server.send("POST", ACTION, body.clone());
                assert!(!response.status().is_success());
                assert!(response.json::<Value>().unwrap().get("id").is_none());
                let reserved: String = connection
                    .query_row(
                        "SELECT task_id FROM task_action_keys WHERE action_key = ?1",
                        ["dashboard-create:interrupted-proposal"],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(reserved, id, "a refused replay retains its allocation");
            };
            // A valid envelope alone is not a committed bundle.
            assert_refused();
            assert!(registry.find_task_binding(&id).unwrap().is_none());
            // Even a registration cannot turn a missing or mismatched envelope
            // into a historical receipt.
            registry
                .register_task_bundle(&id, "ws_http_fixture", &path)
                .unwrap();
            std::fs::rename(path.join("task.yaml"), path.join("saved-envelope.yaml")).unwrap();
            assert_refused();
            envelope.id = template["id"].as_str().unwrap().into();
            std::fs::write(
                path.join("task.yaml"),
                serde_yaml::to_string(&envelope).unwrap(),
            )
            .unwrap();
            assert_refused();
            // A contradictory owner binding must fail closed as well.
            registry
                .register_workspace(
                    fixture_store::maintenance::task_registry::RegisterWorkspaceParams {
                        partition_id: "ws_other_owner".into(),
                        slug: "other".into(),
                        repo_fingerprint: None,
                    },
                )
                .unwrap();
            connection.execute("UPDATE task_bundle_bindings SET workspace_id = 'ws_other_owner' WHERE task_id = ?1", [&id]).unwrap();
            envelope.id = id.clone();
            std::fs::write(
                path.join("task.yaml"),
                serde_yaml::to_string(&envelope).unwrap(),
            )
            .unwrap();
            assert_refused();
            connection.execute("UPDATE task_bundle_bindings SET workspace_id = 'ws_http_fixture' WHERE task_id = ?1", [&id]).unwrap();
            connection
                .execute(
                    "UPDATE task_bundle_bindings SET canonical_path = ?1 WHERE task_id = ?2",
                    rusqlite::params![template_binding.canonical_path.to_str().unwrap(), id],
                )
                .unwrap();
            assert_refused();
            connection
                .execute(
                    "UPDATE task_bundle_bindings SET canonical_path = ?1 WHERE task_id = ?2",
                    rusqlite::params![path.to_str().unwrap(), id],
                )
                .unwrap();
            registry
                .unregister_task_bundle(&id, "ws_http_fixture")
                .unwrap();
            // Retain the interrupted bytes outside the canonical namespace. The
            // same request can now publish, using its original reserved ID.
            std::fs::rename(&path, fixture.path("interrupted-bundle")).unwrap();
            let receipt = json_ok(server.send("POST", ACTION, body.clone()));
            assert_eq!(receipt["id"], id);
            // A complete publication interrupted before registration is
            // reconciled by the existing recovery path, without a new task.
            registry
                .unregister_task_bundle(&id, "ws_http_fixture")
                .unwrap();
            assert_eq!(json_ok(server.send("POST", ACTION, body)), receipt);
            assert_eq!(
                json_ok(server.get(&format!("/api/tasks/{id}?workspace=ws_http_fixture")))["id"],
                id
            );
            assert_eq!(
                registry
                    .tasks_for_workspace("ws_http_fixture")
                    .unwrap()
                    .len(),
                2
            );
        },
    );
}

#[test]
fn proposed_creation_is_atomic_and_receipt_survives_mutation_and_restart() {
    isolated(
        "task_create::proposed_creation_is_atomic_and_receipt_survives_mutation_and_restart",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let body = proposal(&server);
            let receipts = std::thread::scope(|scope| {
                let requests: Vec<_> = (0..2)
                    .map(|_| scope.spawn(|| json_ok(server.send("POST", ACTION, body.clone()))))
                    .collect();
                requests
                    .into_iter()
                    .map(|request| request.join().unwrap())
                    .collect::<Vec<_>>()
            });
            assert_eq!(receipts[0], receipts[1]);
            let receipt = &receipts[0];
            assert_eq!(receipt.as_object().unwrap().len(), 3);
            assert_eq!(receipt["workspace_id"], "ws_http_fixture");
            assert_eq!(receipt["request_id"], body["request_id"]);
            let mut canonical = body.clone();
            canonical["priority"] = json!("medium");
            canonical["task_type"] = json!("chore");
            canonical["title"] = json!("  Capture a proposed task  ");
            assert_eq!(json_ok(server.send("POST", ACTION, canonical)), *receipt);
            let id = receipt["id"].as_str().unwrap();
            let task = json_ok(server.get(&format!("/api/tasks/{id}?workspace=ws_http_fixture")));
            assert_eq!(task["status"], "proposed");
            assert_eq!(task["created_by"], "human");
            assert_eq!(task["complexity"], "low");
            assert_eq!(task["acceptance_criteria"], body["acceptance_criteria"]);
            task::update_task_as_human(
                &fixture.runtime,
                id,
                TaskUpdateParams {
                    title: Some("Changed after original creation".into()),
                    ..Default::default()
                },
                "human".into(),
            )
            .unwrap();
            let mut changed = body.clone();
            changed["title"] = json!("Another task");
            assert!(!server.send("POST", ACTION, changed).status().is_success());
            assert_eq!(json_ok(server.send("POST", ACTION, body.clone())), *receipt);
            // A damaged linked run makes mutable task-detail projection fail.
            // Creation lookup needs neither that projection nor the run store.
            fixture.seed_run(
                "proposal-projection",
                "fixture",
                orbit_types::workflow::JobRunState::Success,
            );
            task::force_update_task_with_identity(
                &fixture.runtime,
                id,
                TaskUpdateParams {
                    status: Some(orbit_types::task::TaskStatus::Review),
                    job_run_id: Some(Some("proposal-projection".into())),
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap();
            let run_store = fixture.runtime.stored().sqlite_store().unwrap();
            let connection = run_store.connection();
            connection.lock().unwrap().execute(
                "UPDATE job_runs SET state = 'invalid-projection' WHERE run_id = 'proposal-projection'", [],
            ).unwrap();
            assert_eq!(
                server
                    .get(&format!("/api/tasks/{id}?workspace=ws_http_fixture"))
                    .status()
                    .as_u16(),
                500
            );
            assert_eq!(json_ok(server.send("POST", ACTION, body.clone())), *receipt);
            connection
                .lock()
                .unwrap()
                .execute(
                    "UPDATE job_runs SET state = 'success' WHERE run_id = 'proposal-projection'",
                    [],
                )
                .unwrap();
            // Discarding the first response models a committed write with no client
            // receipt; a new server must recover it from durable action keys.
            drop(server);
            let restarted = fixture.server(true);
            assert_eq!(
                proposal(&restarted)["binding"],
                body["binding"],
                "binding survives restart"
            );
            assert_eq!(
                json_ok(restarted.send("POST", ACTION, body.clone())),
                *receipt
            );
            assert_eq!(task::list_tasks(fixture.runtime.stored()).unwrap().len(), 1);
        },
    );
}

#[test]
fn proposed_creation_refuses_invalid_selection_authority_and_input_without_writes() {
    isolated(
        "task_create::proposed_creation_refuses_invalid_selection_authority_and_input_without_writes",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let body = proposal(&server);
            for path in [
                "/api/tasks/create",
                "/api/tasks/create?workspace=",
                "/api/tasks/create?workspace=unknown",
                "/api/tasks/create?workspace=ws_http_fixture&workspace=ws_http_fixture",
            ] {
                assert!(
                    !server
                        .send("POST", path, body.clone())
                        .status()
                        .is_success(),
                    "{path}"
                );
            }
            for (field, value) in [
                ("title", json!("  ")),
                ("acceptance_criteria", json!([])),
                ("acceptance_criteria", json!([" "])),
                ("complexity", json!("unassessed")),
                ("complexity", json!("made-up")),
                ("priority", json!("made-up")),
                ("request_id", json!("")),
                ("request_id", json!("/unsafe")),
                ("request_id", json!("x".repeat(129))),
                ("status", json!("backlog")),
                ("force", json!(true)),
                ("system_created", json!(true)),
                ("model", json!("codex")),
                ("authority", json!("operator")),
                ("crew", json!("other")),
            ] {
                let mut invalid = body.clone();
                invalid[field] = value;
                assert!(
                    !server.send("POST", ACTION, invalid).status().is_success(),
                    "{field}"
                );
            }
            for (header, value) in [
                ("origin", "http://evil.example"),
                ("host", "evil.example"),
                ("sec-fetch-site", "cross-site"),
            ] {
                let request = server.request("POST", ACTION);
                let request = if header == "origin" {
                    request
                } else {
                    request.header("origin", &server.origin)
                };
                let response = request.header(header, value).json(&body).send().unwrap();
                assert_eq!(response.status().as_u16(), 403, "{header}");
            }
            // Regression: duplicate Origin headers previously checked only the
            // first value, admitting a legacy write with a conflicting origin.
            let duplicate_origin = server.request("POST", "/api/tasks?workspace=ws_http_fixture")
                .header("origin", &server.origin).header("origin", "http://evil.example")
                .json(&json!({"title": "Forbidden duplicate origin", "description": "Must not be stored", "complexity": "low"}))
                .send().unwrap();
            assert_eq!(duplicate_origin.status().as_u16(), 403);
            let malformed = server
                .request("POST", ACTION)
                .header("origin", &server.origin)
                .header("content-type", "application/json")
                .body("{")
                .send()
                .unwrap();
            assert!(!malformed.status().is_success());
            let unprivileged = fixture.server(false);
            let denied = unprivileged.send("POST", ACTION, body.clone());
            assert_eq!(denied.status().as_u16(), 403);
            let denied_body: Value = denied.json().unwrap();
            assert_eq!(denied_body["code"], "authorization_denied", "{denied_body}");
            assert_eq!(
                denied_body["operation"], "orbit.desktop.task.edit",
                "{denied_body}"
            );
            assert!(denied_body.get("id").is_none(), "{denied_body}");
            // Early task-app session admission precedes body and workspace parsing.
            let denied_malformed = unprivileged
                .request("POST", "/api/tasks/create")
                .header("origin", &unprivileged.origin)
                .header("content-type", "application/json")
                .body("{")
                .send()
                .unwrap();
            assert_eq!(denied_malformed.status().as_u16(), 403);
            assert_eq!(
                denied_malformed.json::<Value>().unwrap()["code"],
                "authorization_denied"
            );
            // A registered replica with a matching binding token still hits the
            // shared owner-host rule in the task app and returns 403 `{error}`.
            let replica = Fixture::replica_of("hm_remote_owner");
            let replica_server = replica.server(true);
            let replica_body = proposal(&replica_server);
            let replica_refused = replica_server.send("POST", ACTION, replica_body);
            assert_eq!(replica_refused.status().as_u16(), 403);
            let replica_refused_body: Value = replica_refused.json().unwrap();
            assert!(
                replica_refused_body["error"]
                    .as_str()
                    .is_some_and(|message| message.contains("hm_remote_owner")),
                "{replica_refused_body}"
            );
            assert!(replica_refused_body.get("id").is_none());
            edit_registry(&fixture, |registry| {
                registry.checkouts[0].repo_root = fixture.path("missing-checkout")
            });
            assert!(!server.send("POST", ACTION, body).status().is_success());
            assert!(
                task::list_tasks(fixture.runtime.stored())
                    .unwrap()
                    .is_empty()
            );
        },
    );
}

#[test]
fn uncertain_retry_workspace_unavailable_is_typed_and_recovers_original_receipt() {
    isolated(
        "task_create::uncertain_retry_workspace_unavailable_is_typed_and_recovers_original_receipt",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let body = proposal(&server);
            // First attempt commits; discarding this receipt models the lost
            // response that leaves the browser with only its frozen key.
            let receipt = json_ok(server.send("POST", ACTION, body.clone()));
            assert_eq!(task::list_tasks(fixture.runtime.stored()).unwrap().len(), 1);
            // The workspace becomes unavailable before the uncertain retry.
            // The refusal is environmental (live registry state, checked
            // before the idempotent key lookup), so it stays a 400 but must
            // carry the typed workspace_unavailable code that tells the
            // client to retain its frozen submission, and must not create
            // or leak a receipt.
            let registry_path =
                orbit_registry::workspace_registry::registry_path_for(&fixture.global);
            let original_registry = std::fs::read(&registry_path).unwrap();
            edit_registry(&fixture, |registry| {
                registry.checkouts[0].repo_root = fixture.path("missing-checkout");
            });
            let refused = error_code(
                server.send("POST", ACTION, body.clone()),
                400,
                "workspace_unavailable",
            );
            assert!(refused.get("id").is_none(), "{refused}");
            assert_eq!(task::list_tasks(fixture.runtime.stored()).unwrap().len(), 1);
            // A fresh first attempt while unavailable is likewise refused
            // before any write, so clearing it on the client loses nothing.
            let mut fresh = body.clone();
            fresh["request_id"] = json!("proposal-while-unavailable");
            let fresh_refused = error_code(
                server.send("POST", ACTION, fresh.clone()),
                400,
                "workspace_unavailable",
            );
            assert!(fresh_refused.get("id").is_none(), "{fresh_refused}");
            assert_eq!(task::list_tasks(fixture.runtime.stored()).unwrap().len(), 1);
            // After reactivation the retained frozen submission (same
            // request_id and payload) returns the original receipt, and the
            // fresh attempt can still be submitted as its own proposal.
            std::fs::write(&registry_path, &original_registry).unwrap();
            assert_eq!(json_ok(server.send("POST", ACTION, body.clone())), receipt);
            assert_eq!(task::list_tasks(fixture.runtime.stored()).unwrap().len(), 1);
            let fresh_receipt = json_ok(server.send("POST", ACTION, fresh));
            assert_ne!(fresh_receipt["id"], receipt["id"]);
            assert_eq!(task::list_tasks(fixture.runtime.stored()).unwrap().len(), 2);
            // A genuinely body-definitive refusal (changed payload under a
            // committed key) stays a plain 400 without the environmental
            // code, so the client may clear and correct it.
            let mut changed = body.clone();
            changed["title"] = json!("Another task");
            let response = server.send("POST", ACTION, changed);
            assert_eq!(response.status().as_u16(), 400);
            let refused_body: Value = response.json().unwrap();
            assert!(refused_body.get("id").is_none(), "{refused_body}");
            assert_ne!(
                refused_body.get("code"),
                Some(&json!("workspace_unavailable")),
                "{refused_body}"
            );
            // A 415 framework refusal is likewise not environmental.
            let unsupported = server
                .request("POST", ACTION)
                .header("origin", &server.origin)
                .header("content-type", "text/plain")
                .body("{}")
                .send()
                .unwrap();
            assert_eq!(unsupported.status().as_u16(), 415);
            assert_eq!(task::list_tasks(fixture.runtime.stored()).unwrap().len(), 2);
        },
    );
}

#[test]
fn replay_rechecks_live_permission_owner_role_binding_and_registry() {
    isolated(
        "task_create::replay_rechecks_live_permission_owner_role_binding_and_registry",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let body = proposal(&server);
            let receipt = json_ok(server.send("POST", ACTION, body.clone()));
            // A historical receipt remains behind live authorization even when
            // normal task materialization would fail on mutable corruption.
            let binding = task_registry(&fixture)
                .find_task_binding(receipt["id"].as_str().unwrap())
                .unwrap()
                .unwrap();
            let comments = binding.canonical_path.join("comments.jsonl");
            let original_comments = std::fs::read(&comments).unwrap();
            std::fs::write(&comments, b"invalid comment JSON\n{}\n").unwrap();
            let assert_refused = |server: &Server| {
                let response = server.send("POST", ACTION, body.clone());
                assert!(
                    response.status().is_client_error(),
                    "authority refusal must precede damaged-bundle reads: {}",
                    response.status()
                );
                let refused: Value = response.json().unwrap();
                assert!(
                    refused.get("id").is_none(),
                    "historical receipts cannot leak: {refused}"
                );
            };
            let cross_origin = server
                .request("POST", ACTION)
                .header("origin", "http://evil.example")
                .json(&body)
                .send()
                .unwrap();
            assert_eq!(cross_origin.status().as_u16(), 403);
            assert!(cross_origin.json::<Value>().unwrap().get("id").is_none());
            let denied = fixture.server(false);
            assert_refused(&denied);
            let config_path = fixture
                .global
                .join(orbit_registry::machine_identity::CONFIG_TOML_FILE);
            let config = std::fs::read_to_string(&config_path).unwrap();
            let changed_identity = config.replace(&fixture.machine_id(), "hm_bbbbbbbbbbbbbbbb");
            assert_ne!(changed_identity, config);
            std::fs::write(&config_path, changed_identity).unwrap();
            let mismatched = server.send("POST", ACTION, body.clone());
            assert_eq!(mismatched.status().as_u16(), 403);
            let mismatched_body: Value = mismatched.json().unwrap();
            assert!(
                mismatched_body["error"]
                    .as_str()
                    .is_some_and(|message| message.contains("owner host")),
                "{mismatched_body}"
            );
            assert!(mismatched_body.get("id").is_none(), "{mismatched_body}");
            std::fs::write(&config_path, config).unwrap();
            assert_eq!(json_ok(server.send("POST", ACTION, body.clone())), receipt);
            let registry_path =
                orbit_registry::workspace_registry::registry_path_for(&fixture.global);
            let original = std::fs::read(&registry_path).unwrap();
            for mutation in 0..4 {
                edit_registry(&fixture, |registry| match mutation {
                    0 => {
                        registry.workspaces[0].owner_machine_id = Some("hm_other_owner".into());
                        registry.checkouts[0].role = Some(WorkspaceCheckoutRole::Replica);
                        registry.checkouts[0].owner_machine_id = Some("hm_other_owner".into());
                    }
                    1 => {
                        registry.checkouts[0].role = Some(WorkspaceCheckoutRole::Replica);
                        registry.checkouts[0].owner_machine_id = Some("hm_role_owner".into());
                        registry.workspaces[0].owner_machine_id = Some("hm_role_owner".into());
                    }
                    2 => registry.workspaces[0].base_branch = "rebound-branch".into(),
                    _ => registry.checkouts[0].repo_root = fixture.path("missing-checkout"),
                });
                assert_refused(&server);
                std::fs::write(&registry_path, &original).unwrap();
                assert_eq!(json_ok(server.send("POST", ACTION, body.clone())), receipt);
            }
            std::fs::write(&registry_path, b"not valid registry JSON").unwrap();
            assert_refused(&server);
            std::fs::write(&registry_path, &original).unwrap();
            assert_eq!(json_ok(server.send("POST", ACTION, body)), receipt);
            std::fs::write(&comments, original_comments).unwrap();
            assert_eq!(task::list_tasks(fixture.runtime.stored()).unwrap().len(), 1);
        },
    );
}
