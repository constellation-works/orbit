//! The landing poll: the observation loop, its deadlines, and the status
//! and completion-hold reads that gate later phases.

use orbit_common::OrbitError;
use orbit_types::task::SECURITY_STATE_REVIEW_TAG;
use orbit_types::workflow::{CompletionHoldRule, DeliveryRefusal};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;

use crate::context::retry_wait::fixed_wait as sleep;
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle, VcsEnvironment};
use crate::executor::automation::vcs::checks::{
    CheckRecovery, failed_checks, log_hold_outcome, rerun_diagnostic,
};
use crate::executor::automation::vcs::delivery::UnreportedChecks;
use crate::executor::automation::vcs::delivery::base::refresh::RefreshStep;
use crate::executor::automation::vcs::delivery::completion_hold::{
    candidate_commit_changed_paths, pull_request_changed_paths,
};
use crate::executor::automation::vcs::delivery::landing::intent::LandingView;
use crate::executor::automation::vcs::delivery::landing::observe::{
    adopt_base_update, ensure_no_earlier_merged_pr, pin_for,
};
use crate::executor::automation::vcs::delivery::landing::record::{
    completion_hold_enabled, completion_hold_stop_with_rules, describe, hold_pr, stop_pr,
    stop_waiting_checks,
};
use crate::executor::automation::vcs::delivery::landing::run::{
    LandingBudget, LandingPass, quota_failure, transport_failure,
};
use crate::executor::automation::vcs::delivery::pending_check_poll::{
    PendingCheckAnswer, PendingCheckPoll,
};
use crate::executor::automation::vcs::delivery::poll_budget::{
    charged_seconds, completion_budget_expired,
};
use crate::executor::automation::vcs::delivery::poll_cadence::{
    PendingPollCadence, PendingPollObservation,
};
use crate::executor::automation::vcs::delivery::unmet_criteria::PreflightBubblewrap;
use crate::executor::automation::vcs::operations::completion_deadline::now_ms;
use crate::executor::automation::vcs::pr::answer::{
    PullRequestStatus, read_pr_status, read_pr_status_before, read_pr_status_final,
    read_pr_status_final_before,
};
use crate::executor::automation::vcs::pr::check_run::{CommitCheckRuns, OwedCheckRunState};
use crate::executor::automation::vcs::pr::read_view;
use crate::executor::automation::vcs::pr::{
    DeliveryPin, PendingCheckTarget, PrMergeState, classify_pr_state, diagnostics,
};
use crate::executor::automation::vcs::review::{
    OwedHostedChecks, OwedHostedChecksComparison, Requirements,
};
use crate::executor::automation::vcs::worktree::Checkout;
use crate::executor::automation::vcs::worktree::{has_origin, refresh_from_origin};

/// What a landing phase tells the poll loop to do next. Errors stay `Err`.
pub(super) enum Step {
    /// Re-read the pull request from the top of the loop.
    Continue,
    /// Go on to the next phase of this observation.
    Proceed,
    /// The landing completed with this record.
    Done(Value),
}

/// One landing's poll: the state carried across observations of the pull
/// request, plus the borrowed pass it lands.
pub(super) struct LandingPoll<'a, H: ?Sized> {
    pub(super) host: &'a H,
    pub(super) context: &'a LandingPass,
    pub(super) view: &'a LandingView,
    pub(super) run_id: &'a str,
    pub(super) number: u64,
    pub(super) pr_number: String,
    pub(super) workspace: PathBuf,
    pub(super) workspace_path: String,
    pub(super) max_wait_seconds: u64,
    pub(super) poll_interval_seconds: u64,
    cadence: PendingPollCadence,
    started_ms: u64,
    pub(super) deadline_ms: u64,
    pub(super) pin: DeliveryPin,
    pub(super) recovery: CheckRecovery,
    pub(super) unreported: UnreportedChecks,
    pub(super) waited_seconds: u64,
    pub(super) intent: Option<String>,
    pub(super) waiting_for_checks: bool,
    /// Reason for observing a reserved rerun in the current poll.
    pub(super) candidate_rerun_wait: Option<String>,
    // [ORB-23365] The completion hold is decided once, on the first
    // observation that shows the pull request still unmerged.
    completion_hold_checked: bool,
    // Earlier recorded delivery PRs of this task are checked on the first
    // unmerged observation and again before sending a merge after any wait.
    earlier_merged_checked: bool,
    // Merge requests the provider refused because the base moved, against the
    // same ceiling pr_complete uses.
    pub(super) base_modified_refusals: u32,
    // The provider accepted this landing's merge: the reads that follow only
    // confirm it, the last reads of the delivery, so they may spend the
    // delivery reserve.
    pub(super) merge_accepted: bool,
    pub(super) preflight_bubblewrap: Option<PreflightBubblewrap>,
    pending_check_wait: Option<(PendingCheckTarget, OwedHostedChecks)>,
    // Latest owed-check verdict observed for the current PR head. Cleared when
    // the observed head changes or a base refresh restarts polling, so a loop
    // deadline never blames checks already observed passing on this head.
    observed_owed: Option<(Option<String>, OwedHostedChecks)>,
    // Latest bounded check-category projection (required, review-owed and
    // optional) observed for the current PR head, carried into merge
    // completion evidence.
    pub(super) observed_checks: Option<(Option<String>, Value)>,
    pub(super) diagnostic: Value,
}

