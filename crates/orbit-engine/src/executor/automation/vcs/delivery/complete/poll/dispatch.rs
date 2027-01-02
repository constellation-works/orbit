//! Phase 3 of the PR completion poll: dispatch on the classified merge
//! state (merged, closed, blocked, conflict, mergeable and pending).

use orbit_common::OrbitError;
use orbit_types::workflow::{DeliveryRefusal, PrAutoFixBlocker};
use serde_json::json;

use super::state::{DispatchFlow, ObservedPoll, PollDriver, RedBaseStep};
use crate::context::{HostEnvironment, Recovery, ReviewGate, RunLifecycle};
use crate::executor::automation::vcs::checks::{self, CheckReadGap};
use crate::executor::automation::vcs::delivery::auto_fix::{
    self, AutoFix, BlockedStopReason, BlockedVerdict, CheckRepair, base_tip_checks,
    blocked_verdict, hold_auto_fix_stop, record_published_repair, repair_failed_checks, stopped,
};
use crate::executor::automation::vcs::delivery::complete::base_advance_note::base_advance_note;
use crate::executor::automation::vcs::delivery::complete::base_refresh::{
    LandedEvidence, LandedRefresh, refresh_landed_base,
};
use crate::executor::automation::vcs::delivery::complete::conflict::{
    admit_conflict_repair, completion_conflict_error, has_completion_recovery_checkpoint,
    is_blocked_merge_state, re_review_on_conflict, rebase_conflicting_pr_branch,
    refresh_conflicting_pr_branch,
};
use crate::executor::automation::vcs::delivery::complete::drive::Delivery;
use crate::executor::automation::vcs::delivery::complete::merge_evidence::MergeEvidence;
use crate::executor::automation::vcs::delivery::complete::merge_quota::merge_request_failure;
use crate::executor::automation::vcs::delivery::complete::mutation::{
    request_merge, resolved_capabilities,
};
use crate::executor::automation::vcs::delivery::complete::reviewed::{
    landing_owed_hosted_checks, merge_condition_sha,
};
use crate::executor::automation::vcs::delivery::gate::{
    FinalOwedCheckRefusal, MergeBaseRefusal, confirm_merge_base, verify_final_owed_checks,
};
use crate::executor::automation::vcs::delivery::merge::PermittedMerge;
use crate::executor::automation::vcs::operations::{
    BASE_MODIFIED_MERGE_ATTEMPTS, BASE_TIP_ADVANCE_REREAD_ATTEMPTS,
};
use crate::executor::automation::vcs::pr::answer::{PullRequestStatus, ReviewedMergeOutcome};
use crate::executor::automation::vcs::pr::merge_state::PrMergeBlock;
use crate::executor::automation::vcs::pr::{PrMergeState, StatusQuery, classify_pr_state};

impl<'a, H: ?Sized> PollDriver<'a, H> {
    fn watched(&self, outcome: serde_json::Value) -> DispatchFlow {
        DispatchFlow::Deliver(Box::new(Delivery::Watched(outcome)))
    }

    /// The poll state a merged outcome is judged and reported from.
    fn evidence(&self) -> MergeEvidence<'_, 'a, H> {
        MergeEvidence {
            scope: &self.scope,
            budget: &self.budget,
            pin: &self.pin,
            merge: &self.merge,
            base_adopted: self.refresh.base_adopted,
            stale_head_observations: self.checks.head_lag.observations,
        }
    }

    /// The candidate that would merge: the pinned one, else the reported
    /// head.
    fn merge_candidate(&self, status: &PullRequestStatus) -> Option<String> {
        self.pin
            .candidate_sha()
            .map(ToOwned::to_owned)
            .or_else(|| status.head_sha.clone())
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
        let evidence = self.evidence();
        evidence
            .read_reconciled(previous)
            .and_then(|delivery| {
                delivery.ok_or_else(|| {
                    OrbitError::Execution(
                        "reconciliation did not confirm matching MERGED evidence".into(),
                    )
                })
            })
            .map(|delivery| DispatchFlow::Deliver(Box::new(delivery)))
            .map_err(|error| evidence.reconciliation_error(diagnostic, error))
    }

