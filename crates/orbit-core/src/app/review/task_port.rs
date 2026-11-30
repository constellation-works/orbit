//! Review's side of the task-owned review port [ORB-17936].

use orbit_common::OrbitError;
use orbit_types::task::{ArtifactManifestFileV2, Task};
use orbit_types::workflow::ReviewAdmission;
use orbit_types::workflow::handoff::AcceptedHandoff;
use serde_json::Value;

use orbit_automation::review::{combined_task_meaning_digest, task_meaning_digest};
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{REVIEW_GATE_ARTIFACT, ReviewCertificate};

use super::{evidence, reconciliation, task_review_projection};
use crate::OrbitRuntime;
use crate::app::task;
use crate::app::task::HandoffPullRequest;
use crate::app::task::{OwnerQuestionEvidence, TaskReviewPort};

/// Review's implementation of the task-owned [`TaskReviewPort`], bound in
/// `app::port`.
pub(crate) struct TaskPort<'a>(pub(crate) &'a OrbitRuntime);

impl TaskReviewPort for TaskPort<'_> {
    fn forecast_review_admission(&self) -> Result<ReviewAdmission, OrbitError> {
        super::admission::snapshot(self.0)
    }

    fn handoff_landing_review_ready(
        &self,
        task: &Task,
        head: Option<&str>,
        manifest: Option<&[ArtifactManifestFileV2]>,
    ) -> Result<bool, OrbitError> {
        super::admission::handoff_landing_review_ready_with(
            self.0, task, head, manifest, false, false,
        )
    }

    fn observe_handoff_landing_review_ready(
        &self,
        task: &Task,
        head: Option<&str>,
        manifest: Option<&[ArtifactManifestFileV2]>,
    ) -> Result<bool, OrbitError> {
        super::admission::handoff_landing_review_ready_with(
            self.0, task, head, manifest, true, false,
        )
    }

    fn accepted_review_candidate(&self, task: &Task) -> Result<Option<String>, OrbitError> {
        use orbit_types::workflow::{REVIEW_GATE_ARTIFACT, ReviewCertificate};
        let Some(artifact) = task::get_task_artifact(self.0, &task.id, REVIEW_GATE_ARTIFACT)?
        else {
            return Ok(None);
        };
        let Ok(certificate) = serde_json::from_slice::<ReviewCertificate>(&artifact.content) else {
            return Ok(None);
        };
        let head = certificate.final_candidate.commit;
        Ok(super::admission::handoff_landing_review_ready_with(
            self.0,
            task,
            Some(&head),
            None,
            false,
            true,
        )?
        .then_some(head))
    }

    fn task_review_evidence(
        &self,
        task: &Task,
        artifacts: &[ArtifactManifestFileV2],
    ) -> Result<Option<Value>, OrbitError> {
        task_review_projection(self.0, task, artifacts)
    }

    fn resume_review_evidence(&self, task_id: &str) -> Result<(), OrbitError> {
        evidence::resume_evidence_hold(self.0, task_id)
    }

    fn owner_question_evidence(&self, task_id: &str) -> Result<OwnerQuestionEvidence, OrbitError> {
        let task = task::get_task(self.0, task_id)?;
        let Some(hold) = evidence::evidence_hold(self.0, task_id)? else {
            return Ok(OwnerQuestionEvidence::Absent);
        };
        if task.status != TaskStatus::Blocked
            || hold.schema_version != 1
            || hold.requirements.is_empty()
            || combined_task_meaning_digest(&[(
                task.id.to_string(),
                task_meaning_digest(&task).map_err(super::automation_error)?,
            )])
            .map_err(super::automation_error)?
                != hold.task_meaning_digest
        {
            return Ok(OwnerQuestionEvidence::Absent);
        }
        if let Some(owner) = task.job_run_id.as_deref()
            && owner != hold.run_id
            && (!self.0.task_run_is_local(&task)
                || !super::resumes_owner(self.0, &hold.run_id, owner)?)
        {
            return Ok(OwnerQuestionEvidence::Absent);
        }
        let Some(artifact) = task::get_task_artifact(self.0, &task.id, REVIEW_GATE_ARTIFACT)?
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
        if evidence::evidence_ready(self.0, task_id, &hold)? {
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
        reconciliation::merged_head_completion_refusal(self.0, task, accepted, pull_request)
    }
}
