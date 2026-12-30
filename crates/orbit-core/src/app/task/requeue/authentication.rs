//! Authenticating a published backlog return and an operator requeue's history.

use orbit_common::OrbitError;
use orbit_common::process::shell::quote_posix_arg_if_needed;
use orbit_types::task::TaskStatus;
use orbit_types::task::{CANDIDATE_DISCARDED_EVENT, RecordedFinalRecovery, Task, TaskHistoryEntry};
use orbit_types::workflow::SourceRepairBinding;

use super::candidate::{
    guard_uncommitted_requeue, handoff_receipt, held_candidate_requeue, kept_claim_requeue,
    kept_claim_requeue_with, refused_pr_candidate_requeue, refused_pr_candidate_requeue_with,
    run_published_through_pipeline,
};
use super::operator::unsettled_run;
use super::{HandoffReceipt, operator_discard_hint};
use crate::app::port::TaskJob;
use crate::app::task::ConflictSourceRepairRoute;
use crate::app::task::RunResumableCheck;
use crate::app::task::authoritative_recovery_outcome;
use crate::app::task::live_local_run_owning;
use crate::app::task::{TaskPublicationPort, TaskRunReadPort};
use crate::runtime::Run;

/// Why a plain blocked-to-backlog move is already guaranteed to fail based
/// solely on local state, and which operator action can succeed instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BacklogReturnOverride {
    /// A non-terminal run still owns or blocks the task; cancel it first.
    CancelLiveRun(String),
    /// A preserved candidate cannot be resumed; discard it and requeue fresh.
    DiscardCandidate,
}

impl BacklogReturnOverride {
    /// The CLI command that performs this override for `task_id`.
    pub(crate) fn command(&self, task_id: &str) -> String {
        match self {
            Self::CancelLiveRun(run_id) => format!("orbit run cancel {run_id} --confirm"),
            Self::DiscardCandidate => {
                format!("orbit task update {task_id} --status backlog --discard-candidate")
            }
        }
    }
}

/// Authenticate a plain blocked/review-to-backlog status update without a
/// discard, exactly as an operator requeue does. Returns the
/// publication-preservation record to append with the status change
/// (`None` when the same record is already on file or nothing was
/// published). A refusal leaves the task in its current status with
/// nothing written.
pub(crate) fn authenticate_published_backlog_return(
    rt: &Run,
    task: &Task,
) -> Result<Option<TaskHistoryEntry>, OrbitError> {
    authenticate_published_backlog_return_with(rt, task, None, false)
}

pub(crate) fn authenticate_published_backlog_return_with(
    rt: &Run,
    task: &Task,
    history: Option<&[TaskHistoryEntry]>,
    observational: bool,
) -> Result<Option<TaskHistoryEntry>, OrbitError> {
    // No bound publishing run: there is no publication this move could
    // resume or strand (a bare pull-request record on a task that was
    // blocked by hand is the PR-closure path's concern, not a stopped
    // run's candidate).
    if task.job_run_id.is_none() {
        kept_claim_requeue_with(rt.stored(), task, history, observational)?;
        return Ok(None);
    }
    let receipt = handoff_receipt(rt, task)?;
    if let Some((preserved, _binding)) =
        authenticate_operator_requeue_with(rt, task, receipt.as_ref(), history, observational)?
    {
        return Ok(preserved);
    }
    // A refused blocked-PR handoff preserved the pushed branch without a PR
    // receipt; refuse a changed specification and skip the uncommitted-worktree
    // guard while it stands.
    if refused_pr_candidate_requeue_with(rt, task, history)?.is_some() {
        return Ok(None);
    }
    // A kept claim candidate the specification has outgrown is refused
    // the same way, as a requeue refuses it.
    let kept = kept_claim_requeue_with(rt.stored(), task, history, observational)?;
    if kept.is_none() && held_candidate_requeue(rt.stored(), task)?.is_none() {
        guard_uncommitted_requeue(rt, task)?;
    }
    Ok(None)
}

