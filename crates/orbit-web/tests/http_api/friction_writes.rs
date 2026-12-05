//! Dashboard friction writes reach the friction tools' input check, as the
//! CLI and MCP do: a field the tool does not declare is reported, not dropped
//! on the way.

use serde_json::{Value, json};

use super::support::{Fixture, isolated, json_ok};

const WORKSPACE: &str = "?workspace=ws_http_fixture";

/// The unknown-field audit rows written for `tool`, as `(field, tool)` pairs.
fn unknown_field_rows(fixture: &Fixture, tool: &str) -> Vec<(String, String)> {
    orbit_core::app::audit::list_audit_events(
        &fixture.runtime,
        None,
        Some(tool.to_string()),
        None,
        None,
        100,
    )
    .expect("list audit events")
    .into_iter()
    .filter(|event| event.command == "tool_input")
    .map(|event| {
        let arguments: Value =
            serde_json::from_str(event.arguments_json.as_deref().expect("audit arguments"))
                .expect("audit arguments JSON");
        (
            arguments["field"].as_str().expect("field").to_string(),
            arguments["tool_name"].as_str().expect("tool").to_string(),
        )
    })
    .collect()
}

#[test]
fn dashboard_friction_writes_forward_undeclared_fields_to_the_tool_entry() {
    isolated(
        "friction_writes::dashboard_friction_writes_forward_undeclared_fields_to_the_tool_entry",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);

            let created = json_ok(server.send(
                "POST",
                &format!("/api/frictions{WORKSPACE}"),
                json!({"body": "Dashboard friction with an extra field", "severity": "high"}),
            ));
            let id = created["id"].as_str().expect("friction id");
            assert_eq!(
                unknown_field_rows(&fixture, "orbit.friction.add"),
                [("severity".to_string(), "orbit.friction.add".to_string())]
            );

            let updated = json_ok(server.send(
                "PATCH",
                &format!("/api/frictions/{id}{WORKSPACE}"),
                json!({"status": "triaged", "priority": 1}),
            ));
            assert_eq!(updated["status"], "triaged");
            assert_eq!(
                unknown_field_rows(&fixture, "orbit.friction.update"),
                [("priority".to_string(), "orbit.friction.update".to_string())]
            );
        },
    );
}

#[test]
fn dashboard_friction_requests_write_no_invocation_audit_row() {
    isolated(
        "friction_writes::dashboard_friction_requests_write_no_invocation_audit_row",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);

            let created = json_ok(server.send(
                "POST",
                &format!("/api/frictions{WORKSPACE}"),
                json!({"body": "Dashboard friction audit fixture"}),
            ));
            let id = created["id"].as_str().expect("friction id");
            json_ok(server.get(&format!("/api/frictions{WORKSPACE}")));
            json_ok(server.send(
                "PATCH",
                &format!("/api/frictions/{id}{WORKSPACE}"),
                json!({"status": "triaged"}),
            ));

            let rows = orbit_core::app::audit::list_audit_events(
                &fixture.runtime,
                None,
                None,
                None,
                None,
                100,
            )
            .expect("list audit events")
            .into_iter()
            .filter(|event| {
                event.command == "friction"
                    || event
                        .tool_name
                        .as_deref()
                        .is_some_and(|tool| tool.starts_with("orbit.friction"))
            })
            .map(|event| (event.command, event.subcommand, event.tool_name))
            .collect::<Vec<_>>();
            assert!(
                rows.is_empty(),
                "the dashboard audits no friction call: {rows:?}"
            );
        },
    );
}

