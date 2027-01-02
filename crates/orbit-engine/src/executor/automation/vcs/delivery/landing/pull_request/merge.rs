//! Base refresh, merged settlement, pinned identity, draft refusal and the
//! merge request for one landing poll.

use orbit_common::{OrbitError, PrivateVcsFailureClass};
use orbit_types::workflow::{DeliveryRefusal, POST_HANDOFF_EVIDENCE_FIELD};
use serde_json::{Value, json};

use super::poll::{LandingPoll, Step};
use crate::context::{
    HandoffLandingStep, HostEnvironment, ReviewGate, RunLifecycle, VcsEnvironment,
};
use crate::executor::automation::merge_clearance::clear_merge;
use crate::executor::automation::vcs::commit::squash_merge_fields;
use crate::executor::automation::vcs::delivery::base::refresh::{
    self as base_refresh, BaseRefreshOwner, RefreshStep,
};
use crate::executor::automation::vcs::delivery::landing::intent::reconcile_intent;
use crate::executor::automation::vcs::delivery::landing::observe::{
    ensure_no_earlier_merged_pr, observe_candidate,
};
use crate::executor::automation::vcs::delivery::landing::record::{
    behind_base, complete, delivered_elsewhere_decision_stop, hold_pr, record, refuse_pr,
    standing_hold_stop,
};
use crate::executor::automation::vcs::delivery::landing::run::{
    hold_forge_unavailable, quota_failure, transport_failure,
};
use crate::executor::automation::vcs::delivery::poll_budget::completion_budget_expired;
use crate::executor::automation::vcs::delivery::unmet_criteria::{
    PreflightBubblewrap, landed_pull_request_evidence, landing_preflight_bubblewrap,
    require_bubblewrap_before_merge,
};
use crate::executor::automation::vcs::delivery::{
    FinalOwedCheckRefusal, LostBaseRead, MergeBaseRefusal, confirm_merge_base, draft_recovery,
    resolve_permitted_merge, verify_final_owed_checks,
};
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::operations::PR_MERGE_ATTRIBUTION_FIELD;
use crate::executor::automation::vcs::pr::answer::{
    PullRequestStatus, ReviewedMergeOutcome, read_pr_status_final,
};
use crate::executor::automation::vcs::pr::{PrMergeState, classify_pr_state, merger, read_view};
use crate::executor::automation::vcs::review::OwedHostedChecks;

impl<'a, H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized> LandingPoll<'a, H> {
    pub(super) fn refresh_base(
        &self,
        status: &PullRequestStatus,
        diagnose: bool,
    ) -> Result<RefreshStep, OrbitError> {
        let context = self.context;
        // Updating the branch would create an unapproved version.
        if context.approved_hold.is_some() {
            return Ok(RefreshStep::None);
        }
        let record_update = |answered: bool| {
            if answered {
                context.record_answered_write();
            } else {
                context.record_unknown_write();
            }
        };
        base_refresh::recover(
            self.host,
            BaseRefreshOwner {
                workspace: &self.workspace,
                tasks: std::slice::from_ref(&context.task_id),
                execution: &context.handoff_id,
                candidate: &context.candidate,
                handoff_id: Some(&context.handoff_id),
                on_branch_update: Some(&record_update),
            },
            status,
            self.deadline_ms,
            diagnose,
        )
        .map_err(|error| {
            if transport_failure(&error) || quota_failure(&error).is_some() {
                error
            } else if completion_budget_expired(&error) {
                if !context.intent_open.get()
                    && !context.write_outcome_unknown()
                    && let Ok(Some(reservation)) = base_refresh::expired_reservation(
                        self.host,
                        &context.task_id,
                        &context.candidate.repository,
                        self.number,
                    )
                {
                    return self
                        .hold_expired_base_update_reservation(&reservation)
                        .unwrap_or(error);
                }
                error
            } else {
                self.stop_on(error)
            }
        })
    }

