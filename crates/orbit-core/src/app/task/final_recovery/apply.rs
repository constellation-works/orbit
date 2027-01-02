//! Applies a `final_recovery` decision under the task write lock: the entry
//! points, the revision checks, replay of a decision already recorded, and the
//! side effects of a terminal transition. Planning and persistence live in the
//! sibling modules.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{
    FINAL_RECOVERY_COMPLETED_EVENT, Task, TaskDecision, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, FaultAttribution, FinalRecoveryDecision, TransientInfraBlock,
    unresolved_source_repair_completion_hold,
};
use serde_json::Value;

use super::persist::write_plan;
use super::plan::{ARCHIVED_EVENT, Plan, REJECTED_EVENT};
use super::planning::{plan, refusal};
use super::request::{FinalRecoveryOutcome, FinalRecoveryRequest};
use super::revision::FinalRecoveryTaskRevision;
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::{
    TaskPublicationPort, authoritative_recovery_outcome, ensure_completion_gates,
    ensure_completion_run_stopped,
};
use crate::runtime::Run;
use crate::runtime::Stored;

#[cfg(test)]
thread_local! {
    pub(in crate::app::task) static FAIL_SIDE_EFFECT_READ: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Apply a `final_recovery` activity result to its task.
///
/// `output` is the activity's raw result; a missing or malformed one
/// escalates. `resume` returns without writing. Every other decision is
/// re-checked under the task write lock and recorded as one task comment
/// naming the run, whether it was applied, overridden or refused:
///
/// - a run with a recorded outcome was applied before; its outcome is
///   returned without another decision write. Pending
///   resolves and open PRs from its terminal transition are retried;
/// - a task that is already terminal, or whose lifecycle changed after
///   `request.observed` ([`FinalRecoveryTaskRevision`]), is refused;
/// - `complete_no_diff` completes only when `evidence_commit` is reachable
///   from `request.base_ref`, and otherwise escalates;
/// - `requeue` past `request.requeue_bound` escalates;
/// - `decide` and ordinary `escalate` publish a request for the block episode
///   with the outcome and comment in the same history commit.
pub fn apply_final_recovery(
    rt: &Run,
    request: &FinalRecoveryRequest,
    output: Option<&Value>,
) -> Result<FinalRecoveryOutcome, OrbitError> {
    apply_classified_final_recovery(rt, request, output, None, false)
}

/// [`apply_final_recovery`] for a decision the engine made itself
/// after classifying the failure as transient infrastructure. `infra`
/// is set only by that engine path, never from an agent's output; an
/// `escalate` it accompanies is recorded as an infra block.
/// `completion_observation` is the engine's report that the failed step
/// was a read-only completion observation, whose park ends the run
/// `held` ([`Plan::held_on_completion_observation`]).
pub(crate) fn apply_classified_final_recovery(
    rt: &Run,
    request: &FinalRecoveryRequest,
    output: Option<&Value>,
    infra: Option<TransientInfraBlock>,
    completion_observation: bool,
) -> Result<FinalRecoveryOutcome, OrbitError> {
    let decision = FinalRecoveryDecision::from_output(output);
    // Recorded beside the decision; a decision without one, such as an
    // older follower's, reads as `unknown`.
    let fault = FaultAttribution::of_output(output);
    if let FinalRecoveryDecision::Resume { step_id, .. } = &decision {
        return Ok(FinalRecoveryOutcome::Resume {
            step_id: step_id.trim().to_string(),
        });
    }
    rt.stored().ensure_coordination_task_write_permitted()?;
    // The status and note this run wrote, for the after-lock PR closure.
    let (outcome, replayed, transition) =
        task::with_task_write_locked(rt.stored(), &request.task_id, || {
            if let Some(recorded) =
                recorded_final_recovery(rt.stored(), &request.task_id, &request.run_id)?
            {
                let transition = task::get_task_history(rt.stored(), &request.task_id)?
                    .into_iter()
                    .find(|entry| {
                        matches!(
                            entry.event.as_str(),
                            FINAL_RECOVERY_COMPLETED_EVENT | REJECTED_EVENT | ARCHIVED_EVENT
                        ) && entry.transition_run_id() == Some(request.run_id.as_str())
                    })
                    .and_then(|entry| Some((entry.from_status?, entry.to_status?, entry.note?)));
                return Ok((recorded, true, transition));
            }
            let task = task::get_task(rt.stored(), &request.task_id)?;
            let current = final_recovery_revision_after(rt.stored(), &request.observed, &task)?;
            let interrupted = rt
                .stored()
                .stores()
                .jobs()
                .get_job_run(&request.run_id)?
                .is_some_and(|run| run.state == orbit_types::workflow::JobRunState::Interrupted);
            let interrupted_publication = interrupted
                && (task::requeue::handoff_receipt(rt, &task)?.is_some()
                    || task::requeue::run_published_through_pipeline(rt, &task)?
                    || TaskJob(rt).unbound_publication(&task)?);
            let mut plan = match refusal(&task, &current, request) {
                Some(reason) => Plan::refused(&task, request, &decision, reason),
                None => plan(
                    rt,
                    &task,
                    request,
                    &decision,
                    infra.as_ref(),
                    interrupted_publication,
                )?,
            };
            if completion_observation {
                plan.held_on_completion_observation(request);
            }
            if interrupted_publication {
                plan.interrupted_run(request, &task);
            }
            if !completion_observation
                && !interrupted_publication
                && plan.decision_request_mut().is_some()
                && plan.status == TaskStatus::Blocked
                && task::requeue::run_published_through_pipeline(rt, &task)?
                && let Some(act) =
                    TaskJob(rt).unrequeueable_published_recovery_action(&task, &request.run_id)?
            {
                plan.unrequeueable_publication(&task, &act);
            }
            // Completion checks guard a transition into done. `Plan::refused`
            // copies the current status, so an already-done task is not a
            // completion: the refusal comment and decision must still be
            // recorded, including when a mutation proposal is unapplied.
            if plan.status == TaskStatus::Done && task.status != TaskStatus::Done {
                ensure_completion_gates(rt.stored(), &task)?;
                ensure_completion_run_stopped(rt, &task, None, Some(&request.run_id))?;
            }
            if plan.status == TaskStatus::Review && task.status != TaskStatus::Review {
                keep_carried_completion_hold(rt.stored(), &task, request, &mut plan)?;
            }
            write_plan(rt, &task, request, &decision, &fault, &plan)?;
            let transition = Some((task.status, plan.status, plan.note.clone()));
            Ok((plan.outcome, false, transition))
        })?;
    if let Some((previous_status, committed_status, note)) = transition
        && committed_status.is_terminal()
    {
        let task = final_recovery_side_effect_task(rt.stored(), &request.task_id)?;
        // A later lifecycle decision wins over this run's transition.
        if task.status != committed_status {
            return Ok(outcome);
        }
        task::record_resolves_side_effects(
            rt,
            if replayed {
                task.status
            } else {
                previous_status
            },
            &task,
        );
        task::close_task_prs_after_transition(rt.host(), previous_status, &task, Some(&note));
    }
    Ok(outcome)
}

/// Record again the completion hold a source repair carries on `task`. Final
/// recovery reads no changed files, so it cannot drop the hold by returning the
/// task to `review`.
fn keep_carried_completion_hold(
    rt: &Stored,
    task: &Task,
    request: &FinalRecoveryRequest,
    plan: &mut Plan,
) -> Result<(), OrbitError> {
    let history = task::get_task_history(rt, &task.id)?;
    if let Some(hold) = unresolved_source_repair_completion_hold(task.status, &history) {
        plan.history.push(
            TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                .with_note(Some(format!(
                    "preserved across final recovery (run_id={}): {}",
                    request.run_id,
                    hold.summary()
                )))
                .with_decision(Some(TaskDecision::CompletionHeld(hold.clone()))),
        );
    }
    Ok(())
}

/// The revision `task` is at now, for a later [`apply_final_recovery`]
/// to compare against.
pub fn final_recovery_revision(
    rt: &Stored,
    task: &Task,
) -> Result<FinalRecoveryTaskRevision, OrbitError> {
    Ok(FinalRecoveryTaskRevision::of(
        task,
        &task::get_task_comments(rt, &task.id)?,
        &task::get_task_history(rt, &task.id)?,
    ))
}

/// The revision `task` is at now, measured against `observed`
/// ([`FinalRecoveryTaskRevision::after`]), for judging whether it changed
/// since.
pub(crate) fn final_recovery_revision_after(
    rt: &Stored,
    observed: &FinalRecoveryTaskRevision,
    task: &Task,
) -> Result<FinalRecoveryTaskRevision, OrbitError> {
    Ok(FinalRecoveryTaskRevision::after(
        observed,
        task,
        &task::get_task_comments(rt, &task.id)?,
        &task::get_task_history(rt, &task.id)?,
    ))
}

/// The outcome the applier recorded on the task for `run_id`'s decision,
/// when it already applied one: read back from the typed decision it
/// recorded with the task change. An operator or cleared-infra requeue of
/// that run's block records a later one, which supersedes it.
pub(crate) fn recorded_final_recovery(
    rt: &Stored,
    task_id: &str,
    run_id: &str,
) -> Result<Option<FinalRecoveryOutcome>, OrbitError> {
    recorded_final_recovery_with(rt, task_id, run_id, None)
}

pub(crate) fn recorded_final_recovery_with(
    rt: &Stored,
    task_id: &str,
    run_id: &str,
    history: Option<&[TaskHistoryEntry]>,
) -> Result<Option<FinalRecoveryOutcome>, OrbitError> {
    let history = task::given_or_read_history(rt, task_id, history)?;
    Ok(authoritative_recovery_outcome(&history, run_id)
        .map(|outcome| FinalRecoveryOutcome::from(outcome.clone())))
}

fn final_recovery_side_effect_task(rt: &Stored, task_id: &str) -> Result<Task, OrbitError> {
    #[cfg(test)]
    if FAIL_SIDE_EFFECT_READ.with(|fail| fail.replace(false)) {
        return Err(OrbitError::Execution(
            "injected post-lock task read failure".to_string(),
        ));
    }
    task::get_task(rt, task_id)
}
