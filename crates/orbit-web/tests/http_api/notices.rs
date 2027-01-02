//! `GET /api/notices`: complete aggregate reads and retained-history visibility.

use chrono::{Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::app::notice::{NoticeCaller, NoticePostRequest, NoticeSelector};
use orbit_core::app::task::{self, TaskAddParams};
use orbit_core::runtime::Run;
use orbit_types::record::{NoticeKind, NoticeScope};
use orbit_types::task::TaskStatus;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workspace::{WorkspaceCheckout, WorkspaceStatus};
use serde_json::{Value, json};
use std::path::PathBuf;

use super::support::{Fixture, error_code, isolated, json_ok};

fn operator_caller() -> NoticeCaller {
    let mut session = ToolSessionContext::default();
    session.effective_capabilities.insert(McpCapability::Agent);
    session
        .effective_capabilities
        .insert(McpCapability::Operator);
    NoticeCaller {
        session,
        scope_task_id: None,
        activity: None,
        scope_run_id: None,
        orchestrator: None,
        model: None,
    }
}

fn post(runtime: &Run, kind: NoticeKind, title: &str, dedupe_key: &str) -> String {
    orbit_core::app::notice::post_notice(
        runtime.host(),
        &operator_caller(),
        NoticePostRequest {
            kind,
            title: title.to_string(),
            body: None,
            scope: None,
            dedupe_key: Some(dedupe_key.to_string()),
            linked_task: None,
            close_on_linked_done: None,
            evidence: Vec::new(),
            hosts: Vec::new(),
            expires_in_hours: None,
            expires_at: None,
        },
    )
    .unwrap()
    .notice
    .id
}

/// Seed at least 200 retained closed incidents, then one open maintenance.
fn seed_saturated_history(fixture: &Fixture) -> String {
    for index in 0..200 {
        let id = post(
            &fixture.runtime,
            NoticeKind::Incident,
            &format!("saturated incident {index}"),
            &format!("saturated-incident-{index}"),
        );
        orbit_core::app::notice::close_notice(
            &fixture.runtime,
            &operator_caller(),
            NoticeSelector::Id(id),
            "resolved",
        )
        .unwrap();
    }
    post(
        &fixture.runtime,
        NoticeKind::Maintenance,
        "planned maintenance window",
        "open-maintenance",
    )
}

fn assert_maintenance_shown(payload: &Value, maintenance_id: &str) {
    let open = payload["open"].as_array().unwrap();
    assert!(
        open.iter().any(|notice| notice["id"] == maintenance_id),
        "open must include the maintenance notice: {payload}"
    );
    let banner = payload["banner"].as_array().unwrap();
    assert!(
        banner.iter().any(|notice| notice["id"] == maintenance_id),
        "banner must include the maintenance notice: {payload}"
    );
    assert_eq!(payload["degraded"], json!([]));
}

#[test]
fn open_maintenance_survives_200_retained_closed_incidents() {
    isolated(
        "notices::open_maintenance_survives_200_retained_closed_incidents",
        || {
            let fixture = Fixture::new();
            let maintenance_id = seed_saturated_history(&fixture);
            let server = fixture.server(false);
            let payload = json_ok(server.get("/api/notices"));
            assert_maintenance_shown(&payload, &maintenance_id);
            assert_eq!(
                payload["recent"].as_array().unwrap().len(),
                200,
                "closed incidents inside 24h stay in recent: {}",
                payload["recent"]
            );
        },
    );
}

#[test]
fn open_maintenance_survives_closed_incidents_older_than_24_hours() {
    isolated(
        "notices::open_maintenance_survives_closed_incidents_older_than_24_hours",
        || {
            let fixture = Fixture::new();
            let maintenance_id = seed_saturated_history(&fixture);
            // Age every closed incident past the 24h display window while
            // staying inside the 30-day retention window.
            let ended = Utc::now() - Duration::hours(25);
            let ended_stamp = ended.to_rfc3339();
            fixture
                .runtime
                .stored().sqlite_store()
                .unwrap()
                .with_transaction(|tx| {
                    let conn = tx.connection();
                    let mut statement = conn
                        .prepare("SELECT id, record_json FROM notices WHERE kind = 'incident'")
                        .map_err(|error| OrbitError::Store(error.to_string()))?;
                    let rows = statement
                        .query_map([], |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                        })
                        .map_err(|error| OrbitError::Store(error.to_string()))?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|error| OrbitError::Store(error.to_string()))?;
                    drop(statement);
                    assert_eq!(rows.len(), 200);
                    for (id, record_json) in rows {
                        let mut document: Value = serde_json::from_str(&record_json)
                            .map_err(|error| OrbitError::Store(error.to_string()))?;
                        document["closed"]["at"] = json!(ended_stamp);
                        document["updated_at"] = json!(ended_stamp);
                        conn.execute(
                            "UPDATE notices SET closed_at = ?1, updated_at = ?1, record_json = ?2 WHERE id = ?3",
                            rusqlite::params![
                                ended_stamp,
                                serde_json::to_string(&document).unwrap(),
                                id
                            ],
                        )
                        .map_err(|error| OrbitError::Store(error.to_string()))?;
                    }
                    Ok(())
                })
                .unwrap();
            let server = fixture.server(false);
            let payload = json_ok(server.get("/api/notices"));
            assert_maintenance_shown(&payload, &maintenance_id);
            assert_eq!(
                payload["recent"],
                json!([]),
                "notices ended over 24h ago stay out of recent, without hiding open ones"
            );
        },
    );
}