    /// Every non-merged state is read against the pinned identity first: a
    /// repointed branch or base must never receive a merge request.
    pub(super) fn ensure_pinned(&self, status: &PullRequestStatus) -> Result<(), OrbitError> {
        match self.pin.ensure_pinned_candidate(status, &self.pr_number) {
            Ok(_) => Ok(()),
            Err(error) => Err(self.stop(false, &error.to_string())?),
        }
    }

    /// A follower can hand off a PR drafted for missing evidence. Send that
    /// candidate through the existing repair flow, whose pr_open refreshes
    /// the body and marks it ready only once every gap is filled. Configured
    /// and unrelated drafts still require the operator.
    pub(super) fn refuse_draft(&self, status: &PullRequestStatus) -> Result<(), OrbitError> {
        if !(status.is_draft || status.merge_state_status.as_deref() == Some("DRAFT")) {
            return Ok(());
        }
        let context = self.context;
        let pr_number = &self.pr_number;
        let configured = self.host.run_settings().pr_config.conventions.draft;
        // Only an explicit draft carries a body to repair. A DRAFT merge
        // state without isDraft is an older answer without body evidence,
        // so refuse without an extra view.
        if !configured && status.is_draft {
            let missing = draft_recovery::handed_off_section_gaps(
                self.host,
                &self.workspace,
                &context.task_id,
                pr_number,
            )?;
            if !missing.is_empty() {
                let action = if context.automatic_repair_spent {
                    "return the preserved candidate to the backlog for a repair round"
                } else {
                    "return the claim for one automatic repair round"
                };
                let reason = format!(
                    "pull request #{pr_number} is still a section-gap draft; {}; next action: \
                     {action}. Fill the named sections or required fields, then resume pr_open \
                     to refresh the body and mark the PR ready before a new validated handoff",
                    missing.summary()
                );
                return Err(if context.automatic_repair_spent {
                    refuse_pr(
                        self.host,
                        context,
                        &self.diagnostic,
                        HandoffLandingStep::StopForRequeue,
                        &reason,
                    )?
                } else {
                    self.stop(true, &reason)?
                });
            }
        }
        let reason = if configured {
            "the delivery conventions open every pull request as a draft; next action: \
             explicitly mark the PR ready on the forge, then retry landing"
        } else {
            "no section-gap recovery evidence; next action: mark the PR ready on the \
             forge, then retry landing"
        };
        Err(self.hold(
            false,
            DeliveryRefusal::PullRequestDraft,
            &format!(
                "pull request #{pr_number} cannot be merged (the pull request is still a draft); {reason}"
            ),
        )?)
    }

    /// Stops on a state the landing cannot merge from; mergeable and pending
    /// states proceed.
    pub(super) fn stop_on_terminal_state(
        &self,
        status: &PullRequestStatus,
        state: PrMergeState,
    ) -> Result<(), OrbitError> {
        let pr_number = &self.pr_number;
        match state {
            PrMergeState::Closed => Err(self.hold(
                false,
                DeliveryRefusal::PullRequestClosed,
                &format!(
                    "pull request #{pr_number} was closed without merging; the candidate \
                     stays in review"
                ),
            )?),
            PrMergeState::Contradictory(reason) => Err(self.stop(
                false,
                &format!(
                    "pull request #{pr_number} reports a contradictory merge state \
                     ({reason}); landing needs an unambiguous merged state"
                ),
            )?),
            PrMergeState::Blocked(reason) => {
                let refusal = reason.refusal;
                let reason = format!(
                    "pull request #{pr_number} cannot be merged ({reason}); branch \
                     protection and required checks are not bypassed"
                );
                // A branch that is only behind its base is stale, not refused:
                // the repair brings it up to date and revalidates it.
                Err(if behind_base(status) {
                    self.stop(true, &reason)?
                } else if let Some(refusal) = refusal {
                    self.hold(false, refusal, &reason)?
                } else {
                    self.stop(false, &reason)?
                })
            }
            PrMergeState::Conflict => Err(self.hold(
                true,
                DeliveryRefusal::LandingConflict,
                &format!(
                    "pull request #{pr_number} conflicts with its base; the owner does not \
                     rebase unvalidated code, so a repair needs fresh validation and a new \
                     handoff"
                ),
            )?),
            // A merged pull request is settled before the pinned-identity
            // read, so it never reaches this phase.
            PrMergeState::Merged | PrMergeState::Mergeable | PrMergeState::Pending => Ok(()),
        }
    }

