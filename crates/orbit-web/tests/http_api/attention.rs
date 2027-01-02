//! Attention dashboard API: list projection from `orbit.attention`, next-step
//! §3.1 card, operator-only run, refusals that run nothing, and degraded-host
//! coverage when a registered remote host does not answer.

use chrono::Utc;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workspace::WorkspaceCheckout;
use serde_json::{Value, json};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use super::support::{Fixture, Server, error_code, isolated, json_ok};

const WS: &str = "?workspace=ws_http_fixture";

pub(super) fn post_warn_notice(operator: &Server, title: &str) -> String {
    let response = json_ok(operator.send(
        "POST",
        &format!("/api/notices{WS}"),
        json!({
            "kind": "warn",
            "title": title,
            "body": "Attention press HTTP fixture notice",
            "scope": "workspace",
        }),
    ));
    response["notice"]["id"]
        .as_str()
        .or_else(|| response["id"].as_str())
        .unwrap_or_else(|| panic!("missing notice id in {response}"))
        .to_string()
}

pub(super) fn attention_notice_item(server: &Server, notice_id: &str) -> Option<Value> {
    let envelope = json_ok(server.get(&format!("/api/attention{WS}")));
    envelope["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "notice_open" && item["refs"]["notice_id"] == notice_id)
        .cloned()
}

#[test]
fn attention_lists_write_items_shows_card_and_runs_once_as_operator() {
    isolated(
        "attention::attention_lists_write_items_shows_card_and_runs_once_as_operator",
        || {
            let fixture = Fixture::new();
            let blank = std::ffi::OsStr::new("");
            let operator = fixture.server_with_envs(
                true,
                &[("ORBIT_AGENT_NAME", blank), ("ORBIT_AGENT_MODEL", blank)],
            );
            let notice_id = post_warn_notice(&operator, "Disk threshold warning on runner");

            // GET /api/attention lists the notice_open item with writes: false on
            // its read-only primary `next` (orbit.notice.show) and writes: true on
            // its write `also[0]` (orbit.notice.close).
            let item = attention_notice_item(&operator, &notice_id)
                .expect("notice_open item present in /api/attention");
            let item_id = item["id"].as_str().unwrap().to_string();
            assert_eq!(item["next"]["tool"], "orbit.notice.show", "{item}");
            assert_eq!(item["next"]["writes"], false, "{item}");
            assert_eq!(
                item["next"]["also"][0]["tool"], "orbit.notice.close",
                "{item}"
            );
            assert_eq!(item["next"]["also"][0]["writes"], true, "{item}");
            let tool = item["next"]["also"][0]["tool"]
                .as_str()
                .unwrap()
                .to_string();
            let input = item["next"]["also"][0]["input"].clone();

            // `awaits` reads one party's items and counts the others.
            let mine = json_ok(operator.get(&format!("/api/attention{WS}&awaits=operator")));
            assert!(
                mine["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["id"] == item_id.as_str()),
                "{mine}"
            );
            let theirs = json_ok(operator.get(&format!("/api/attention{WS}&awaits=agent")));
            assert_eq!(theirs["others"]["by_kind"]["notice_open"], 1, "{theirs}");

            // Read-only primary `next` refuses to open a write card (stays a command).
            let card_base = format!("/api/attention/items/{item_id}/next{WS}&kind=notice_open");
            let run_path = format!("/api/attention/items/{item_id}/next/run{WS}");
            error_code(operator.get(&card_base), 409, "attention_next_refused");

            // Write `also=0` returns the §3.1 card with `needs: ["reason"]`.
            let card = json_ok(operator.get(&format!("{card_base}&also=0")));
            assert_eq!(card["item_id"], item_id);
            assert_eq!(card["kind"], "notice_open");
            assert_eq!(card["also"], 0);
            assert_eq!(card["tool"], tool);
            assert_eq!(card["input"], input);
            assert_eq!(card["needs"], json!(["reason"]));
            assert_eq!(card["card"]["tool"], tool);
            assert_eq!(card["card"]["registry"]["writes"], true);
            assert_eq!(card["card"]["admission"]["allowed"], true, "{card}");

            // Without the operator session the run is refused and audited.
            let agent = fixture.server(false);
            let denied = error_code(
                agent.send(
                    "POST",
                    &run_path,
                    json!({
                        "kind": "notice_open",
                        "also": 0,
                        "tool": tool,
                        "input": input,
                        "values": { "reason": "disk cleared" },
                    }),
                ),
                403,
                "authorization_denied",
            );
            assert_eq!(denied["operation"], "attention.next_run");
            assert!(
                attention_notice_item(&operator, &notice_id).is_some(),
                "denied run must leave notice open"
            );
            let denials = orbit_core::app::audit::list_audit_events_with_kind(
                fixture.runtime.stored(),
                None,
                None,
                Some("attention.next_run".into()),
                Some(AuditEventStatus::Denied),
                None,
                10,
            )
            .unwrap();
            assert_eq!(denials.len(), 1, "{denials:?}");

            // Missing required `reason` or mismatched call refuses with 409 and runs nothing.
            error_code(
                operator.send(
                    "POST",
                    &run_path,
                    json!({
                        "kind": "notice_open",
                        "also": 0,
                        "tool": tool,
                        "input": input,
                        "values": {},
                    }),
                ),
                409,
                "attention_next_refused",
            );
            let mut wrong_input = input.clone();
            wrong_input["id"] = json!("ntc_other");
            let stale = error_code(
                operator.send(
                    "POST",
                    &run_path,
                    json!({
                        "kind": "notice_open",
                        "also": 0,
                        "tool": tool,
                        "input": wrong_input,
                        "values": { "reason": "disk cleared" },
                    }),
                ),
                409,
                "attention_next_refused",
            );
            assert!(
                stale["error"].as_str().unwrap().contains("Nothing ran"),
                "{stale}"
            );
            assert!(
                attention_notice_item(&operator, &notice_id).is_some(),
                "mismatched run must leave notice open"
            );

            // Confirming runs the call once as the operator and clears the item.
            let ran = json_ok(operator.send(
                "POST",
                &run_path,
                json!({
                    "kind": "notice_open",
                    "also": 0,
                    "tool": tool,
                    "input": input,
                    "values": { "reason": "disk cleared" },
                }),
            ));
            assert_eq!(ran["tool"], tool);
            assert_eq!(ran["input"]["reason"], "disk cleared");
            assert!(!ran["output"].is_null(), "{ran}");

            // The notice is now closed; a second press finds no item and runs nothing.
            assert!(
                attention_notice_item(&operator, &notice_id).is_none(),
                "item should clear after applying next step"
            );
            error_code(
                operator.send(
                    "POST",
                    &run_path,
                    json!({
                        "kind": "notice_open",
                        "also": 0,
                        "tool": tool,
                        "input": input,
                        "values": { "reason": "disk cleared" },
                    }),
                ),
                409,
                "attention_next_refused",
            );
            // An unresolved workspace selector reports that resolve failure.
            let missing = operator.get("/api/attention?workspace=ws_missing_candidate");
            assert_eq!(missing.status().as_u16(), 400);
            let missing_body: Value = missing.json().unwrap();
            assert!(
                missing_body["error"]
                    .as_str()
                    .is_some_and(|message| message.contains("ws_missing_candidate")),
                "expected resolve failure naming stale selector, got: {missing_body}"
            );
        },
    );
}

/// A backlog task held by `no-drain` alone for long enough to be a
/// `held_ready` item; the later `ready_hours_ago`, the higher it ranks.
fn add_held_task(runtime: &Run, title: &str, ready_hours_ago: i64) -> String {
    let id = task::add_task(
        runtime,
        TaskAddParams {
            title: title.into(),
            description: "Attention held task HTTP fixture".into(),
            status: Some(TaskStatus::Backlog),
            tags: vec!["no-drain".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let mut entered = TaskHistoryEntry::new(
        Utc::now() - chrono::Duration::hours(ready_hours_ago),
        "system",
        "status_changed",
    );
    entered.to_status = Some(TaskStatus::Backlog);
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                append_history: vec![entered],
                ..Default::default()
            },
        )
        .unwrap();
    id
}

/// A Claude credential the fixture admits and its servers inherit, so a macOS
/// host adds no `claude-worker-token` warning to the attention items. Call it
/// before the first server starts and hold the guard while the test runs.
fn hold_worker_credential(fixture: &Fixture) -> orbit_common::test_env::ScopedEnv {
    let config = fixture.global.join("config.toml");
    let mut text = fs::read_to_string(&config).unwrap_or_default();
    text.push_str("\n[execution.env]\npass = [\"HOME\", \"PATH\", \"CLAUDE_CODE_OAUTH_TOKEN\"]\n");
    fs::write(&config, text).unwrap();
    orbit_common::test_env::scoped([("CLAUDE_CODE_OAUTH_TOKEN", Some("fixture-worker-token"))])
}

fn operator_server(fixture: &Fixture) -> Server {
    let blank = std::ffi::OsStr::new("");
    fixture.server_with_envs(
        true,
        &[("ORBIT_AGENT_NAME", blank), ("ORBIT_AGENT_MODEL", blank)],
    )
}

/// The card of `item_id`'s `held_ready` step, then its run with `values`.
fn press_held(operator: &Server, item_id: &str, also: Option<usize>, values: Value) -> Value {
    let also_query = also.map_or_else(String::new, |index| format!("&also={index}"));
    let card = json_ok(operator.get(&format!(
        "/api/attention/items/{item_id}/next{WS}&kind=held_ready{also_query}"
    )));
    json_ok(operator.send(
        "POST",
        &format!("/api/attention/items/{item_id}/next/run{WS}"),
        json!({
            "kind": "held_ready",
            "also": also,
            "tool": card["tool"],
            "input": card["input"],
            "values": values,
        }),
    ))
}

#[test]
fn attention_records_a_hold_from_the_held_task_card() {
    isolated(
        "attention::attention_records_a_hold_from_the_held_task_card",
        || {
            let fixture = Fixture::new();
            let _credential = hold_worker_credential(&fixture);
            let id = add_held_task(&fixture.runtime, "Held by tag only", 3);
            let operator = operator_server(&fixture);

            let envelope = json_ok(operator.get(&format!("/api/attention{WS}&kind=held_ready")));
            let item = &envelope["items"][0];
            assert_eq!(item["refs"]["task_id"], id, "{envelope}");
            let also = item["next"]["also"].as_array().unwrap();
            let record = also
                .iter()
                .position(|step| step["needs"].is_array())
                .unwrap_or_else(|| panic!("no record-hold step: {item}"));
            let needs = &also[record]["needs"];
            let values = json!({
                needs[0].as_str().unwrap(): "waiting for the vendor",
                needs[1].as_str().unwrap(): "the vendor ships",
            });

            press_held(
                &operator,
                item["id"].as_str().unwrap(),
                Some(record),
                values,
            );

            let task = json_ok(operator.get(&format!("/api/tasks/{id}{WS}")));
            assert_eq!(task["hold"]["reason"], "waiting for the vendor", "{task}");
            assert_eq!(task["hold"]["until"], "the vendor ships", "{task}");
            assert!(
                task["tags"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("no-drain")),
                "{task}"
            );
        },
    );
}

#[test]
fn attention_runs_a_step_of_an_item_beyond_the_workspace_cap() {
    isolated(
        "attention::attention_runs_a_step_of_an_item_beyond_the_workspace_cap",
        || {
            let fixture = Fixture::new();
            let _credential = hold_worker_credential(&fixture);
            // The item that became ready last ranks last of its severity.
            let shown = add_held_task(&fixture.runtime, "Shown, then displaced", 3);
            let operator = operator_server(&fixture);
            let list = format!("/api/attention{WS}&kind=held_ready");
            let item_id = json_ok(operator.get(&list))["items"][0]["id"]
                .as_str()
                .unwrap()
                .to_owned();
            for index in 0..200 {
                add_held_task(&fixture.runtime, &format!("Higher ranked {index}"), 4);
            }
            let envelope = json_ok(operator.get(&list));
            assert!(
                !envelope["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["id"] == item_id.as_str()),
                "the fixture must displace the shown item: {envelope}"
            );

            // The displaced item's card and run still reach it: release it.
            press_held(&operator, &item_id, None, json!({}));
            let task = json_ok(operator.get(&format!("/api/tasks/{shown}{WS}")));
            assert!(
                !task["tags"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("no-drain")),
                "{task}"
            );
        },
    );
}

#[cfg(unix)]
#[test]
fn attention_reports_unreachable_registered_host_as_degraded_not_empty() {
    isolated(
        "attention::attention_reports_unreachable_registered_host_as_degraded_not_empty",
        || {
            let fixture = Fixture::new();
            fs::write(
                fixture.global.join("hosts.toml"),
                "schema_version = 1\n\n[[hosts]]\nname = \"down-host\"\nmachine_id = \"hm_downhost000001\"\nssh = \"down-host-ssh\"\ntask_prefix = \"DH\"\n",
            )
            .unwrap();
            let bin_dir = fixture.path("fake-ssh-bin");
            fs::create_dir_all(&bin_dir).unwrap();
            let ssh_path = bin_dir.join("ssh");
            fs::write(
                &ssh_path,
                "#!/bin/sh\necho 'ssh: connect to host down-host-ssh port 22: Connection refused' >&2\nexit 255\n",
            )
            .unwrap();
            fs::set_permissions(&ssh_path, fs::Permissions::from_mode(0o755)).unwrap();

            let mut path = std::ffi::OsString::from(bin_dir.as_os_str());
            if let Some(existing) = std::env::var_os("PATH") {
                path.push(":");
                path.push(existing);
            }
            let server = fixture.server_with_envs(true, &[("PATH", path.as_os_str())]);

            let envelope = json_ok(server.get("/api/attention?workspace=all"));
            let degraded = envelope["degraded"]
                .as_array()
                .expect("degraded array present");
            assert!(
                degraded.iter().any(|entry| {
                    let scope = entry["scope"].as_str().unwrap_or("");
                    let msg = entry["message"].as_str().unwrap_or("");
                    scope.contains("down-host")
                        || scope.contains("hm_downhost000001")
                        || msg.contains("down-host")
                        || msg.contains("Connection refused")
                }),
                "expected down-host in degraded: {envelope}"
            );
            let hosts = envelope["hosts"].as_array().expect("hosts array present");
            assert!(
                hosts.iter().any(|h| {
                    h["machine_id"] == "hm_downhost000001" && h["reachability"] != "reachable"
                }),
                "expected hm_downhost000001 non-reachable in hosts: {envelope}"
            );
        },
    );
}

/// Register another workspace whose task partition is not its id, as for a
/// checkout bound before `workspace init` supplied one.
fn add_partitioned_workspace(fixture: &Fixture, name: &str) -> Run {
    let path = orbit_registry::workspace_registry::registry_path_for(&fixture.global);
    let mut registry = orbit_registry::workspace_registry::load_registry_from(&path).unwrap();
    let mut workspace = registry.workspaces[0].clone();
    workspace.id = format!("ws_http_{name}");
    workspace.name = name.into();
    let repo = fixture.path(name);
    let work = repo.join(".orbit");
    fs::create_dir_all(&work).unwrap();
    fs::write(
        work.join("config.yaml"),
        format!("schema_version: 1\nworkspace_id: ws_{name}_partition\n"),
    )
    .unwrap();
    let checkout = WorkspaceCheckout::owner(workspace.id.clone(), repo, work);
    registry.workspaces.push(workspace.clone());
    registry.checkouts.push(checkout.clone());
    orbit_registry::workspace_registry::save_registry_to(&registry, &path).unwrap();
    orbit_cmd::test_support::open_registered_checkout(&fixture.global, &workspace, &checkout)
        .and_then(orbit_core::composition::Opening::into_run)
        .unwrap()
}

fn add_task(runtime: &Run, title: &str, dependencies: Vec<String>) -> String {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.into(),
            description: "Attention cause HTTP fixture".into(),
            status: Some(TaskStatus::Backlog),
            dependencies,
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

/// A task stopped on `dependency`, its recovery escalated so it is an item.
fn add_stopped_task(runtime: &Run, dependency: &str) {
    let id = add_task(runtime, "Use the schema", vec![dependency.to_string()]);
    for status in [TaskStatus::InProgress, TaskStatus::Blocked] {
        let update = TaskUpdateParams {
            status: Some(status),
            ..Default::default()
        };
        task::update_task_with_identity(runtime, &id, update, Some("codex".into()), None).unwrap();
    }
    let escalated = TaskHistoryEntry::new(Utc::now(), "system", "final_recovery_escalated");
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                append_history: vec![escalated],
                ..Default::default()
            },
        )
        .unwrap();
}

#[test]
fn attention_cause_names_a_task_of_another_workspace_by_the_id_that_reads_it() {
    isolated(
        "attention::attention_cause_names_a_task_of_another_workspace_by_the_id_that_reads_it",
        || {
            let fixture = Fixture::new();
            let _credential = hold_worker_credential(&fixture);
            let owner = add_partitioned_workspace(&fixture, "awaited");
            let awaited = add_task(&owner, "Ship the schema", Vec::new());
            // One waits in the serving workspace, one in a sibling of it.
            add_stopped_task(&fixture.runtime, &awaited);
            add_stopped_task(&add_partitioned_workspace(&fixture, "waiting"), &awaited);
            let server = fixture.server(true);

            let envelope = json_ok(server.get("/api/attention?workspace=all"));
            let items = envelope["items"].as_array().unwrap();
            assert_eq!(items.len(), 2, "{envelope}");
            for item in items {
                assert_eq!(
                    item["cause"]["dependencies"],
                    json!([{
                        "task_id": awaited,
                        "title": "Ship the schema",
                        "workspace_id": "ws_http_awaited",
                    }]),
                    "{envelope}"
                );
            }
            let page =
                json_ok(server.get(&format!("/api/tasks/{awaited}?workspace=ws_http_awaited")));
            assert_eq!(page["title"], "Ship the schema", "{page}");
        },
    );
}
