//! Resolve an accepted handoff to its owning execution claim, and name the
//! values that retry its stopped landing.

use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_store::contract::{ClaimInspection, ExecutionClaimPhase};
use orbit_types::task::Task;
use orbit_types::workflow::handoff::{AcceptedHandoff, LandingAttempt, LandingAttemptState};

use super::pr_closure::unsettled_task_claim_with;
use crate::app::task;
use crate::runtime::Stored;

/// The recorded values `orbit task retry-handoff` compares before it retries a
/// stopped landing.
#[derive(Debug, Clone)]
pub(crate) struct StoppedLanding {
    pub(crate) handoff_id: String,
    pub(crate) candidate_commit: String,
    pub(crate) base_commit: String,
    pub(crate) attempt: u32,
}

impl StoppedLanding {
    /// `None` unless `attempt` is a stopped attempt of `accepted`.
    pub(crate) fn of(accepted: &AcceptedHandoff, attempt: &LandingAttempt) -> Option<Self> {
        (attempt.handoff_id == accepted.handoff_id && attempt.state == LandingAttemptState::Stopped)
            .then(|| Self {
                handoff_id: accepted.handoff_id.clone(),
                candidate_commit: accepted.handoff.candidate.candidate.commit.clone(),
                base_commit: accepted.handoff.candidate.base.commit.clone(),
                attempt: attempt.attempt,
            })
    }
}

/// Resolve a handoff to the claim that owns it. Claims are few and the
/// handoff identity is a digest of the accepted record, so this is an exact
/// match rather than a search over task state.
pub(crate) fn landing_claim(
    rt: &Stored,
    handoff_id: &str,
) -> Result<(ClaimInspection, AcceptedHandoff), OrbitError> {
    for claim in task::resolve_execution_claims(rt)? {
        let Some(accepted) = rt
            .stores()
            .tasks()
            .find_accepted_handoff(&claim.claim.claim_id)?
        else {
            continue;
        };
        if accepted.handoff_id == handoff_id {
            return Ok((claim, accepted));
        }
    }
    Err(OrbitError::ClaimRefused {
        kind: ClaimRefusalKind::NotCurrent,
        message: format!("no accepted handoff '{handoff_id}' is current on this owner"),
    })
}

/// `task`'s stopped landing, read without recovering a pending commit. `None`
/// when its handoff or attempt cannot be read, or the attempt has not stopped.
pub(crate) fn observe_stopped_landing(rt: &Stored, task: &Task) -> Option<StoppedLanding> {
    let claim = unsettled_task_claim_with(rt, task, true).ok()??;
    if claim.claim.phase != ExecutionClaimPhase::HandedOff {
        return None;
    }
    let tasks = rt.stores().tasks();
    let accepted = tasks
        .observe_accepted_handoff(&claim.claim.claim_id)
        .ok()??;
    let attempt = tasks.observe_landing_attempt(&accepted.handoff_id).ok()??;
    StoppedLanding::of(&accepted, &attempt)
}

/// The command that retries a stopped landing. The operator supplies the reason
/// and request key; a `landing` that could not be read stays a placeholder.
pub(crate) fn retry_handoff_command(
    owner_workspace: &str,
    landing: Option<&StoppedLanding>,
) -> String {
    let (handoff, candidate, base, attempt) = match landing {
        Some(landing) => (
            landing.handoff_id.clone(),
            landing.candidate_commit.clone(),
            landing.base_commit.clone(),
            landing.attempt.to_string(),
        ),
        None => (
            "<handoff-id>".into(),
            "<accepted-commit>".into(),
            "<accepted-base>".into(),
            "<latest-attempt>".into(),
        ),
    };
    format!(
        "orbit task retry-handoff '{handoff}' --owner-workspace '{owner_workspace}' \
         --candidate '{candidate}' --base '{base}' --attempt '{attempt}' --state stopped \
         --reason '<reason>' --request '<request-key>'"
    )
}
