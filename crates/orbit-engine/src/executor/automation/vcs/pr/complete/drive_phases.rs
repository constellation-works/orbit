//! Named phases of the PR completion poll loop, split from `drive.rs`.
//!
//! Each phase returns a typed flow outcome so the poll loop only sequences
//! phases; hold, wait and merge state lives on [`PollDriver`] and is mutated
//! inside one phase at a time.

use orbit_common::OrbitError;
use orbit_types::workflow::handoff::HandoffCandidate;
use orbit_types::workflow::{DeliveryRefusal, PrAutoFixBaseRed};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

use super::super::super::completion_hold::CompletionHoldCheck;
use super::super::super::remote_probe::fixed_wait as sleep;
use super::super::answers::{PullRequestStatus, read_pr_status, read_pr_status_before};
use super::super::auto_fix::{
    self, AutoFix, AutoFixPull, BlockedStopReason, BlockedVerdict, CiRerunRecovery,
    blocked_verdict, defer_throttled_read, hold_auto_fix_stop, owed_read_wait, red_base_wait,
    stopped,
};
use super::super::delivery::{
    BlockedCheckWait, DeliveryPin, PrMergeState, UnreportedChecks, checked_pr_state,
    classify_pr_state,
};
use super::super::head_lag::HeadLag;
use super::super::merge::PermittedMerge;
use super::absent_check_runs::{AbsentCheckRunPoll, AbsentCheckRuns};
use super::ci_rerun_hold::{CiRerunHold, CiRerunHoldStep, CiRerunRecoveryOutcome};
use super::conflict::is_blocked_merge_state;
use super::drive::Delivery;
use super::inherited_refresh::RerunFailureStep;
use super::mutation::{checked_required_check_observation_failure, observation_failure};
use super::reviewed::{ensure_pr_head_is_reviewed, merge_wait_timeout};
use crate::context::{
    HostEnvironment, Recovery, ReviewGate, RunLifecycle, RuntimeHostProcessEnvironment,
};
use crate::executor::automation::input::input_string_field;

/// One observed poll: the PR status and the state derived from it.
pub(super) struct ObservedPoll {
    pub(super) status: PullRequestStatus,
    pub(super) state: PrMergeState,
    pub(super) pending_required: bool,
    pub(super) infrastructure_wait: bool,
    pub(super) base_red_reason: Option<String>,
}

/// Outcome of the observe phase.
pub(super) enum ObserveFlow {
    ContinuePoll,
    Ready(Box<ObservedPoll>),
}

/// Outcome of the recovery phase.
pub(super) enum RecoveryFlow {
    ContinuePoll,
    Ready,
}

/// Outcome of the dispatch phase.
pub(super) enum DispatchFlow {
    ContinuePoll,
    Deliver(Box<Delivery>),
    WaitPoll(Option<String>),
}

/// Outcome of the shared red-base step.
pub(super) enum RedBaseStep {
    /// The evidence read was throttled; the caller repolls.
    Deferred,
    /// The failure is inherited from the base; wait with this reason.
    Red(String),
    /// No red-base hold; the caller continues its ordinary path.
    Clear,
}

