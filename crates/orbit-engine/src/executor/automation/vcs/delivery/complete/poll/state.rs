//! The state one PR completion poll loop carries, grouped by concern: the
//! fixed drive scope, the wait budget, base-refresh adoption, check
//! recovery, merge requests and the completion hold. [`PollDriver`] owns
//! one of each; its phases live in [`super::observe`],
//! [`super::recovery`] and [`super::dispatch`].

use orbit_common::OrbitError;
use orbit_types::workflow::PrAutoFixSharedRepairHold;
use orbit_types::workflow::handoff::HandoffCandidate;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

use super::red_base_watch::RedBaseHold;
use crate::context::retry_wait::fixed_wait as sleep;
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::checks::rerun_diagnostic::CiRerunDiagnostic;
use crate::executor::automation::vcs::delivery::auto_fix::{AutoFix, AutoFixPull};
use crate::executor::automation::vcs::delivery::complete::absent_check_runs::AbsentCheckRuns;
use crate::executor::automation::vcs::delivery::complete::ci_rerun_hold::CiRerunHold;
use crate::executor::automation::vcs::delivery::complete::drive::Delivery;
use crate::executor::automation::vcs::delivery::complete::observation::Observation;
use crate::executor::automation::vcs::delivery::completion_hold::CompletionHoldCheck;
use crate::executor::automation::vcs::delivery::gate::UnreportedChecks;
use crate::executor::automation::vcs::delivery::head_lag::HeadLag;
use crate::executor::automation::vcs::delivery::merge::PermittedMerge;
use crate::executor::automation::vcs::delivery::poll_budget::charged_seconds;
use crate::executor::automation::vcs::delivery::poll_cadence::{
    PendingPollCadence, PendingPollObservation,
};
use crate::executor::automation::vcs::delivery::unmet_criteria::PreflightBubblewrap;
use crate::executor::automation::vcs::operations::completion_deadline::now_ms;
use crate::executor::automation::vcs::pr::answer::PullRequestStatus;
use crate::executor::automation::vcs::pr::{DeliveryPin, PendingCheckTarget, PrMergeState};

/// Poll state shared by the phases, owned by one driver.
pub(in crate::executor::automation::vcs::delivery::complete) struct PollDriver<'a, H: ?Sized> {
    pub(in crate::executor::automation::vcs::delivery::complete) scope: DriveScope<'a, H>,
    pub(in crate::executor::automation::vcs::delivery::complete) diagnostic:
        &'a mut Option<CiRerunDiagnostic>,
    pub(in crate::executor::automation::vcs::delivery::complete) budget: WaitBudget,
    /// [ORB-11982] The candidate this run is authorized to deliver.
    pub(in crate::executor::automation::vcs::delivery::complete) pin: DeliveryPin,
    pub(in crate::executor::automation::vcs::delivery::complete) refresh: RefreshState,
    pub(in crate::executor::automation::vcs::delivery::complete) checks: CheckRecovery,
    pub(in crate::executor::automation::vcs::delivery::complete) merge: MergeState,
    pub(in crate::executor::automation::vcs::delivery::complete) hold: CandidateHold,
    /// Whether this poll's reads follow a mutation by this completion.
    pub(in crate::executor::automation::vcs::delivery::complete) mutated: bool,
}

/// What the drive works on and may deliver; fixed for the whole loop.
pub(in crate::executor::automation::vcs::delivery::complete) struct DriveScope<'a, H: ?Sized> {
    pub(in crate::executor::automation::vcs::delivery::complete) host: &'a H,
    /// Every read a poll makes about the candidate or the pull request.
    pub(in crate::executor::automation::vcs::delivery::complete) observation: &'a Observation<'a>,
    pub(in crate::executor::automation::vcs::delivery::complete) input: &'a Value,
    pub(in crate::executor::automation::vcs::delivery::complete) workspace_path: &'a str,
    pub(in crate::executor::automation::vcs::delivery::complete) pr_number: &'a str,
    pub(in crate::executor::automation::vcs::delivery::complete) task_ids: &'a [String],
    pub(in crate::executor::automation::vcs::delivery::complete) auto_fix: Option<&'a AutoFix>,
    pub(in crate::executor::automation::vcs::delivery::complete) reviewed_head_sha: Option<String>,
    pub(in crate::executor::automation::vcs::delivery::complete) exact_review_required: bool,
    /// An auto-fix watch without merge authority.
    pub(in crate::executor::automation::vcs::delivery::complete) watch_only: bool,
}

