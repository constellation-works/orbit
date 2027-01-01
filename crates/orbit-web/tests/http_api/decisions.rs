use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
use orbit_types::task::{
    DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest, DecisionRequestState,
    PluginApply, TaskStatus,
};
use orbit_types::telemetry::AuditEventStatus;
use serde_json::{Value, json};

use super::support::{Fixture, error_code, isolated};

fn assert_decision_answer_audit(
    runtime: &orbit_core::runtime::Run,
    decision_id: &str,
    expected_task_id: Option<&str>,
    expected_status: AuditEventStatus,
) {
    let audits = orbit_core::app::audit::list_audit_events(
        runtime.stored(),
        None,
        Some("task.mutation".to_string()),
        None,
        None,
        20,
    )
    .unwrap();
    let row = audits
        .iter()
        .find(|row| {
            row.subcommand.as_deref() == Some("decision_answer")
                && row
                    .arguments_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    .and_then(|args| {
                        args.get("decision_id")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .as_deref()
                    == Some(decision_id)
        })
        .unwrap_or_else(|| {
            panic!("missing decision_answer audit row for {decision_id}: {audits:?}")
        });
    assert_eq!(row.target_id.as_deref(), expected_task_id, "{row:?}");
    assert_eq!(row.task_id.as_deref(), expected_task_id, "{row:?}");
    assert_eq!(row.status, expected_status, "{row:?}");
}

#[test]
fn decision_listing_warns_when_a_bundle_has_a_missing_artifact() {
    use orbit_core::app::task::TaskUpdateParams;
    use orbit_core::test_support::fixture_store::maintenance::task_registry::{
        TaskRegistryStore, task_registry_path,
    };
    use orbit_types::task::TaskArtifact;

    isolated(
        "decisions::decision_listing_warns_when_a_bundle_has_a_missing_artifact",
        || {
            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            let task = task::add_task(
                runtime,
                TaskAddParams {
                    title: "Task with missing evidence".into(),
                    ..Default::default()
                },
            )
            .unwrap();
            task::update_task_with_identity(
                runtime,
                &task.id,
                TaskUpdateParams {
                    upsert_artifacts: vec![TaskArtifact::from_text(
                        "checks/owner-gates-after.log",
                        "passed",
                    )],
                    ..Default::default()
                },
                None,
                Some("codex".into()),
            )
            .unwrap();
            let file = task::get_task_artifact_manifest(runtime.stored(), &task.id)
                .unwrap()
                .remove(0);
            let registry = TaskRegistryStore::open(&task_registry_path(&fixture.global)).unwrap();
            let bundle = registry
                .canonical_task_bundle_path(&runtime.base().workspace_id().unwrap(), &task.id)
                .unwrap();
            std::fs::remove_file(bundle.join("artifacts").join(file.blob)).unwrap();
            let server = fixture.server(true);
            let listed =
                super::support::json_ok(server.get("/api/decisions?workspace=ws_http_fixture"));
            assert_eq!(listed["total"], 0);
            assert!(listed["items"].as_array().unwrap().is_empty());
            assert!(
                listed["warnings"][0].as_str().unwrap().contains(&task.id),
                "{listed}"
            );
            assert!(
                !server
                    .get(&format!(
                        "/api/decisions?workspace=ws_http_fixture&task_id={}",
                        task.id
                    ))
                    .status()
                    .is_success()
            );
        },
    );
}

#[test]
fn decision_answer_refusals_keep_structured_client_errors() {
    isolated(
        "decisions::decision_answer_refusals_keep_structured_client_errors",
        || {
            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            let task = task::add_task(
                runtime,
                TaskAddParams {
                    title: "Blocked awaiting a decision".into(),
                    status: Some(TaskStatus::Blocked),
                    ..Default::default()
                },
            )
            .unwrap();
            let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
            let blocked_at = history
                .iter()
                .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
                .unwrap()
                .at;
            let request = DecisionRequest::new(
                task.id.to_string(),
                DecisionGate::BlockTriage,
                vec![DecisionAnswer {
                    risk_tier: Default::default(),
                    id: "dismiss".into(),
                    label: "Dismiss".into(),
                    consequence: "Leave blocked".into(),
                    option: None,
                    acts: Vec::new(),
                }],
                DecisionBinding::BlockEpisode {
                    episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
                },
                "block_triage".into(),
                chrono::Utc::now(),
            );
            orbit_core::test_support::EngineHost::new(runtime)
                .apply_task_automation_update(
                    &task.id,
                    TaskAutomationUpdate {
                        append_history: vec![request.history_entry("system")],
                        ..Default::default()
                    },
                )
                .unwrap();
            let server = fixture.server(true);
            error_code(
                server.send(
                    "POST",
                    "/api/decisions/missing-request/answer",
                    json!({"answer": "approve"}),
                ),
                404,
                "request_not_found",
            );
            assert_decision_answer_audit(
                runtime,
                "missing-request",
                None,
                AuditEventStatus::Failure,
            );
            error_code(
                server.send(
                    "POST",
                    &format!("/api/decisions/{}/answer", request.id),
                    json!({"answer": "unknown"}),
                ),
                400,
                "answer_not_allowed",
            );
            assert_decision_answer_audit(
                runtime,
                &request.id,
                Some(&task.id),
                AuditEventStatus::Failure,
            );
            assert_eq!(
                task::get_task(runtime.stored(), &task.id).unwrap().status,
                TaskStatus::Blocked
            );
        },
    );
}

/// A blocked task holding one open block-triage request, as block triage
/// raises it, and that request.
pub(super) fn blocked_task_with_request(
    runtime: &orbit_core::runtime::Run,
    title: &str,
) -> DecisionRequest {
    let task = task::add_task(
        runtime,
        TaskAddParams {
            title: title.into(),
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    )
    .unwrap();
    raise_block_triage(runtime, &task.id)
}

fn raise_block_triage(runtime: &orbit_core::runtime::Run, task_id: &str) -> DecisionRequest {
    let blocked_at = task::get_task_history(runtime.stored(), task_id)
        .unwrap()
        .iter()
        .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
        .unwrap()
        .at;
    let request = DecisionRequest::new(
        task_id.to_string(),
        DecisionGate::BlockTriage,
        vec![DecisionAnswer {
            risk_tier: Default::default(),
            id: "dismiss".into(),
            label: "Dismiss".into(),
            consequence: "Leave blocked".into(),
            option: None,
            acts: Vec::new(),
        }],
        DecisionBinding::BlockEpisode {
            episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        },
        "block_triage".into(),
        chrono::Utc::now(),
    );
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_history: vec![request.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    request
}

fn listed_ids(listed: &serde_json::Value) -> Vec<String> {
    listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_string())
        .collect()
}

/// [ORB-21835] The dashboard's waiting count lists open decisions every 15
/// seconds; on a ~10k-task workspace each list read every task bundle and
/// took seconds although no task held a request. A later read now skips a
/// bundle the store has not written since a clean read found no request in
/// it, and still reads every changed bundle: new, answered and re-raised
/// requests and fresh corruption all show on the next read.
/// [ORB-22913] Warm scans must also avoid hydrating every task's envelope
/// merely to select ids; terminal bundles still participate in corruption
/// detection and closed-request listings.
#[cfg(unix)]
#[test]
fn decision_listing_rereads_only_bundles_changed_since_a_clean_read() {
    use orbit_core::app::task::TaskUpdateParams;
    use orbit_core::test_support::fixture_store::maintenance::task_registry::{
        TaskRegistryStore, task_registry_path,
    };
    use orbit_types::task::TaskArtifact;
    use std::os::unix::fs::PermissionsExt;

    isolated(
        "decisions::decision_listing_rereads_only_bundles_changed_since_a_clean_read",
        || {
            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            let waiting = blocked_task_with_request(runtime, "Waits on a decision");
            let quiet = task::add_task(
                runtime,
                TaskAddParams {
                    title: "Blocked, nothing asked yet".into(),
                    status: Some(TaskStatus::Blocked),
                    ..Default::default()
                },
            )
            .unwrap();
            let evidence = task::add_task(
                runtime,
                TaskAddParams {
                    title: "Holds evidence".into(),
                    status: Some(TaskStatus::Done),
                    ..Default::default()
                },
            )
            .unwrap();
            task::update_task_with_identity(
                runtime,
                &evidence.id,
                TaskUpdateParams {
                    upsert_artifacts: vec![TaskArtifact::from_text("checks/gates.log", "passed")],
                    ..Default::default()
                },
                None,
                Some("codex".into()),
            )
            .unwrap();
            let registry = TaskRegistryStore::open(&task_registry_path(&fixture.global)).unwrap();
            let workspace = runtime.base().workspace_id().unwrap();
            let bundle = |id: &str| registry.canonical_task_bundle_path(&workspace, id).unwrap();
            let server = fixture.counted_task_server();
            let list = |query: &str| {
                super::support::json_ok(
                    server.get(&format!("/api/decisions?workspace=ws_http_fixture{query}")),
                )
            };

            let first = list("");
            assert_eq!(listed_ids(&first), vec![waiting.id.clone()], "{first}");
            assert!(first.get("warnings").is_none(), "{first}");

            // Make the quiet task's bundle unreadable without a store write:
            // a permission change moves no stamp. A read of that bundle now
            // fails, so a clean answer shows the list did not read it.
            let description = bundle(&quiet.id).join("description.md");
            std::fs::set_permissions(&description, std::fs::Permissions::from_mode(0o000)).unwrap();
            let trace_before = server.task_query_trace().len();
            let unread = list("");
            std::fs::set_permissions(&description, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                listed_ids(&unread),
                vec![waiting.id.clone()],
                "a bundle unchanged since its clean read must not be read again: {unread}"
            );
            assert!(unread.get("warnings").is_none(), "{unread}");
            let trace = server.task_query_trace();
            assert_eq!(
                trace[trace_before..]
                    .iter()
                    .filter(|row| row["span"]["name"] == "task_index_freshness")
                    .count(),
                0,
                "ORB-22913: whole-bundle proofs must avoid a redundant workspace envelope freshness pass"
            );
            assert_eq!(
                trace[trace_before..]
                    .iter()
                    .filter(|row| row["span"]["name"] == "task_envelope_selection")
                    .count(),
                0,
                "ORB-22913: polling the waiting count must select ids without hydrating workspace envelopes"
            );

            // A request raised on the skipped task shows on the next read.
            let raised = raise_block_triage(runtime, &quiet.id);
            let both = list("");
            assert_eq!(
                listed_ids(&both),
                vec![waiting.id.clone(), raised.id.clone()],
                "{both}"
            );

            // An answer closes the request on the next read; closed requests
            // still list on request, with their effective state.
            super::support::json_ok(fixture.server(true).send(
                "POST",
                &format!(
                    "/api/decisions/{}/answer?workspace=ws_http_fixture",
                    waiting.id
                ),
                json!({"answer": "dismiss"}),
            ));
            let audits = orbit_core::app::audit::list_audit_events(
                runtime.stored(),
                None,
                Some("task.mutation".to_string()),
                None,
                None,
                20,
            )
            .unwrap();
            assert!(
                audits
                    .iter()
                    .any(|row| row.subcommand.as_deref() == Some("decision_answer")
                        && row.target_id.as_deref() == Some(waiting.task_id.as_str())),
                "{audits:?}"
            );
            let open = list("");
            assert_eq!(listed_ids(&open), vec![raised.id.clone()], "{open}");
            let closed = list("&include_closed=true");
            assert_eq!(
                listed_ids(&closed),
                vec![waiting.id.clone(), raised.id.clone()],
                "{closed}"
            );
            assert_eq!(closed["items"][0]["state"], "answered", "{closed}");
            assert_eq!(closed["items"][1]["state"], "open", "{closed}");
            assert_eq!(list("&gate=block_triage"), open);
            assert!(listed_ids(&list("&gate=script_grant&include_closed=true")).is_empty());
            let task_query = format!("&task_id={}", waiting.task_id);
            assert!(listed_ids(&list(&task_query)).is_empty());
            let task_closed = list(&format!(
                "{task_query}&include_closed=true&gate=block_triage"
            ));
            assert_eq!(listed_ids(&task_closed), vec![waiting.id.clone()]);
            assert_eq!(task_closed["items"][0], closed["items"][0]);

            // Damage to a bundle read clean before still warns.
            let file = task::get_task_artifact_manifest(runtime.stored(), &evidence.id)
                .unwrap()
                .remove(0);
            std::fs::remove_file(bundle(&evidence.id).join("artifacts").join(file.blob)).unwrap();
            let damaged = list("");
            assert_eq!(listed_ids(&damaged), vec![raised.id.clone()], "{damaged}");
            assert!(
                damaged["warnings"][0]
                    .as_str()
                    .unwrap()
                    .contains(evidence.id.as_str()),
                "{damaged}"
            );
            assert_eq!(list("&gate=script_grant")["warnings"], damaged["warnings"]);
            assert_eq!(
                list("&include_closed=true")["warnings"],
                damaged["warnings"]
            );
            assert!(
                !server
                    .get(&format!(
                        "/api/decisions?workspace=ws_http_fixture&task_id={}",
                        evidence.id
                    ))
                    .status()
                    .is_success()
            );
        },
    );
}

/// A `plugin_request` answer runs the plugin's apply tool at operator
/// ceiling, so the dashboard takes the operator session for it; with that
/// session an uninstalled plugin refuses `plugin_unavailable` and the
/// request stays open.
#[test]
fn plugin_request_answers_need_the_operator_session() {
    isolated(
        "decisions::plugin_request_answers_need_the_operator_session",
        || {
            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            let task = task::add_task(
                runtime,
                TaskAddParams {
                    title: "Holds a plugin decision".into(),
                    ..Default::default()
                },
            )
            .unwrap();
            let digest = format!("sha256:{}", "a".repeat(64));
            let mut request = DecisionRequest::new(
                task.id.to_string(),
                DecisionGate::PluginRequest,
                vec![DecisionAnswer {
                    risk_tier: Default::default(),
                    id: "accept".into(),
                    label: "Accept".into(),
                    consequence: "The plugin records the acceptance".into(),
                    option: None,
                    acts: Vec::new(),
                }],
                DecisionBinding::PluginObject {
                    plugin: "demo".into(),
                    subject: "result-1".into(),
                    revision: "r1".into(),
                    manifest_digest: digest.clone(),
                },
                "plugin".into(),
                chrono::Utc::now(),
            );
            request.plugin_apply = Some(Box::new(PluginApply {
                plugin: "demo".into(),
                subject: "result-1".into(),
                tool: "demo.settle".into(),
                manifest_digest: digest,
                input: json!({"result": "result-1"}),
                revision: "r1".into(),
                requested_by: None,
            }));
            orbit_core::test_support::EngineHost::new(runtime)
                .apply_task_automation_update(
                    &task.id,
                    TaskAutomationUpdate {
                        append_history: vec![request.history_entry("plugin:demo")],
                        ..Default::default()
                    },
                )
                .unwrap();
            let path = format!("/api/decisions/{}/answer", request.id);
            error_code(
                fixture
                    .server(false)
                    .send("POST", &path, json!({"answer": "accept"})),
                403,
                "authorization_denied",
            );
            error_code(
                fixture
                    .server(true)
                    .send("POST", &path, json!({"answer": "accept"})),
                403,
                "plugin_unavailable",
            );
            let open = task::get_task_decision_requests(runtime, &task.id).unwrap();
            assert_eq!(open[0].state, DecisionRequestState::Open);
        },
    );
}

/// An `act_request` answer makes the calls its option carries as the
/// operator, so the dashboard's answer route takes the operator session. The
/// read serves Orbit's card for each act; a press without the session is
/// refused with nothing called, and one press with it approves the option and
/// answers with the act's row.
#[test]
fn act_request_answers_need_the_operator_session() {
    isolated(
        "decisions::act_request_answers_need_the_operator_session",
        || {
            let fixture = Fixture::new().with_workspace_config("\n[crews.dk]\nkind = \"human\"\n");
            let runtime = &fixture.runtime;
            let add = |title: &str, crew: Option<&str>| {
                task::add_task(
                    runtime,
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
            };
            let holder = add("Withdraw the design", Some("dk"));
            let target = add("Design part one", None);
            let raised = orbit_core::adapter::tool_execution::run_tool(
                runtime,
                "orbit.decision.raise",
                json!({
                    "model": "codex",
                    "task_id": holder,
                    "question": "Withdraw the design?",
                    "options": [
                        {"label": "Keep the design", "consequence": "Nothing is lost.",
                         "recommended": true, "acts": [
                            {"kind": "orbit", "tool": "orbit.task.update",
                             "input": {"id": target, "status": "rejected"},
                             "reason": "The expectations proposal replaced it."}]},
                        {"label": "Leave it", "consequence": "The task stays queued."},
                    ],
                }),
            )
            .unwrap();
            assert_eq!(raised["gate"], "act_request", "{raised}");
            let request_id = raised["id"].as_str().unwrap();

            let shown = fixture
                .server(false)
                .get(&format!("/api/decisions/{request_id}?task_id={holder}"));
            assert!(shown.status().is_success());
            let shown: Value = shown.json().unwrap();
            let card = &shown["answers"][0]["acts"][0]["card"];
            assert_eq!(card["preview"], format!("Rejects {target}"), "{shown}");
            assert_eq!(card["admission"]["allowed"], true, "{shown}");
            assert_eq!(card["registry"]["writes"], true, "{shown}");
            assert_eq!(
                card["targets"][0],
                format!("{target} (backlog): Design part one"),
                "{shown}"
            );

            let path = format!("/api/decisions/{request_id}/answer");
            let denied = error_code(
                fixture
                    .server(false)
                    .send("POST", &path, json!({"answer": "1"})),
                403,
                "authorization_denied",
            );
            assert_eq!(denied["operation"], "decision.act_approve", "{denied}");
            let open = task::get_task_decision_requests(runtime, &holder).unwrap();
            assert_eq!(open[0].state, DecisionRequestState::Open);
            assert_eq!(
                task::get_task(runtime.stored(), &target).unwrap().status,
                TaskStatus::Backlog
            );

            // The operator's own launch: the act's call takes its writer from
            // the serving process, as every dashboard write does, so this server
            // names no agent.
            let blank = std::ffi::OsStr::new("");
            let pressed = fixture
                .server_with_envs(
                    true,
                    &[("ORBIT_AGENT_NAME", blank), ("ORBIT_AGENT_MODEL", blank)],
                )
                .send("POST", &path, json!({"answer": "1"}));
            assert!(pressed.status().is_success(), "{}", pressed.text().unwrap());
            let pressed: Value = pressed.json().unwrap();
            let rows = &pressed["request"]["resolution"]["act_apply"]["rows"];
            assert_eq!(rows[0]["state"], "applied", "{pressed}");
            assert_eq!(rows[0]["tool"], "orbit.task.update", "{pressed}");
            assert_eq!(
                task::get_task(runtime.stored(), &target).unwrap().status,
                TaskStatus::Rejected
            );
            assert_eq!(
                task::get_task(runtime.stored(), &holder).unwrap().status,
                TaskStatus::Done
            );
        },
    );
}

#[test]
fn decision_read_route_and_list_parameters_serve_the_shared_contract() {
    isolated(
        "decisions::decision_read_route_and_list_parameters_serve_the_shared_contract",
        || {
            let fixture = Fixture::new();
            let request = blocked_task_with_request(&fixture.runtime, "Waits on triage");
            let server = fixture.server(true);
            let ws = "workspace=ws_http_fixture";

            let shown =
                super::support::json_ok(server.get(&format!("/api/decisions/{}?{ws}", request.id)));
            let mut show_form = orbit_core::adapter::tool_execution::run_tool(
                &fixture.runtime,
                "orbit.decision.show",
                json!({"id": request.id}),
            )
            .unwrap();
            show_form["capabilities"] =
                json!({"decision_answer": {"authorized": true, "reason": null}});
            assert_eq!(
                shown, show_form,
                "the read route serves the show form and the session's right to answer"
            );
            assert_eq!(shown["state"], "open");
            error_code(
                server.get(&format!("/api/decisions/dr-missing?{ws}")),
                404,
                "request_not_found",
            );

            let open = super::support::json_ok(server.get(&format!("/api/decisions?{ws}")));
            assert_eq!(open["items"][0]["id"], request.id.as_str(), "{open}");
            assert_eq!(open["total"], 1, "{open}");
            assert!(open.get("truncated").is_none(), "{open}");

            let first_open_page = super::support::json_ok(
                server.get(&format!("/api/decisions?{ws}&state=open&offset=0")),
            );
            assert_eq!(first_open_page["items"][0]["id"], request.id.as_str());
            assert_eq!(first_open_page["total"], 1, "{first_open_page}");
            assert_eq!(first_open_page["truncated"], false, "{first_open_page}");

            let rows = super::support::json_ok(server.get(&format!(
                "/api/decisions?{ws}&state=open&state=answered&gate=block_triage,agent_request&projection=summary&limit=5&q={}",
                request.task_id
            )));
            assert_eq!(rows["total"], 1, "{rows}");
            assert_eq!(rows["truncated"], false, "{rows}");
            assert_eq!(rows["items"][0]["id"], request.id.as_str());
            assert!(rows["items"][0].get("answers").is_none(), "{rows}");

            for query in ["state=closed", "projection=brief", "limit=0", "limit=many"] {
                let response = server.get(&format!("/api/decisions?{ws}&{query}"));
                assert_eq!(response.status().as_u16(), 400, "{query}");
            }

            let comma_states = super::support::json_ok(
                server.get(&format!("/api/decisions?{ws}&state=answered,open")),
            );
            assert_eq!(comma_states["total"], 1, "{comma_states}");
            assert_eq!(comma_states["items"][0]["id"], request.id.as_str());

            let repeated_gates = super::support::json_ok(server.get(&format!(
                "/api/decisions?{ws}&gate=script_grant&gate=block_triage"
            )));
            assert_eq!(repeated_gates["total"], 1, "{repeated_gates}");
            assert_eq!(repeated_gates["items"][0]["id"], request.id.as_str());

            let other_states = super::support::json_ok(
                server.get(&format!("/api/decisions?{ws}&state=answered,superseded")),
            );
            assert_eq!(other_states["total"], 0, "{other_states}");
            assert!(other_states["items"].as_array().unwrap().is_empty());

            let refuse = |query: &str, error: &str| {
                let response = server.get(&format!("/api/decisions?{ws}&{query}"));
                let status = response.status().as_u16();
                let body: Value = response.json().expect("HTTP JSON body");
                assert_eq!(status, 400, "{query}: {body}");
                assert_eq!(body["error"], error, "{query}");
                assert!(
                    body.get("items").is_none(),
                    "{query} must not list decisions: {body}"
                );
            };
            refuse("task_id=", "task_id must not be empty");
            refuse("task_id=%20", "task_id must not be empty");
            for bad_gate in [
                "gate=",
                "gate=%20",
                "gate=,",
                "gate=%20,%20",
                "gate=block_triage,",
                "gate=,block_triage",
                "gate=block_triage,,act_request",
                "gate=block_triage&gate=",
            ] {
                refuse(bad_gate, "gate must not be empty");
            }
            for bad_state in [
                "state=",
                "state=%20",
                "state=,",
                "state=%20,%20",
                "state=open,",
                "state=,open",
                "state=open,,answered",
                "state=open&state=",
            ] {
                refuse(bad_state, "state must not be empty");
            }
            refuse("projection=", "projection must not be empty");
            refuse("include_closed=", "include_closed must be true or false");
            refuse(
                &format!("task_id=other&task_id={}", request.task_id),
                "task_id must appear once",
            );
            refuse(
                "projection=summary&projection=full",
                "projection must appear once",
            );
            refuse("limit=5&limit=1", "limit must appear once");
            refuse(
                "include_closed=true&include_closed=false",
                "include_closed must appear once",
            );
        },
    );
}

#[test]
fn governed_decision_answers_require_operator_and_missing_is_not_found() {
    isolated(
        "decisions::governed_decision_answers_require_operator_and_missing_is_not_found",
        || {
            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            let server = fixture.server(false);
            error_code(
                server.send(
                    "POST",
                    "/api/decisions/missing-request/answer",
                    json!({"answer":"accept"}),
                ),
                404,
                "request_not_found",
            );
            assert_decision_answer_audit(
                runtime,
                "missing-request",
                None,
                AuditEventStatus::Failure,
            );
            for gate in [DecisionGate::ScriptGrant, DecisionGate::ResidentAuthority] {
                let task = task::add_task(
                    runtime,
                    TaskAddParams {
                        title: format!("Governed {gate:?}"),
                        ..Default::default()
                    },
                )
                .unwrap();
                let binding = match gate {
                    DecisionGate::ScriptGrant => DecisionBinding::ScriptGrant {
                        script: "fixture".into(),
                        digest: "fixture".into(),
                        capabilities: "fixture".into(),
                    },
                    _ => DecisionBinding::ResidentAuthority { revision: 0 },
                };
                let request = DecisionRequest::new(
                    task.id.to_string(),
                    gate,
                    vec![DecisionAnswer {
                        risk_tier: Default::default(),
                        id: "accept".into(),
                        label: "Accept".into(),
                        consequence: "Accept".into(),
                        option: None,
                        acts: Vec::new(),
                    }],
                    binding,
                    "fixture".into(),
                    chrono::Utc::now(),
                );
                orbit_core::test_support::EngineHost::new(runtime)
                    .apply_task_automation_update(
                        &task.id,
                        TaskAutomationUpdate {
                            append_history: vec![request.history_entry("system")],
                            ..Default::default()
                        },
                    )
                    .unwrap();
                let before = task::get_task_decision_requests(runtime, &task.id).unwrap()[0].state;
                assert_eq!(before, DecisionRequestState::Open);
                error_code(
                    server.send(
                        "POST",
                        &format!("/api/decisions/{}/answer", request.id),
                        json!({"answer":"accept"}),
                    ),
                    403,
                    "authorization_denied",
                );
                assert_decision_answer_audit(
                    runtime,
                    &request.id,
                    Some(&task.id),
                    AuditEventStatus::Denied,
                );
                assert_eq!(
                    task::get_task_decision_requests(runtime, &task.id).unwrap()[0].state,
                    before
                );
            }
        },
    );
}

/// A request final recovery stored is shown with short words, whenever it was
/// opened. The words of anyone else, and of a closed request, stay.
#[test]
fn only_final_recoverys_own_answers_are_shown_in_short_words() {
    isolated(
        "decisions::only_final_recoverys_own_answers_are_shown_in_short_words",
        || {
            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            let server = fixture.server(true);
            for (raised_by, id, label, shown) in [
                ("final_recovery", "done", "Done — requeue", "Try again"),
                ("final_recovery", "done", "Requeue the task", "Try again"),
                (
                    "final_recovery",
                    "done",
                    "Requeue the task (candidate is discarded)",
                    "Try again",
                ),
                (
                    "final_recovery",
                    "dismiss",
                    "Keep blocked",
                    "Leave it stopped",
                ),
                ("final_recovery", "1", "Keep blocked", "Keep blocked"),
                (
                    "final_recovery",
                    "done",
                    "Requeue on crew x",
                    "Requeue on crew x",
                ),
                ("block_triage", "dismiss", "Keep blocked", "Keep blocked"),
            ] {
                let mut request = blocked_task_with_request(runtime, label);
                request.id = format!("{}-own", request.id);
                request.raised_by = raised_by.into();
                request.answers[0].id = id.into();
                request.answers[0].label = label.into();
                orbit_core::test_support::EngineHost::new(runtime)
                    .apply_task_automation_update(
                        &request.task_id,
                        TaskAutomationUpdate {
                            append_history: vec![request.history_entry("system")],
                            ..Default::default()
                        },
                    )
                    .unwrap();
                let read = super::support::json_ok(server.get(&format!(
                    "/api/decisions/{}?task_id={}",
                    request.id, request.task_id
                )));
                let answer = &read["answers"][0];
                assert_eq!(answer["label"], shown, "{raised_by} {id}: {read}");
                let kept = answer["consequence"] == request.answers[0].consequence.as_str();
                assert_eq!(kept, label == shown, "{read}");
                let sentence = answer["consequence"].as_str().unwrap();
                assert_eq!(
                    sentence.ends_with("The reviewed candidate is discarded."),
                    label.contains("discarded"),
                    "{read}"
                );
            }
        },
    );
}

/// [ORB-43189] Answering a superseded, expired or already-answered request
/// returns its typed refusal code, `GET /api/decisions/{id}` reports the
/// closed state so the dashboard can reload or dismiss the card, and open
/// listings no longer return it.
#[test]
fn stale_decision_answers_report_closed_state_over_http() {
    isolated(
        "decisions::stale_decision_answers_report_closed_state_over_http",
        || {
            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            let server = fixture.server(true);

            // 1) Superseded request: moving the blocked task back to backlog
            //    supersedes its block-triage request.
            let superseded = blocked_task_with_request(runtime, "Superseded decision");
            task::update_task_as_human(
                runtime,
                &superseded.task_id,
                task::TaskUpdateParams {
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
                "operator".into(),
            )
            .unwrap();
            error_code(
                server.send(
                    "POST",
                    &format!("/api/decisions/{}/answer", superseded.id),
                    json!({"answer": "dismiss"}),
                ),
                400,
                "request_superseded",
            );
            let shown_sup = super::support::json_ok(server.get(&format!(
                "/api/decisions/{}?task_id={}",
                superseded.id, superseded.task_id
            )));
            assert_eq!(shown_sup["state"], "superseded", "{shown_sup}");

            // 2) Expired request: past `expires_at`.
            let expired_task = task::add_task(
                runtime,
                TaskAddParams {
                    title: "Expired decision".into(),
                    status: Some(TaskStatus::Blocked),
                    ..Default::default()
                },
            )
            .unwrap();
            let blocked_at = task::get_task_history(runtime.stored(), &expired_task.id)
                .unwrap()
                .iter()
                .rev()
                .find(|entry| entry.to_status == Some(TaskStatus::Blocked))
                .unwrap()
                .at;
            let mut expired = DecisionRequest::new(
                expired_task.id.to_string(),
                DecisionGate::BlockTriage,
                vec![DecisionAnswer {
                    risk_tier: Default::default(),
                    id: "dismiss".into(),
                    label: "Keep blocked".into(),
                    consequence: "Leave blocked".into(),
                    option: None,
                    acts: Vec::new(),
                }],
                DecisionBinding::BlockEpisode {
                    episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
                },
                "block_triage".into(),
                chrono::Utc::now() - chrono::Duration::hours(48),
            );
            expired.expires_at = chrono::Utc::now() - chrono::Duration::hours(1);
            orbit_core::test_support::EngineHost::new(runtime)
                .apply_task_automation_update(
                    &expired_task.id,
                    TaskAutomationUpdate {
                        append_history: vec![expired.history_entry("system")],
                        ..Default::default()
                    },
                )
                .unwrap();
            error_code(
                server.send(
                    "POST",
                    &format!("/api/decisions/{}/answer", expired.id),
                    json!({"answer": "dismiss"}),
                ),
                400,
                "request_expired",
            );
            let shown_exp = super::support::json_ok(server.get(&format!(
                "/api/decisions/{}?task_id={}",
                expired.id, expired.task_id
            )));
            assert_eq!(shown_exp["state"], "expired", "{shown_exp}");

            // 3) Already answered request: second answer returns
            //    `request_superseded` naming already answered, and `show`
            //    reports `state: "answered"`.
            let answered = blocked_task_with_request(runtime, "Answered decision");
            let first = super::support::json_ok(server.send(
                "POST",
                &format!("/api/decisions/{}/answer", answered.id),
                json!({"answer": "dismiss"}),
            ));
            assert_eq!(first["request"]["state"], "answered", "{first}");
            let second_body = error_code(
                server.send(
                    "POST",
                    &format!("/api/decisions/{}/answer", answered.id),
                    json!({"answer": "dismiss"}),
                ),
                400,
                "request_superseded",
            );
            assert!(
                second_body["error"]
                    .as_str()
                    .is_some_and(|msg| msg.contains("already answered")),
                "{second_body}"
            );
            let shown_ans = super::support::json_ok(server.get(&format!(
                "/api/decisions/{}?task_id={}",
                answered.id, answered.task_id
            )));
            assert_eq!(shown_ans["state"], "answered", "{shown_ans}");

            // None of the three closed requests appear in open decision listings.
            let open = super::support::json_ok(server.get("/api/decisions"));
            let open_ids: Vec<&str> = open["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|item| item["id"].as_str())
                .collect();
            for closed_id in [&superseded.id, &expired.id, &answered.id] {
                assert!(
                    !open_ids.contains(&closed_id.as_str()),
                    "closed request {closed_id} must not appear in open listing: {open_ids:?}"
                );
            }
        },
    );
}
