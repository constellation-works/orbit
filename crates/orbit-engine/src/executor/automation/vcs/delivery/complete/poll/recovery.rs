//! The poll loop's recovery steps: base refresh, infrastructure and check recovery.

use orbit_common::OrbitError;
use orbit_types::workflow::handoff::HandoffCandidate;
use std::ops::ControlFlow;

use super::context::PollContext;
use super::state::{ObservedPoll, PollDriver, RecoveryFlow, RedBaseStep};
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::vcs::checks::{self};
use crate::executor::automation::vcs::delivery::auto_fix::{
    AutoFix, BlockedStopReason, BlockedVerdict, blocked_verdict, failed_no_edit_rerun,
    hold_auto_fix_stop, stopped,
};
use crate::executor::automation::vcs::delivery::base::refresh::{
    self as base_refresh, BaseRefreshOwner, RefreshStep,
};
use crate::executor::automation::vcs::delivery::complete::absent_check_runs::AbsentCheckRunPoll;
use crate::executor::automation::vcs::delivery::complete::conflict::is_blocked_merge_state;
use crate::executor::automation::vcs::delivery::infrastructure::{
    self, InfrastructureOwner, InfrastructureStep,
};
use crate::executor::automation::vcs::operations::completion_deadline::now_ms;
use crate::executor::automation::vcs::pr::PrMergeState;
use crate::executor::automation::vcs::pr::answer::PullRequestStatus;

impl<'a, H: ?Sized> PollDriver<'a, H> {
    /// One owned base-refresh recovery step for `candidate`.
    pub(super) fn base_refresh_step(
        &self,
        auto_fix: &AutoFix,
        candidate: &HandoffCandidate,
        status: &PullRequestStatus,
        diagnose: bool,
    ) -> Result<RefreshStep, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment,
    {
        base_refresh::recover(
            self.scope.host,
            BaseRefreshOwner {
                workspace: self.scope.workspace(),
                tasks: &auto_fix.task_ids,
                execution: &auto_fix.run_id,
                candidate,
                handoff_id: None,
                on_branch_update: None,
            },
            status,
            self.budget.deadline_ms,
            diagnose,
        )
        .map_err(|error| self.context().observation_error(error))
    }

    /// Recover an owned base refresh for a blocked head, or one awaiting
    /// policy checks, once no refresh is adopted. `Continue` carries whether
    /// the refresh waits.
    pub(super) fn refresh_blocked_base(
        &self,
        status: &PullRequestStatus,
        state: &PrMergeState,
    ) -> Result<ControlFlow<(), bool>, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment,
    {
        let unreported = &self.checks.unreported;
        if unreported.refuses_configured_policy() {
            return Ok(ControlFlow::Continue(false));
        }
        let (Some(auto_fix), Some(candidate)) =
            (self.scope.auto_fix, self.refresh.base_candidate.as_ref())
        else {
            return Ok(ControlFlow::Continue(false));
        };
        if !unreported.failed_workflow_runs.is_empty()
            || self.refresh.base_adopted
            || !(matches!(state, PrMergeState::Blocked(_)) || unreported.awaiting_policy_checks())
        {
            return Ok(ControlFlow::Continue(false));
        }
        Ok(
            match self.base_refresh_step(auto_fix, candidate, status, true)? {
                RefreshStep::Changed => ControlFlow::Break(()),
                RefreshStep::Wait | RefreshStep::Adopted { waiting: true } => {
                    ControlFlow::Continue(true)
                }
                RefreshStep::Adopted { waiting: false } | RefreshStep::None => {
                    ControlFlow::Continue(false)
                }
            },
        )
    }

