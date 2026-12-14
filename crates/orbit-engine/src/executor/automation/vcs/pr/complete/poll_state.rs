//! The state one PR completion poll loop carries, grouped by concern: the
//! fixed drive scope, the wait budget, base-refresh adoption, check
//! recovery, merge requests and the completion hold. [`PollDriver`] owns
//! one of each; its phases live in [`super::poll`] and
//! [`super::poll_dispatch`].

use orbit_common::OrbitError;
use orbit_types::workflow::handoff::HandoffCandidate;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

use super::absent_check_runs::AbsentCheckRuns;
use super::ci_rerun_hold::CiRerunHold;
use super::drive::Delivery;
use crate::context::RuntimeHostRunSettings;
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::checks::rerun_diagnostic::CiRerunDiagnostic;
use crate::executor::automation::vcs::completion_deadline::now_ms;
use crate::executor::automation::vcs::completion_hold::CompletionHoldCheck;
use crate::executor::automation::vcs::pr::auto_fix::{AutoFix, AutoFixPull};
use crate::executor::automation::vcs::pr::delivery::UnreportedChecks;
use crate::executor::automation::vcs::pr::head_lag::HeadLag;
use crate::executor::automation::vcs::pr::merge::PermittedMerge;
use crate::executor::automation::vcs::pr_answers::answers::PullRequestStatus;
use crate::executor::automation::vcs::pr_answers::{DeliveryPin, PendingCheckTarget, PrMergeState};
use crate::executor::automation::vcs::remote_probe::fixed_wait as sleep;
use crate::executor::automation::vcs::unmet_criteria::PreflightBubblewrap;

/// Poll state shared by the phases, owned by one driver.
pub(super) struct PollDriver<'a, H: ?Sized> {
    pub(super) scope: DriveScope<'a, H>,
    pub(super) diagnostic: &'a mut Option<CiRerunDiagnostic>,
    pub(super) budget: WaitBudget,
    /// [ORB-11982] The candidate this run is authorized to deliver.
    pub(super) pin: DeliveryPin,
    pub(super) refresh: RefreshState,
    pub(super) checks: CheckRecovery,
    pub(super) merge: MergeState,
    pub(super) hold: CandidateHold,
    /// Whether this poll's reads follow a mutation by this completion.
    pub(super) mutated: bool,
}

/// What the drive works on and may deliver; fixed for the whole loop.
pub(super) struct DriveScope<'a, H: ?Sized> {
    pub(super) host: &'a H,
    pub(super) input: &'a Value,
    pub(super) workspace_path: &'a str,
    pub(super) pr_number: &'a str,
    pub(super) task_ids: &'a [String],
    pub(super) auto_fix: Option<&'a AutoFix>,
    pub(super) reviewed_head_sha: Option<String>,
    pub(super) exact_review_required: bool,
    /// An auto-fix watch without merge authority.
    pub(super) watch_only: bool,
}

impl<'a, H: ?Sized> DriveScope<'a, H> {
    pub(super) fn workspace(&self) -> &'a Path {
        Path::new(self.workspace_path)
    }

    /// The owning execution the step input names, if any.
    pub(super) fn run_id(&self) -> Option<String> {
        input_string_field(self.input, "run_id")
            .or_else(|| input_string_field(self.input, "job_run_id"))
    }

    /// The auto-fix view of one observed pull request.
    pub(super) fn pull<'b>(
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
pub(super) struct WaitBudget {
    pub(super) max_wait_seconds: u64,
    pub(super) poll_interval_seconds: u64,
    pub(super) started_ms: u64,
    pub(super) deadline_ms: u64,
    pub(super) waited_seconds: u64,
    /// Seconds an earlier invocation already spent of a persisted deadline.
    pub(super) waited_before: u64,
}

impl WaitBudget {
    /// [ORB-16307] The cumulative deadline an observation retry must still
    /// fit, when the completion waits at all.
    pub(super) fn observation_budget(&self) -> Option<u64> {
        (self.max_wait_seconds > 0).then_some(self.deadline_ms)
    }

    pub(super) fn remaining_seconds(&self) -> u64 {
        self.max_wait_seconds.saturating_sub(self.waited_seconds)
    }

    pub(super) fn exhausted(&self) -> bool {
        self.waited_seconds >= self.max_wait_seconds
    }

    /// Whether the next poll interval reaches the end of the budget.
    pub(super) fn last_poll(&self) -> bool {
        self.waited_seconds
            .saturating_add(self.poll_interval_seconds)
            >= self.max_wait_seconds
    }

