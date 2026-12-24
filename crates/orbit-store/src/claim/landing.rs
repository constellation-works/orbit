//! The owner's durable landing attempt for an authorized handoff.
//!
//! The outbox in [`super::handoff`] records *that* a handoff may land. This
//! module records the single live attempt to land it: one attempt per handoff
//! at a time, reserved before any owner job is created, settled only against
//! verified merge evidence, and never advanced while an external merge intent
//! is unresolved.
//!
//! Nothing here performs or observes an external merge. Completion re-runs the
//! same authority and evidence rechecks the merge-intent write runs, inside the
//! claim journal transaction, so a revoked, stale or re-validated candidate
//! cannot reach `review -> done` through this path either.

use chrono::Utc;
use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_types::plugin::is_full_commit_id;
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::handoff::*;
use orbit_types::workflow::{
    CriteriaSettlement, MetByPipelineRecord, ObservedEvidence, PostDeployRecord,
    UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UnmetCriteriaReport,
    unmet_criteria_hold_comment, unmet_criteria_hold_note,
};

use super::TaskCoordination;
use super::lifecycle::{decode, invalid, row};
use crate::contract::*;

const ATTEMPT: &str = "distributed-landing-attempt-v1";

const HISTORY: &str = "distributed-landing-attempt-history-v1";

const RETRY: &str = "distributed-landing-retry-v1";

/// The commit a landing mutation writes into: the task row's params and the
/// claim's handoff effects.
pub(super) struct LandingCommit<'a> {
    pub(super) params: &'a mut TaskCoordinationCommitParams,
    pub(super) effects: &'a mut ClaimCommitEffects,
}

/// An operator's landing stop: its reason and how the candidate may be recovered.
pub(super) struct LandingStopRequest<'a> {
    pub(super) reason: &'a str,
    pub(super) disposition: LandingStopDisposition,
}

/// What an operator reports of a pull request merged outside Orbit.
pub(super) struct ExternalMerge<'a> {
    pub(super) pull_request: u64,
    pub(super) base_branch: &'a str,
    pub(super) merge_commit: &'a str,
    pub(super) note: &'a str,
    pub(super) verified_candidate_head: Option<&'a str>,
    /// Post-handoff evidence the owner observed on this merge.
    pub(super) observed: &'a [ObservedEvidence],
}

impl TaskCoordination {
    /// The immutable operator receipt for this handoff and request key.
    pub fn landing_retry_receipt(
        &self,
        handoff_id: &str,
        request_key: &str,
    ) -> Result<Option<LandingRetryReceipt>, OrbitError> {
        self.boundary.enter_ordinary(|| {
            self.boundary
                .coordination_row(RETRY, &retry_id(handoff_id, request_key))?
                .map(|r| decode(&r.payload_json))
                .transpose()
        })
    }

    /// A specific attempt, including its retained stopped evidence after retry.
    pub fn landing_attempt_record(
        &self,
        handoff_id: &str,
        number: u32,
    ) -> Result<Option<LandingAttempt>, OrbitError> {
        self.boundary.enter_ordinary(|| {
            if let Some(raw) = self.attempt_row(handoff_id)? {
                let attempt: LandingAttempt = decode(&raw.payload_json)?;
                if attempt.attempt == number {
                    return Ok(Some(attempt));
                }
            }
            self.boundary
                .coordination_row(HISTORY, &format!("{handoff_id}:{number}"))?
                .map(|r| decode(&r.payload_json))
                .transpose()
        })
    }

    /// [`Self::landing_attempt`] without entering the commit boundary, so it
    /// never recovers a pending commit. For reports that write nothing.
    pub fn observe_landing_attempt(
        &self,
        handoff_id: &str,
    ) -> Result<Option<LandingAttempt>, OrbitError> {
        self.boundary
            .task_coordination_row(ATTEMPT, handoff_id)?
            .map(|r| decode(&r.payload_json))
            .transpose()
    }

    pub(super) fn verify_reserved_landing_retry(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        request: &LandingRetryRequest,
    ) -> Result<(), OrbitError> {
        if state.claim.phase != ExecutionClaimPhase::HandedOff {
            return Err(OrbitError::claim_refused(ClaimRefusalKind::StaleClaim));
        }
        self.check_handoff_landing(auth, state)?;
        let receipt: LandingRetryReceipt = decode(
            &self
                .boundary
                .coordination_row(RETRY, &retry_id(&request.handoff_id, &request.request_key))?
                .ok_or_else(|| invalid("retry receipt missing"))?
                .payload_json,
        )?;
        let attempt: LandingAttempt = decode(
            &self
                .attempt_row(&request.handoff_id)?
                .ok_or_else(|| invalid("retry attempt missing"))?
                .payload_json,
        )?;
        if attempt.attempt != receipt.attempt || attempt.state != LandingAttemptState::Dispatched {
            return Err(OrbitError::claim_refused(ClaimRefusalKind::StaleClaim));
        }
        Ok(())
    }