/// Whether returning `task` to the backlog without `--discard-candidate` is
/// already guaranteed to fail based solely on local state (without querying
/// remotes or the forge), and the operator action that can succeed.
pub(crate) fn backlog_return_refused_locally(
    rt: &Run,
    task: &Task,
) -> Option<BacklogReturnOverride> {
    let cancel_if_live = |run_id: &str| {
        TaskJob(rt)
            .observed_job_run(run_id)
            .ok()
            .filter(|run| !run.state.is_terminal())
            .map(|_| BacklogReturnOverride::CancelLiveRun(run_id.to_string()))
    };
    if let Ok(Some((live_run_id, _))) = live_local_run_owning(rt.stored(), &task.id) {
        return Some(BacklogReturnOverride::CancelLiveRun(live_run_id));
    }
    if unsettled_run(rt, task).ok().flatten().is_some() {
        if let Some(run_id) = task.job_run_id.as_deref()
            && let Some(cancel) = cancel_if_live(run_id)
        {
            return Some(cancel);
        }
        return Some(BacklogReturnOverride::DiscardCandidate);
    }
    if task.job_run_id.is_none() {
        return kept_claim_requeue(rt.stored(), task)
            .is_err()
            .then_some(BacklogReturnOverride::DiscardCandidate);
    }
    if let Ok(Some(receipt)) = handoff_receipt(rt, task) {
        if !task.spec_digest_matches(&receipt.task_spec_digest) {
            return Some(BacklogReturnOverride::DiscardCandidate);
        }
        if let Err(err) = TaskJob(rt).check_failure_handoff_requeue(task) {
            if err.source_repair_run_state_refusal().is_some()
                && err.to_string().contains("orbit run cancel")
                && let Some(cancel) = cancel_if_live(&receipt.run_id)
            {
                return Some(cancel);
            }
            return Some(BacklogReturnOverride::DiscardCandidate);
        }
        return None;
    }
    if run_published_through_pipeline(rt, task).ok() == Some(true) {
        if let Err(err) = TaskJob(rt).check_escalated_publication_requeue(task) {
            if err.source_repair_run_state_refusal().is_some()
                && err.to_string().contains("orbit run cancel")
                && let Some(run_id) = task.job_run_id.as_deref()
                && let Some(cancel) = cancel_if_live(run_id)
            {
                return Some(cancel);
            }
            return Some(BacklogReturnOverride::DiscardCandidate);
        }
        return None;
    }
    if TaskJob(rt).unbound_publication(task).ok() == Some(true) {
        return Some(BacklogReturnOverride::DiscardCandidate);
    }
    match refused_pr_candidate_requeue(rt, task) {
        Ok(Some(_)) => return None,
        Err(_) => return Some(BacklogReturnOverride::DiscardCandidate),
        Ok(None) => {}
    }
    if kept_claim_requeue(rt.stored(), task).is_err() {
        return Some(BacklogReturnOverride::DiscardCandidate);
    }
    None
}

pub(super) fn authenticate_operator_requeue(
    rt: &Run,
    task: &Task,
    receipt: Option<&HandoffReceipt>,
) -> Result<Option<(Option<TaskHistoryEntry>, SourceRepairBinding)>, OrbitError> {
    authenticate_operator_requeue_with(rt, task, receipt, None, false)
}

