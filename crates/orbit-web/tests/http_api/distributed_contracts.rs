use axum::http::StatusCode;
use chrono::Utc;
use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_core::test_support::fixture_store::contract::{
    AdmissionRunContext, ClaimInspection, ExecutionClaim, ExecutionClaimPhase,
};
use orbit_types::task::ExecutionLocation;
use serde_json::Value;

use super::support::{Fixture, Server, error_code, isolated};

pub(super) fn owner_state_with_claims(
    runtime: &Run,
    claims: impl IntoIterator<Item = (String, String, ExecutionClaimPhase)>,
) {
    let workspace_id = runtime.base().workspace_id().expect("workspace id");
    let connection = runtime
        .stored()
        .sqlite_store()
        .expect("sqlite store")
        .connection();
    let connection = connection.lock().expect("sqlite connection");
    for (claim_id, task_id, phase) in claims {
        let now = Utc::now().to_rfc3339();
        let claim = ExecutionClaim {
            claim_id,
            task_id,
            request_id: "request-fixture".into(),
            executed_on: ExecutionLocation {
                machine_id: "hm_fixture".into(),
                machine_name: Some("fixture-host".into()),
            },
            run_context: AdmissionRunContext {
                run_id: "run-fixture".into(),
                job_name: "task_claimed_pipeline".into(),
                machine_name: Some("fixture-host".into()),
            },
            footprint: vec!["src/main.rs".into()],
            reservation_id: "reservation-fixture".into(),
            reservation_expires_at: now.clone(),
            phase,
            repair: None,
        };
        let inspection = ClaimInspection {
            claim: claim.clone(),
            bound_run: None,
            created_at: now.clone(),
            updated_at: now.clone(),
            last_event: if phase.is_unsettled() {
                "claimed".into()
            } else {
                "settled".into()
            },
            age_seconds: Some(0),
            unresolved_merge_intent: None,
            landing_invalidated: false,
            release: None,
            preserved_candidate: None,
            settlement: None,
            steering: None,
            leaf_run_evidence: None,
            late_leaf_effort: None,
            late_leaf_model: None,
            leaf_observation: None,
            leaf_invocations: None,
        };
        let claim_json = serde_json::to_string(&claim).expect("serialize claim fixture");
        let inspection_json =
            serde_json::to_string(&inspection).expect("serialize claim inspection fixture");
        for (kind, payload) in [
            ("distributed-execution-claim-v1", claim_json),
            ("distributed-claim-lifecycle-v1", inspection_json),
        ] {
            connection
                .execute(
                    "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    (
                        workspace_id.as_str(),
                        kind,
                        claim.claim_id.as_str(),
                        payload.as_str(),
                        "api-test-fixture",
                        now.as_str(),
                    ),
                )
                .expect("insert claim fixture row");
        }
    }
    drop(connection);
}

#[test]
fn claim_console_filters_by_task_and_state_and_compacts_settled_rows() {
    isolated(
        "distributed_contracts::claim_console_filters_by_task_and_state_and_compacts_settled_rows",
        || {
            let fixture = Fixture::new();
            owner_state_with_claims(
                &fixture.runtime,
                [
                    (
                        "active-1".into(),
                        "ORB-1".into(),
                        ExecutionClaimPhase::Running,
                    ),
                    (
                        "active-2".into(),
                        "ORB-2".into(),
                        ExecutionClaimPhase::HandedOff,
                    ),
                    (
                        "settled-1".into(),
                        "ORB-1".into(),
                        ExecutionClaimPhase::Failed,
                    ),
                    (
                        "settled-2".into(),
                        "ORB-1".into(),
                        ExecutionClaimPhase::Revoked,
                    ),
                    (
                        "settled-3".into(),
                        "ORB-2".into(),
                        ExecutionClaimPhase::Landed,
                    ),
                ],
            );
            let server = fixture.server(true);

            let default: Value = body_json(get(&server, "/distributed/claims?workspace=default"));
            let default_claims = default["claims"].as_array().expect("claims");
            assert_eq!(default_claims.len(), 2, "the default is unsettled claims");
            assert!(
                default_claims
                    .iter()
                    .all(|claim| claim["unsettled"] == true)
            );

            let task_filtered: Value = body_json(get(
                &server,
                "/distributed/claims?workspace=default&task=ORB-1",
            ));
            let task_claims = task_filtered["claims"].as_array().expect("claims");
            assert_eq!(task_claims.len(), 1);
            assert_eq!(task_claims[0]["task_id"], "ORB-1");

            let settled: Value = body_json(get(
                &server,
                "/distributed/claims?workspace=default&state=settled&task=ORB-1",
            ));
            let settled_claims = settled["claims"].as_array().expect("claims");
            assert_eq!(settled_claims.len(), 2);
            for claim in settled_claims {
                assert_eq!(claim.as_object().expect("summary").len(), 5);
                assert!(claim["claim_id"].is_string());
                assert_eq!(claim["task_id"], "ORB-1");
                assert_eq!(claim["host"], "fixture-host");
                assert!(claim["outcome"].is_string());
                assert!(claim["settled_at"].is_string());
            }

            let all: Value = body_json(get(
                &server,
                "/distributed/claims?workspace=default&state=all",
            ));
            let all_claims = all["claims"].as_array().expect("claims");
            assert_eq!(all_claims.len(), 5);
            assert_eq!(
                all_claims
                    .iter()
                    .filter(|claim| claim.as_object().is_some_and(|row| row.len() == 5))
                    .count(),
                3
            );
            assert!(
                all_claims
                    .iter()
                    .filter(|claim| claim["unsettled"] == true)
                    .all(|claim| claim["run_context"].is_object())
            );

            let detailed: Value = body_json(get(
                &server,
                "/distributed/claims?workspace=default&state=settled&detail=true",
            ));
            let detailed_claims = detailed["claims"].as_array().expect("claims");
            assert_eq!(detailed_claims.len(), 3);
            assert!(
                detailed_claims
                    .iter()
                    .all(|claim| claim["footprint"].is_array())
            );
        },
    );
}