    fn hold_expired_base_update_reservation(
        &self,
        reservation: &orbit_types::workflow::PrBaseUpdateReservation,
    ) -> Result<OrbitError, OrbitError> {
        let cause = reservation
            .evidence
            .get("cause")
            .and_then(Value::as_str)
            .unwrap_or("unspecified");
        let no_write = if self.context.wrote() {
            "no merge was sent"
        } else {
            "no merge or other external write was sent"
        };
        let mut observation = json!({
            "base_update_reservation_expired": true,
            "reservation_execution": reservation.execution,
            "reservation_deadline_ms": reservation.deadline_ms,
            "reservation_head_sha": reservation.head_sha,
            "reservation_base_sha": reservation.base_sha,
            "reservation_pr_number": reservation.pr_number,
        });
        if let Some(cause) = reservation.evidence.get("cause").and_then(Value::as_str) {
            observation["reservation_cause"] = json!(cause);
        }
        let reason = format!(
            "pull request #{} could not be landed: persisted base-update reservation \
             (cause `{cause}`, execution `{}`, deadline_ms {}) is already expired; {no_write}, so \
             the candidate stays in review; the reservation keeps its original deadline, so the \
             owner waiting-gate sweep will not retry automatically while it remains expired \
             (a merge past the reserved head can still settle through readback; otherwise inspect \
             the pull request and reservation before explicit recovery with `orbit task \
             recover-claim`)",
            self.pr_number, reservation.execution, reservation.deadline_ms
        );
        hold_pr(
            self.host,
            self.context,
            &observation,
            false,
            DeliveryRefusal::CompletionBudgetExpired,
            &reason,
        )
    }

    /// The stop for a merge the final base read refused.
    ///
    /// A read lost to the forge (transport or quota) says nothing about the
    /// base, so it is returned as that failure: the run's settlement retries
    /// the pass and then holds it behind the typed waiting gate the owner
    /// sweep reads. After a rerun or branch update of unknown outcome the pass is
    /// not retried and a transport failure holds here.
    ///
    /// A reread stopped by the expired landing deadline holds as
    /// `delivery_completion_budget_expired`. Every other refusal, including a
    /// permanent read refusal, stops as `delivery_evidence_stale`; a moved base
    /// needs a fresh landing, not a repair of the candidate.
    fn refuse_merge_base(&self, refusal: MergeBaseRefusal) -> Result<OrbitError, OrbitError> {
        let LostBaseRead { detail, error } = match refusal.into_lost_read() {
            Ok(lost) => lost,
            Err(OrbitError::DeliveryRefused {
                refusal, message, ..
            }) => return self.hold(false, refusal, &message),
            Err(other) => return Ok(other),
        };
        let unread = operations::carry_class(&error, OrbitError::Execution(detail.clone()));
        // Settlement does not hold a transport failure that follows a rerun or
        // branch update of unknown outcome. This read sent no merge, so hold it
        // here, with no retry of the pass.
        if self.context.write_outcome_unknown() && transport_failure(&unread) {
            return Ok(hold_forge_unavailable(
                self.host,
                self.context,
                &json!({"transport_retry_exhausted": true}),
                &format!("{detail}; no merge was sent, so the candidate stays in review"),
                unread,
            ));
        }
        Ok(unread)
    }

