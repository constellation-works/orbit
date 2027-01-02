//! The before-landing review of a published pull request that did not
//! approve, or a completion step that failed after it: keep the reviewer's
//! work, leave the pull request open and say why completion stopped.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::fs::selector::claim_new_path_is_safe;
use orbit_types::task::{TaskArtifact, TaskComment};
use orbit_types::workflow::{
    FailureHandoffDecision, REVIEW_PR_MERGED_OUTSIDE_ORBIT, ReviewGateAdmissionOutput,
    ReviewGateRefusal,
};
use serde_json::{Value, json};

use super::conflict::{pipeline_checkpoint_string, pipeline_step};
use super::preserve::recorded_spec_digest;
use super::reviewer_repair::{ReviewStage, commit_partial_repair, review_admission};
use super::{LANDING_REVIEW_STEPS, PipelineFailure};
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle, TaskAutomationUpdate};
use crate::executor::automation::input::{canonicalize_existing_dir, required_input_string};
use crate::executor::automation::vcs::candidate::claim::carry_to_durable_ref;
use crate::executor::automation::vcs::candidate::push_batch_changes_inner;
use crate::executor::automation::vcs::commit::{capture_uncommitted_diff, uncommitted_paths};
use crate::executor::automation::vcs::worktree::{
    binary_patch, commit_at, current_branch, paths_between,
};

/// The settlement step of the before-landing review.
const LANDING_SETTLE_STEP: &str = "landing_review_gate_settle";

/// The refusal a before-landing settlement leads with when the verdict is
/// `incomplete`.
const INCOMPLETE_VERDICT_REFUSAL: &str = "review_gate_blocked: verdict incomplete";

/// [ORB-15329] Push the reviewer commit a before-landing review recorded
/// before it settled `incomplete`, so it is not stranded in this host's
/// worktree.
///
/// Settlement commits the reviewer's repair before it judges the verdict, so
/// an `incomplete` refusal leaves that commit on the worktree branch and
/// `landing_push` never runs. It goes onto the published head the review
/// reviewed under a lease on it and nowhere else. This is a preservation
/// push: the commit is neither approved nor revalidated, the PR stays open
/// and unmerged, and `complete_pr` does not run. `None` when the failure is
/// not an incomplete settlement; otherwise the outcome, where a push that
/// could not be made is recorded rather than raised so the original failure
/// stays authoritative.
pub(super) fn push_incomplete_landing_reviewer_commit<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    input: &Value,
    failure: PipelineFailure<'_>,
) -> Option<Value> {
    let PipelineFailure {
        failed_step_id,
        error_message,
        ..
    } = failure;
    // A merged PR cannot incorporate the reviewer's unapproved commit.
    if failed_step_id != LANDING_SETTLE_STEP
        || !error_message.contains(INCOMPLETE_VERDICT_REFUSAL)
        || error_message.contains(REVIEW_PR_MERGED_OUTSIDE_ORBIT)
    {
        return None;
    }
    Some(
        push_landing_reviewer_commit(host, input)
            .unwrap_or_else(|error| json!({"decision": "push_failed", "error": error.to_string()})),
    )
}

fn push_landing_reviewer_commit<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    let worktree = pipeline_step(input, "worktree")?;
    let workspace_path = canonicalize_existing_dir(
        required_input_string(worktree, "workspace_path")?,
        "pipeline.worktree.workspace_path",
    )?;
    let missing = |step: &str, field: &str| {
        OrbitError::Execution(format!(
            "pr_failure_handoff: the run recorded no `{step}.{field}`"
        ))
    };
    let branch = pipeline_checkpoint_string(input, "sync_base", "head")
        .ok_or_else(|| missing("sync_base", "head"))?;
    let published = pipeline_checkpoint_string(input, "push", "local_sha")
        .ok_or_else(|| missing("push", "local_sha"))?;
    if commit_at(
        &host.run_settings().execution.delivery,
        &workspace_path,
        &branch,
    )? == published
    {
        return Ok(json!({"decision": "no_reviewer_commit", "published_head_sha": published}));
    }
    let mut pushed = push_batch_changes_inner(
        host,
        &json!({
            "branch": branch,
            "workspace_path": workspace_path,
            "lease_remote_sha": published,
        }),
        &workspace_path,
    )?;
    pushed["published_head_sha"] = json!(published);
    Ok(pushed)
}

/// Preserve a non-accept before-landing review's fix commit or mid-repair
/// work onto `refs/orbit/candidates/<task>/<run>` (never pushing rejected or
/// unvalidated commits to the PR head branch), or save an uncommitted diff as
/// a task artifact when a commit/push fails.
pub(super) fn preserve_landing_reviewer_repair<H: HostEnvironment + ?Sized>(
    host: &H,
    task: &orbit_types::task::Task,
    input: &Value,
    failure: PipelineFailure<'_>,
) -> Option<(Value, Option<TaskArtifact>)> {
    if !LANDING_REVIEW_STEPS.contains(&failure.failed_step_id)
        || failure
            .error_message
            .contains(REVIEW_PR_MERGED_OUTSIDE_ORBIT)
    {
        return None;
    }
    Some(preserve_landing_reviewer_repair_inner(
        host, task, input, failure,
    ))
}

