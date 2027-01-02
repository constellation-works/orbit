//! The poll loop entry, observation, status checks and wait steps.

use orbit_common::OrbitError;
use orbit_types::workflow::DeliveryRefusal;
use std::ops::ControlFlow;
use std::time::Duration;

use super::context::PollContext;
use super::red_base_watch::{HoldPoll, RedBaseHold};
use super::state::{DispatchFlow, ObserveFlow, ObservedPoll, PollDriver, RecoveryFlow};
use crate::context::retry_wait::fixed_wait as sleep;
use crate::context::{CompletionPollWait, HostEnvironment, Recovery, ReviewGate, RunLifecycle};
use crate::executor::automation::vcs::checks::{self, rerun_diagnostic};
use crate::executor::automation::vcs::delivery::auto_fix::{
    AutoFix, hold_auto_fix_stop, owed_read_wait, stopped,
};
use crate::executor::automation::vcs::delivery::base::refresh::{
    self as base_refresh, RefreshStep,
};
use crate::executor::automation::vcs::delivery::complete::audited_refresh::adopt_audited_refresh;
use crate::executor::automation::vcs::delivery::complete::drive::Delivery;
use crate::executor::automation::vcs::delivery::complete::inherited_refresh;
use crate::executor::automation::vcs::delivery::complete::mutation;
use crate::executor::automation::vcs::delivery::complete::reviewed::{
    ensure_pr_head_is_reviewed, landing_owed_hosted_checks, merge_wait_timeout,
};
use crate::executor::automation::vcs::delivery::gate::{
    BlockedCheckWait, checked_pr_state, hold_for_owed_hosted_checks,
};
use crate::executor::automation::vcs::delivery::poll_cadence::PendingPollObservation;
use crate::executor::automation::vcs::delivery::workflow_failure;
use crate::executor::automation::vcs::operations::completion_deadline::now_ms;
use crate::executor::automation::vcs::pr::StatusQuery;
use crate::executor::automation::vcs::pr::answer::PullRequestStatus;
use crate::executor::automation::vcs::pr::{
    PendingChecksVerdict, PrMergeState, classify_pr_state, read_commit_check_runs,
};

