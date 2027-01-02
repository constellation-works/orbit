//! Operator landing-retry receipts, reservation, attachment, and terminal
//! owner-job evidence.

use chrono::Utc;
use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_types::workflow::handoff::*;
use orbit_types::workflow::{TASK_LANDING_PIPELINE_JOB, current_completion_hold};

use super::{LandingCommit, RETRY};
use crate::claim::TaskCoordination;
use crate::claim::lifecycle::{decode, invalid, row};
use crate::contract::*;
use crate::repository::task_bundle::{TaskBundleV2, task_history_from_events};

impl TaskCoordination {
    /// The immutable operator receipt for this handoff and request key.
    pub fn landing_retry_receipt(
        &self,
        handoff_id: &str,
        request_key: &str,
    ) -> Result<Option<LandingRetryReceipt>, OrbitError> {
        self.boundary.enter_ordinary(|| {
            self.boundary
                .coordination_row(RETRY, &retry_id(handoff_id, request_key))?
                .map(|r| decode(&r.payload_json))
                .transpose()
        })
    }

    pub(in crate::claim) fn verify_reserved_landing_retry(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        request: &LandingRetryRequest,
    ) -> Result<(), OrbitError> {
        if state.claim.phase != ExecutionClaimPhase::HandedOff {
            return Err(OrbitError::claim_refused(ClaimRefusalKind::StaleClaim));
        }
        self.check_handoff_landing(auth, state)?;
        let receipt: LandingRetryReceipt = decode(
            &self
                .boundary
                .coordination_row(RETRY, &retry_id(&request.handoff_id, &request.request_key))?
                .ok_or_else(|| invalid("retry receipt missing"))?
                .payload_json,
        )?;
        let attempt: LandingAttempt = decode(
            &self
                .attempt_row(&request.handoff_id)?
                .ok_or_else(|| invalid("retry attempt missing"))?
                .payload_json,
        )?;
        if attempt.attempt != receipt.attempt || attempt.state != LandingAttemptState::Dispatched {
            return Err(OrbitError::claim_refused(ClaimRefusalKind::StaleClaim));
        }
        Ok(())
    }

    pub(in crate::claim) fn attach_landing_retry(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        handoff_id: &str,
        request_key: &str,
        run_id: &str,
        commit: LandingCommit<'_>,
    ) -> Result<(), OrbitError> {
        let LandingCommit { params, effects } = commit;
        let receipt: LandingRetryReceipt = decode(
            &self
                .boundary
                .coordination_row(RETRY, &retry_id(handoff_id, request_key))?
                .ok_or_else(|| invalid("retry receipt missing"))?
                .payload_json,
        )?;
        let attempt: LandingAttempt = decode(
            &self
                .attempt_row(handoff_id)?
                .ok_or_else(|| invalid("retry attempt missing"))?
                .payload_json,
        )?;
        if attempt.attempt != receipt.attempt {
            return Err(OrbitError::claim_refused(ClaimRefusalKind::StaleClaim));
        }
        self.dispatch_landing_attempt(
            auth,
            state,
            handoff_id,
            Some(&run_id.to_string()),
            params,
            effects,
        )
    }

