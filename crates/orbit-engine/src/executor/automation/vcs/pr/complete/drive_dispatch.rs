//! Dispatch sub-phases of the PR completion poll: blocked, conflict,
//! mergeable and pending states.

use std::path::Path;

use orbit_common::OrbitError;
use orbit_types::workflow::{
    DeliveryRefreshRequest, DeliveryRefusal, PrAutoFixBaseRed, PrAutoFixBlocker,
    PullRequestRefreshOutcome,
};
use serde_json::json;

use crate::context::{
    HostEnvironment, Recovery, ReviewGate, RunLifecycle, RuntimeHostProcessEnvironment,
};

use super::super::super::super::input::input_string_field;

use super::super::super::checks::CheckReadGap;
use super::super::super::operations::BASE_MODIFIED_MERGE_ATTEMPTS;
use super::super::auto_fix::{
    self, BlockedStopReason, BlockedVerdict, CheckRepair, base_tip_checks, blocked_verdict,
    hold_auto_fix_stop, record_landed_repair, record_published_repair, repair_failed_checks,
    reserve_base_refresh, stopped,
};
use super::super::delivery::{PrMergeState, classify_pr_state};
use super::base_refresh::{
    RefreshContext, adopt_refreshed_checkout, merge_refreshed_candidate_for_review,
    validate_refreshed_candidate, verify_refresh_parents,
};
use super::conflict::{
    admit_conflict_repair, completion_conflict_error, has_completion_recovery_checkpoint,
    is_blocked_merge_state, re_review_on_conflict, rebase_conflicting_pr_branch,
    refresh_conflicting_pr_branch,
};
use super::drive::{DeliveredMerge, Delivery};
use super::drive_phases::{DispatchFlow, ObservedPoll, PollDriver, RedBaseStep};
use super::merge_quota::merge_request_failure;
use super::mutation::{observation_failure, request_merge, resolved_capabilities};
use super::reviewed::{ensure_pr_head_is_reviewed, merge_condition_sha};
use crate::executor::automation::vcs::pr::answers::{
    PullRequestStatus, ReviewedMergeOutcome, read_pr_status, read_pr_status_before,
};

