//! Workspace routing at the native CLI, registry, federated MCP and dashboard boundaries.

use orbit_core::app::review::landing_start_requests;
use orbit_core::test_support::fixture_store::contract::ExecutionClaimPhase;
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::{
    AcceptedHandoff, HandoffAuthorization, HandoffAuthorizationSource, HandoffCandidate,
    HandoffDelivery, HandoffReview, HandoffRevocation, LandingStartRequest, LandingStartState,
    TaskHandoff,
};

use super::{
    Dashboard, FEDERATED_OPERATOR, OPERATOR, OPERATOR_AGENT, Routed, Run, StdioClient, TaskStatus,
    Value, argv, coordination_row_count, history_len, json, seed_live_claim, task,
};

const CLAIM: &str = "claim-accepted";

const HANDOFF: &str = "accepted-handoff";

const AUTHORIZATION: &str = "fixture-approval";

const CANDIDATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const BASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

const REASON: &str = "withdraw this landing";

#[derive(Debug, PartialEq, Eq)]
struct HandoffState {
    landing: LandingStartState,
    history: usize,
    rows: i64,
}

impl HandoffState {
    fn read(runtime: &Run, task_id: &str) -> Self {
        let task = task::get_task(runtime.stored(), task_id).expect("task");
        assert_eq!(task.status, TaskStatus::Review);
        let starts = landing_start_requests(runtime.stored()).expect("landing starts");
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].handoff_id, HANDOFF);
        Self {
            landing: starts[0].state,
            history: history_len(runtime, task_id),
            rows: coordination_row_count(runtime),
        }
    }

    fn after_revocation(&self) -> Self {
        assert_eq!(self.landing, LandingStartState::Pending);
        Self {
            landing: LandingStartState::Revoked,
            history: self.history + 1,
            // One revocation record and one receipt from the same mutation.
            rows: self.rows + 2,
        }
    }
}

fn seed_approved_handoff(runtime: &Run, task_id: &str) {
    seed_live_claim(runtime, task_id, CLAIM, ExecutionClaimPhase::HandedOff);
    let workspace = runtime.base().workspace_id().expect("workspace ID");
    let claim = task::resolve_execution_claims(runtime.stored())
        .expect("resolve fixture claim")
        .pop()
        .expect("fixture claim")
        .claim;
    let now = chrono::Utc::now();
    let candidate = HandoffCandidate {
        repository: "owner/repo".into(),
        source_branch: "fixture-candidate".into(),
        base_branch: "main".into(),
        landing_branch: "main".into(),
        candidate: SourceRevision {
            commit: CANDIDATE.into(),
            tree: "cccccccccccccccccccccccccccccccccccccccc".into(),
        },
        base: SourceRevision {
            commit: BASE.into(),
            tree: "dddddddddddddddddddddddddddddddddddddddd".into(),
        },
        delivery: HandoffDelivery::PullRequest { number: 42 },
    };
    let accepted = AcceptedHandoff {
        handoff_id: HANDOFF.into(),
        handoff: TaskHandoff {
            schema_version: 1,
            workspace_id: workspace.clone(),
            task_id: task_id.into(),
            claim_id: CLAIM.into(),
            machine_id: claim.executed_on.machine_id,
            run_id: claim.run_context.run_id,
            candidate: candidate.clone(),
            review: HandoffReview::not_required(),
            execution_summary: "Fixture delivery".into(),
            validation: vec![],
            footprint_widening: vec![],
            owed_criteria: vec![],
            unmet_criteria: None,
            regression_from: vec![],
            visual: None,
        },
        required_commands: vec![],
        accepted_at: now,
    };
    let approval = HandoffAuthorization {
        authorization_id: AUTHORIZATION.into(),
        handoff_id: HANDOFF.into(),
        workspace_id: workspace.clone(),
        task_id: task_id.into(),
        claim_id: CLAIM.into(),
        candidate,
        approver: "fixture".into(),
        created_at: now,
        source: HandoffAuthorizationSource::Operator,
    };
    let start = LandingStartRequest {
        handoff_id: HANDOFF.into(),
        authorization_id: AUTHORIZATION.into(),
        state: LandingStartState::Pending,
        created_at: now,
    };
    let store = runtime.stored().sqlite_store().expect("SQLite store");
    let connection = store.connection();
    let connection = connection.lock().expect("SQLite connection");
    for (kind, id, payload) in [
        ("distributed-handoff-v1", CLAIM, json!(accepted)),
        (
            "distributed-handoff-authorization-v1",
            HANDOFF,
            json!(approval),
        ),
        ("distributed-landing-start-v1", HANDOFF, json!(start)),
    ] {
        connection
            .execute(
                "INSERT INTO task_coordination_rows \
                 (workspace_id, kind, row_id, payload_json, journal_id, created_at) \
                 VALUES (?1, ?2, ?3, ?4, 'fixture', ?5)",
                (&workspace, kind, id, payload.to_string(), now.to_rfc3339()),
            )
            .expect("seed approved handoff row");
    }
}