#[test]
fn default_claim_response_stays_small_with_long_settled_history() {
    isolated(
        "distributed_contracts::default_claim_response_stays_small_with_long_settled_history",
        || {
            let fixture = Fixture::new();
            let claims = (0..500)
                .map(|index| {
                    (
                        format!("settled-{index:04}"),
                        "ORB-1".into(),
                        ExecutionClaimPhase::Failed,
                    )
                })
                .chain((0..5).map(|index| {
                    (
                        format!("active-{index}"),
                        "ORB-1".into(),
                        ExecutionClaimPhase::Running,
                    )
                }));
            owner_state_with_claims(&fixture.runtime, claims);
            let server = fixture.server(true);

            let response = get(&server, "/distributed/claims?workspace=default");
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.bytes().expect("response body");
            assert!(
                bytes.len() < 50_000,
                "default response is {} bytes",
                bytes.len()
            );
            let json: Value = serde_json::from_slice(&bytes).expect("JSON response");
            assert_eq!(json["claims"].as_array().expect("claims").len(), 5);
        },
    );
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

#[test]
fn retry_handoff_inactive_workspace_is_typed_workspace_unavailable() {
    isolated(
        "distributed_contracts::retry_handoff_inactive_workspace_is_typed_workspace_unavailable",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let body = serde_json::json!({"expected_candidate_commit":"aaaa","expected_base_commit":"bbbb","expected_latest_attempt":1,"expected_latest_state":"stopped","reason":"retry safely","request_key":"r1"});
            let uri = "/api/distributed/handoffs/abc123/retry?workspace=ws_http_fixture";
            // The selected workspace becomes inactive (its checkout moved)
            // before the replay. The Ws extractor answers before the retry
            // handler and its receipt lookup, so the refusal is environmental:
            // it stays a 400 but must carry the typed code the browser uses
            // to retain a retained request_key.
            let registry_path =
                orbit_registry::workspace_registry::registry_path_for(&fixture.global);
            let original_registry = std::fs::read(&registry_path).unwrap();
            edit_registry(&fixture, |registry| {
                registry.checkouts[0].repo_root = fixture.path("missing-checkout");
            });
            let refused = error_code(
                server.send("POST", uri, body.clone()),
                400,
                "workspace_unavailable",
            );
            assert!(
                refused["error"]
                    .as_str()
                    .is_some_and(|message| message.contains("is inactive")),
                "{refused}"
            );
            // After the workspace is active again the same replay is no longer
            // refused as workspace_unavailable; it reaches the handler.
            std::fs::write(&registry_path, &original_registry).unwrap();
            let restored = server.send("POST", uri, body);
            let restored_body: Value = restored.json().unwrap();
            assert_ne!(
                restored_body.get("code"),
                Some(&serde_json::json!("workspace_unavailable")),
                "{restored_body}"
            );
        },
    );
}

fn get(server: &Server, uri: &str) -> reqwest::blocking::Response {
    server.get(&format!(
        "/api{}",
        uri.replace("workspace=default", "workspace=ws_http_fixture")
    ))
}

fn body_json(response: reqwest::blocking::Response) -> Value {
    response.json().unwrap()
}

#[test]
fn a_replica_checkout_reads_empty_and_refuses_every_owner_action() {
    isolated(
        "distributed_contracts::a_replica_checkout_reads_empty_and_refuses_every_owner_action",
        || {
            let fixture = Fixture::replica_of("hm_fixture_remote");
            let server = fixture.server(true);
            let response = get(&server, "/distributed/claims?workspace=default");
            assert_eq!(response.status(), StatusCode::OK);
            let json = body_json(response);
            assert_eq!(json["owner_workspace"], false);
            assert_eq!(json["refusal"], "replica_checkout");
            assert_eq!(json["claims"].as_array().unwrap().len(), 0);
            for (uri, body) in [
                (
                    "/distributed/handoffs/abc123/retry",
                    serde_json::json!({"expected_candidate_commit":"aaaa","expected_base_commit":"bbbb","expected_latest_attempt":1,"expected_latest_state":"stopped","reason":"retry safely","request_key":"r1"}),
                ),
                (
                    "/distributed/handoffs/abc123/approve",
                    serde_json::json!({"expected_candidate_commit":"aaaa","expected_base_commit":"bbbb","request_id":"r1"}),
                ),
                (
                    "/distributed/handoffs/abc123/revoke",
                    serde_json::json!({"expected_candidate_commit":"aaaa","expected_base_commit":"bbbb","reason":"withdrawn","request_id":"r1"}),
                ),
                (
                    "/distributed/claims/claim1/recover",
                    serde_json::json!({"expected_phase":"running","status":"blocked","reason":"host lost","request_id":"r1"}),
                ),
            ] {
                let response = server.send(
                    "POST",
                    &format!("/api{uri}?workspace=ws_http_fixture"),
                    body,
                );
                assert_eq!(response.status(), StatusCode::FORBIDDEN, "{uri}");
                assert_eq!(body_json(response)["code"], "replica_checkout", "{uri}");
            }
        },
    );
}

