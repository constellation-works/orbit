use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{TaskComment, TaskStatus};
use orbit_types::workflow::FailureHandoffDecision;
use serde_json::{Value, json};
use std::path::Path;

use super::conflict::{pipeline_checkpoint_string, pipeline_step};
use super::reviewer_repair::review_admission;
use super::{FOREIGN_REBASE_EVENT, PipelineFailure, REVIEW_ADMISSION_STEPS};
use crate::context::RuntimeHostRunSettings;
use crate::context::{
    ReviewGate, ReviewReleaseRequest, RunLifecycle, TaskAutomationUpdate, VcsEnvironment,
};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::candidate::{
    rebase_belongs_to_attempt, rebase_provenance_summary,
};
use crate::executor::automation::vcs::commit::retry_lineage::ensure_retry_descends_from;

pub(super) fn ensure_failure_handoff_ownership<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    task: &orbit_types::task::Task,
    run_id: &str,
) -> Result<(), OrbitError> {
    let task_owner = task.job_run_id.as_deref().ok_or_else(|| {
        OrbitError::Execution(format!(
            "pr_failure_handoff: task '{}' has no owning run; refusing handoff for run '{}'",
            task.id, run_id
        ))
    })?;
    if task_owner == run_id {
        return Ok(());
    }

    let worktree = pipeline_step(input, "worktree")?;
    let checkpoint_owner = input_string_field(worktree, "job_run_id")
        .or_else(|| input_string_field(worktree, "batch_id"))
        .ok_or_else(|| {
            OrbitError::Execution(format!(
                "pr_failure_handoff: resumed run '{run_id}' has no worktree ownership checkpoint"
            ))
        })?;
    if task_owner != checkpoint_owner {
        return Err(OrbitError::Execution(format!(
            "pr_failure_handoff: task '{}' belongs to run '{}', not active run '{}' or worktree checkpoint owner '{}'",
            task.id, task_owner, run_id, checkpoint_owner
        )));
    }

    ensure_retry_descends_from(
        host,
        "pr_failure_handoff",
        "worktree checkpoint owner",
        &task.id,
        run_id,
        &checkpoint_owner,
    )
}

/// Whether the in-progress rebase is the one `sync_base` started from this
/// run's `prepare_branch` checkpoint: its `orig-head`, `onto`, and
/// `head-name` must name the prepared head SHA, base SHA, and branch. Without
/// that checkpoint no Orbit step started a rebase, so none is owned.
pub(super) fn prepared_attempt_owns_rebase(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace_path: &Path,
) -> Result<bool, OrbitError> {
    let (Some(head), Some(head_sha), Some(base_sha)) = (
        pipeline_checkpoint_string(input, "prepare_branch", "head"),
        pipeline_checkpoint_string(input, "prepare_branch", "head_sha"),
        pipeline_checkpoint_string(input, "prepare_branch", "base_sha"),
    ) else {
        return Ok(false);
    };
    rebase_belongs_to_attempt(process_env, workspace_path, &head, &head_sha, &base_sha)
}

/// Leave a rebase this run did not start untouched: no abort, commit, push,
/// or PR. The task is blocked with the rebase provenance so an operator can
/// inspect the worktree; the original step error stays authoritative.
pub(super) fn refuse_foreign_rebase<H: RunLifecycle + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    task: &orbit_types::task::Task,
    failure: PipelineFailure<'_>,
    workspace_path: &Path,
) -> Result<Value, OrbitError> {
    let PipelineFailure {
        run_id,
        failed_step_id,
        ..
    } = failure;
    let provenance =
        rebase_provenance_summary(&host.run_settings().execution.delivery, workspace_path);
    let note = format!(
        "failure handoff refused a rebase this run did not start: run={run_id}, \
         failed_step={failed_step_id}, {provenance}; nothing was aborted, committed, pushed, \
         or published"
    );
    let message = format!(
        "Delivery stopped because an unrelated rebase is in progress; inspect `orbit run show {run_id} --json` before retrying."
    );
    host.apply_task_automation_update(
        &task.id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            status_event: Some(FOREIGN_REBASE_EVENT.to_string()),
            status_note: Some(note),
            append_comments: vec![TaskComment {
                actor: None,
                at: Utc::now(),
                by: "system".to_string(),
                message,
                operation_id: None,
            }],
            ..TaskAutomationUpdate::default()
        },
    )?;

    Ok(json!({
        "phase": "failure_handoff",
        "decision": FailureHandoffDecision::ForeignRebaseRefused.as_str(),
        "task_id": task.id,
        "handoff_run_id": run_id,
        "failed_step_id": failed_step_id,
        "workspace_path": workspace_path,
        "rebase_provenance": provenance,
        "pr_created": false,
        "task_status": "blocked",
    }))
}

/// [ORB-13890] Close every review attempt this run admitted that has no
/// verdict yet, charging the reviewer runtime it spent, so a failed or
/// timed-out reviewer step never leaves its attempt open for the lineage.
/// Only the run's own admission checkpoints are read, so this needs no task
/// ownership proof. The original failure stays authoritative: a release
/// error is logged, not raised; the run's termination releases it again.
pub(super) fn release_review_attempts<H: ReviewGate + ?Sized>(
    host: &H,
    input: &Value,
    run_id: &str,
) {
    for step in REVIEW_ADMISSION_STEPS {
        let Some(admission) = review_admission(input, step) else {
            continue;
        };
        let Some(admitted) = admission.admitted() else {
            continue;
        };
        let (lineage_key, attempt_id) = (admitted.lineage_key.trim(), admitted.attempt_id.trim());
        if lineage_key.is_empty() || attempt_id.is_empty() {
            continue;
        }
        let request = ReviewReleaseRequest {
            run_id: run_id.to_string(),
            lineage_key: lineage_key.to_string(),
            attempt_id: attempt_id.to_string(),
        };
        if let Err(error) = host.release_review_attempt(&request) {
            tracing::warn!(
                run_id = %run_id,
                attempt_id = %request.attempt_id,
                error = %error,
                "pr_failure_handoff could not release the review attempt; run termination releases it"
            );
        }
    }
}
