//! Landing attempt reads, live-attempt checks, dispatch, completion, and
//! owner-policy unmet-criteria holds.

use chrono::Utc;
use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::handoff::*;
use orbit_types::workflow::{
    CriteriaSettlement, ObservedEvidence, PostDeployRecord, UNMET_CRITERIA_HELD_EVENT,
    UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UnmetCriteriaReport, unmet_criteria_hold_comment,
    unmet_criteria_hold_note,
};

use super::{ATTEMPT, HISTORY};
use crate::claim::TaskCoordination;
use crate::claim::lifecycle::{decode, invalid, row};
use crate::contract::*;

/// The commit a landing mutation writes into: the task row's params and the
/// claim's handoff effects.
pub(in crate::claim) struct LandingCommit<'a> {
    pub(in crate::claim) params: &'a mut TaskCoordinationCommitParams,
    pub(in crate::claim) effects: &'a mut ClaimCommitEffects,
}

impl TaskCoordination {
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

    /// Refuse unless `handoff_id` is this claim's accepted handoff with a
    /// dispatched attempt.
    pub(in crate::claim) fn check_live_landing_attempt(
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
    pub(in crate::claim) fn dispatch_landing_attempt(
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
                    held_attempts: 0,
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
                            advance_attempt(&mut attempt, params, now)?;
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

    /// The held approval and its jobless successor are one journal commit.
    /// Dispatch attaches a job by handoff and attempt number, also after a crash.
    pub(in crate::claim) fn reserve_approved_landing(
        &self,
        prior: &HandoffAuthorization,
        shown: &HeldPullRequest,
        commit: LandingCommit<'_>,
    ) -> Result<(), OrbitError> {
        let id = &prior.handoff_id;
        let stale = || OrbitError::claim_refused(ClaimRefusalKind::StaleClaim);
        let old = self.attempt_row(id)?.ok_or_else(stale)?;
        let mut attempt: LandingAttempt = decode(&old.payload_json)?;
        if attempt.state != LandingAttemptState::Stopped
            || attempt.handoff_id != *id
            || attempt.task_id != prior.task_id
            || attempt.claim_id != prior.claim_id
            || attempt.authorization_id != prior.authorization_id
            || attempt.attempt != shown.attempt
            || attempt.job_run_id.as_deref() != Some(shown.hold.run_id.as_str())
        {
            return Err(stale());
        }
        let now = Utc::now();
        advance_attempt(&mut attempt, commit.params, now)?;
        attempt.updated_at = now;
        commit
            .effects
            .replacements
            .push((old, row(ATTEMPT, id, &attempt)?));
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
    /// so a readable shortfall lands as approved and completes. Approval
    /// does not accept a report nobody can read: it names the unreadable
    /// report when recorded, and this landing still leaves the task in
    /// `review` after the merge, held on that report. A `partial` criterion
    /// owed to post-handoff
    /// evidence the landing step observed on the merged head (the evidence's
    /// `post_handoff_evidence` list) does not hold: it is recorded met by the
    /// pipeline in an `unmet_criteria_met_by_pipeline` entry.
    pub(in crate::claim) fn complete_landing_attempt(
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
        if let Some(close) = &auth.verified_merge_close {
            let accepted = self.accepted_handoff(&auth.claim_id)?;
            let candidate = &accepted.handoff.candidate;
            if !auth.operator
                || !close.evidence.is_valid()
                || state.claim.phase != ExecutionClaimPhase::HandedOff
                || auth
                    .handoff_observation
                    .as_ref()
                    .map(|proof| &proof.candidate)
                    != Some(candidate)
                || candidate.delivery
                    != (HandoffDelivery::PullRequest {
                        number: close.evidence.pr_number,
                    })
                || candidate.landing_branch != close.evidence.base_branch
            {
                return Err(invalid("verified merge does not match the current landing"));
            }
        } else {
            self.check_handoff_landing(auth, state)?;
        }
        let completion_run = if auth.verified_merge_close.is_some()
            && (state.landing_invalidated || self.handoff_authority_revoked(handoff_id)?)
        {
            self.revoke_handoff_authority(auth, evidence, params, effects)?;
            None
        } else {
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
            Some(completion_run)
        };
        if let Some(close) = &auth.verified_merge_close {
            params.status = Some(TaskStatus::Done);
            params.status_note = Some(evidence.into());
            params.status_event = Some(LANDING_COMPLETED_EVENT.into());
            params.status_decision = Some(orbit_types::task::TaskDecision::ExternalMergeSettled(
                close.evidence.clone(),
            ));
            params.append_history.extend(close.history.clone());
            return Ok(None);
        }
        let completion_run = completion_run.ok_or_else(|| invalid("no active landing"))?;
        let owes =
            PostDeployRecord::read(history)?.is_some_and(|record| !record.outstanding().is_empty());
        // An owed post-deploy criterion and an unmet acceptance criterion are
        // distinct obligations: both keep the task in review, and each leaves
        // its own record.
        let CriteriaSettlement {
            hold: unmet, met, ..
        } = self.owner_policy_unmet_hold(auth, history, || {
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

    pub(in crate::claim) fn attempt_row(
        &self,
        handoff_id: &str,
    ) -> Result<Option<TaskCoordinationRow>, OrbitError> {
        self.boundary.coordination_row(ATTEMPT, handoff_id)
    }

    /// The live attempt for this claim's accepted handoff, with the row it was
    /// decoded from so a settlement can replace exactly that row.
    pub(super) fn live_attempt(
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

    /// Why a completion the owner's policy authorized must leave the task in
    /// `review`, as `weigh` judges its current unmet-criteria report: the
    /// report names a criterion the observed evidence did not meet, or is
    /// unreadable. An operator's approval accepts a readable shortfall, so
    /// nothing holds for it and nothing is recorded met then. It does not
    /// accept a report nobody can read: an unreadable current report still
    /// holds, with the unreadability reason `weigh` would have returned.
    pub(super) fn owner_policy_unmet_hold(
        &self,
        auth: &ClaimInvocation,
        history: &[TaskHistoryEntry],
        weigh: impl FnOnce() -> CriteriaSettlement,
    ) -> Result<CriteriaSettlement, OrbitError> {
        let authorization =
            self.current_landing_authorization(&self.accepted_handoff(&auth.claim_id)?)?;
        Ok(match authorization.source {
            HandoffAuthorizationSource::OwnerPolicy { .. } => weigh(),
            HandoffAuthorizationSource::Operator | HandoffAuthorizationSource::Grant { .. } => {
                match UnmetCriteriaReport::current_unmet(history) {
                    Err(reason) => CriteriaSettlement {
                        hold: Some(format!("held for review: {reason}")),
                        met: None,
                        remaining: None,
                    },
                    Ok(_) => CriteriaSettlement::default(),
                }
            }
        })
    }
}

fn advance_attempt(
    attempt: &mut LandingAttempt,
    params: &mut TaskCoordinationCommitParams,
    now: chrono::DateTime<Utc>,
) -> Result<(), OrbitError> {
    params.rows.push(row(
        HISTORY,
        &format!("{}:{}", attempt.handoff_id, attempt.attempt),
        attempt,
    )?);
    if attempt.waiting_gate() == Some(LandingWaitGate::TaskHeld) {
        attempt.held_attempts = attempt.held_attempts.saturating_add(1);
    }
    attempt.attempt = attempt
        .attempt
        .checked_add(1)
        .ok_or_else(|| invalid("landing attempt exhausted"))?;
    attempt.state = LandingAttemptState::Dispatched;
    attempt.job_run_id = None;
    attempt.evidence = None;
    attempt.created_at = now;
    Ok(())
}