/// Add another owner-local workspace without making any HTTP request.
fn seed_second_workspace(fixture: &Fixture) -> (PathBuf, String) {
    let repo = fixture.path("second");
    let work = repo.join(".orbit");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(
        work.join("config.yaml"),
        "schema_version: 1\nworkspace_id: ws_second\n",
    )
    .unwrap();
    std::fs::write(work.join("config.toml"), "").unwrap();
    let registry_path = orbit_registry::workspace_registry::registry_path_for(&fixture.global);
    let mut registry =
        orbit_registry::workspace_registry::load_registry_from(&registry_path).unwrap();
    let mut workspace = registry.workspaces[0].clone();
    workspace.id = "ws_second".into();
    workspace.name = "second".into();
    workspace.status = WorkspaceStatus::Active;
    let checkout = WorkspaceCheckout::owner(workspace.id.clone(), repo, work.clone());
    let runtime =
        orbit_cmd::test_support::open_registered_checkout(&fixture.global, &workspace, &checkout)
            .and_then(orbit_core::composition::Opening::into_run)
            .unwrap();
    let notice_id = post(&runtime, NoticeKind::Incident, "second incident", "second");
    registry.workspaces.push(workspace);
    registry.checkouts.push(checkout);
    orbit_registry::workspace_registry::save_registry_to(&registry, &registry_path).unwrap();
    (work, notice_id)
}

fn assert_notice_ids(payload: &Value, key: &str, ids: &[&str]) {
    let notices = payload[key].as_array().unwrap();
    assert_eq!(notices.len(), ids.len(), "{payload}");
    for id in ids {
        assert!(
            notices.iter().any(|notice| notice["id"] == *id),
            "{key} must include {id}: {payload}"
        );
    }
}