    pub(super) fn attach_landing_retry(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        handoff_id: &str,
        request_key: &str,
        run_id: &str,
        commit: LandingCommit<'_>,
    ) -> Result<(), OrbitError> {
        let LandingCommit { params, effects } = commit;
        let receipt: LandingRetryReceipt = decode(
            &self
                .boundary
                .coordination_row(RETRY, &retry_id(handoff_id, request_key))?
                .ok_or_else(|| invalid("retry receipt missing"))?
                .payload_json,
        )?;
        let attempt: LandingAttempt = decode(
            &self
                .attempt_row(handoff_id)?
                .ok_or_else(|| invalid("retry attempt missing"))?
                .payload_json,
        )?;
        if attempt.attempt != receipt.attempt {
            return Err(OrbitError::claim_refused(ClaimRefusalKind::StaleClaim));
        }
        self.dispatch_landing_attempt(
            auth,
            state,
            handoff_id,
            Some(&run_id.to_string()),
            params,
            effects,
        )
    }

    pub(super) fn reserve_landing_retry(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        request: &LandingRetryRequest,
        params: &mut TaskCoordinationCommitParams,
        effects: &mut ClaimCommitEffects,
    ) -> Result<(), OrbitError> {
        if !auth.operator || state.claim.phase != ExecutionClaimPhase::HandedOff {
            return Err(invalid("current operator handed-off context required"));
        }
        if request.request_key.trim().is_empty()
            || request.request_key.len() > 128
            || request.reason.trim().is_empty()
            || request.reason.len() > 2000
        {
            return Err(invalid("retry requires a bounded request key and reason"));
        }
        self.check_handoff_landing(auth, state)?;
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        if accepted.handoff_id != request.handoff_id
            || accepted.handoff.candidate.candidate.commit != request.expected_candidate_commit
            || accepted.handoff.candidate.base.commit != request.expected_base_commit
        {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::HandoffCandidateMismatch,
            ));
        }
        let raw = self
            .attempt_row(&request.handoff_id)?
            .ok_or_else(|| invalid("retry requires a prior attempt"))?;
        let attempt: LandingAttempt = decode(&raw.payload_json)?;
        if attempt.attempt != request.expected_latest_attempt
            || attempt.state != request.expected_latest_state
        {
            return Err(OrbitError::claim_refused(ClaimRefusalKind::StaleClaim));
        }
        match attempt.state {
            LandingAttemptState::Stopped => {}
            LandingAttemptState::Dispatched if attempt.job_run_id.is_some() => {
                // Eligibility comes from this owner's durable run, not request
                // state, missing liveness, reservation age, or a caller boolean.
                self.terminal_landing_job_evidence(&attempt)?;
            }
            LandingAttemptState::Dispatched if state.unresolved_merge_intent.is_some() => {}
            _ => return Err(invalid("retry requires a stopped or uncertain landing")),
        }
        self.dispatch_landing_attempt(auth, state, &request.handoff_id, None, params, effects)?;
        let number =
            if attempt.state == LandingAttemptState::Dispatched && attempt.job_run_id.is_none() {
                attempt.attempt
            } else {
                attempt
                    .attempt
                    .checked_add(1)
                    .ok_or_else(|| invalid("landing attempt exhausted"))?
            };
        params.rows.push(row(
            RETRY,
            &retry_id(&request.handoff_id, &request.request_key),
            &LandingRetryReceipt {
                request: request.clone(),
                actor: auth.machine_id.clone(),
                attempt: number,
                created_at: Utc::now(),
            },
        )?);
        params.status_note = Some(request.reason.clone());
        params.status_event = Some("landing_retry_reserved".into());
        Ok(())
    }

    /// Prove the attached run belongs to this exact owner dispatch and has
    /// irreversibly ended. Read in the reservation's admission section; terminal
    /// job states cannot be restarted in place. The scoped action key fences
    /// foreign/misattached runs even when their IDs or input resemble this one.
    fn terminal_landing_job_evidence(
        &self,
        attempt: &LandingAttempt,
    ) -> Result<String, OrbitError> {
        let snapshot = self.boundary.snapshot()?;
        let jobs = snapshot.job_run();
        let run_id = attempt
            .job_run_id
            .as_deref()
            .ok_or_else(|| invalid("terminal owner landing job evidence required"))?;
        if jobs
            .get_automation_key(
                self.boundary.workspace_id(),
                &format!("landing:{}:{}", attempt.handoff_id, attempt.attempt),
            )?
            .as_deref()
            != Some(run_id)
        {
            return Err(invalid("landing job does not match the owner dispatch key"));
        }
        let run = jobs
            .get(self.boundary.workspace_id(), run_id)?
            .ok_or_else(|| invalid("terminal owner landing job evidence missing"))?;
        if run.job_id != "task_landing_pipeline"
            || run
                .input
                .as_ref()
                .and_then(|input| input.get("handoff_id"))
                .and_then(serde_json::Value::as_str)
                != Some(attempt.handoff_id.as_str())
            || run
                .input
                .as_ref()
                .and_then(|input| input.get("task_id"))
                .and_then(serde_json::Value::as_str)
                != Some(attempt.task_id.as_str())
            || !run.state.is_terminal()
        {
            return Err(invalid("exact terminal owner landing job required"));
        }
        Ok(format!(
            "Owner landing job '{run_id}' is terminal ({}); retained for guarded recovery",
            run.state
        ))
    }

    /// The latest attempt for each handoff. Historical stops remain available
    /// through `landing_attempt_record`. Read-only owner inspection.
    pub fn landing_attempts(&self) -> Result<Vec<LandingAttempt>, OrbitError> {
        self.boundary.enter_ordinary(|| {
            self.boundary
                .coordination_rows(ATTEMPT)?
                .iter()
                .map(|r| decode(&r.payload_json))
                .collect()
        })
    }

    pub fn landing_attempt(&self, handoff_id: &str) -> Result<Option<LandingAttempt>, OrbitError> {
        self.attempt_row(handoff_id)?
            .map(|r| decode(&r.payload_json))
            .transpose()
    }

    fn attempt_row(&self, handoff_id: &str) -> Result<Option<TaskCoordinationRow>, OrbitError> {
        self.boundary.coordination_row(ATTEMPT, handoff_id)
    }

    /// The live attempt for this claim's accepted handoff, with the row it was
    /// decoded from so a settlement can replace exactly that row.
    fn live_attempt(
        &self,
        auth: &ClaimInvocation,
        handoff_id: &str,
    ) -> Result<(TaskCoordinationRow, LandingAttempt), OrbitError> {
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        if accepted.handoff_id != handoff_id {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::HandoffIdentityMismatch,
            ));
        }
        let raw = self
            .attempt_row(handoff_id)?
            .ok_or_else(|| invalid("no landing attempt is dispatched for this handoff"))?;
        let attempt: LandingAttempt = decode(&raw.payload_json)?;
        if attempt.state != LandingAttemptState::Dispatched {
            return Err(invalid("landing attempt is already settled"));
        }
        Ok((raw, attempt))
    }

    /// Refuse unless `handoff_id` is this claim's accepted handoff with a
    /// dispatched attempt.
    pub(super) fn check_live_landing_attempt(
        &self,
        auth: &ClaimInvocation,
        handoff_id: &str,
    ) -> Result<(), OrbitError> {
        self.live_attempt(auth, handoff_id).map(|_| ())
    }

    /// Open the one live attempt for `handoff_id`, or attach the owner job that
    /// carries an already open attempt.
    ///
    /// `job_run_id` is the whole distinction. `None` opens an attempt: the
    /// first one, or the next after a stop or a proven terminal owner job. `Some`
    /// attaches that job to the open attempt and refuses to replace a different
    /// job — a second consumer has to open its own attempt, and the merge-intent
    /// guard still refuses a second external merge either way.
    ///
    /// Opening requires the same current landing authority the merge-intent
    /// write requires, so a revoked or invalidated handoff never reaches a job.
    pub(super) fn dispatch_landing_attempt(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        handoff_id: &str,
        job_run_id: Option<&String>,
        params: &mut TaskCoordinationCommitParams,
        effects: &mut ClaimCommitEffects,
    ) -> Result<(), OrbitError> {
        if !auth.operator
            || state.claim.phase != ExecutionClaimPhase::HandedOff
            || state.landing_invalidated
        {
            return Err(invalid("current operator landing context required"));
        }
        if job_run_id.is_some_and(|run_id| run_id.trim().is_empty()) {
            return Err(invalid("landing job run identity required"));
        }
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        if accepted.handoff_id != handoff_id {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::HandoffIdentityMismatch,
            ));
        }
        let authorization = self.current_landing_authorization(&accepted)?;
        let now = Utc::now();
        match self.attempt_row(handoff_id)? {
            None => {
                let attempt = LandingAttempt {
                    handoff_id: handoff_id.into(),
                    authorization_id: authorization.authorization_id,
                    task_id: auth.task_id.clone(),
                    claim_id: auth.claim_id.clone(),
                    attempt: 1,
                    state: LandingAttemptState::Dispatched,
                    job_run_id: job_run_id.cloned(),
                    evidence: None,
                    created_at: now,
                    updated_at: now,
                };
                params.rows.push(row(ATTEMPT, handoff_id, &attempt)?);
            }
            Some(old) => {
                let mut attempt: LandingAttempt = decode(&old.payload_json)?;
                if attempt.state == LandingAttemptState::Merged {
                    return Err(OrbitError::claim_refused(
                        ClaimRefusalKind::HandoffAlreadyLanded,
                    ));
                }
                match job_run_id {
                    // A dispatched attempt may advance only with exact terminal
                    // owner-job evidence. Archive the reconciled stop atomically
                    // with its successor; never clear an uncertain merge intent.
                    None => {
                        if attempt.state == LandingAttemptState::Dispatched
                            && attempt.job_run_id.is_some()
                        {
                            let evidence = self.terminal_landing_job_evidence(&attempt)?;
                            attempt.state = LandingAttemptState::Stopped;
                            attempt.evidence = Some(evidence);
                            attempt.updated_at = now;
                        }
                        if attempt.state != LandingAttemptState::Dispatched
                            || attempt.job_run_id.is_some()
                        {
                            params.rows.push(row(
                                HISTORY,
                                &format!("{handoff_id}:{}", attempt.attempt),
                                &attempt,
                            )?);
                            attempt.attempt = attempt
                                .attempt
                                .checked_add(1)
                                .ok_or_else(|| invalid("landing attempt exhausted"))?;
                            attempt.state = LandingAttemptState::Dispatched;
                            attempt.job_run_id = None;
                            attempt.evidence = None;
                            attempt.created_at = now;
                        }
                    }
                    Some(run_id) => {
                        if attempt.state != LandingAttemptState::Dispatched {
                            return Err(invalid("landing attempt is not open"));
                        }
                        if attempt
                            .job_run_id
                            .as_ref()
                            .is_some_and(|recorded| recorded != run_id)
                        {
                            return Err(invalid("a landing attempt is already in flight"));
                        }
                        attempt.job_run_id = Some(run_id.clone());
                    }
                }
                attempt.authorization_id = authorization.authorization_id;
                attempt.updated_at = now;
                effects
                    .replacements
                    .push((old, row(ATTEMPT, handoff_id, &attempt)?));
            }
        }
        params.status_event = Some("landing_dispatched".into());
        Ok(())
    }

    /// Complete an authorized landing. `evidence` is the owner's verified merge
    /// evidence — the provider's merged pull request or the local target ref —
    /// recorded in task history alongside the transition it permitted.
    /// Persisted unresolved criteria, including a prior handoff's obligations,
    /// leave the task in `review` until an operator records them met.
    ///
    /// A landing the owner's completion policy authorized also leaves the
    /// task in `review` while its implementer's current report names an unmet
    /// criterion, as `task_complete` does: it records an
    /// `unmet_criteria_held` entry and returns the comment to write beside
    /// it, whether or not a post-deploy criterion is also owed. An operator's
    /// approval of this handoff is the person's decision the hold waits for,
    /// so it lands as approved. A `partial` criterion owed to post-handoff
    /// evidence the landing step observed on the merged head (the evidence's
    /// `post_handoff_evidence` list) does not hold: it is recorded met by the
    /// pipeline in an `unmet_criteria_met_by_pipeline` entry.
    pub(super) fn complete_landing_attempt(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        handoff_id: &str,
        evidence: &str,
        history: &[TaskHistoryEntry],
        commit: LandingCommit<'_>,
    ) -> Result<Option<String>, OrbitError> {
        let LandingCommit { params, effects } = commit;
        if evidence.trim().is_empty() {
            return Err(invalid("verified merge evidence required"));
        }
        if state.unresolved_merge_intent.is_some() {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::UnresolvedMergeIntent,
            ));
        }
        // Full recheck: operator context, current authorization, no revocation,
        // trusted candidate observation and digest-pinned validation evidence.
        self.check_handoff_landing(auth, state)?;
        let (old, mut attempt) = self.live_attempt(auth, handoff_id)?;
        let completion_run = attempt
            .job_run_id
            .clone()
            .unwrap_or_else(|| handoff_id.to_string());
        attempt.state = LandingAttemptState::Merged;
        attempt.evidence = Some(evidence.into());
        attempt.updated_at = Utc::now();
        effects
            .replacements
            .push((old, row(ATTEMPT, handoff_id, &attempt)?));
        self.settle_landing_request(handoff_id, LandingStartState::Completed, effects)?;
        let owes =
            PostDeployRecord::read(history)?.is_some_and(|record| !record.outstanding().is_empty());
        // An owed post-deploy criterion and an unmet acceptance criterion are
        // distinct obligations: both keep the task in review, and each leaves
        // its own record.
        let CriteriaSettlement {
            hold: unmet, met, ..
        } = self.owner_policy_unmet_hold(auth, || {
            UnmetCriteriaReport::settle(
                history,
                &ObservedEvidence::from_completion_evidence(evidence),
            )
        })?;
        params.status = (!owes && unmet.is_none()).then_some(TaskStatus::Done);
        params.status_note = Some(evidence.into());
        params.status_event = Some(LANDING_COMPLETED_EVENT.into());
        if let Some(met) = met {
            let note = met.note();
            let already_recorded = history
                .iter()
                .rev()
                .find(|entry| entry.event == UNMET_CRITERIA_MET_BY_PIPELINE_EVENT)
                .is_some_and(|entry| entry.note.as_deref() == Some(note.as_str()));
            if !already_recorded {
                params.append_history.push(
                    TaskHistoryEntry::new(
                        Utc::now(),
                        "system",
                        UNMET_CRITERIA_MET_BY_PIPELINE_EVENT,
                    )
                    .with_note(Some(note)),
                );
            }
        }
        Ok(unmet.map(|reason| {
            params.append_history.push(
                TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_HELD_EVENT)
                    .with_note(Some(unmet_criteria_hold_note(&reason, &completion_run))),
            );
            unmet_criteria_hold_comment(&reason, &completion_run)
        }))
    }

    /// Why a completion the owner's policy authorized must leave the task in
    /// `review`, as `weigh` judges its current unmet-criteria report: the
    /// report names a criterion the observed evidence did not meet, or is
    /// unreadable. Nothing holds under an operator's approval, and nothing is
    /// recorded met then.
    fn owner_policy_unmet_hold(
        &self,
        auth: &ClaimInvocation,
        weigh: impl FnOnce() -> CriteriaSettlement,
    ) -> Result<CriteriaSettlement, OrbitError> {
        let authorization =
            self.current_landing_authorization(&self.accepted_handoff(&auth.claim_id)?)?;
        Ok(match authorization.source {
            HandoffAuthorizationSource::OwnerPolicy { .. } => weigh(),
            HandoffAuthorizationSource::Operator | HandoffAuthorizationSource::Grant { .. } => {
                CriteriaSettlement::default()
            }
        })
    }

    /// Check a [`ClaimMutation::SettleExternalMerge`]: `pull_request`, merged
    /// into `base_branch`, is exactly the candidate pull request of the
    /// claim's accepted handoff on its landing branch; its landing stopped at
    /// a verified head under authority that still stands, or an operator
    /// revoked that authority; no owner landing job still carries it and no
    /// merge intent is unresolved; and the task owes no criterion after
    /// deploy. Any other unrevoked handoff is refused: approval or the owner
    /// landing job completes it.
    ///
    /// The task's unmet-criteria report is weighed here, as `history` holds it
    /// in this commit, against the evidence the owner observed. An unreadable
    /// report is refused under any authority. Otherwise standing authority
    /// follows [`Self::complete_landing_attempt`]: an operator's approval
    /// accepted the shortfall. Revoked authority observes nothing. Returns the
    /// criteria the evidence met, to record with the settlement.
    pub(super) fn check_external_merge_settlement(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        handoff_id: &str,
        merge: &ExternalMerge<'_>,
        history: &[TaskHistoryEntry],
    ) -> Result<Option<MetByPipelineRecord>, OrbitError> {
        let ExternalMerge {
            pull_request,
            base_branch,
            merge_commit,
            verified_candidate_head,
            observed,
            ..
        } = *merge;
        if !auth.operator || state.claim.phase != ExecutionClaimPhase::HandedOff {
            return Err(invalid(
                "current operator handoff settlement context required",
            ));
        }
        if merge_commit.trim().is_empty() {
            return Err(invalid("verified merge evidence required"));
        }
        if state.unresolved_merge_intent.is_some() {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::UnresolvedMergeIntent,
            ));
        }
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        if accepted.handoff_id != handoff_id {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::HandoffIdentityMismatch,
            ));
        }
        let revoked = self.handoff_authority_revoked(handoff_id)?;
        if revoked && !observed.is_empty() {
            return Err(invalid(
                "a handoff whose completion authority is revoked observes no post-handoff evidence",
            ));
        }
        if !revoked {
            let stopped = self
                .attempt_row(handoff_id)?
                .map(|raw| decode::<LandingAttempt>(&raw.payload_json))
                .transpose()?
                .is_some_and(|attempt| attempt.state == LandingAttemptState::Stopped);
            if !stopped || !verified_candidate_head.is_some_and(is_full_commit_id) {
                return Err(invalid(
                    "handoff completion authority is not revoked; a stopped attempt and owner-verified candidate head are required",
                ));
            }
            self.check_handoff_landing(auth, state)?;
        }
        if let Some(raw) = self.attempt_row(handoff_id)?
            && decode::<LandingAttempt>(&raw.payload_json)?.state == LandingAttemptState::Dispatched
        {
            return Err(invalid("an owner landing job still carries this handoff"));
        }
        let candidate = &accepted.handoff.candidate;
        if candidate.delivery
            != (HandoffDelivery::PullRequest {
                number: pull_request,
            })
            || candidate.landing_branch != base_branch
        {
            return Err(invalid(
                "the merged pull request is not this handoff's candidate on its landing branch",
            ));
        }
        if PostDeployRecord::read(history)?.is_some_and(|record| !record.outstanding().is_empty()) {
            return Err(invalid("the task owes acceptance criteria after deploy"));
        }
        // An approval accepts a shortfall that can be read, not an unreadable report.
        if let Err(reason) = UnmetCriteriaReport::current_unmet(history) {
            return Err(invalid(&format!("held for review: {reason}")));
        }
        let CriteriaSettlement { hold, met, .. } = if revoked {
            UnmetCriteriaReport::settle_unmet(history, &[])
        } else {
            self.owner_policy_unmet_hold(auth, || {
                UnmetCriteriaReport::settle_unmet(history, observed)
            })?
        };
        match hold {
            Some(hold) => Err(invalid(&hold)),
            None => Ok(met),
        }
    }

    /// Finish an externally merged stopped attempt under its existing authority.
    pub(super) fn complete_external_merge_attempt(
        &self,
        handoff_id: &str,
        evidence: &str,
        effects: &mut ClaimCommitEffects,
    ) -> Result<(), OrbitError> {
        let old = self
            .attempt_row(handoff_id)?
            .ok_or_else(|| invalid("stopped landing attempt required"))?;
        let mut attempt: LandingAttempt = decode(&old.payload_json)?;
        attempt.state = LandingAttemptState::Merged;
        attempt.evidence = Some(evidence.into());
        attempt.updated_at = Utc::now();
        effects
            .replacements
            .push((old, row(ATTEMPT, handoff_id, &attempt)?));
        self.settle_landing_request(handoff_id, LandingStartState::Completed, effects)
    }

    /// Stop the live attempt with durable evidence. The task stays in `review`
    /// with its authorization intact; a repair is a new validated handoff.
    ///
    /// A `repairable` stop — the candidate conflicts with, or is stale
    /// against, its base [ORB-14261], or its pull request fails a hosted
    /// check the candidate caused [ORB-15956] — makes that new handoff
    /// automatic. The
    /// handoff's authority is revoked so nothing lands it, and the outcome
    /// tells the caller what becomes of the claim: an original claim waits in
    /// `repair_pending` with its task back `in-progress` for one repair leaf;
    /// a claim that already is that repair fails and blocks its task with
    /// both attempts' human reasons. The raw stop string, including an
    /// `owner_landing_refusal` diagnostic, stays on the landing attempt.
    ///
    /// A `requeue` stop — the candidate fails its own required check
    /// [ORB-16890] — revokes the handoff's
    /// authority too, and the claim ends: the task returns to the backlog
    /// with the accepted candidate and the stop's human reason kept for its
    /// next run, owner or follower, which repairs that candidate. Past
    /// [`LANDING_REPAIR_BUDGET`] such returns the task blocks instead, with
    /// every counted stop's reason, and the candidate is still kept.
    pub(super) fn stop_landing_attempt(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        handoff_id: &str,
        stop: LandingStopRequest<'_>,
        commit: LandingCommit<'_>,
    ) -> Result<LandingStop, OrbitError> {
        let LandingStopRequest {
            reason,
            disposition,
        } = stop;
        let LandingCommit { params, effects } = commit;
        if !auth.operator || state.claim.phase != ExecutionClaimPhase::HandedOff {
            return Err(invalid("current operator landing context required"));
        }
        if reason.trim().is_empty() {
            return Err(invalid("stopping a landing requires evidence"));
        }
        if state.unresolved_merge_intent.is_some() {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::UnresolvedMergeIntent,
            ));
        }
        let (old, mut attempt) = self.live_attempt(auth, handoff_id)?;
        let evidence = LandingStopEvidence::parse(reason);
        let displayed = orbit_common::security::redaction::redact_all(evidence.operator_reason());
        attempt.state = LandingAttemptState::Stopped;
        attempt.evidence = Some(reason.to_string());
        attempt.updated_at = Utc::now();
        effects
            .replacements
            .push((old, row(ATTEMPT, handoff_id, &attempt)?));
        params.status_note = Some(displayed.clone());
        params.status_event = Some("landing_stopped".into());
        if disposition == LandingStopDisposition::Requeue {
            return self
                .requeue_landing_repair(auth, state, &displayed, &evidence, params, effects);
        }
        if disposition == LandingStopDisposition::Hold {
            return Ok(LandingStop::Stopped);
        }
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        match &state.claim.repair {
            None => {
                self.revoke_handoff_authority(
                    auth,
                    &format!(
                        "landing stopped on a repairable failure; an automatic repair \
                         replaces this handoff: {displayed}"
                    ),
                    params,
                    effects,
                )?;
                params.status = Some(TaskStatus::InProgress);
                params.status_note = Some(format!(
                    "{displayed}; the candidate waits for one automatic repair leaf, which \
                     re-applies it onto the current base, revalidates it and hands it off again"
                ));
                Ok(LandingStop::Repair)
            }
            Some(first) => {
                self.revoke_handoff_authority(
                    auth,
                    &format!("the automatic repair's landing stopped again: {displayed}"),
                    params,
                    effects,
                )?;
                params.status = Some(TaskStatus::Blocked);
                Ok(LandingStop::Blocked(repair_exhausted_comment(
                    first,
                    &state.claim.claim_id,
                    &accepted,
                    &displayed,
                )))
            }
        }
    }

    /// [ORB-16890] End a claim whose candidate fails its own required check:
    /// keep the accepted candidate with the stop's human reason for the
    /// task's next run and return the task to the backlog, or block it once
    /// the landing repair budget is spent.
    fn requeue_landing_repair(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        displayed: &str,
        evidence: &LandingStopEvidence,
        params: &mut TaskCoordinationCommitParams,
        effects: &mut ClaimCommitEffects,
    ) -> Result<LandingStop, OrbitError> {
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        let candidate = &accepted.handoff.candidate;
        let pull_request = match &candidate.delivery {
            HandoffDelivery::PullRequest { number } => Some(number.to_string()),
            _ => None,
        };
        // A pull request's head branch is on `origin`, so a run on
        // any host can fetch the candidate from it.
        let published = pull_request.is_some();
        let producing_run_id = state
            .bound_run
            .as_ref()
            .map(|run| run.run_id.trim())
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let redacted_cause = orbit_types::task::bounded_landing_repair_cause(displayed);
        let kept = Box::new(PreservedClaimCandidate {
            candidate: ClaimCandidateRef {
                branch: candidate.source_branch.clone(),
                head_sha: candidate.candidate.commit.clone(),
                pull_request: pull_request.clone(),
                pull_request_head: None,
                source_run_id: producing_run_id.clone(),
                // The leaf delivered it: the candidate is complete.
                failed_step_id: None,
                published,
                durable_ref: None,
                carry_failure: None,
                interrupted_review: None,
                landing_stop: Some(redacted_cause.clone()),
                source_claim_id: Some(state.claim.claim_id.clone()),
                source_machine_id: Some(state.claim.executed_on.machine_id.clone()),
                landing_handoff_id: Some(accepted.handoff_id.clone()),
            },
            task_spec_digest: self.full_task(&auth.task_id)?.spec_digest(),
            recorded_at: Utc::now().to_rfc3339(),
        });
        let events = self.boundary.read_bundle_lightweight(&auth.task_id)?.events;
        let spent = landing_repairs_spent(events.iter().map(|event| event.event_type.as_str()));
        let checked_head = match evidence {
            LandingStopEvidence::OwnerRefusal(refusal) => refusal
                .observation
                .pointer("/pr/head/value")
                .and_then(serde_json::Value::as_str)
                .filter(|head| is_full_commit_id(head)),
            _ => None,
        }
        .unwrap_or(&candidate.candidate.commit);
        let repair_evidence = orbit_types::task::LandingRepairEvidence {
            handoff_id: accepted.handoff_id.clone(),
            claim_id: state.claim.claim_id.clone(),
            machine_id: state.claim.executed_on.machine_id.clone(),
            failed_head_sha: checked_head.to_string(),
            preserved_head_sha: (checked_head != candidate.candidate.commit)
                .then(|| candidate.candidate.commit.clone()),
            branch: candidate.source_branch.clone(),
            producing_run_id,
            pull_request,
            cause: redacted_cause,
            attempt: u32::try_from(spent + 1).unwrap_or(u32::MAX),
            budget: u32::try_from(LANDING_REPAIR_BUDGET).unwrap_or(u32::MAX),
        };
        if spent >= LANDING_REPAIR_BUDGET {
            self.revoke_handoff_authority(
                auth,
                &format!(
                    "the candidate failed its own required check at landing again and the \
                     task's landing repair budget is spent: {displayed}"
                ),
                params,
                effects,
            )?;
            params.status = Some(TaskStatus::Blocked);
            params.status_note = Some(format!(
                "{displayed}; the landing repair budget ({LANDING_REPAIR_BUDGET} backlog returns) \
                 is spent, so the task is blocked for an operator"
            ));
            params.status_decision = Some(orbit_types::task::TaskDecision::LandingRepairExhausted(
                repair_evidence,
            ));
            let earlier = requeued_since_exhaustion(&events);
            let comment =
                repair_budget_comment(&earlier, &state.claim.claim_id, &accepted, displayed);
            return Ok(LandingStop::RepairBudgetExhausted { comment, kept });
        }
        self.revoke_handoff_authority(
            auth,
            &format!(
                "landing stopped on a required check the candidate fails; the task's next run \
                 repairs this candidate: {displayed}"
            ),
            params,
            effects,
        )?;
        params.status = Some(TaskStatus::Backlog);
        params.status_note = Some(format!(
            "{displayed}; the claim ends and the task returns to the backlog, where its next run \
             repairs this candidate and publishes it again (landing repair {} of \
             {LANDING_REPAIR_BUDGET})",
            spent + 1
        ));
        params.status_decision = Some(orbit_types::task::TaskDecision::LandingRepairRequeued(
            repair_evidence,
        ));
        Ok(LandingStop::Requeue(kept))
    }
}

