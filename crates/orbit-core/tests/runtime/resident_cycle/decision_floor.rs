//! A resident's `orbit.decision.answer` classification reads the request's
//! gate from the trimmed `id`, and a caller-supplied `gate` never spoofs
//! it. A whitespace-padded `id` for a `resident_authority` request still
//! lands on the floor (`operator_only`); a spoofed `gate` on a request that
//! does not exist is ignored instead of held.

use orbit_core::app::task;
use orbit_types::task::{DecisionGate, DecisionRequestState};

use super::*;

/// Raise a `resident_authority` widening request on `mandate` from an
/// agent session and return its id.
fn authority_request(fx: &Fixture, mandate: &str) -> String {
    let workspace = fx.runtime.workspace_id().unwrap();
    let raised = call(
        &fx.runtime,
        "orbit.resident.grant",
        json!({
            "task_id": mandate,
            "add": ["merge"],
            "workspaces": [workspace],
            "quote": "you may land reviewed release pull requests",
            "orchestrator": "sol",
            "model": "codex",
        }),
        McpCapability::Agent,
    )
    .unwrap();
    assert_eq!(raised["outcome"], "requested");
    assert_eq!(raised["request"]["gate"], "resident_authority");
    raised["request"]["id"].as_str().unwrap().to_string()
}

fn answer_input(id: &str, workspace: &str) -> Value {
    json!({
        "id": id,
        "answer": "grant",
        "note": "floor check",
        "workspace": workspace,
        "model": "codex",
        "consensus": {
            "reason": "Verify the consensus floor for a decision answer",
            "undo": "Nothing ran: a held call never executes",
        },
    })
}

#[cfg(unix)]
#[test]
fn padded_authority_id_still_classifies_on_the_floor() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::decision_floor::padded_authority_id_still_classifies_on_the_floor",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Reconcile the totals");
    let mandate = fx.mandate(&watched);
    let request = authority_request(&fx, &mandate);
    fx.grant(&mandate, &["answer_triage"]);
    let run = fx.cycle_run(&mandate, "resident-cycle-decision-floor");
    fx.begin_cycle(&run, Utc::now());
    let workspace = fx.runtime.workspace_id().unwrap();

    fx.as_brokered_cycle(&mandate, &run, || {
        // A padded `id` with a spoofed `gate` still reads the request's own
        // gate: `resident_authority` is on the floor, so the call holds.
        let mut input = answer_input(&format!("  {request}  "), &workspace);
        input["gate"] = json!("block_triage");
        let error = fx
            .agent_call("orbit.decision.answer", input)
            .expect_err("a padded authority answer is held, never applied");
        assert!(error.contains("consensus_held"), "{error}");
        assert!(error.contains("operator_only"), "{error}");
        assert!(error.contains("floor"), "{error}");
        assert!(
            !error.contains("resident_answer_refused"),
            "the floor holds before the triage check runs: {error}"
        );
    });

    // The hold raises its own request on the mandate task, superseding the
    // authority request there; what matters is the held answer applied
    // nothing.
    let authority = task::get_decision_request(fx.runtime.run(), &request)
        .unwrap()
        .unwrap();
    assert_ne!(
        authority.state,
        DecisionRequestState::Answered,
        "the held answer applies nothing"
    );
    assert!(
        authority.resolution.is_none(),
        "the held answer records no resolution"
    );
    assert!(
        task::list_decision_requests(
            fx.runtime.run(),
            Some(DecisionGate::ConsensusCall),
            None,
            true
        )
        .unwrap()
        .iter()
        .any(|raised| raised
            .consensus_call
            .as_deref()
            .is_some_and(|held| { held.operation == "orbit.decision.answer" })),
        "the held call opened its consensus_call request"
    );
}

#[cfg(unix)]
#[test]
fn caller_supplied_gate_never_spoofs_classification() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::decision_floor::caller_supplied_gate_never_spoofs_classification",
    ) {
        return;
    }
    let mut fx = fixture();
    // Even a configured `block_triage` listing must not catch a call whose
    // request does not exist: the caller-supplied gate is ignored.
    let config = format!(
        "{CONFIG}\n[consensus.tools]\nleader_approval = [\"orbit.decision.answer gate=block_triage\"]\n"
    );
    std::fs::write(fx.repo.join(".orbit/config.toml"), config).unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();

    let watched = fx.task("Reconcile the totals");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["answer_triage"]);
    let run = fx.cycle_run(&mandate, "resident-cycle-decision-spoof");
    fx.begin_cycle(&run, Utc::now());
    let workspace = fx.runtime.workspace_id().unwrap();

    fx.as_brokered_cycle(&mandate, &run, || {
        let mut input = answer_input("dr-no-such-request", &workspace);
        input["gate"] = json!("block_triage");
        let error = fx
            .agent_call("orbit.decision.answer", input)
            .expect_err("an unknown request is refused, never held");
        assert!(
            !error.contains("consensus_held"),
            "a spoofed gate must not hold the call: {error}"
        );
        assert!(error.contains("no decision request"), "{error}");
    });

    assert!(
        task::list_decision_requests(
            fx.runtime.run(),
            Some(DecisionGate::ConsensusCall),
            None,
            true
        )
        .unwrap()
        .is_empty(),
        "a spoofed gate must not open a consensus_call request"
    );
}
