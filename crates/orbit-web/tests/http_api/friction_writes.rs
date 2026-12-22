//! Dashboard friction writes reach the friction tools' input check, as the
//! CLI and MCP do: a field the tool does not declare is reported, not dropped
//! on the way.

use serde_json::{Value, json};

use super::support::{Fixture, isolated, json_ok};

const WORKSPACE: &str = "?workspace=ws_http_fixture";

/// The unknown-field audit rows written for `tool`, as `(field, tool)` pairs.
fn unknown_field_rows(fixture: &Fixture, tool: &str) -> Vec<(String, String)> {
    orbit_core::app::audit::list_audit_events(
        fixture.runtime.stored(),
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
                fixture.runtime.stored(),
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
            let taxonomy_dir =
                orbit_core::runtime::data_root(fixture.runtime.base()).join("frictions");
            std::fs::create_dir_all(&taxonomy_dir).unwrap();
            std::fs::write(taxonomy_dir.join("tags.yaml"), "tags: [checkout-flake]\n").unwrap();
            let payload = json!({
                "body": "Shared report",
                "model": "codex",
                "tags": ["checkout-flake", "workspace:reporting-other"]
            });
            let first = orbit_core::adapter::tool_execution::run_tool(
                &fixture.runtime,
                "orbit.friction.add",
                payload.clone(),
            )
            .unwrap();
            let duplicate = orbit_core::adapter::tool_execution::run_tool(
                &fixture.runtime,
                "orbit.friction.add",
                payload,
            )
            .unwrap();
            let remote = orbit_core::adapter::tool_execution::run_tool(
                &other,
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
            orbit_core::adapter::tool_execution::run_tool(
                &fixture.runtime,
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
            orbit_core::adapter::tool_execution::run_tool(
                &fixture.runtime,
                "orbit.friction.resolve",
                json!({"id": legacy}),
            )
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

/// Writes one valid legacy Markdown report under `data_root` and drops any
/// import marker the fixture's own opens left, so the report exists only on
/// disk, as on a checkout from before the store held Friction.
fn seed_legacy_report(global: &std::path::Path, data_root: &std::path::Path, title: &str) {
    let month = data_root.join("frictions").join("2026-09");
    std::fs::create_dir_all(&month).unwrap();
    std::fs::write(
        month.join("F001.md"),
        format!(
            "---\nid: F2026-09-001\ntitle: {title}\nmodel: codex\n\
             created_at: 2026-09-01T00:00:00Z\nstatus: open\ntags: []\n---\n\n{title} body\n"
        ),
    )
    .unwrap();
    let db = rusqlite::Connection::open(global.join("orbit.db")).unwrap();
    db.execute("DELETE FROM friction_import_state", []).unwrap();
    let rows: i64 = db
        .query_row("SELECT COUNT(*) FROM friction_records", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(rows, 0, "the legacy report must not be imported yet");
}

#[test]
fn first_shared_reads_import_each_admitted_legacy_partition() {
    isolated(
        "friction_writes::first_shared_reads_import_each_admitted_legacy_partition",
        || {
            use super::support::add_workspace;

            // Each read runs first on its own fixture, so no earlier scoped
            // read can have imported either partition.
            for read in ["list", "search", "stats"] {
                let fixture = Fixture::new();
                let other = add_workspace(&fixture, "ws_legacy_peer", "legacy-peer");
                seed_legacy_report(
                    &fixture.global,
                    &orbit_core::runtime::data_root(fixture.runtime.base()),
                    "Local legacy",
                );
                seed_legacy_report(
                    &fixture.global,
                    &orbit_core::runtime::data_root(other.base()),
                    "Peer legacy",
                );
                drop(other);

                let server = fixture.server(true);
                match read {
                    "list" => {
                        let page =
                            json_ok(server.get(&format!("/api/frictions{WORKSPACE}&scope=shared")));
                        let mut titles = page["items"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|item| item["title"].as_str().unwrap().to_string())
                            .collect::<Vec<_>>();
                        titles.sort();
                        assert_eq!(titles, ["Local legacy", "Peer legacy"], "{page}");
                        assert_eq!(page["stats"]["total"], 2, "{page}");
                        assert!(page.get("notes").is_none(), "{page}");
                    }
                    "search" => {
                        let found = json_ok(server.get(&format!(
                            "/api/search{WORKSPACE}&kind=friction&scope=shared&q=legacy"
                        )));
                        let mut titles = found["results"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|hit| hit["title"].as_str().unwrap().to_string())
                            .collect::<Vec<_>>();
                        titles.sort();
                        assert_eq!(titles, ["Local legacy", "Peer legacy"], "{found}");
                        assert_eq!(found["notes"], json!([]), "{found}");
                    }
                    _ => {
                        let stats = json_ok(
                            server.get(&format!("/api/frictions/stats{WORKSPACE}&scope=shared")),
                        );
                        assert_eq!(stats["total"], 2, "{stats}");
                        assert_eq!(stats["open"], 2, "{stats}");
                        assert!(stats.get("notes").is_none(), "{stats}");
                    }
                }
                drop(server);

                // A restricted caller still sees only its own partition.
                let restricted = fixture.server(false);
                let visible = json_ok(
                    restricted.get(&format!("/api/frictions/stats{WORKSPACE}&scope=shared")),
                );
                assert_eq!(visible["total"], 1, "{read}: {visible}");
            }
        },
    );
}

#[cfg(unix)]
#[test]
fn shared_reads_over_an_unimported_partition_report_incomplete_coverage() {
    isolated(
        "friction_writes::shared_reads_over_an_unimported_partition_report_incomplete_coverage",
        || {
            use std::os::unix::fs::PermissionsExt;

            let fixture = Fixture::new();
            seed_legacy_report(
                &fixture.global,
                &orbit_core::runtime::data_root(fixture.runtime.base()),
                "Local legacy",
            );
            let db = fixture.global.join("orbit.db");
            // Owner-only read-only: already private, so opening it needs no
            // permission repair (which is unavailable off Linux x86_64).
            std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o400)).unwrap();
            if std::fs::OpenOptions::new().write(true).open(&db).is_ok() {
                // Permissions are not enforced here (for example, as root).
                std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
                return;
            }

            let restricted = fixture.server(false);
            let stats =
                json_ok(restricted.get(&format!("/api/frictions/stats{WORKSPACE}&scope=shared")));
            assert_eq!(stats["total"], 0, "{stats}");
            assert!(
                stats["notes"][0]
                    .as_str()
                    .is_some_and(|note| note.starts_with("incomplete friction coverage")),
                "{stats}"
            );
            let page = json_ok(restricted.get(&format!("/api/frictions{WORKSPACE}&scope=shared")));
            assert!(
                page["notes"].as_array().unwrap().iter().any(|note| note
                    .as_str()
                    .unwrap()
                    .starts_with("incomplete friction coverage")),
                "{page}"
            );
            let found = json_ok(restricted.get(&format!(
                "/api/search{WORKSPACE}&kind=friction&scope=shared&q=legacy"
            )));
            assert!(
                found["notes"][0]
                    .as_str()
                    .is_some_and(|note| note.starts_with("incomplete friction coverage")),
                "{found}"
            );
            drop(restricted);
            std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
        },
    );
}

#[test]
fn origin_filtered_shared_reads_ignore_unrelated_unavailable_checkout() {
    isolated(
        "friction_writes::origin_filtered_shared_reads_ignore_unrelated_unavailable_checkout",
        || {
            use super::support::add_workspace;
            use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
            use orbit_registry::workspace_registry::{load_registry_from, registry_path_for};
            use orbit_types::task::TaskStatus;

            let fixture = Fixture::new();
            let healthy = add_workspace(&fixture, "ws_healthy_peer", "healthy-peer");
            let broken = add_workspace(&fixture, "ws_broken_peer", "broken-peer");

            for (runtime, title) in [
                (&fixture.runtime, "Local completion"),
                (&healthy, "Peer completion one"),
                (&healthy, "Peer completion two"),
            ] {
                let task = task::add_task(
                    runtime,
                    TaskAddParams {
                        title: title.into(),
                        description: "Origin filter isolation fixture".into(),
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

            let local_friction = orbit_core::adapter::tool_execution::run_tool(
                &fixture.runtime,
                "orbit.friction.add",
                json!({"body": "Local origin report", "model": "codex"}),
            )
            .unwrap();
            let healthy_friction = orbit_core::adapter::tool_execution::run_tool(
                &healthy,
                "orbit.friction.add",
                json!({"body": "Healthy peer origin report", "model": "codex"}),
            )
            .unwrap();
            let _broken_friction = orbit_core::adapter::tool_execution::run_tool(
                &broken,
                "orbit.friction.add",
                json!({"body": "Broken peer origin report", "model": "codex"}),
            )
            .unwrap();
            drop(healthy);
            drop(broken);

            let registry = load_registry_from(&registry_path_for(&fixture.global)).unwrap();
            let broken_checkout = registry
                .checkouts
                .iter()
                .find(|checkout| checkout.workspace_id == "ws_broken_peer")
                .unwrap()
                .clone();
            orbit_common::fs::io::atomic_write_text(
                &fixture.global.join("workspace-rebind-pending.json"),
                &serde_json::to_string(&json!({
                    "schema_version": 1,
                    "execution_id": "exec_rebind_fixture",
                    "audit_role": "cli",
                    "workspace_id": "ws_broken_peer",
                    "partition_id": "ws_broken_peer",
                    "slug": "broken-peer",
                    "old": broken_checkout,
                    "new": broken_checkout,
                }))
                .unwrap(),
            )
            .unwrap();

            let server = fixture.server(true);
            let shared = format!("/api/frictions{WORKSPACE}&scope=shared");
            let shared_stats = format!("/api/frictions/stats{WORKSPACE}&scope=shared");
            let shared_search = format!("/api/search{WORKSPACE}&kind=friction&scope=shared");

            for origin in ["ws_http_fixture", "fixture"] {
                let listed = json_ok(server.get(&format!("{shared}&origin={origin}")));
                assert_eq!(listed["items"].as_array().unwrap().len(), 1, "{listed}");
                assert_eq!(
                    listed["items"][0]["canonical_id"], local_friction["canonical_id"],
                    "{listed}"
                );
                assert_eq!(listed["stats"]["total"], 1, "{listed}");
                assert_eq!(
                    listed["stats"]["by_family"]["codex"],
                    json!({"frictions": 1, "tasks_done": 1, "frictions_per_10_tasks": 10.0}),
                    "{listed}"
                );

                let searched = json_ok(server.get(&format!("{shared_search}&origin={origin}")));
                assert_eq!(
                    searched["results"].as_array().unwrap().len(),
                    1,
                    "{searched}"
                );
                assert_eq!(
                    searched["results"][0]["canonical_id"], local_friction["canonical_id"],
                    "{searched}"
                );

                let stats = json_ok(server.get(&format!("{shared_stats}&origin={origin}")));
                assert_eq!(stats["total"], 1, "{stats}");
                assert_eq!(
                    stats["by_family"]["codex"],
                    json!({"frictions": 1, "tasks_done": 1, "frictions_per_10_tasks": 10.0}),
                    "{stats}"
                );
            }

            for origin in ["ws_healthy_peer", "healthy-peer"] {
                let listed = json_ok(server.get(&format!("{shared}&origin={origin}")));
                assert_eq!(listed["items"].as_array().unwrap().len(), 1, "{listed}");
                assert_eq!(
                    listed["items"][0]["canonical_id"], healthy_friction["canonical_id"],
                    "{listed}"
                );
                assert_eq!(listed["stats"]["total"], 1, "{listed}");
                assert_eq!(
                    listed["stats"]["by_family"]["codex"],
                    json!({"frictions": 1, "tasks_done": 2, "frictions_per_10_tasks": 5.0}),
                    "{listed}"
                );

                let searched = json_ok(server.get(&format!("{shared_search}&origin={origin}")));
                assert_eq!(
                    searched["results"].as_array().unwrap().len(),
                    1,
                    "{searched}"
                );
                assert_eq!(
                    searched["results"][0]["canonical_id"], healthy_friction["canonical_id"],
                    "{searched}"
                );

                let stats = json_ok(server.get(&format!("{shared_stats}&origin={origin}")));
                assert_eq!(stats["total"], 1, "{stats}");
                assert_eq!(
                    stats["by_family"]["codex"],
                    json!({"frictions": 1, "tasks_done": 2, "frictions_per_10_tasks": 5.0}),
                    "{stats}"
                );
            }

            for origin in ["ws_broken_peer", "broken-peer"] {
                for url in [
                    format!("{shared}&origin={origin}"),
                    format!("{shared_search}&origin={origin}"),
                    format!("{shared_stats}&origin={origin}"),
                ] {
                    let response = server.get(&url);
                    assert_eq!(response.status(), 500, "{url}");
                    let body: Value = response.json().unwrap();
                    let error = body["error"].as_str().unwrap_or_default();
                    assert!(
                        error.contains("interrupted checkout rebind"),
                        "{url}: {body}"
                    );
                }
            }
            drop(server);

            let restricted = fixture.server(false);
            for origin in ["ws_broken_peer", "broken-peer", "healthy-peer"] {
                let listed = json_ok(restricted.get(&format!("{shared}&origin={origin}")));
                assert_eq!(listed["items"], json!([]), "{listed}");
                assert_eq!(listed["stats"]["total"], 0, "{listed}");

                let searched = json_ok(restricted.get(&format!("{shared_search}&origin={origin}")));
                assert_eq!(searched["results"], json!([]), "{searched}");

                let stats = json_ok(restricted.get(&format!("{shared_stats}&origin={origin}")));
                assert_eq!(stats["total"], 0, "{stats}");
            }
            let own = json_ok(restricted.get(&format!("{shared}&origin=ws_http_fixture")));
            assert_eq!(own["items"].as_array().unwrap().len(), 1, "{own}");
            assert_eq!(own["stats"]["total"], 1, "{own}");
        },
    );
}

#[test]
fn date_filtered_stats_observes_settled_history_and_surfaces_pending_coverage() {
    isolated(
        "friction_writes::date_filtered_stats_observes_settled_history_and_surfaces_pending_coverage",
        || {
            use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
            use orbit_core::test_support::fixture_store::maintenance::task_registry::{
                TaskRegistryStore, task_registry_path,
            };
            use orbit_types::task::TaskStatus;

            let fixture = Fixture::new();
            let done_task = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "HTTP settled completion".into(),
                    description: "Counted in period.".into(),
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
            task::force_update_task_with_identity(
                &fixture.runtime,
                &done_task.id,
                TaskUpdateParams {
                    status: Some(TaskStatus::Done),
                    implemented_by: Some(Some("codex".into())),
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap();

            let archived_only = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "HTTP archived without Done".into(),
                    description: "Excluded from period Done count.".into(),
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
            task::force_update_task_with_identity(
                &fixture.runtime,
                &archived_only.id,
                TaskUpdateParams {
                    status: Some(TaskStatus::Archived),
                    implemented_by: Some(Some("codex".into())),
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap();

            orbit_core::adapter::tool_execution::run_tool(
                &fixture.runtime,
                "orbit.friction.add",
                json!({"body": "HTTP period report", "model": "codex"}),
            )
            .unwrap();

            let month = chrono::Utc::now().format("%Y-%m").to_string();
            let stats_url = format!("/api/frictions/stats{WORKSPACE}&month={month}");
            let server = fixture.server(true);
            let settled = json_ok(server.get(&stats_url));
            let list = json_ok(server.get(&format!("/api/frictions{WORKSPACE}&month={month}")));
            assert_eq!(list["stats"], settled);
            for filter in [
                "from=2000-01-01T00:00:00Z",
                "to=2999-12-31T00:00:00Z",
                "from=2000-01-01T00:00:00Z&to=2999-12-31T00:00:00Z",
            ] {
                let list = json_ok(server.get(&format!("/api/frictions{WORKSPACE}&{filter}")));
                let stats =
                    json_ok(server.get(&format!("/api/frictions/stats{WORKSPACE}&{filter}")));
                assert_eq!(list["stats"], stats, "{filter}");
            }
            assert!(settled.get("notes").is_none(), "{settled}");
            assert_eq!(
                settled["by_family"]["codex"],
                json!({"frictions": 1, "tasks_done": 1, "frictions_per_10_tasks": 10.0}),
                "{settled}"
            );

            // While the server holds the opened workspace, a task commit
            // becomes pending; date-filtered stats must leave the bundle and
            // journal untouched and surface incomplete period coverage.
            let registry = TaskRegistryStore::open(&task_registry_path(&fixture.global)).unwrap();
            let binding = registry.find_task_binding(&done_task.id).unwrap().unwrap();
            let events_before = std::fs::read(binding.canonical_path.join("events.jsonl")).unwrap();
            let lease = binding
                .canonical_path
                .parent()
                .unwrap()
                .join(".task-commit-applying")
                .join(&done_task.id);
            std::fs::create_dir_all(lease.parent().unwrap()).unwrap();
            std::fs::File::create(&lease).unwrap();
            let db_path = fixture.global.join("orbit.db");
            let workspace_id = fixture.runtime.base().workspace_id().unwrap();
            let journal_id = "http-friction-pending-1";
            {
                let db = rusqlite::Connection::open(&db_path).unwrap();
                db.execute(
                    "INSERT INTO task_commit_journal \
                     (journal_id, workspace_id, task_id, state, intent_json, created_at) \
                     VALUES (?1, ?2, ?3, 'prepared', '{}', ?4)",
                    rusqlite::params![
                        journal_id,
                        workspace_id,
                        done_task.id,
                        chrono::Utc::now().to_rfc3339()
                    ],
                )
                .unwrap();
            }

            let pending = json_ok(server.get(&stats_url));
            drop(server);

            assert_eq!(
                pending["by_family"]["codex"],
                json!({"frictions": 1}),
                "{pending}"
            );
            assert!(
                pending["notes"]
                    .as_array()
                    .is_some_and(|notes| notes.iter().any(|note| {
                        note.as_str()
                            .is_some_and(|text| text.contains("incomplete period coverage"))
                    })),
                "{pending}"
            );
            assert!(lease.exists(), "dead commit lease must remain untouched");
            assert_eq!(
                std::fs::read(binding.canonical_path.join("events.jsonl")).unwrap(),
                events_before,
                "task events log must remain unchanged"
            );
            let state: String = rusqlite::Connection::open(&db_path)
                .unwrap()
                .query_row(
                    "SELECT state FROM task_commit_journal WHERE journal_id = ?1",
                    [journal_id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(state, "prepared");

            // Ordinary coordinated reads continue to recover the pending commit.
            task::get_task_history(fixture.runtime.stored(), &done_task.id).unwrap();
            let state: String = rusqlite::Connection::open(&db_path)
                .unwrap()
                .query_row(
                    "SELECT state FROM task_commit_journal WHERE journal_id = ?1",
                    [journal_id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(state, "aborted");
            assert!(!lease.exists());

            let server = fixture.server(true);
            let recovered = json_ok(server.get(&stats_url));
            assert!(recovered.get("notes").is_none(), "{recovered}");
            assert_eq!(
                recovered["by_family"]["codex"],
                json!({"frictions": 1, "tasks_done": 1, "frictions_per_10_tasks": 10.0}),
                "{recovered}"
            );
        },
    );
}
