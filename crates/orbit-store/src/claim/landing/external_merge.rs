//! External-merge settlement checks and stopped-attempt completion.

use chrono::Utc;
use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_types::plugin::is_full_commit_id;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::handoff::*;
use orbit_types::workflow::{
    CriteriaSettlement, MetByPipelineRecord, ObservedEvidence, PostDeployRecord,
    UnmetCriteriaReport,
};

use super::ATTEMPT;
use crate::claim::TaskCoordination;
use crate::claim::lifecycle::{decode, invalid, row};
use crate::contract::*;

/// What an operator reports of a pull request merged outside Orbit.
pub(in crate::claim) struct ExternalMerge<'a> {
    pub(in crate::claim) pull_request: u64,
    pub(in crate::claim) base_branch: &'a str,
    pub(in crate::claim) merge_commit: &'a str,
    pub(in crate::claim) note: &'a str,
    pub(in crate::claim) verified_candidate_head: Option<&'a str>,
    /// Post-handoff evidence the owner observed on this merge.
    pub(in crate::claim) observed: &'a [ObservedEvidence],
}

impl TaskCoordination {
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
    pub(in crate::claim) fn check_external_merge_settlement(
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
        if let Some(close) = &auth.verified_merge_close {
            if auth
                .handoff_observation
                .as_ref()
                .map(|proof| &proof.candidate)
                != Some(candidate)
                || close.evidence.pr_number != pull_request
                || close.evidence.base_branch != base_branch
                || close.evidence.merge_commit != merge_commit
                || !verified_candidate_head.is_some_and(is_full_commit_id)
            {
                return Err(invalid("verified merge proof differs from the settlement"));
            }
            if let Some(raw) = self.attempt_row(handoff_id)?
                && decode::<LandingAttempt>(&raw.payload_json)?.state
                    == LandingAttemptState::Dispatched
            {
                return Err(invalid("an owner landing job still carries this handoff"));
            }
            return Ok(None);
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
            self.owner_policy_unmet_hold(auth, history, || {
                UnmetCriteriaReport::settle_unmet(history, observed)
            })?
        };
        match hold {
            Some(hold) => Err(invalid(&hold)),
            None => Ok(met),
        }
    }

    /// Finish an externally merged stopped attempt under its existing authority.
    pub(in crate::claim) fn complete_external_merge_attempt(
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
}