    pub(in crate::claim) fn reserve_landing_retry(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        request: &LandingRetryRequest,
        bundle: &TaskBundleV2,
        commit: LandingCommit<'_>,
    ) -> Result<(), OrbitError> {
        let LandingCommit { params, effects } = commit;
        if !auth.operator || state.claim.phase != ExecutionClaimPhase::HandedOff {
            return Err(invalid("current operator handed-off context required"));
        }
        if request.request_key.trim().is_empty()
            || request.request_key.len() > 128
            || request.reason.trim().is_empty()
            || request.reason.len() > 2000
        {
            return Err(invalid("retry requires a bounded request key and reason"));
        }
        self.check_handoff_landing(auth, state)?;
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        if accepted.handoff_id != request.handoff_id
            || accepted.handoff.candidate.candidate.commit != request.expected_candidate_commit
            || accepted.handoff.candidate.base.commit != request.expected_base_commit
        {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::HandoffCandidateMismatch,
            ));
        }
        let raw = self
            .attempt_row(&request.handoff_id)?
            .ok_or_else(|| invalid("retry requires a prior attempt"))?;
        let attempt: LandingAttempt = decode(&raw.payload_json)?;
        if attempt.attempt != request.expected_latest_attempt
            || attempt.state != request.expected_latest_state
        {
            return Err(OrbitError::claim_refused(ClaimRefusalKind::StaleClaim));
        }
        match attempt.state {
            LandingAttemptState::Stopped => {}
            LandingAttemptState::Dispatched if attempt.job_run_id.is_some() => {
                // Eligibility comes from this owner's durable run, not request
                // state, missing liveness, reservation age, or a caller boolean.
                self.terminal_landing_job_evidence(&attempt)?;
            }
            LandingAttemptState::Dispatched if state.unresolved_merge_intent.is_some() => {}
            _ => return Err(invalid("retry requires a stopped or uncertain landing")),
        }
        // A retry can reconcile an already-sent merge intent. For a new
        // landing, check the same standing hold the landing would stop on.
        if state.unresolved_merge_intent.is_none() {
            self.check_retry_completion_hold(&accepted, bundle)?;
        }
        self.dispatch_landing_attempt(auth, state, &request.handoff_id, None, params, effects)?;
        let number =
            if attempt.state == LandingAttemptState::Dispatched && attempt.job_run_id.is_none() {
                attempt.attempt
            } else {
                attempt
                    .attempt
                    .checked_add(1)
                    .ok_or_else(|| invalid("landing attempt exhausted"))?
            };
        params.rows.push(row(
            RETRY,
            &retry_id(&request.handoff_id, &request.request_key),
            &LandingRetryReceipt {
                request: request.clone(),
                actor: auth.machine_id.clone(),
                attempt: number,
                created_at: Utc::now(),
            },
        )?);
        params.status_note = Some(request.reason.clone());
        params.status_event = Some("landing_retry_reserved".into());
        Ok(())
    }

    /// Prove the attached run belongs to this exact owner dispatch and has
    /// irreversibly ended. Read in the reservation's admission section; terminal
    /// job states cannot be restarted in place. The scoped action key fences
    /// foreign/misattached runs even when their IDs or input resemble this one.
    pub(super) fn terminal_landing_job_evidence(
        &self,
        attempt: &LandingAttempt,
    ) -> Result<String, OrbitError> {
        let snapshot = self.boundary.snapshot()?;
        let jobs = snapshot.job_run();
        let run_id = attempt
            .job_run_id
            .as_deref()
            .ok_or_else(|| invalid("terminal owner landing job evidence required"))?;
        if jobs
            .get_automation_key(
                self.boundary.workspace_id(),
                &LandingAttempt::job_key(&attempt.handoff_id, attempt.attempt),
            )?
            .as_deref()
            != Some(run_id)
        {
            return Err(invalid("landing job does not match the owner dispatch key"));
        }
        let run = jobs
            .get(self.boundary.workspace_id(), run_id)?
            .ok_or_else(|| invalid("terminal owner landing job evidence missing"))?;
        if run.job_id != TASK_LANDING_PIPELINE_JOB
            || run
                .input
                .as_ref()
                .and_then(|input| input.get("handoff_id"))
                .and_then(serde_json::Value::as_str)
                != Some(attempt.handoff_id.as_str())
            || run
                .input
                .as_ref()
                .and_then(|input| input.get("task_id"))
                .and_then(serde_json::Value::as_str)
                != Some(attempt.task_id.as_str())
            || !run.state.is_terminal()
        {
            return Err(invalid("exact terminal owner landing job required"));
        }
        Ok(format!(
            "Owner landing job '{run_id}' is terminal ({}); retained for guarded recovery",
            run.state
        ))
    }

    fn check_retry_completion_hold(
        &self,
        accepted: &AcceptedHandoff,
        bundle: &TaskBundleV2,
    ) -> Result<(), OrbitError> {
        let authorization = self.current_landing_authorization(accepted)?;
        if matches!(authorization.source, HandoffAuthorizationSource::Operator) {
            return Ok(());
        }
        let history = task_history_from_events(bundle.events.clone());
        let Some(hold) = current_completion_hold(bundle.envelope.status, &history) else {
            return Ok(());
        };
        if self.approved_completion_hold(&authorization)?.as_ref() == Some(hold) {
            return Ok(());
        }
        let remedy = match &accepted.handoff.candidate.delivery {
            HandoffDelivery::PullRequest { .. } => {
                "An operator can approve the held version in Delivery or merge it on GitHub if it is still open."
            }
            _ => "Review it, then land the candidate yourself.",
        };
        Err(invalid(&format!(
            "landing retry refused: {}. {remedy}",
            hold.summary()
        )))
    }
}

fn retry_id(handoff_id: &str, request_key: &str) -> String {
    orbit_common::security::release::sha256_hex(format!("{handoff_id}\0{request_key}").as_bytes())
}
