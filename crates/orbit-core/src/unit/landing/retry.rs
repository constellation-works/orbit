//! Guarded operator admission for an existing authorized owner handoff.

#[cfg(feature = "test-support")]
pub(crate) mod retry_reservation_hook {
    use std::cell::RefCell;

    thread_local! {
        static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    }

    pub(super) fn notify() {
        let hook = HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Rendezvous a public retry after durable reservation and before submission.
    pub fn with_landing_retry_reservation_hook<T>(
        hook: impl FnOnce() + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                HOOK.with(|slot| *slot.borrow_mut() = None);
            }
        }
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let _guard = Clear;
        operation()
    }
}

use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_store::contract::{ClaimInvocation, ClaimMutation, ExecutionClaimPhase};
use orbit_types::workflow::handoff::{LandingAttemptState, LandingRetryRequest};

use super::attempt;
use super::dispatch;
use super::{LANDING_JOB, LandingDispatch};
use crate::app::review::operator_input;
use crate::app::run::submit_automation_pipeline_run;
use crate::app::task;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::unit::distributed::observe_accepted_claim_handoff;

/// Retry a stopped, terminal-job dispatched, or uncertain landing under
/// trusted operator authority. The store proves exact terminal owner-job
/// evidence atomically with reservation; runtime liveness is only a refusal.
/// `owner_workspace_id` is explicit and must identify this owner partition.
/// Replaying a receipt returns its original run even after it settles.
pub(crate) fn retry_handoff_as_operator(
    rt: &Run,
    owner_workspace_id: &str,
    request: &LandingRetryRequest,
    actor: &str,
) -> Result<LandingDispatch, OrbitError> {
    let normalized = normalized_retry_request(request)?;
    reserve_landing_retry(rt, owner_workspace_id, &normalized, actor)
}

