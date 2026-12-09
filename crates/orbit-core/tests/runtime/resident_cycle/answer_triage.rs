//! A resident's `answer_triage` right answers a final-recovery triage request
//! through the brokered `orbit.decision.answer`, but only one whose every
//! answer is low risk and reversible, with no human action, and only with its
//! recommended answer. The record names the resident; every other request
//! stays the operator's.

use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryRequest};
use orbit_types::task::DecisionRequestState;

use super::*;

/// A final-recovery `decide` card: requeue (recommended), re-pilot or reword.
fn decide() -> Value {
    json!({
        "decision": "decide",
        "summary": "Criterion 2 counts every task; the dashboard counts active ones.",
        "options": [
            {
                "summary": "Count only active tasks",
                "consequence": "The criterion matches the dashboard; back to backlog.",
                "rewrite": {"acceptance_criteria": ["The total counts active tasks only."]},
                "action": {"kind": "requeue"}
            },
            {
                "summary": "Count every task",
                "consequence": "The dashboard total changes, so the task is re-piloted first.",
                "rewrite": {"acceptance_criteria": ["The total counts every task."]},
                "action": {"kind": "re_pilot"}
            }
        ],
        "recommended": 1
    })
}

/// Start `title` and let final recovery block it on `decision`; return the
/// task and its open request.
fn blocked_on(fx: &Fixture, title: &str, decision: Value) -> (String, String) {
    let task = fx.task(title);
    fx.update_task(
        &task,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            plan: Some("Reconcile the totals.".into()),
            ..Default::default()
        },
    );
    let observed = task::final_recovery_revision(
        fx.runtime.stored(),
        &task::get_task(fx.runtime.stored(), &task).unwrap(),
    )
    .unwrap();
    task::apply_final_recovery(
        &fx.runtime,
        &FinalRecoveryRequest {
            task_id: task.clone(),
            run_id: format!("jrun-triage-{task}"),
            observed,
            repo_root: fx.repo.clone(),
            base_ref: "main".to_string(),
            completion: FinalRecoveryCompletion::Review,
            requeue_bound: Default::default(),
        },
        Some(&decision),
    )
    .unwrap();
    assert_eq!(
        task::get_task(fx.runtime.stored(), &task).unwrap().status,
        TaskStatus::Blocked
    );
    let request = task::list_decision_requests(&fx.runtime, None, Some(&task), false)
        .unwrap()
        .pop()
        .expect("final recovery opened a decision request");
    (task, request.id)
}

fn answer(fx: &Fixture, request: &str, answer: &str, workspace: &str) -> Result<Value, String> {
    fx.agent_call(
        "orbit.decision.answer",
        json!({"id": request, "answer": answer, "note": "the dashboard is the source",
               "workspace": workspace, "model": "codex"}),
    )
}

fn state(fx: &Fixture, request: &str) -> DecisionRequestState {
    task::get_decision_request(&fx.runtime, request)
        .unwrap()
        .unwrap()
        .state
}

