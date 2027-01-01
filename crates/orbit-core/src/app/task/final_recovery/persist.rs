//! Commits a planned final-recovery decision and its human decision request
//! under the task write lock.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{
    DecisionAction, DecisionBinding, DecisionGate, DecisionRequest, DecisionRiskTier,
    FINAL_RECOVERY_DECIDED_EVENT, RecordedFinalRecovery, Task, TaskComment, TaskDecision,
    TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::{
    FaultAttribution, FinalRecoveryAct, FinalRecoveryDecision, TRANSIENT_INFRA_BLOCKED_EVENT,
};

use super::plan::{Plan, RaisedDecision};
use super::request::{FinalRecoveryOutcome, FinalRecoveryRequest};
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::TaskRecordUpdateParams as StoreTaskUpdateParams;
use crate::app::task::requeue::{
    guard_uncommitted_requeue, handoff_receipt, held_candidate_requeue, kept_claim_requeue,
    refused_pr_candidate_requeue, run_published_through_pipeline,
};
use crate::app::task::{SYSTEM_ACTOR_LABEL, TaskPublicationPort, TaskRecords};
use crate::runtime::Run;

pub(super) fn write_plan(
    rt: &Run,
    task: &Task,
    request: &FinalRecoveryRequest,
    decision: &FinalRecoveryDecision,
    fault: &FaultAttribution,
    plan: &Plan,
) -> Result<(), OrbitError> {
    let mut comment = TaskComment {
        actor: None,
        at: Utc::now(),
        by: SYSTEM_ACTOR_LABEL.to_string(),
        message: plan.comment.clone(),
        operation_id: None,
    };
    // The comment is the human-readable record; the typed decision is
    // what a replay and the blocked-task backstop read back.
    let decided = plan.outcome.applied().map(|mut outcome| {
        if let RecordedFinalRecovery::Escalated { escalation, .. } = &mut outcome {
            *escalation = plan
                .raise
                .as_ref()
                .map(|raise| Box::new(raise.record.clone()));
        }
        TaskHistoryEntry::new(comment.at, SYSTEM_ACTOR_LABEL, FINAL_RECOVERY_DECIDED_EVENT)
            .with_note(plan.comment.lines().next().map(str::to_string))
            .with_decision(Some(TaskDecision::FinalRecovery {
                run_id: request.run_id.clone(),
                decision: decision.kind().to_string(),
                outcome,
                fault: fault.fault,
                fault_evidence: fault.fault_evidence.clone(),
                fault_judged_by: fault.judged_by.clone(),
            }))
    });
    let published = if matches!(plan.outcome, FinalRecoveryOutcome::Requeued) && !plan.readmitted {
        TaskJob(rt).published_owner_preservation(task, &request.run_id)?
    } else {
        None
    };
    let infra = plan
        .infra
        .as_ref()
        .map(|infra| {
            serde_json::to_string(infra).map(|note| {
                TaskHistoryEntry::new(
                    comment.at,
                    SYSTEM_ACTOR_LABEL,
                    TRANSIENT_INFRA_BLOCKED_EVENT,
                )
                .with_note(Some(note))
                .with_decision(Some(TaskDecision::TransientInfraBlock(infra.clone())))
            })
        })
        .transpose()
        .map_err(|error| OrbitError::Execution(format!("encode infra block: {error}")))?;
    let transition = plan.status != task.status;
    // A requeue is a new retry decision even if the task is already in
    // backlog. Its event must guard cleanup and count toward the bound.
    let record_status =
        !plan.readmitted && (transition || matches!(plan.outcome, FinalRecoveryOutcome::Requeued));
    let mut history: Vec<_> = decided
        .into_iter()
        .chain(published)
        .chain(infra)
        .chain(plan.history.iter().cloned())
        .collect();
    let decision_request = if let Some(raise) = plan.raise.as_ref()
        && let Some(raise) = &raise.request
        && plan.status == TaskStatus::Blocked
    {
        // Bind to the new transition's timestamp or to the existing episode.
        // Do all fallible request preparation before publishing the outcome.
        let blocked_at = if transition {
            Some(comment.at)
        } else {
            task::get_task_history(rt.stored(), &task.id)?
                .into_iter()
                .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
                .map(|entry| entry.at)
        };
        blocked_at
            .map(|blocked_at| {
                prepare_decision_request(rt, task, raise, blocked_at, comment.at.max(blocked_at))
            })
            .transpose()?
    } else {
        None
    };
    if let Some(escalation) = &plan.raise {
        let decision_id = decision_request.as_ref().map(|request| request.id.as_str());
        comment.message.push('\n');
        comment
            .message
            .push_str(&escalation.comment_line(decision_id));
    }
    let decision_entry = decision_request.map(|request| request.history_entry(SYSTEM_ACTOR_LABEL));
    let status_event_followup = if transition {
        decision_entry
    } else {
        history.extend(decision_entry);
        None
    };
    rt.stored().stores().task_records().update(
        &task.id,
        StoreTaskUpdateParams {
            actor: SYSTEM_ACTOR_LABEL.to_string(),
            execution_summary: plan.execution_summary.clone(),
            status: transition.then_some(plan.status),
            status_event: record_status.then(|| plan.event.to_string()),
            status_note: record_status.then(|| plan.note.clone()),
            status_decision: record_status.then(|| TaskDecision::RunTransition {
                run_id: request.run_id.clone(),
                failure: None,
            }),
            status_event_followup,
            append_history: history,
            append_comments: vec![comment],
            expected_status: (!plan.readmitted).then(|| vec![task.status]),
            ..Default::default()
        },
    )?;
    Ok(())
}

