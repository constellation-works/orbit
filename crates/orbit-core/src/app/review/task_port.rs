//! Review's side of the task-owned review port [ORB-17936].

use orbit_automation::review::{combined_task_meaning_digest, task_meaning_digest};
use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationInput;
use orbit_types::task::TaskStatus;
use orbit_types::task::{ArtifactManifestFileV2, ArtifactWriter, Task};
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::ReviewAdmission;
use orbit_types::workflow::handoff::{AcceptedHandoff, LandingRetryRequest};
use orbit_types::workflow::{REVIEW_GATE_ARTIFACT, ReviewCertificate};
use serde_json::Value;

use super::{
    ClaimingHostRun, ExpectedCandidate, ObservedClaim, RESIDENT_RECOVER_REPLAY_SCOPE,
    ReviewLandingDispatchPort, abandoned_claim_evidence, current_claim, evidence, reconciliation,
    recover_claim_as_operator, resident_recovery_target, revoke_handoff_as_operator,
    task_review_projection,
};
use crate::app::automation::source::Source;
use crate::app::port::ReviewLandingDispatch;
use crate::app::task;
use crate::app::task::{
    HandoffLandingReview, OwnerQuestionEvidence, TaskReviewPort, ToolCall, ToolCaller,
};
use crate::app::task::{HandoffPullRequest, parse_task_status};
use crate::runtime::Run;

/// Review's implementation of the task-owned [`TaskReviewPort`], bound in
/// `app::port`.
pub(crate) struct TaskPort<'a>(pub(crate) &'a Run);