/// Mutable poll state shared by the phases, owned by one driver.
pub(super) struct PollDriver<'a, H: ?Sized> {
    pub(super) host: &'a H,
    pub(super) input: &'a Value,
    pub(super) workspace_path: &'a str,
    pub(super) pr_number: &'a str,
    pub(super) task_ids: &'a [String],
    pub(super) auto_fix: Option<&'a AutoFix>,
    pub(super) diagnostic:
        &'a mut Option<super::super::super::checks::rerun_diagnostic::CiRerunDiagnostic>,
    pub(super) max_wait_seconds: u64,
    pub(super) poll_interval_seconds: u64,
    pub(super) completion_started_ms: u64,
    pub(super) completion_deadline_ms: u64,
    pub(super) waited_seconds: u64,
    pub(super) waited_before: u64,
    pub(super) observation_budget: Option<u64>,
    pub(super) pin: DeliveryPin,
    pub(super) head_lag: HeadLag,
    pub(super) base_candidate: Option<HandoffCandidate>,
    pub(super) base_adopted: bool,
    /// An exact audit trail and clean merge history already established the
    /// candidate. A prior CI-emission reservation describes the old head.
    pub(super) audited_refresh_adopted: bool,
    pub(super) reviewed_head_sha: Option<String>,
    pub(super) exact_review_required: bool,
    pub(super) watch_only: bool,
    pub(super) unsettled_polls: u32,
    pub(super) unreported: UnreportedChecks,
    pub(super) ci_rerun_hold: CiRerunHold,
    pub(super) absent_check_runs: AbsentCheckRuns,
    pub(super) auto_merge_requested: bool,
    pub(super) merge_requested: bool,
    pub(super) requested_landed_commit: Option<String>,
    pub(super) conflict_refresh_attempted: bool,
    pub(super) landed_refresh_attempted: bool,
    /// [ORB-26860] This completion refreshed a base-inherited failure's head.
    pub(super) inherited_refresh_attempted: bool,
    pub(super) merge_capabilities: Option<PermittedMerge>,
    pub(super) base_modified_refusals: u32,
    pub(super) base_race: Option<String>,
    pub(super) mutated: bool,
    pub(super) hold_check: Option<CompletionHoldCheck>,
    pub(super) hold_cleared_candidate: Option<String>,
}

