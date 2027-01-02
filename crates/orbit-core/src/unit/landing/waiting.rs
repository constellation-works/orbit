//! Bounded owner-driven retries of waiting gates on the existing handoff.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::workflow::handoff::{
    HandoffDelivery, LandingAttempt, LandingRetryRequest, LandingStopEvidence, LandingWaitGate,
};
use orbit_types::workflow::latest_pr_base_update_reservation;

use super::LandingDispatch;
use super::attempt::LANDING_ACTOR;
use super::context;
use super::dispatch;
use super::retry;
use crate::app::task::{EngineHostPort, get_task_history};
use crate::runtime::Run;

/// Whether a persisted base-update reservation past its deadline keeps the
/// sweep from opening another attempt, whatever gate the stop waits on.
fn parked_by_expired_reservation(
    rt: &Run,
    context: &orbit_engine::HandoffLandingContext,
    now: DateTime<Utc>,
) -> Result<bool, OrbitError> {
    let HandoffDelivery::PullRequest { number } = context.candidate.delivery else {
        return Ok(false);
    };
    let history = get_task_history(rt.stored(), &context.task_id)?;
    let now_ms = u64::try_from(now.timestamp_millis()).unwrap_or(0);
    let reserved_head =
        match latest_pr_base_update_reservation(&history, &context.candidate.repository, number) {
            Ok(Some(prior)) if prior.bounds_later_attempts() && prior.deadline_ms <= now_ms => {
                prior.head_sha
            }
            Ok(_) => return Ok(false),
            Err(why) => {
                tracing::warn!(
                    task_id = %context.task_id,
                    handoff_id = %context.handoff_id,
                    reason = %why,
                    "owner landing sweep: skipping waiting-gate retry with unreadable \
                     base-update reservation history"
                );
                return Ok(true);
            }
        };
    // A merge of a later head is the one delivery an attempt can still settle.
    Ok(!orbit_engine::landing_merged_past_head(
        &rt.engine_host(),
        context,
        &reserved_head,
    ))
}

pub(super) fn retry_waiting_landing(
    rt: &Run,
    attempt: &LandingAttempt,
    now: DateTime<Utc>,
) -> Result<Option<LandingDispatch>, OrbitError> {
    // A hold is waited out, however long it stands, and spends no retry.
    let held = attempt.waiting_gate() == Some(LandingWaitGate::TaskHeld);
    let counted = attempt.counted_attempt();
    if !held
        && (attempt.automatic_retries_spent()
            || counted == 0
            || now.signed_duration_since(attempt.updated_at).num_seconds()
                < 60 * (1_i64 << (counted - 1)))
    {
        return Ok(None);
    }
    if dispatch::landing_job_is_live(rt.stored(), attempt)? {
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
    if parked_by_expired_reservation(rt, &context, now)? {
        return Ok(None);
    }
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
        reason: if held {
            format!(
                "The task's hold was released; landing_attempt={}",
                attempt.attempt + 1
            )
        } else {
            format!(
                "Automatic waiting-gate retry {counted}/3; stop_reason={}; landing_attempt={}",
                gate.stop_code(),
                attempt.attempt + 1
            )
        },
        request_key: format!("owner-waiting-gate:{}", attempt.attempt),
    };
    retry::reserve_landing_retry(rt, &rt.base().workspace_id()?, &request, LANDING_ACTOR).map(Some)
}
