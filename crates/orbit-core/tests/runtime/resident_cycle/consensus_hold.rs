//! Slice 2 of resident consensus: holding listed resident calls as
//! `consensus_call` decision requests to the operator, requiring undo text,
//! running once per identical approved call on the action ledger, lapsing on
//! timeout/binding/mandate-end, refusing `in_doubt` retries without a new
//! request, and keeping rights refusals ahead of holds.

use orbit_common::OrbitError;
use orbit_types::task::{
    CONSENSUS_CALL_APPROVE, DECISION_ANSWERED_EVENT, DecisionGate, DecisionRequestState,
    DecisionResolution,
};
use orbit_types::workflow::{ConsensusCallState, ConsensusList};

use super::*;

fn extract_request_id(error: &str) -> String {
    let start = error
        .find("dr-")
        .unwrap_or_else(|| panic!("expected a `dr-...` request id in: {error}"));
    error[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
        .collect()
}

#[test]
fn consensus_call_holds_runs_once_lapses_and_marks_in_doubt() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::consensus_hold::consensus_call_holds_runs_once_lapses_and_marks_in_doubt",
    ) {
        return;
    }
    let mut fx = fixture();
    let config =
        format!("{CONFIG}\n[consensus.tools]\nleader_approval = [\"orbit.task.update\"]\n");
    std::fs::write(fx.repo.join(".orbit/config.toml"), config).unwrap();
    fx.runtime = OrbitRuntime::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();

    let watched = fx.add_task(TaskAddParams {
        title: "Held consensus subject".into(),
        status: Some(TaskStatus::Proposed),
        ..Default::default()
    });
    let mandate = fx.mandate(&watched);
    let run = fx.cycle_run(&mandate, "resident-consensus-hold-1");
    let _brief = fx.begin_cycle(&run, Utc::now());

    // 1. Rights come before consensus: a call the mandate's rights do not cover
    //    gets `resident_right_refused`, not a hold or missing-undo error.
    let no_right = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({"id": watched, "status": "backlog", "model": "codex"}),
            )
        })
        .unwrap_err();
    assert!(
        no_right.contains("resident_right_refused"),
        "expected rights refusal before hold: {no_right}"
    );
    assert!(
        task::list_decision_requests(&fx.runtime, Some(DecisionGate::ConsensusCall), None, true)
            .unwrap()
            .is_empty(),
        "rights refusal must not raise a consensus_call request"
    );

    // 2. Raising a held request without undo text (absent or blank) is refused.
    for missing in [
        json!({"id": watched, "comment": "first note", "model": "codex"}),
        json!({
            "id": watched,
            "comment": "first note",
            "model": "codex",
            "consensus": {"reason": "Need note", "undo": "   "}
        }),
    ] {
        let error = fx
            .as_cycle_agent(&run, || fx.agent_call("orbit.task.update", missing))
            .unwrap_err();
        assert!(
            error.contains("consensus_undo_required"),
            "missing undo must be refused: {error}"
        );
    }
    assert!(
        task::list_decision_requests(&fx.runtime, Some(DecisionGate::ConsensusCall), None, true)
            .unwrap()
            .is_empty(),
        "missing undo must write no decision request"
    );

    // 3. A listed call with reason, evidence and undo is refused `consensus_held`
    //    with a `consensus_call` request id, and the cycle goes on with other work.
    let held_err = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({
                    "id": watched,
                    "comment": "first note",
                    "model": "codex",
                    "consensus": {
                        "reason": "Record triage finding",
                        "evidence": [&watched, &run],
                        "undo": "Post a superseding correction comment"
                    }
                }),
            )
        })
        .unwrap_err();
    assert!(held_err.contains("consensus_held"), "{held_err}");
    let req1_id = extract_request_id(&held_err);

    // Other unheld work still succeeds in the same cycle.
    let workspace = fx.runtime.workspace_id().unwrap();
    let other_work = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.add",
                json!({
                    "workspace": workspace,
                    "title": "Follow-up while held",
                    "description": "Unrelated task filed while another call is held",
                    "complexity": "small",
                    "model": "codex"
                }),
            )
        })
        .unwrap();
    assert!(other_work.get("id").is_some(), "{other_work}");

    let req1 = task::get_decision_request(&fx.runtime, &req1_id)
        .unwrap()
        .expect("consensus_call request exists");
    assert_eq!(req1.gate, DecisionGate::ConsensusCall);
    assert_eq!(req1.state, DecisionRequestState::Open);
    let call1 = req1
        .consensus_call
        .as_deref()
        .expect("consensus_call payload");
    assert_eq!(call1.operation, "orbit.task.update");
    assert_eq!(
        call1.input,
        json!({"id": watched, "comment": "first note", "model": "codex"})
    );
    assert!(call1.input_digest.starts_with("sha256:v2:"));
    assert_eq!(call1.reason, "Record triage finding");
    assert_eq!(call1.evidence, vec![watched.clone(), run.clone()]);
    assert_eq!(call1.undo, "Post a superseding correction comment");
    assert_eq!(call1.bindings.authority_revision, 0);
    assert_eq!(call1.route.list, ConsensusList::LeaderApproval);
    assert!(call1.route.decided_by.contains("orbit.task.update"));
    assert!(call1.route.to_operator);
    assert_eq!(call1.state, ConsensusCallState::ToOperator);

    // 4. Request appears in operator's decision queue and `orbit attention`.
    let queue =
        task::list_decision_requests(&fx.runtime, Some(DecisionGate::ConsensusCall), None, false)
            .unwrap();
    assert!(queue.iter().any(|request| request.id == req1_id));

    let attention = fx.operator_call("orbit.attention", json!({}));
    assert!(
        attention["items"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| {
                item["kind"] == "decision_open"
                    && item["detail"]["gate"] == "consensus_call"
                    && item["refs"]["decision_id"] == req1_id
                    && item["refs"]["task_id"] == mandate
            }),
        "expected consensus_call in orbit attention: {attention}"
    );

    // Operator approves `req1_id`.
    let approved = task::answer_decision_request_as_human(
        &fx.runtime,
        &req1_id,
        CONSENSUS_CALL_APPROVE,
        Some("Approved for one run".into()),
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    assert_eq!(approved.state, DecisionRequestState::Answered);
    assert_eq!(
        approved.consensus_call.as_deref().unwrap().state,
        ConsensusCallState::Approved
    );

    // 5. Same operation with a DIFFERENT input is held again under a new request.
    let diff_err = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({
                    "id": watched,
                    "comment": "different note",
                    "model": "codex",
                    "consensus": {
                        "reason": "Second independent note",
                        "evidence": [&watched],
                        "undo": "Post a correction comment"
                    }
                }),
            )
        })
        .unwrap_err();
    assert!(diff_err.contains("consensus_held"), "{diff_err}");
    let req2_id = extract_request_id(&diff_err);
    assert_ne!(req2_id, req1_id);

    // 6. Repeating the identical approved call runs ONCE, then a second
    //    identical call returns the recorded result and runs nothing.
    let comments_before = task::get_task_comments(&fx.runtime, &watched)
        .unwrap()
        .len();
    let first_run = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({"id": watched, "comment": "first note", "model": "codex"}),
            )
        })
        .unwrap();
    let first_key = first_run["resident_action_key"]
        .as_str()
        .expect("ledger action key")
        .to_string();
    assert_eq!(
        task::get_task_comments(&fx.runtime, &watched)
            .unwrap()
            .len(),
        comments_before + 1
    );
    let executed = task::get_decision_request(&fx.runtime, &req1_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        executed.consensus_call.as_deref().unwrap().state,
        ConsensusCallState::Executed
    );
    assert_eq!(
        executed
            .consensus_call
            .as_deref()
            .unwrap()
            .action_key
            .as_deref(),
        Some(first_key.as_str())
    );

    let second_run = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({"id": watched, "comment": "first note", "model": "codex"}),
            )
        })
        .unwrap();
    assert_eq!(
        second_run["resident_action"], "already_done",
        "{second_run}"
    );
    assert_eq!(second_run["key"], first_key);
    assert_eq!(second_run["request_id"], req1_id);
    assert_eq!(
        task::get_task_comments(&fx.runtime, &watched)
            .unwrap()
            .len(),
        comments_before + 1,
        "second identical call must not run again"
    );

    // 7. Lapse after 6 hours unused.
    let timeout_err = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({
                    "id": watched,
                    "comment": "timeout note",
                    "model": "codex",
                    "consensus": {"reason": "test timeout", "undo": "none"}
                }),
            )
        })
        .unwrap_err();
    let req_timeout_id = extract_request_id(&timeout_err);
    let old_answered_at = Utc::now() - Duration::hours(7);
    let old_resolution = DecisionResolution {
        request_id: req_timeout_id.clone(),
        answer_id: CONSENSUS_CALL_APPROVE.into(),
        answered_by: "human:daniel".into(),
        provenance: Some("cli".into()),
        note: None,
        answered_at: old_answered_at,
        precedent: None,
        model: None,
        confirmation: None,
        apply: None,
    };
    fx.runtime
        .stores()
        .task_history()
        .update_task_history(
            &mandate,
            orbit_store::contract::TaskHistoryUpdateParams {
                actor: "human:daniel".into(),
                append_history: vec![
                    TaskHistoryEntry::new(old_answered_at, "human:daniel", DECISION_ANSWERED_EVENT)
                        .with_note(serde_json::to_string(&old_resolution).ok())
                        .with_operation_id(Some(req_timeout_id.clone())),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    let timeout_req = task::get_decision_request(&fx.runtime, &req_timeout_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        timeout_req.consensus_call.as_deref().unwrap().state,
        ConsensusCallState::Lapsed
    );
    let lapsed_timeout = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({"id": watched, "comment": "timeout note", "model": "codex"}),
            )
        })
        .unwrap_err();
    assert!(
        lapsed_timeout.contains("consensus_lapsed"),
        "approval unused > 6h must refuse as lapsed: {lapsed_timeout}"
    );

    // 8. Lapse when a binding changed (authority revision incremented).
    task::answer_decision_request_as_human(
        &fx.runtime,
        &req2_id,
        CONSENSUS_CALL_APPROVE,
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    fx.grant(&mandate, &["promote"]);
    let binding_req = task::get_decision_request(&fx.runtime, &req2_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        binding_req.consensus_call.as_deref().unwrap().state,
        ConsensusCallState::Lapsed
    );
    let lapsed_binding = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({"id": watched, "comment": "different note", "model": "codex"}),
            )
        })
        .unwrap_err();
    assert!(
        lapsed_binding.contains("consensus_lapsed"),
        "changed binding must refuse as lapsed: {lapsed_binding}"
    );

    // 9. A call that started under an approval and did not report leaves the
    //    request `in_doubt`, and a retry is refused without a new request.
    let doubt_err = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({
                    "id": watched,
                    "comment": "in doubt note",
                    "model": "codex",
                    "consensus": {"reason": "test in_doubt", "undo": "none"}
                }),
            )
        })
        .unwrap_err();
    let req_doubt_id = extract_request_id(&doubt_err);
    task::answer_decision_request_as_human(
        &fx.runtime,
        &req_doubt_id,
        CONSENSUS_CALL_APPROVE,
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let _close_fail = resident::with_resident_action_close_failure(
        || OrbitError::Store("simulated ledger close failure".into()),
        || {
            fx.as_cycle_agent(&run, || {
                fx.agent_call(
                    "orbit.task.update",
                    json!({"id": watched, "comment": "in doubt note", "model": "codex"}),
                )
            })
        },
    )
    .unwrap_err();
    let doubt_req = task::get_decision_request(&fx.runtime, &req_doubt_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        doubt_req.consensus_call.as_deref().unwrap().state,
        ConsensusCallState::InDoubt
    );
    let count_before_retry =
        task::list_decision_requests(&fx.runtime, Some(DecisionGate::ConsensusCall), None, true)
            .unwrap()
            .len();
    let retry_err = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({
                    "id": watched,
                    "comment": "in doubt note",
                    "model": "codex",
                    "consensus": {"reason": "retry", "undo": "none", "re_request": true}
                }),
            )
        })
        .unwrap_err();
    assert!(
        retry_err.contains("consensus_in_doubt"),
        "in_doubt retry must be refused: {retry_err}"
    );
    assert_eq!(
        task::list_decision_requests(&fx.runtime, Some(DecisionGate::ConsensusCall), None, true)
            .unwrap()
            .len(),
        count_before_retry,
        "in_doubt retry must not open a new request"
    );

    // 10. Lapse when the requesting mandate ends.
    let end_err = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({
                    "id": watched,
                    "comment": "mandate end note",
                    "model": "codex",
                    "consensus": {"reason": "test mandate end", "undo": "none"}
                }),
            )
        })
        .unwrap_err();
    let req_end_id = extract_request_id(&end_err);
    task::answer_decision_request_as_human(
        &fx.runtime,
        &req_end_id,
        CONSENSUS_CALL_APPROVE,
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    fx.operator_call(
        "orbit.resident.control",
        json!({"task_id": mandate, "action": "stop", "reason": "Mandate finished"}),
    );
    let ended_req = task::get_decision_request(&fx.runtime, &req_end_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        ended_req.consensus_call.as_deref().unwrap().state,
        ConsensusCallState::Lapsed
    );
    let lapsed_end = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({"id": watched, "comment": "mandate end note", "model": "codex"}),
            )
        })
        .unwrap_err();
    assert!(
        lapsed_end.contains("consensus_lapsed"),
        "ended mandate must refuse as lapsed: {lapsed_end}"
    );
}