impl<'a, H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized> LandingPoll<'a, H> {
    fn new(
        host: &'a H,
        context: &'a LandingPass,
        number: u64,
        budget: &LandingBudget,
        view: &'a LandingView,
        run_id: &'a str,
    ) -> Self {
        let LandingBudget {
            max_wait_seconds,
            max_base_ci_cycles,
            poll_interval_seconds,
            started_ms,
            deadline_ms,
        } = *budget;
        let workspace = context.workspace_path.clone();
        let workspace_path = workspace.to_string_lossy().into_owned();
        Self {
            host,
            context,
            view,
            run_id,
            number,
            pr_number: number.to_string(),
            workspace,
            workspace_path,
            max_wait_seconds,
            poll_interval_seconds,
            cadence: PendingPollCadence::new(poll_interval_seconds),
            started_ms,
            deadline_ms,
            pin: pin_for(&context.candidate),
            recovery: CheckRecovery::before(deadline_ms, max_base_ci_cycles),
            unreported: UnreportedChecks::new(),
            waited_seconds: 0,
            intent: None,
            waiting_for_checks: false,
            candidate_rerun_wait: None,
            completion_hold_checked: false,
            earlier_merged_checked: false,
            base_modified_refusals: 0,
            merge_accepted: false,
            preflight_bubblewrap: None,
            pending_check_wait: None,
            observed_owed: None,
            observed_checks: None,
            diagnostic: json!({"pr":{"state":"not_collected"},
                "required_checks":{"state":"not_collected"},
                "checks":{"state":"not_collected"}, "status_observations":0,
                "classification":{"state":"not_collected"}}),
        }
    }

    pub(super) fn recheck_completion_hold(&self) -> Result<(), OrbitError> {
        if !completion_hold_enabled(self.context) {
            return Ok(());
        }
        let rules = self.host.current_completion_hold_rules()?;
        if rules.is_empty() {
            return Ok(());
        }
        self.recheck_completion_hold_with(&rules)
    }

    pub(super) fn stop(&self, repair: bool, reason: &str) -> Result<OrbitError, OrbitError> {
        stop_pr(self.host, self.context, &self.diagnostic, repair, reason)
    }

    pub(super) fn hold(
        &self,
        repair: bool,
        refusal: DeliveryRefusal,
        reason: &str,
    ) -> Result<OrbitError, OrbitError> {
        hold_pr(
            self.host,
            self.context,
            &self.diagnostic,
            repair,
            refusal,
            reason,
        )
    }

    /// Stops on `error`, or returns the stop's own failure in its place.
    pub(super) fn stop_on(&self, error: OrbitError) -> OrbitError {
        self.stop(false, &error.to_string()).unwrap_or(error)
    }

    pub(super) fn deadline_passed(&self) -> Result<bool, OrbitError> {
        Ok(self.max_wait_seconds > 0 && now_ms()? >= self.deadline_ms)
    }

    pub(super) fn read_status(&self) -> Result<PullRequestStatus, OrbitError> {
        if self.merge_accepted {
            return self.read_confirming_status();
        }
        if self.max_wait_seconds == 0 {
            read_pr_status(self.host, &self.workspace, &self.pr_number)
        } else {
            read_pr_status_before(
                self.host,
                &self.workspace,
                &self.pr_number,
                self.deadline_ms,
            )
        }
    }

