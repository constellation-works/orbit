//! The requeue direction a delivery-recovery refusal carries when the task's
//! stopped run never published a candidate.

use orbit_common::OrbitError;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{self, FailureHandoffDecision, PipelineState};
use std::collections::BTreeSet;

use super::refuse_active_task_deliveries;
use crate::OrbitRuntime;
use crate::app::run::{RunOwnerLiveness, run_owner_liveness};
use crate::app::task;
use crate::runtime::run_input::carried_task_ids;

/// The route for a blocked task whose stopped run never published. No
/// candidate is there for `resume_delivery` to resume, and `requeue` returns
/// the task to backlog on whatever candidate it has.
const UNPUSHED_REQUEUE_ROUTE: &str = concat!(
    "This blocked task's run has no published candidate, so `resume_delivery` has nothing to ",
    "resume; requeue it with `orbit.task.recover` action `requeue` (a resident cycle does so ",
    "under its `dispatch` right)",
);

/// A blocked task's stopped run whose delivery recovery was refused.
pub(super) struct RefusedRecovery<'a> {
    pub(super) rt: &'a OrbitRuntime,
    pub(super) task_id: &'a str,
    pub(super) source_id: &'a str,
}

impl RefusedRecovery<'_> {
    /// `refusal`, with the requeue route appended when the source is the
    /// blocked task's own stopped, owner-local `task_pr_pipeline` run, nothing
    /// else is running or holds an unsettled claim for the task, and the run
    /// published neither
    /// through its pipeline nor as a `[BLOCKED]` failure-handoff pull request.
    /// Any other refusal, and any failed read, stays as it was: the admission
    /// is unchanged.
    pub(super) fn name_requeue_route(&self, refusal: OrbitError) -> OrbitError {
        let OrbitError::JobValidation(message) = &refusal else {
            return refusal;
        };
        if self.stopped_without_candidate() {
            OrbitError::JobValidation(format!("{message}. {UNPUSHED_REQUEUE_ROUTE}"))
        } else {
            refusal
        }
    }

    fn stopped_without_candidate(&self) -> bool {
        let Self {
            rt,
            task_id,
            source_id,
        } = *self;
        let Ok(task) = task::get_task(rt, task_id) else {
            return false;
        };
        let Ok(Some(source)) = crate::app::run::get_job_run_backend(rt, source_id) else {
            return false;
        };
        let Some(local) = rt.automation_machine_identity() else {
            return false;
        };
        let owner_local_run = task.status == TaskStatus::Blocked
            && task.job_run_id.as_deref() == Some(source_id)
            && source.job_id == workflow::TASK_PR_PIPELINE_JOB
            && source.state.is_terminal()
            && source.finished_at.is_some()
            && run_owner_liveness(&source) == RunOwnerLiveness::Stopped
            && source
                .executed_on
                .as_ref()
                .is_some_and(|origin| origin.machine_id == local)
            && source.input.as_ref().is_some_and(|input| {
                input.get("claimed").and_then(serde_json::Value::as_bool) != Some(true)
                    && carried_task_ids(input) == BTreeSet::from([task_id.to_string()])
            });
        if !owner_local_run
            || refuse_active_task_deliveries(rt.stores().jobs(), task_id, Some(source_id)).is_err()
        {
            return false;
        }
        // Settled claims are history that requeue ignores; an unsettled claim,
        // or a ledger that cannot be read, keeps the original refusal.
        let claims = task::resolve_task_execution_claims(rt, task_id).ok();
        if !matches!(
            task::unsettled_task_claim_with_claims(&task, claims.as_deref()),
            Ok(None)
        ) {
            return false;
        }
        crate::app::run::read_run_state(rt, source_id)
            .ok()
            .flatten()
            .is_some_and(|state| !published_candidate(&state))
    }
}

/// Whether the run published a pull request: through its own pipeline, or as a
/// `[BLOCKED]` pull request from `pr_failure_handoff`.
fn published_candidate(state: &PipelineState) -> bool {
    state.published_through_pipeline()
        || state
            .failure_activity_checkpoint
            .as_ref()
            .is_some_and(|checkpoint| {
                checkpoint.activity_name == "pr_failure_handoff"
                    && FailureHandoffDecision::from_output(&checkpoint.output)
                        .is_some_and(FailureHandoffDecision::is_blocked_pull_request)
            })
}