/// Each operator route refuses a bad reason or replay key with a 400 `{error}`
/// from the core operation, before any receipt is written. The 2000-byte
/// reason and 128-byte key are the accepted boundary; they pass the bounds
/// and fail later for the absent handoff or claim.
#[test]
fn operator_handoff_reason_and_replay_key_are_bounded_on_every_route() {
    isolated(
        "distributed_contracts::operator_handoff_reason_and_replay_key_are_bounded_on_every_route",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            fn retry_body(reason: &str, key: &str) -> Value {
                serde_json::json!({"expected_candidate_commit":"aaaa","expected_base_commit":"bbbb","expected_latest_attempt":1,"expected_latest_state":"stopped","reason":reason,"request_key":key})
            }
            fn revoke_body(reason: &str, key: &str) -> Value {
                serde_json::json!({"expected_candidate_commit":"aaaa","expected_base_commit":"bbbb","reason":reason,"request_id":key})
            }
            fn recover_body(reason: &str, key: &str) -> Value {
                serde_json::json!({"expected_phase":"running","status":"blocked","reason":reason,"request_id":key})
            }
            type BodyFor = fn(&str, &str) -> Value;
            let routes: [(&str, BodyFor); 3] = [
                (
                    "/api/distributed/handoffs/abc123/retry?workspace=ws_http_fixture",
                    retry_body,
                ),
                (
                    "/api/distributed/handoffs/abc123/revoke?workspace=ws_http_fixture",
                    revoke_body,
                ),
                (
                    "/api/distributed/claims/claim1/recover?workspace=ws_http_fixture",
                    recover_body,
                ),
            ];
            let long_reason = "r".repeat(2001);
            let long_key = "k".repeat(129);
            for (uri, body) in routes {
                for (reason, key) in [
                    (long_reason.as_str(), "ok-key"),
                    ("retry safely", "has space"),
                    ("retry safely", long_key.as_str()),
                ] {
                    let response = server.send("POST", uri, body(reason, key));
                    assert_eq!(response.status(), 400, "{uri} {reason:.12} {key}");
                    let json: Value = response.json().unwrap();
                    assert!(json["error"].is_string(), "{uri}: {json}");
                }
                // The boundary values pass the bounds and fail later, on the
                // absent handoff or claim, not on the reason or key.
                let boundary = server.send("POST", uri, body(&"r".repeat(2000), &"k".repeat(128)));
                let json: Value = boundary.json().unwrap();
                assert!(
                    !json["error"].as_str().unwrap_or_default().contains("bytes"),
                    "{uri}: {json}"
                );
            }
        },
    );
}

#[test]
fn operator_handoff_audit_never_contains_unbounded_or_invalid_reason_or_key() {
    isolated(
        "distributed_contracts::operator_handoff_audit_never_contains_unbounded_or_invalid_reason_or_key",
        || {
            let fixture = Fixture::new();
            let operations = ["handoff.retry", "handoff.revoke", "claim.recover"];
            let routes = [
                "/api/distributed/handoffs/abc123/retry?workspace=ws_http_fixture",
                "/api/distributed/handoffs/abc123/revoke?workspace=ws_http_fixture",
                "/api/distributed/claims/claim1/recover?workspace=ws_http_fixture",
            ];
            let long_reason = "r".repeat(2001);
            let invalid_key = "has space";
            let body_for = |index: usize, reason: &str, key: &str| -> Value {
                match index {
                    0 => {
                        serde_json::json!({"expected_candidate_commit":"aaaa","expected_base_commit":"bbbb","expected_latest_attempt":1,"expected_latest_state":"stopped","reason":reason,"request_key":key})
                    }
                    1 => {
                        serde_json::json!({"expected_candidate_commit":"aaaa","expected_base_commit":"bbbb","reason":reason,"request_id":key})
                    }
                    _ => {
                        serde_json::json!({"expected_phase":"running","status":"blocked","reason":reason,"request_id":key})
                    }
                }
            };
            // Operator (refused) path: core refuses, audit is a failure row.
            {
                let server = fixture.server(true);
                for (index, uri) in routes.iter().enumerate() {
                    for (reason, key) in [
                        (long_reason.as_str(), "ok-key"),
                        ("retry safely", invalid_key),
                    ] {
                        let response = server.send("POST", uri, body_for(index, reason, key));
                        assert_eq!(response.status(), 400, "{uri}");
                    }
                    // Valid values audit trimmed.
                    let _ = server.send(
                        "POST",
                        uri,
                        body_for(index, "  retry safely  ", "  ok-key  "),
                    );
                }
            }
            // Non-operator (denied) path: audit is a denied row.
            {
                let server = fixture.server(false);
                for (index, uri) in routes.iter().enumerate() {
                    for (reason, key) in [
                        (long_reason.as_str(), "ok-key"),
                        ("retry safely", invalid_key),
                    ] {
                        let response = server.send("POST", uri, body_for(index, reason, key));
                        assert_eq!(response.status(), 403, "{uri}");
                    }
                }
            }
            for operation in operations {
                let events = orbit_core::app::audit::list_audit_events_with_kind(
                    fixture.runtime.stored(),
                    None,
                    None,
                    Some(operation.to_string()),
                    None,
                    None,
                    100,
                )
                .expect("list audit events");
                let rows: Vec<_> = events
                    .iter()
                    .filter(|event| event.command == "dashboard.operations")
                    .collect();
                assert!(!rows.is_empty(), "{operation} should be audited");
                assert!(
                    rows.iter().any(|event| {
                        event.status == orbit_types::telemetry::AuditEventStatus::Denied
                    }),
                    "{operation} denied row audited"
                );
                assert!(
                    rows.iter().any(|event| {
                        event.status == orbit_types::telemetry::AuditEventStatus::Failure
                    }),
                    "{operation} failure row audited"
                );
                for event in &rows {
                    let arguments = event.arguments_json.as_deref().unwrap_or_default();
                    assert!(
                        !arguments.contains(&long_reason),
                        "{operation} audit leaked long reason: {arguments:.80}"
                    );
                    assert!(
                        !arguments.contains(invalid_key),
                        "{operation} audit leaked invalid key: {arguments}"
                    );
                    assert!(
                        arguments.len() <= 2500,
                        "{operation} audit unbounded: {} bytes",
                        arguments.len()
                    );
                }
                // A valid request audits the trimmed reason (and, for retry,
                // the trimmed key).
                assert!(
                    rows.iter().any(|event| {
                        let arguments = event.arguments_json.as_deref().unwrap_or_default();
                        arguments.contains("\"reason\":\"retry safely\"")
                    }),
                    "{operation} valid audit should hold trimmed reason: {rows:?}"
                );
            }
            let retry_rows = orbit_core::app::audit::list_audit_events_with_kind(
                fixture.runtime.stored(),
                None,
                None,
                Some("handoff.retry".to_string()),
                None,
                None,
                100,
            )
            .expect("list retry audit events");
            assert!(
                retry_rows.iter().any(|event| {
                    event
                        .arguments_json
                        .as_deref()
                        .unwrap_or_default()
                        .contains("\"request_key\":\"ok-key\"")
                }),
                "retry audit should hold trimmed key"
            );
        },
    );
}