    fn ask_check_repair(
        &self,
        auto_fix: &AutoFix,
        status: &PullRequestStatus,
        failed: &[(Option<String>, String)],
        landed_repair_applied: bool,
    ) -> CheckRepair
    where
        H: RunLifecycle + ReviewGate + HostEnvironment,
    {
        repair_failed_checks(
            self.scope.host,
            self.scope.pull(auto_fix, status),
            failed,
            self.budget.observation_budget(),
            landed_repair_applied,
        )
    }

    fn repair_flow(
        &self,
        auto_fix: &AutoFix,
        repair: CheckRepair,
    ) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle,
    {
        match repair {
            CheckRepair::Ended(error) => Err(error),
            // Wait out the provider's throttle within the original
            // deadline, then observe the pull request again before
            // reading any evidence.
            CheckRepair::ReadDeferred(deferred) => {
                self.context()
                    .repoll_after_throttled_read(auto_fix, &deferred)?;
                Ok(DispatchFlow::ContinuePoll)
            }
            // The host shares no landed repair once it was told the head
            // cannot take it, so a second answer like it only waits.
            CheckRepair::Shared(hold) | CheckRepair::SharedLanded(hold) => {
                Ok(DispatchFlow::WaitForLeader(hold))
            }
        }
    }

    pub(in crate::executor::automation::vcs::delivery::complete) fn dispatch_state(
        &mut self,
        observed: ObservedPoll,
    ) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery,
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
        let pr_number = self.scope.pr_number;
        match state {
            PrMergeState::Merged if self.scope.watch_only => Ok(self.watched(json!({
                "merged": true,
                "reason": "auto_fix_merged_elsewhere",
                "pr_number": pr_number,
                "head_sha": status.head_sha,
                "waited_seconds": self.budget.waited_seconds,
            }))),
            PrMergeState::Merged => {
                // A merge someone else made of a held candidate must not
                // complete the task either [ORB-23445].
                let candidate = status
                    .head_sha
                    .clone()
                    .or_else(|| self.pin.candidate_sha().map(ToOwned::to_owned));
                if let Some(held) = self.hold.evaluate(&self.scope, candidate.as_deref())? {
                    return Ok(DispatchFlow::Deliver(Box::new(held)));
                }
                Ok(DispatchFlow::Deliver(Box::new(
                    self.evidence().delivered(&status)?,
                )))
            }
            PrMergeState::Closed => Err(OrbitError::DeliveryRefused {
                cause: None,
                refusal: DeliveryRefusal::PullRequestClosed,
                message: format!(
                    "pr_complete: pull request #{pr_number} was closed without being merged; the task stays in review"
                ),
            }),
            PrMergeState::Contradictory(reason) => Err(OrbitError::DeliveryRefused {
                cause: None,
                refusal: DeliveryRefusal::EvidenceStale,
                message: format!(
                    "delivery_evidence_stale: pull request #{pr_number} reports a contradictory merge state ({reason}); completion needs an unambiguous merged state, so the task stays in review"
                ),
            }),
            PrMergeState::Blocked(reason) => {
                self.dispatch_blocked(status, reason, pending_required)
            }
            PrMergeState::Conflict => self.dispatch_conflict(status),
            PrMergeState::Mergeable if self.scope.watch_only => Ok(self.watched(json!({
                "merged": false,
                "reason": "auto_fix_mergeable",
                "pr_number": pr_number,
                "head_sha": status.head_sha,
                "waited_seconds": self.budget.waited_seconds,
                "stale_head_observations": self.checks.head_lag.observations,
            }))),
            PrMergeState::Mergeable => self.dispatch_mergeable(status),
            PrMergeState::Pending => self.dispatch_pending(status),
        }
    }

    /// Hand the failed checks to the repair path, unless another pull request
    /// already repairs the same failure: then wait for it, and refresh onto
    /// the base once it landed.
    fn repair_checks(
        &mut self,
        auto_fix: &AutoFix,
        status: PullRequestStatus,
        failed: &[(Option<String>, String)],
    ) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery,
    {
        let refreshed = self.refresh.landed_attempted;
        match self.ask_check_repair(auto_fix, &status, failed, refreshed) {
            CheckRepair::SharedLanded(hold) => {
                if let Some(evidence) = LandedEvidence::of_shared_repair(&self.scope, &hold)?
                    && let Some(flow) = self.refresh_landed(auto_fix, &status, &evidence)?
                {
                    return Ok(flow);
                }
                let repair = self.ask_check_repair(auto_fix, &status, failed, true);
                self.repair_flow(auto_fix, repair)
            }
            repair => self.repair_flow(auto_fix, repair),
        }
    }

    /// Merge the base `evidence` names into the failed head, once per
    /// completion. `None` when that changes nothing, or a shared repair's
    /// refresh may not run, so the failed checks are repaired instead.
    fn refresh_landed(
        &mut self,
        auto_fix: &AutoFix,
        status: &PullRequestStatus,
        evidence: &LandedEvidence,
    ) -> Result<Option<DispatchFlow>, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery,
    {
        let landed = refresh_landed_base(
            &self.scope,
            auto_fix,
            status,
            self.refresh.base_candidate.as_ref(),
            evidence,
            &self.budget,
        )?;
        Ok(match landed {
            LandedRefresh::Conflicting => Some(self.dispatch_conflict(status.clone())?),
            LandedRefresh::AlreadyUpToDate => None,
            LandedRefresh::NotReserved(reason) if !evidence.shared_repair => {
                return Err(stopped(self.scope.pr_number, &reason));
            }
            LandedRefresh::NotReserved(reason) => {
                tracing::info!(
                    pr_number = self.scope.pr_number,
                    reason,
                    "pr_complete: the base refresh of a failed head was not reserved"
                );
                None
            }
            LandedRefresh::ForReview(rebased) => {
                self.refresh.landed_attempted = true;
                Some(DispatchFlow::Deliver(Box::new(
                    Delivery::RebasedForReview {
                        rebased,
                        reason: "auto_fix_landed_check_repair",
                    },
                )))
            }
            LandedRefresh::Published(to) => {
                self.pin.adopt_refreshed_candidate(Some(&to));
                self.refresh.landed_attempted = true;
                Some(DispatchFlow::ContinuePoll)
            }
        })
    }

    /// The permitted merge, resolved once until the base moves.
    fn permitted_merge(&mut self) -> Result<PermittedMerge, OrbitError>
    where
        H: RunLifecycle + HostEnvironment,
    {
        let scope = &self.scope;
        resolved_capabilities(
            &scope.observation.pull_requests,
            scope.workspace_path,
            scope.pr_number,
            &mut self.merge.capabilities,
        )
        .map_err(|error| self.context().observation_error(error))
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
                if let Some(delivery) = self.evidence().read_reconciled(previous)? {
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
        polling.map_err(|error| self.evidence().reconciliation_error(diagnostic, error))
    }

    fn dispatch_blocked(
        &mut self,
        status: PullRequestStatus,
        reason: PrMergeBlock,
        pending_required: bool,
    ) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery,
    {
        let scope = &self.scope;
        let pr_number = scope.pr_number;
        let Some(auto_fix) = scope.auto_fix.filter(|_| is_blocked_merge_state(&status)) else {
            let diagnosis = base_advance_note(
                &self.pin,
                &scope.host.run_settings().execution.delivery,
                scope.input,
                scope.workspace_path,
            )
            .unwrap_or_default();
            let message = format!(
                "pr_complete: pull request #{pr_number} cannot be merged ({reason}); \
                     branch protection or required reviews are unsatisfied and this run does \
                     not bypass them — the task stays in review.{diagnosis}"
            );
            return Err(reason.into_error(message));
        };
        match blocked_verdict(&status, self.checks.unsettled_polls, pending_required) {
            BlockedVerdict::Wait => {
                self.checks.unsettled_polls += 1;
                Ok(DispatchFlow::WaitPoll(None))
            }
            BlockedVerdict::Stop(reason) => {
                let error = stopped(pr_number, &reason.to_string());
                Err(match reason {
                    BlockedStopReason::CheckRefusal(refusal) => match refusal.delivery_refusal() {
                        Some(code) => hold_auto_fix_stop(error, code),
                        None => error,
                    },
                    BlockedStopReason::UnsatisfiedChecks => {
                        hold_auto_fix_stop(error, DeliveryRefusal::RequirementsUnsatisfied)
                    }
                })
            }
            // A repair commit on a reviewed head is reviewed again
            // before it is published; the last completion round has
            // no re-review left to give it.
            BlockedVerdict::RepairChecks(_)
                if scope.reviewed_head_sha.is_some() && !re_review_on_conflict(scope.input) =>
            {
                Err(stopped(
                    pr_number,
                    "its head is bound to a review and this completion round has no \
                         re-review left for a repair",
                ))
            }
            BlockedVerdict::RepairChecks(failed) => {
                self.repair_blocked_checks(auto_fix, status, &failed)
            }
        }
    }

    /// Settle a blocked head's failed checks against the base tip: wait on
    /// a red base, refresh onto a green one once, or repair the checks.
    fn repair_blocked_checks(
        &mut self,
        auto_fix: &AutoFix,
        status: PullRequestStatus,
        failed: &[(Option<String>, String)],
    ) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery,
    {
        let scope = &self.scope;
        let base_evidence = match base_tip_checks(
            scope.host,
            scope.pull(auto_fix, &status),
            failed,
            self.budget.observation_budget(),
        ) {
            Ok(evidence) => evidence,
            Err(auto_fix::RequiredCheckGap::Stop(error)) => return Err(error),
            Err(auto_fix::RequiredCheckGap::Read(CheckReadGap::Deferred(deferred))) => {
                self.context()
                    .repoll_after_throttled_read(auto_fix, &deferred)?;
                return Ok(DispatchFlow::ContinuePoll);
            }
            Err(auto_fix::RequiredCheckGap::Read(CheckReadGap::Unavailable(reason))) => {
                return Err(hold_auto_fix_stop(
                    stopped(scope.pr_number, &reason),
                    DeliveryRefusal::CheckEvidenceInconclusive,
                ));
            }
        };
        if let Some(evidence) = &base_evidence
            && let Some(record) = evidence.red_record()
        {
            auto_fix::record_base_red(scope.host, auto_fix, &record)?;
            return Ok(DispatchFlow::WaitPoll(Some(evidence.base_red_reason())));
        }
        if !self.refresh.landed_attempted
            && let Some(evidence) = base_evidence
        {
            return match self.refresh_landed(auto_fix, &status, &(&evidence).into())? {
                Some(flow) => Ok(flow),
                None => self.repair_checks(auto_fix, status, failed),
            };
        }
        match self.context().red_base_step(auto_fix, &status, failed)? {
            RedBaseStep::Deferred => return Ok(DispatchFlow::ContinuePoll),
            RedBaseStep::Red(reason) => return Ok(DispatchFlow::WaitPoll(Some(reason))),
            RedBaseStep::Clear => {}
        }
        self.repair_checks(auto_fix, status, failed)
    }

    fn dispatch_conflict(&mut self, status: PullRequestStatus) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery,
    {
        let scope = &self.scope;
        let (host, input, pr_number) = (scope.host, scope.input, scope.pr_number);
        // The pin may have adopted a contiguous publication from this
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
        if scope.reviewed_head_sha.is_some() {
            if !re_review_on_conflict(input) || !has_completion_recovery_checkpoint(input) {
                return Err(OrbitError::Execution(format!(
                    "review_gate_stale: pull request #{pr_number} has merge conflicts and \
                         its head is bound to a before-PR review; a conflict repair needs a \
                         fresh review before managed completion, so the task stays in review"
                )));
            }
            if let Some(auto_fix) = scope.auto_fix {
                admit_conflict_repair(host, auto_fix, pr_number, &status)?;
            }
            let rebased = rebase_conflicting_pr_branch(
                host,
                &refresh_input,
                scope.workspace_path,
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
        if self.refresh.conflict_attempted || !has_completion_recovery_checkpoint(input) {
            return Err(completion_conflict_error(pr_number));
        }
        if let Some(auto_fix) = scope.auto_fix {
            admit_conflict_repair(host, auto_fix, pr_number, &status)?;
        }
        let refreshed = refresh_conflicting_pr_branch(
            host,
            &refresh_input,
            scope.workspace_path,
            pr_number,
            &status,
        )?;
        if let (Some(auto_fix), Some(from), Some(to)) = (
            scope.auto_fix,
            self.pin.candidate_sha(),
            refreshed.as_deref(),
        ) {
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
        self.refresh.conflict_attempted = true;
        // The existing PR remains authoritative. Re-read its state
        // after the branch update rather than inferring mergeability
        // from a successful push.
        Ok(DispatchFlow::ContinuePoll)
    }

    fn dispatch_mergeable(&mut self, status: PullRequestStatus) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery,
    {
        // [ORB-23445] Evaluate the actual candidate before any merge
        // request: it may be an adopted/published repair or refreshed
        // head the pre-drive check never saw.
        let candidate = self.merge_candidate(&status);
        if let Some(held) = self.hold.evaluate(&self.scope, candidate.as_deref())? {
            return Ok(DispatchFlow::Deliver(Box::new(held)));
        }
        if self.merge.merge_requested {
            return Ok(DispatchFlow::WaitPoll(None));
        }
        let capabilities = self.permitted_merge()?;
        let scope = &self.scope;
        let pr_number = scope.pr_number;
        let condition = merge_condition_sha(
            if self.refresh.base_adopted && !scope.exact_review_required {
                None
            } else {
                scope.reviewed_head_sha.as_deref()
            },
            &self.pin,
        )
        .map(ToOwned::to_owned);
        // The verdict judged the head against one base, tip and policy.
        // Confirm all three are unchanged immediately before the merge: the
        // merge conditions only the head sha. When only the base tip advanced
        // (same base name and policy), re-read the verdict against the new
        // tip within the attempt ceiling and completion deadline instead of
        // sending a merge on stale evidence. A retarget, advance or policy
        // change in the seconds between this read and the merge request
        // below is not detected; GitHub offers no base condition to close
        // that window, so it is accepted.
        let current = match confirm_merge_base(
            &scope.observation.pull_requests,
            scope.workspace(),
            pr_number,
            self.checks.unreported.merge_base(),
            self.budget.observation_budget(),
        ) {
            Ok(current) => current,
            Err(refusal) => {
                return match refusal {
                    MergeBaseRefusal::TipAdvanced {
                        detail,
                        base,
                        from,
                        to,
                    } => self.note_base_tip_advanced(&detail, &base, &from, &to),
                    other => Err(match other.into_lost_read() {
                        Ok(lost) => self.context().base_read_error(lost),
                        Err(stale) => stale,
                    }),
                };
            }
        };
        let owed = landing_owed_hosted_checks(scope.input);
        if !owed.is_empty() {
            let Some(head) = candidate.as_deref() else {
                return Err(OrbitError::DeliveryRefused {
                    cause: None,
                    refusal: DeliveryRefusal::EvidenceStale,
                    message: format!(
                        "delivery_evidence_stale: pull request #{pr_number} has no candidate head \
                         to verify review-owed checks; no merge was sent, so the task stays in review"
                    ),
                });
            };
            let earlier = self
                .checks
                .unreported
                .fresh_required_checks(Some(head))
                .map(|checks| checks.contexts.as_slice())
                .unwrap_or_else(|| status.status_checks.as_deref().unwrap_or_default());
            match verify_final_owed_checks(head, &current, earlier, &owed) {
                Ok(()) => {}
                Err(FinalOwedCheckRefusal::HeadMismatch) => {
                    return Err(OrbitError::DeliveryRefused {
                        cause: None,
                        refusal: DeliveryRefusal::EvidenceStale,
                        message: format!(
                            "delivery_evidence_stale: pull request #{pr_number} final check read \
                             did not report head {head}; no merge was sent, so the task stays in review"
                        ),
                    });
                }
                Err(FinalOwedCheckRefusal::Failed(reason)) => {
                    return Err(OrbitError::DeliveryRefused {
                        cause: None,
                        refusal: DeliveryRefusal::RequirementsUnsatisfied,
                        message: format!(
                            "pr_complete: pull request #{pr_number} cannot be merged ({reason}); \
                             no merge was sent, so the task stays in review"
                        ),
                    });
                }
                Err(FinalOwedCheckRefusal::Disagreed(names)) => {
                    self.checks.unreported.note_inconsistent_evidence(names);
                    self.checks.unreported.invalidate_base_evidence();
                    self.budget.catch_up()?;
                    self.wait_for_next_poll(None)?;
                    return Ok(DispatchFlow::ContinuePoll);
                }
                Err(FinalOwedCheckRefusal::Waiting(names)) => {
                    self.checks.unreported.note_owed_hosted(names);
                    self.checks.unreported.invalidate_base_evidence();
                    self.budget.catch_up()?;
                    self.wait_for_next_poll(None)?;
                    return Ok(DispatchFlow::ContinuePoll);
                }
            }
        }
        let merge_failure_context = format!(
            "pr_complete: could not request {} merge on pull request #{pr_number}",
            capabilities.strategy.as_str()
        );
        let requested = request_merge(scope, capabilities.strategy, false, condition.as_deref())
            .map_err(|error| merge_request_failure(error, merge_failure_context.clone()))?;
        self.merge.preflight_bubblewrap = requested.preflight_bubblewrap;
        self.merge.merge_throttle = None;
        match requested.outcome {
            ReviewedMergeOutcome::NotSent { diagnostic } => Err(merge_request_failure(
                OrbitError::Execution(diagnostic),
                merge_failure_context,
            )),
            ReviewedMergeOutcome::Throttled { diagnostic } => {
                self.merge.merge_throttle = Some(format!("merge throttle refusal ({diagnostic})"));
                Ok(DispatchFlow::WaitPoll(None))
            }
            ReviewedMergeOutcome::InProgress { diagnostic } => {
                self.poll_in_progress_merge(&status, &diagnostic)
            }
            ReviewedMergeOutcome::Ambiguous { diagnostic } => {
                self.reconcile_ambiguous_merge(&status, &diagnostic)
            }
            ReviewedMergeOutcome::Conflict { diagnostic } => self.recover_merge_conflict(
                status,
                condition.as_deref(),
                capabilities.strategy.as_str(),
                &diagnostic,
            ),
            ReviewedMergeOutcome::Accepted { landed_commit } => {
                self.merge.requested_landed_commit = landed_commit;
                self.merge.merge_requested = true;
                // Re-read rather than assuming the request landed.
                Ok(DispatchFlow::ContinuePoll)
            }
            ReviewedMergeOutcome::BaseModified { diagnostic } => {
                self.note_base_modified(condition.as_deref(), &diagnostic)
            }
        }
    }

    /// Count a pre-merge base-tip advance (same base name and policy) before
    /// any merge is sent: hold as `delivery_evidence_stale` at the attempt
    /// ceiling or once the completion deadline leaves no poll to re-read
    /// against the new tip; otherwise wait one poll and re-read the pull
    /// request and its required checks afresh.
    fn note_base_tip_advanced(
        &mut self,
        detail: &str,
        base: &str,
        from: &str,
        to: &str,
    ) -> Result<DispatchFlow, OrbitError> {
        let pr_number = self.scope.pr_number;
        self.merge.base_tip_advances += 1;
        let advances = self.merge.base_tip_advances;
        let hold = |exhaustion: String| OrbitError::DeliveryRefused {
            cause: None,
            refusal: DeliveryRefusal::EvidenceStale,
            message: format!(
                "delivery_evidence_stale: {detail} ({exhaustion}); no merge was sent, so the \
                 task stays in review. Next step: let an --auto-fix drain pass (or dashboard \
                 Fix PR) hand the task back to completion once the base settles, or start a new \
                 delivery attempt"
            ),
        };
        if advances >= BASE_TIP_ADVANCE_REREAD_ATTEMPTS {
            return Err(hold(format!(
                "attempt {advances} of {BASE_TIP_ADVANCE_REREAD_ATTEMPTS}; reread attempt ceiling \
                 reached"
            )));
        }
        self.budget.catch_up()?;
        if self.budget.exhausted() || self.budget.last_poll() {
            return Err(hold(format!(
                "attempt {advances} of {BASE_TIP_ADVANCE_REREAD_ATTEMPTS}; completion deadline \
                 reached after {}s of {}s budget",
                self.budget.waited_seconds, self.budget.max_wait_seconds
            )));
        }
        tracing::warn!(
            pr_number,
            base,
            from,
            to,
            attempt = advances,
            ceiling = BASE_TIP_ADVANCE_REREAD_ATTEMPTS,
            "pr_complete: base tip advanced before merge; waiting one poll to re-read the pull \
             request and required checks against the new tip"
        );
        // The base moved, so clear cached merge capabilities and base/check
        // evidence so the next poll judges the new tip from fresh reads.
        self.merge.capabilities = None;
        self.checks.unreported.invalidate_base_evidence();
        self.budget.sleep_poll();
        self.budget.catch_up()?;
        if self.budget.exhausted() {
            return Err(hold(format!(
                "attempt {advances} of {BASE_TIP_ADVANCE_REREAD_ATTEMPTS}; completion deadline \
                 reached after {}s of {}s budget",
                self.budget.waited_seconds, self.budget.max_wait_seconds
            )));
        }
        Ok(DispatchFlow::ContinuePoll)
    }

    /// [ORB-14205] Count a merge refused because the base moved, failing at
    /// the attempt ceiling; otherwise wait one poll and re-read: nothing
    /// here proves the next request is permitted.
    fn note_base_modified(
        &mut self,
        condition: Option<&str>,
        diagnostic: &str,
    ) -> Result<DispatchFlow, OrbitError> {
        let pr_number = self.scope.pr_number;
        self.merge.base_modified_refusals += 1;
        let refusals = self.merge.base_modified_refusals;
        let race = format!(
            "synchronous merge attempt {refusals} of \
                 {BASE_MODIFIED_MERGE_ATTEMPTS} conditioned on {} was refused \
                 because the base branch was modified ({diagnostic})",
            condition.unwrap_or_default()
        );
        if refusals >= BASE_MODIFIED_MERGE_ATTEMPTS {
            return Err(OrbitError::Execution(format!(
                "pr_complete: on pull request #{pr_number}, {race}; that is \
                     the attempt ceiling, so the task stays in review"
            )));
        }
        tracing::warn!(
            pr_number,
            attempt = refusals,
            "pr_complete: merge refused by a concurrent base change; \
                 re-reading the pull request before asking again"
        );
        self.merge.base_race = Some(race);
        // The base moved, so its merge policy may have too.
        self.merge.capabilities = None;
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
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery,
    {
        let pr_number = self.scope.pr_number;
        let refused = |observed: String| {
            OrbitError::Execution(format!(
                "pr_complete: could not request {strategy} merge on pull request #{pr_number}: \
                 {diagnostic}; the follow-up read {observed}, so conflict recovery does not \
                 run; the task stays in review"
            ))
        };
        let fresh = self
            .scope
            .observation
            .pull_requests
            .status(StatusQuery {
                workspace: self.scope.workspace(),
                number: pr_number,
                deadline_ms: Some(self.budget.deadline_ms),
                final_pass: true,
            })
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
        if self.scope.auto_fix.is_some() && !checks::failed_checks(&fresh).is_empty() {
            return Err(refused(
                "also reported failed checks the conflict repair cannot settle from one read"
                    .into(),
            ));
        }
        self.dispatch_conflict(fresh)
    }

    fn dispatch_pending(&mut self, status: PullRequestStatus) -> Result<DispatchFlow, OrbitError>
    where
        H: RunLifecycle + HostEnvironment,
    {
        if self.scope.watch_only {
            return Ok(DispatchFlow::WaitForChecks(Box::new(status)));
        }
        // [ORB-23445] Re-evaluate before the head later becomes mergeable:
        // the reported head is the candidate that would merge.
        let candidate = self.merge_candidate(&status);
        if let Some(held) = self.hold.evaluate(&self.scope, candidate.as_deref())? {
            return Ok(DispatchFlow::Deliver(Box::new(held)));
        }
        // Auto-merge cannot retain a head condition, consult REST classic
        // branch protection, or confirm the merge base before GitHub acts.
        // Unpinned, ungated runs therefore wait for checks and merge
        // synchronously once mergeable, the same condition the pinned path
        // enforces [ORB-39484].
        Ok(DispatchFlow::WaitForChecks(Box::new(status)))
    }
}