#[cfg(unix)]
#[test]
fn a_resident_answers_a_reversible_final_recovery_request_with_its_recommendation() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::answer_triage::a_resident_answers_a_reversible_final_recovery_request_with_its_recommendation",
    ) {
        return;
    }
    let fx = fixture();
    let workspace = fx.runtime.workspace_id().unwrap();
    let (task, request) = blocked_on(&fx, "Reconcile the totals", decide());
    // An escalation asking for a human action, and a card offering a reject.
    let (escalated, needs_human) = blocked_on(
        &fx,
        "Escalated",
        json!({"decision": "escalate", "diagnosis": "the host rebooted mid-run",
               "human_action": "requeue once the host is back"}),
    );
    let mut rejecting = decide();
    rejecting["options"][1] = json!({
        "summary": "Drop the task",
        "consequence": "The task is rejected.",
        "action": {"kind": "reject"}
    });
    let (rejectable, irreversible) = blocked_on(&fx, "Rejectable", rejecting);
    let mandate = fx.mandate(&task);
    fx.grant(&mandate, &["answer_triage"]);
    let run = fx.cycle_run(&mandate, "resident-cycle-answer-triage");
    fx.begin_cycle(&run, Utc::now());

    fx.as_brokered_cycle(&mandate, &run, || {
        // Only the recommended answer.
        let error = answer(&fx, &request, "2", &workspace).expect_err("not recommended");
        assert!(
            error.contains("resident_answer_refused") && error.contains("recommended"),
            "{error}"
        );
        assert_eq!(state(&fx, &request), DecisionRequestState::Open);

        // A human action or an irreversible answer stays the operator's.
        for (held, id, why) in [
            (&escalated, &needs_human, "human action"),
            (&rejectable, &irreversible, "not low risk"),
        ] {
            let recommended = task::get_decision_request(&fx.runtime, id)
                .unwrap()
                .unwrap()
                .recommended
                .unwrap_or_else(|| "1".into());
            let error = answer(&fx, id, &recommended, &workspace).expect_err(why);
            assert!(
                error.contains("resident_answer_refused") && error.contains(why),
                "{why}: {error}"
            );
            assert_eq!(state(&fx, id), DecisionRequestState::Open, "{why}");
            assert_eq!(
                task::get_task(fx.runtime.stored(), held).unwrap().status,
                TaskStatus::Blocked,
                "{why}"
            );
        }

        let answered = answer(&fx, &request, "1", &workspace).expect("answer_triage answers");
        assert!(
            answered["resident_action_key"]
                .as_str()
                .is_some_and(|key| key.starts_with(&format!("resident:{mandate}:"))),
            "the answer is on the cycle's ledger: {answered}"
        );
    });

    let resolved = task::get_decision_request(&fx.runtime, &request)
        .unwrap()
        .unwrap();
    assert_eq!(resolved.state, DecisionRequestState::Answered);
    let resolution = resolved.resolution.expect("the answer is recorded");
    assert_eq!(resolution.answer_id, "1");
    assert_eq!(
        resolution.answered_by, "codex",
        "the run's identity answers"
    );
    assert!(
        resolution
            .provenance
            .as_deref()
            .is_some_and(|via| via.starts_with(&format!("resident resident:{mandate}:"))),
        "the record names the resident: {:?}",
        resolution.provenance
    );
    assert!(resolution.is_automation_answer(), "never read as a human's");
    let after = task::get_task(fx.runtime.stored(), &task).unwrap();
    assert_eq!(after.status, TaskStatus::Backlog);
    assert_eq!(
        after.acceptance_criteria,
        ["The total counts active tasks only."]
    );
}

#[cfg(unix)]
#[test]
fn answering_needs_a_live_cycle_holding_answer_triage() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::answer_triage::answering_needs_a_live_cycle_holding_answer_triage",
    ) {
        return;
    }
    let fx = fixture();
    let workspace = fx.runtime.workspace_id().unwrap();
    let (task, request) = blocked_on(&fx, "Reconcile the totals", decide());

    let dispatcher = fx.mandate(&task);
    fx.grant(&dispatcher, &["dispatch", "recover"]);
    let run = fx.cycle_run(&dispatcher, "resident-cycle-no-answer");
    fx.begin_cycle(&run, Utc::now());
    fx.as_brokered_cycle(&dispatcher, &run, || {
        let error = answer(&fx, &request, "1", &workspace).expect_err("no answer_triage");
        assert!(
            error.contains("resident_right_refused") && error.contains("answer_triage"),
            "{error}"
        );
    });

    // Any other agent stays refused at the tool entry.
    let error = answer(&fx, &request, "1", &workspace).expect_err("not a cycle");
    assert!(error.contains("inactive"), "{error}");
    assert_eq!(state(&fx, &request), DecisionRequestState::Open);
    assert_eq!(
        task::get_task(fx.runtime.stored(), &task).unwrap().status,
        TaskStatus::Blocked
    );
}