#[test]
fn handoff_approval_respects_open_revision_decisions() {
    use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
    use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::task::{
        DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest, TaskHistoryEntry,
        TaskStatus,
    };
    use serde_json::json;

    isolated(
        "distributed_contracts::handoff_approval_respects_open_revision_decisions",
        || {
            for (has_decision, held, path) in [
                (true, false, false),
                (false, false, false),
                (true, true, false),
                (false, true, false),
                (false, true, true),
            ] {
                let fixture = if held {
                    Fixture::new()
                        .with_workspace_config("[workflow]\ndistributed_completion = 'done'\n")
                } else {
                    Fixture::new()
                };
                let runtime = &fixture.runtime;
                let hold = if path {
                    json!({"rule":"protected", "field":"paths","pattern":"src/**",
                        "matched":"src/lib.rs","run_id":"held-1"})
                } else {
                    json!({"rule":"security", "field":"tags", "pattern":"security",
                     "matched":"security", "run_id":"held-1"})
                };
                let task = task::add_task(
                    runtime,
                    TaskAddParams {
                        title: "Review handoff".into(),
                        status: Some(TaskStatus::Backlog),
                        ..Default::default()
                    },
                )
                .unwrap();
                for status in [TaskStatus::InProgress, TaskStatus::Review] {
                    task::update_task_as_human(
                        runtime,
                        &task.id,
                        TaskUpdateParams {
                            status: Some(status),
                            execution_summary: Some("Ready for review".into()),
                            ..Default::default()
                        },
                        "fixture".into(),
                    )
                    .unwrap();
                }
                super::support::bind_task_run_to_host(&fixture, &task.id, "run-fixture");
                let mut pulled = TaskHistoryEntry::new(Utc::now(), "fixture", "pulled_by");
                pulled.note = Some(json!({"claim_id":"claim-fixture"}).to_string());
                orbit_core::test_support::EngineHost::new(runtime)
                    .apply_task_automation_update(
                        &task.id,
                        TaskAutomationUpdate {
                            append_history: vec![pulled],
                            ..Default::default()
                        },
                    )
                    .unwrap();
                let task = task::get_task(runtime.stored(), &task.id).unwrap();
                let request = DecisionRequest::new(
                    task.id.clone(),
                    DecisionGate::AgentRequest,
                    vec![DecisionAnswer {
                        id: "approve".into(),
                        label: "Approve".into(),
                        consequence: "Accept".into(),
                        option: None,
                        risk_tier: Default::default(),
                        acts: Vec::new(),
                    }],
                    DecisionBinding::for_task(&task, None),
                    "agent_request".into(),
                    Utc::now(),
                );
                if held {
                    let event = TaskHistoryEntry::new(
                        Utc::now(),
                        "system",
                        orbit_types::workflow::COMPLETION_HELD_EVENT,
                    )
                    .with_decision(Some(
                        orbit_types::task::TaskDecision::CompletionHeld(
                            serde_json::from_value(hold.clone()).unwrap(),
                        ),
                    ));
                    orbit_core::test_support::EngineHost::new(runtime)
                        .apply_task_automation_update(
                            &task.id,
                            TaskAutomationUpdate {
                                append_history: vec![event],
                                ..Default::default()
                            },
                        )
                        .unwrap();
                }
                if has_decision {
                    orbit_core::test_support::EngineHost::new(runtime)
                        .apply_task_automation_update(
                            &task.id,
                            TaskAutomationUpdate {
                                append_history: vec![request.history_entry("system")],
                                ..Default::default()
                            },
                        )
                        .unwrap();
                }
                owner_state_with_claims(
                    runtime,
                    [(
                        "claim-fixture".into(),
                        task.id.clone(),
                        ExecutionClaimPhase::HandedOff,
                    )],
                );
                let workspace = runtime.base().workspace_id().unwrap();
                let candidate = json!({
                    "repository": "owner/repo", "source_branch": "orbit/task",
                    "base_branch": "agent-main", "landing_branch": "agent-main",
                    "candidate": {"commit": "a".repeat(40), "tree": "b".repeat(40)},
                    "base": {"commit": "c".repeat(40), "tree": "d".repeat(40)},
                    "delivery": {"kind": "pull_request", "number": 42}
                });
                let handoff = json!({
                    "schema_version": 1, "workspace_id": workspace, "task_id": task.id,
                    "claim_id": "claim-fixture", "machine_id": "hm_fixture",
                    "run_id": "run-fixture",
                    "candidate": candidate,
                    "review": {"policy": "none", "disposition": "not_required"},
                    "execution_summary": "Ready", "validation": []
                });
                let now = Utc::now().to_rfc3339();
                let store = runtime.stored().sqlite_store().unwrap();
                {
                    let conn = store.connection();
                    let conn = conn.lock().unwrap();
                    let claim_row = "SELECT payload_json FROM task_coordination_rows WHERE \
                        workspace_id=?1 AND kind=?2 AND row_id='claim-fixture'";
                    let state: String = conn
                        .query_row(
                            claim_row,
                            (&workspace, "distributed-claim-lifecycle-v1"),
                            |row| row.get(0),
                        )
                        .unwrap();
                    let mut state: Value = serde_json::from_str(&state).unwrap();
                    state["bound_run"] =
                        json!({"machine_id":"hm_follower_mini","run_id":"run-fixture"});
                    conn.execute(
                        "UPDATE task_coordination_rows SET payload_json=?1 WHERE workspace_id=?2 \
                         AND kind='distributed-claim-lifecycle-v1' AND row_id='claim-fixture'",
                        (state.to_string(), &workspace),
                    )
                    .unwrap();
                    let claim: String = conn
                        .query_row(
                            claim_row,
                            (&workspace, "distributed-execution-claim-v1"),
                            |row| row.get(0),
                        )
                        .unwrap();
                    let claim: Value = serde_json::from_str(&claim).unwrap();
                    let request = json!({
                        "request_id": "request-fixture", "caller_version": "fixture",
                        "caller_schema": 1,
                        "run_context": {"run_id":"run-fixture", "job_name":"task_claimed_pipeline",
                            "machine_name":"fixture-host"},
                        "ship": {"mode":"pr", "base_branch":"agent-main",
                            "landing_branch":"agent-main",
                            "completion":"review", "authorization_reference":null}
                    });
                    let receipt = json!({"state":"full", "receipt": {
                        "schema_version":1, "request":request, "machine_id":"hm_fixture",
                        "claim":claim,
                        "task":null, "invalid_candidates":[], "deferred_conflicts":[],
                        "queue_depth":0
                    }});
                    let receipt_key = orbit_common::security::release::sha256_hex(
                        serde_json::to_string(&("hm_fixture", "request-fixture"))
                            .unwrap()
                            .as_bytes(),
                    );
                    let accepted = json!({"handoff_id":"handoff-fixture", "handoff":handoff,
                        "required_commands":[], "accepted_at":now});
                    if held {
                        use orbit_core::unit::distributed::OWNER_COMPLETION_POLICY;
                        for (kind, payload) in [
                            (
                                "distributed-handoff-authorization-v1",
                                json!({
                                    "authorization_id":"prior","handoff_id":"handoff-fixture",
                                    "claim_id":"claim-fixture","workspace_id":workspace,
                                    "task_id":task.id,"candidate":candidate,
                                    "approver":"workspace","created_at":now,
                                    "source":{
                                        "kind":"owner_policy",
                                        "reference":OWNER_COMPLETION_POLICY
                                    }
                                }),
                            ),
                            (
                                "distributed-landing-start-v1",
                                json!({"authorization_id":"prior",
                                    "handoff_id":"handoff-fixture","state":"pending",
                                    "created_at":now}),
                            ),
                            (
                                "distributed-landing-attempt-v1",
                                json!({"authorization_id":"prior","handoff_id":"handoff-fixture",
                                    "claim_id":"claim-fixture","task_id":task.id,"attempt":1,
                                    "state":"stopped","job_run_id":"held-1","created_at":now,
                                    "updated_at":now}),
                            ),
                        ] {
                            conn.execute(
                                "INSERT INTO task_coordination_rows \
                                (workspace_id,kind,row_id,payload_json,journal_id,created_at) \
                                VALUES (?1,?2,'handoff-fixture',?3,'fixture',?4)",
                                (&workspace, kind, payload.to_string(), &now),
                            )
                            .unwrap();
                        }
                    }
                    for (kind, id, payload) in [
                        (
                            "distributed-handoff-v1",
                            "claim-fixture",
                            accepted.to_string(),
                        ),
                        (
                            "distributed-admission-receipt-v1",
                            receipt_key.as_str(),
                            receipt.to_string(),
                        ),
                    ] {
                        conn.execute(
                            "INSERT INTO task_coordination_rows \
                             (workspace_id,kind,row_id,payload_json,journal_id,created_at) \
                             VALUES (?1,?2,?3,?4,'fixture',?5)",
                            (&workspace, kind, id, payload, &now),
                        )
                        .unwrap();
                    }
                }
                let before_task =
                    serde_json::to_value(task::get_task(runtime.stored(), &task.id).unwrap())
                        .unwrap();
                let before_history = serde_json::to_value(
                    task::get_task_history(runtime.stored(), &task.id).unwrap(),
                )
                .unwrap();
                let before_comments = serde_json::to_value(
                    task::get_task_comments(runtime.stored(), &task.id).unwrap(),
                )
                .unwrap();
                let uri =
                    "/api/distributed/handoffs/handoff-fixture/approve?workspace=ws_http_fixture";
                let mut body = json!({"expected_candidate_commit":"a".repeat(40),
                    "expected_base_commit":"c".repeat(40), "request_id":"approve-1"});
                #[cfg(unix)]
                let bin = super::support::executable_stub_dir();
                let server = if held {
                    use orbit_core::bootstrap::init::{InitOptions, init_workspace_at_root};
                    init_workspace_at_root(
                        &orbit_common::Env::capture(),
                        &fixture.global,
                        InitOptions {
                            global_only: true,
                            refresh_defaults: true,
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    body["held_pull_request"] = json!({"number":42,"attempt":1,"hold":hold});
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let gh = bin.path().join("gh");
                        let pull = json!({"number":42,"state":"OPEN",
                            "author":{"login":"worker"},
                            "url":"https://github.com/owner/repo/pull/42",
                            "headRefOid":"a".repeat(40),"headRefName":"orbit/task",
                            "baseRefName":"agent-main",
                            "isDraft":false,"mergeable":"MERGEABLE",
                                "commits":{"nodes":[{"commit":{"oid":"a".repeat(40),
                                "statusCheckRollup":null}}]}});
                        let answer = json!({"data":{"repository":{"pullRequest":pull}}});
                        std::fs::write(&gh, format!("#!/bin/sh\necho '{answer}'\n")).unwrap();
                        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700))
                            .unwrap();
                        // Ambient agent, resident and managed-run identities confer
                        // no operator capability on a dashboard session.
                        use std::ffi::OsStr;
                        let agent = ("ORBIT_AGENT_NAME", OsStr::new("worker"));
                        let run = ("ORBIT_RUN_ID", OsStr::new("run-fixture"));
                        let managed = ("ORBIT_MANAGED_RUN_CONTEXT", OsStr::new("1"));
                        for env in [
                            vec![],
                            vec![agent],
                            vec![agent, run],
                            vec![agent, run, managed],
                            vec![agent, ("ORBIT_RESIDENT_ID", OsStr::new("reviewer"))],
                        ] {
                            let viewer = fixture.server_with_path_envs(false, bin.path(), &env);
                            let owner = viewer.send(
                                "POST",
                                "/api/distributed/owner/EX-123/approval?workspace=ws_http_fixture",
                                json!({"version":{},"request_id":"attempt","withdraw":false}),
                            );
                            assert_eq!(owner.status(), StatusCode::FORBIDDEN, "{env:?}");
                            let refusal = viewer.send("POST", uri, body.clone());
                            assert_eq!(refusal.status(), StatusCode::FORBIDDEN, "{env:?}");
                        }
                        let dashboard = fixture.server_with_path(true, bin.path());
                        if !has_decision {
                            let console = body_json(get(
                                &dashboard,
                                "/distributed/claims?workspace=ws_http_fixture&detail=true",
                            ));
                            assert_eq!(
                                console["claims"][0]["held_pull_request"],
                                body["held_pull_request"],
                                "{console}"
                            );
                            for (key, value) in [
                                ("state", "MERGED"),
                                ("headRefOid", "moved"),
                                ("baseRefName", "elsewhere"),
                            ] {
                                let mut stale = answer.clone();
                                stale["data"]["repository"]["pullRequest"][key] = json!(value);
                                std::fs::write(&gh, format!("#!/bin/sh\necho '{stale}'\n"))
                                    .unwrap();
                                assert!(
                                    !dashboard
                                        .send("POST", uri, body.clone())
                                        .status()
                                        .is_success(),
                                    "{key}"
                                );
                            }
                            std::fs::write(&gh, format!("#!/bin/sh\necho '{answer}'\n")).unwrap();
                            let mut wrong = body.clone();
                            wrong["expected_base_commit"] = json!("e".repeat(40));
                            assert!(!dashboard.send("POST", uri, wrong).status().is_success());
                            let mut wrong = body.clone();
                            wrong["held_pull_request"]["hold"]["rule"] = json!("another rule");
                            assert!(!dashboard.send("POST", uri, wrong).status().is_success());
                        }
                        dashboard
                    }
                    #[cfg(not(unix))]
                    continue;
                } else {
                    fixture.server(true)
                };
                let count_authorizations = || {
                    let conn = store.connection();
                    let conn = conn.lock().unwrap();
                    conn.query_row(
                        "SELECT count(*) FROM task_coordination_rows WHERE workspace_id=?1 \
                         AND kind='distributed-handoff-authorization-v1'",
                        [&workspace],
                        |row| row.get::<_, i64>(0),
                    )
                    .unwrap()
                };
                if has_decision {
                    let response = server.send("POST", uri, body.clone());
                    assert!(!response.status().is_success());
                    let refusal: Value = response.json().unwrap();
                    let error = refusal["error"].as_str().unwrap();
                    assert!(
                        error.contains(&request.id) && error.to_lowercase().contains("answer"),
                        "{refusal}"
                    );
                    assert_eq!(
                        before_task,
                        serde_json::to_value(task::get_task(runtime.stored(), &task.id).unwrap())
                            .unwrap()
                    );
                    assert_eq!(
                        before_history,
                        serde_json::to_value(
                            task::get_task_history(runtime.stored(), &task.id).unwrap()
                        )
                        .unwrap()
                    );
                    assert_eq!(
                        before_comments,
                        serde_json::to_value(
                            task::get_task_comments(runtime.stored(), &task.id).unwrap()
                        )
                        .unwrap()
                    );
                    assert_eq!(count_authorizations(), i64::from(held));
                    continue;
                }
                let response = server.send("POST", uri, body.clone());
                let status = response.status();
                let approved: Value = response.json().unwrap();
                assert!(status.is_success(), "{status}: {approved}");
                assert_eq!(count_authorizations(), 1);
                #[cfg(unix)]
                if path {
                    let gh = bin.path().join("gh");
                    let script = std::fs::read_to_string(&gh).unwrap();
                    assert!(script.contains("OPEN"));
                    std::fs::write(gh, script.replace("OPEN", "MERGED")).unwrap();
                }
                let replay = server.send("POST", uri, body.clone());
                assert!(replay.status().is_success());
                assert_eq!(replay.json::<Value>().unwrap(), approved);
                assert_eq!(count_authorizations(), 1);
                if held {
                    body["request_id"] = json!("approve-2");
                    assert!(!server.send("POST", uri, body.clone()).status().is_success());
                    let read = |kind: &str| -> Value {
                        let row: String = store
                            .connection()
                            .lock()
                            .unwrap()
                            .query_row(
                                "SELECT payload_json FROM task_coordination_rows \
                             WHERE workspace_id=?1 AND kind=?2 AND row_id='handoff-fixture'",
                                (&workspace, kind),
                                |row| row.get(0),
                            )
                            .unwrap();
                        serde_json::from_str(&row).unwrap()
                    };
                    let record = read("distributed-held-pr-approval-v1");
                    assert_eq!(record["shown"]["hold"], hold);
                    assert_eq!(record["previous_authorization_id"], "prior");
                    assert_eq!(record["authorization"]["approver"], "human");
                    assert_eq!(record["authorization"]["candidate"], candidate);
                    assert_eq!(record["authorization"]["source"]["kind"], "operator");
                    assert_eq!(
                        read("distributed-handoff-authorization-v1")["source"]["kind"],
                        "owner_policy"
                    );
                    let console = body_json(get(
                        &server,
                        "/distributed/claims?workspace=ws_http_fixture&state=all&detail=true",
                    ));
                    assert_eq!(console["claims"][0]["hold_approved"], true, "{console}");
                    assert!(console["claims"][0]["held_pull_request"].is_null());
                    let next = read("distributed-landing-attempt-v1");
                    assert_eq!(next["attempt"], 2);
                    assert!(next["job_run_id"].is_string(), "{next}");
                    let withdraw = json!({"expected_candidate_commit":"a".repeat(40),
                        "expected_base_commit":"c".repeat(40), "request_id":"withdraw-1",
                        "reason":"Stop this landing"});
                    let response =
                        server.send("POST", &uri.replace("/approve", "/revoke"), withdraw);
                    assert!(response.status().is_success(), "{:?}", response.text());
                    assert_eq!(read("distributed-landing-start-v1")["state"], "revoked");
                    body["request_id"] = json!("approve-after-withdraw");
                    assert!(!server.send("POST", uri, body).status().is_success());
                    assert_eq!(
                        read("distributed-landing-attempt-v1")["job_run_id"],
                        next["job_run_id"]
                    );
                    continue;
                }
                let console = body_json(get(
                    &server,
                    "/distributed/claims?workspace=ws_http_fixture&state=all&detail=true",
                ));
                assert_eq!(console["distributed_completion"], "review", "{console}");
                let landing = &console["claims"][0]["handoff"]["landing"];
                assert_eq!(landing["automatic_retries_spent"], false, "{console}");
            }
        },
    );
}

