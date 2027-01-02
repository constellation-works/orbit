//! Dispatch pending landing-start requests and re-dispatch one named handoff.

use orbit_common::OrbitError;
use orbit_types::workflow::handoff::{LandingAttempt, LandingAttemptState, LandingStartState};
use serde::Serialize;
use serde_json::json;

use super::LANDING_JOB;
use super::attempt;
use super::attempt::missing_attempt;
use super::waiting;
use crate::app::run::{show_job_run_observed, submit_automation_pipeline_run};
use crate::app::task;
use crate::runtime::Run;
use crate::runtime::Stored;

/// One handoff's landing job, as this dispatch left it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LandingDispatch {
    pub handoff_id: String,
    pub task_id: String,
    pub attempt: u32,
    pub run_id: String,
    /// False when an attempt was already carrying this handoff, so the caller
    /// can tell a fresh dispatch from a re-read of live work.
    pub submitted: bool,
}

/// Dispatch every pending landing-start request that is not already being
/// carried by a live owner job.
///
/// Called when authority is recorded and by explicit owner recovery. It is
/// idempotent: merged handoffs and live jobs are skipped. A stopped waiting
/// gate may resume through the guarded retry path once it clears.
pub fn dispatch_landing_requests(rt: &Run) -> Result<Vec<LandingDispatch>, OrbitError> {
    dispatch_landing_requests_at(rt, chrono::Utc::now())
}

/// Dispatch at an explicit owner-clock instant. Backoff is measured from
/// each durable stop, so restarts and overlapping passes cannot reset it.
pub fn dispatch_landing_requests_at(
    rt: &Run,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<LandingDispatch>, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let attempts = rt.stored().stores().tasks().landing_attempts()?;
    let mut dispatched = Vec::new();
    for request in rt.stored().stores().tasks().landing_start_requests()? {
        if request.state != LandingStartState::Pending {
            continue;
        }
        let attempt = attempts
            .iter()
            .find(|attempt| attempt.handoff_id == request.handoff_id);
        match attempt {
            Some(attempt) if attempt.state == LandingAttemptState::Merged => continue,
            Some(attempt) if attempt.state == LandingAttemptState::Stopped => {
                // One stale/withdrawn handoff or unavailable forge must not
                // prevent other owner work from making progress.
                match waiting::retry_waiting_landing(rt, attempt, now) {
                    Ok(Some(dispatch)) => dispatched.push(dispatch),
                    Ok(None) => {}
                    Err(error) => tracing::warn!(%error, handoff_id = %attempt.handoff_id,
                        "waiting landing retry deferred"),
                }
                continue;
            }
            Some(attempt) if landing_job_is_live(rt.stored(), attempt)? => continue,
            _ => {}
        }
        // An attempt would only stop at the hold; a later pass looks again.
        let held = task::landing_claim(rt.stored(), &request.handoff_id)
            .and_then(|(claim, _)| task::get_task(rt.stored(), &claim.claim.task_id))
            .map(|task| task.hold.is_some());
        match held {
            Ok(false) => {}
            Ok(true) => continue,
            Err(error) => {
                tracing::warn!(%error, handoff_id = %request.handoff_id,
                    "owner landing dispatch deferred: the task could not be read");
                continue;
            }
        }
        // One request whose landing cannot be dispatched stays pending for a
        // later pass and must not stop the other pending landings of this one.
        match land_handoff(rt, &request.handoff_id) {
            Ok(dispatch) => dispatched.push(dispatch),
            Err(error) => tracing::warn!(%error, handoff_id = %request.handoff_id,
                "owner landing dispatch deferred for this handoff"),
        }
    }
    Ok(dispatched)
}

