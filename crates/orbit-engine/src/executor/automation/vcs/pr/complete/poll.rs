//! The PR completion poll loop, its shared steps, and its observe and
//! recovery phases. The dispatch phase is in [`super::poll_dispatch`].
//!
//! Each phase returns a typed flow outcome so the poll loop only sequences
//! phases; the hold, wait and merge state lives on [`PollDriver`] and is
//! mutated inside one phase at a time. Helpers returning [`ControlFlow`]
//! break to repoll.

use orbit_common::OrbitError;
use orbit_types::workflow::DeliveryRefusal;
use orbit_types::workflow::handoff::HandoffCandidate;
use std::ops::ControlFlow;
use std::time::Duration;

use super::absent_check_runs::AbsentCheckRunPoll;
use super::audited_refresh::adopt_audited_refresh;
use super::conflict::is_blocked_merge_state;
use super::drive::Delivery;
use super::inherited_refresh::adopt_inherited_refresh;
use super::mutation::checked_required_check_observation_failure;
use super::poll_context::PollContext;
use super::poll_state::{
    DispatchFlow, ObserveFlow, ObservedPoll, PollDriver, RecoveryFlow, RedBaseStep,
};
use super::reviewed::{ensure_pr_head_is_reviewed, landing_owed_hosted_checks, merge_wait_timeout};
use crate::context::{CompletionPollWait, HostEnvironment, Recovery, ReviewGate, RunLifecycle};
use crate::executor::automation::vcs::base::refresh::{
    self as base_refresh, BaseRefreshOwner, RefreshStep,
};
use crate::executor::automation::vcs::checks::{self, rerun_diagnostic};
use crate::executor::automation::vcs::completion_deadline::now_ms;
use crate::executor::automation::vcs::pr::auto_fix::{
    AutoFix, BlockedStopReason, BlockedVerdict, blocked_verdict, failed_no_edit_rerun,
    hold_auto_fix_stop, owed_read_wait, stopped,
};
use crate::executor::automation::vcs::pr::delivery::{
    BlockedCheckWait, checked_pr_state, hold_for_owed_hosted_checks,
};
use crate::executor::automation::vcs::pr::infrastructure::{
    self, InfrastructureOwner, InfrastructureStep,
};
use crate::executor::automation::vcs::pr::workflow_failure;
use crate::executor::automation::vcs::pr_answers::answers::{
    PullRequestStatus, read_pr_status, read_pr_status_before, read_pr_status_final,
    read_pr_status_final_before, read_pr_wait_identity,
};
use crate::executor::automation::vcs::pr_answers::{
    PendingChecksVerdict, PrMergeState, classify_pr_state, read_commit_check_runs,
};
use crate::executor::automation::vcs::remote_probe::fixed_wait as sleep;

impl<'a, H: ?Sized> PollDriver<'a, H> {
    /// The read-only view of this poll its steps share.
    pub(super) fn context(&self) -> PollContext<'_, 'a, H> {
        PollContext::new(&self.scope, &self.budget, &self.merge, self.mutated)
    }

    /// The budget-expiry error once the wait budget is spent, if any.
    fn expired(&self, base_red_reason: Option<&str>) -> Option<OrbitError> {
        if !self.budget.exhausted() {
            return None;
        }
        if let Some(reason) = base_red_reason {
            return Some(hold_auto_fix_stop(
                stopped(self.scope.pr_number, reason),
                DeliveryRefusal::BaseChecksPending,
            ));
        }
        Some(merge_wait_timeout(
            self.scope.pr_number,
            self.budget.waited_seconds,
            self.budget.max_wait_seconds,
            self.merge
                .merge_throttle
                .as_deref()
                .or(self.merge.base_race.as_deref()),
            &self.checks.unreported,
        ))
    }