fn coordination_row_count(runtime: &Run) -> i64 {
    let connection = runtime
        .stored()
        .sqlite_store()
        .expect("sqlite store")
        .connection();
    let connection = connection.lock().expect("sqlite connection");
    connection
        .query_row("SELECT COUNT(*) FROM task_coordination_rows", [], |row| {
            row.get(0)
        })
        .expect("count coordination rows")
}

/// Give a fixture claim's lifecycle row raw-only evidence: a steering
/// watermark the console never renders.
fn add_raw_steering_evidence(runtime: &Run, claim_id: &str) {
    let connection = runtime
        .stored()
        .sqlite_store()
        .expect("sqlite store")
        .connection();
    let connection = connection.lock().expect("sqlite connection");
    let payload: String = connection
        .query_row(
            "SELECT payload_json FROM task_coordination_rows WHERE kind = 'distributed-claim-lifecycle-v1' AND row_id = ?1",
            [claim_id],
            |row| row.get(0),
        )
        .expect("lifecycle row");
    let mut payload: Value = serde_json::from_str(&payload).expect("lifecycle json");
    payload["steering"] = serde_json::json!({});
    connection
        .execute(
            "UPDATE task_coordination_rows SET payload_json = ?1 WHERE kind = 'distributed-claim-lifecycle-v1' AND row_id = ?2",
            (payload.to_string(), claim_id),
        )
        .expect("update lifecycle row");
}