impl<'a, H: ?Sized> DriveScope<'a, H> {
    pub(in crate::executor::automation::vcs::delivery::complete) fn workspace(&self) -> &'a Path {
        Path::new(self.workspace_path)
    }

    /// The owning execution the step input names, if any.
    pub(in crate::executor::automation::vcs::delivery::complete) fn run_id(
        &self,
    ) -> Option<String> {
        input_string_field(self.input, "run_id")
            .or_else(|| input_string_field(self.input, "job_run_id"))
    }

    /// The auto-fix view of one observed pull request.
    pub(in crate::executor::automation::vcs::delivery::complete) fn pull<'b>(
        &'b self,
        auto_fix: &'b AutoFix,
        status: &'b PullRequestStatus,
    ) -> AutoFixPull<'b> {
        AutoFixPull {
            auto_fix,
            input: self.input,
            workspace_path: self.workspace_path,
            pr_number: self.pr_number,
            status,
        }
    }
}

/// The completion's wall-clock budget and how much of it is spent.
pub(in crate::executor::automation::vcs::delivery::complete) struct WaitBudget {
    pub(in crate::executor::automation::vcs::delivery::complete) max_wait_seconds: u64,
    pub(in crate::executor::automation::vcs::delivery::complete) poll_interval_seconds: u64,
    pub(in crate::executor::automation::vcs::delivery::complete) started_ms: u64,
    pub(in crate::executor::automation::vcs::delivery::complete) deadline_ms: u64,
    pub(in crate::executor::automation::vcs::delivery::complete) waited_seconds: u64,
    /// Seconds an earlier invocation already spent of a persisted deadline.
    pub(in crate::executor::automation::vcs::delivery::complete) waited_before: u64,
    /// Lengthens the sleep while consecutive polls see nothing change.
    pub(in crate::executor::automation::vcs::delivery::complete) cadence: PendingPollCadence,
}

impl WaitBudget {
    /// [ORB-16307] The cumulative deadline an observation retry must still
    /// fit, when the completion waits at all.
    pub(in crate::executor::automation::vcs::delivery::complete) fn observation_budget(
        &self,
    ) -> Option<u64> {
        (self.max_wait_seconds > 0).then_some(self.deadline_ms)
    }

    pub(in crate::executor::automation::vcs::delivery::complete) fn remaining_seconds(
        &self,
    ) -> u64 {
        self.max_wait_seconds.saturating_sub(self.waited_seconds)
    }

    pub(in crate::executor::automation::vcs::delivery::complete) fn exhausted(&self) -> bool {
        self.waited_seconds >= self.max_wait_seconds
    }

    /// Whether the next poll interval reaches the end of the budget.
    pub(in crate::executor::automation::vcs::delivery::complete) fn last_poll(&self) -> bool {
        self.waited_seconds
            .saturating_add(self.poll_interval_seconds)
            >= self.max_wait_seconds
    }

    /// Charge the wall-clock time spent since the completion started.
    pub(in crate::executor::automation::vcs::delivery::complete) fn catch_up(
        &mut self,
    ) -> Result<(), OrbitError> {
        let elapsed_seconds = charged_seconds(now_ms()?.saturating_sub(self.started_ms));
        self.waited_seconds = self
            .waited_seconds
            .max(self.waited_before.saturating_add(elapsed_seconds));
        Ok(())
    }

    /// Sleep `seconds` and charge them.
    pub(in crate::executor::automation::vcs::delivery::complete) fn sleep(&mut self, seconds: u64) {
        sleep(Duration::from_secs(seconds));
        self.waited_seconds = self.waited_seconds.saturating_add(seconds);
    }

    /// Sleep one poll interval, capped by what remains.
    pub(in crate::executor::automation::vcs::delivery::complete) fn sleep_poll(&mut self) {
        self.sleep_unless_changed(None, None);
    }

