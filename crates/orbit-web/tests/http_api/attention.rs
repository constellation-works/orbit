//! Attention dashboard API: list projection from `orbit.attention`, next-step
//! §3.1 card, operator-only run, refusals that run nothing, and degraded-host
//! coverage when a registered remote host does not answer.

use orbit_types::telemetry::AuditEventStatus;
use serde_json::{Value, json};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use super::support::{Fixture, Server, error_code, isolated, json_ok};

const WS: &str = "?workspace=ws_http_fixture";

fn post_warn_notice(operator: &Server, title: &str) -> String {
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

fn attention_notice_item(server: &Server, notice_id: &str) -> Option<Value> {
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