/// Dispatch or re-dispatch one named handoff without starting a drain.
///
/// This is the explicit owner operation for retrying a stopped attempt or
/// reconciling an uncertain one: the job's first act is to reconcile any
/// unresolved merge intent against real external state, and every candidate,
/// evidence and authority check runs again before it would merge anything.
///
/// A handoff a live owner job already carries is returned as it stands
/// rather than dispatched twice.
pub fn land_handoff(rt: &Run, handoff_id: &str) -> Result<LandingDispatch, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let existing = attempt::landing_attempt(rt.stored(), handoff_id)?;
    let open_new_attempt = match &existing {
        Some(attempt) if attempt.state == LandingAttemptState::Dispatched => {
            match (
                &attempt.job_run_id,
                landing_job_is_live(rt.stored(), attempt)?,
            ) {
                (Some(run_id), true) => {
                    return Ok(LandingDispatch {
                        handoff_id: handoff_id.to_string(),
                        task_id: attempt.task_id.clone(),
                        attempt: attempt.attempt,
                        run_id: run_id.clone(),
                        submitted: false,
                    });
                }
                // A terminal job leaves the attempt open but unusable. The
                // store proves it belongs to this exact dispatch and retains
                // its stopped evidence before opening the next attempt.
                // Missing or foreign evidence is refused there.
                (Some(_), false) => true,
                // Opened but never submitted — the crash window between the
                // two. The same key resubmits, or resolves the run that was
                // in fact created.
                (None, _) => false,
            }
        }
        // A merged handoff is refused by the store; a stopped one is a
        // deliberate retry.
        Some(_) => true,
        None => true,
    };
    if open_new_attempt {
        attempt::open_landing_attempt(rt.host(), handoff_id)?;
    }
    let attempt = attempt::landing_attempt(rt.stored(), handoff_id)?
        .ok_or_else(|| missing_attempt(handoff_id))?;
    let run_id = submit_landing(rt, handoff_id, &attempt.task_id, attempt.attempt)?;
    if attempt.job_run_id.as_deref() != Some(run_id.as_str()) {
        attempt::attach_landing_job(rt.host(), handoff_id, &run_id)?;
    }
    Ok(LandingDispatch {
        handoff_id: handoff_id.to_string(),
        task_id: attempt.task_id,
        attempt: attempt.attempt,
        run_id,
        submitted: true,
    })
}

/// Submit the owner job of one attempt and return its run. The attempt's key
/// makes a repeated submission resolve the run already created.
pub(super) fn submit_landing(
    rt: &Run,
    handoff_id: &str,
    task_id: &str,
    attempt: u32,
) -> Result<String, OrbitError> {
    let result = submit_automation_pipeline_run(
        rt,
        LANDING_JOB,
        json!({ "handoff_id": handoff_id, "task_id": task_id }),
        &LandingAttempt::job_key(handoff_id, attempt),
        orbit_types::workflow::JobRunTrigger::cli(),
    )?;
    Ok(result.run_id)
}

/// Whether the recorded owner job has not terminally ended. This lookup
/// never infers stoppage from process liveness or age. Missing evidence is
/// not live, but opening a successor still requires exact terminal proof at
/// the store boundary.
pub(super) fn landing_job_is_live(
    rt: &Stored,
    attempt: &LandingAttempt,
) -> Result<bool, OrbitError> {
    let Some(run_id) = attempt.job_run_id.as_deref() else {
        return Ok(false);
    };
    match show_job_run_observed(rt, run_id) {
        Ok(run) => Ok(!run.state.is_terminal()),
        Err(OrbitError::NotFound { .. }) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Dispatch after authority was recorded, without failing the durable decision
/// that has already been committed.
///
/// A handoff whose landing job could not be submitted keeps its pending request;
/// the next dispatch pass — explicit recovery or the next authorized handoff —
/// picks it up, which is exactly the crash path.
pub(crate) fn dispatch_recorded_authority(runtime: &Run) {
    match dispatch_landing_requests(runtime) {
        Ok(dispatched) => {
            for dispatch in dispatched.iter().filter(|dispatch| dispatch.submitted) {
                tracing::info!(
                    handoff_id = %dispatch.handoff_id,
                    task_id = %dispatch.task_id,
                    run_id = %dispatch.run_id,
                    attempt = dispatch.attempt,
                    "dispatched owner landing job for an authorized handoff"
                );
            }
        }
        Err(error) => tracing::warn!(
            error = %error,
            "owner landing dispatch failed; the pending request survives for recovery"
        ),
    }
}