pub(super) fn authenticate_operator_requeue_with(
    rt: &Run,
    task: &Task,
    receipt: Option<&HandoffReceipt>,
    history: Option<&[TaskHistoryEntry]>,
    observational: bool,
) -> Result<Option<(Option<TaskHistoryEntry>, SourceRepairBinding)>, OrbitError> {
    let discard_hint = operator_discard_hint(&task.id, task.status);
    if let Some(receipt) = receipt {
        if !task.spec_digest_matches(&receipt.task_spec_digest) {
            return Err(OrbitError::InvalidInput(format!(
                "the task specification changed after its run published pull request \
                 #{}, so that candidate no longer implements this task and cannot be \
                 resumed. Nothing was changed. To {discard_hint}.",
                receipt.pull_request
            )));
        }
        // Every authentication refusal (an interrupted or timed-out
        // run, a newer execution, a foreign source, ...) has the same exit.
        let authenticated = match history.filter(|_| observational) {
            Some(history) => TaskJob(rt)
                .observe_failure_handoff_preservation(task, history)
                .and_then(|(entry, binding)| {
                    Ok((
                        TaskJob(rt).observe_preservation_append(task, entry, history)?,
                        binding,
                    ))
                }),
            None => TaskJob(rt)
                .failure_handoff_preservation(task)
                .and_then(|(entry, binding)| {
                    Ok((TaskJob(rt).preservation_append(task, entry)?, binding))
                }),
        };
        return authenticated
            .map(Some)
            .map_err(|error| match error.job_validation_message() {
                Some(refusal)
                    if error.source_repair_run_state_refusal().is_some()
                        && refusal.contains("orbit run cancel") =>
                {
                    OrbitError::InvalidInput(format!("{refusal}. Nothing was changed."))
                }
                Some(refusal) => OrbitError::InvalidInput(format!(
                    "{refusal}. Nothing was changed. To {discard_hint}."
                )),
                None => error,
            });
    }
    // The run pushed and opened its pull request itself: the requeue
    // resumes that pull request, as a final-recovery requeue would, once it
    // is still open at the recorded head with every required check passed.
    if run_published_through_pipeline(rt, task)? {
        let authenticated = match history.filter(|_| observational) {
            Some(history) => TaskJob(rt)
                .observe_escalated_publication_preservation(task, history)
                .and_then(|(entry, binding)| {
                    Ok((
                        TaskJob(rt).observe_preservation_append(task, entry, history)?,
                        binding,
                    ))
                }),
            None => TaskJob(rt)
                .escalated_publication_preservation(task)
                .and_then(|(entry, binding)| {
                    Ok((TaskJob(rt).preservation_append(task, entry)?, binding))
                }),
        };
        let error = match authenticated {
            Ok(pair) => return Ok(Some(pair)),
            Err(error) => error,
        };
        return Err(match error.job_validation_message() {
            // A refusal whose cause is a live non-terminal run:
            // discard fails until the run is cancelled.
            Some(refusal)
                if error.source_repair_run_state_refusal().is_some()
                    && refusal.contains("orbit run cancel") =>
            {
                OrbitError::InvalidInput(format!("{refusal}. Nothing was changed."))
            }
            // A refusal whose cause is the run's state or changed spec,
            // not the pull request's checks: retrying later cannot pass.
            Some(refusal)
                if error.source_repair_run_state_refusal().is_some()
                    || refusal.contains("the task specification changed") =>
            {
                OrbitError::InvalidInput(format!(
                    "{refusal}. Nothing was changed. To {discard_hint}."
                ))
            }
            // A requeue cannot resume a conflicting pull request and
            // waiting does not clear a conflict: guide the operator to
            // the source-repair route that the current publication
            // state and rework policy admit, or explain when unavailable.
            Some(refusal) if refusal.contains("conflicts with its base") => {
                let route = TaskJob(rt).conflict_source_repair_route(task)?;
                OrbitError::InvalidInput(conflict_recovery_message(
                    task,
                    &refusal,
                    route,
                    &discard_hint,
                ))
            }
            // A refusal whose cause is a missing failure-handoff receipt or
            // missing `pr_open` checkpoint: a requeue cannot adopt the push,
            // but `orbit job resume <run>` may still continue from checkpoints.
            Some(refusal)
                if refusal.contains(
                    "the run's failure handoff recorded no receipt keeping its pull request",
                ) || refusal.contains("pr_checkpoint_missing") =>
            {
                OrbitError::InvalidInput(missing_receipt_requeue_message(
                    rt,
                    task,
                    &refusal,
                    &discard_hint,
                ))
            }
            Some(refusal) => OrbitError::InvalidInput(format!(
                "{refusal}. Nothing was changed. The requeue resumes the pull request its \
                 run published once it is open at the recorded head with every required \
                 check passed: requeue again when they pass. If the pull request already \
                 merged, settle the task with `orbit task settle-merged`. Otherwise, \
                 {discard_hint}."
            )),
            None => error,
        });
    }
    let unbound = match history {
        Some(history) => TaskJob(rt).observe_unbound_publication(task, history)?,
        None => TaskJob(rt).unbound_publication(task)?,
    };
    if unbound {
        return Err(OrbitError::InvalidInput(format!(
            "the task has a pull request or preserved candidate on record that its stopped \
             run's handoff does not bind, so its next run would refuse to start. Nothing \
             was changed. Inspect it with explicit source repair, or {discard_hint}."
        )));
    }
    Ok(None)
}

/// The source run id recorded inside a `published_owner_requeued` history
/// entry, when readable.
pub(crate) fn preserved_source_run_id(entry: &TaskHistoryEntry) -> Option<String> {
    orbit_types::workflow::PreservedPublication::from_history_entry(entry)
        .ok()
        .map(|record| record.source_run_id)
        .filter(|id| !id.is_empty())
}

