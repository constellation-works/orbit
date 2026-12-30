//! Which delivery tasks a resume inherits from a `pr_open` quota hold, and
//! the checkpoint reads that answer it.

use orbit_common::OrbitError;
use orbit_types::workflow::{
    DeliveryRefusal, JobRun, JobRunState, JobV2, JobV2Step, PipelineState, is_operator_stopped,
};
use std::collections::BTreeSet;

use super::binding::checkpoint_ownership_id;
use super::plan::RESUME_LINEAGE_MAX_HOPS;
use crate::app::run::{get_job_run_backend, held_refusal, read_run_state};
use crate::runtime::Stored;

/// Actions that act on the tasks a `pr_open` hold recorded. Beyond the
/// `pr_open` tail itself, a split-set delivery can still run downstream
/// `git_merge` / `task_complete` steps or post-`pr_open` handoff steps
/// (`git_push`, `git_rebase`, `pr_prepare`) on those tasks, so a pending
/// one keeps the ancestral hold in scope.
const HELD_DELIVERY_ACTIONS: [&str; 8] = [
    "pr_open",
    "pr_promote",
    "pr_complete",
    "git_merge",
    "task_complete",
    "git_push",
    "git_rebase",
    "pr_prepare",
];

/// [`read_run_state`] for resume planning: an unreadable checkpoint names the
/// run it belongs to, which may be an ancestor of the one being resumed.
pub(super) fn read_resume_state(
    rt: &Stored,
    run_id: &str,
) -> Result<Option<PipelineState>, OrbitError> {
    read_run_state(rt, run_id).map_err(|error| match error {
        OrbitError::Store(message) => OrbitError::Store(format!(
            "job run '{run_id}' has an unreadable pipeline state: {message}"
        )),
        other => other,
    })
}

/// Delivery targets of the quota hold this resume still has to deliver.
///
/// A hold on the reused checkpoints themselves is unresolved. A resumed run
/// clears the hold it was seeded from, so otherwise the nearest ancestral hold
/// on the same reused batch counts, and only while a delivery step is still
/// pending. Completed checkpoints and steps that always skip leave no delivery
/// work to run. Siblings and older deliveries never expand its task set.
///
/// Only an ancestor whose run row can carry such a hold has its checkpoint
/// read, so damage to any other one does not block the resume.
pub(super) fn quota_delivery_task_ids(
    rt: &Stored,
    definition: &JobV2,
    source: &JobRun,
    resume_state: &PipelineState,
) -> Result<BTreeSet<String>, OrbitError> {
    if let Some(hold) = &resume_state.pull_drain.pr_open_graphql_quota_hold {
        return Ok(hold.delivery_task_ids.iter().cloned().collect());
    }
    let Some(batch) = checkpoint_ownership_id(resume_state) else {
        return Ok(BTreeSet::new());
    };
    if !delivery_is_pending(definition, resume_state) {
        return Ok(BTreeSet::new());
    }
    let mut cursor = source.retry_source_run_id.clone();
    for _ in 0..RESUME_LINEAGE_MAX_HOPS {
        let Some(ancestor) = cursor.take() else { break };
        let Some(run) = get_job_run_backend(rt, &ancestor)? else {
            break;
        };
        if run.job_id == source.job_id
            && may_record_quota_hold(&run)
            && let Some(state) = read_resume_state(rt, &ancestor)?
            && state.run_id == ancestor
            && state.job_id == source.job_id
            && checkpoint_ownership_id(&state).as_deref() == Some(batch.as_str())
            && let Some(hold) = state.pull_drain.pr_open_graphql_quota_hold
        {
            return Ok(hold.delivery_task_ids.into_iter().collect());
        }
        cursor = run.retry_source_run_id;
    }
    Ok(BTreeSet::new())
}

/// Whether any step the resume would still run acts on delivery tasks.
fn delivery_is_pending(definition: &JobV2, state: &PipelineState) -> bool {
    let steering_round = definition
        .steering_gate
        .as_ref()
        .map(|gate| gate.round.as_str());
    (0u32..).zip(&definition.steps).any(|(index, step)| {
        !matches!(
            state.step_states.get(&index),
            Some(JobRunState::Success | JobRunState::Skipped)
        ) && runs_delivery(step, steering_round == Some(step.id.as_str()))
    })
}

fn runs_delivery(step: &JobV2Step, can_bypass_when: bool) -> bool {
    // A literal false skips the entire step unless a steering round can force it.
    if !can_bypass_when && step.when.as_deref().map(str::trim) == Some("false") {
        return false;
    }
    step.deterministic_action()
        .is_some_and(|action| HELD_DELIVERY_ACTIONS.contains(&action))
        || step
            .children()
            .iter()
            .any(|child| runs_delivery(child, false))
}

/// Whether `run`'s row leaves room for a quota hold in its checkpoint: the
/// hold finalization settled as `held`, or one written by a worker that was
/// stopped before it could finalize.
fn may_record_quota_hold(run: &JobRun) -> bool {
    let error_code = run.steps.last().and_then(|step| step.error_code.as_deref());
    held_refusal(run) == Some(DeliveryRefusal::ForgeObservationUnavailable)
        || run.state == JobRunState::Interrupted
        || is_operator_stopped(run.state, error_code)
}
