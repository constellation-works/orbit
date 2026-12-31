//! Accepting, approving and revoking a follower's task handoff.

use orbit_common::OrbitError;
use orbit_store::contract::{
    ClaimInvocation, ClaimMutation, ClaimMutationOutcome, ClaimMutationResult, HandoffObservation,
};
#[cfg(feature = "test-support")]
use orbit_types::workflow::handoff::LandingStartRequest;
use orbit_types::workflow::handoff::{LandingAttemptState, TaskHandoff};

use crate::app::port::JobDrain;
use crate::app::port::ReviewLandingDispatch;
use crate::app::review::ReviewLandingDispatchPort;
use crate::app::review::flaky::record_frictions;
use crate::app::review::ledger::record_certificate;
use crate::app::run::JobDrainPort;
use crate::app::task;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

pub fn accepted_task_handoff(
    rt: &Stored,
    claim_id: &str,
) -> Result<orbit_types::workflow::handoff::AcceptedHandoff, OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    rt.stores()
        .tasks()
        .find_accepted_handoff(claim_id)?
        .ok_or_else(|| OrbitError::InvalidInput("typed handoff unavailable".into()))
}

#[cfg(feature = "test-support")]
/// Accepting a completion-authorized handoff records its landing-start
/// request; the owner landing job is dispatched from that request here, so
/// no drain has to be running for authorized work to land.
/// A review-only handoff records no request and dispatches nothing.
///
/// An accepted before-PR handoff's certificate is recorded in this
/// owner's review store, so after-landing coverage excludes the reviewed
/// tree as it does for the owner's own gate [ORB-13895]. A replayed
/// acceptance records it again, which is a no-op.
pub fn accept_task_handoff(
    rt: &Run,
    context: &ClaimInvocation,
    request_id: &str,
    handoff: TaskHandoff,
    observation: HandoffObservation,
) -> Result<ClaimMutationResult, OrbitError> {
    accept_task_handoff_outcome(rt, context, request_id, handoff, observation)
        .map(|outcome| outcome.result)
}

/// [`accept_task_handoff`], also reporting whether this call
/// committed the acceptance rather than replaying its receipt.
pub(crate) fn accept_task_handoff_outcome(
    rt: &Run,
    context: &ClaimInvocation,
    request_id: &str,
    handoff: TaskHandoff,
    observation: HandoffObservation,
) -> Result<ClaimMutationOutcome, OrbitError> {
    let claim_id = handoff.claim_id.clone();
    // A worker cannot owe a criterion its pilot finding did not type.
    task::check_owed_criteria(
        rt.stored(),
        &task::get_task(rt.stored(), &handoff.task_id)?,
        &handoff.owed_criteria,
    )?;
    let context = context.clone().with_handoff_observation(observation);
    let outcome = task::mutate_execution_claim_outcome(
        rt.host(),
        Some(&context),
        request_id,
        &ClaimMutation::AcceptHandoff(handoff),
    )?;
    record_handoff_review_certificate(rt, &claim_id)?;
    let accepted = accepted_task_handoff(rt.stored(), &claim_id)?;
    for reference in &accepted.handoff.validation {
        let artifact =
            task::get_task_artifact(rt.stored(), &accepted.handoff.task_id, &reference.path)?
                .ok_or_else(|| {
                    OrbitError::PolicyDenied("accepted validation artifact missing".into())
                })?;
        if orbit_common::security::release::sha256_hex(&artifact.content) != reference.sha256 {
            return Err(OrbitError::PolicyDenied(
                "accepted validation artifact changed".into(),
            ));
        }
        let log: orbit_types::workflow::handoff::HandoffValidationLog =
            serde_json::from_slice(&artifact.content).map_err(|error| {
                OrbitError::Execution(format!("decode accepted validation: {error}"))
            })?;
        if let Some(flaky) = &log.flaky {
            record_frictions(rt.host(), &accepted.handoff.task_id, flaky)?;
        }
    }
    ReviewLandingDispatch(rt).dispatch_recorded_landing_authority();
    Ok(outcome)
}

/// Record the certificate an accepted before-PR handoff pinned, read
/// back through the claim journal's digest check.
fn record_handoff_review_certificate(rt: &Run, claim_id: &str) -> Result<(), OrbitError> {
    let Some(certificate) = JobDrain(rt)
        .owner_task_coordination()?
        .accepted_review_certificate(claim_id)?
    else {
        return Ok(());
    };
    rt.stored()
        .sqlite_store()?
        .write(|tx| record_certificate(tx, &rt.base().workspace_id()?, &certificate))
}

/// Explicit review-state approval. Does not reuse the backlog grant validator.
pub(crate) fn approve_task_handoff(
    rt: &Run,
    context: &ClaimInvocation,
    request_id: &str,
    approval: &ClaimMutation,
    observation: HandoffObservation,
) -> Result<ClaimMutationResult, OrbitError> {
    let context = context.clone().with_handoff_observation(observation);
    let result = task::mutate_execution_claim_guarded(
        rt.host(),
        Some(&context),
        request_id,
        approval,
        || task::guard_open_approval_decision(rt, &task::get_task(rt.stored(), context.task_id())?),
    )?;
    dispatch_approval(rt, approval);
    Ok(result.result)
}

/// An approval may recover its jobless start. A recorded job, even a
/// terminal one, belongs to normal settlement and retry policy.
pub(super) fn dispatch_approval(rt: &Run, approval: &ClaimMutation) {
    if let ClaimMutation::ApproveHeldPullRequest {
        handoff_id, shown, ..
    } = approval
    {
        let pending = JobDrain(rt)
            .owner_task_coordination()
            .and_then(|owner| owner.landing_attempt(handoff_id));
        if !matches!(pending, Ok(Some(attempt))
            if Some(attempt.attempt) == shown.attempt.checked_add(1)
                && attempt.state == LandingAttemptState::Dispatched
                && attempt.job_run_id.is_none())
        {
            return;
        }
    }
    ReviewLandingDispatch(rt).dispatch_recorded_landing_authority();
}

pub(crate) fn revoke_task_handoff(
    rt: &Host,
    context: &ClaimInvocation,
    request_id: &str,
    handoff_id: String,
    reason: String,
) -> Result<ClaimMutationResult, OrbitError> {
    task::mutate_execution_claim(
        rt,
        Some(context),
        request_id,
        &ClaimMutation::RevokeHandoff { handoff_id, reason },
    )
}

#[cfg(feature = "test-support")]
/// The durable outbox, readable without a live drain. Dispatch and external
/// merge reconciliation belong to the owner landing consumer.
pub fn landing_start_requests(rt: &Stored) -> Result<Vec<LandingStartRequest>, OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    rt.stores().tasks().landing_start_requests()
}