    /// A read that confirms a merge the provider accepted or has in flight.
    /// It is the last read of the delivery, so it spends the delivery reserve
    /// that ordinary polling reads may not.
    pub(super) fn read_confirming_status(&self) -> Result<PullRequestStatus, OrbitError> {
        if self.max_wait_seconds == 0 {
            read_pr_status_final(self.host, &self.workspace, &self.pr_number)
        } else {
            read_pr_status_final_before(
                self.host,
                &self.workspace,
                &self.pr_number,
                self.deadline_ms,
            )
        }
    }

    /// The stop for a landing wait whose deadline passed, naming the owed
    /// hosted checks still waited on.
    pub(super) fn timeout(&self, owed: &[String]) -> Result<OrbitError, OrbitError> {
        let (number, max_wait_seconds) = (self.number, self.max_wait_seconds);
        let mut waiting = if owed.is_empty() {
            String::new()
        } else {
            format!(" (owed hosted checks not yet passed: {})", owed.join(", "))
        };
        waiting.push_str(&self.unreported.timeout_note());
        if let Some(gap) = self.diagnostic["log_read_gap"]["reason"].as_str() {
            let outcome = log_hold_outcome(self.context.automatic_retries_spent);
            return self.hold(
                false,
                DeliveryRefusal::ForgeObservationUnavailable,
                &format!(
                    "pull request #{number} is waiting for failed-job logs after \
                     {max_wait_seconds}s: {gap}; {outcome}"
                ),
            );
        }
        if let Some(reason) = &self.candidate_rerun_wait {
            return self.hold(
                false,
                DeliveryRefusal::CandidateRerunPending,
                &format!(
                    "pull request #{number} is waiting for a requested CI rerun after \
                     {max_wait_seconds}s: {reason}; the candidate stays in review; inspect the workflow run on GitHub, start the failed jobs again if needed, then retry the landing"
                ),
            );
        }
        if let Some(suspicion) = self.diagnostic["base_suspicion"].as_str() {
            return self.hold(
                false,
                DeliveryRefusal::BaseChecksPending,
                &format!(
                    "pull request #{number} is waiting for the base's own check result after \
                     {max_wait_seconds}s: the base never recovered before the landing deadline; {suspicion}; the candidate stays in review"
                ),
            );
        }
        let reason = format!(
            "pull request #{number} did not reach a merged state within {max_wait_seconds}s{waiting}; the candidate stays in review"
        );
        if self.waiting_for_checks {
            stop_waiting_checks(self.host, self.context, &self.diagnostic, &reason)
        } else {
            self.stop(false, &reason)
        }
    }

    fn recheck_completion_hold_with(&self, rules: &[CompletionHoldRule]) -> Result<(), OrbitError> {
        let context = self.context;
        let candidate = &context.candidate;
        let settings = self.host.run_settings();
        let checkout = Checkout::local(&settings.execution.delivery, &self.workspace);
        let changed = if context.approved_hold.is_some() {
            // A moving tracking ref cannot answer a hold on a pinned delivery.
            candidate_commit_changed_paths(
                &checkout,
                &candidate.base.commit,
                &candidate.candidate.commit,
            )
        } else {
            pull_request_changed_paths(
                &checkout,
                Some(&candidate.base_branch),
                false,
                Some(&candidate.candidate.commit),
            )
        };
        match completion_hold_stop_with_rules(
            self.host,
            context,
            rules,
            &changed,
            self.run_id,
            "before merging",
        )? {
            Some(held) => Err(held),
            None => Ok(()),
        }
    }

