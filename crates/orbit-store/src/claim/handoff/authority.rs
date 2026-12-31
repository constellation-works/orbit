//! Completion authorization, revocation and landing checks.

use chrono::Utc;
use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_types::workflow::UnmetCriteriaReport;
use orbit_types::workflow::handoff::*;

use super::{AUTHORIZATION, HANDOFF, REVOCATION, START, TaskCoordination};
use crate::claim::lifecycle::{decode, invalid, row};
use crate::contract::*;
use crate::repository::task_bundle::task_history_from_events;

impl TaskCoordination {
    pub(super) fn add_handoff_authorization(
        &self,
        accepted: &AcceptedHandoff,
        approver: &str,
        source: HandoffAuthorizationSource,
        params: &mut TaskCoordinationCommitParams,
    ) -> Result<(), OrbitError> {
        let id = &accepted.handoff_id;
        if self.boundary.coordination_row(AUTHORIZATION, id)?.is_some() {
            return Ok(()); // One immutable authorization and one start per exact handoff.
        }
        let authorization = HandoffAuthorization {
            authorization_id: format!("authorization-{id}"),
            handoff_id: id.clone(),
            workspace_id: self.boundary.workspace_id().to_owned(),
            task_id: accepted.handoff.task_id.clone(),
            claim_id: accepted.handoff.claim_id.clone(),
            candidate: accepted.handoff.candidate.clone(),
            approver: approver.into(),
            created_at: Utc::now(),
            source,
        };
        let start = LandingStartRequest {
            handoff_id: id.clone(),
            authorization_id: authorization.authorization_id.clone(),
            state: LandingStartState::Pending,
            created_at: authorization.created_at,
        };
        params.rows.push(row(AUTHORIZATION, id, &authorization)?);
        params.rows.push(row(START, id, &start)?);
        Ok(())
    }

    pub(in crate::claim) fn approve_typed_handoff(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        handoff_id: &str,
        candidate: &HandoffCandidate,
        params: &mut TaskCoordinationCommitParams,
    ) -> Result<(), OrbitError> {
        let accepted = self.validate_operator_approval(auth, state, handoff_id, candidate)?;
        self.add_handoff_authorization(
            &accepted,
            &auth.machine_id,
            HandoffAuthorizationSource::Operator,
            params,
        )?;
        self.note_unreadable_report(&accepted, params)
    }