    /// Charge the wall-clock time spent since the completion started.
    pub(super) fn catch_up(&mut self) -> Result<(), OrbitError> {
        let elapsed_seconds = now_ms()?.saturating_sub(self.started_ms) / 1000;
        self.waited_seconds = self
            .waited_seconds
            .max(self.waited_before.saturating_add(elapsed_seconds));
        Ok(())
    }

    /// Sleep `seconds` and charge them.
    pub(super) fn sleep(&mut self, seconds: u64) {
        sleep(Duration::from_secs(seconds));
        self.waited_seconds = self.waited_seconds.saturating_add(seconds);
    }

    /// Sleep one poll interval, capped by what remains.
    pub(super) fn sleep_poll(&mut self) {
        self.sleep(self.poll_interval_seconds.min(self.remaining_seconds()));
    }
}

/// Which base and conflict refreshes this completion adopted or attempted.
#[derive(Default)]
pub(super) struct RefreshState {
    pub(super) base_candidate: Option<HandoffCandidate>,
    pub(super) base_adopted: bool,
    /// An exact audit trail and clean merge history already established the
    /// candidate. A prior CI-emission reservation describes the old head.
    pub(super) audited_adopted: bool,
    pub(super) conflict_attempted: bool,
    pub(super) landed_attempted: bool,
    /// [ORB-26860] This completion refreshed a base-inherited failure's head.
    pub(super) inherited_attempted: bool,
}

impl RefreshState {
    /// Whether this completion rewrote or refreshed the PR branch.
    pub(super) fn attempted(&self) -> bool {
        self.conflict_attempted || self.landed_attempted || self.inherited_attempted
    }
}

/// The check-recovery state machines the poll advances.
pub(super) struct CheckRecovery {
    pub(super) head_lag: HeadLag,
    /// Polls of a BLOCKED head that showed no failed and no running check.
    pub(super) unsettled_polls: u32,
    pub(super) unreported: UnreportedChecks,
    pub(super) ci_rerun_hold: CiRerunHold,
    pub(super) absent_check_runs: AbsentCheckRuns,
    pub(super) pending_check_wait: Option<PendingCheckTarget>,
}

impl CheckRecovery {
    pub(super) fn new(head_lag: HeadLag) -> Self {
        Self {
            head_lag,
            unsettled_polls: 0,
            unreported: UnreportedChecks::new(),
            ci_rerun_hold: CiRerunHold::default(),
            absent_check_runs: AbsentCheckRuns::default(),
            pending_check_wait: None,
        }
    }
}

/// The merge and auto-merge requests this completion sent.
#[derive(Default)]
pub(super) struct MergeState {
    /// The operator may have sent a merge while the worker was waiting.
    /// Observe it without issuing another mutation.
    pub(super) operator_merge_pending: bool,
    /// Repository and pull identity from an open, pinned check wait.
    pub(super) waited_pr_url: Option<String>,
    pub(super) auto_merge_requested: bool,
    pub(super) merge_requested: bool,
    pub(super) requested_landed_commit: Option<String>,
    pub(super) capabilities: Option<PermittedMerge>,
    pub(super) base_modified_refusals: u32,
    /// The latest base-modification refusal, kept for the error that ends
    /// the wait.
    pub(super) base_race: Option<String>,
    /// The latest refused merge throttle, for budget exhaustion diagnostics.
    pub(super) merge_throttle: Option<String>,
    pub(super) preflight_bubblewrap: Option<PreflightBubblewrap>,
}

impl MergeState {
    /// Whether this completion invocation already sent a merge or
    /// auto-merge request to the forge (distinct from local rebases and
    /// branch refreshes).
    pub(super) fn requested(&self) -> bool {
        self.merge_requested || self.auto_merge_requested || self.operator_merge_pending
    }

    pub(super) fn strategy(&self) -> Option<&str> {
        self.capabilities
            .as_ref()
            .map(|capabilities| capabilities.strategy.as_str())
    }
}

/// The `completion.hold` rules and the last candidate they cleared.
pub(super) struct CandidateHold {
    pub(super) check: Option<CompletionHoldCheck>,
    pub(super) cleared: Option<String>,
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
    pub(super) fn evaluate<H>(
        &mut self,
        scope: &DriveScope<'_, H>,
        candidate: Option<&str>,
    ) -> Result<Option<Delivery>, OrbitError>
    where
        H: RuntimeHostRunSettings + ?Sized,
    {
        let Some(check) = &self.check else {
            return Ok(None);
        };
        if candidate.is_some() && self.cleared.as_deref() == candidate {
            return Ok(None);
        }
        let hold = check.evaluate(
            &scope.host.run_settings().execution.delivery,
            scope.workspace(),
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
    WaitForChecks(Box<PullRequestStatus>),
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