/// What a landing stop did to its claim.
pub(super) enum LandingStop {
    /// The claim stays handed off and the task in `review`.
    Stopped,
    /// The claim waits for one automatic repair leaf.
    Repair,
    /// The automatic repair is spent: the claim fails and the task blocks with
    /// this comment.
    Blocked(String),
    /// [ORB-16890] The claim ends and the task returns to the backlog; the
    /// claim keeps this candidate for the task's next run.
    Requeue(Box<PreservedClaimCandidate>),
    /// [ORB-16890] The landing repair budget is spent: the claim fails, the
    /// task blocks with this comment, and the claim keeps the candidate.
    RepairBudgetExhausted {
        comment: String,
        kept: Box<PreservedClaimCandidate>,
    },
}

/// The notes of the landing repair requeues the budget counted, oldest first.
fn requeued_since_exhaustion(events: &[orbit_types::task::TaskEventRowV2]) -> Vec<String> {
    let mut notes = Vec::new();
    for event in events {
        match event.event_type.as_str() {
            LANDING_REPAIR_REQUEUED_EVENT => notes.push(format!(
                "{}: {}",
                event.at.to_rfc3339(),
                event.note.as_deref().unwrap_or("no note recorded")
            )),
            LANDING_REPAIR_EXHAUSTED_EVENT => notes.clear(),
            _ => {}
        }
    }
    notes
}

