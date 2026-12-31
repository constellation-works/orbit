//! A dashboard approval answers one completion hold on one accepted pull request.
//! The original policy authorization remains immutable and separately readable.

use chrono::Utc;
use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_types::workflow::current_completion_hold;
use orbit_types::workflow::handoff::*;
use serde::{Deserialize, Serialize};

use super::{START, TaskCoordination};
use crate::claim::landing::LandingCommit;
use crate::claim::lifecycle::{decode, invalid, row};
use crate::contract::{ClaimInspection, ClaimInvocation};
use crate::repository::task_bundle::{task_from_bundle, task_history_from_events};

const HELD_APPROVAL: &str = "distributed-held-pr-approval-v1";

#[derive(Deserialize, Serialize)]
struct HeldApproval {
    previous_authorization_id: String,
    shown: HeldPullRequest,
    authorization: HandoffAuthorization,
}

impl TaskCoordination {
    /// An extra permission for a specific hold, never a replacement for the
    /// current policy authority (including revocation and shortfall checks).
    pub fn approved_completion_hold(
        &self,
        prior: &HandoffAuthorization,
    ) -> Result<Option<orbit_types::workflow::CompletionHold>, OrbitError> {
        self.boundary
            .enter_ordinary(|| self.observe_approved_completion_hold(prior))
    }

    /// [`Self::approved_completion_hold`] without entering the commit boundary,
    /// so it never recovers a pending commit. For reports that write nothing.
    pub fn observe_approved_completion_hold(
        &self,
        prior: &HandoffAuthorization,
    ) -> Result<Option<orbit_types::workflow::CompletionHold>, OrbitError> {
        let Some(raw) = self
            .boundary
            .task_coordination_row(HELD_APPROVAL, &prior.handoff_id)?
        else {
            return Ok(None);
        };
        let record: HeldApproval = decode(&raw.payload_json)?;
        let approved = record.authorization;
        if record.previous_authorization_id != prior.authorization_id
            || !matches!(prior.source, HandoffAuthorizationSource::OwnerPolicy { .. })
            || approved.source != HandoffAuthorizationSource::Operator
            || approved.workspace_id != prior.workspace_id
            || approved.task_id != prior.task_id
            || approved.claim_id != prior.claim_id
            || approved.handoff_id != prior.handoff_id
            || approved.candidate != prior.candidate
            || approved.candidate.delivery
                != (HandoffDelivery::PullRequest {
                    number: record.shown.number,
                })
        {
            return Err(invalid("held pull request approval scope mismatch"));
        }
        Ok(Some(record.shown.hold))
    }

    pub(in crate::claim) fn approve_held_pull_request(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        accepted: &AcceptedHandoff,
        shown: &HeldPullRequest,
        commit: LandingCommit<'_>,
    ) -> Result<(), OrbitError> {
        let stale = || OrbitError::claim_refused(ClaimRefusalKind::StaleClaim);
        let id = &accepted.handoff_id;
        let prior = self.current_landing_authorization(accepted)?;
        let policy = auth
            .handoff_observation
            .as_ref()
            .and_then(|o| o.owner_completion_authority.as_ref());
        if !auth.operator
            || auth.run.is_some()
            || state.unresolved_merge_intent.is_some()
            || !matches!(&prior.source, HandoffAuthorizationSource::OwnerPolicy { reference }
                if policy == Some(reference))
            || prior.workspace_id != self.boundary.workspace_id()
            || prior.task_id != auth.task_id
            || prior.claim_id != auth.claim_id
            || prior.candidate.delivery
                != (HandoffDelivery::PullRequest {
                    number: shown.number,
                })
            || shown.hold.run_id.trim().is_empty()
        {
            return Err(stale());
        }
        let bundle = self.boundary.read_bundle(&auth.task_id)?;
        let history = task_history_from_events(bundle.events.clone());
        let task = task_from_bundle(bundle);
        if task.hold.is_some()
            || current_completion_hold(task.status, &history) != Some(&shown.hold)
        {
            return Err(stale());
        }
        let old = self
            .boundary
            .coordination_row(START, id)?
            .ok_or_else(stale)?;
        let start: LandingStartRequest = decode(&old.payload_json)?;
        if self.approved_completion_hold(&prior)?.is_some()
            || start.state != LandingStartState::Pending
            || start.handoff_id != *id
            || start.authorization_id != prior.authorization_id
        {
            return Err(stale());
        }
        let record = HeldApproval {
            previous_authorization_id: prior.authorization_id.clone(),
            shown: shown.clone(),
            authorization: HandoffAuthorization {
                authorization_id: format!("held-approval-{id}"),
                approver: auth.machine_id.clone(),
                source: HandoffAuthorizationSource::Operator,
                created_at: Utc::now(),
                ..prior.clone()
            },
        };
        // The claim mutation emits last_event into task history, including
        // when the status stays in review. Attach the exact decision once.
        commit.params.status_note = Some(
            serde_json::to_string(&record.shown).map_err(|_| invalid("cannot record approval"))?,
        );
        commit.params.rows.push(row(HELD_APPROVAL, id, &record)?);
        self.reserve_approved_landing(&prior, shown, commit)
    }
}
