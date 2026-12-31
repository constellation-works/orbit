//! The requeue direction a delivery-recovery refusal carries when `requeue`
//! is the valid way forward for a blocked task: either its stopped run never
//! published a candidate, or its stopped failure handoff published a
//! `[BLOCKED]` pull request that `requeue` can adopt.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskStatus};
use orbit_types::workflow::{self, FailureHandoffDecision, PipelineState, is_claimed_run};
use std::collections::BTreeSet;

use super::published_owner::{failure_handoff_requeue_record_with, preservation_to_append_with};
use super::refuse_active_task_deliveries;
use crate::app::run::get_job_run_backend;
use crate::app::run::read_run_state;
use crate::app::run::run_finished_and_owner_stopped;
use crate::app::task;
use crate::runtime::Run;
use crate::runtime::run_input::carried_task_ids;

/// The route for a blocked task whose stopped run published a `[BLOCKED]`
/// failure-handoff pull request that `requeue` can adopt.
const FAILURE_HANDOFF_REQUEUE_ROUTE: &str = concat!(
    "This blocked task's run published a `[BLOCKED]` pull request through its failure ",
    "handoff, which `requeue` can resume; requeue it with `orbit.task.recover` action ",
    "`requeue` (a resident cycle does so under its `dispatch` right)",
);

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
    pub(super) rt: &'a Run,
    pub(super) task_id: &'a str,
    pub(super) source_id: &'a str,
}

impl RefusedRecovery<'_> {
    /// `refusal`, with the requeue route appended when the source is the
    /// blocked task's own stopped, owner-local `task_pr_pipeline` run, nothing
    /// else is running or holds an unsettled claim for the task, and either:
    /// - the run published nothing and no earlier publication remains, or
    /// - the run published a `[BLOCKED]` failure-handoff pull request that
    ///   `requeue` can adopt (a valid handoff receipt binds the candidate, so
    ///   `requeue` now resumes the failure-handoff candidate).
    ///
    /// An earlier publication on record directs the operator to inspect
    /// its publisher when this run published nothing.
    /// When the run published through its pipeline or recorded an unadoptable
    /// publication without a binding handoff receipt, or for any other refusal
    /// or failed read, `refusal` stays as it was: the admission is unchanged.
    ///
    /// Adoptability asks git and the forge, so call this with no task write
    /// lock held.
    pub(super) fn name_requeue_route(&self, refusal: OrbitError) -> OrbitError {
        let OrbitError::JobValidation(message) = &refusal else {
            return refusal;
        };
        match self.requeue_route_suffix() {
            Some(route) => OrbitError::JobValidation(format!("{message}. {route}")),
            None => refusal,
        }
    }

    fn adoptable_failure_handoff(&self, task: &Task) -> bool {
        let stored = self.rt.stored();
        let Ok(history) = task::get_task_history(stored, self.task_id) else {
            return false;
        };
        let Ok((entry, _)) =
            failure_handoff_requeue_record_with(self.rt, task, Some(&history), true)
        else {
            return false;
        };
        preservation_to_append_with(stored, task, entry, Some(&history)).is_ok()
    }

    fn requeue_route_suffix(&self) -> Option<&'static str> {
        let Self {
            rt,
            task_id,
            source_id,
        } = *self;
        let stored = rt.stored();
        let task = task::get_task(stored, task_id).ok()?;
        let source = get_job_run_backend(stored, source_id).ok().flatten()?;
        let local = stored.automation_machine_identity()?;
        let owner_local_run = task.status == TaskStatus::Blocked
            && task.job_run_id.as_deref() == Some(source_id)
            && source.job_id == workflow::TASK_PR_PIPELINE_JOB
            && source.state.is_terminal()
            && run_finished_and_owner_stopped(&source)
            && source
                .executed_on
                .as_ref()
                .is_some_and(|origin| origin.machine_id == local)
            && source.input.as_ref().is_some_and(|input| {
                !is_claimed_run(input)
                    && carried_task_ids(input) == BTreeSet::from([task_id.to_string()])
            });
        if !owner_local_run
            || refuse_active_task_deliveries(stored.stores().jobs(), task_id, Some(source_id))
                .is_err()
        {
            return None;
        }
        // Settled claims are history that requeue ignores; an unsettled claim,
        // or a ledger that cannot be read, keeps the original refusal.
        let claims = task::resolve_task_execution_claims(stored, task_id).ok();
        if !matches!(
            task::unsettled_task_claim_with_claims(&task, claims.as_deref()),
            Ok(None)
        ) {
            return None;
        }
        let state = read_run_state(stored, source_id).ok().flatten()?;
        if blocked_handoff_pull_request(&state) {
            return self
                .adoptable_failure_handoff(&task)
                .then_some(FAILURE_HANDOFF_REQUEUE_ROUTE);
        }
        if state.published_through_pipeline() {
            return None;
        }
        let unbound =
            super::published_owner::unbound_publication_on_record_with(stored, &task, None).ok()?;
        Some(if unbound {
            "An earlier pull request or preserved candidate remains on the task. \
             Inspect the publishing run with explicit source repair before requeueing"
        } else {
            UNPUSHED_REQUEUE_ROUTE
        })
    }
}

/// Whether `state` records a `[BLOCKED]` pull request from `pr_failure_handoff`.
pub(super) fn blocked_handoff_pull_request(state: &PipelineState) -> bool {
    state
        .failure_activity_checkpoint
        .as_ref()
        .is_some_and(|checkpoint| {
            checkpoint.activity_name == "pr_failure_handoff"
                && FailureHandoffDecision::from_output(&checkpoint.output)
                    .is_some_and(FailureHandoffDecision::is_blocked_pull_request)
        })
}