impl<H: ?Sized> PollDriver<'_, H> {
    pub(super) fn dispatch_state(
        &mut self,
        observed: ObservedPoll,
    ) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + RuntimeHostProcessEnvironment,
    {
        let ObservedPoll {
            status,
            state,
            pending_required,
            infrastructure_wait,
            base_red_reason,
        } = observed;
        if base_red_reason.is_some() || infrastructure_wait {
            return Ok(DispatchFlow::WaitPoll(base_red_reason));
        }
        Ok(match state {
            PrMergeState::Merged if self.watch_only => {
                return Ok(DispatchFlow::Deliver(Box::new(Delivery::Watched(json!({
                    "merged": true,
                    "reason": "auto_fix_merged_elsewhere",
                    "pr_number": self.pr_number,
                    "head_sha": status.head_sha,
                    "waited_seconds": self.waited_seconds,
                })))));
            }
            PrMergeState::Merged => {
                // A merge someone else made of a held candidate must not
                // complete the task either [ORB-23445].
                let candidate = status
                    .head_sha
                    .clone()
                    .or_else(|| self.pin.candidate_sha().map(ToOwned::to_owned));
                if let Some(held) = self.completion_hold_for_candidate(candidate.as_deref())? {
                    return Ok(DispatchFlow::Deliver(Box::new(held)));
                }
                return Ok(DispatchFlow::Deliver(Box::new(
                    self.delivered_merge(&status)?,
                )));
            }
            PrMergeState::Closed => {
                return Err(OrbitError::DeliveryRefused {
                    refusal: DeliveryRefusal::PullRequestClosed,
                    message: format!(
                        "pr_complete: pull request #{} was closed without being merged; the task stays in review",
                        self.pr_number
                    ),
                });
            }
            PrMergeState::Contradictory(reason) => {
                return Err(OrbitError::DeliveryRefused {
                    refusal: DeliveryRefusal::EvidenceStale,
                    message: format!(
                        "delivery_evidence_stale: pull request #{} reports a contradictory merge state ({reason}); completion needs an unambiguous merged state, so the task stays in review",
                        self.pr_number
                    ),
                });
            }
            PrMergeState::Blocked(reason) => {
                self.dispatch_blocked(status, reason, pending_required)?
            }
            PrMergeState::Conflict => self.dispatch_conflict(status)?,
            PrMergeState::Mergeable if self.watch_only => {
                return Ok(DispatchFlow::Deliver(Box::new(Delivery::Watched(json!({
                    "merged": false,
                    "reason": "auto_fix_mergeable",
                    "pr_number": self.pr_number,
                    "head_sha": status.head_sha,
                    "waited_seconds": self.waited_seconds,
                    "stale_head_observations": self.head_lag.observations,
                })))));
            }
            PrMergeState::Mergeable => self.dispatch_mergeable(status)?,
            PrMergeState::Pending => self.dispatch_pending(status)?,
        })
    }

    /// Shared landing evidence and truthful attribution for normal and reconciled reads.
    fn delivered_merge(&self, status: &PullRequestStatus) -> Result<Delivery, OrbitError> {
        if self.exact_review_required {
            ensure_pr_head_is_reviewed(status, self.pr_number, self.reviewed_head_sha.as_deref())?;
        }
        let evidence = self.pin.ensure_delivered(status, self.pr_number)?;
        let landed_commit = status.exact_merge_commit.as_deref();
        let managed_merge = self
            .requested_landed_commit
            .as_deref()
            .is_some_and(|requested| Some(requested) == landed_commit);
        Ok(Delivery::Merged(DeliveredMerge {
            outcome: json!({
                "merged": true,
                "pr_number": self.pr_number,
                "strategy": self.merge_capabilities.as_ref().map(|capabilities| capabilities.strategy.as_str()),
                "auto_merge_requested": self.auto_merge_requested,
                "waited_seconds": self.waited_seconds,
                "max_wait_seconds": self.max_wait_seconds,
                "poll_interval_seconds": self.poll_interval_seconds,
                "landed_commit": landed_commit,
                "managed_merge": managed_merge,
                "base_modified_refusals": self.base_modified_refusals,
                "stale_head_observations": self.head_lag.observations,
                "reviewed_head_sha": self.reviewed_head_sha,
                "delivery_evidence": evidence.as_json(),
            }),
            evidence,
        }))
    }

    /// One read only, within the original deadline. Never re-enter polling or
    /// recovery here: an inconclusive read retains the original merge failure.
    fn reconcile_ambiguous_merge(
        &self,
        previous: &PullRequestStatus,
        diagnostic: &str,
    ) -> Result<DispatchFlow, OrbitError>
    where
        H: HostEnvironment,
    {
        self.read_reconciled_merge(previous)
            .and_then(|delivery| {
                delivery.ok_or_else(|| {
                    OrbitError::Execution(
                        "reconciliation did not confirm matching MERGED evidence".into(),
                    )
                })
            })
            .map(|delivery| DispatchFlow::Deliver(Box::new(delivery)))
            .map_err(|error| self.merge_reconciliation_error(diagnostic, error))
    }

    /// A distinct read counter, independent of base-modified mutation retries.
    /// Reuse the ordinary poll wait and deadline without entering repair or
    /// requesting another merge while GitHub's first merge is in flight.
    fn poll_in_progress_merge(
        &mut self,
        previous: &PullRequestStatus,
        diagnostic: &str,
    ) -> Result<DispatchFlow, OrbitError>
    where
        H: HostEnvironment,
    {
        let polling = (|| {
            for reads in 1..=BASE_MODIFIED_MERGE_ATTEMPTS {
                if let Some(delivery) = self.read_reconciled_merge(previous)? {
                    return Ok(DispatchFlow::Deliver(Box::new(delivery)));
                }
                if reads < BASE_MODIFIED_MERGE_ATTEMPTS {
                    self.wait_for_next_poll(None)?;
                }
            }
            Err(OrbitError::Execution(format!(
                "merge still unconfirmed after {BASE_MODIFIED_MERGE_ATTEMPTS} read-only observations; the observation ceiling is reached"
            )))
        })();
        polling.map_err(|error| self.merge_reconciliation_error(diagnostic, error))
    }

    fn merge_reconciliation_error(&self, diagnostic: &str, error: OrbitError) -> OrbitError {
        OrbitError::Execution(format!(
            "pr_complete: could not request {} merge on pull request #{}: {diagnostic}; \
             read-only reconciliation was inconclusive: {error}; the task stays in review",
            self.merge_capabilities
                .as_ref()
                .map(|c| c.strategy.as_str())
                .unwrap_or("synchronous"),
            self.pr_number,
        ))
    }

    /// The same strict merged evidence for ambiguous and in-progress replies.
    fn read_reconciled_merge(
        &self,
        previous: &PullRequestStatus,
    ) -> Result<Option<Delivery>, OrbitError>
    where
        H: HostEnvironment,
    {
        let repository = self
            .merge_capabilities
            .as_ref()
            .map(|capabilities| capabilities.repository.as_str())
            .ok_or_else(|| OrbitError::Execution("missing repository identity".into()))?;
        let suffix = format!("/{repository}/pull/{}", self.pr_number);
        if previous.number_selector.as_deref() != Some(self.pr_number)
            || !previous.url.as_deref().is_some_and(|url| {
                url.strip_suffix(&suffix)
                    .is_some_and(|host| host.starts_with("https://"))
            })
            || self.pin.candidate_sha().is_none()
            || self.pin.head().is_none()
            || input_string_field(self.input, "base").is_none()
            || previous.base_branch.is_none()
        {
            return Err(OrbitError::Execution(
                "missing or inconsistent pinned PR identity".into(),
            ));
        }
        let status = read_pr_status_before(
            self.host,
            Path::new(self.workspace_path),
            self.pr_number,
            self.completion_deadline_ms,
        )?;
        if status.number_selector != previous.number_selector || status.url != previous.url {
            return Err(OrbitError::Execution(
                "PR number or repository URL changed during reconciliation".into(),
            ));
        }
        if !matches!(classify_pr_state(&status), PrMergeState::Merged) {
            return Ok(None);
        }
        if status.state.as_deref() != Some("MERGED")
            || !status
                .merged_at
                .as_deref()
                .is_some_and(|timestamp| chrono::DateTime::parse_from_rfc3339(timestamp).is_ok())
            || !status.exact_merge_commit.as_deref().is_some_and(|sha| {
                matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            || status.base_branch != previous.base_branch
            || status.head_branch != previous.head_branch
        {
            return Err(OrbitError::Execution(
                "reconciliation did not confirm matching MERGED evidence".into(),
            ));
        }
        if !self.base_adopted {
            ensure_pr_head_is_reviewed(&status, self.pr_number, self.reviewed_head_sha.as_deref())?;
        }
        self.delivered_merge(&status).map(Some)
    }

    fn dispatch_blocked(
        &mut self,
        status: PullRequestStatus,
        reason: super::super::merge_state::PrMergeBlock,
        pending_required: bool,
    ) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + RuntimeHostProcessEnvironment,
    {
        let host = self.host;
        let input = self.input;
        let workspace_path = self.workspace_path;
        let pr_number = self.pr_number;
        let auto_fix = self.auto_fix;
        let observation_budget = self.observation_budget;
        let completion_deadline_ms = self.completion_deadline_ms;
        let Some(auto_fix) = auto_fix.filter(|_| is_blocked_merge_state(&status)) else {
            let diagnosis = self
                .pin
                .base_advance_note(&self.host.process_env(), input, workspace_path)
                .unwrap_or_default();
            let message = format!(
                "pr_complete: pull request #{pr_number} cannot be merged ({reason}); \
                     branch protection or required reviews are unsatisfied and this run does \
                     not bypass them — the task stays in review.{diagnosis}"
            );
            return Err(reason.into_error(message));
        };
        match blocked_verdict(&status, self.unsettled_polls, pending_required) {
            BlockedVerdict::Wait => self.unsettled_polls += 1,
            BlockedVerdict::Stop(reason) => {
                let error = stopped(pr_number, &reason.to_string());
                return Err(match reason {
                    BlockedStopReason::CheckRefusal(refusal) => match refusal.delivery_refusal() {
                        Some(code) => hold_auto_fix_stop(error, code),
                        None => error,
                    },
                    BlockedStopReason::UnsatisfiedChecks => {
                        hold_auto_fix_stop(error, DeliveryRefusal::RequirementsUnsatisfied)
                    }
                });
            }
            // A repair commit on a reviewed head is reviewed again
            // before it is published; the last completion round has
            // no re-review left to give it.
            BlockedVerdict::RepairChecks(_)
                if self.reviewed_head_sha.is_some() && !re_review_on_conflict(input) =>
            {
                return Err(stopped(
                    pr_number,
                    "its head is bound to a review and this completion round has no \
                         re-review left for a repair",
                ));
            }
            BlockedVerdict::RepairChecks(failed) => {
                let base_evidence = match base_tip_checks(
                    host,
                    input,
                    workspace_path,
                    pr_number,
                    &status,
                    &failed,
                    observation_budget,
                ) {
                    Ok(evidence) => evidence,
                    Err(CheckReadGap::Deferred(deferred)) => {
                        self.repoll_after_throttled_read(auto_fix, &deferred)?;
                        return Ok(DispatchFlow::ContinuePoll);
                    }
                    Err(CheckReadGap::Unavailable(reason)) => {
                        return Err(hold_auto_fix_stop(
                            stopped(pr_number, &reason),
                            DeliveryRefusal::CheckEvidenceInconclusive,
                        ));
                    }
                };
                if let Some(record) = base_evidence
                    .as_ref()
                    .and_then(PrAutoFixBaseRed::from_base_tip_evidence)
                {
                    auto_fix::record_base_red(host, auto_fix, &record)?;
                    return Ok(DispatchFlow::WaitPoll(Some(format!(
                        "base_red: required failures also fail on current base {}, so no repair agent runs",
                        json!(record.landed_base)
                    ))));
                } else if !self.landed_refresh_attempted
                    && let Some(evidence) = base_evidence
                {
                    let from = status
                        .head_sha
                        .as_deref()
                        .ok_or_else(|| stopped(pr_number, "missing failed head"))?;
                    let candidate = self.base_candidate.as_ref().ok_or_else(|| {
                        stopped(
                            pr_number,
                            "the base refresh lacks an owned candidate identity",
                        )
                    })?;
                    reserve_base_refresh(
                        host,
                        auto_fix,
                        candidate,
                        completion_deadline_ms,
                        &evidence,
                    )?;
                    record_landed_repair(host, auto_fix, pr_number, &evidence)?;
                    let expected_base = evidence["landed_base"].as_str().ok_or_else(|| {
                        stopped(pr_number, "the base refresh lacks its diagnosed base head")
                    })?;
                    let base_branch = evidence["base_branch"]
                        .as_str()
                        .unwrap_or(&candidate.base_branch);
                    let workspace = Path::new(workspace_path);
                    let env = host.process_env();
                    let base_ref =
                        crate::executor::automation::vcs::git::resolve_worktree_start_point(
                            &env,
                            workspace,
                            base_branch,
                            crate::executor::automation::vcs::git::base_sync_mode_from_input(
                                input,
                            )?,
                        )?;
                    let observed_base = crate::executor::automation::vcs::git::git_output(
                        &env,
                        workspace,
                        &["rev-parse", "--verify", &format!("{base_ref}^{{commit}}")],
                    )?;
                    if observed_base != expected_base {
                        return Err(stopped(
                            pr_number,
                            "the base advanced after the diagnosed green checks; retry on its current head",
                        ));
                    }
                    let refresh = RefreshContext {
                        workspace_path,
                        pr_number,
                        source_branch: &candidate.source_branch,
                        base_branch,
                        base_ref: &base_ref,
                        previous_head: from,
                        base_head: expected_base,
                    };
                    if self.reviewed_head_sha.is_some() {
                        let Some(rebased) =
                            merge_refreshed_candidate_for_review(host, &env, input, &refresh)?
                        else {
                            return self.dispatch_conflict(status);
                        };
                        self.landed_refresh_attempted = true;
                        return Ok(DispatchFlow::Deliver(Box::new(
                            Delivery::RebasedForReview {
                                rebased,
                                reason: "auto_fix_landed_check_repair",
                            },
                        )));
                    }
                    let number = pr_number
                        .parse::<u64>()
                        .map_err(|_| stopped(pr_number, "invalid pull request number"))?;
                    let request = DeliveryRefreshRequest {
                        run_id: auto_fix.run_id.clone(),
                        task_ids: auto_fix.task_ids.clone(),
                        pr_number: number,
                        head_branch: candidate.source_branch.clone(),
                        base_branch: candidate.base_branch.clone(),
                        expected_head_sha: from.to_owned(),
                    };
                    let reply = match host.refresh_delivery_pull_request(&request) {
                        Ok(reply) => reply,
                        Err(error) => {
                            // The write may have succeeded despite a lost response.
                            // Only the same base-only verification below can adopt it.
                            match read_pr_status(host, Path::new(workspace_path), pr_number) {
                                Ok(observed) if observed.head_sha.as_deref() != Some(from) => {
                                    let Some(head_sha) = observed.head_sha else {
                                        return Err(error);
                                    };
                                    PullRequestRefreshOutcome::Updated { head_sha }
                                }
                                _ => return Err(error),
                            }
                        }
                    };
                    let to = match reply {
                        PullRequestRefreshOutcome::Updated { head_sha } => head_sha,
                        PullRequestRefreshOutcome::Conflicting { .. } => {
                            return self.dispatch_conflict(status);
                        }
                        PullRequestRefreshOutcome::AlreadyUpToDate { .. } => {
                            return match repair_failed_checks(
                                host,
                                auto_fix,
                                workspace_path,
                                pr_number,
                                &status,
                                &failed,
                                observation_budget,
                            ) {
                                CheckRepair::Ended(error) => Err(error),
                                CheckRepair::ReadDeferred(deferred) => {
                                    self.repoll_after_throttled_read(auto_fix, &deferred)?;
                                    Ok(DispatchFlow::ContinuePoll)
                                }
                            };
                        }
                        PullRequestRefreshOutcome::Refused { reason } => {
                            return Err(stopped(pr_number, &reason));
                        }
                    };
                    crate::executor::automation::vcs::checks::verify_refreshed_head_from_base(
                        &env,
                        workspace,
                        from,
                        &to,
                        base_branch,
                        Some(&candidate.source_branch),
                        Some(number),
                    )
                    .map_err(|why| stopped(pr_number, &why))?;
                    verify_refresh_parents(&env, &refresh, &to)?;
                    adopt_refreshed_checkout(&env, &refresh, &to)?;
                    validate_refreshed_candidate(host, &env, input, &refresh)?;
                    record_published_repair(
                        host,
                        auto_fix,
                        pr_number,
                        from,
                        &to,
                        PrAutoFixBlocker::FailedChecks,
                    )?;
                    self.pin.adopt_refreshed_candidate(Some(&to));
                    self.landed_refresh_attempted = true;
                    return Ok(DispatchFlow::ContinuePoll);
                } else {
                    match self.red_base_step(auto_fix, &status, &failed)? {
                        RedBaseStep::Deferred => return Ok(DispatchFlow::ContinuePoll),
                        RedBaseStep::Red(reason) => {
                            return Ok(DispatchFlow::WaitPoll(Some(reason)));
                        }
                        RedBaseStep::Clear => {}
                    }
                    match repair_failed_checks(
                        host,
                        auto_fix,
                        workspace_path,
                        pr_number,
                        &status,
                        &failed,
                        observation_budget,
                    ) {
                        CheckRepair::Ended(error) => return Err(error),
                        // Wait out the provider's throttle within the
                        // original deadline, then observe the pull
                        // request again before reading any evidence.
                        CheckRepair::ReadDeferred(deferred) => {
                            self.repoll_after_throttled_read(auto_fix, &deferred)?;
                            return Ok(DispatchFlow::ContinuePoll);
                        }
                    }
                }
            }
        }
        Ok(DispatchFlow::WaitPoll(None))
    }

    fn dispatch_conflict(&mut self, status: PullRequestStatus) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + RuntimeHostProcessEnvironment,
    {
        let host = self.host;
        let input = self.input;
        let workspace_path = self.workspace_path;
        let pr_number = self.pr_number;
        let auto_fix = self.auto_fix;
        // The self.pin may have adopted a contiguous publication from this
        // run or an authenticated retry ancestor. Lease that exact
        // candidate, retaining the original input as provenance. Neither
        // local HEAD nor a provider observation grants this authority.
        let mut refresh_input = input.clone();
        if let Some(candidate) = self.pin.candidate_sha() {
            refresh_input["published_head_sha"] = json!(candidate);
        }
        // [ORB-11333] Repairing a conflict rewrites the candidate; a
        // reviewed head cannot be merged as unreviewed content.
        // [ORB-13890] The pipeline may ask for the rebase so it can
        // review the new head before republishing it.
        if self.reviewed_head_sha.is_some() {
            if !re_review_on_conflict(input) || !has_completion_recovery_checkpoint(input) {
                return Err(OrbitError::Execution(format!(
                    "review_gate_stale: pull request #{pr_number} has merge conflicts and \
                         its head is bound to a before-PR review; a conflict repair needs a \
                         fresh review before managed completion, so the task stays in review"
                )));
            }
            if let Some(auto_fix) = auto_fix {
                admit_conflict_repair(host, auto_fix, pr_number, &status)?;
            }
            let rebased = rebase_conflicting_pr_branch(
                host,
                &refresh_input,
                workspace_path,
                pr_number,
                &status,
            )?;
            return Ok(DispatchFlow::Deliver(Box::new(
                Delivery::RebasedForReview {
                    rebased,
                    reason: "reviewed_head_conflicted",
                },
            )));
        }
        if self.conflict_refresh_attempted || !has_completion_recovery_checkpoint(input) {
            return Err(completion_conflict_error(pr_number));
        }
        if let Some(auto_fix) = auto_fix {
            admit_conflict_repair(host, auto_fix, pr_number, &status)?;
        }
        let refreshed = refresh_conflicting_pr_branch(
            host,
            &refresh_input,
            workspace_path,
            pr_number,
            &status,
        )?;
        if let (Some(auto_fix), Some(from), Some(to)) =
            (auto_fix, self.pin.candidate_sha(), refreshed.as_deref())
        {
            record_published_repair(
                host,
                auto_fix,
                pr_number,
                from,
                to,
                PrAutoFixBlocker::Conflict,
            )?;
        }
        self.pin.adopt_refreshed_candidate(refreshed.as_deref());
        self.conflict_refresh_attempted = true;
        // The existing PR remains authoritative. Re-read its state
        // after the branch update rather than inferring mergeability
        // from a successful push.
        Ok(DispatchFlow::ContinuePoll)
    }

    fn dispatch_mergeable(&mut self, status: PullRequestStatus) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + RuntimeHostProcessEnvironment,
    {
        let host = self.host;
        let input = self.input;
        let workspace_path = self.workspace_path;
        let pr_number = self.pr_number;
        let observation_budget = self.observation_budget;
        let merge_mutated = self.merge_mutated();
        let observed =
            |error| observation_failure(host, input, merge_mutated, observation_budget, error);
        // [ORB-23445] Evaluate the actual candidate before any merge
        // request: it may be an adopted/published repair or refreshed
        // head the pre-drive check never saw.
        let candidate = self
            .pin
            .candidate_sha()
            .map(ToOwned::to_owned)
            .or_else(|| status.head_sha.clone());
        if let Some(held) = self.completion_hold_for_candidate(candidate.as_deref())? {
            return Ok(DispatchFlow::Deliver(Box::new(held)));
        }
        if !self.merge_requested {
            let capabilities = resolved_capabilities(
                host,
                workspace_path,
                pr_number,
                &mut self.merge_capabilities,
            )
            .map_err(observed)?;
            let condition = merge_condition_sha(
                if self.base_adopted && !self.exact_review_required {
                    None
                } else {
                    self.reviewed_head_sha.as_deref()
                },
                &self.pin,
            );
            match request_merge(
                host,
                input,
                workspace_path,
                pr_number,
                capabilities.strategy,
                false,
                condition,
            )
            .map_err(|error| {
                merge_request_failure(
                    error,
                    format!(
                        "pr_complete: could not request {} merge on pull request #{pr_number}",
                        capabilities.strategy.as_str()
                    ),
                )
            })? {
                ReviewedMergeOutcome::InProgress { diagnostic } => {
                    return self.poll_in_progress_merge(&status, &diagnostic);
                }
                ReviewedMergeOutcome::Ambiguous { diagnostic } => {
                    return self.reconcile_ambiguous_merge(&status, &diagnostic);
                }
                ReviewedMergeOutcome::Conflict { diagnostic } => {
                    let refused_head = condition.map(ToOwned::to_owned);
                    return self.recover_merge_conflict(
                        status,
                        refused_head.as_deref(),
                        capabilities.strategy.as_str(),
                        &diagnostic,
                    );
                }
                ReviewedMergeOutcome::Accepted { landed_commit } => {
                    self.requested_landed_commit = landed_commit;
                    self.merge_requested = true;
                    // Re-read rather than assuming the request landed.
                    return Ok(DispatchFlow::ContinuePoll);
                }
                ReviewedMergeOutcome::BaseModified { diagnostic } => {
                    self.base_modified_refusals += 1;
                    let race = format!(
                        "synchronous merge attempt {} of \
                             {BASE_MODIFIED_MERGE_ATTEMPTS} conditioned on {} was refused \
                             because the base branch was modified ({diagnostic})",
                        self.base_modified_refusals,
                        condition.unwrap_or_default()
                    );
                    if self.base_modified_refusals >= BASE_MODIFIED_MERGE_ATTEMPTS {
                        return Err(OrbitError::Execution(format!(
                            "pr_complete: on pull request #{pr_number}, {race}; that is \
                                 the attempt ceiling, so the task stays in review"
                        )));
                    }
                    tracing::warn!(
                        pr_number,
                        attempt = self.base_modified_refusals,
                        "pr_complete: merge refused by a concurrent base change; \
                             re-reading the pull request before asking again"
                    );
                    self.base_race = Some(race);
                    // The base moved, so its merge policy may have too.
                    self.merge_capabilities = None;
                    // Wait one poll, then re-read: nothing here proves
                    // the next request is permitted.
                }
            }
        }
        Ok(DispatchFlow::WaitPoll(None))
    }

    /// [F2026-11-440] The SHA-conditioned merge was refused because the head
    /// conflicts with a base that advanced after the mergeable read. One
    /// read within the completion deadline must show the same open pull
    /// request and head, now reporting a conflict, before the ordinary
    /// conflict path decides ownership, review staleness, auto-fix admission
    /// and rebase. Any other answer keeps the merge failure, and this path
    /// never asks for another merge.
    fn recover_merge_conflict(
        &mut self,
        previous: PullRequestStatus,
        refused_head: Option<&str>,
        strategy: &str,
        diagnostic: &str,
    ) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + RuntimeHostProcessEnvironment,
    {
        let pr_number = self.pr_number;
        let refused = |observed: String| {
            OrbitError::Execution(format!(
                "pr_complete: could not request {strategy} merge on pull request #{pr_number}: \
                 {diagnostic}; the follow-up read {observed}, so conflict recovery does not \
                 run; the task stays in review"
            ))
        };
        let fresh = read_pr_status_before(
            self.host,
            Path::new(self.workspace_path),
            pr_number,
            self.completion_deadline_ms,
        )
        .map_err(|error| refused(format!("failed ({error})")))?;
        if fresh.number_selector != previous.number_selector
            || fresh.url != previous.url
            || fresh.head_branch != previous.head_branch
            || fresh.base_branch != previous.base_branch
        {
            return Err(refused(
                "named a different pull request, head branch or base branch".into(),
            ));
        }
        let head = fresh.head_sha.as_deref();
        if head.is_none() || head != previous.head_sha.as_deref() || head != refused_head {
            return Err(refused(format!(
                "reported head {} rather than the refused head {}",
                head.unwrap_or("<none>"),
                refused_head.unwrap_or("<none>")
            )));
        }
        if fresh.state.as_deref() != Some("OPEN")
            || !matches!(classify_pr_state(&fresh), PrMergeState::Conflict)
        {
            return Err(refused(format!(
                "reported state {} with merge state {} rather than an open conflict",
                fresh.state.as_deref().unwrap_or("<none>"),
                fresh.merge_state_status.as_deref().unwrap_or("<none>")
            )));
        }
        // The polled conflict path settles an inherited or no-edit-rerun
        // failure before admitting an auto-fix rebase; one read cannot.
        if self.auto_fix.is_some() && !super::super::super::checks::failed_checks(&fresh).is_empty()
        {
            return Err(refused(
                "also reported failed checks the conflict repair cannot settle from one read"
                    .into(),
            ));
        }
        self.dispatch_conflict(fresh)
    }

    fn dispatch_pending(&mut self, status: PullRequestStatus) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + HostEnvironment + RuntimeHostProcessEnvironment,
    {
        let host = self.host;
        let input = self.input;
        let workspace_path = self.workspace_path;
        let pr_number = self.pr_number;
        let observation_budget = self.observation_budget;
        let merge_mutated = self.merge_mutated();
        let observed =
            |error| observation_failure(host, input, merge_mutated, observation_budget, error);
        // Auto-merge cannot retain a head condition. A reviewed head
        // or a published candidate waits for the synchronous mutation
        // once checks settle, including on queue-only branches where
        // that mutation refuses the unsupported merge. Only an
        // unpinned ungated run may hand the merge to GitHub.
        // [ORB-23445] Re-evaluate before an auto-merge request too, and
        // for a pinned/reviewed candidate before it later becomes
        // mergeable: the reported head is the candidate that would merge.
        if !self.watch_only {
            let candidate = self
                .pin
                .candidate_sha()
                .map(ToOwned::to_owned)
                .or_else(|| status.head_sha.clone());
            if let Some(held) = self.completion_hold_for_candidate(candidate.as_deref())? {
                return Ok(DispatchFlow::Deliver(Box::new(held)));
            }
        }
        if !self.watch_only
            && self.reviewed_head_sha.is_none()
            && self.pin.candidate_sha().is_none()
            && !self.auto_merge_requested
        {
            // Required checks are still running. Hand the merge to
            // GitHub's auto-merge when this repository allows it, then
            // keep polling: enabling it is not success. Repositories
            // with auto-merge disabled instead wait for a normally
            // mergeable state, at which point the ordinary merge path
            // above makes the same permitted request.
            let capabilities = resolved_capabilities(
                host,
                workspace_path,
                pr_number,
                &mut self.merge_capabilities,
            )
            .map_err(observed)?;
            if capabilities.auto_merge_allowed {
                request_merge(
                    host,
                    input,
                    workspace_path,
                    pr_number,
                    capabilities.strategy,
                    true,
                    None,
                )
                .map_err(|error| {
                    merge_request_failure(
                        error,
                        format!(
                            "pr_complete: could not enable auto-merge using {} on pull request #{pr_number}",
                            capabilities.strategy.as_str()
                        ),
                    )
                })?;
                self.auto_merge_requested = true;
            }
        }
        Ok(DispatchFlow::WaitPoll(None))
    }
}