    /// Sleep until the next poll, capped by what remains: longer each time
    /// `seen` equals what the previous poll saw, one interval otherwise.
    pub(in crate::executor::automation::vcs::delivery::complete) fn sleep_unless_changed(
        &mut self,
        seen: Option<&PendingPollObservation>,
        limit_ms: Option<u64>,
    ) {
        let remaining_ms = self.remaining_seconds().saturating_mul(1000);
        let remaining_ms = limit_ms.map_or(remaining_ms, |limit| remaining_ms.min(limit));
        let millis = self.cadence.sleep_ms(remaining_ms, seen);
        sleep(Duration::from_millis(millis));
        self.waited_seconds = self.waited_seconds.saturating_add(charged_seconds(millis));
    }
}

/// Which base and conflict refreshes this completion adopted or attempted.
#[derive(Default)]
pub(in crate::executor::automation::vcs::delivery::complete) struct RefreshState {
    pub(in crate::executor::automation::vcs::delivery::complete) base_candidate:
        Option<HandoffCandidate>,
    pub(in crate::executor::automation::vcs::delivery::complete) base_adopted: bool,
    /// An exact audit trail and clean merge history already established the
    /// candidate. A prior CI-emission reservation describes the old head.
    pub(in crate::executor::automation::vcs::delivery::complete) audited_adopted: bool,
    pub(in crate::executor::automation::vcs::delivery::complete) conflict_attempted: bool,
    pub(in crate::executor::automation::vcs::delivery::complete) landed_attempted: bool,
    /// [ORB-26860] This completion refreshed a base-inherited failure's head.
    pub(in crate::executor::automation::vcs::delivery::complete) inherited_attempted: bool,
}

impl RefreshState {
    /// Whether this completion rewrote or refreshed the PR branch.
    pub(in crate::executor::automation::vcs::delivery::complete) fn attempted(&self) -> bool {
        self.conflict_attempted || self.landed_attempted || self.inherited_attempted
    }
}

/// The check-recovery state machines the poll advances.
pub(in crate::executor::automation::vcs::delivery::complete) struct CheckRecovery {
    pub(in crate::executor::automation::vcs::delivery::complete) head_lag: HeadLag,
    /// Polls of a BLOCKED head that showed no failed and no running check.
    pub(in crate::executor::automation::vcs::delivery::complete) unsettled_polls: u32,
    pub(in crate::executor::automation::vcs::delivery::complete) unreported: UnreportedChecks,
    pub(in crate::executor::automation::vcs::delivery::complete) ci_rerun_hold: CiRerunHold,
    pub(in crate::executor::automation::vcs::delivery::complete) absent_check_runs: AbsentCheckRuns,
    pub(in crate::executor::automation::vcs::delivery::complete) pending_check_wait:
        Option<PendingCheckTarget>,
    /// The red-base hold the last poll left standing, if any.
    pub(in crate::executor::automation::vcs::delivery::complete) red_base_hold: Option<RedBaseHold>,
}

impl CheckRecovery {
    pub(in crate::executor::automation::vcs::delivery::complete) fn new(head_lag: HeadLag) -> Self {
        Self {
            head_lag,
            unsettled_polls: 0,
            unreported: UnreportedChecks::new(),
            ci_rerun_hold: CiRerunHold::default(),
            absent_check_runs: AbsentCheckRuns::default(),
            pending_check_wait: None,
            red_base_hold: None,
        }
    }
}

/// The merge and auto-merge requests this completion sent.
#[derive(Default)]
pub(in crate::executor::automation::vcs::delivery::complete) struct MergeState {
    /// The operator may have sent a merge while the worker was waiting.
    /// Observe it without issuing another mutation.
    pub(in crate::executor::automation::vcs::delivery::complete) operator_merge_pending: bool,
    /// Repository and pull identity from an open, pinned check wait.
    pub(in crate::executor::automation::vcs::delivery::complete) waited_pr_url: Option<String>,
    pub(in crate::executor::automation::vcs::delivery::complete) auto_merge_requested: bool,
    pub(in crate::executor::automation::vcs::delivery::complete) merge_requested: bool,
    pub(in crate::executor::automation::vcs::delivery::complete) requested_landed_commit:
        Option<String>,
    pub(in crate::executor::automation::vcs::delivery::complete) capabilities:
        Option<PermittedMerge>,
    pub(in crate::executor::automation::vcs::delivery::complete) base_tip_advances: u32,
    pub(in crate::executor::automation::vcs::delivery::complete) base_modified_refusals: u32,
    /// The latest base-modification refusal, kept for the error that ends
    /// the wait.
    pub(in crate::executor::automation::vcs::delivery::complete) base_race: Option<String>,
    /// The latest refused merge throttle, for budget exhaustion diagnostics.
    pub(in crate::executor::automation::vcs::delivery::complete) merge_throttle: Option<String>,
    pub(in crate::executor::automation::vcs::delivery::complete) preflight_bubblewrap:
        Option<PreflightBubblewrap>,
}