fn preserve_landing_reviewer_repair_inner<H: HostEnvironment + ?Sized>(
    host: &H,
    task: &orbit_types::task::Task,
    input: &Value,
    failure: PipelineFailure<'_>,
) -> (Value, Option<TaskArtifact>) {
    let PipelineFailure {
        run_id,
        failed_step_id,
        ..
    } = failure;
    let worktree = match pipeline_step(input, "worktree")
        .and_then(|step| required_input_string(step, "workspace_path"))
        .and_then(|raw| canonicalize_existing_dir(raw, "pipeline.worktree.workspace_path"))
    {
        Ok(path) => path,
        Err(error) => {
            return (
                json!({"decision": "unavailable", "error": error.to_string()}),
                None,
            );
        }
    };
    let branch = pipeline_checkpoint_string(input, "sync_base", "head").or_else(|| {
        current_branch(&host.run_settings().execution.delivery, &worktree)
            .ok()
            .filter(|name| !name.is_empty())
    });
    let admission = review_admission(input, "landing_review_gate_admit");
    let admitted = admission
        .as_ref()
        .and_then(ReviewGateAdmissionOutput::admitted);
    let Some(published) = pipeline_checkpoint_string(input, "push", "local_sha")
        .or_else(|| admitted.map(|entry| entry.head_sha.clone()))
        .filter(|sha| !sha.is_empty())
    else {
        return (
            json!({
                "decision": "unavailable",
                "error": "pr_failure_handoff: the run recorded no `push.local_sha`",
            }),
            None,
        );
    };

    let mut committed_by_handoff = false;
    if failed_step_id == "landing_review"
        && let Ok(uncommitted) =
            uncommitted_paths(&host.run_settings().execution.delivery, &worktree)
        && !uncommitted.is_empty()
    {
        // Orbit authors the repair when the admission named no reviewer.
        let reviewer_model = admitted
            .and_then(|entry| entry.reviewer.model_label())
            .unwrap_or_else(|| "orbit".to_string());
        match commit_partial_repair(host, task, failure, admitted, &reviewer_model, &worktree) {
            Ok(Some(_)) => committed_by_handoff = true,
            Ok(None) => {}
            Err(commit_error) => {
                match capture_uncommitted_diff(&host.run_settings().execution.delivery, &worktree) {
                    Ok(Some(diff)) => {
                        let artifact_path = format!("landing-review-uncommitted-{run_id}.patch");
                        return (
                            json!({
                                "decision": "commit_refused",
                                "published_head_sha": published,
                                "error": commit_error.to_string(),
                                "diff_artifact": artifact_path,
                            }),
                            Some(TaskArtifact::from_bytes(artifact_path, diff)),
                        );
                    }
                    Ok(None) => {
                        return (
                            json!({
                                "decision": "commit_refused",
                                "published_head_sha": published,
                                "error": commit_error.to_string(),
                            }),
                            None,
                        );
                    }
                    Err(diff_error) => {
                        return (
                            json!({
                                "decision": "commit_refused",
                                "published_head_sha": published,
                                "error": commit_error.to_string(),
                                "diff_error": diff_error.to_string(),
                            }),
                            None,
                        );
                    }
                }
            }
        }
    }

    let head_sha = match branch.as_deref() {
        Some(branch_name) => commit_at(
            &host.run_settings().execution.delivery,
            &worktree,
            branch_name,
        )
        .or_else(|_| commit_at(&host.run_settings().execution.delivery, &worktree, "HEAD")),
        None => commit_at(&host.run_settings().execution.delivery, &worktree, "HEAD"),
    };
    let head_sha = match head_sha {
        Ok(sha) => sha,
        Err(error) => {
            return (
                json!({
                    "decision": "unavailable",
                    "published_head_sha": published,
                    "error": error.to_string(),
                }),
                None,
            );
        }
    };
    if head_sha == published {
        return (
            json!({
                "decision": "no_reviewer_commit",
                "published_head_sha": published,
            }),
            None,
        );
    }

    match carry_to_durable_ref(
        host,
        &worktree,
        branch.as_deref().unwrap_or(""),
        &head_sha,
        &task.id,
        run_id,
    ) {
        Ok(durable_ref) => (
            json!({
                "decision": "preserved",
                "commit_sha": head_sha,
                "published_head_sha": published,
                "ref": durable_ref,
                "committed_by_handoff": committed_by_handoff,
            }),
            None,
        ),
        Err(error) => {
            // Disable rename detection for both the inventory and patch: each
            // endpoint must pass the path guard independently, including deletions.
            let patch = paths_between(
                &host.run_settings().execution.delivery,
                &worktree,
                &published,
                &head_sha,
            )
            .ok()
            .and_then(|paths| {
                let (safe, protected): (Vec<String>, Vec<String>) = paths
                    .into_iter()
                    .partition(|path| claim_new_path_is_safe(path));
                if safe.is_empty() {
                    return None;
                }
                // A literal pathspec also matches descendants. A file that
                // replaces a published directory (or the reverse) would pull
                // its protected descendants back in, so exclude them by name.
                let pathspecs = safe
                    .iter()
                    .map(|path| format!(":(literal){path}"))
                    .chain(
                        protected
                            .iter()
                            .map(|path| format!(":(exclude,literal){path}")),
                    )
                    .collect::<Vec<_>>();
                binary_patch(
                    &host.run_settings().execution.delivery,
                    &worktree,
                    &published,
                    &head_sha,
                    &pathspecs,
                )
                .ok()
            })
            .filter(|diff| !diff.iter().all(u8::is_ascii_whitespace))
            .map(|diff| orbit_common::security::redaction::redact_all_bytes(&diff));
            if let Some(diff) = patch {
                let artifact_path = format!("landing-review-fix-{run_id}.patch");
                (
                    json!({
                        "decision": "preserve_failed",
                        "commit_sha": head_sha,
                        "published_head_sha": published,
                        "error": error,
                        "diff_artifact": artifact_path,
                    }),
                    Some(TaskArtifact::from_bytes(artifact_path, diff)),
                )
            } else {
                (
                    json!({
                        "decision": "preserve_failed",
                        "commit_sha": head_sha,
                        "published_head_sha": published,
                        "error": error,
                    }),
                    None,
                )
            }
        }
    }
}