/// The reservation behind every landing retry. Operator input is bounded
/// by `retry_handoff_as_operator`; the owner's automatic waiting-gate retry
/// calls this directly with its own internal keys.
pub(super) fn reserve_landing_retry(
    rt: &Run,
    owner_workspace_id: &str,
    request: &LandingRetryRequest,
    actor: &str,
) -> Result<LandingDispatch, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    if actor.trim().is_empty() || rt.base().workspace_id()? != owner_workspace_id {
        return Err(OrbitError::CapabilityDenied(
            "explicit current owner workspace and operator required".into(),
        ));
    }
    let tasks = rt.stored().stores().tasks();
    let receipt = tasks.landing_retry_receipt(&request.handoff_id, &request.request_key)?;
    if let Some(receipt) = &receipt {
        if receipt.request != *request || receipt.actor != actor {
            return Err(OrbitError::InvalidInput(
                "retry request key already records different input or actor".into(),
            ));
        }
        let key = format!("landing:{}:{}", request.handoff_id, receipt.attempt);
        if let Some(run_id) = rt.stored().stores().jobs().automation_job_for_key(&key)? {
            // Advisory replay is never new launch authority. A lost attach
            // is recovered by the normal pending outbox dispatch as well.
            let attempt = tasks
                .landing_attempt_record(&request.handoff_id, receipt.attempt)?
                .ok_or_else(|| super::attempt::missing_attempt(&request.handoff_id))?;
            if attempt.job_run_id.is_none()
                && attempt.state == LandingAttemptState::Dispatched
                && let Err(error) = attach_retry_job(rt.host(), request, &run_id)
            {
                tracing::warn!(
                    %error, %run_id,
                    "retry run already recorded; attachment waits for pending outbox recovery"
                );
            }
            return Ok(LandingDispatch {
                handoff_id: request.handoff_id.clone(),
                task_id: attempt.task_id,
                attempt: receipt.attempt,
                run_id,
                submitted: false,
            });
        }
    }
    let (claim, accepted) = task::landing_claim(rt.stored(), &request.handoff_id)?;
    if claim.claim.phase != ExecutionClaimPhase::HandedOff || claim.landing_invalidated {
        return Err(OrbitError::claim_refused(ClaimRefusalKind::StaleClaim));
    }
    let prior = attempt::landing_attempt(rt.stored(), &request.handoff_id)?
        .ok_or_else(|| super::attempt::missing_attempt(&request.handoff_id))?;
    // A request that names an attempt which is no longer the latest is stale;
    // the store refuses it as stale below. A live job of the newer attempt
    // must not shadow that answer, so liveness guards only the latest attempt.
    let is_latest_attempt = prior.attempt == request.expected_latest_attempt
        && prior.state == request.expected_latest_state;
    // Reconcile the prior owner-local job, never the immutable foreign leaf.
    if receipt.is_none() && is_latest_attempt && dispatch::landing_job_is_live(rt.stored(), &prior)?
    {
        // A same-key caller may have reserved and attached between our
        // receipt peek and this job read. Resolve that receipt; an
        // independent request still receives the live-job refusal.
        if tasks
            .landing_retry_receipt(&request.handoff_id, &request.request_key)?
            .is_some()
        {
            return reserve_landing_retry(rt, owner_workspace_id, request, actor);
        }
        return Err(OrbitError::InvalidInput(
            "a landing job is still live; retry refused".into(),
        ));
    }
    let observation = observe_accepted_claim_handoff(rt, &accepted)?;
    let context = ClaimInvocation::trusted_operator(
        claim.claim.task_id.clone(),
        claim.claim.claim_id.clone(),
        actor.to_string(),
    )
    .with_handoff_observation(observation);
    if let Err(error) = task::mutate_execution_claim(
        rt.host(),
        Some(&context),
        &format!("landing-retry:{}", request.request_key),
        &ClaimMutation::RetryLanding(request.clone()),
    ) {
        // The winner may even finish before a same-key peer reaches its
        // reservation replay. A recorded run is an advisory outcome,
        // never permission to launch another attempt.
        if let Some(recorded) =
            tasks.landing_retry_receipt(&request.handoff_id, &request.request_key)?
            && rt
                .stored()
                .stores()
                .jobs()
                .automation_job_for_key(&format!(
                    "landing:{}:{}",
                    request.handoff_id, recorded.attempt
                ))?
                .is_some()
        {
            return reserve_landing_retry(rt, owner_workspace_id, request, actor);
        }
        return Err(error);
    }
    let receipt = tasks
        .landing_retry_receipt(&request.handoff_id, &request.request_key)?
        .ok_or_else(|| OrbitError::Store("retry receipt missing after reservation".into()))?;
    // Use the reserved attempt's key, never land_handoff's read/open loop:
    // another request cannot turn this request into a later attempt.
    #[cfg(feature = "test-support")]
    retry_reservation_hook::notify();
    let result = submit_automation_pipeline_run(
        rt,
        LANDING_JOB,
        serde_json::json!({"handoff_id": request.handoff_id, "task_id": claim.claim.task_id}),
        &format!("landing:{}:{}", request.handoff_id, receipt.attempt),
        orbit_types::workflow::JobRunTrigger::cli(),
    )?;
    attach_retry_job(rt.host(), request, &result.run_id)?;
    Ok(LandingDispatch {
        handoff_id: request.handoff_id.clone(),
        task_id: claim.claim.task_id,
        attempt: receipt.attempt,
        run_id: result.run_id,
        submitted: true,
    })
}

fn attach_retry_job(
    rt: &Host,
    request: &LandingRetryRequest,
    run_id: &str,
) -> Result<(), OrbitError> {
    let (claim, _) = task::landing_claim(rt.stored(), &request.handoff_id)?;
    // A worker may finish before the submitter receives its reply. The
    // run key is already durable; a settled attempt needs no launch attach.
    if claim.claim.phase == ExecutionClaimPhase::Landed {
        return Ok(());
    }
    if let Some(attempt) = attempt::landing_attempt(rt.stored(), &request.handoff_id)?
        && attempt.state == LandingAttemptState::Stopped
    {
        return Ok(());
    }
    task::mutate_execution_claim(
        rt,
        Some(&attempt::landing_invocation(rt.base(), &claim)),
        &format!("landing-retry-attach:{}:{run_id}", request.request_key),
        &ClaimMutation::AttachLandingRetry {
            handoff_id: request.handoff_id.clone(),
            request_key: request.request_key.clone(),
            job_run_id: run_id.into(),
        },
    )?;
    Ok(())
}

/// Trim the operator fields and check the reason and replay key. The
/// normalized request is what the receipt stores and replays against, so the
/// same input always compares equal whichever surface sent it.
fn normalized_retry_request(
    request: &LandingRetryRequest,
) -> Result<LandingRetryRequest, OrbitError> {
    let mut normalized = request.clone();
    normalized.expected_candidate_commit = request.expected_candidate_commit.trim().to_string();
    normalized.expected_base_commit = request.expected_base_commit.trim().to_string();
    normalized.reason = operator_input::reason(&request.reason, "retrying a handoff")?;
    normalized.request_key = operator_input::replay_key(&request.request_key)?;
    Ok(normalized)
}
