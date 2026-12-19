//! A resident's `orbit.decision.answer` reaches only a qualifying
//! final-recovery triage answer: an answer to a `resident_authority`
//! request, padded `id` or spoofed `gate` included, is refused and applies
//! nothing, and no answer raises a request of its own.

use orbit_core::app::task;
use orbit_types::task::DecisionRequestState;

use super::*;

/// Raise a `resident_authority` widening request on `mandate` from an
/// agent session and return its id.
fn authority_request(fx: &Fixture, mandate: &str) -> String {
    let workspace = fx.runtime.base().workspace_id().unwrap();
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
    })
}

#[cfg(unix)]
#[test]
fn a_resident_answer_to_an_authority_request_is_refused_and_applies_nothing() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::decision_floor::a_resident_answer_to_an_authority_request_is_refused_and_applies_nothing",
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
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let before = task::list_decision_requests(&fx.runtime, None, None, true)
        .unwrap()
        .len();

    fx.as_brokered_cycle(&mandate, &run, || {
        let mut input = answer_input(&format!("  {request}  "), &workspace);
        input["gate"] = json!("block_triage");
        let error = fx
            .agent_call("orbit.decision.answer", input)
            .expect_err("a resident never answers an authority request");
        assert!(!error.contains("consensus"), "{error}");
        let unknown = fx
            .agent_call(
                "orbit.decision.answer",
                answer_input("dr-no-such-request", &workspace),
            )
            .expect_err("an unknown request is refused");
        assert!(unknown.contains("no decision request"), "{unknown}");
    });

    let authority = task::get_decision_request(&fx.runtime, &request)
        .unwrap()
        .unwrap();
    assert_ne!(authority.state, DecisionRequestState::Answered);
    assert!(authority.resolution.is_none());
    assert_eq!(
        task::list_decision_requests(&fx.runtime, None, None, true)
            .unwrap()
            .len(),
        before,
        "a refused answer raises no request of its own"
    );
}