/// Whether the newest typed final-recovery decision Orbit recorded for
/// `task`'s current run (or a preserved held completion-retry successor
/// recorded since the last `in-progress` transition) is `requeued`, with no
/// discard after it. Such a requeue keeps the run's publication for the next
/// run to resume, whichever status event carried it (final recovery, an
/// operator, the cleared-infra requeue), so the task's moves back to the
/// backlog must not close it.
pub(crate) fn current_run_requeue_stands(task: &Task, history: &[TaskHistoryEntry]) -> bool {
    let Some(run_id) = task.job_run_id.as_deref() else {
        return false;
    };
    let after_discard = history
        .iter()
        .rposition(|entry| entry.event == CANDIDATE_DISCARDED_EVENT)
        .map_or(0, |index| index + 1);
    let tail = &history[after_discard..];
    if authoritative_recovery_outcome(tail, run_id) == Some(&RecordedFinalRecovery::Requeued) {
        return true;
    }
    let after_start = tail
        .iter()
        .rposition(|entry| entry.to_status == Some(TaskStatus::InProgress))
        .map_or(0, |index| index + 1);
    tail[after_start..]
        .iter()
        .rev()
        .find(|entry| {
            entry.event == orbit_types::workflow::PUBLISHED_OWNER_REQUEUED_EVENT
                && entry.by == "system"
        })
        .and_then(preserved_source_run_id)
        .is_some_and(|preserved_id| {
            authoritative_recovery_outcome(tail, &preserved_id)
                == Some(&RecordedFinalRecovery::Requeued)
        })
}

/// Exact shell command to resume `run_id` from its checkpoints.
pub(crate) fn job_resume_command(run_id: &str) -> String {
    format!("orbit job resume {}", quote_posix_arg_if_needed(run_id))
}

fn missing_receipt_requeue_message(
    rt: &Run,
    task: &Task,
    refusal: &str,
    discard_hint: &str,
) -> String {
    let Some(run_id) = task.job_run_id.as_deref() else {
        return format!(
            "{refusal}. Nothing was changed. If the pull request already merged, settle the \
             task with `orbit task settle-merged`. Otherwise, {discard_hint}."
        );
    };
    let cmd = job_resume_command(run_id);
    match TaskJob(rt).observe_run_resumable(run_id) {
        RunResumableCheck::Resumable => format!(
            "{refusal}. Nothing was changed. Run `{run_id}` can still be resumed from its \
             checkpoints with `{cmd}` to continue with its existing candidate. Only if you \
             want to start over, {discard_hint}."
        ),
        RunResumableCheck::Unavailable(why) => format!(
            "{refusal}. Nothing was changed. Orbit could not check without side effects \
             whether `{cmd}` can resume run `{run_id}` ({why}); inspect the run before \
             discarding. Otherwise, {discard_hint}."
        ),
        RunResumableCheck::NotResumable(_) => format!(
            "{refusal}. Nothing was changed. Run `{run_id}` cannot be resumed from its \
             checkpoints. If the pull request already merged, settle the task with \
             `orbit task settle-merged`. Otherwise, {discard_hint}."
        ),
    }
}

fn conflict_recovery_message(
    task: &Task,
    refusal: &str,
    route: ConflictSourceRepairRoute,
    discard_hint: &str,
) -> String {
    let run = task.job_run_id.as_deref().unwrap_or("<publishing-run>");
    let supersedes = if task.status == TaskStatus::Blocked {
        " It supersedes an open requeue request."
    } else {
        ""
    };
    match route {
        ConflictSourceRepairRoute::FieldFree => format!(
            "{refusal}. Nothing was changed. A requeue cannot resume a conflicting pull request. \
             Resolve the conflict with explicit source repair on run `{run}`: `orbit.run` action \
             `resume` with `source_repair` action `inspect` for this task, then `submit` the \
             returned binding with a `request_key` and a `diagnosis` naming the conflict, leaving \
             `unmet_acceptance` and `policy_digest` unset.{supersedes} Otherwise, {discard_hint}."
        ),
        ConflictSourceRepairRoute::ReworkRequired {
            adopt_retained_edits,
        } => {
            let inspect_action = if adopt_retained_edits {
                "action `inspect` (with `adopt_retained_edits: true` to carry retained uncommitted edits)"
            } else {
                "action `inspect`"
            };
            format!(
                "{refusal}. Nothing was changed. A requeue cannot resume a conflicting pull \
                 request. Resolve the conflict with explicit source repair on run `{run}`: \
                 `orbit.run` action `resume` with `source_repair` {inspect_action} for this \
                 task, then `submit` the returned binding with a `request_key`, a `diagnosis` \
                 naming the conflict, `unmet_acceptance` evidence on this published candidate, \
                 and the inspected `policy_digest`.{supersedes} Otherwise, {discard_hint}."
            )
        }
        ConflictSourceRepairRoute::Unavailable { source_state } => {
            let state_phrase = source_state
                .map(|state| format!(" for a `{state}` run"))
                .unwrap_or_default();
            format!(
                "{refusal}. Nothing was changed. A requeue cannot resume a conflicting pull \
                 request, and explicit source repair on run `{run}` is unavailable while this \
                 task is `{}`{state_phrase}. To {discard_hint}.",
                task.status
            )
        }
    }
}