    /// One owned base-refresh recovery step for `candidate`.
    fn base_refresh_step(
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
    fn refresh_blocked_base(
        &self,
        status: &PullRequestStatus,
        state: &PrMergeState,
    ) -> Result<ControlFlow<(), bool>, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment,
    {
        let unreported = &self.checks.unreported;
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
    fn conflict_red_base(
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

    /// Wait one poll interval, failing once the wait budget is spent.
    pub(super) fn wait_for_next_poll(
        &mut self,
        base_red_reason: Option<&str>,
    ) -> Result<(), OrbitError> {
        if let Some(error) = self.expired(base_red_reason) {
            return Err(error);
        }
        self.budget.sleep_poll();
        if let Some(error) = self.expired(base_red_reason) {
            return Err(error);
        }
        Ok(())
    }

    /// Offer an operator the exact candidate during a check wait. The
    /// synchronous hook returns only after the worker can poll safely again.
    fn wait_for_pending_checks(&mut self, status: &PullRequestStatus) -> Result<(), OrbitError>
    where
        H: Recovery,
    {
        let [task_id] = self.scope.task_ids else {
            return self.wait_for_next_poll(None);
        };
        let (
            Some(run_id),
            Ok(pr_number),
            Some(url),
            Some(head_branch),
            Some(head_sha),
            Some(base_branch),
        ) = (
            self.scope.run_id(),
            self.scope.pr_number.parse(),
            status.url.as_deref(),
            self.pin.head(),
            self.pin.candidate_sha(),
            self.pin.base(),
        )
        else {
            return self.wait_for_next_poll(None);
        };
        if status.number != Some(pr_number)
            || status.state.as_deref() != Some("OPEN")
            || self
                .pin
                .ensure_pinned_candidate(status, self.scope.pr_number)
                .is_err()
        {
            return self.wait_for_next_poll(None);
        }
        if self
            .merge
            .waited_pr_url
            .get_or_insert_with(|| url.to_string())
            != url
        {
            return Err(OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::EvidenceStale,
                message: format!(
                    "pull request #{pr_number} changed repository while waiting for checks"
                ),
            });
        }
        if self.scope.watch_only
            || self.merge.requested()
            || status.auto_merge_enabled != Some(false)
        {
            return self.wait_for_next_poll(None);
        }
        if let Some(error) = self.expired(None) {
            return Err(error);
        }
        self.merge.operator_merge_pending = self.scope.host.wait_for_completion_checks(
            &CompletionPollWait {
                run_id: &run_id,
                task_id,
                pr_number,
                url,
                head_branch,
                head_sha,
                base_branch,
            },
            &mut || self.budget.sleep_poll(),
        )?;
        if self.merge.operator_merge_pending {
            self.checks.pending_check_wait = None;
        }
        if let Some(error) = self.expired(None) {
            return Err(error);
        }
        Ok(())
    }

    /// Phase 1: read the PR, pin its candidate and classify its merge state.
    fn observe_poll(&mut self, status: PullRequestStatus) -> Result<ObserveFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment,
    {
        let has_failures = !checks::failed_checks(&status).is_empty();
        self.observe_rerun_head(&status, has_failures);
        adopt_audited_refresh(&self.scope, &mut self.pin, &mut self.refresh, &status);
        let reported = classify_pr_state(&status);
        if matches!(
            reported,
            PrMergeState::Merged | PrMergeState::Closed | PrMergeState::Contradictory(_)
        ) {
            if matches!(reported, PrMergeState::Merged)
                && let Some(auto_fix) = self.scope.auto_fix
            {
                self.pin
                    .ensure_candidate_identity(&status, self.scope.pr_number)?;
                adopt_inherited_refresh(
                    &self.scope,
                    auto_fix,
                    &mut self.pin,
                    &mut self.refresh,
                    &status,
                );
            }
            return Ok(ObserveFlow::Ready(Box::new(ObservedPoll {
                status,
                state: reported,
                pending_required: false,
                infrastructure_wait: false,
                base_red_reason: None,
            })));
        }
        let mut base_refresh_wait = false;
        if let Some(auto_fix) = self.scope.auto_fix {
            match self.observe_base_refresh(auto_fix, &status, has_failures)? {
                ControlFlow::Break(()) => return Ok(ObserveFlow::ContinuePoll),
                ControlFlow::Continue(waiting) => base_refresh_wait = waiting,
            }
        }
        if self.check_candidate_head(&status)?.is_break() {
            return Ok(ObserveFlow::ContinuePoll);
        }
        let state = self.checked_state(&status)?;
        if !base_refresh_wait {
            match self.refresh_blocked_base(&status, &state)? {
                ControlFlow::Break(()) => return Ok(ObserveFlow::ContinuePoll),
                ControlFlow::Continue(waiting) => base_refresh_wait = waiting,
            }
        }
        // Set only when this poll's failed checks are an inherited red base:
        // the base has not moved, or it moved to a tip that cannot prove the
        // failure fixed yet. A later poll that is no longer that hold must
        // not keep the reason.
        let base_red_reason = match self.conflict_red_base(&status, &state)? {
            ControlFlow::Break(()) => return Ok(ObserveFlow::ContinuePoll),
            ControlFlow::Continue(reason) => reason,
        };
        let pending_required = matches!(state, PrMergeState::Pending);
        Ok(ObserveFlow::Ready(Box::new(ObservedPoll {
            status,
            state,
            pending_required,
            infrastructure_wait: base_refresh_wait,
            base_red_reason,
        })))
    }

    /// Charge the time spent, note whether this poll follows a mutation,
    /// and read the pull request.
    fn read_poll_status(&mut self) -> Result<PullRequestStatus, OrbitError>
    where
        H: RunLifecycle + HostEnvironment,
    {
        self.budget.catch_up()?;
        // Every flag is set immediately before a repoll or at the end of
        // an iteration, so this covers every read made in the iteration.
        // Durable write-ahead provenance covers mutations inside it.
        self.mutated = self.merge.requested() || self.refresh.attempted();
        let scope = &self.scope;
        if self.merge.merge_requested && self.budget.max_wait_seconds == 0 {
            // A merge request was accepted: this read confirms it landed and
            // is the final pass, even with no wait budget. `gh pr view` uses
            // GraphQL, which has no delivery reserve to spend; the final-pass
            // class applies only to any Core-resource reads in the operation.
            read_pr_status_final(scope.host, scope.workspace(), scope.pr_number)
        } else if self.budget.max_wait_seconds == 0 {
            read_pr_status(scope.host, scope.workspace(), scope.pr_number)
        } else if self.merge.merge_requested || self.merge.operator_merge_pending {
            // As above, within the wait budget. `gh pr view` uses GraphQL,
            // which has no delivery reserve to spend; the final-pass class
            // applies only to any Core-resource reads in the operation.
            read_pr_status_final_before(
                scope.host,
                scope.workspace(),
                scope.pr_number,
                self.budget.deadline_ms,
            )
        } else {
            read_pr_status_before(
                scope.host,
                scope.workspace(),
                scope.pr_number,
                self.budget.deadline_ms,
            )
        }
        .map_err(|error| self.context().observation_error(error))
    }

    /// Drop a CI rerun diagnostic the head moved past, and record the head
    /// the rerun planner observes.
    fn observe_rerun_head(&mut self, status: &PullRequestStatus, has_failures: bool)
    where
        H: RunLifecycle + ReviewGate,
    {
        if self
            .diagnostic
            .as_ref()
            .is_some_and(|previous| previous.head_sha != status.head_sha || !has_failures)
        {
            *self.diagnostic = None;
        }
        if let Some(auto_fix) = self.scope.auto_fix {
            rerun_diagnostic::observe_ci_rerun_head(
                self.scope.host,
                &auto_fix.task_ids,
                &auto_fix.run_id,
                status.head_sha.as_deref(),
                has_failures,
            );
        }
    }

    /// With auto-fix: pin the candidate, adopt a verified refresh, honor a
    /// durable read wait, and recover an owned base refresh. `Continue`
    /// carries whether the base refresh waits.
    fn observe_base_refresh(
        &mut self,
        auto_fix: &AutoFix,
        status: &PullRequestStatus,
        has_failures: bool,
    ) -> Result<ControlFlow<(), bool>, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment,
    {
        let pr_number = self.scope.pr_number;
        self.pin.ensure_candidate_identity(status, pr_number)?;
        // [ORB-26860] A reserved, verified base-only refresh of the
        // candidate becomes the candidate before any head check.
        adopt_inherited_refresh(
            &self.scope,
            auto_fix,
            &mut self.pin,
            &mut self.refresh,
            status,
        );
        // Honor a durable wait before any head/base log diagnosis, including
        // conflict and resumed paths. The freshly read head was pinned above.
        if has_failures
            && let Some(head) = status.head_sha.as_deref()
            && let Some(wait_ms) = owed_read_wait(
                self.scope.host,
                auto_fix,
                pr_number,
                head,
                self.budget.observation_budget(),
            )?
        {
            sleep(Duration::from_millis(wait_ms));
            return Ok(ControlFlow::Break(()));
        }
        if self.refresh.base_candidate.is_none() {
            self.refresh.base_candidate = base_refresh::owner_candidate(
                &self.scope.host.run_settings().execution.delivery,
                self.scope.workspace(),
                self.scope.input,
                &self.pin,
                status,
            )?;
        }
        let candidate = match &self.refresh.base_candidate {
            Some(candidate) if !self.refresh.audited_adopted => candidate,
            _ => return Ok(ControlFlow::Continue(false)),
        };
        Ok(
            match self.base_refresh_step(auto_fix, candidate, status, false)? {
                RefreshStep::Changed => ControlFlow::Break(()),
                RefreshStep::Wait => ControlFlow::Continue(true),
                RefreshStep::Adopted { waiting } => {
                    if !self.refresh.base_adopted {
                        self.pin
                            .adopt_refreshed_candidate(status.head_sha.as_deref());
                    }
                    self.refresh.base_adopted = true;
                    ControlFlow::Continue(waiting)
                }
                RefreshStep::None => ControlFlow::Continue(false),
            },
        )
    }

    /// Hold an open PR's reported head to the pinned, reviewed candidate,
    /// waiting out a lagging head report.
    fn check_candidate_head(
        &mut self,
        status: &PullRequestStatus,
    ) -> Result<ControlFlow<()>, OrbitError> {
        if !matches!(
            classify_pr_state(status),
            PrMergeState::Mergeable
                | PrMergeState::Pending
                | PrMergeState::Conflict
                | PrMergeState::Blocked(_)
        ) {
            return Ok(ControlFlow::Continue(()));
        }
        let scope = &self.scope;
        self.pin
            .ensure_candidate_identity(status, scope.pr_number)?;
        if let Some(delay) = self.checks.head_lag.poll_delay(
            status,
            &self.pin,
            scope.reviewed_head_sha.as_deref(),
            scope.workspace_path,
            scope.pr_number,
            self.budget.remaining_seconds(),
        )? {
            self.budget.sleep(delay);
            return Ok(ControlFlow::Break(()));
        }
        self.pin.ensure_pinned_candidate(status, scope.pr_number)?;
        if scope.exact_review_required || !self.refresh.base_adopted {
            ensure_pr_head_is_reviewed(
                status,
                scope.pr_number,
                scope.reviewed_head_sha.as_deref(),
            )?;
        }
        Ok(ControlFlow::Continue(()))
    }

    /// Classify the merge state from the required checks, and refuse a
    /// failed workflow run the candidate owns.
    fn checked_state(&mut self, status: &PullRequestStatus) -> Result<PrMergeState, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment,
    {
        let scope = &self.scope;
        let auto_fix = scope.auto_fix;
        let pr_number = scope.pr_number;
        let state = checked_pr_state(
            scope.host,
            scope.workspace(),
            pr_number,
            status,
            if auto_fix.is_some() {
                BlockedCheckWait::AutoFix
            } else {
                BlockedCheckWait::Completion
            },
            &mut self.checks.unreported,
            self.budget.observation_budget(),
        )
        .map_err(|refusal| {
            let error = refusal.into_error(|reason| stopped(pr_number, reason));
            if auto_fix.is_some() {
                checked_required_check_observation_failure(
                    self.scope.host,
                    self.scope.input,
                    self.merge.requested(),
                    self.budget.observation_budget(),
                    error,
                )
            } else {
                self.context().observation_error(error)
            }
        })?;
        if let Some(evidence) =
            self.checks
                .unreported
                .failed_workflow_runs
                .iter()
                .find(|evidence| {
                    evidence
                        .failed_workflow_run()
                        .is_some_and(|failure| failure.candidate_owned)
                })
        {
            return Err(match auto_fix {
                Some(auto_fix) => workflow_failure::repair_failed_workflow(
                    self.scope.host,
                    auto_fix,
                    pr_number,
                    evidence,
                ),
                None => OrbitError::Execution(format!(
                    "pr_complete: failed checks: {}; the pull request stays open and the task stays in review",
                    workflow_failure::failed_workflow_diagnosis(evidence)
                )),
            });
        }
        // [ORB-34907] A before-landing review owed hosted jobs to the pull
        // request's own checks: a skipped or neutral result is not the run
        // it left to them, even where branch protection accepts it.
        Ok(hold_for_owed_hosted_checks(
            status,
            state,
            &landing_owed_hosted_checks(self.scope.input),
            &mut self.checks.unreported,
        ))
    }

    /// Phase 2: CI rerun recovery, infrastructure recovery and the hold.
    fn recover_blocked_checks(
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
                },
                status,
                diagnose,
                deadline_ms,
            )?;
        }
        Ok(ControlFlow::Continue(infrastructure_wait))
    }

    /// [ORB-23812] Re-trigger, once per head, the checks of a published head
    /// the forge started no workflow run and no required check run for, or
    /// hold once that re-trigger produced none. A workflow run in any state
    /// keeps the ordinary wait [ORB-24457].
    fn recover_absent_check_runs(&mut self, observed: &ObservedPoll) -> Result<(), OrbitError>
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

    /// A commit's check runs can only justify another wait while the PR is
    /// still open on the same candidate. They cannot report a merge, closure
    /// or retargeting, even if the original check never finishes.
    fn poll_pending_check_runs(&mut self) -> Result<Option<PullRequestStatus>, OrbitError>
    where
        H: RunLifecycle + HostEnvironment,
    {
        let Some(target) = self.checks.pending_check_wait.as_ref() else {
            return Ok(None);
        };
        self.budget.catch_up()?;
        self.mutated = self.merge.requested() || self.refresh.attempted();
        let scope = &self.scope;
        let status = read_pr_wait_identity(
            scope.host,
            scope.workspace(),
            scope.pr_number,
            self.budget.deadline_ms,
        )
        .map_err(|error| self.context().observation_error(error))?;
        if status.state.as_deref() != Some("OPEN")
            || status.merged_at.is_some()
            || status.head_sha.as_deref() != Some(&target.head_sha)
            || self
                .pin
                .ensure_candidate_identity(&status, scope.pr_number)
                .is_err()
        {
            return Ok(None);
        }
        match read_commit_check_runs(
            scope.host,
            scope.workspace(),
            &target.head_sha,
            self.budget.observation_budget(),
        ) {
            Ok(runs) if matches!(target.assess(&runs), PendingChecksVerdict::Pending) => {
                Ok(Some(status))
            }
            Ok(_) => Ok(None),
            Err(error)
                if error.private_vcs_failure().is_some_and(|failure| {
                    failure.class == orbit_common::PrivateVcsFailureClass::TransientObservation
                        || failure.read_throttle.is_some()
                }) || matches!(
                    error,
                    OrbitError::DeliveryRefused {
                        refusal: DeliveryRefusal::CompletionBudgetExpired,
                        ..
                    }
                ) =>
            {
                Err(self.context().observation_error(error))
            }
            Err(error) => {
                tracing::warn!(
                    pr_number = scope.pr_number,
                    head = %target.head_sha,
                    %error,
                    "pr_complete: pending check-runs read fell back to full PR status"
                );
                Ok(None)
            }
        }
    }

    /// Run the poll loop until a phase delivers or fails.
    pub(super) fn run(mut self) -> Result<Delivery, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery,
    {
        loop {
            if let Some(status) = self.poll_pending_check_runs()? {
                self.wait_for_pending_checks(&status)?;
                continue;
            }
            let status = self.read_poll_status()?;
            if self.merge.operator_merge_pending
                && !matches!(
                    classify_pr_state(&status),
                    PrMergeState::Merged | PrMergeState::Closed | PrMergeState::Contradictory(_)
                )
            {
                self.pin
                    .ensure_pinned_candidate(&status, self.scope.pr_number)?;
                self.wait_for_next_poll(None)?;
                continue;
            }
            let mut observed = match self.observe_poll(status)? {
                ObserveFlow::ContinuePoll => continue,
                ObserveFlow::Ready(observed) => *observed,
            };
            match self.recover_blocked_checks(&mut observed)? {
                RecoveryFlow::ContinuePoll => continue,
                RecoveryFlow::Ready => {}
            }
            self.recover_absent_check_runs(&observed)?;
            let next_pending_wait = (!observed.infrastructure_wait
                && observed.base_red_reason.is_none()
                && !self.merge.requested()
                && !self.checks.unreported.no_required_check_run()
                && self.budget.max_wait_seconds > 0
                && matches!(observed.state, PrMergeState::Pending))
            .then(|| {
                let owed = landing_owed_hosted_checks(self.scope.input);
                self.checks
                    .unreported
                    .pending_check_target(&observed.status, &owed)
            })
            .flatten();
            match self.dispatch_state(observed)? {
                DispatchFlow::ContinuePoll => {
                    self.checks.pending_check_wait = None;
                    continue;
                }
                DispatchFlow::Deliver(delivery) => return Ok(*delivery),
                DispatchFlow::WaitForChecks(status) => {
                    self.checks.pending_check_wait = (!self.merge.requested())
                        .then_some(next_pending_wait)
                        .flatten();
                    self.wait_for_pending_checks(&status)?;
                }
                DispatchFlow::WaitPoll(base_red_reason) => {
                    self.checks.pending_check_wait = None;
                    self.wait_for_next_poll(base_red_reason.as_deref())?;
                }
            }
        }
    }
}