fn assert_revocation_actor(runtime: &Run, actor: &str) {
    let store = runtime.stored().sqlite_store().expect("SQLite store");
    let connection = store.connection();
    let connection = connection.lock().expect("SQLite connection");
    let raw: String = connection
        .query_row(
            "SELECT payload_json FROM task_coordination_rows \
             WHERE kind = 'distributed-handoff-revocation-v1' AND row_id = ?1",
            [HANDOFF],
            |row| row.get(0),
        )
        .expect("revocation row");
    let row: HandoffRevocation = serde_json::from_str(&raw).expect("revocation record");
    assert_eq!(row.actor, actor);
    assert_eq!(row.reason, REASON);
    assert_eq!(row.authorization_id, AUTHORIZATION);
}

fn native_args(selection: &str, candidate: &str) -> Vec<String> {
    let mut args = argv(&format!(
        "task revoke-handoff {HANDOFF} {selection} --candidate {candidate} --base {BASE} \
         --request revoke-1 --json --reason"
    ));
    args.push(REASON.to_owned());
    args
}

fn tool_input(selector: &str, candidate: &str) -> Value {
    json!({
        "workspace": selector,
        "handoff_id": HANDOFF,
        "expected_candidate_commit": candidate,
        "expected_base_commit": BASE,
        "reason": REASON,
        "request_key": "revoke-1",
    })
}

fn result() -> Value {
    json!({
        "handoff_id": HANDOFF,
        "claim_id": CLAIM,
        "phase": "handed_off",
        "task_status": "review",
    })
}

#[test]
fn routed_revocation_replays_on_the_owner() {
    if crate::isolated_test::run_in_child(
        "host_routing::handoff_revocation::routed_revocation_replays_on_the_owner",
    ) {
        return;
    }

    for route in [
        "host flag",
        "qualified selector",
        "tool CLI",
        "federated MCP",
    ] {
        let routed = Routed::new();
        let selector = routed.bravo_selector();
        let local = &routed.local_runtime;
        let owner = &routed.remote_runtime;
        let local_id = &routed.local_task;
        let owner_id = &routed.remote_task;
        seed_approved_handoff(owner, owner_id);
        // The same handoff ID is also actionable locally, so a fall-through
        // to the caller's checkout would be a real mutation.
        seed_approved_handoff(local, local_id);
        let before = HandoffState::read(owner, owner_id);
        let local_before = HandoffState::read(local, local_id);
        let invoke = |candidate, stale| {
            if route == "federated MCP" {
                let mut mcp = StdioClient::spawn(&routed.fleet, FEDERATED_OPERATOR);
                let mut input = tool_input(&selector, candidate);
                input["action"] = json!("revoke_handoff");
                return if stale {
                    mcp.call_err("orbit_task_recover", input)
                } else {
                    mcp.call_ok("orbit_task_recover", input)
                };
            }
            let args = match route {
                "host flag" => native_args("--host bravo --workspace bravo-ws", candidate),
                "qualified selector" => native_args(&format!("--workspace {selector}"), candidate),
                "tool CLI" => {
                    let mut args = argv("tool run orbit.task.revoke_handoff --json --input");
                    args.push(tool_input(&selector, candidate).to_string());
                    args
                }
                _ => unreachable!(),
            };
            if stale {
                let (code, message) = routed.refused_with(&args, OPERATOR);
                json!({"code": code, "message": message})
            } else {
                routed.json_with(&args, OPERATOR)
            }
        };

        let stale = invoke(BASE, true);
        assert_eq!(stale["code"], "invalid_input", "{route}: {stale}");
        let message = stale["message"].as_str().expect("stale refusal message");
        assert!(
            message.contains("stale_claim") && message.contains(CANDIDATE),
            "{route}: {stale}"
        );
        assert_eq!(HandoffState::read(owner, owner_id), before, "{route}");

        if route == "host flag" {
            assert_selection_refusals(&routed, &selector);
            assert_eq!(HandoffState::read(owner, owner_id), before);
        }

        let mut expected = result();
        expected["redactions_applied"] = json!(false);
        expected["redactions"] = json!([]);
        let first = invoke(CANDIDATE, false);
        assert_eq!(first, expected, "{route}");
        let after = before.after_revocation();
        assert_eq!(HandoffState::read(owner, owner_id), after, "{route}");
        assert_revocation_actor(owner, &routed.fleet.local.machine_id);
        assert_eq!(invoke(CANDIDATE, false), first, "{route}: replay");
        assert_eq!(
            HandoffState::read(owner, owner_id),
            after,
            "{route}: replay"
        );
        assert_eq!(HandoffState::read(local, local_id), local_before, "{route}");

        if route == "host flag" {
            check_dashboard(&routed, &local_before);
        } else if route == "qualified selector" {
            let workspace = local.base().workspace_id().expect("local workspace ID");
            let selection = format!("--workspace {}/{workspace}", routed.fleet.local.machine_id);
            routed.take_remote_argv();
            assert_eq!(
                routed.json_with(&native_args(&selection, CANDIDATE), OPERATOR),
                expected
            );
            routed.assert_nothing_dialed("local workspace selection");
            assert_eq!(
                HandoffState::read(local, local_id),
                local_before.after_revocation()
            );
            assert_eq!(HandoffState::read(owner, owner_id), after);
        }
    }
}