    /// Settles a merged pull request as this handoff's delivery.
    pub(super) fn settle_merged(
        &mut self,
        process_env: &dyn VcsEnvironment,
        status: &PullRequestStatus,
        updated_head: Option<String>,
    ) -> Result<Value, OrbitError> {
        let (host, context) = (self.host, self.context);
        let delivered = match self.pin.ensure_delivered(status, &self.pr_number) {
            Ok(delivered) => delivered,
            // A merged pull request whose identity is not ours is not this
            // handoff's delivery, whatever it merged.
            Err(error) => return Err(self.stop(false, &error.to_string())?),
        };
        if self.intent.is_none()
            && let Some(held) = delivered_elsewhere_decision_stop(host, context)?
        {
            return Err(held);
        }
        let mut evidence = json!({
            "delivery": delivered.as_json(),
            "pull_request": self.number,
            "candidate": context.candidate.candidate.commit,
        });
        if let Some(head) = &updated_head {
            evidence["updated_head"] = json!(head);
        }
        if let Some(actions) = self.recovery.evidence() {
            evidence["check_recovery"] = actions;
        }
        if let Some((_, checks)) = self
            .observed_checks
            .as_ref()
            .filter(|(head, _)| head.is_some() && head.as_deref() == delivered.head_sha())
        {
            evidence["checks"] = checks.clone();
        }
        // The owner records a partial owed to this evidence met when the
        // completion write lands.
        let task_ids = std::slice::from_ref(&context.task_id);
        let preflight = self.preflight_bubblewrap.clone().or_else(|| {
            landing_preflight_bubblewrap(
                host,
                &context.task_id,
                &context.handoff_id,
                delivered.pr_number(),
                delivered.head_sha(),
            )
        });
        evidence[POST_HANDOFF_EVIDENCE_FIELD] = json!(landed_pull_request_evidence(
            host,
            &read_view(host),
            &self.workspace,
            &delivered,
            task_ids,
            preflight.as_ref(),
        ));
        let observed = observe_candidate(process_env, context, Some(status), self.view)
            .map_err(|e| self.stop_on(e))?;
        // A merge with no intent of ours is the operator's; the completion
        // record carries that in its history note.
        evidence["external_merge"] = json!(self.intent.is_none());
        if let Some(intent_id) = self.intent.take() {
            record(
                host,
                context,
                HandoffLandingStep::ResolveIntent {
                    intent_id,
                    merged: true,
                },
                Some(observed.clone()),
                &evidence,
            )?;
        }
        complete(host, context, observed, &evidence)
    }