impl TaskReviewPort for TaskPort<'_> {
    fn reset_review(&self, input: &Value) -> Result<Value, OrbitError> {
        super::reset_review(self.0.stored(), input)
    }

    fn reconcile_review(
        &self,
        context: &ToolSessionContext,
        input: &Value,
    ) -> Result<Value, OrbitError> {
        reconciliation::reconcile_review(self.0, context, input)
    }

    fn recover_claim(
        &self,
        call: ToolCall<'_>,
        input: &OperationInput,
    ) -> Result<(Value, Option<String>), OrbitError> {
        let runtime = self.0;
        let ToolCall {
            caller,
            resident_action_key,
            resident_ticket,
            ..
        } = call;
        if resident_action_key.is_some() {
            // The cycle's guard admitted the `recover` right; core decides
            // whether the claim is abandoned enough for a resident.
            // The reason names the mandate and cycle, never the call's own
            // action key: a same-cycle retry must send the same reason to
            // replay its recorded receipt.
            let scope = resident_ticket
                .map(|ticket| ticket.cycle_scope())
                .ok_or_else(|| {
                    OrbitError::CapabilityDenied(
                        "a resident claim recovery needs the cycle's action ledger".into(),
                    )
                })?;
            let actor = orbit_types::identity::require_canonical_agent_family(
                caller.agent.as_deref(),
                caller.model.as_deref(),
            )?
            .ok_or_else(|| {
                OrbitError::CapabilityDenied(
                    "a resident claim recovery needs the cycle run's agent identity".into(),
                )
            })?;
            let claim_id = input.required_string("claim_id")?;
            let expected_phase = input.required_string("expected_phase")?;
            let status_raw = input.required_string("status")?;
            let status = parse_task_status("status", &status_raw)?;
            let reason = input.required_string("reason")?;
            let request_key = input.required_string("request_key")?;
            resident_recovery_target(status)?;
            runtime
                .stored()
                .ensure_coordination_task_write_permitted()?;
            let claim =
                current_claim(task::resolve_execution_claims(runtime.stored())?, &claim_id)?;
            let host = ClaimingHostRun::of(
                &claim,
                runtime.stored().automation_machine_identity(),
                |run_id| runtime.stored().stores().jobs().get_job_run(run_id),
            )?;
            let liveness = abandoned_claim_evidence(&claim, host, chrono::Utc::now())?;
            // The liveness verdict holds for this snapshot only: the store
            // refuses the recovery if the claim recorded an event or a fresh
            // leaf observation landed since inspection.
            let mut response = recover_claim_as_operator(
                runtime,
                &claim_id,
                ObservedClaim::inspected(&expected_phase, &claim),
                status,
                &actor,
                &format!("{scope}: {}", reason.trim()),
                (RESIDENT_RECOVER_REPLAY_SCOPE, &request_key),
            )?;
            response["task_id"] = Value::from(claim.claim.task_id.clone());
            response["liveness"] = Value::from(liveness);
            Ok((response, Some(claim.claim.task_id)))
        } else {
            if runtime.base().environment().agent_context_declared {
                return Err(OrbitError::CapabilityDenied(
                    "managed agents cannot recover claims".into(),
                ));
            }
            let authority = runtime
                .stored()
                .admit_operator_operation("orbit.task.recover_claim", caller.session_context)?;
            let actor = authority.remote_caller_machine_id.map_or_else(
                || runtime.base().actor().resolve_write_label(None, None),
                Ok,
            )?;
            let claim_id = input.required_string("claim_id")?;
            let expected_phase = input.required_string("expected_phase")?;
            let status_raw = input.required_string("status")?;
            let status = parse_task_status("status", &status_raw)?;
            let reason = input.required_string("reason")?;
            let request_key = input.required_string("request_key")?;
            let response = recover_claim_as_operator(
                runtime,
                &claim_id,
                &expected_phase,
                status,
                &actor,
                &reason,
                ("operator-recover", &request_key),
            )?;
            // The response names the claim, not its task; resolve the task for
            // the redaction audit from the claim console's task id if present.
            let persisted = response
                .get("task_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| Some(claim_id.clone()));
            Ok((response, persisted))
        }
    }

    fn retry_handoff(
        &self,
        caller: ToolCaller<'_>,
        input: &OperationInput,
    ) -> Result<(Value, Option<String>), OrbitError> {
        let runtime = self.0;
        if runtime.base().environment().agent_context_declared {
            return Err(OrbitError::CapabilityDenied(
                "managed agents cannot retry owner handoffs".into(),
            ));
        }
        let authority = runtime
            .stored()
            .admit_operator_operation("orbit.task.retry_handoff", caller.session_context)?;
        let actor = authority.remote_caller_machine_id.map_or_else(
            || runtime.base().actor().resolve_write_label(None, None),
            Ok,
        )?;
        let workspace = input.required_string("workspace")?;
        let owner = runtime.base().workspace_id()?;
        // The host adapter has selected the runtime. Direct runtime tool
        // callers must also explicitly name this partition or checkout.
        if workspace != owner
            && std::path::Path::new(&workspace)
                .canonicalize()
                .ok()
                .as_deref()
                != Some(runtime.base().paths().repo_root.as_path())
        {
            return Err(OrbitError::CapabilityDenied(
                "retry must name this owner workspace explicitly".into(),
            ));
        }
        let mut request = input.as_value().clone();
        if let Some(object) = request.as_object_mut() {
            object.remove("workspace");
        }
        let request: LandingRetryRequest = serde_json::from_value(request)
            .map_err(|error| OrbitError::InvalidInput(format!("invalid retry request: {error}")))?;
        let (response, task_id) =
            ReviewLandingDispatch(runtime).retry_handoff_as_operator(&owner, &request, &actor)?;
        Ok((response, Some(task_id)))
    }

    fn revoke_handoff(
        &self,
        caller: ToolCaller<'_>,
        input: &OperationInput,
    ) -> Result<(Value, Option<String>), OrbitError> {
        let runtime = self.0;
        if runtime.base().environment().agent_context_declared {
            return Err(OrbitError::CapabilityDenied(
                "managed agents cannot revoke handoff authority".into(),
            ));
        }
        let authority = runtime
            .stored()
            .admit_operator_operation("orbit.task.revoke_handoff", caller.session_context)?;
        let actor = authority.remote_caller_machine_id.map_or_else(
            || runtime.base().actor().resolve_write_label(None, None),
            Ok,
        )?;
        let handoff_id = input.required_string("handoff_id")?;
        let expected = ExpectedCandidate {
            candidate_commit: input.required_string("expected_candidate_commit")?,
            base_commit: input.required_string("expected_base_commit")?,
        };
        let reason = input.required_string("reason")?;
        let request_key = input.required_string("request_key")?;
        let response = revoke_handoff_as_operator(
            runtime.host(),
            &handoff_id,
            &expected,
            &actor,
            &reason,
            "operator-revoke",
            &request_key,
        )?;
        let persisted = response
            .get("claim_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or_else(|| Some(handoff_id.clone()));
        Ok((response, persisted))
    }

    fn forecast_review_admission(&self) -> Result<ReviewAdmission, OrbitError> {
        super::admission::snapshot(self.0.base())
    }

    fn handoff_landing_review_ready(
        &self,
        task: &Task,
        head: Option<&str>,
        manifest: Option<&[ArtifactManifestFileV2]>,
    ) -> Result<bool, OrbitError> {
        super::admission::handoff_landing_review_ready_with(
            self.0.stored(),
            task,
            head,
            manifest,
            false,
            super::admission::HeadRefresh::Remote,
        )
    }

    fn prepare_handoff_landing_review(
        &self,
        task: &Task,
        head: Option<&str>,
    ) -> Result<HandoffLandingReview, OrbitError> {
        let accepted = self.handoff_landing_review_ready(task, head, None)?;
        // Local certificate identity and digest. Empty when no system
        // certificate can be read. This does not fetch.
        let (certificate_identity, digest) = {
            let manifest = task::get_task_artifact_manifest(self.0.stored(), &task.id)?;
            let bound = manifest.iter().any(|file| {
                file.path == REVIEW_GATE_ARTIFACT && file.writer == Some(ArtifactWriter::System)
            });
            let artifact = if bound {
                task::get_task_artifact(self.0.stored(), &task.id, REVIEW_GATE_ARTIFACT)?
            } else {
                None
            };
            match artifact.and_then(|artifact| {
                serde_json::from_slice::<ReviewCertificate>(&artifact.content).ok()
            }) {
                Some(certificate) => (
                    super::admission::certificate_identity(&certificate),
                    certificate.task_meaning_digest,
                ),
                None => (String::new(), String::new()),
            }
        };
        Ok(HandoffLandingReview {
            receipt_head: head.unwrap_or("").to_string(),
            certificate_identity,
            digest,
            accepted,
        })
    }

    fn confirm_handoff_landing_review(
        &self,
        task: &Task,
        head: Option<&str>,
        review: &HandoffLandingReview,
    ) -> Result<bool, OrbitError> {
        super::admission::handoff_landing_review_ready_with(
            self.0.stored(),
            task,
            head,
            None,
            false,
            super::admission::HeadRefresh::Bound(review),
        )
    }

    fn recorded_review_candidate(
        &self,
        task: &Task,
        publication: &task::NativePublicationIdentity,
    ) -> Result<Option<ReviewCertificate>, OrbitError> {
        let Some(artifact) =
            task::get_task_artifact(self.0.stored(), &task.id, REVIEW_GATE_ARTIFACT)?
        else {
            return Ok(None);
        };
        let Ok(cert) = serde_json::from_slice::<ReviewCertificate>(&artifact.content) else {
            return Ok(None);
        };
        if cert.base.commit != publication.base_sha
            || task.job_run_id.as_deref() != Some(&publication.publisher)
            || !self.confirm_replacement_review(task, &cert)?
        {
            return Ok(None);
        }
        let root = super::gate::lineage_root(self.0.host(), &publication.publisher)?;
        let base = self.0.base();
        let lineage = super::lineage_key(
            &base.workspace_id()?,
            &cert.task_ids,
            &publication.base_branch,
            &root,
        );
        let source = Source::new(&base.paths().repo_root, base.env());
        let matches = cert.lineage_key == lineage
            && source
                .repository()
                .map_err(orbit_automation::automation_error_to_orbit)?
                == cert.repository;
        Ok(matches.then_some(cert))
    }

    fn accepted_review_candidate(
        &self,
        task: &Task,
        publication: &task::NativePublicationIdentity,
    ) -> Result<Option<ReviewCertificate>, OrbitError> {
        let Some(cert) = self.recorded_review_candidate(task, publication)? else {
            return Ok(None);
        };
        let base = self.0.base();
        let source = Source::new(&base.paths().repo_root, base.env());
        let head = &cert.final_candidate.commit;
        // A git read that did not finish propagates, so the caller retries
        // instead of recording a mismatch it never observed.
        let matches = source
            .find_revision(&publication.base_sha)
            .map_err(orbit_automation::automation_error_to_orbit)?
            .is_some_and(|base| base == cert.base)
            && source
                .find_revision(head)
                .map_err(orbit_automation::automation_error_to_orbit)?
                .is_some_and(|revision| revision == cert.final_candidate)
            && source
                .is_ancestor(&publication.base_sha, head)
                .map_err(orbit_automation::automation_error_to_orbit)?;
        Ok(matches.then_some(cert))
    }

    fn certified_review_head(&self, task: &Task) -> Result<Option<String>, OrbitError> {
        let rt = self.0.stored();
        let Some(artifact) = task::get_task_artifact(rt, &task.id, REVIEW_GATE_ARTIFACT)? else {
            return Ok(None);
        };
        let Ok(certificate) = serde_json::from_slice::<ReviewCertificate>(&artifact.content) else {
            return Ok(None);
        };
        let head = &certificate.final_candidate.commit;
        let covered = super::admission::handoff_landing_review_ready_with(
            rt,
            task,
            Some(head),
            None,
            true,
            super::admission::HeadRefresh::Exact(&certificate),
        )?;
        Ok(covered.then(|| head.clone()))
    }

    fn confirm_replacement_review(
        &self,
        task: &Task,
        cert: &ReviewCertificate,
    ) -> Result<bool, OrbitError> {
        use orbit_types::workflow::ReviewAttemptState;
        if cert.task_ids.len() != 1
            || !super::admission::handoff_landing_review_ready_with(
                self.0.stored(),
                task,
                Some(&cert.final_candidate.commit),
                None,
                true,
                super::admission::HeadRefresh::Exact(cert),
            )?
        {
            return Ok(false);
        }
        let ws = self.0.base().workspace_id()?;
        let Some(ledger) = self
            .0
            .stored()
            .sqlite_store()?
            .read()?
            .review()
            .ledger(&ws, &cert.lineage_key)?
        else {
            return Ok(false);
        };
        Ok(ledger.task_ids == cert.task_ids
            && ledger.attempts.last().is_some_and(|attempt| {
                attempt.index > ledger.reset_through()
                    && attempt.attempt_id == cert.attempt_id
                    && Some(attempt.run_id.as_str()) == task.job_run_id.as_deref()
                    && attempt.candidate == cert.reviewed_candidate
                    // The immutable certificate carries the post-widening digest.
                // The attempt still carries its admission digest.
                && (attempt.task_meaning_digest == cert.task_meaning_digest
                    || !cert.selectors_widened.is_empty())
                    && attempt.released_at.is_none()
                    && matches!(
                        &attempt.state,
                        ReviewAttemptState::Settled { verdict } if verdict == &cert.verdict
                    )
            }))
    }

    fn landing_owed_hosted_checks(&self, task: &Task) -> Result<Vec<String>, OrbitError> {
        use orbit_types::workflow::{REVIEW_GATE_ARTIFACT, ReviewCertificate};
        let Some(artifact) =
            task::get_task_artifact(self.0.stored(), &task.id, REVIEW_GATE_ARTIFACT)?
        else {
            return Ok(Vec::new());
        };
        let Ok(certificate) = serde_json::from_slice::<ReviewCertificate>(&artifact.content) else {
            return Ok(Vec::new());
        };
        if !certificate.verdict.passed() {
            return Ok(Vec::new());
        }
        Ok(certificate
            .owner_owed_evidence
            .into_iter()
            .filter_map(|owed| owed.hosted_check)
            .collect())
    }

    fn task_review_evidence(
        &self,
        task: &Task,
        artifacts: &[ArtifactManifestFileV2],
    ) -> Result<Option<Value>, OrbitError> {
        task_review_projection(self.0.stored(), task, artifacts)
    }

    fn resume_review_evidence(&self, task_id: &str) -> Result<(), OrbitError> {
        evidence::resume_evidence_hold(self.0, task_id)
    }

    fn owner_question_evidence(&self, task_id: &str) -> Result<OwnerQuestionEvidence, OrbitError> {
        let task = task::get_task(self.0.stored(), task_id)?;
        let Some(hold) = evidence::evidence_hold(self.0.stored(), task_id)? else {
            return Ok(OwnerQuestionEvidence::Absent);
        };
        if task.status != TaskStatus::Blocked
            || hold.schema_version != 1
            || hold.requirements.is_empty()
            || combined_task_meaning_digest(&[(
                task.id.to_string(),
                task_meaning_digest(&task).map_err(orbit_automation::automation_error_to_orbit)?,
            )])
            .map_err(orbit_automation::automation_error_to_orbit)?
                != hold.task_meaning_digest
        {
            return Ok(OwnerQuestionEvidence::Absent);
        }
        if let Some(owner) = task.job_run_id.as_deref()
            && owner != hold.run_id
            && (!self.0.stored().task_run_is_local(&task)
                || !super::resumes_owner(self.0.stored(), &hold.run_id, owner)?)
        {
            return Ok(OwnerQuestionEvidence::Absent);
        }
        let Some(artifact) =
            task::get_task_artifact(self.0.stored(), &task.id, REVIEW_GATE_ARTIFACT)?
        else {
            return Ok(OwnerQuestionEvidence::Absent);
        };
        let Ok(certificate) = serde_json::from_slice::<ReviewCertificate>(&artifact.content) else {
            return Ok(OwnerQuestionEvidence::Absent);
        };
        if certificate.attempt_id != hold.attempt_id
            || certificate.final_candidate != hold.candidate
            || certificate.task_meaning_digest != hold.task_meaning_digest
            || !evidence::asks_owner_question(certificate.escalation.as_deref())
        {
            return Ok(OwnerQuestionEvidence::Absent);
        }
        if evidence::evidence_ready(self.0.stored(), task_id, &hold)? {
            Ok(OwnerQuestionEvidence::Ready)
        } else {
            Ok(OwnerQuestionEvidence::Pending)
        }
    }

    fn merged_head_reconciliation_refusal(
        &self,
        task: &Task,
        accepted: &AcceptedHandoff,
        pull_request: &HandoffPullRequest,
    ) -> Result<Option<String>, OrbitError> {
        reconciliation::merged_head_completion_refusal(
            self.0.stored(),
            task,
            accepted,
            pull_request,
        )
    }
}
