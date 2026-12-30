//! The candidate a requeue resumes: the handoff receipt, pipeline publication,
//! kept-claim and held candidates, and the preserved-candidate binding.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_store::contract::{CandidateFreshReason, JobRunQuery, KeptClaimCandidate};
use orbit_types::task::{CANDIDATE_DISCARDED_EVENT, Task, TaskHistoryEntry};
use orbit_types::workflow::{FailureHandoffDecision, HeldCandidate, PipelineState};
use serde_json::Value;

use super::authentication::authenticate_published_backlog_return_with;
use super::operator::unsettled_run_with;
use super::{HandoffReceipt, RefusedPrCandidate, operator_discard_hint};
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::RetainedCandidate;
use crate::app::task::{TaskPublicationPort, TaskRunReadPort};
use crate::runtime::Run;
use crate::runtime::Stored;

/// Refuse a fresh requeue when the stopped local run recorded a worktree
/// whose uncommitted candidate has not been carried by a supported route.
pub(crate) fn guard_uncommitted_requeue(rt: &Run, task: &Task) -> Result<(), OrbitError> {
    if !rt.stored().task_run_is_local(task) {
        return Ok(());
    }
    let Some(run_id) = task.job_run_id.as_deref() else {
        return Ok(());
    };
    let Some(state) = TaskJob(rt).stored_run_state(run_id)? else {
        return Ok(());
    };
    let recorded = state
        .failure_activity_checkpoint
        .as_ref()
        .and_then(|checkpoint| checkpoint.output.get("worktree"))
        .and_then(Value::as_str)
        .or_else(|| {
            state
                .pipeline
                .pointer("/worktree/workspace_path")
                .and_then(Value::as_str)
        });
    let Some(recorded) = recorded else {
        return Ok(());
    };
    let run = TaskJob(rt).stored_job_run(run_id)?;
    let candidate = task::retained_candidate(rt, task, Some(run_id), run.as_ref());
    let detail = match candidate {
        RetainedCandidate::Present {
            path,
            changed_paths: Ok(paths),
            omitted_paths,
            changed_paths_truncated,
        } if std::fs::canonicalize(&path)
            .ok()
            .zip(std::fs::canonicalize(recorded).ok())
            .is_some_and(|(actual, recorded)| actual == recorded)
            && paths.is_empty()
            && omitted_paths == 0
            && !changed_paths_truncated =>
        {
            return Ok(());
        }
        other => other.summary(),
    };
    Err(OrbitError::InvalidInput(format!(
        "run `{run_id}` recorded worktree `{recorded}`; its uncommitted candidate may be stranded ({detail}). Nothing was changed. Inspect the worktree and stage the intended paths, save `git diff --cached --binary HEAD` as a patch under `.orbit/tmp/`, and attach it with `orbit task artifact put`, then name it in a task comment. To start fresh after saving or deliberately discarding it, use `orbit task requeue {} --discard-candidate --reason '<reason>'`.",
        task.id
    )))
}

/// The pull request `task`'s current run's failure handoff published,
/// when it published one.
pub(crate) fn handoff_receipt(rt: &Run, task: &Task) -> Result<Option<HandoffReceipt>, OrbitError> {
    if !rt.stored().task_run_is_local(task) {
        return Ok(None);
    }
    let Some(run_id) = task.job_run_id.as_deref() else {
        return Ok(None);
    };
    let Some(state) = TaskJob(rt).stored_run_state(run_id)? else {
        return Ok(None);
    };
    let Some(checkpoint) = state.failure_activity_checkpoint else {
        return Ok(None);
    };
    let output = &checkpoint.output;
    let text = |key: &str| output.get(key).and_then(Value::as_str).map(str::to_string);
    if checkpoint.activity_name != "pr_failure_handoff"
        || !FailureHandoffDecision::from_output(output)
            .is_some_and(FailureHandoffDecision::is_blocked_pull_request)
    {
        return Ok(None);
    }
    let (Some(pull_request), Some(branch), Some(head_sha), Some(task_spec_digest)) = (
        text("pr_number").or_else(|| {
            output
                .get("pr_number")
                .and_then(Value::as_u64)
                .map(|n| n.to_string())
        }),
        text("branch"),
        text("head_sha"),
        text("task_spec_digest"),
    ) else {
        return Ok(None);
    };
    Ok(Some(HandoffReceipt {
        run_id: run_id.to_string(),
        pull_request,
        pull_request_url: text("pr_url"),
        branch,
        head_sha,
        task_spec_digest,
    }))
}