    /// A conflicting PR can still carry an inherited or base-suspect check
    /// failure. Decide that hold before admitting a rebase repair.
    /// `Continue` carries the red-base reason.
    pub(super) fn conflict_red_base(
        &self,
        status: &PullRequestStatus,
        state: &PrMergeState,
    ) -> Result<ControlFlow<(), Option<String>>, OrbitError>
    where
        H: RunLifecycle + HostEnvironment,
    {
        let Some(auto_fix) = self
            .scope
            .auto_fix
            .filter(|_| matches!(state, PrMergeState::Conflict))
        else {
            return Ok(ControlFlow::Continue(None));
        };
        let failed = checks::failed_checks(status);
        if failed.is_empty() {
            return Ok(ControlFlow::Continue(None));
        }
        Ok(
            match self.context().red_base_step(auto_fix, status, &failed)? {
                RedBaseStep::Deferred => ControlFlow::Break(()),
                RedBaseStep::Red(reason) => ControlFlow::Continue(Some(reason)),
                RedBaseStep::Clear => ControlFlow::Continue(None),
            },
        )
    }

    /// Plain completion's infrastructure recovery, for a diagnosed failed
    /// workflow run or an existing reservation. Returns whether it waits.
    fn recover_plain_infrastructure(&self, status: &PullRequestStatus) -> Result<bool, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment,
    {
        let host = self.scope.host;
        let Some(primary) = self.scope.task_ids.iter().min() else {
            return Ok(false);
        };
        let diagnose = !self.checks.unreported.failed_workflow_runs.is_empty();
        let reserved = host
            .get_task_history(primary)?
            .iter()
            .any(|entry| entry.event == orbit_types::workflow::PR_INFRASTRUCTURE_RESERVED_EVENT);
        if !diagnose && !reserved {
            return Ok(false);
        }
        let run_id = self
            .scope
            .run_id()
            .or(host.get_task(primary)?.job_run_id)
            .ok_or_else(|| {
                stopped(
                    self.scope.pr_number,
                    "infrastructure recovery has no owning execution",
                )
            })?;
        self.recover_infrastructure(
            &InfrastructureOwner {
                run_id: &run_id,
                task_ids: self.scope.task_ids,
                pull_requests: &self.scope.observation.pull_requests,
            },
            status,
            diagnose,
            self.budget.deadline_ms,
        )
    }

    /// One infrastructure recovery step; returns whether it waits.
    fn recover_infrastructure(
        &self,
        owner: &InfrastructureOwner<'_>,
        status: &PullRequestStatus,
        diagnose: bool,
        deadline_ms: u64,
    ) -> Result<bool, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment,
    {
        let step = infrastructure::recover(
            self.scope.host,
            owner,
            self.scope.workspace_path,
            self.scope.pr_number,
            status,
            diagnose,
            deadline_ms,
        )
        .map_err(|error| self.context().observation_error(error))?;
        Ok(matches!(step, InfrastructureStep::Wait))
    }

    /// Phase 2: CI rerun recovery, infrastructure recovery and the hold.
    pub(super) fn recover_blocked_checks(
        &mut self,
        observed: &mut ObservedPoll,
    ) -> Result<RecoveryFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment,
    {
        // Phase 1 set only the base refresh's wait, which skips recovery.
        if observed.infrastructure_wait {
            return Ok(RecoveryFlow::Ready);
        }
        observed.infrastructure_wait = match self.scope.auto_fix {
            Some(auto_fix) => match self.recover_auto_fix_checks(auto_fix, observed)? {
                ControlFlow::Break(()) => return Ok(RecoveryFlow::ContinuePoll),
                ControlFlow::Continue(waiting) => waiting,
            },
            // Mechanical infrastructure recovery does not require
            // source-repair permission. Plain completion still reconciles
            // its reservation on every poll, including CLEAN, before any
            // merge can be requested.
            None if matches!(
                observed.state,
                PrMergeState::Mergeable | PrMergeState::Pending | PrMergeState::Blocked(_)
            ) =>
            {
                self.recover_plain_infrastructure(&observed.status)?
            }
            None => false,
        };
        Ok(RecoveryFlow::Ready)
    }