#[test]
fn post_notice_refusals_carry_the_core_invalid_field_code() {
    isolated(
        "notices::post_notice_refusals_carry_the_core_invalid_field_code",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let future = (Utc::now() + Duration::hours(2)).to_rfc3339();
            let cases: Vec<(Value, &str)> = vec![
                (
                    json!({"title": "no kind"}),
                    "`kind` must be warn, incident, maintenance or info",
                ),
                (
                    json!({"kind": "bogus", "title": "bad kind"}),
                    "`kind` must be warn, incident, maintenance or info",
                ),
                (
                    json!({"kind": "info", "title": "bad scope", "scope": "bogus"}),
                    "`scope` must be workspace or global",
                ),
                (
                    json!({"kind": "info", "title": "bad expiry", "expires_at": "not-a-time"}),
                    "`expires_at` must be an RFC 3339 timestamp",
                ),
                (
                    json!({"kind": "info", "title": "both expiries", "expires_at": future, "expires_in_hours": 1}),
                    "pass `expires_in_hours` or `expires_at`, not both",
                ),
                (
                    json!({"kind": "info"}),
                    "`title` must be non-empty single-line text",
                ),
            ];
            for (body, message) in cases {
                let response = server.send("POST", "/api/notices", body);
                assert_eq!(response.status().as_u16(), 400);
                let payload: Value = response.json().unwrap();
                assert_eq!(payload["code"], "notice_invalid_field", "{payload}");
                assert_eq!(payload["error"], message, "{payload}");
            }
            // The HTTP body remains typed; numeric strings are accepted only
            // by the tool input parser, not by this API.
            let response = server.send(
                "POST",
                "/api/notices",
                json!({"kind": "info", "title": "String expiry", "expires_in_hours": "1"}),
            );
            assert_eq!(response.status().as_u16(), 422);

            // Blank form fields mean absent, not a refusal.
            let payload = json_ok(server.send(
                "POST",
                "/api/notices",
                json!({
                    "kind": "info",
                    "title": "blank form fields",
                    "scope": "",
                    "dedupe_key": "",
                    "linked_task": "",
                    "expires_at": "",
                    "evidence": [{"type": "run", "value": "ignored"}],
                }),
            ));
            assert_eq!(payload["outcome"], "created");
            assert!(payload["notice"].is_object());
            assert!(payload["notice"].get("ended_label").is_some());
            assert!(payload["notice"].get("ended_at").is_some());
            assert_eq!(payload["notice"]["scope"], "workspace");
            assert_eq!(payload["notice"]["evidence"], json!([]));
        },
    );
}

/// Release-QA exception (ORB-25724, docs/agents/test-and-qa-rules.md): the operator's
/// successful HTTP close of a notice this test created, and an ordinary
/// caller's refusal of the same route. Operator authority comes only from the
/// fixture's governed operator server; no role override or live state is used.
#[test]
fn operator_closes_notice_over_http_and_unprivileged_close_is_denied() {
    isolated(
        "notices::operator_closes_notice_over_http_and_unprivileged_close_is_denied",
        || {
            let fixture = Fixture::new();
            let operator = fixture.server(true);
            // The notice is this test's own record, created over HTTP in its isolated home.
            let created = json_ok(operator.send(
                "POST",
                "/api/notices",
                json!({"kind": "info", "title": "release QA close record"}),
            ));
            let id = created["notice"]["id"].as_str().unwrap().to_string();
            let close_path = format!("/api/notices/{id}/close");

            // An ordinary caller is refused, and the refusal leaves the notice open.
            let unprivileged = fixture.server(false);
            error_code(
                unprivileged.send("POST", &close_path, json!({"reason": "resolved"})),
                403,
                "authorization_denied",
            );
            assert_notice_ids(&json_ok(operator.get("/api/notices")), "open", &[&id]);

            let closed = json_ok(operator.send("POST", &close_path, json!({"reason": "resolved"})));
            assert_eq!(closed["already_inactive"], false, "{closed}");
            assert_eq!(closed["notice"]["status"], "closed", "{closed}");

            let payload = json_ok(operator.get("/api/notices"));
            assert_notice_ids(&payload, "open", &[]);
            assert_notice_ids(&payload, "recent", &[&id]);
        },
    );
}