/// Prepare the request final recovery raises regardless of digest settings.
pub(super) fn prepare_decision_request(
    rt: &Run,
    task: &Task,
    raise: &RaisedDecision,
    blocked_at: DateTime<Utc>,
    raised_at: DateTime<Utc>,
) -> Result<DecisionRequest, OrbitError> {
    let mut answers = raise.answers.clone();
    if handoff_receipt(rt, task)?.is_none()
        && !run_published_through_pipeline(rt, task)?
        && refused_pr_candidate_requeue(rt, task).is_ok_and(|candidate| candidate.is_none())
        && held_candidate_requeue(rt.stored(), task)?.is_none()
        && kept_claim_requeue(rt.stored(), task).is_ok_and(|kept| kept.is_none())
        && let Err(error) = guard_uncommitted_requeue(rt, task)
    {
        for answer in &mut answers {
            if answer.option.as_ref().is_some_and(|option| {
                !matches!(
                    option.action,
                    Some(DecisionAction::Reject | DecisionAction::Land | DecisionAction::Archive)
                )
            }) {
                answer.consequence = format!(
                    "At {} (UTC), this answer's backlog return was refused while the retained worktree needed attention: {error}. The worktree state may have changed since handoff.",
                    raised_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
                );
            }
        }
    }
    let mut request = DecisionRequest::new(
        task.id.clone(),
        DecisionGate::BlockTriage,
        answers,
        DecisionBinding::BlockEpisode {
            episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        },
        "final_recovery".to_string(),
        raised_at,
    )
    .with_summary(raise.summary.clone(), raise.recommended.clone())
    .with_category(&rt.base().workspace_id()?);
    if let Some(action) = &raise.human_action {
        request = request.with_human_action(action.clone());
    }
    if let Some(detail) = raise.operator_detail() {
        request = request.with_operator_detail(detail);
    }
    request.wait_history.clone_from(&raise.wait_history);
    if let Some(act) = raise.act {
        request.act = Some(act);
        request.risk_tier = match act {
            FinalRecoveryAct::Reversible => DecisionRiskTier::Reversible,
            FinalRecoveryAct::Authority => DecisionRiskTier::Authority,
        };
    }
    Ok(request)
}