    /// Poll pending required check runs on `target.head_sha` without a full
    /// status read. Returns the runs only while the pull request is still open
    /// on the pinned branches and that head, at least one required or owed
    /// check is still queued/in progress, none failed, and every check run
    /// carries `target.head_sha`. `None` asks for a full read.
    fn poll_pending_check_runs(
        &self,
        target: &PendingCheckTarget,
    ) -> Result<Option<CommitCheckRuns>, OrbitError> {
        let answer = PendingCheckPoll {
            pull_requests: &read_view(self.host),
            workspace: &self.workspace,
            pr_number: &self.pr_number,
            target,
            pin: Some(&self.pin),
            deadline_ms: self.deadline_ms,
        }
        .read();
        match answer {
            PendingCheckAnswer::Pending { runs, .. } => Ok(Some(runs)),
            PendingCheckAnswer::Moved(_) | PendingCheckAnswer::Settled => Ok(None),
            PendingCheckAnswer::IdentityUnread(error) | PendingCheckAnswer::RunsUnread(error)
                if transport_failure(&error)
                    || quota_failure(&error).is_some()
                    || completion_budget_expired(&error) =>
            {
                Err(error)
            }
            PendingCheckAnswer::IdentityUnread(error) | PendingCheckAnswer::RunsUnread(error) => {
                tracing::warn!(
                    pr_number = %self.pr_number,
                    head = %target.head_sha,
                    %error,
                    "handoff_land: pending check-runs poll fell back to full PR status"
                );
                Ok(None)
            }
        }
    }

    /// Full-read observation for a wait that is still on pending checks.
    /// The base tip is the one the last required-checks read reported.
    fn pending_observation(&self, status: &PullRequestStatus) -> PendingPollObservation {
        PendingPollObservation::from_status(
            status,
            self.unreported.observed_base_tip().map(str::to_string),
            &self.unreported.cached_required_poll_identities(),
        )
    }

    fn owed_at_deadline(&self) -> Vec<String> {
        match self.observed_owed.as_ref().map(|(_, owed)| owed) {
            Some(OwedHostedChecks::Waiting(names)) => names.clone(),
            Some(OwedHostedChecks::Passed | OwedHostedChecks::Failed(_)) => Vec::new(),
            None => self.context.owed_hosted_checks.clone(),
        }
    }

    pub(super) fn note_elapsed(&mut self) -> Result<(), OrbitError> {
        self.waited_seconds = self
            .waited_seconds
            .max(charged_seconds(now_ms()?.saturating_sub(self.started_ms)));
        Ok(())
    }

    pub(super) fn record_observed_owed(&mut self, head_sha: Option<&str>, owed: &OwedHostedChecks) {
        self.observed_owed = Some((head_sha.map(str::to_owned), owed.clone()));
    }

    /// Sleeps one configured poll interval and clears pending-check backoff.
    /// Merge retries, gate waits and transport retries stay on this interval.
    pub(super) fn wait_one_poll(&mut self) -> Result<(), OrbitError> {
        self.sleep_for(None)
    }

    /// Sleep for this poll. `pending` lengthens the next wait while that
    /// observation is unchanged. The sleep stays inside the accounted wait
    /// budget. Callers that track provider time call [`Self::note_elapsed`]
    /// first, so a clock jump shortens the sleep. A merge or gate retry that
    /// has not noted elapsed time keeps the configured interval.
    fn sleep_for(&mut self, pending: Option<&PendingPollObservation>) -> Result<(), OrbitError> {
        let account_remaining_ms = self
            .max_wait_seconds
            .saturating_sub(self.waited_seconds)
            .saturating_mul(1000);
        let delay_ms = self.cadence.sleep_ms(account_remaining_ms, pending);
        sleep(Duration::from_millis(delay_ms));
        self.waited_seconds = self
            .waited_seconds
            .saturating_add(charged_seconds(delay_ms));
        Ok(())
    }