#[test]
fn aggregate_notices_resolve_cold_registered_workspaces() {
    isolated(
        "notices::aggregate_notices_resolve_cold_registered_workspaces",
        || {
            let fixture = Fixture::new();
            let first = post(
                &fixture.runtime,
                NoticeKind::Maintenance,
                "first maintenance",
                "first",
            );
            let closed = post(
                &fixture.runtime,
                NoticeKind::Info,
                "resolved info",
                "closed",
            );
            orbit_core::app::notice::close_notice(
                &fixture.runtime,
                &operator_caller(),
                NoticeSelector::Id(closed.clone()),
                "resolved",
            )
            .unwrap();
            let (_, second) = seed_second_workspace(&fixture);
            let server = fixture.server(false);
            // /healthz is the harness readiness probe; no workspace route
            // has populated this server's runtime cache.
            let payload = json_ok(server.get("/api/notices?workspace=all"));
            assert_notice_ids(&payload, "open", &[&first, &second]);
            assert_notice_ids(&payload, "banner", &[&first, &second]);
            assert_notice_ids(&payload, "recent", &[&closed]);
            assert_eq!(payload["degraded"], json!([]));
        },
    );
}

#[test]
fn aggregate_notices_report_broken_config_and_recover_without_warming() {
    isolated(
        "notices::aggregate_notices_report_broken_config_and_recover_without_warming",
        || {
            let fixture = Fixture::new();
            let first = post(
                &fixture.runtime,
                NoticeKind::Maintenance,
                "healthy maintenance",
                "first",
            );
            let (second_work, second) = seed_second_workspace(&fixture);
            let server = fixture.server(false);
            // Warm both runtimes so this case isolates config invalidation
            // from the cold-cache regression above.
            json_ok(server.get("/api/workspaces"));
            let read = || json_ok(server.get("/api/notices?workspace=all"));
            assert_notice_ids(&read(), "open", &[&first, &second]);

            std::fs::write(second_work.join("config.toml"), "# valid config edit\n").unwrap();
            let payload = read();
            assert_notice_ids(&payload, "open", &[&first, &second]);
            assert_eq!(payload["degraded"], json!([]));

            std::fs::write(second_work.join("config.toml"), "[broken\n").unwrap();
            for _ in 0..2 {
                let payload = read();
                assert_notice_ids(&payload, "open", &[&first]);
                assert_notice_ids(&payload, "banner", &[&first]);
                let degraded = payload["degraded"].as_array().unwrap();
                assert_eq!(degraded.len(), 1, "{payload}");
                assert!(
                    degraded[0].as_str().unwrap().contains("ws_second"),
                    "{payload}"
                );
            }
            std::fs::write(second_work.join("config.toml"), "# repaired config\n").unwrap();
            let payload = read();
            assert_notice_ids(&payload, "open", &[&first, &second]);
            assert_eq!(payload["degraded"], json!([]));
        },
    );
}

/// The dashboard's open list uses the shared notice list order: kind
/// (warn, incident, maintenance, info), then newest update (ORB-24017).
#[test]
fn open_notices_follow_the_shared_list_order() {
    isolated("notices::open_notices_follow_the_shared_list_order", || {
        let fixture = Fixture::new();
        let info = post(
            &fixture.runtime,
            NoticeKind::Info,
            "first info",
            "order-info",
        );
        let older = post(
            &fixture.runtime,
            NoticeKind::Incident,
            "older incident",
            "order-older",
        );
        let maintenance = post(
            &fixture.runtime,
            NoticeKind::Maintenance,
            "planned swap",
            "order-maintenance",
        );
        let newer = post(
            &fixture.runtime,
            NoticeKind::Incident,
            "newer incident",
            "order-newer",
        );
        let server = fixture.server(false);
        let payload = json_ok(server.get("/api/notices"));
        let ids: Vec<&str> = payload["open"]
            .as_array()
            .unwrap()
            .iter()
            .map(|notice| notice["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                newer.as_str(),
                older.as_str(),
                maintenance.as_str(),
                info.as_str()
            ],
            "{payload}"
        );
    });
}

