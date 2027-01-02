//! What the before-PR and before-landing review handoffs share: the admitted
//! reviewer, the commit that keeps its unfinished repair, and why it stopped.

use orbit_common::OrbitError;
use orbit_types::task::Task;
use orbit_types::workflow::{
    CommitIdentity, CommitType, ReviewGateAdmissionOutput, ReviewGateAdmitted, ReviewGateRefusal,
};
use serde_json::Value;
use std::path::Path;

use super::conflict::pipeline_step;
use super::{LANDING_REVIEW_VALIDATION_STEP, PipelineFailure, REVIEW_VALIDATION_STEP};
use crate::context::HostEnvironment;
use crate::executor::automation::vcs::commit::{commit_reviewer_repairs, partial_repair_message};

/// Which review a failed run stopped in.
#[derive(Clone, Copy)]
pub(super) enum ReviewStage {
    /// The review that gates opening the pull request.
    BeforePr,
    /// The review of the published pull request.
    BeforeLanding,
}

impl ReviewStage {
    /// Why this review stopped delivery, as the task comment words it.
    /// `refusal` is the refusal the caller acts on, `None` for any other
    /// failure of the review's steps.
    pub(super) fn stop_reason(
        self,
        refusal: Option<ReviewGateRefusal>,
        failed_step_id: &str,
    ) -> &'static str {
        let validation_step = match self {
            Self::BeforePr => REVIEW_VALIDATION_STEP,
            Self::BeforeLanding => LANDING_REVIEW_VALIDATION_STEP,
        };
        match (refusal, self) {
            (Some(ReviewGateRefusal::TimeoutIncomplete), _) => "the reviewer timed out",
            (Some(ReviewGateRefusal::AwaitingEvidence), _) => "review evidence is missing",
            (Some(ReviewGateRefusal::Abandoned), Self::BeforePr) => {
                "the review ended without a verdict"
            }
            (Some(ReviewGateRefusal::Abandoned), Self::BeforeLanding) => {
                "the reviewer left without a verdict"
            }
            (Some(ReviewGateRefusal::Blocked), Self::BeforeLanding) => "the review did not approve",
            (None, _) if failed_step_id == validation_step => "reviewer fixes failed validation",
            (Some(ReviewGateRefusal::Blocked) | None, Self::BeforePr) => {
                "the review gate escalated"
            }
            (None, Self::BeforeLanding) => "a review step failed",
        }
    }
}

/// The admission `step` checkpointed, or `None` when the run never reached it
/// or its output is malformed.
pub(super) fn review_admission(input: &Value, step: &str) -> Option<ReviewGateAdmissionOutput> {
    pipeline_step(input, step)
        .ok()
        .and_then(|output| ReviewGateAdmissionOutput::from_value(output).ok())
}

/// Commit what the stopped reviewer left uncommitted as a partial repair
/// authored by `reviewer_model`. `None` when the worktree was clean.
pub(super) fn commit_partial_repair<H: HostEnvironment + ?Sized>(
    host: &H,
    task: &Task,
    failure: PipelineFailure<'_>,
    admitted: Option<&ReviewGateAdmitted>,
    reviewer_model: &str,
    workspace_path: &Path,
) -> Result<Option<CommitIdentity>, OrbitError> {
    let settings = host.run_settings();
    commit_reviewer_repairs(
        &settings.execution.delivery,
        workspace_path,
        reviewer_model,
        &partial_repair_message(
            CommitType::for_task_type(task.task_type),
            &task.id,
            failure.run_id,
            failure.failed_step_id,
            admitted.map(|entry| entry.attempt_id.as_str()),
        ),
        &settings.pr_config.conventions.commit_emails,
    )
}