impl MergeState {
    /// Whether this completion invocation already sent a merge or
    /// auto-merge request to the forge (distinct from local rebases and
    /// branch refreshes).
    pub(in crate::executor::automation::vcs::delivery::complete) fn requested(&self) -> bool {
        self.merge_requested || self.auto_merge_requested || self.operator_merge_pending
    }

    pub(in crate::executor::automation::vcs::delivery::complete) fn strategy(
        &self,
    ) -> Option<&str> {
        self.capabilities
            .as_ref()
            .map(|capabilities| capabilities.strategy.as_str())
    }
}

/// The `completion.hold` rules and the last candidate they cleared.
pub(in crate::executor::automation::vcs::delivery::complete) struct CandidateHold {
    pub(in crate::executor::automation::vcs::delivery::complete) check: Option<CompletionHoldCheck>,
    pub(in crate::executor::automation::vcs::delivery::complete) cleared: Option<String>,
}

impl CandidateHold {
    /// Re-evaluate `completion.hold` against the actual candidate that
    /// would reach a merge request [ORB-23445]. Repairs adopted or
    /// published before the loop, local repairs, base/conflict refreshes
    /// and landed repairs all move the pin (or the reported head) past the
    /// originally published head the pre-drive check evaluated; every
    /// such candidate passes through a merge dispatch, so checking there
    /// covers each refresh. A candidate already cleared is not re-diffed
    /// until it changes.
    pub(in crate::executor::automation::vcs::delivery::complete) fn evaluate<H: ?Sized>(
        &mut self,
        scope: &DriveScope<'_, H>,
        candidate: Option<&str>,
    ) -> Result<Option<Delivery>, OrbitError> {
        let Some(check) = &self.check else {
            return Ok(None);
        };
        if candidate.is_some() && self.cleared.as_deref() == candidate {
            return Ok(None);
        }
        let hold = check.evaluate(
            &scope.observation.checkout,
            input_string_field(scope.input, "base").as_deref(),
            input_string_field(scope.input, "base_sync").as_deref() == Some("local"),
            candidate,
        )?;
        match hold {
            Some(hold) => Ok(Some(Delivery::Held(hold))),
            None => {
                self.cleared = candidate.map(ToOwned::to_owned);
                Ok(None)
            }
        }
    }
}

/// One observed poll: the PR status and the state derived from it.
pub(in crate::executor::automation::vcs::delivery::complete) struct ObservedPoll {
    pub(in crate::executor::automation::vcs::delivery::complete) status: PullRequestStatus,
    pub(in crate::executor::automation::vcs::delivery::complete) state: PrMergeState,
    pub(in crate::executor::automation::vcs::delivery::complete) pending_required: bool,
    pub(in crate::executor::automation::vcs::delivery::complete) infrastructure_wait: bool,
    pub(in crate::executor::automation::vcs::delivery::complete) base_red_reason: Option<String>,
}

/// Outcome of the observe phase.
pub(in crate::executor::automation::vcs::delivery::complete) enum ObserveFlow {
    ContinuePoll,
    Ready(Box<ObservedPoll>),
}

/// Outcome of the recovery phase.
pub(in crate::executor::automation::vcs::delivery::complete) enum RecoveryFlow {
    ContinuePoll,
    Ready,
}

/// Outcome of the dispatch phase.
pub(in crate::executor::automation::vcs::delivery::complete) enum DispatchFlow {
    ContinuePoll,
    Deliver(Box<Delivery>),
    WaitForChecks(Box<PullRequestStatus>),
    WaitPoll(Option<String>),
    /// Wait for the pull request that already repairs this failure.
    WaitForLeader(PrAutoFixSharedRepairHold),
}

/// Outcome of the shared red-base step.
pub(in crate::executor::automation::vcs::delivery::complete) enum RedBaseStep {
    /// The evidence read was throttled; the caller repolls.
    Deferred,
    /// The failure is inherited from the base; wait with this reason.
    Red(String),
    /// No red-base hold; the caller continues its ordinary path.
    Clear,
}