/// The `pr_failure_handoff` output when creating a `[BLOCKED]` pull request
/// for `task_id` was refused (`decision: "blocked_pr_refused"`).
fn refused_pr_handoff_output<'a>(state: &'a PipelineState, task_id: &str) -> Option<&'a Value> {
    let checkpoint = state.failure_activity_checkpoint.as_ref()?;
    let output = &checkpoint.output;
    if checkpoint.activity_name != "pr_failure_handoff"
        || FailureHandoffDecision::from_output(output)
            != Some(FailureHandoffDecision::BlockedPrRefused)
        || output.get("task_id").and_then(Value::as_str) != Some(task_id)
    {
        return None;
    }
    Some(output)
}

/// The non-discarded `blocked_pr_refused` candidate recorded by `task`'s
/// current local run, without checking whether the task specification still
/// matches. Matches `candidate_resume`'s checkpoint and discard rules.
fn refused_pr_candidate_with(
    rt: &Run,
    task: &Task,
    history: Option<&[TaskHistoryEntry]>,
) -> Result<Option<RefusedPrCandidate>, OrbitError> {
    if !rt.stored().task_run_is_local(task) {
        return Ok(None);
    }
    let Some(run_id) = task.job_run_id.as_deref() else {
        return Ok(None);
    };
    let Some(state) = TaskJob(rt).stored_run_state(run_id)? else {
        return Ok(None);
    };
    let Some(output) = refused_pr_handoff_output(&state, &task.id) else {
        return Ok(None);
    };
    let non_empty = |key: &str| {
        output
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let (Some(branch), Some(head_sha)) = (non_empty("branch"), non_empty("head_sha")) else {
        return Ok(None);
    };
    let history = task::given_or_read_history(rt.stored(), &task.id, history)?;
    let run_created_at = TaskJob(rt)
        .stored_job_run(run_id)?
        .map(|run| run.created_at);
    if history.iter().any(|entry| {
        entry.event == CANDIDATE_DISCARDED_EVENT
            && run_created_at.is_none_or(|started| entry.at >= started)
    }) {
        return Ok(None);
    }
    Ok(Some(RefusedPrCandidate {
        run_id: run_id.to_string(),
        branch,
        head_sha,
        task_spec_digest: non_empty("task_spec_digest"),
    }))
}

/// The `blocked_pr_refused` candidate the next run resumes, or an error when
/// the task specification changed or was not recorded (matching
/// `candidate_resume`'s `refuse_stale` check).
pub(crate) fn refused_pr_candidate_requeue(
    rt: &Run,
    task: &Task,
) -> Result<Option<RefusedPrCandidate>, OrbitError> {
    refused_pr_candidate_requeue_with(rt, task, None)
}

pub(crate) fn refused_pr_candidate_requeue_with(
    rt: &Run,
    task: &Task,
    history: Option<&[TaskHistoryEntry]>,
) -> Result<Option<RefusedPrCandidate>, OrbitError> {
    let Some(candidate) = refused_pr_candidate_with(rt, task, history)? else {
        return Ok(None);
    };
    match candidate.task_spec_digest.as_deref() {
        Some(digest) if task.spec_digest_matches(digest) => Ok(Some(candidate)),
        Some(_) => Err(OrbitError::InvalidInput(format!(
            "the task specification changed after its run preserved candidate {} on {} \
             (blocked pull request creation was refused), so that candidate no longer \
             implements this task and cannot be resumed. Nothing was changed. To {}.",
            candidate.head_sha,
            candidate.branch,
            operator_discard_hint(&task.id, task.status)
        ))),
        None => Err(OrbitError::InvalidInput(format!(
            "candidate {} on {} (blocked pull request creation was refused) predates \
             spec provenance and cannot be resumed. Nothing was changed. To {}.",
            candidate.head_sha,
            candidate.branch,
            operator_discard_hint(&task.id, task.status)
        ))),
    }
}

/// Whether the task's local run pushed or opened a pull request through
/// its own pipeline steps (as opposed to its failure handoff).
pub(crate) fn run_published_through_pipeline(rt: &Run, task: &Task) -> Result<bool, OrbitError> {
    if !rt.stored().task_run_is_local(task) {
        return Ok(false);
    }
    let Some(run_id) = task.job_run_id.as_deref() else {
        return Ok(false);
    };
    Ok(TaskJob(rt)
        .stored_run_state(run_id)?
        .is_some_and(|state| state.published_through_pipeline()))
}

/// The candidate the next admission offers `task`: the latest claim
/// settlement that preserved one. A later claim that ended without a
/// candidate does not replace it, so this does not require the stopped
/// run to be the leaf that kept it. A candidate the task's specification
/// has outgrown is refused, as a published one is; one an operator already
/// discarded resumes nothing.
///
/// Run ids are unique only per machine. Whether the stopped run itself
/// kept the candidate is [`stopped_run_kept_this_candidate`]; that
/// check never decides that no candidate exists, and a bare run id is
/// never enough to call the stopped run the keeper. A candidate the
/// stopped run held, identified the same way, is what admission offers
/// instead of an earlier claim settlement.
pub(crate) fn kept_claim_requeue(
    rt: &Stored,
    task: &Task,
) -> Result<Option<KeptClaimCandidate>, OrbitError> {
    kept_claim_requeue_with(rt, task, None, false)
}

pub(super) fn kept_claim_requeue_with(
    rt: &Stored,
    task: &Task,
    history: Option<&[orbit_types::task::TaskHistoryEntry]>,
    observational: bool,
) -> Result<Option<KeptClaimCandidate>, OrbitError> {
    let machine_id = rt.automation_machine_identity().unwrap_or_default();
    let Some(kept) = (match history.filter(|_| observational) {
        Some(history) => rt
            .stores()
            .tasks()
            .observe_kept_claim_candidate(task, history, machine_id)?,
        None => rt
            .stores()
            .tasks()
            .kept_claim_candidate(&task.id, machine_id)?,
    }) else {
        return Ok(None);
    };
    if stopped_run_holds_candidate_with(rt, task, history)? {
        return Ok(None);
    }
    match kept.fresh.as_ref().map(|(reason, _)| *reason) {
        // Durability decides only which host can continue it.
        None | Some(CandidateFreshReason::NotDurable) => Ok(Some(kept)),
        Some(CandidateFreshReason::Discarded) => Ok(None),
        Some(CandidateFreshReason::SpecChanged) => Err(OrbitError::InvalidInput(format!(
            "the task specification changed after its claim kept candidate {} on {}, so \
             that candidate no longer implements this task and cannot be resumed. Nothing \
             was changed. To {}.",
            kept.candidate.head_sha,
            kept.candidate.branch,
            operator_discard_hint(&task.id, task.status)
        ))),
    }
}

/// Whether `task`'s stopped run is the run that kept `candidate`.
///
/// Run ids are unique only per machine, so the id and the machine both
/// have to agree. A matching id on another machine is a different run.
/// The check never decides which candidate admission offers: a later claim
/// that kept nothing leaves the latest preserved candidate in force.
pub(super) fn stopped_run_kept_this_candidate(task: &Task, kept: &KeptClaimCandidate) -> bool {
    let Some(run_id) = task.job_run_id.as_deref() else {
        return false;
    };
    kept.candidate.source_run_id.as_deref() == Some(run_id)
        && task
            .job_run_machine
            .as_ref()
            .is_none_or(|origin| origin.machine_id == kept.machine_id)
}

/// The held candidate a requeue reports as resumed: the one admission
/// offers while the task's specification is unchanged and no operator
/// discarded it since it was held. A retired hold resumes nothing, as
/// in `held_candidate_offer`.
pub(crate) fn held_candidate_requeue(
    rt: &Stored,
    task: &Task,
) -> Result<Option<HeldCandidate>, OrbitError> {
    let Some((held, held_at)) = stopped_run_held_candidate(rt, task)? else {
        return Ok(None);
    };
    if !task.spec_digest_matches(&held.task_spec_digest) {
        return Ok(None);
    }
    let history = task::get_task_history(rt, &task.id)?;
    if history.iter().any(|entry| {
        entry.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT && entry.at >= held_at
    }) {
        return Ok(None);
    }
    Ok(Some(held))
}

/// Whether a task still has a published or retained candidate to discard.
/// This is a local evidence read, not an authentication of the candidate
/// for resumption; a changed specification can be the reason for discard.
pub fn task_has_discardable_candidate(rt: &Run, task: &Task) -> Result<bool, OrbitError> {
    use orbit_types::task::{CANDIDATE_DISCARDED_EVENT, TaskStatus};
    if matches!(task.status, TaskStatus::Done | TaskStatus::Archived) {
        return Ok(false);
    }
    let history = task::get_task_history(rt.stored(), &task.id)?;
    let discarded_at = history
        .iter()
        .rev()
        .find(|entry| entry.event == CANDIDATE_DISCARDED_EVENT)
        .map(|entry| entry.at);
    if let Some((_, held_at)) = stopped_run_held_candidate_with(rt.stored(), task, Some(&history))?
        && discarded_at.is_none_or(|at| held_at > at)
    {
        return Ok(true);
    }
    if let Some(kept) = rt.stored().stores().tasks().observe_kept_claim_candidate(
        task,
        &history,
        rt.stored()
            .automation_machine_identity()
            .unwrap_or_default(),
    )? && !matches!(
        kept.fresh.as_ref().map(|(reason, _)| *reason),
        Some(CandidateFreshReason::Discarded)
    ) {
        return Ok(true);
    }
    // A later attempt may have stopped before adopting an older published
    // candidate. Search the task's local delivery history, not just the
    // current binding, and ignore publications retired by a discard.
    let runs = rt
        .stored()
        .stores()
        .jobs()
        .list_job_runs_filtered(&JobRunQuery {
            job_id: Some(orbit_types::workflow::TASK_PR_PIPELINE_JOB.to_string()),
            task_id: Some(task.id.clone()),
            created_since: discarded_at,
            include_steps: false,
            ..Default::default()
        })?;
    for run in runs {
        if discarded_at.is_some_and(|at| run.created_at <= at) {
            continue;
        }
        if let Some(state) = TaskJob(rt).stored_run_state(&run.run_id)? {
            let published = state.published_through_pipeline();
            let handoff = state
                .failure_activity_checkpoint
                .as_ref()
                .is_some_and(|checkpoint| {
                    checkpoint.activity_name == "pr_failure_handoff"
                        && FailureHandoffDecision::from_output(&checkpoint.output)
                            .is_some_and(FailureHandoffDecision::is_blocked_pull_request)
                })
                || refused_pr_handoff_output(&state, &task.id).is_some();
            if published || handoff {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether rewriting the specification of blocked `task` to `description`
/// and `acceptance_criteria` (either may be `None`: unchanged) strands a
/// candidate the task's stopped run published or kept.
///
/// A bound candidate, stopped pipeline publication, or unbound publication
/// on record is stranded by any specification change, including when
/// required checks are not green or the candidate is already unresumable
/// for another settled reason. The answer discards it instead of being
/// refused for the rewrite. A live run or a run held on a read-only forge
/// observation (`delivery_forge_observation_unavailable`) is not discarded:
/// the answer stays refused without discarding. A rewrite that leaves the
/// specification unchanged, or that no bound or published candidate
/// implements, is not reported.
pub(crate) fn rewrite_strands_candidate(
    rt: &Run,
    task: &Task,
    description: Option<&str>,
    acceptance_criteria: Option<&[String]>,
) -> Result<bool, OrbitError> {
    rewrite_strands_candidate_with(rt, task, None, description, acceptance_criteria, false)
}

pub(crate) fn rewrite_strands_candidate_with(
    rt: &Run,
    task: &Task,
    history: Option<&[orbit_types::task::TaskHistoryEntry]>,
    description: Option<&str>,
    acceptance_criteria: Option<&[String]>,
    observational: bool,
) -> Result<bool, OrbitError> {
    let mut rewritten = task.clone();
    if let Some(description) = description {
        rewritten.description = description.to_string();
    }
    if let Some(criteria) = acceptance_criteria {
        rewritten.acceptance_criteria = criteria.to_vec();
    }
    if rewritten.spec_digest() == task.spec_digest() {
        return Ok(false);
    }
    // Discarding a live run would race a handoff that may still publish.
    if unsettled_run_with(rt, task, observational)?.is_some() {
        return Ok(false);
    }
    // A run held on a read-only forge observation keeps its candidate for
    // `orbit job resume`; a rewrite stays refused without auto-discarding.
    if TaskJob(rt).held_forge_observation_resume(task)?.is_some() {
        return Ok(false);
    }
    if preserved_candidate_bound_with(rt, task, history, observational)? {
        return Ok(true);
    }
    if run_published_through_pipeline(rt, task)? {
        return Ok(true);
    }
    let unbound = match history {
        Some(history) => TaskJob(rt).observe_unbound_publication(task, history)?,
        None => TaskJob(rt).unbound_publication(task)?,
    };
    if unbound {
        return Ok(true);
    }
    match authenticate_published_backlog_return_with(rt, task, history, observational) {
        Ok(_) => {}
        Err(OrbitError::InvalidInput(_)) => return Ok(false),
        Err(error) => return Err(error),
    }
    match authenticate_published_backlog_return_with(rt, &rewritten, history, observational) {
        Ok(_) => Ok(false),
        Err(OrbitError::InvalidInput(_)) => Ok(true),
        Err(error) => Err(error),
    }
}

/// Whether a preserved candidate is still bound to `task`: a failure-handoff
/// receipt, a pipeline publication the failure handoff kept, or a kept
/// claim that has not been discarded. A live run can still be bound; the
/// caller decides whether that run may be discarded.
pub(crate) fn preserved_candidate_bound_with(
    rt: &Run,
    task: &Task,
    history: Option<&[orbit_types::task::TaskHistoryEntry]>,
    observational: bool,
) -> Result<bool, OrbitError> {
    if handoff_receipt(rt, task)?.is_some() {
        return Ok(true);
    }
    if pipeline_publication_kept(rt, task)? {
        return Ok(true);
    }
    if refused_pr_candidate_with(rt, task, history)?.is_some() {
        return Ok(true);
    }
    // Admission offers a held candidate instead of the kept claim, and a
    // plain requeue does not refuse that hold for a specification change.
    if stopped_run_holds_candidate_with(rt.stored(), task, history)? {
        return Ok(false);
    }
    let machine_id = rt
        .stored()
        .automation_machine_identity()
        .unwrap_or_default();
    let Some(kept) = (match history.filter(|_| observational) {
        Some(history) => rt
            .stored()
            .stores()
            .tasks()
            .observe_kept_claim_candidate(task, history, machine_id)?,
        None => rt
            .stored()
            .stores()
            .tasks()
            .kept_claim_candidate(&task.id, machine_id)?,
    }) else {
        return Ok(false);
    };
    Ok(!matches!(
        kept.fresh.as_ref().map(|(reason, _)| *reason),
        Some(CandidateFreshReason::Discarded)
    ))
}

/// Whether giving up `task` could give up a finished change: a pull request,
/// a candidate a later run could go on with, one its stopped run held, or
/// one its run pushed. Wider than [`preserved_candidate_bound_with`], which
/// answers only what a requeue refuses. `None` when the task's run belongs to
/// another machine and nothing here shows a change, or a read failed.
pub(crate) fn finished_change_at_stake(
    rt: &Run,
    task: &Task,
    history: &[orbit_types::task::TaskHistoryEntry],
) -> Option<bool> {
    if task.github_pr_number().is_some()
        || stopped_run_holds_candidate_with(rt.stored(), task, Some(history)).ok()?
        || preserved_candidate_bound_with(rt, task, Some(history), true).ok()?
        || run_published_through_pipeline(rt, task).ok()?
        || TaskJob(rt)
            .observe_unbound_publication(task, history)
            .ok()?
    {
        return Some(true);
    }
    (task.job_run_id.is_none() || rt.stored().task_run_is_local(task)).then_some(false)
}

/// Whether admission offers a candidate `task`'s stopped run held, rather
/// than the latest claim settlement. The run id matches only together
/// with the machine, the same linkage admission uses.
fn stopped_run_holds_candidate_with(
    rt: &Stored,
    task: &Task,
    history: Option<&[orbit_types::task::TaskHistoryEntry]>,
) -> Result<bool, OrbitError> {
    Ok(stopped_run_held_candidate_with(rt, task, history)?.is_some())
}

/// The candidate `task`'s stopped run held, while the task is still
/// linked to that run. The run id matches only together with the
/// machine, the same linkage admission uses.
fn stopped_run_held_candidate(
    rt: &Stored,
    task: &Task,
) -> Result<Option<(HeldCandidate, chrono::DateTime<Utc>)>, OrbitError> {
    stopped_run_held_candidate_with(rt, task, None)
}

fn stopped_run_held_candidate_with(
    rt: &Stored,
    task: &Task,
    history: Option<&[orbit_types::task::TaskHistoryEntry]>,
) -> Result<Option<(HeldCandidate, chrono::DateTime<Utc>)>, OrbitError> {
    use orbit_types::workflow::CANDIDATE_HELD_EVENT;

    let history = task::given_or_read_history(rt, &task.id, history)?;
    let Some(entry) = history
        .iter()
        .rev()
        .find(|entry| entry.event == CANDIDATE_HELD_EVENT)
    else {
        return Ok(None);
    };
    let Some(held) = HeldCandidate::from_entry(entry) else {
        return Ok(None);
    };
    if task.job_run_id.as_deref() != Some(held.run_id.as_str()) {
        return Ok(None);
    }
    // Run ids are unique only per machine.
    if !task
        .job_run_machine
        .as_ref()
        .is_none_or(|origin| held.machine_id.as_deref() == Some(origin.machine_id.as_str()))
    {
        return Ok(None);
    }
    Ok(Some((held, entry.at)))
}

/// Whether `task`'s current run pushed its own pull request and either its
/// failure handoff or a held completion-retry successor kept that publication.
fn pipeline_publication_kept(rt: &Run, task: &Task) -> Result<bool, OrbitError> {
    if !run_published_through_pipeline(rt, task)? {
        return Ok(false);
    }
    let Some(run_id) = task.job_run_id.as_deref() else {
        return Ok(false);
    };
    if let Some(state) = TaskJob(rt).stored_run_state(run_id)?
        && let Some(checkpoint) = state.failure_activity_checkpoint.as_ref()
        && checkpoint.keeps_pipeline_publication()
    {
        return Ok(true);
    }
    TaskJob(rt).held_completion_retry_keeps_publication(task)
}