fn assert_selection_refusals(routed: &Routed, selector: &str) {
    routed.take_remote_argv();
    for (selection, expected_code) in [
        ("--host bravo", "invalid_input"),
        ("--host nowhere --workspace bravo-ws", "unknown_host"),
        (
            "--workspace hm_unknown000001/ws_unknown000001",
            "unknown_selector",
        ),
    ] {
        let (code, message) = routed.refused_with(&native_args(selection, CANDIDATE), OPERATOR);
        assert_eq!(code, expected_code, "{selection}: {message}");
        routed.assert_nothing_dialed(selection);
    }
    let (code, message) = routed.refused_with(
        &native_args("--host bravo --workspace no-such-ws", CANDIDATE),
        OPERATOR,
    );
    assert_eq!(code, "stale_route", "{message}");

    for env in [&[][..], OPERATOR_AGENT] {
        routed.take_remote_argv();
        let (code, message) = routed.refused_with(
            &native_args(&format!("--workspace {selector}"), CANDIDATE),
            env,
        );
        assert!(
            matches!(code.as_str(), "capability_denied" | "capability_refused"),
            "{code}: {message}"
        );
        let dialed = routed.take_remote_argv();
        assert!(
            !dialed.is_empty() && dialed.iter().all(|line| !line.contains("--operator")),
            "{dialed:?}"
        );
    }
}

fn check_dashboard(routed: &Routed, before: &HandoffState) {
    let runtime = &routed.local_runtime;
    let id = &routed.local_task;
    let workspace = runtime.base().workspace_id().expect("local workspace ID");
    let dashboard = Dashboard::start(&routed.fleet, true);
    let uri = format!("/api/distributed/handoffs/{HANDOFF}/revoke?workspace={workspace}");
    let send = |candidate| {
        dashboard.send(
            "POST",
            &uri,
            Some(json!({
                "expected_candidate_commit": candidate,
                "expected_base_commit": BASE,
                "reason": REASON,
                "request_id": "revoke-1",
            })),
        )
    };
    let (status, stale) = send(BASE);
    assert_eq!(status, 409, "{stale}");
    assert_eq!(stale["code"], "stale_claim", "{stale}");
    assert_eq!(&HandoffState::read(runtime, id), before);

    let first = send(CANDIDATE);
    assert_eq!(first, (200, json!({"ok": true, "result": result()})));
    let after = before.after_revocation();
    assert_eq!(HandoffState::read(runtime, id), after);
    assert_eq!(send(CANDIDATE), first);
    assert_eq!(HandoffState::read(runtime, id), after);
}