#[test]
fn dashboard_friction_routes_take_canonical_and_qualified_ids() {
    isolated(
        "friction_writes::dashboard_friction_routes_take_canonical_and_qualified_ids",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);

            let created = json_ok(server.send(
                "POST",
                &format!("/api/frictions{WORKSPACE}"),
                json!({"body": "Dashboard friction addressed three ways"}),
            ));
            let id = created["id"].as_str().expect("friction id");
            let canonical = created["canonical_id"].as_str().expect("canonical id");
            let qualified = format!(
                "{}:{id}",
                created["workspace_id"].as_str().expect("workspace id")
            );

            let shown = json_ok(server.get(&format!("/api/frictions/{canonical}{WORKSPACE}")));
            assert_eq!(shown["id"], id);
            assert_eq!(shown["canonical_id"], canonical);
            assert!(shown["tag_options"].is_array());

            let updated = json_ok(server.send(
                "PATCH",
                &format!("/api/frictions/{canonical}{WORKSPACE}"),
                json!({"status": "triaged"}),
            ));
            assert_eq!(updated["id"], id);
            assert_eq!(updated["status"], "triaged");
            let listed = json_ok(server.get(&format!("/api/frictions{WORKSPACE}")));
            assert_eq!(listed["stats"]["triaged"], 1, "{listed}");

            let resolved = json_ok(server.send(
                "POST",
                &format!("/api/frictions/{qualified}/resolve{WORKSPACE}"),
                json!({}),
            ));
            assert_eq!(resolved["canonical_id"], canonical);
            assert_eq!(resolved["status"], "resolved");
            let bare = json_ok(server.get(&format!("/api/frictions/{id}{WORKSPACE}")));
            assert_eq!(bare["status"], "resolved");
            let listed = json_ok(server.get(&format!("/api/frictions{WORKSPACE}")));
            assert_eq!(listed["stats"]["resolved"], 1, "{listed}");
        },
    );
}