/// The post reply's `narrowed` flag is the dashboard's authoritative signal
/// that a post turned a global notice into a workspace one; a workspace-only
/// update, a global update and a fresh notice all report it false.
#[test]
fn post_notice_reply_flags_only_a_global_notice_narrowed_to_workspace() {
    isolated(
        "notices::post_notice_reply_flags_only_a_global_notice_narrowed_to_workspace",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let post = |scope: &str, body: &str| {
                json_ok(server.send(
                    "POST",
                    "/api/notices",
                    json!({
                        "kind": "warn",
                        "title": "Shared warning",
                        "dedupe_key": "narrowing",
                        "scope": scope,
                        "body": body,
                    }),
                ))
            };
            let created = post("workspace", "first");
            assert_eq!(created["outcome"], "created");
            assert_eq!(created["narrowed"], false, "{created}");

            let edited = post("workspace", "second");
            assert_eq!(edited["outcome"], "updated");
            assert_eq!(edited["notice"]["scope"], "workspace");
            assert_eq!(edited["narrowed"], false, "{edited}");

            let widened = post("global", "third");
            assert_eq!(widened["notice"]["scope"], "global");
            assert_eq!(widened["narrowed"], false, "{widened}");

            let narrowed = post("workspace", "fourth");
            assert_eq!(narrowed["outcome"], "updated");
            assert_eq!(narrowed["notice"]["scope"], "workspace");
            assert_eq!(narrowed["narrowed"], true, "{narrowed}");
        },
    );
}

/// Seed one workspace whose checkout shares the fixture's global root as
/// its orbit dir, the explicit shared-root layout. The root's single
/// compatibility `config.yaml` names the first workspace (`ws_alpha`), so
/// every such entry's binding carries that partition id.
fn seed_shared_root_workspace(
    fixture: &Fixture,
    name: &str,
    id: &str,
) -> (
    orbit_types::workspace::Workspace,
    WorkspaceCheckout,
    orbit_core::runtime::Run,
) {
    let repo = fixture.path(name);
    std::fs::create_dir_all(&repo).unwrap();
    let registry_path = orbit_registry::workspace_registry::registry_path_for(&fixture.global);
    let registry = orbit_registry::workspace_registry::load_registry_from(&registry_path).unwrap();
    let mut workspace = registry.workspaces[0].clone();
    workspace.id = id.into();
    workspace.name = name.into();
    workspace.status = WorkspaceStatus::Active;
    let checkout = WorkspaceCheckout::owner(id.into(), repo, fixture.global.clone());
    let runtime =
        orbit_cmd::test_support::open_registered_checkout(&fixture.global, &workspace, &checkout)
            .and_then(orbit_core::composition::Opening::into_run)
            .unwrap();
    (workspace, checkout, runtime)
}

fn find_notice<'a>(payload: &'a Value, list: &str, id: &str) -> &'a Value {
    payload[list]
        .as_array()
        .unwrap_or_else(|| panic!("{list} must be an array: {payload}"))
        .iter()
        .find(|notice| notice["id"] == id)
        .unwrap_or_else(|| panic!("{list} must include {id}: {payload}"))
}

fn assert_linked_workspace(
    notice: &Value,
    task_id: &str,
    expected_workspace: Option<&str>,
    expected_status: Option<&str>,
) {
    let linked = notice["linked_task"]
        .as_object()
        .unwrap_or_else(|| panic!("notice must include linked_task object: {notice}"));
    assert_eq!(linked.get("id").and_then(Value::as_str), Some(task_id));
    if let Some(status) = expected_status {
        assert_eq!(linked.get("status").and_then(Value::as_str), Some(status));
    }
    assert_eq!(
        linked.get("workspace_id").and_then(Value::as_str),
        expected_workspace,
        "unexpected linked_task.workspace_id in {notice}"
    );
}