    pub(in crate::claim) fn validate_operator_approval(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        handoff_id: &str,
        candidate: &HandoffCandidate,
    ) -> Result<AcceptedHandoff, OrbitError> {
        if !auth.operator
            || state.claim.phase != ExecutionClaimPhase::HandedOff
            || state.landing_invalidated
        {
            return Err(invalid("current operator approval capability required"));
        }
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        if accepted.handoff_id != handoff_id || accepted.handoff.candidate != *candidate {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::HandoffCandidateMismatch,
            ));
        }
        let observed = self.observe_handoff(auth, candidate)?;
        if observed.required_commands != accepted.required_commands {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::ValidationRequirementsChanged,
            ));
        }
        self.validate_handoff_review(
            &accepted.handoff,
            &self.claim_ship(state)?,
            observed.review.as_ref(),
            false,
            &observed.light_delivery,
        )?;
        self.validate_handoff_evidence(
            &accepted.handoff,
            &accepted.required_commands,
            None,
            &observed.light_delivery,
        )?;
        Ok(accepted)
    }

    pub(super) fn note_unreadable_report(
        &self,
        accepted: &AcceptedHandoff,
        params: &mut TaskCoordinationCommitParams,
    ) -> Result<(), OrbitError> {
        // Approval accepts a shortfall that can be read. An unreadable newest
        // report is named on the approval itself: the change may still land,
        // but the landing then leaves the task in `review` held on that
        // report, so the approver is never told a completion they cannot
        // judge is simply accepted.
        let history =
            task_history_from_events(self.boundary.read_bundle(&accepted.handoff.task_id)?.events);
        if let Err(reason) = UnmetCriteriaReport::current_unmet(&history) {
            params.status_note = Some(format!(
                "the unmet-criteria report cannot be read ({reason}); approval still \
                 records completion authority and the change may land, but the task stays \
                 in review after landing until a person resolves the report"
            ));
        }
        Ok(())
    }

    pub(in crate::claim) fn revoke_handoff_authority(
        &self,
        auth: &ClaimInvocation,
        reason: &str,
        params: &mut TaskCoordinationCommitParams,
        effects: &mut ClaimCommitEffects,
    ) -> Result<(), OrbitError> {
        if self
            .boundary
            .coordination_row(HANDOFF, &auth.claim_id)?
            .is_none()
        {
            return Ok(());
        }
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        let id = &accepted.handoff_id;
        let Some(old) = self.boundary.coordination_row(START, id)? else {
            return Ok(());
        };
        let mut start: LandingStartRequest = decode(&old.payload_json)?;
        match start.state {
            LandingStartState::Revoked => return Ok(()),
            LandingStartState::Completed => {
                return Err(OrbitError::claim_refused(
                    ClaimRefusalKind::HandoffAlreadyLanded,
                ));
            }
            LandingStartState::Pending => {}
        }
        let revocation = HandoffRevocation {
            authorization_id: start.authorization_id.clone(),
            actor: auth.machine_id.clone(),
            reason: reason.into(),
            revoked_at: Utc::now(),
        };
        params.rows.push(row(REVOCATION, id, &revocation)?);
        start.state = LandingStartState::Revoked;
        effects.replacements.push((old, row(START, id, &start)?));
        Ok(())
    }

    /// Whether this handoff's completion authorization was recorded and then
    /// revoked: its landing-start request reads `revoked`. A handoff that was
    /// never authorized has no request, so it is not revoked.
    pub(in crate::claim) fn handoff_authority_revoked(
        &self,
        handoff_id: &str,
    ) -> Result<bool, OrbitError> {
        Ok(self
            .boundary
            .coordination_row(START, handoff_id)?
            .map(|raw| decode::<LandingStartRequest>(&raw.payload_json))
            .transpose()?
            .is_some_and(|start| start.state == LandingStartState::Revoked))
    }

    /// The unrevoked completion authorization scoped to exactly this handoff
    /// and candidate. Every landing decision re-reads it; a historical row is
    /// never permission on its own.
    pub fn current_landing_authorization(
        &self,
        accepted: &AcceptedHandoff,
    ) -> Result<HandoffAuthorization, OrbitError> {
        self.boundary
            .enter_ordinary(|| self.observe_current_landing_authorization(accepted))
    }

    /// Read the current authorization without entering the commit boundary
    /// or recovering a pending commit.
    pub fn observe_current_landing_authorization(
        &self,
        accepted: &AcceptedHandoff,
    ) -> Result<HandoffAuthorization, OrbitError> {
        let raw = self
            .boundary
            .task_coordination_row(AUTHORIZATION, &accepted.handoff_id)?
            .ok_or_else(|| invalid("handoff awaits completion approval"))?;
        let authorization: HandoffAuthorization = decode(&raw.payload_json)?;
        if authorization.handoff_id != accepted.handoff_id
            || authorization.candidate != accepted.handoff.candidate
        {
            return Err(invalid("completion authorization scope mismatch"));
        }
        if self
            .boundary
            .task_coordination_row(REVOCATION, &accepted.handoff_id)?
            .is_some()
        {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::LandingAuthorityRevoked,
            ));
        }
        Ok(authorization)
    }

    /// Move a pending outbox request to its settled state. Only a pending
    /// request settles: completion cannot resurrect a revoked request, and
    /// revocation cannot reopen a completed one.
    pub(in crate::claim) fn settle_landing_request(
        &self,
        handoff_id: &str,
        state: LandingStartState,
        effects: &mut ClaimCommitEffects,
    ) -> Result<(), OrbitError> {
        let Some(old) = self.boundary.coordination_row(START, handoff_id)? else {
            return Err(invalid("no pending landing request for this handoff"));
        };
        let mut start: LandingStartRequest = decode(&old.payload_json)?;
        if start.state != LandingStartState::Pending {
            return Err(invalid("landing request is no longer pending"));
        }
        start.state = state;
        effects
            .replacements
            .push((old, row(START, handoff_id, &start)?));
        Ok(())
    }

    /// Must be rechecked when writing merge intent. Its return value alone never
    /// authorizes a future external action; the dependent consumer owns that protocol.
    pub(in crate::claim) fn check_handoff_landing(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
    ) -> Result<(), OrbitError> {
        if !auth.operator || state.landing_invalidated {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::LandingAuthorityRevoked,
            ));
        }
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        let observation = self.observe_handoff(auth, &accepted.handoff.candidate)?;
        if observation.required_commands != accepted.required_commands {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::ValidationRequirementsChanged,
            ));
        }
        // The landing merges exactly the accepted candidate, which acceptance
        // proved is the reviewed head; recheck the pinned review evidence too.
        self.validate_handoff_review(
            &accepted.handoff,
            &self.claim_ship(state)?,
            observation.review.as_ref(),
            false,
            &observation.light_delivery,
        )?;
        self.validate_handoff_evidence(
            &accepted.handoff,
            &accepted.required_commands,
            None,
            &observation.light_delivery,
        )?;
        let authorization = self.current_landing_authorization(&accepted)?;
        if authorization.workspace_id != self.boundary.workspace_id()
            || authorization.task_id != auth.task_id
            || authorization.claim_id != auth.claim_id
        {
            return Err(invalid("completion authorization scope mismatch"));
        }
        match &authorization.source {
            HandoffAuthorizationSource::Operator => {}
            // A policy authorization lands only while the owner still grants
            // that policy; withdrawing the key stops every unlanded handoff.
            HandoffAuthorizationSource::OwnerPolicy { reference } => {
                if observation.owner_completion_authority.as_deref() != Some(reference.as_str()) {
                    return Err(invalid(
                        "owner completion policy withdrawn; restore `workflow.distributed_completion = \"done\"` \
                         or revoke this handoff",
                    ));
                }
            }
            // A grant-sourced authorization persisted before operation mode
            // was removed can no longer be rechecked, so it fails closed.
            HandoffAuthorizationSource::Grant { .. } => {
                return Err(invalid("managed completion unsupported"));
            }
        }
        Ok(())
    }
}
