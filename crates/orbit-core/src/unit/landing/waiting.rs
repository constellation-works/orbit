//! Bounded owner-driven retries of waiting gates on the existing handoff.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::workflow::handoff::{LandingAttempt, LandingRetryRequest, LandingStopEvidence};

use super::LandingDispatch;
use super::context;
use super::dispatch;
use super::retry;
use crate::app::task::EngineHostPort;
use crate::runtime::Run;

// Count all attempts, including explicit retries, so neither restarts nor
// alternating stop reasons replenish the automatic budget for this handoff.
const MAX_AUTOMATIC_LANDING_ATTEMPTS: u32 = 4;

/// Whether the sweep opens no successor to landing attempt number `attempt`.
pub(super) fn automatic_retries_spent(attempt: u32) -> bool {
    attempt >= MAX_AUTOMATIC_LANDING_ATTEMPTS
}

pub(super) fn retry_waiting_landing(
    rt: &Run,
    attempt: &LandingAttempt,
    now: DateTime<Utc>,
) -> Result<Option<LandingDispatch>, OrbitError> {
    if automatic_retries_spent(attempt.attempt)
        || attempt.attempt == 0
        || now.signed_duration_since(attempt.updated_at).num_seconds()
            < 60 * (1_i64 << (attempt.attempt - 1))
        || dispatch::landing_job_is_live(rt.stored(), attempt)?
    {
        return Ok(None);
    }
    let Some(evidence) = attempt.evidence.as_deref() else {
        return Ok(None);
    };
    let LandingStopEvidence::OwnerRefusal(refusal) = LandingStopEvidence::parse(evidence) else {
        return Ok(None);
    };
    if refusal.repairable || refusal.requeue == Some(true) {
        return Ok(None);
    }
    let Some(gate) = refusal.waiting_gate else {
        return Ok(None);
    };
    let context = context::handoff_landing_context(rt.stored(), &attempt.handoff_id)?;
    if !orbit_engine::landing_wait_gate_cleared(&rt.engine_host(), &context, gate)? {
        return Ok(None);
    }
    // Reserve atomically with exactly the same identity, authority and
    // fresh-candidate observation rules as explicit retry-handoff. The key
    // fences overlapping sweep/dispatch passes to one successor attempt.
    let request = LandingRetryRequest {
        handoff_id: attempt.handoff_id.clone(),
        expected_candidate_commit: context.candidate.candidate.commit,
        expected_base_commit: context.candidate.base.commit,
        expected_latest_attempt: attempt.attempt,
        expected_latest_state: attempt.state,
        reason: format!(
            "Automatic waiting-gate retry {}/3; stop_reason={}; landing_attempt={}",
            attempt.attempt,
            gate.stop_code(),
            attempt.attempt + 1
        ),
        request_key: format!("owner-waiting-gate:{}", attempt.attempt),
    };
    retry::reserve_landing_retry(rt, &rt.base().workspace_id()?, &request, "owner-landing")
        .map(Some)
}