    /// Requests the merge under a durable intent, and re-reads after a
    /// refusal caused by a concurrent base change.
    ///
    /// An answer that a merge is already in progress never sends another
    /// merge. It takes the same read-only observations completion allows and
    /// holds when they do not show the pinned head merged.
    pub(super) fn request_merge(
        &mut self,
        process_env: &dyn VcsEnvironment,
        status: &PullRequestStatus,
        updated_head: bool,
    ) -> Result<Step, OrbitError> {
        let (host, context) = (self.host, self.context);
        let candidate = &context.candidate;
        let number = self.number;
        let pr_number = self.pr_number.clone();
        if self.deadline_passed()? {
            return Err(self.timeout(&[])?);
        }
        if updated_head && let Step::Continue = self.wait_for_current_gates(status)? {
            return Ok(Step::Continue);
        }
        let capabilities = resolve_permitted_merge(host, &self.workspace_path, &pr_number)
            .map_err(|error| {
                operations::carry_class(
                    &error,
                    OrbitError::Execution(format!(
                        "handoff_land: no permitted merge method for pull request \
                         #{pr_number}: {error}"
                    )),
                )
            })?;
        if self.deadline_passed()? {
            return Err(self.timeout(&[])?);
        }
        let observed = observe_candidate(process_env, context, Some(status), self.view)
            .map_err(|e| self.stop_on(e))?;
        if observed.repository != capabilities.repository {
            return Err(self.stop(
                false,
                &format!(
                    "pull request #{pr_number} belongs to repository \
                     '{}', not the handoff's '{}'",
                    capabilities.repository, candidate.repository
                ),
            )?);
        }
        // A refused request never reached the merge, so each request after
        // the first carries its own intent id: the store replays a mutation
        // it has already recorded under the same id.
        let intent_id = if self.base_modified_refusals == 0 {
            format!("{}:{pr_number}", context.handoff_id)
        } else {
            format!(
                "{}:{pr_number}:{}",
                context.handoff_id,
                self.base_modified_refusals + 1
            )
        };
        // Durable before the external mutation: a lost reply after this
        // point is uncertainty the next attempt reconciles.
        let head = self
            .pin
            .candidate_sha()
            .unwrap_or(&candidate.candidate.commit)
            .to_string();
        let bubblewrap = if !context.operator_approved {
            require_bubblewrap_before_merge(
                host,
                &read_view(host),
                &self.workspace,
                &pr_number,
                Some(&head),
                std::slice::from_ref(&context.task_id),
            )?
        } else {
            None
        };
        let preflight = bubblewrap
            .as_ref()
            .map(|coverage| PreflightBubblewrap::new(&pr_number, &head, coverage.clone()));
        self.preflight_bubblewrap = preflight.clone();
        if self.diagnostic["status_observations"].as_u64().unwrap_or(0) > 1 {
            ensure_no_earlier_merged_pr(
                host,
                context,
                &self.diagnostic,
                (self.max_wait_seconds > 0).then_some(self.deadline_ms),
            )?;
        }
        // The verdict judged a base, its tip and its required-check policy.
        // Reread them now, before the intent is recorded and the merge sent,
        // and refuse with no merge if any moved. GitHub's merge conditions
        // only the head sha: a retarget, advance or policy change in the
        // seconds between this read and the merge request below is not
        // detected, and that window is accepted.
        if context.approved_hold.is_some()
            && !self
                .unreported
                .merge_base()
                .is_some_and(|base| base.matches_base_branch(&candidate.landing_branch))
        {
            return Err(self.hold(
                false,
                DeliveryRefusal::EvidenceStale,
                "the pull request base no longer matches the approved version",
            )?);
        }
        let current = match confirm_merge_base(
            &read_view(host),
            &self.workspace,
            &pr_number,
            self.unreported.merge_base(),
            (self.max_wait_seconds > 0).then_some(self.deadline_ms),
        ) {
            Ok(current) => current,
            Err(refusal) => return Err(self.refuse_merge_base(refusal)?),
        };
        let earlier = self
            .unreported
            .fresh_required_checks(Some(&head))
            .map(|checks| checks.contexts.as_slice())
            .unwrap_or_else(|| status.status_checks.as_deref().unwrap_or_default());
        match verify_final_owed_checks(&head, &current, earlier, &context.owed_hosted_checks) {
            Ok(()) => {}
            Err(FinalOwedCheckRefusal::HeadMismatch) => {
                return Err(self.hold(
                    false,
                    DeliveryRefusal::EvidenceStale,
                    &format!(
                        "pull request #{pr_number} final check read did not report head {head}; \
                         no merge was sent, so the candidate stays in review"
                    ),
                )?);
            }
            Err(FinalOwedCheckRefusal::Failed(reason)) => {
                return Err(self.stop(
                    false,
                    &format!(
                        "pull request #{pr_number}: {reason}; the review owed it to that check; \
                         no merge was sent, so the candidate stays in review"
                    ),
                )?);
            }
            Err(FinalOwedCheckRefusal::Disagreed(names)) => {
                self.unreported.note_inconsistent_evidence(names.clone());
                self.record_observed_owed(Some(&head), &OwedHostedChecks::Waiting(names.clone()));
                self.note_elapsed()?;
                if self.max_wait_seconds == 0
                    || self.waited_seconds >= self.max_wait_seconds
                    || self.deadline_passed()?
                {
                    return Err(self.timeout(&names)?);
                }
                self.unreported.invalidate_base_evidence();
                self.wait_one_poll()?;
                return Ok(Step::Continue);
            }
            Err(FinalOwedCheckRefusal::Waiting(names)) => {
                self.unreported.note_owed_hosted(names.clone());
                self.record_observed_owed(Some(&head), &OwedHostedChecks::Waiting(names.clone()));
                self.note_elapsed()?;
                if self.max_wait_seconds == 0
                    || self.waited_seconds >= self.max_wait_seconds
                    || self.deadline_passed()?
                {
                    return Err(self.timeout(&names)?);
                }
                self.unreported.invalidate_base_evidence();
                self.wait_one_poll()?;
                return Ok(Step::Continue);
            }
        }
        let mut intent_evidence = json!({
            "sending": "pull_request_merge",
            "pull_request": number,
            "strategy": capabilities.strategy.as_str(),
            "candidate": candidate.candidate.commit,
            "head": head,
        });
        if let Some(coverage) = &bubblewrap {
            intent_evidence[POST_HANDOFF_EVIDENCE_FIELD] = json!([coverage]);
        }
        // The synchronous mutation carries the pinned head, so the
        // provider itself refuses a candidate that moved. A base-modified
        // refusal comes back as a value, so the intent is resolved below.
        let mut request = json!({
            "pr": pr_number,
            "strategy": capabilities.strategy.as_str(),
            "auto": false,
            "reviewed_head_sha": head,
            "report_base_modified": true,
            "report_merge_not_sent": true,
            "workspace_path": self.workspace_path,
            (PR_MERGE_ATTRIBUTION_FIELD): context.merge_attribution,
        });
        // This read only words the squash message, which can come from the
        // candidate's own commits. The clearance below judges the task.
        let tasks = match host.get_task(&context.task_id) {
            Ok(task) => vec![task],
            Err(error) => {
                tracing::warn!(
                    task_id = %context.task_id,
                    %error,
                    "handoff_land: squash message composed from the candidate's commits"
                );
                Vec::new()
            }
        };
        if let Value::Object(request) = &mut request {
            request.extend(squash_merge_fields(
                host,
                &self.workspace,
                &tasks,
                Some(&candidate.base_branch),
                &head,
                &pr_number,
            )?);
        }
        // Asked here, not where the wait began: a decision can be opened while
        // the checks run.
        if let Some(held) = standing_hold_stop(host, context, "before merging")? {
            return Err(held);
        }
        self.recheck_completion_hold()?;
        let send_merge = merger(host)?;
        record(
            host,
            context,
            HandoffLandingStep::PublishIntent {
                intent_id: intent_id.clone(),
            },
            Some(observed),
            &intent_evidence,
        )?;
        self.intent = Some(intent_id.clone());
        // The last read before the send: everything the request needs is ready.
        let clearance = match clear_merge(host, std::slice::from_ref(&context.task_id)) {
            Ok(clearance) => clearance,
            Err(error) => {
                self.resolve_merge_intent(
                    false,
                    &json!({"reconciled": "merge_unsent", "pull_request": number}),
                )?;
                return Err(match error {
                    OrbitError::DeliveryRefused {
                        refusal, message, ..
                    } => self.hold(false, refusal, &message)?,
                    error => self.stop_on(error),
                });
            }
        };
        let response = match send_merge(request, clearance) {
            Ok(response) => response,
            // The host's quota guard refused the merge before starting the
            // process, so it never reached GitHub: discharge the intent as
            // unmerged and let the run hold on the quota. Any other failure
            // may have been sent, so its intent stays open for the next
            // attempt to reconcile against the pull request.
            Err(error)
                if error.private_vcs_failure().is_some_and(|failure| {
                    failure.class == PrivateVcsFailureClass::LocalMergeQuotaRefused
                }) =>
            {
                let throttle = error
                    .private_vcs_failure()
                    .and_then(|failure| failure.read_throttle.as_ref());
                self.resolve_merge_intent(
                    false,
                    &json!({
                        "reconciled": "merge_unsent",
                        "pull_request": number,
                        "quota_resource": throttle.and_then(|t| t.resource.clone()),
                        "reset_epoch_seconds": throttle.and_then(|t| t.reset_epoch_seconds),
                    }),
                )?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        let refusal = match ReviewedMergeOutcome::from_response(&response) {
            ReviewedMergeOutcome::NotSent { diagnostic } => {
                self.resolve_merge_intent(
                    false,
                    &json!({
                        "reconciled": "merge_unsent",
                        "pull_request": number,
                        "diagnostic": diagnostic,
                    }),
                )?;
                let reason = format!(
                    "pull request #{number} could not be merged: {diagnostic}; no merge request reached GitHub, so the candidate stays in review; retry landing when the forge is available"
                );
                return Err(hold_forge_unavailable(
                    host,
                    context,
                    &json!({"transport_retry_exhausted": true}),
                    &reason,
                    OrbitError::Execution(reason.clone()),
                ));
            }
            // Merged is what the provider reports, not what we asked for.
            ReviewedMergeOutcome::Accepted { .. } => {
                self.merge_accepted = true;
                return Ok(Step::Continue);
            }
            ReviewedMergeOutcome::BaseModified { diagnostic: text } => text,
            ReviewedMergeOutcome::InProgress { diagnostic } => {
                return self.observe_in_progress_merge(process_env, &diagnostic);
            }
            // This caller does not opt into completion's reconciliation or
            // its conflict read, so neither answer reaches it.
            ReviewedMergeOutcome::Throttled { diagnostic }
            | ReviewedMergeOutcome::Ambiguous { diagnostic }
            | ReviewedMergeOutcome::Conflict { diagnostic } => {
                return Err(OrbitError::Execution(diagnostic));
            }
        };
        self.base_modified_refusals += 1;
        let refusals = self.base_modified_refusals;
        tracing::warn!(
            pull_request = number,
            attempt = refusals,
            "handoff_land: merge refused by a concurrent base change; re-reading the \
             pull request before asking again"
        );
        // The provider refused, so nothing merged: resolve the intent as
        // unmerged by reading the pull request, as reconciliation does. A
        // pull request that did merge still completes here.
        if let Some(completed) =
            reconcile_intent(host, context, &intent_id, self.view, preflight.as_ref())?
        {
            return Ok(Step::Done(completed));
        }
        self.intent = None;
        if refusals >= operations::BASE_MODIFIED_MERGE_ATTEMPTS {
            return Err(self.stop(
                false,
                &format!(
                    "pull request #{pr_number} was refused {refusals} \
                     merge requests because the base branch was modified ({refusal}); \
                     the attempt ceiling is reached"
                ),
            )?);
        }
        // Wait one normal poll, then re-read before asking again.
        self.wait_one_poll()?;
        Ok(Step::Continue)
    }

    /// Ends a landing whose budget is spent, recording its timeout stop. An
    /// open merge intent means the merge request was sent, and that request
    /// may have run past the deadline, so the pull request is read before any
    /// stop. The read is the final-pass read without the deadline: a
    /// deadline-bounded read would be refused as expired at this point. A
    /// merged pinned head completes the landing. Otherwise the intent resolves
    /// as unmerged, since the store refuses a stop while an intent is open.
    pub(super) fn stop_at_deadline(
        &mut self,
        process_env: &dyn VcsEnvironment,
        owed: &[String],
    ) -> Result<Value, OrbitError> {
        if self.intent.is_some() {
            let status = read_pr_status_final(self.host, &self.workspace, &self.pr_number)?;
            if let Some(completed) = self.complete_explicit_merge(process_env, &status)? {
                return Ok(completed);
            }
            self.release_intent_at_deadline()?;
            // The merge was sent only after every owed check passed, so an
            // open intent must not report them as still owed.
            return Err(self.timeout(&[])?);
        }
        Err(self.timeout(owed)?)
    }

    /// Read-only observations while GitHub already has this merge in flight.
    ///
    /// The counter is the same ceiling completion uses, and it is independent
    /// of base-modification retries. A read completes the landing only when it
    /// reports the pinned head merged. The merge is never sent again. A
    /// deadline that arrives first keeps the existing landing timeout.
    fn observe_in_progress_merge(
        &mut self,
        process_env: &dyn VcsEnvironment,
        diagnostic: &str,
    ) -> Result<Step, OrbitError> {
        let attempts = operations::BASE_MODIFIED_MERGE_ATTEMPTS;
        for reads in 1..=attempts {
            // The first observation is the reconciliation read the landing
            // has always taken after an in-progress answer, so it is not
            // bounded by the deadline. The intent then resolves only after a
            // read of this pull request, even when the merge request itself
            // ran past the deadline. Later reads follow a wait within budget.
            let status = if reads == 1 {
                read_pr_status_final(self.host, &self.workspace, &self.pr_number)?
            } else {
                self.read_confirming_status()?
            };
            if let Some(done) = self.complete_explicit_merge(process_env, &status)? {
                return Ok(Step::Done(done));
            }
            if self.in_progress_budget_spent()? {
                return self.stop_in_progress_at_deadline();
            }
            if reads < attempts {
                self.wait_one_poll()?;
                if self.in_progress_budget_spent()? {
                    return self.stop_in_progress_at_deadline();
                }
            }
        }
        self.resolve_merge_intent(
            false,
            &json!({
                "reconciled": "pull_request_open",
                "pull_request": self.number,
                "observations": attempts,
            }),
        )?;
        let pr_number = self.pr_number.clone();
        Err(self.hold(
            false,
            DeliveryRefusal::MergeInProgress,
            &format!(
                "pull request #{pr_number} merge is already in progress ({diagnostic}); \
                 {attempts} read-only observations did not show the pinned head merged; \
                 the landing holds and does not send another merge request"
            ),
        )?)
    }

    /// Explicit merged evidence is landing's existing bar: a merged state and
    /// a delivered pin for this head. Anything else keeps observing.
    fn complete_explicit_merge(
        &mut self,
        process_env: &dyn VcsEnvironment,
        status: &PullRequestStatus,
    ) -> Result<Option<Value>, OrbitError> {
        if !matches!(classify_pr_state(status), PrMergeState::Merged) {
            return Ok(None);
        }
        match self.pin.ensure_delivered(status, &self.pr_number) {
            Ok(_) => Ok(Some(self.settle_merged(process_env, status, None)?)),
            Err(error) => {
                self.resolve_merge_intent(
                    true,
                    &json!({
                        "reconciled": "pull_request_merged",
                        "pull_request": self.number,
                        "delivery_error": error.to_string(),
                    }),
                )?;
                Err(self.stop(false, &error.to_string())?)
            }
        }
    }

    fn in_progress_budget_spent(&mut self) -> Result<bool, OrbitError> {
        self.note_elapsed()?;
        if self.deadline_passed()? {
            return Ok(true);
        }
        Ok(self.max_wait_seconds > 0 && self.waited_seconds >= self.max_wait_seconds)
    }

    /// The wait budget ended before the observation ceiling. Resolve the open
    /// intent so the existing timeout can record, and do not claim the
    /// ceiling was reached.
    fn stop_in_progress_at_deadline(&mut self) -> Result<Step, OrbitError> {
        self.release_intent_at_deadline()?;
        Err(self.timeout(&[])?)
    }

    /// Resolves an open intent as unmerged for a deadline stop, after a read
    /// showed the pull request open.
    fn release_intent_at_deadline(&mut self) -> Result<(), OrbitError> {
        self.resolve_merge_intent(
            false,
            &json!({
                "reconciled": "pull_request_open",
                "pull_request": self.number,
                "reason": "landing deadline",
            }),
        )
    }

    fn resolve_merge_intent(&mut self, merged: bool, evidence: &Value) -> Result<(), OrbitError> {
        let Some(intent_id) = self.intent.take() else {
            return Ok(());
        };
        record(
            self.host,
            self.context,
            HandoffLandingStep::ResolveIntent { intent_id, merged },
            None,
            evidence,
        )
    }
}