    /// [ORB-23812] Re-trigger, once per head, the checks of a published head
    /// the forge started no workflow run and no required check run for, or
    /// hold once that re-trigger produced none. A workflow run in any state
    /// keeps the ordinary wait [ORB-24457].
    pub(super) fn recover_absent_check_runs(
        &mut self,
        observed: &ObservedPoll,
    ) -> Result<(), OrbitError>
    where
        H: RunLifecycle + HostEnvironment,
    {
        let unreported = &self.checks.unreported;
        let absent = !observed.infrastructure_wait
            && !self.merge.requested()
            && matches!(observed.state, PrMergeState::Pending)
            && unreported.no_required_check_run();
        let run_id = self.scope.run_id();
        let poll = AbsentCheckRunPoll {
            task_ids: self.scope.task_ids,
            run_id: run_id.as_deref(),
            workspace_path: self.scope.workspace_path,
            pr_number: self.scope.pr_number,
            status: &observed.status,
            published_head: self.pin.candidate_sha(),
            absent,
            workflow_run_present: unreported.head_workflow_present(),
            missing_note: unreported.timeout_note(),
            waited_seconds: self.budget.waited_seconds,
            last_poll: self.budget.last_poll(),
        };
        self.checks
            .absent_check_runs
            .observe(self.scope.host, &poll)
    }

    /// Auto-fix recovery of failed checks: a refused check stops, a CI
    /// rerun is diagnosed and held, then infrastructure recovery runs.
    /// `Continue` carries whether the poll waits on infrastructure.
    fn recover_auto_fix_checks(
        &mut self,
        auto_fix: &AutoFix,
        observed: &ObservedPoll,
    ) -> Result<ControlFlow<(), bool>, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment,
    {
        let scope = &self.scope;
        let status = &observed.status;
        // [ORB-27076] The forge can report DIRTY once the base lands a
        // conflicting edit after the no-edit rerun was sent on a BLOCKED head.
        // The rerun's failed result is still the base-inherited evidence, so
        // that conflicting PR takes the refresh-or-hold step below; one
        // without that evidence keeps the ordinary conflict route.
        let conflict_rerun_failure = if matches!(observed.state, PrMergeState::Conflict)
            && observed.base_red_reason.is_none()
        {
            failed_no_edit_rerun(
                scope.host,
                auto_fix,
                scope.input,
                scope.workspace_path,
                scope.pr_number,
                status,
                self.budget.deadline_ms,
            )
            .map_err(|error| stopped(scope.pr_number, &error.to_string()))?
        } else {
            None
        };
        if conflict_rerun_failure.is_none()
            && !matches!(
                observed.state,
                PrMergeState::Mergeable | PrMergeState::Pending | PrMergeState::Blocked(_)
            )
        {
            return Ok(ControlFlow::Continue(false));
        }
        let verdict = blocked_verdict(
            status,
            self.checks.unsettled_polls,
            observed.pending_required,
        );
        let diagnose = conflict_rerun_failure.is_some()
            || (is_blocked_merge_state(status)
                && (matches!(verdict, BlockedVerdict::RepairChecks(_))
                    || !self.checks.unreported.failed_workflow_runs.is_empty()));
        if conflict_rerun_failure.is_none()
            && let BlockedVerdict::Stop(BlockedStopReason::CheckRefusal(reason)) = &verdict
        {
            let error = stopped(scope.pr_number, &reason.to_string());
            return Err(match reason.delivery_refusal() {
                Some(code) => hold_auto_fix_stop(error, code),
                None => error,
            });
        }
        let mut infrastructure_wait = false;
        if diagnose {
            let context = PollContext::new(&self.scope, &self.budget, &self.merge, self.mutated);
            match self.checks.ci_rerun_hold.recover(
                &context,
                self.diagnostic,
                &mut self.refresh,
                auto_fix,
                status,
                conflict_rerun_failure,
            )? {
                ControlFlow::Break(()) => return Ok(ControlFlow::Break(())),
                ControlFlow::Continue(holds) => infrastructure_wait = holds,
            }
        }
        if !infrastructure_wait {
            let deadline_ms = self.budget.deadline_ms.min(
                now_ms()?.saturating_add(self.budget.remaining_seconds().saturating_mul(1000)),
            );
            infrastructure_wait = self.recover_infrastructure(
                &InfrastructureOwner {
                    run_id: &auto_fix.run_id,
                    task_ids: &auto_fix.task_ids,
                    pull_requests: &self.scope.observation.pull_requests,
                },
                status,
                diagnose,
                deadline_ms,
            )?;
        }
        Ok(ControlFlow::Continue(infrastructure_wait))
    }
}