/// The owner tool's raw listing and the HTTP console (full and compact rows)
/// render the same inspected claims: identity, phase and timestamps agree,
/// while each profile keeps its own fields and the reads write nothing.
#[test]
fn owner_tool_and_console_project_the_same_claim_inspection() {
    isolated(
        "distributed_contracts::owner_tool_and_console_project_the_same_claim_inspection",
        || {
            // The raw owner read is the operator's recovery surface; no
            // agent envelope from the calling shell may stand in for it.
            let _operator = orbit_common::test_env::scoped([
                ("ORBIT_OPERATOR", Some("1")),
                ("ORBIT_AGENT_NAME", None),
                ("ORBIT_AGENT_MODEL", None),
                ("ORBIT_MANAGED_RUN_CONTEXT", None),
                ("ORBIT_TASK_ACTOR_KIND", None),
            ]);
            let fixture = Fixture::new();
            owner_state_with_claims(
                &fixture.runtime,
                [
                    (
                        "active-1".into(),
                        "ORB-1".into(),
                        ExecutionClaimPhase::Running,
                    ),
                    (
                        "settled-1".into(),
                        "ORB-1".into(),
                        ExecutionClaimPhase::Landed,
                    ),
                ],
            );
            add_raw_steering_evidence(&fixture.runtime, "settled-1");
            let rows_before = coordination_row_count(&fixture.runtime);

            let raw = orbit_core::adapter::tool_execution::run_tool(
                &fixture.runtime,
                "orbit.drain.claims",
                serde_json::json!({}),
            )
            .expect("owner tool claims");
            let raw = raw.as_array().expect("raw claims are an array");
            assert_eq!(raw.len(), 2, "{raw:?}");
            let raw_row = |id: &str| {
                raw.iter()
                    .find(|row| row["claim"]["claim_id"] == id)
                    .unwrap_or_else(|| panic!("raw claim {id}"))
                    .clone()
            };

            let server = fixture.server(true);
            let full = body_json(get(
                &server,
                "/distributed/claims?workspace=default&state=all&detail=true",
            ));
            let full = full["claims"].as_array().expect("full claims").clone();
            assert_eq!(full.len(), 2);
            let compact = body_json(get(
                &server,
                "/distributed/claims?workspace=default&state=settled",
            ));
            let compact = compact["claims"]
                .as_array()
                .expect("compact claims")
                .clone();
            assert_eq!(compact.len(), 1);
            let active = body_json(get(&server, "/distributed/claims?workspace=default"));
            let active = active["claims"].as_array().expect("active claims").clone();
            assert_eq!(active.len(), 1);
            assert_eq!(active[0]["claim_id"], "active-1");

            for console in &full {
                let id = console["claim_id"].as_str().expect("claim id");
                let raw = raw_row(id);
                let claim = &raw["claim"];
                for key in ["claim_id", "task_id", "request_id", "phase", "footprint"] {
                    assert_eq!(console[key], claim[key], "{id} {key}");
                }
                for key in ["created_at", "updated_at", "last_event", "bound_run"] {
                    assert_eq!(console[key], raw[key], "{id} {key}");
                }
                assert_eq!(console["executed_on"]["known"], true);
                assert_eq!(
                    console["executed_on"]["machine_id"],
                    claim["executed_on"]["machine_id"]
                );
                assert_eq!(console["reservation"]["id"], claim["reservation_id"]);
                assert_eq!(
                    console["reservation"]["expires_at"],
                    claim["reservation_expires_at"]
                );
                // Dashboard-only derived fields stay off the raw read.
                for key in [
                    "phase_summary",
                    "authorizes_execution",
                    "unsettled",
                    "bound_run_navigable",
                    "inspect_on",
                    "footprint_protected",
                    "handoff",
                    "current",
                    "recover_targets",
                ] {
                    assert!(console.get(key).is_some(), "{id} console {key}");
                    assert!(raw.get(key).is_none(), "{id} raw {key}");
                }
                // Raw optional evidence stays off the console.
                assert!(console.get("steering").is_none(), "{id} console steering");
            }
            assert_eq!(raw_row("settled-1")["steering"], serde_json::json!({}));
            assert!(raw_row("active-1").get("steering").is_none());

            let settled = raw_row("settled-1");
            assert_eq!(
                compact[0],
                serde_json::json!({
                    "claim_id": "settled-1",
                    "task_id": "ORB-1",
                    "host": "fixture-host",
                    "outcome": settled["claim"]["phase"],
                    "settled_at": settled["updated_at"],
                })
            );

            assert_eq!(
                coordination_row_count(&fixture.runtime),
                rows_before,
                "owner claim reads create no claim or receipt"
            );

            let replica = Fixture::replica_of("hm_fixture_remote");
            let refused = orbit_core::adapter::tool_execution::run_tool(
                &replica.runtime,
                "orbit.drain.claims",
                serde_json::json!({}),
            )
            .expect_err("a replica refuses the raw owner read");
            assert!(
                refused.to_string().contains("replica of machine"),
                "{refused}"
            );
        },
    );
}

#[test]
fn claim_recovery_reports_missing_task_as_not_found() {
    isolated(
        "distributed_contracts::claim_recovery_reports_missing_task_as_not_found",
        || {
            let fixture = Fixture::new();
            owner_state_with_claims(
                &fixture.runtime,
                [(
                    "claim-missing".into(),
                    "ORB-999999".into(),
                    ExecutionClaimPhase::Running,
                )],
            );
            let server = fixture.server(true);
            let response = server.send(
                "POST",
                "/api/distributed/claims/claim-missing/recover?workspace=ws_http_fixture",
                serde_json::json!({
                    "expected_phase": "running",
                    "status": "blocked",
                    "reason": "recover missing task",
                    "request_id": "recover-missing"
                }),
            );
            assert_eq!(response.status(), 404);
        },
    );
}