#[test]
fn shared_reads_scope_before_paging_and_counting() {
    isolated(
        "friction_writes::shared_reads_scope_before_paging_and_counting",
        || {
            use super::support::add_workspace;
            use orbit_registry::workspace_registry::{
                load_registry_from, registry_path_for, save_registry_to,
            };

            let fixture = Fixture::new();
            let other = add_workspace(&fixture, "ws_reporting_other", "reporting-other");
            use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
            use orbit_types::task::TaskStatus;
            for (runtime, title) in [
                (&fixture.runtime, "Local completion"),
                (&other, "Peer completion one"),
                (&other, "Peer completion two"),
            ] {
                let task = task::add_task(
                    runtime,
                    TaskAddParams {
                        title: title.into(),
                        description: "Shared denominator fixture".into(),
                        status: Some(TaskStatus::Backlog),
                        ..Default::default()
                    },
                )
                .unwrap();
                task::force_update_task_with_identity(
                    runtime,
                    &task.id,
                    TaskUpdateParams {
                        status: Some(TaskStatus::Done),
                        implemented_by: Some(Some("codex".into())),
                        ..Default::default()
                    },
                    None,
                    None,
                )
                .unwrap();
            }
            let taxonomy_dir = fixture.runtime.data_root().join("frictions");
            std::fs::create_dir_all(&taxonomy_dir).unwrap();
            std::fs::write(taxonomy_dir.join("tags.yaml"), "tags: [checkout-flake]\n").unwrap();
            let payload = json!({
                "body": "Shared report",
                "model": "codex",
                "tags": ["checkout-flake", "workspace:reporting-other"]
            });
            let first = fixture
                .runtime
                .run_tool("orbit.friction.add", payload.clone())
                .unwrap();
            let duplicate = fixture
                .runtime
                .run_tool("orbit.friction.add", payload)
                .unwrap();
            let remote = other
                .run_tool(
                    "orbit.friction.add",
                    json!({
                        "body": "Another report", "model": "codex",
                    }),
                )
                .unwrap();
            assert_ne!(first["canonical_id"], duplicate["canonical_id"]);
            assert_eq!(
                first["applicable_workspace_ids"],
                json!(["ws_reporting_other"])
            );

            // Make creation times tie across origins, including both reports
            // that have the same scoped monthly ID.
            let now = chrono::Utc::now();
            let db = rusqlite::Connection::open(fixture.global.join("orbit.db")).unwrap();
            assert_eq!(
                db.execute(
                    "UPDATE friction_records SET created_at = ?1",
                    [now.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)],
                )
                .unwrap(),
                3
            );
            drop(db);
            assert_eq!(first["id"], remote["id"]);

            let registry_path = registry_path_for(&fixture.global);
            let mut registry = load_registry_from(&registry_path).unwrap();
            registry
                .workspaces
                .iter_mut()
                .find(|ws| ws.id == "ws_reporting_other")
                .unwrap()
                .name = "reporting-renamed".into();
            save_registry_to(&registry, &registry_path).unwrap();

            let server = fixture.server(true);
            let shared = format!("/api/frictions{WORKSPACE}&scope=shared");
            let scoped = json_ok(server.get(&format!("/api/frictions{WORKSPACE}")));
            assert_eq!(scoped["stats"]["total"], 2);
            let page = json_ok(server.get(&format!("{shared}&limit=1&offset=1")));
            assert_eq!(page["items"][0]["canonical_id"], duplicate["canonical_id"]);
            assert_eq!(page["stats"]["total"], 3);
            assert_eq!(
                page["stats"]["by_family"]["codex"],
                json!({
                    "frictions": 3, "tasks_done": 3, "frictions_per_10_tasks": 10.0
                })
            );
            let month = now.format("%Y-%m");
            let in_period = json_ok(server.get(&format!("{shared}&month={month}")));
            assert_eq!(
                in_period["stats"]["by_family"]["codex"],
                page["stats"]["by_family"]["codex"]
            );
            let outside_period = json_ok(server.get(&format!("{shared}&month=2000-01")));
            assert_eq!(
                outside_period["stats"]["by_family"]["codex"],
                json!({
                    "frictions": 0, "tasks_done": 0, "frictions_per_10_tasks": "n/a"
                })
            );
            let applicability = json_ok(server.get(&format!(
                "{shared}&applies_to=reporting-renamed&origin=ws_http_fixture"
            )));
            assert_eq!(applicability["stats"]["total"], 2);
            assert_eq!(
                applicability["stats"]["by_family"]["codex"],
                json!({"frictions":2})
            );
            assert_eq!(
                applicability["items"][0]["tags"],
                json!(["checkout-flake", "workspace:reporting-renamed"])
            );

            let target_only = json_ok(server.get(&format!("{shared}&origin=reporting-renamed")));
            assert_eq!(
                target_only["items"][0]["canonical_id"],
                remote["canonical_id"]
            );
            assert_eq!(
                target_only["items"][0]["origin_workspace_name"],
                "reporting-renamed"
            );
            let search = json_ok(server.get(&format!(
                "/api/search{WORKSPACE}&kind=friction&scope=shared&origin=reporting-renamed"
            )));
            assert_eq!(search["results"][0]["canonical_id"], remote["canonical_id"]);

            let id = first["canonical_id"].as_str().unwrap();
            fixture
                .runtime
                .run_tool(
                    "orbit.friction.update",
                    json!({
                        "id": id, "tags": ["tooling"], "status": "triaged"
                    }),
                )
                .unwrap();
            let filtered = json_ok(server.get(&format!("{shared}&applies_to=ws_reporting_other")));
            assert_eq!(filtered["stats"]["total"], 1);
            let refreshed = json_ok(server.get(&format!("/api/frictions/stats{WORKSPACE}")));
            assert_eq!(refreshed["triaged"], 1, "{refreshed}");
            let legacy = format!("ws_http_fixture:{}", first["id"].as_str().unwrap());
            fixture
                .runtime
                .run_tool("orbit.friction.resolve", json!({"id": legacy}))
                .unwrap();
            let refreshed = json_ok(server.get(&format!("/api/frictions/stats{WORKSPACE}")));
            assert_eq!(refreshed["resolved"], 1, "{refreshed}");
            drop(server);

            let restricted = fixture.server(false);
            let visible = json_ok(restricted.get(&shared));
            assert_eq!(visible["stats"]["total"], 2);
            let foreign = json_ok(restricted.get(&format!("{shared}&origin=reporting-renamed")));
            assert_eq!(foreign["items"], json!([]));
            assert_eq!(foreign["stats"]["total"], 0);
            let remote_id = remote["canonical_id"].as_str().unwrap();
            assert_eq!(
                restricted
                    .get(&format!("/api/frictions/{remote_id}{WORKSPACE}"))
                    .status(),
                404
            );
        },
    );
}
