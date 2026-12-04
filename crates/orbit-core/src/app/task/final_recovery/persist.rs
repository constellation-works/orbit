//! Writes a planned final-recovery decision to its task under the task write
//! lock, and raises the decision request a blocked task's human answers.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{
    DecisionAction, DecisionBinding, DecisionGate, DecisionRequest, FINAL_RECOVERY_DECIDED_EVENT,
    Task, TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::{
    FaultAttribution, FinalRecoveryDecision, TRANSIENT_INFRA_BLOCKED_EVENT,
};

use super::plan::{Plan, RaisedDecision};
use super::request::{FinalRecoveryOutcome, FinalRecoveryRequest};
use crate::OrbitRuntime;
use crate::app::task;
use crate::app::task::TaskRecordUpdateParams as StoreTaskUpdateParams;
use crate::app::task::requeue::{
    guard_uncommitted_requeue, handoff_receipt, held_candidate_requeue, kept_claim_requeue,
    run_published_through_pipeline,
};
use crate::app::task::{SYSTEM_ACTOR_LABEL, TaskPublicationPort, TaskRecords};

pub(super) fn write_plan(
    rt: &OrbitRuntime,
    task: &Task,
    request: &FinalRecoveryRequest,
    decision: &FinalRecoveryDecision,
    fault: &FaultAttribution,
    plan: &Plan,
) -> Result<(), OrbitError> {
    let comment = TaskComment {
        at: Utc::now(),
        by: SYSTEM_ACTOR_LABEL.to_string(),
        message: plan.comment.clone(),
        operation_id: None,
    };
    // An escalation that raises a decision request writes its comment
    // with the request, which names the request's id; the store stamps
    // that id's block episode, so it is known only after this write.
    let raised = plan
        .raise
        .as_ref()
        .filter(|_| plan.status == TaskStatus::Blocked);
    // The comment is the human-readable record; the typed decision is
    // what a replay and the blocked-task backstop read back.
    let decided = plan.outcome.applied().map(|outcome| TaskHistoryEntry {
        at: comment.at,
        by: SYSTEM_ACTOR_LABEL.to_string(),
        event: FINAL_RECOVERY_DECIDED_EVENT.to_string(),
        note: plan.comment.lines().next().map(str::to_string),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: Some(TaskDecision::FinalRecovery {
            run_id: request.run_id.clone(),
            decision: decision.kind().to_string(),
            outcome,
            fault: fault.fault,
            fault_evidence: fault.fault_evidence.clone(),
            fault_judged_by: fault.judged_by.clone(),
        }),
        surface: None,
        caller: None,
    });
    let published = if matches!(plan.outcome, FinalRecoveryOutcome::Requeued) && !plan.readmitted {
        crate::app::port::TaskJob(rt).published_owner_preservation(task, &request.run_id)?
    } else {
        None
    };
    let infra = plan
        .infra
        .as_ref()
        .map(|infra| {
            serde_json::to_string(infra).map(|note| TaskHistoryEntry {
                at: comment.at,
                by: SYSTEM_ACTOR_LABEL.to_string(),
                event: TRANSIENT_INFRA_BLOCKED_EVENT.to_string(),
                note: Some(note),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: None,
                surface: None,
                caller: None,
            })
        })
        .transpose()
        .map_err(|error| OrbitError::Execution(format!("encode infra block: {error}")))?;
    let transition = plan.status != task.status;
    // A requeue is a new retry decision even if the task is already in
    // backlog. Its event must guard cleanup and count toward the bound.
    let record_status =
        !plan.readmitted && (transition || matches!(plan.outcome, FinalRecoveryOutcome::Requeued));
    let append_comments = if raised.is_some() {
        Vec::new()
    } else {
        vec![comment.clone()]
    };
    rt.stores().task_records().update(
        &task.id,
        StoreTaskUpdateParams {
            actor: SYSTEM_ACTOR_LABEL.to_string(),
            execution_summary: plan.execution_summary.clone(),
            status: transition.then_some(plan.status),
            status_event: record_status.then(|| plan.event.to_string()),
            status_note: record_status.then(|| plan.note.clone()),
            status_decision: record_status.then(|| TaskDecision::RunTransition {
                run_id: request.run_id.clone(),
            }),
            append_history: decided
                .clone()
                .into_iter()
                .chain(published.clone())
                .chain(infra.clone())
                .chain(plan.history.clone())
                .collect(),
            append_comments,
            expected_status: (!plan.readmitted).then(|| vec![task.status]),
            ..Default::default()
        },
    )?;
    if let Some(raise) = raised {
        raise_final_recovery_decision(rt, &task.id, raise, comment)?;
    }
    Ok(())
}

/// Open the decision request a blocked task's human answers, bound to
/// the block episode this decision just recorded (or the current one,
/// when the task was already blocked). Raised unconditionally: the
/// request is how final recovery asks, whatever the digest channel
/// setting says. `comment` is the run's `final_recovery` comment, which
/// is written here, ending with the raised request's id. The caller
/// holds the task write lock.
fn raise_final_recovery_decision(
    rt: &OrbitRuntime,
    task_id: &str,
    raise: &RaisedDecision,
    mut comment: TaskComment,
) -> Result<(), OrbitError> {
    let history = task::get_task_history(rt, task_id)?;
    let Some(blocked) = history
        .iter()
        .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
    else {
        // No block episode to bind a request to: record the comment alone.
        comment.message = raise.comment_head.clone();
        rt.stores().task_records().update(
            task_id,
            StoreTaskUpdateParams {
                actor: SYSTEM_ACTOR_LABEL.to_string(),
                append_comments: vec![comment],
                ..Default::default()
            },
        )?;
        return Ok(());
    };
    let now = Utc::now().max(blocked.at);
    let mut answers = raise.answers.clone();
    let task = task::get_task(rt, task_id)?;
    if handoff_receipt(rt, &task)?.is_none()
        && !run_published_through_pipeline(rt, &task)?
        && held_candidate_requeue(rt, &task)?.is_none()
        && kept_claim_requeue(rt, &task).is_ok_and(|kept| kept.is_none())
        && let Err(error) = guard_uncommitted_requeue(rt, &task)
    {
        for answer in &mut answers {
            if answer.option.as_ref().is_some_and(|option| {
                !matches!(
                    option.action,
                    Some(DecisionAction::Reject | DecisionAction::Land | DecisionAction::Archive)
                )
            }) {
                answer.consequence = format!(
                    "This answer's backlog return is refused while the retained worktree needs attention. {error}"
                );
            }
        }
    }
    let mut request = DecisionRequest::new(
        task_id.to_string(),
        DecisionGate::BlockTriage,
        answers,
        DecisionBinding::BlockEpisode {
            episode: blocked
                .at
                .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        },
        "final_recovery".to_string(),
        now,
    )
    .with_summary(raise.summary.clone(), raise.recommended.clone())
    .with_category(&rt.workspace_id()?);
    if let Some(action) = &raise.human_action {
        request = request.with_human_action(action.clone());
    }
    let entry = request.history_entry(SYSTEM_ACTOR_LABEL);
    comment.message = format!("{}\ndecision: {}", raise.comment_head, request.id);
    rt.stores().task_records().update(
        task_id,
        StoreTaskUpdateParams {
            actor: SYSTEM_ACTOR_LABEL.to_string(),
            append_history: vec![entry.clone()],
            append_comments: vec![comment],
            expected_status: Some(vec![TaskStatus::Blocked]),
            ..Default::default()
        },
    )?;
    Ok(())
}