/// The blocked task's comment once its landing repair budget is spent: this
/// stop's candidate and reason, and every counted requeue's note.
fn repair_budget_comment(
    earlier: &[String],
    claim_id: &str,
    accepted: &AcceptedHandoff,
    reason: &str,
) -> String {
    let mut comment = format!(
        "Landing repair budget exhausted: the handed-off candidate failed its own required \
         check at landing again after {} backlog returns, so the task is blocked for an \
         operator. The candidate is kept for the run after the task is unblocked.\n\n\
         This attempt (claim {claim_id}, handoff {}): {}\nStopped: {reason}\n\nEarlier stops:",
        earlier.len(),
        accepted.handoff_id,
        describe_candidate(&accepted.handoff.candidate),
    );
    for note in earlier {
        comment.push_str(&format!("\n- {note}"));
    }
    comment
}

fn retry_id(handoff_id: &str, request_key: &str) -> String {
    orbit_common::security::release::sha256_hex(format!("{handoff_id}\0{request_key}").as_bytes())
}

/// The blocked task's comment: both attempts' candidates and the human
/// reason each stop recorded, so an operator sees why the automatic repair
/// could not land either. A diagnostic object stays on the attempt.
fn repair_exhausted_comment(
    first: &ClaimRepair,
    repair_claim_id: &str,
    repaired: &AcceptedHandoff,
    reason: &str,
) -> String {
    let first_reason = LandingStopEvidence::parse(&first.stop_evidence);
    let first_reason = first_reason.operator_reason();
    let reason = LandingStopEvidence::parse(reason);
    let reason = reason.operator_reason();
    format!(
        "Automatic repair exhausted: the repaired handoff's landing stopped again, so the \
         task is blocked for an operator.\n\n\
         First attempt (claim {}, handoff {}): {}\nStopped: {first_reason}\n\n\
         Repair attempt (claim {repair_claim_id}, handoff {}): {}\nStopped: {reason}",
        first.repairs_claim_id,
        first.handoff_id,
        describe_candidate(&first.candidate),
        repaired.handoff_id,
        describe_candidate(&repaired.handoff.candidate),
    )
}

fn describe_candidate(candidate: &HandoffCandidate) -> String {
    let delivery = match &candidate.delivery {
        HandoffDelivery::PullRequest { number } => format!("pull request #{number}"),
        HandoffDelivery::LocalCandidate => "owner-local candidate".to_string(),
        HandoffDelivery::NoDiff { .. } => "no-diff delivery".to_string(),
        HandoffDelivery::AlreadyLanded {
            covering_commit, ..
        } => format!("already landed in {covering_commit}"),
    };
    format!(
        "candidate {} on base {} from branch '{}', {delivery}",
        candidate.candidate.commit, candidate.base.commit, candidate.source_branch
    )
}