#[test]
fn linked_task_workspace_id_maps_partition_id_to_dashboard_workspace_id() {
    isolated(
        "notices::linked_task_workspace_id_maps_partition_id_to_dashboard_workspace_id",
        || {
            let fixture = Fixture::new();
            let repo = fixture.path("partitioned");
            let work = repo.join(".orbit");
            std::fs::create_dir_all(&work).unwrap();
            std::fs::write(
                work.join("config.yaml"),
                "schema_version: 1\nworkspace_id: partitioned-5c61b3\n",
            )
            .unwrap();
            std::fs::write(work.join("config.toml"), "").unwrap();

            let registry_path =
                orbit_registry::workspace_registry::registry_path_for(&fixture.global);
            let mut registry =
                orbit_registry::workspace_registry::load_registry_from(&registry_path).unwrap();
            let mut workspace = registry.workspaces[0].clone();
            workspace.id = "ws_partitioned".into();
            workspace.name = "partitioned".into();
            workspace.status = WorkspaceStatus::Active;
            let checkout = WorkspaceCheckout::owner(workspace.id.clone(), repo.clone(), work);
            let second_runtime = orbit_cmd::test_support::open_registered_checkout(
                &fixture.global,
                &workspace,
                &checkout,
            )
            .and_then(orbit_core::composition::Opening::into_run)
            .unwrap();
            registry.workspaces.push(workspace);
            registry.checkouts.push(checkout);
            orbit_registry::workspace_registry::save_registry_to(&registry, &registry_path)
                .unwrap();

            let repair = task::add_task(
                &second_runtime,
                TaskAddParams {
                    title: "Repair partition mismatch".into(),
                    description: "linked repair task in partitioned workspace".into(),
                    status: Some(TaskStatus::Review),
                    ..Default::default()
                },
            )
            .unwrap();
            let posted = orbit_core::app::notice::post_notice(
                second_runtime.host(),
                &operator_caller(),
                NoticePostRequest {
                    kind: NoticeKind::Incident,
                    title: "Partitioned workspace incident".into(),
                    body: None,
                    scope: Some(NoticeScope::Global),
                    dedupe_key: Some("partitioned-global".into()),
                    linked_task: Some(repair.id.clone()),
                    close_on_linked_done: None,
                    evidence: Vec::new(),
                    hosts: Vec::new(),
                    expires_in_hours: None,
                    expires_at: None,
                },
            )
            .unwrap();
            // Confirm core stored the store partition ID, distinct from the
            // dashboard logical workspace ID (`ws_partitioned`).
            assert_eq!(
                posted.notice.linked_task.as_ref().unwrap().workspace_id,
                "partitioned-5c61b3"
            );
            let global_notice_id = posted.notice.id;

            let server = fixture.server(true);
            // The raw partition ID is not a valid dashboard workspace selector.
            error_code(
                server.get(&format!(
                    "/api/tasks/{}?workspace=partitioned-5c61b3",
                    repair.id
                )),
                404,
                "unknown_workspace",
            );

            // Same-workspace, cross-workspace, and All-workspaces reads all map
            // `linked_task.workspace_id` to `ws_partitioned`.
            for path in [
                "/api/notices?workspace=ws_partitioned",
                "/api/notices?workspace=ws_http_fixture",
                "/api/notices?workspace=all",
            ] {
                let payload = json_ok(server.get(path));
                let open = find_notice(&payload, "open", &global_notice_id);
                let banner = find_notice(&payload, "banner", &global_notice_id);
                assert_linked_workspace(open, &repair.id, Some("ws_partitioned"), Some("review"));
                assert_linked_workspace(banner, &repair.id, Some("ws_partitioned"), Some("review"));

                let mapped = open["linked_task"]["workspace_id"].as_str().unwrap();
                let task_payload =
                    json_ok(server.get(&format!("/api/tasks/{}?workspace={mapped}", repair.id)));
                assert_eq!(task_payload["id"], repair.id);
            }

            // POST and close replies in another workspace also map the linked
            // task's workspace_id to the dashboard logical workspace ID.
            let cross_post = json_ok(server.send(
                "POST",
                "/api/notices?workspace=ws_http_fixture",
                json!({
                    "kind": "warn",
                    "title": "Cross-workspace linked notice",
                    "linked_task": repair.id,
                }),
            ));
            assert_linked_workspace(
                &cross_post["notice"],
                &repair.id,
                Some("ws_partitioned"),
                None,
            );
            let cross_id = cross_post["notice"]["id"].as_str().unwrap().to_string();
            let cross_close = json_ok(server.send(
                "POST",
                &format!("/api/notices/{cross_id}/close?workspace=ws_http_fixture"),
                json!({"reason": "verified"}),
            ));
            assert_linked_workspace(
                &cross_close["notice"],
                &repair.id,
                Some("ws_partitioned"),
                None,
            );
            let with_recent = json_ok(server.get("/api/notices?workspace=ws_http_fixture"));
            let recent = find_notice(&with_recent, "recent", &cross_id);
            assert_linked_workspace(recent, &repair.id, Some("ws_partitioned"), None);

            // Once the linked task's checkout disappears (marking the workspace
            // inactive in the pinned snapshot), omit `linked_task.workspace_id`
            // so the dashboard does not navigate to an unknown or inactive
            // workspace selector.
            drop(second_runtime);
            std::fs::remove_dir_all(&repo).unwrap();

            let after_inactive = json_ok(server.get("/api/notices?workspace=ws_http_fixture"));
            let open_after = find_notice(&after_inactive, "open", &global_notice_id);
            assert_linked_workspace(open_after, &repair.id, None, Some("review"));
            let recent_after = find_notice(&after_inactive, "recent", &cross_id);
            assert_linked_workspace(recent_after, &repair.id, None, None);
        },
    );
}