impl<H: ?Sized> PollDriver<'_, H> {
    /// Whether this completion invocation already sent a merge or auto-merge
    /// request to the forge (distinct from local rebases/branch refreshes).
    pub(super) fn merge_mutated(&self) -> bool {
        self.merge_requested || self.auto_merge_requested
    }

    /// Re-evaluate `completion.hold` against the actual candidate that
    /// would reach a merge request [ORB-23445]. Repairs adopted or
    /// published before the loop, local repairs, base/conflict refreshes
    /// and landed repairs all move `pin` (or the reported head) past the
    /// originally published head the pre-drive check evaluated; every
    /// such candidate passes through a merge dispatch, so checking there
    /// covers each refresh. A candidate already cleared is not re-diffed
    /// until it changes.
    pub(super) fn completion_hold_for_candidate(
        &mut self,
        candidate: Option<&str>,
    ) -> Result<Option<Delivery>, OrbitError>
    where
        H: RuntimeHostProcessEnvironment,
    {
        let Some(check) = &self.hold_check else {
            return Ok(None);
        };
        if candidate.is_some() && self.hold_cleared_candidate.as_deref() == candidate {
            return Ok(None);
        }
        let hold = check.evaluate(
            &self.host.process_env(),
            Path::new(self.workspace_path),
            input_string_field(self.input, "base").as_deref(),
            super::super::super::super::input::input_string_field(self.input, "base_sync")
                .as_deref()
                == Some("local"),
            candidate,
        )?;
        match hold {
            Some(hold) => Ok(Some(Delivery::Held(hold))),
            None => {
                self.hold_cleared_candidate = candidate.map(ToOwned::to_owned);
                Ok(None)
            }
        }
    }

    /// Defer a throttled read, sleep for its wait, and signal the caller
    /// to repoll with its own flow enum.
    pub(super) fn repoll_after_throttled_read(
        &self,
        auto_fix: &AutoFix,
        deferred: &super::super::super::checks::DeferredLogRead,
    ) -> Result<(), OrbitError>
    where
        H: RunLifecycle,
    {
        let wait_ms = defer_throttled_read(
            self.host,
            auto_fix,
            self.pr_number,
            deferred,
            self.observation_budget,
            self.mutated,
        )?;
        sleep(Duration::from_millis(wait_ms));
        Ok(())
    }

    /// The shared red-base step: classify `failed` against the base,
    /// record an inherited hold, and defer a throttled read for a repoll.
    pub(super) fn red_base_step(
        &self,
        auto_fix: &AutoFix,
        status: &PullRequestStatus,
        failed: &[(Option<String>, String)],
    ) -> Result<RedBaseStep, OrbitError>
    where
        H: RunLifecycle + HostEnvironment + RuntimeHostProcessEnvironment,
    {
        let reason = match red_base_wait(
            self.host,
            AutoFixPull {
                auto_fix,
                input: self.input,
                workspace_path: self.workspace_path,
                pr_number: self.pr_number,
                status,
            },
            failed,
            self.observation_budget,
        ) {
            Ok(reason) => reason,
            Err(deferred) => {
                self.repoll_after_throttled_read(auto_fix, &deferred)?;
                return Ok(RedBaseStep::Deferred);
            }
        };
        let Some((reason, evidence)) = reason else {
            return Ok(RedBaseStep::Clear);
        };
        let mut record = evidence.unwrap_or(PrAutoFixBaseRed::for_failed_head(
            status
                .head_sha
                .clone()
                .ok_or_else(|| stopped(self.pr_number, "missing failed head"))?,
            reason.clone(),
        ));
        if record.landed_base.is_none()
            && let Some(base) = input_string_field(self.input, "base")
            && let Ok((_, branch, tip)) = auto_fix::resolve_base(
                self.host,
                Path::new(self.workspace_path),
                self.input,
                &base,
                None,
            )
        {
            record.landed_base = Some(tip);
            record.base_branch = Some(branch);
        }
        auto_fix::record_base_red(self.host, auto_fix, &record)?;
        Ok(RedBaseStep::Red(reason))
    }

    /// The budget-expiry error once the wait budget is spent, if any.
    fn expired(&self, base_red_reason: Option<&str>) -> Option<OrbitError> {
        if self.waited_seconds < self.max_wait_seconds {
            return None;
        }
        if let Some(reason) = base_red_reason {
            return Some(hold_auto_fix_stop(
                stopped(self.pr_number, reason),
                DeliveryRefusal::BaseChecksPending,
            ));
        }
        Some(merge_wait_timeout(
            self.pr_number,
            self.waited_seconds,
            self.max_wait_seconds,
            self.base_race.as_deref(),
            &self.unreported,
        ))
    }

    /// Phase 3: act on the classified merge state.
    pub(super) fn wait_for_next_poll(
        &mut self,
        base_red_reason: Option<&str>,
    ) -> Result<(), OrbitError> {
        if let Some(error) = self.expired(base_red_reason) {
            return Err(error);
        }
        let remaining_seconds = self.max_wait_seconds.saturating_sub(self.waited_seconds);
        let sleep_seconds = self.poll_interval_seconds.min(remaining_seconds);
        sleep(Duration::from_secs(sleep_seconds));
        self.waited_seconds = self.waited_seconds.saturating_add(sleep_seconds);
        if let Some(error) = self.expired(base_red_reason) {
            return Err(error);
        }
        Ok(())
    }

    /// Phase 1: read the PR, pin its candidate and classify its merge state.
    fn observe_poll(&mut self) -> Result<ObserveFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + RuntimeHostProcessEnvironment,
    {
        let host = self.host;
        let input = self.input;
        let workspace_path = self.workspace_path;
        let pr_number = self.pr_number;
        let auto_fix = self.auto_fix;
        let max_wait_seconds = self.max_wait_seconds;
        let completion_started_ms = self.completion_started_ms;
        let completion_deadline_ms = self.completion_deadline_ms;
        let observation_budget = self.observation_budget;
        let elapsed_seconds = super::super::super::completion_deadline::now_ms()?
            .saturating_sub(completion_started_ms)
            / 1000;
        self.waited_seconds = self
            .waited_seconds
            .max(self.waited_before.saturating_add(elapsed_seconds));
        // Every flag is set immediately before a `continue` or at the end of
        // an iteration, so this covers every read made in the iteration.
        // Durable write-ahead provenance covers mutations inside it.
        let merge_mutated = self.merge_mutated();
        let mutated = merge_mutated
            || self.conflict_refresh_attempted
            || self.landed_refresh_attempted
            || self.inherited_refresh_attempted;
        self.mutated = mutated;
        let observed =
            |error| observation_failure(host, input, merge_mutated, observation_budget, error);
        let status = if max_wait_seconds == 0 {
            read_pr_status(host, Path::new(workspace_path), pr_number)
        } else {
            read_pr_status_before(
                host,
                Path::new(workspace_path),
                pr_number,
                completion_deadline_ms,
            )
        }
        .map_err(observed)?;
        let has_failures = !super::super::super::checks::failed_checks(&status).is_empty();
        if self
            .diagnostic
            .as_ref()
            .is_some_and(|previous| previous.head_sha != status.head_sha || !has_failures)
        {
            *self.diagnostic = None;
        }
        if let Some(auto_fix) = auto_fix {
            super::super::super::checks::rerun_diagnostic::observe_ci_rerun_head(
                host,
                &auto_fix.task_ids,
                &auto_fix.run_id,
                status.head_sha.as_deref(),
                has_failures,
            );
        }
        let mut state = classify_pr_state(&status);
        let mut base_refresh_wait = false;
        self.adopt_audited_refresh(&status);
        if let Some(auto_fix) = auto_fix {
            self.pin.ensure_candidate_identity(&status, pr_number)?;
            // [ORB-26860] A reserved, verified base-only refresh of the
            // candidate becomes the candidate before any head check.
            self.adopt_inherited_refresh(auto_fix, &status);
            // Honor a durable wait before any head/base log diagnosis, including
            // conflict and resumed paths. The freshly read head was pinned above.
            if has_failures
                && let Some(head) = status.head_sha.as_deref()
                && let Some(wait_ms) =
                    owed_read_wait(host, auto_fix, pr_number, head, observation_budget)?
            {
                sleep(Duration::from_millis(wait_ms));
                return Ok(ObserveFlow::ContinuePoll);
            }
            if self.base_candidate.is_none() {
                self.base_candidate = super::super::super::base::refresh::owner_candidate(
                    &self.host.process_env(),
                    Path::new(workspace_path),
                    input,
                    &self.pin,
                    &status,
                )?;
            }
            if !self.audited_refresh_adopted
                && let Some(candidate) = &self.base_candidate
            {
                match super::super::super::base::refresh::recover(
                    host,
                    crate::executor::automation::vcs::base::refresh::BaseRefreshOwner {
                        workspace: Path::new(workspace_path),
                        tasks: &auto_fix.task_ids,
                        execution: &auto_fix.run_id,
                        candidate,
                        handoff_id: None,
                    },
                    &status,
                    completion_deadline_ms,
                    false,
                )
                .map_err(observed)?
                {
                    super::super::super::base::refresh::RefreshStep::Changed => {
                        return Ok(ObserveFlow::ContinuePoll);
                    }
                    super::super::super::base::refresh::RefreshStep::Wait => {
                        base_refresh_wait = true
                    }
                    super::super::super::base::refresh::RefreshStep::Adopted { waiting } => {
                        if !self.base_adopted {
                            self.pin
                                .adopt_refreshed_candidate(status.head_sha.as_deref());
                        }
                        self.base_adopted = true;
                        base_refresh_wait = waiting;
                    }
                    super::super::super::base::refresh::RefreshStep::None => {}
                }
            }
        }
        if matches!(
            state,
            PrMergeState::Mergeable
                | PrMergeState::Pending
                | PrMergeState::Conflict
                | PrMergeState::Blocked(_)
        ) {
            self.pin.ensure_candidate_identity(&status, pr_number)?;
            if let Some(delay) = self.head_lag.poll_delay(
                &status,
                &self.pin,
                self.reviewed_head_sha.as_deref(),
                workspace_path,
                pr_number,
                max_wait_seconds.saturating_sub(self.waited_seconds),
            )? {
                sleep(Duration::from_secs(delay));
                self.waited_seconds = self.waited_seconds.saturating_add(delay);
                return Ok(ObserveFlow::ContinuePoll);
            }
            self.pin.ensure_pinned_candidate(&status, pr_number)?;
            if self.exact_review_required || !self.base_adopted {
                ensure_pr_head_is_reviewed(&status, pr_number, self.reviewed_head_sha.as_deref())?;
            }
        }
        state = checked_pr_state(
            host,
            Path::new(workspace_path),
            pr_number,
            &status,
            if auto_fix.is_some() {
                BlockedCheckWait::AutoFix
            } else {
                BlockedCheckWait::Completion
            },
            &mut self.unreported,
            (max_wait_seconds > 0).then_some(completion_deadline_ms),
        )
        .map_err(|refusal| {
            let error = refusal.into_error(|reason| stopped(pr_number, reason));
            if auto_fix.is_some() {
                checked_required_check_observation_failure(
                    host,
                    input,
                    merge_mutated,
                    observation_budget,
                    error,
                )
            } else {
                observed(error)
            }
        })?;
        if let Some(evidence) = self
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
                Some(auto_fix) => super::super::workflow_failure::repair_failed_workflow(
                    host, auto_fix, pr_number, evidence,
                ),
                None => OrbitError::Execution(format!(
                    "pr_complete: failed checks: {}; the pull request stays open and the task stays in review",
                    super::super::workflow_failure::failed_workflow_diagnosis(evidence)
                )),
            });
        }
        if !base_refresh_wait
            && self.unreported.failed_workflow_runs.is_empty()
            && !self.base_adopted
            && (matches!(state, PrMergeState::Blocked(_))
                || self.unreported.awaiting_policy_checks())
            && let (Some(auto_fix), Some(candidate)) = (auto_fix, self.base_candidate.as_ref())
        {
            match super::super::super::base::refresh::recover(
                host,
                crate::executor::automation::vcs::base::refresh::BaseRefreshOwner {
                    workspace: Path::new(workspace_path),
                    tasks: &auto_fix.task_ids,
                    execution: &auto_fix.run_id,
                    candidate,
                    handoff_id: None,
                },
                &status,
                completion_deadline_ms,
                true,
            )
            .map_err(observed)?
            {
                super::super::super::base::refresh::RefreshStep::Changed => {
                    return Ok(ObserveFlow::ContinuePoll);
                }
                super::super::super::base::refresh::RefreshStep::Wait
                | super::super::super::base::refresh::RefreshStep::Adopted { waiting: true } => {
                    base_refresh_wait = true
                }
                _ => {}
            }
        }
        let pending_required = matches!(state, PrMergeState::Pending);
        let infrastructure_wait = base_refresh_wait;
        // Set only when this poll's failed checks are an inherited red base:
        // the base has not moved, or it moved to a tip that cannot prove the
        // failure fixed yet. A later poll that is no longer that hold must
        // not keep the reason.
        let mut base_red_reason: Option<String> = None;
        // A conflicting PR can still carry an inherited or base-suspect
        // check failure. Decide that hold before admitting a rebase repair.
        if matches!(state, PrMergeState::Conflict)
            && let Some(auto_fix) = auto_fix
        {
            let failed = super::super::super::checks::failed_checks(&status);
            if !failed.is_empty() {
                match self.red_base_step(auto_fix, &status, &failed)? {
                    RedBaseStep::Deferred => return Ok(ObserveFlow::ContinuePoll),
                    RedBaseStep::Red(reason) => base_red_reason = Some(reason),
                    RedBaseStep::Clear => {}
                }
            }
        }
        Ok(ObserveFlow::Ready(Box::new(ObservedPoll {
            status,
            state,
            pending_required,
            infrastructure_wait,
            base_red_reason,
        })))
    }

    /// Phase 2: CI rerun recovery, infrastructure recovery and the hold.
    fn recover_blocked_checks(
        &mut self,
        observed_poll: &mut ObservedPoll,
    ) -> Result<RecoveryFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + RuntimeHostProcessEnvironment,
    {
        let host = self.host;
        let input = self.input;
        let workspace_path = self.workspace_path;
        let pr_number = self.pr_number;
        let auto_fix = self.auto_fix;
        let completion_deadline_ms = self.completion_deadline_ms;
        let observation_budget = self.observation_budget;
        let merge_mutated = self.merge_mutated();
        let observed =
            |error| observation_failure(host, input, merge_mutated, observation_budget, error);
        let status = &observed_poll.status;
        let pending_required = observed_poll.pending_required;
        let base_refresh_wait = observed_poll.infrastructure_wait;
        let mut infrastructure_wait = base_refresh_wait;
        // [ORB-27076] The forge can report DIRTY once the base lands a
        // conflicting edit after the no-edit rerun was sent on a BLOCKED head.
        // The rerun's failed result is still the base-inherited evidence, so
        // that conflicting PR takes the refresh-or-hold step below; one
        // without that evidence keeps the ordinary conflict route.
        let conflict_rerun_failure = match auto_fix {
            Some(auto_fix)
                if matches!(observed_poll.state, PrMergeState::Conflict)
                    && !base_refresh_wait
                    && observed_poll.base_red_reason.is_none() =>
            {
                super::super::auto_fix::failed_no_edit_rerun(
                    host,
                    auto_fix,
                    input,
                    workspace_path,
                    pr_number,
                    status,
                    completion_deadline_ms,
                )
            }
            _ => None,
        };
        if let Some(auto_fix) = auto_fix
            && !base_refresh_wait
            && (conflict_rerun_failure.is_some()
                || matches!(
                    observed_poll.state,
                    PrMergeState::Mergeable | PrMergeState::Pending | PrMergeState::Blocked(_)
                ))
        {
            let verdict = blocked_verdict(status, self.unsettled_polls, pending_required);
            let diagnose = conflict_rerun_failure.is_some()
                || (is_blocked_merge_state(status)
                    && (matches!(verdict, BlockedVerdict::RepairChecks(_))
                        || !self.unreported.failed_workflow_runs.is_empty()));
            if conflict_rerun_failure.is_none()
                && let BlockedVerdict::Stop(BlockedStopReason::CheckRefusal(reason)) = &verdict
            {
                let error = stopped(pr_number, &reason.to_string());
                return Err(match reason.delivery_refusal() {
                    Some(code) => hold_auto_fix_stop(error, code),
                    None => error,
                });
            }
            if diagnose {
                let retry = match conflict_rerun_failure {
                    Some(reason) => Ok(CiRerunRecovery::NoEditRerunFailed(reason)),
                    None => super::super::auto_fix::recover_ci_rerun(
                        host,
                        AutoFixPull {
                            auto_fix,
                            input,
                            workspace_path,
                            pr_number,
                            status,
                        },
                        completion_deadline_ms,
                        true,
                        &mut *self.diagnostic,
                    ),
                };
                // [ORB-26860] The no-edit rerun failed again: refresh a
                // base-inherited failure's head once, or hold.
                let retry = match retry {
                    Ok(CiRerunRecovery::NoEditRerunFailed(reason)) => {
                        match self.refresh_after_failed_rerun(auto_fix, status, &reason)? {
                            RerunFailureStep::Repoll => return Ok(RecoveryFlow::ContinuePoll),
                            RerunFailureStep::Hold(reason) => Ok(CiRerunRecovery::Held {
                                refusal: DeliveryRefusal::RepairDispatched,
                                reason,
                            }),
                        }
                    }
                    other => other,
                };
                let waited_seconds = self.waited_seconds;
                let last_poll = waited_seconds.saturating_add(self.poll_interval_seconds)
                    >= self.max_wait_seconds;
                let outcome = match &retry {
                    Ok(CiRerunRecovery::BackingOff(reason)) => {
                        CiRerunRecoveryOutcome::BackingOff(reason.as_str())
                    }
                    Ok(
                        CiRerunRecovery::Waiting(reason) | CiRerunRecovery::ReservedWaiting(reason),
                    ) => CiRerunRecoveryOutcome::Waiting(reason.as_str()),
                    Ok(CiRerunRecovery::Retried) => CiRerunRecoveryOutcome::Retried,
                    Ok(CiRerunRecovery::NotEligible) => CiRerunRecoveryOutcome::NotEligible,
                    Ok(CiRerunRecovery::Stopped(reason)) => {
                        CiRerunRecoveryOutcome::Stopped(reason.as_str())
                    }
                    Ok(CiRerunRecovery::Held { refusal, reason }) => CiRerunRecoveryOutcome::Held {
                        refusal: *refusal,
                        reason: reason.as_str(),
                    },
                    Ok(CiRerunRecovery::NoEditRerunFailed(reason)) => {
                        CiRerunRecoveryOutcome::Held {
                            refusal: DeliveryRefusal::RepairDispatched,
                            reason: reason.as_str(),
                        }
                    }
                    Err(error) => {
                        let deferred = self
                            .diagnostic
                            .as_ref()
                            .and_then(|observed_diag| observed_diag.throttled_log_read(error));
                        match deferred {
                            Some(deferred) => {
                                let _ = self.ci_rerun_hold.apply_recovery(
                                    host,
                                    auto_fix,
                                    status.head_sha.as_deref(),
                                    CiRerunRecoveryOutcome::ThrottledReadDeferred,
                                    waited_seconds,
                                    last_poll,
                                )?;
                                self.repoll_after_throttled_read(auto_fix, &deferred)?;
                                return Ok(RecoveryFlow::ContinuePoll);
                            }
                            None => {
                                // The existing evidence/hold route retains its
                                // typed refusal and any recorded base
                                // inheritance. A failed planner read grants no
                                // CI mutation permission.
                                tracing::debug!(%error, "CI retry read deferred to existing check evidence gates");
                                CiRerunRecoveryOutcome::ReadFailed
                            }
                        }
                    }
                };
                let step = self.ci_rerun_hold.apply_recovery(
                    host,
                    auto_fix,
                    status.head_sha.as_deref(),
                    outcome,
                    waited_seconds,
                    last_poll,
                )?;
                match step {
                    CiRerunHoldStep::Hold(holds) => {
                        infrastructure_wait |= holds;
                    }
                    CiRerunHoldStep::Stop(reason) => {
                        return Err(stopped(pr_number, &reason));
                    }
                    CiRerunHoldStep::HoldRefused { refusal, reason } => {
                        return Err(hold_auto_fix_stop(stopped(pr_number, &reason), refusal));
                    }
                    CiRerunHoldStep::PreserveHold => {}
                }
            }
            if !infrastructure_wait {
                infrastructure_wait |= matches!(
                    super::super::infrastructure::recover(
                        host,
                        &super::super::infrastructure::InfrastructureOwner {
                            run_id: &auto_fix.run_id,
                            task_ids: &auto_fix.task_ids
                        },
                        workspace_path,
                        pr_number,
                        status,
                        diagnose,
                        completion_deadline_ms.min(
                            super::super::super::completion_deadline::now_ms()?.saturating_add(
                                self.max_wait_seconds
                                    .saturating_sub(self.waited_seconds)
                                    .saturating_mul(1000)
                            )
                        ),
                    )
                    .map_err(observed)?,
                    super::super::infrastructure::InfrastructureStep::Wait
                );
            }
        }
        // Mechanical infrastructure recovery does not require source-repair
        // permission. Plain completion still reconciles its reservation on
        // every poll, including CLEAN, before any merge can be requested.
        if auto_fix.is_none()
            && !base_refresh_wait
            && matches!(
                observed_poll.state,
                PrMergeState::Mergeable | PrMergeState::Pending | PrMergeState::Blocked(_)
            )
            && let Some(primary) = self.task_ids.iter().min()
        {
            let diagnose = !self.unreported.failed_workflow_runs.is_empty();
            let reserved = host.get_task_history(primary)?.iter().any(|entry| {
                entry.event == orbit_types::workflow::PR_INFRASTRUCTURE_RESERVED_EVENT
            });
            if diagnose || reserved {
                let run_id = super::super::super::super::input::input_string_field(input, "run_id")
                    .or_else(|| {
                        super::super::super::super::input::input_string_field(input, "job_run_id")
                    })
                    .or(host.get_task(primary)?.job_run_id)
                    .ok_or_else(|| {
                        stopped(pr_number, "infrastructure recovery has no owning execution")
                    })?;
                infrastructure_wait |= matches!(
                    super::super::infrastructure::recover(
                        host,
                        &super::super::infrastructure::InfrastructureOwner {
                            run_id: &run_id,
                            task_ids: self.task_ids
                        },
                        workspace_path,
                        pr_number,
                        status,
                        diagnose,
                        completion_deadline_ms,
                    )
                    .map_err(observed)?,
                    super::super::infrastructure::InfrastructureStep::Wait
                );
            }
        }
        observed_poll.infrastructure_wait = infrastructure_wait;
        Ok(RecoveryFlow::Ready)
    }

    /// [ORB-23812] Re-trigger, once per head, the checks of a published head
    /// the forge started no workflow run and no required check run for, or
    /// hold once that re-trigger produced none. A workflow run in any state
    /// keeps the ordinary wait [ORB-24457].
    fn recover_absent_check_runs(&mut self, observed: &ObservedPoll) -> Result<(), OrbitError>
    where
        H: RunLifecycle + HostEnvironment,
    {
        let absent = !observed.infrastructure_wait
            && !self.auto_merge_requested
            && !self.merge_requested
            && matches!(observed.state, PrMergeState::Pending)
            && self.unreported.no_required_check_run();
        let run_id = super::super::super::super::input::input_string_field(self.input, "run_id")
            .or_else(|| {
                super::super::super::super::input::input_string_field(self.input, "job_run_id")
            });
        self.absent_check_runs.observe(
            self.host,
            &AbsentCheckRunPoll {
                task_ids: self.task_ids,
                run_id: run_id.as_deref(),
                workspace_path: self.workspace_path,
                pr_number: self.pr_number,
                status: &observed.status,
                published_head: self.pin.candidate_sha(),
                absent,
                workflow_run_present: self.unreported.head_workflow_present(),
                missing_note: self.unreported.timeout_note(),
                waited_seconds: self.waited_seconds,
                last_poll: self
                    .waited_seconds
                    .saturating_add(self.poll_interval_seconds)
                    >= self.max_wait_seconds,
            },
        )
    }

    /// Run the poll loop until a phase delivers or fails.
    pub(super) fn run(mut self) -> Result<Delivery, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + RuntimeHostProcessEnvironment,
    {
        loop {
            let mut observed = match self.observe_poll()? {
                ObserveFlow::ContinuePoll => continue,
                ObserveFlow::Ready(observed) => *observed,
            };
            match self.recover_blocked_checks(&mut observed)? {
                RecoveryFlow::ContinuePoll => continue,
                RecoveryFlow::Ready => {}
            }
            self.recover_absent_check_runs(&observed)?;
            match self.dispatch_state(observed)? {
                DispatchFlow::ContinuePoll => continue,
                DispatchFlow::Deliver(delivery) => return Ok(*delivery),
                DispatchFlow::WaitPoll(base_red_reason) => {
                    self.wait_for_next_poll(base_red_reason.as_deref())?
                }
            }
        }
    }
}