    /// Records this observation in the diagnostic and classifies it.
    fn observe_status(&mut self, status: &PullRequestStatus) -> Result<PrMergeState, OrbitError> {
        let (host, context) = (self.host, self.context);
        if self
            .observed_owed
            .as_ref()
            .is_some_and(|(head, _)| head.as_deref() != status.head_sha.as_deref())
        {
            self.observed_owed = None;
        }
        if self
            .observed_checks
            .as_ref()
            .is_some_and(|(head, _)| head.as_deref() != status.head_sha.as_deref())
        {
            self.observed_checks = None;
        }
        let has_failures = !failed_checks(status).is_empty();
        // [model ranking §5.1] A check recorded failing with no known cause
        // that now passes on the same head was flaky.
        self.recovery.failures.observe_passes(host, context, status);
        rerun_diagnostic::observe_ci_rerun_head(
            host,
            std::slice::from_ref(&context.task_id),
            &context.handoff_id,
            status.head_sha.as_deref(),
            has_failures,
        );
        if self
            .recovery
            .rerun_diagnostic
            .as_ref()
            .is_some_and(|previous| previous.head_sha != status.head_sha || !has_failures)
        {
            self.recovery.rerun_diagnostic = None;
            if let Some(diagnostic) = self.diagnostic.as_object_mut() {
                diagnostic.remove("ci_rerun_diagnostic");
            }
        }
        self.candidate_rerun_wait = None;
        let diagnostic = &mut self.diagnostic;
        if let Some(map) = diagnostic.as_object_mut() {
            map.remove("log_read_gap");
        }
        diagnostic["pr"] = diagnostics::status(status);
        diagnostic["base_suspicion"] = Value::Null;
        diagnostic["required_checks"] = json!({"state":"not_collected"});
        diagnostic["checks"] = json!({"state":"not_collected"});
        diagnostic["unreported_wait"] = json!({"state":"not_collected"});
        diagnostic["status_observations"] = json!(
            diagnostic["status_observations"]
                .as_u64()
                .unwrap_or(0)
                .saturating_add(1)
        );
        diagnostic["status_history_truncated"] =
            json!(diagnostic["status_observations"].as_u64().unwrap_or(0) > 1);
        let state = classify_pr_state(status);
        diagnostic["classification"] = diagnostics::text(&describe(&state));
        self.note_elapsed()?;
        Ok(state)
    }

    /// [ORB-23365] Decide a completion hold before any recovery write or
    /// merge request. An already-merged pull request skips this gate: its
    /// merge is a fact, recorded past any standing hold at settlement,
    /// while an open operator decision still stops completion of a
    /// delivery merged elsewhere (`delivered_elsewhere_decision_stop`). The
    /// candidate's objects reach this checkout by fetching its source branch,
    /// best effort: a diff that
    /// still cannot be read holds under a `paths` rule rather than landing
    /// unchecked, as in `pr_complete`.
    fn decide_completion_hold(&mut self, state: &PrMergeState) -> Result<(), OrbitError> {
        if self.completion_hold_checked || matches!(state, PrMergeState::Merged) {
            return Ok(());
        }
        self.completion_hold_checked = true;
        if !completion_hold_enabled(self.context) {
            return Ok(());
        }
        let rules = self.host.current_completion_hold_rules()?;
        if rules.is_empty() {
            return Ok(());
        }
        if has_origin(
            &self.host.run_settings().execution.delivery,
            &self.workspace,
        ) {
            let _ = refresh_from_origin(
                &self.host.run_settings().execution.delivery,
                &self.workspace,
                &self.context.candidate.source_branch,
            );
        }
        self.recheck_completion_hold_with(&rules)
    }

    /// Judge review-owed hosted checks across the status read and the fresh
    /// head-bound required-checks read of the same head. A failure on the
    /// newer read stops or holds the landing; any other disagreement holds as
    /// pending so the loop re-reads instead of merging.
    fn verify_owed_hosted_checks(
        &mut self,
        status: &PullRequestStatus,
        state: PrMergeState,
    ) -> (OwedHostedChecks, PrMergeState) {
        let comparison = match self
            .unreported
            .fresh_required_checks(status.head_sha.as_deref())
        {
            Some(newer) => Requirements(&self.context.owed_hosted_checks).verify_pair(
                status.status_checks.as_deref().unwrap_or_default(),
                &newer.contexts,
            ),
            None => OwedHostedChecksComparison::Agreed(
                Requirements(&self.context.owed_hosted_checks).verify(status),
            ),
        };
        match comparison {
            OwedHostedChecksComparison::Agreed(owed) => {
                self.record_observed_owed(status.head_sha.as_deref(), &owed);
                (owed, state)
            }
            OwedHostedChecksComparison::Disagreed(names) => {
                let owed = OwedHostedChecks::Waiting(names.clone());
                self.record_observed_owed(status.head_sha.as_deref(), &owed);
                let next_state = match state {
                    PrMergeState::Mergeable => {
                        self.unreported.note_inconsistent_evidence(names);
                        self.waiting_for_checks = false;
                        PrMergeState::Pending
                    }
                    PrMergeState::Pending => {
                        self.unreported.note_inconsistent_evidence(names);
                        self.waiting_for_checks = false;
                        state
                    }
                    other => other,
                };
                (owed, next_state)
            }
        }
    }