/// Two workspaces on one explicit shared root: tasks are stored under the
/// logical workspace id, while every entry's binding carries the root's
/// first workspace (`ws_alpha`) as its task partition id. Registering beta
/// before alpha (alpha removed and re-registered) must not make alpha's
/// notice link resolve to beta, and removing alpha must omit the link's
/// workspace instead of naming beta.
#[test]
fn linked_task_workspace_id_on_shared_explicit_root_resolves_to_owning_workspace() {
    isolated(
        "notices::linked_task_workspace_id_on_shared_explicit_root_resolves_to_owning_workspace",
        || {
            let fixture = Fixture::new();
            // The shared root's single compatibility config names its first
            // workspace, exactly as a registered shared root keeps it.
            std::fs::write(
                fixture.global.join("config.yaml"),
                "schema_version: 1\nworkspace_id: ws_alpha\n",
            )
            .unwrap();

            let (beta_workspace, beta_checkout, beta_runtime) =
                seed_shared_root_workspace(&fixture, "beta", "ws_beta");
            let (alpha_workspace, alpha_checkout, alpha_runtime) =
                seed_shared_root_workspace(&fixture, "alpha", "ws_alpha");

            // Beta precedes alpha in registry checkout order, as after
            // alpha was removed and registered again.
            let registry_path =
                orbit_registry::workspace_registry::registry_path_for(&fixture.global);
            let mut registry =
                orbit_registry::workspace_registry::load_registry_from(&registry_path).unwrap();
            registry.workspaces.push(beta_workspace);
            registry.checkouts.push(beta_checkout);
            registry.workspaces.push(alpha_workspace);
            registry.checkouts.push(alpha_checkout);
            orbit_registry::workspace_registry::save_registry_to(&registry, &registry_path)
                .unwrap();

            let alpha_task = task::add_task(
                &alpha_runtime,
                TaskAddParams {
                    title: "Alpha shared-root task".into(),
                    description: "linked task in the alpha shared-root workspace".into(),
                    status: Some(TaskStatus::Review),
                    ..Default::default()
                },
            )
            .unwrap();
            let beta_task = task::add_task(
                &beta_runtime,
                TaskAddParams {
                    title: "Beta shared-root task".into(),
                    description: "linked task in the beta shared-root workspace".into(),
                    status: Some(TaskStatus::Review),
                    ..Default::default()
                },
            )
            .unwrap();

            let post_linked = |runtime: &Run, task_id: &str, title: &str, dedupe_key: &str| {
                orbit_core::app::notice::post_notice(
                    runtime.host(),
                    &operator_caller(),
                    NoticePostRequest {
                        kind: NoticeKind::Incident,
                        title: title.into(),
                        body: None,
                        scope: Some(NoticeScope::Global),
                        dedupe_key: Some(dedupe_key.into()),
                        linked_task: Some(task_id.into()),
                        close_on_linked_done: None,
                        evidence: Vec::new(),
                        hosts: Vec::new(),
                        expires_in_hours: None,
                        expires_at: None,
                    },
                )
                .unwrap()
            };
            let alpha_posted = post_linked(
                &alpha_runtime,
                &alpha_task.id,
                "Shared-root alpha incident",
                "shared-alpha",
            );
            let beta_posted = post_linked(
                &beta_runtime,
                &beta_task.id,
                "Shared-root beta incident",
                "shared-beta",
            );
            // Core stored each task's own logical partition on the shared
            // root, distinct from the binding partition both entries carry.
            assert_eq!(
                alpha_posted
                    .notice
                    .linked_task
                    .as_ref()
                    .unwrap()
                    .workspace_id,
                "ws_alpha"
            );
            assert_eq!(
                beta_posted
                    .notice
                    .linked_task
                    .as_ref()
                    .unwrap()
                    .workspace_id,
                "ws_beta"
            );
            let alpha_notice_id = alpha_posted.notice.id;
            let beta_notice_id = beta_posted.notice.id;

            let server = fixture.server(false);
            for path in [
                "/api/notices?workspace=all",
                "/api/notices?workspace=ws_alpha",
                "/api/notices?workspace=ws_beta",
                "/api/notices?workspace=ws_http_fixture",
            ] {
                let payload = json_ok(server.get(path));
                let alpha_notice = find_notice(&payload, "open", &alpha_notice_id);
                let beta_notice = find_notice(&payload, "open", &beta_notice_id);
                assert_linked_workspace(
                    alpha_notice,
                    &alpha_task.id,
                    Some("ws_alpha"),
                    Some("review"),
                );
                assert_linked_workspace(
                    beta_notice,
                    &beta_task.id,
                    Some("ws_beta"),
                    Some("review"),
                );
            }
            // The mapped alpha workspace selector opens the linked task.
            let task_payload =
                json_ok(server.get(&format!("/api/tasks/{}?workspace=ws_alpha", alpha_task.id)));
            assert_eq!(task_payload["id"], alpha_task.id);

            // Removing alpha leaves beta alone on the root: its binding
            // still carries `ws_alpha` as partition id, but an alpha notice
            // must omit `workspace_id` rather than name beta.
            drop(alpha_runtime);
            drop(beta_runtime);
            let mut registry =
                orbit_registry::workspace_registry::load_registry_from(&registry_path).unwrap();
            registry
                .workspaces
                .retain(|workspace| workspace.id != "ws_alpha");
            registry
                .checkouts
                .retain(|checkout| checkout.workspace_id != "ws_alpha");
            orbit_registry::workspace_registry::save_registry_to(&registry, &registry_path)
                .unwrap();

            let payload = json_ok(server.get("/api/notices?workspace=ws_beta"));
            let alpha_notice = find_notice(&payload, "open", &alpha_notice_id);
            let beta_notice = find_notice(&payload, "open", &beta_notice_id);
            assert_linked_workspace(alpha_notice, &alpha_task.id, None, Some("review"));
            assert_linked_workspace(beta_notice, &beta_task.id, Some("ws_beta"), Some("review"));
        },
    );
}