pub(super) fn preserve_completion_failure<H: RunLifecycle + ?Sized>(
    host: &H,
    task: &orbit_types::task::Task,
    failure: PipelineFailure<'_>,
    pr_number: &str,
    reviewer_push: Option<&Value>,
    reviewer_preservation: Option<&Value>,
    preservation_artifact: Option<TaskArtifact>,
) -> Result<Value, OrbitError> {
    let PipelineFailure {
        run_id,
        failed_step_id,
        error_code,
        error_message,
    } = failure;
    let pr_url = task
        .external_refs
        .iter()
        .find(|external_ref| external_ref.system == "github-pr" && external_ref.id == pr_number)
        .and_then(|external_ref| external_ref.url.clone());
    // [ORB-14849] A before-landing review that did not approve settles here
    // too: its PR stays open and unmerged, under the step's typed reason.
    let landing_review = LANDING_REVIEW_STEPS
        .contains(&failed_step_id)
        .then(|| typed_reason(error_code, error_message));
    let merged_outside_orbit =
        landing_review.is_some() && error_message.contains(REVIEW_PR_MERGED_OUTSIDE_ORBIT);
    let note = if merged_outside_orbit {
        format!(
            "Before-landing review ended because the pull request had already merged; inspect `orbit run show {run_id} --json` for details."
        )
    } else if landing_review.is_some() {
        let reason = ReviewStage::BeforeLanding.stop_reason(
            ReviewGateRefusal::from_error_code(error_code),
            failed_step_id,
        );
        format!(
            "Before-landing review stopped because {reason}; inspect `orbit run show {run_id} --json` before deciding what to do next."
        )
    } else {
        format!(
            "Pull request completion stopped because a completion step failed; inspect `orbit run show {run_id} --json` before retrying."
        )
    };
    host.apply_task_automation_update(
        &task.id,
        TaskAutomationUpdate {
            append_comments: vec![TaskComment {
                actor: None,
                at: Utc::now(),
                by: "system".to_string(),
                message: note,
                operation_id: None,
            }],
            upsert_artifacts: preservation_artifact.into_iter().collect(),
            ..TaskAutomationUpdate::default()
        },
    )?;

    Ok(json!({
        "phase": "failure_handoff",
        "decision": if landing_review.is_some() {
            FailureHandoffDecision::LandingReviewFailure.as_str()
        } else {
            FailureHandoffDecision::ReviewCompletionFailure.as_str()
        },
        "reason": landing_review,
        "reviewer_push": reviewer_push,
        "reviewer_preservation": reviewer_preservation,
        // An operator requeue of the task this run's final recovery blocked
        // resumes the kept PR only for the run and specification named here.
        "task_id": task.id,
        "handoff_run_id": run_id,
        "task_spec_digest": recorded_spec_digest(host, &task.id)?,
        "failed_step_id": failed_step_id,
        "pr_number": pr_number,
        "pr_url": pr_url,
        "candidate_preserved": true,
        "task_status": task.status.to_string(),
    }))
}

/// The typed reason for a failed step: a review-gate refusal's code, else the
/// first `snake_case:` token its message leads with, such as
/// `push_lease_lost`, else the step's error code.
fn typed_reason(error_code: &str, error_message: &str) -> String {
    if let Some(refusal) = ReviewGateRefusal::from_error_code(error_code) {
        return refusal.error_code().to_string();
    }
    error_message
        .split_whitespace()
        .filter_map(|word| word.strip_suffix(':'))
        .find(|word| {
            word.contains('_')
                && word
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
        .unwrap_or(error_code)
        .to_string()
}