    /// Refresh the cached owed-check verdict from an unambiguous same-head
    /// lightweight check-runs poll. Absent or ambiguous entries preserve the
    /// prior full-rollup state so a commit status omitted from `check-runs`
    /// is never blamed falsely. Merge authorization stays on the full read.
    fn refresh_observed_owed(
        &mut self,
        target: &PendingCheckTarget,
        runs: &CommitCheckRuns,
        previous: &OwedHostedChecks,
    ) -> Option<OwedHostedChecks> {
        if runs.stale_head
            || runs.commit != target.head_sha
            || self.context.owed_hosted_checks.is_empty()
        {
            return None;
        }
        let previous_waiting = match previous {
            OwedHostedChecks::Waiting(names) => names.as_slice(),
            OwedHostedChecks::Passed => &[],
            OwedHostedChecks::Failed(_) => return None,
        };
        let mut waiting = Vec::new();
        for name in &self.context.owed_hosted_checks {
            match runs.owed_check_state(name, target.owed_bare_name(name)) {
                OwedCheckRunState::Passed => {}
                OwedCheckRunState::Waiting => waiting.push(name.clone()),
                OwedCheckRunState::Failed => return None,
                OwedCheckRunState::Unknown => {
                    if previous_waiting.iter().any(|prev| prev == name) {
                        waiting.push(name.clone());
                    }
                }
            }
        }
        let fresh = if waiting.is_empty() {
            OwedHostedChecks::Passed
        } else {
            OwedHostedChecks::Waiting(waiting)
        };
        self.record_observed_owed(Some(&target.head_sha), &fresh);
        Some(fresh)
    }

    /// The check that opens every pass. Once the budget is spent it ends the
    /// landing through [`LandingPoll::stop_at_deadline`], which returns the
    /// completed landing when an accepted merge is confirmed as merged.
    fn ensure_within_deadline(
        &mut self,
        process_env: &dyn VcsEnvironment,
    ) -> Result<Option<Value>, OrbitError> {
        if self.max_wait_seconds > 0
            && (self.waited_seconds >= self.max_wait_seconds || now_ms()? >= self.deadline_ms)
        {
            let owed = self.owed_at_deadline();
            return self.stop_at_deadline(process_env, &owed).map(Some);
        }
        Ok(None)
    }

    /// Sleeps one poll, or ends the landing once its wait budget is spent.
    fn wait_or_time_out(
        &mut self,
        process_env: &dyn VcsEnvironment,
        owed: &OwedHostedChecks,
        pending: Option<&PendingPollObservation>,
    ) -> Result<Option<Value>, OrbitError> {
        if self.waited_seconds >= self.max_wait_seconds {
            let waiting = match owed {
                OwedHostedChecks::Waiting(names) if self.intent.is_none() => names.as_slice(),
                _ => &[],
            };
            return self.stop_at_deadline(process_env, waiting).map(Some);
        }
        self.sleep_for(pending)?;
        Ok(None)
    }
}