impl<'a, H: ?Sized> PollDriver<'a, H> {
    /// The read-only view of this poll its steps share.
    pub(in crate::executor::automation::vcs::delivery::complete) fn context(
        &self,
    ) -> PollContext<'_, 'a, H> {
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

    /// Wait one poll interval, failing once the wait budget is spent.
    pub(in crate::executor::automation::vcs::delivery::complete) fn wait_for_next_poll(
        &mut self,
        base_red_reason: Option<&str>,
    ) -> Result<(), OrbitError> {
        self.wait_unless_changed(base_red_reason, None)
    }

    /// [`Self::wait_for_next_poll`], waiting longer while `seen` stays what
    /// the previous poll saw.
    fn wait_unless_changed(
        &mut self,
        base_red_reason: Option<&str>,
        seen: Option<&PendingPollObservation>,
    ) -> Result<(), OrbitError> {
        if let Some(error) = self.expired(base_red_reason) {
            return Err(error);
        }
        // The reread cap only applies while the completion can still read in
        // full. A reread at or past the deadline is no cap: a capped sleep is
        // cut short of the deadline, so a sub-second cut can never land on the
        // deadline with its last partial second uncharged.
        let limit_ms = match (base_red_reason, self.checks.red_base_hold.as_ref()) {
            (Some(_), Some(hold)) if hold.reread_at_ms() < self.budget.deadline_ms => {
                Some(hold.reread_at_ms().saturating_sub(now_ms()?))
            }
            _ => None,
        };
        self.budget.sleep_unless_changed(seen, limit_ms);
        if let Some(error) = self.expired(base_red_reason) {
            return Err(error);
        }
        Ok(())
    }

    /// Offer an operator the exact candidate during a check wait. The
    /// synchronous hook returns only after the worker can poll safely again.
    fn wait_for_pending_checks(
        &mut self,
        status: &PullRequestStatus,
        seen: Option<&PendingPollObservation>,
    ) -> Result<(), OrbitError>
    where
        H: Recovery,
    {
        let [task_id] = self.scope.task_ids else {
            return self.wait_unless_changed(None, seen);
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
            return self.wait_unless_changed(None, seen);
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
                cause: None,
                refusal: DeliveryRefusal::EvidenceStale,
                message: format!(
                    "pull request #{pr_number} changed repository while waiting for checks"
                ),
            });
        }
        if self.merge.requested() {
            return self.wait_for_next_poll(None);
        }
        if self.scope.watch_only || status.auto_merge_enabled != Some(false) {
            return self.wait_unless_changed(None, seen);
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
            &mut || self.budget.sleep_unless_changed(seen, None),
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
                inherited_refresh::adopt_inherited_refresh(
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
        H: RunLifecycle,
    {
        self.budget.catch_up()?;
        // Every flag is set immediately before a repoll or at the end of
        // an iteration, so this covers every read made in the iteration.
        // Durable write-ahead provenance covers mutations inside it.
        self.mutated = self.merge.requested() || self.refresh.attempted();
        let scope = &self.scope;
        let deadline_ms = self.budget.observation_budget();
        // An accepted merge always gets its confirming read. An operator
        // request uses the final pass only within a nonzero wait budget.
        let final_pass = self.merge.merge_requested
            || (deadline_ms.is_some() && self.merge.operator_merge_pending);
        scope
            .observation
            .pull_requests
            .status(StatusQuery {
                workspace: scope.workspace(),
                number: scope.pr_number,
                deadline_ms,
                final_pass,
            })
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
        inherited_refresh::adopt_inherited_refresh(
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
            &scope.observation.checkout,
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
            &scope.observation.pull_requests,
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
                mutation::checked_required_check_observation_failure(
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

    /// A commit's check runs can only justify another wait while the PR is
    /// still open on the same candidate. They cannot report a merge, closure
    /// or retargeting, even if the original check never finishes.
    fn poll_pending_check_runs(
        &mut self,
    ) -> Result<Option<(PullRequestStatus, PendingPollObservation)>, OrbitError>
    where
        H: RunLifecycle + HostEnvironment,
    {
        let Some(target) = self.checks.pending_check_wait.as_ref() else {
            return Ok(None);
        };
        self.budget.catch_up()?;
        self.mutated = self.merge.requested() || self.refresh.attempted();
        let scope = &self.scope;
        let status = scope
            .observation
            .pull_requests
            .wait_identity(scope.workspace(), scope.pr_number, self.budget.deadline_ms)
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
            &scope.observation.pull_requests,
            scope.workspace(),
            &target.head_sha,
            self.budget.observation_budget(),
        ) {
            Ok(runs) if matches!(target.assess(&runs), PendingChecksVerdict::Pending) => {
                let seen = PendingPollObservation::from_check_runs(&target.head_sha, &runs);
                Ok(Some((status, seen)))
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
    pub(in crate::executor::automation::vcs::delivery::complete) fn run(
        mut self,
    ) -> Result<Delivery, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery,
    {
        loop {
            if let Some((status, seen)) = self.poll_pending_check_runs()? {
                self.wait_for_pending_checks(&status, Some(&seen))?;
                continue;
            }
            let (status, sight) = match self.poll_red_base_hold()? {
                HoldPoll::Unchanged { reason, seen } => {
                    self.wait_unless_changed(Some(&reason), Some(&seen))?;
                    continue;
                }
                HoldPoll::ReadFull { status, sight } => {
                    self.checks.red_base_hold = None;
                    let status = match status {
                        Some(status) => *status,
                        None => self.read_poll_status()?,
                    };
                    (status, sight)
                }
                HoldPoll::Inactive => {
                    let status = self.read_poll_status()?;
                    if self.merge.operator_merge_pending
                        && !matches!(
                            classify_pr_state(&status),
                            PrMergeState::Merged
                                | PrMergeState::Closed
                                | PrMergeState::Contradictory(_)
                        )
                    {
                        self.pin
                            .ensure_pinned_candidate(&status, self.scope.pr_number)?;
                        self.wait_for_next_poll(None)?;
                        continue;
                    }
                    // Look before the full read, so the evidence is never older
                    // than the sight a later poll compares with.
                    let sight = self.red_base_sight(&status);
                    if let Some((reason, seen)) =
                        self.unchanged_red_base(&status, sight.as_ref())?
                    {
                        self.wait_unless_changed(Some(&reason), Some(&seen))?;
                        continue;
                    }
                    self.checks.red_base_hold = None;
                    (status, sight)
                }
            };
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
            let hold_observation = sight.as_ref().map(|sight| {
                PendingPollObservation::from_status(&observed.status, Some(sight.tip.clone()), &[])
            });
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
                    self.wait_for_pending_checks(&status, None)?;
                }
                DispatchFlow::WaitForLeader(hold) => {
                    let reason = hold.reason();
                    self.checks.pending_check_wait = None;
                    self.checks.red_base_hold = Some(RedBaseHold::new(
                        reason.clone(),
                        Some(hold.leader),
                        sight,
                        hold_observation,
                    )?);
                    self.wait_for_next_poll(Some(&reason))?;
                }
                DispatchFlow::WaitPoll(base_red_reason) => {
                    self.checks.pending_check_wait = None;
                    self.checks.red_base_hold = base_red_reason
                        .clone()
                        .map(|reason| RedBaseHold::new(reason, None, sight, hold_observation))
                        .transpose()?;
                    self.wait_for_next_poll(base_red_reason.as_deref())?;
                }
            }
        }
    }
}