pub(in crate::executor::automation::vcs::delivery::landing) fn land_pull_request<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    context: &LandingPass,
    number: u64,
    budget: &LandingBudget,
    view: &LandingView,
    run_id: &str,
) -> Result<Value, OrbitError> {
    let mut poll = LandingPoll::new(host, context, number, budget, view, run_id);
    loop {
        if let Some(completed) =
            poll.ensure_within_deadline(&host.run_settings().execution.delivery)?
        {
            return Ok(completed);
        }
        if let Some((target, mut owed)) = poll.pending_check_wait.clone() {
            if let Some(runs) = poll.poll_pending_check_runs(&target)? {
                let observation = PendingPollObservation::from_check_runs(&target.head_sha, &runs);
                if let Some(fresh_owed) = poll.refresh_observed_owed(&target, &runs, &owed) {
                    owed = fresh_owed;
                    if let Some((_, stored_owed)) = poll.pending_check_wait.as_mut() {
                        *stored_owed = owed.clone();
                    }
                }
                poll.note_elapsed()?;
                if let Some(completed) = poll.wait_or_time_out(
                    &host.run_settings().execution.delivery,
                    &owed,
                    Some(&observation),
                )? {
                    return Ok(completed);
                }
                continue;
            }
            poll.pending_check_wait = None;
        }
        let status = poll.read_status()?;
        let state = poll.observe_status(&status)?;
        if context.approved_hold.is_some()
            && (status.number != Some(poll.number)
                || status.head_sha.as_deref() != Some(context.candidate.candidate.commit.as_str())
                || status.base_branch.as_deref() != Some(context.candidate.landing_branch.as_str()))
        {
            return Err(poll.hold(
                false,
                DeliveryRefusal::EvidenceStale,
                "the pull request no longer matches the approved version",
            )?);
        }
        if context.security_state_review_required
            && status
                .head_sha
                .as_deref()
                .is_some_and(|head| head != context.candidate.candidate.commit)
        {
            return Err(poll.hold(
                true,
                DeliveryRefusal::EvidenceStale,
                &format!(
                    "`{SECURITY_STATE_REVIEW_TAG}` requires a fresh review of the moved candidate"
                ),
            )?);
        }
        if !poll.earlier_merged_checked && !matches!(state, PrMergeState::Merged) {
            poll.earlier_merged_checked = true;
            ensure_no_earlier_merged_pr(
                host,
                context,
                &poll.diagnostic,
                (poll.max_wait_seconds > 0).then_some(poll.deadline_ms),
            )?;
        }
        poll.decide_completion_hold(&state)?;
        // [ORB-15956] A branch update this landing (or an earlier attempt)
        // requested moved the head onto a verified merge with the base.
        let updated_head = adopt_base_update(
            &host.run_settings().execution.delivery,
            &mut poll.pin,
            context,
            &status,
        );
        let refresh = poll.refresh_base(&status, false)?;
        if matches!(refresh, RefreshStep::Changed) {
            poll.observed_owed = None;
            poll.observed_checks = None;
            continue;
        }
        let mut refresh_wait = matches!(
            refresh,
            RefreshStep::Wait | RefreshStep::Adopted { waiting: true }
        );
        if let PrMergeState::Merged = state {
            return poll.settle_merged(
                &host.run_settings().execution.delivery,
                &status,
                updated_head,
            );
        }
        poll.ensure_pinned(&status)?;
        poll.refuse_draft(&status)?;
        let state = poll.read_required_checks(&status)?;
        if let Step::Continue = poll.diagnose_blocked_base(&status, &state, &mut refresh_wait)? {
            poll.observed_owed = None;
            poll.observed_checks = None;
            continue;
        }
        poll.note_elapsed()?;
        // [ORB-15677] [ORB-15812] The review owed these checks to the pull
        // request's hosted CI instead of running them: nothing merges until
        // each reports an explicit success on the pinned head. A skipped or
        // neutral result keeps waiting. Branch protection is separate.
        let (owed, state) = poll.verify_owed_hosted_checks(&status, state);
        let mut waiting_on_recovery = refresh_wait;
        if let Step::Continue = poll.recover_failed_checks(
            &host.run_settings().execution.delivery,
            &status,
            &state,
            &owed,
            &mut waiting_on_recovery,
        )? {
            continue;
        }
        if !waiting_on_recovery {
            let mergeable = matches!(state, PrMergeState::Mergeable);
            poll.stop_on_terminal_state(&status, state)?;
            if mergeable && poll.intent.is_none() && owed == OwedHostedChecks::Passed {
                match poll.request_merge(
                    &host.run_settings().execution.delivery,
                    &status,
                    updated_head.is_some(),
                )? {
                    Step::Continue => continue,
                    Step::Done(completed) => return Ok(completed),
                    Step::Proceed => {}
                }
            }
        }
        poll.pending_check_wait = (!waiting_on_recovery
            && poll.intent.is_none()
            && poll.max_wait_seconds > 0
            && poll.waiting_for_checks)
            .then(|| {
                poll.unreported
                    .pending_check_target(&status, &context.owed_hosted_checks)
                    .map(|target| (target, owed.clone()))
            })
            .flatten();
        // Requested already, or still waiting for required or owed checks.
        // Only an unchanged pending-check wait backs off. A recorded merge
        // intent, a recovery wait, or any other pause stays on the base interval.
        let pending = (!waiting_on_recovery && poll.intent.is_none() && poll.waiting_for_checks)
            .then(|| poll.pending_observation(&status));
        if let Some(completed) = poll.wait_or_time_out(
            &host.run_settings().execution.delivery,
            &owed,
            pending.as_ref(),
        )? {
            return Ok(completed);
        }
    }
}
