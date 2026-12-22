use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{TaskComment, TaskDecision, TaskStatus};
use orbit_types::workflow::{
    FailureHandoffDecision, REVIEW_FIX_VALIDATION_FAILURE_SCHEMA_VERSION,
    RecordedReviewFixValidationFailure, ReviewGateAdmissionOutput, ReviewGateHistoryEvent,
    ReviewGateHistoryNote, ReviewGateRefusal,
};
use serde_json::{Value, json};
use std::path::Path;

use super::conflict::{pipeline_checkpoint_string, pipeline_step};
use super::preserve::recorded_spec_digest;
use super::{PipelineFailure, REVIEW_GATE_EVENT, REVIEW_VALIDATION_STEP};
use crate::context::{
    HostEnvironment, ReviewGate, RunLifecycle, TaskAutomationUpdate, VcsEnvironment,
};
use crate::executor::automation::vcs::candidate::push_batch_changes_inner;
use crate::executor::automation::vcs::candidate::remote_branch_sha;
use crate::executor::automation::vcs::commit::{is_partial_repair_message, partial_repair_message};
use crate::executor::automation::vcs::git::{git_output, git_output_raw};

/// A fresh run resets its review ledger; bound automatic continuations across
/// those lineages by the preserved tree instead of the rewritten commit.
const REVIEW_TIMEOUT_MAX_REQUEUES: usize = 1;

/// Preserve a candidate the before-PR review gate refused to publish.
///
/// Uncommitted reviewer changes are committed under the reviewer identity the
/// gate admitted, never as implementer work; the implementation and reviewer
/// commits stay as they are; the branch is pushed so partial fixes and
/// evidence are recoverable. The task records the bounded timeout requeue,
/// evidence hold or substantive escalation. No PR is opened.
pub(super) fn preserve_review_gate_candidate<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    input: &Value,
    task: &orbit_types::task::Task,
    failure: PipelineFailure<'_>,
    workspace_path: &Path,
) -> Result<Value, OrbitError> {
    let PipelineFailure {
        run_id,
        failed_step_id,
        error_code,
        error_message: _,
    } = failure;
    let admission = pipeline_step(input, "review_gate_admit")
        .ok()
        .and_then(|output| ReviewGateAdmissionOutput::from_value(output).ok());
    let admitted = admission
        .as_ref()
        .and_then(ReviewGateAdmissionOutput::admitted);
    let reviewer_model = admitted.and_then(|admitted| admitted.reviewer.model_label());
    let attempt_id = admitted
        .map(|admitted| admitted.attempt_id.trim())
        .filter(|attempt_id| !attempt_id.is_empty());
    let settings = host.run_settings();
    let partial_repair = match &reviewer_model {
        Some(model) => crate::executor::automation::vcs::review_gate::commit_reviewer_repairs(
            &settings.execution.delivery,
            workspace_path,
            model,
            &partial_repair_message(
                orbit_types::workflow::CommitType::for_task_type(task.task_type),
                &task.id,
                run_id,
                failed_step_id,
                attempt_id,
            ),
            &settings.pr_config.conventions.commit_emails,
        )?,
        None => None,
    };
    let leftover = crate::executor::automation::vcs::review_gate::uncommitted_paths(
        &host.run_settings().execution.delivery,
        workspace_path,
    )?;
    let head = git_output(
        &host.run_settings().execution.delivery,
        workspace_path,
        &["rev-parse", "--abbrev-ref", "HEAD"],
    )?
    .trim()
    .to_string();
    if head == "HEAD" {
        return Err(OrbitError::Execution(
            "pr_failure_handoff: review-gate candidate is detached".to_string(),
        ));
    }
    let head_sha = git_output(
        &host.run_settings().execution.delivery,
        workspace_path,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )?;
    let candidate_tree = git_output(
        &host.run_settings().execution.delivery,
        workspace_path,
        &["rev-parse", "--verify", "HEAD^{tree}"],
    )?;
    let implementation_tree =
        implementation_tree(&host.run_settings().execution.delivery, workspace_path)?;
    let pushed = push_batch_changes_inner(
        host,
        &review_gate_preservation_push_input(
            &host.run_settings().execution.delivery,
            input,
            &head,
            workspace_path,
            &head_sha,
        )?,
        workspace_path,
    )?;

    // Only admission reaches this handoff with a held-evidence refusal:
    // settlement ends the run as a held outcome before any failure handoff.
    // Admission refuses before it reserves an attempt, and a requeued task is
    // admitted by a later run. Its refusal already proved that the held
    // candidate's tree and task meaning still match and that the evidence has
    // not arrived, so the admission path checks only the candidate commit.
    // [ORB-15714] Each decision reads the step's typed code, never its text.
    let refusal = ReviewGateRefusal::from_error_code(error_code);
    let evidence_hold = task.status == TaskStatus::InProgress
        && failed_step_id == "review_gate_admit"
        && refusal == Some(ReviewGateRefusal::AwaitingEvidence)
        && host.get_task_artifacts(&task.id)?.iter().any(|artifact| {
            artifact.path == orbit_types::workflow::REVIEW_EVIDENCE_HOLD_ARTIFACT
                && artifact.created_by.as_deref() == Some("system")
                && serde_json::from_slice::<orbit_types::workflow::ReviewEvidenceHold>(
                    &artifact.content,
                )
                .is_ok_and(|hold| {
                    !hold.requirements.is_empty() && hold.candidate.commit == head_sha
                })
        });
    let timed_out = task.status == TaskStatus::InProgress
        && failed_step_id == "review"
        && refusal == Some(ReviewGateRefusal::TimeoutIncomplete);
    let timeout_requeues = if timed_out {
        host.get_task_history(&task.id)?
            .iter()
            .filter(|entry| {
                ReviewGateHistoryEvent::from_event(&entry.event)
                    == Some(ReviewGateHistoryEvent::TimeoutIncomplete)
                    && entry.note.as_deref().is_some_and(|note| {
                        let parsed = ReviewGateHistoryNote::from_text(note);
                        parsed
                            .as_ref()
                            .and_then(ReviewGateHistoryNote::recorded_tree)
                            == Some(implementation_tree.as_str())
                    })
            })
            .count()
    } else {
        0
    };
    let timeout_exhausted = timed_out && timeout_requeues >= REVIEW_TIMEOUT_MAX_REQUEUES;
    // [ORB-15130] Settlement released an attempt whose reviewer ended with only
    // its initial placeholder report: no verdict, so no escalation to decide.
    let abandoned =
        failed_step_id == "review_gate_settle" && refusal == Some(ReviewGateRefusal::Abandoned);
    let (status, event, decision) = if evidence_hold {
        (
            TaskStatus::InProgress,
            ReviewGateHistoryEvent::AwaitingEvidence.as_str(),
            FailureHandoffDecision::AwaitingReviewEvidence,
        )
    } else if timeout_exhausted {
        (
            TaskStatus::Blocked,
            "review_timeout_requeue_exhausted",
            FailureHandoffDecision::BlockedReviewGate,
        )
    } else if timed_out {
        (
            TaskStatus::Backlog,
            ReviewGateHistoryEvent::TimeoutIncomplete.as_str(),
            FailureHandoffDecision::IncompleteReviewTimeout,
        )
    } else {
        (
            TaskStatus::Blocked,
            REVIEW_GATE_EVENT,
            FailureHandoffDecision::BlockedReviewGate,
        )
    };
    let continuation = if evidence_hold {
        "Awaiting named external evidence. Attach each matching passing result and its log to the task; once all checks arrive, delivery is requeued for review.".to_string()
    } else if timeout_exhausted {
        format!(
            "Reviewer timed out again on the same implementation tree; automatic timeout requeue limit exhausted ({timeout_requeues}/{REVIEW_TIMEOUT_MAX_REQUEUES}). Delivery is blocked. Repair the candidate or record an operator decision before continuing; the partial report is retained."
        )
    } else if timed_out {
        format!(
            "Reviewer timed out and settled incomplete. The partial report is retained; delivery is requeued ({}/{REVIEW_TIMEOUT_MAX_REQUEUES} automatic timeout requeues for this implementation tree). A fresh run starts a new review lineage with its captured budget; resuming the same lineage uses its remaining budget.",
            timeout_requeues + 1,
        )
    } else if abandoned {
        "The reviewer ended its session with only its initial placeholder report, so the review produced no verdict. The attempt was released and the candidate's review is not spent. Delivery is blocked until a reviewer is admitted again by resuming the run or requeueing the task; it runs within the review's remaining minutes."
            .to_string()
    } else {
        "A substantive review escalation requires a recorded repair or scope decision.".to_string()
    };
    let note = ReviewGateHistoryNote::preservation_text(
        run_id,
        failed_step_id,
        &head_sha,
        &candidate_tree,
        &implementation_tree,
        &head,
        &continuation,
    );
    let reason = if failed_step_id == REVIEW_VALIDATION_STEP {
        "reviewer fixes failed validation"
    } else if evidence_hold {
        "review evidence is missing"
    } else if timed_out {
        "the reviewer timed out"
    } else if abandoned {
        "the review ended without a verdict"
    } else {
        "the review gate escalated"
    };
    let at = Utc::now();
    let append_history = if failed_step_id == REVIEW_VALIDATION_STEP {
        vec![
            RecordedReviewFixValidationFailure {
                schema_version: REVIEW_FIX_VALIDATION_FAILURE_SCHEMA_VERSION,
                run_id: run_id.to_string(),
                attempt_id: attempt_id.map(str::to_string),
                candidate_commit: head_sha.clone(),
            }
            .history_entry(at, "system")
            .map_err(|error| {
                OrbitError::Execution(format!(
                    "serialize reviewer-fix validation failure: {error}"
                ))
            })?,
        ]
    } else {
        Vec::new()
    };
    host.apply_task_automation_update(
        &task.id,
        TaskAutomationUpdate {
            expected_status: Some(task.status),
            status: Some(status),
            status_event: Some(event.to_string()),
            status_note: Some(note.clone()),
            // Only the escalation that blocks names its run in the note.
            status_decision: (event == REVIEW_GATE_EVENT).then(|| TaskDecision::RunTransition {
                run_id: run_id.to_string(),
            }),
            append_comments: vec![TaskComment {
                actor: None,
                at,
                by: "system".to_string(),
                message: format!(
                    "Publication stopped because {reason}; inspect \
                     `orbit run show {run_id} --json` for the next step."
                ),
                operation_id: None,
            }],
            append_history,
            ..TaskAutomationUpdate::default()
        },
    )?;

    Ok(json!({
        "phase": "failure_handoff",
        "decision": decision.as_str(),
        "task_id": task.id,
        "handoff_run_id": run_id,
        "failed_step_id": failed_step_id,
        "branch": head,
        "head_sha": head_sha,
        "candidate_tree": candidate_tree,
        "implementation_tree": implementation_tree,
        "partial_repair_commit": partial_repair.map(|commit| commit.commit),
        "uncommitted_paths": leftover,
        "push": pushed,
        "pr_created": false,
        "task_status": status.to_string(),
        "task_spec_digest": recorded_spec_digest(host, &task.id)?,
    }))
}

/// The tree of the implementation commit under the candidate head.
///
/// Walks back over the gate's own partial-repair commits, which stack when a
/// requeued run builds on a preserved candidate and times out again. The
/// timeout bound is keyed on this tree: the reviewer's partial work changes
/// the candidate tree on every timeout and must not renew the allowance.
fn implementation_tree(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<String, OrbitError> {
    let mut commit = git_output(
        process_env,
        workspace_path,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )?;
    loop {
        let message = git_output_raw(
            process_env,
            workspace_path,
            &["log", "-1", "--format=%B", "--end-of-options", &commit],
        )?;
        let is_partial_repair = is_partial_repair_message(&message, None);
        if !is_partial_repair {
            break;
        }
        let lineage = git_output(
            process_env,
            workspace_path,
            &["rev-list", "--parents", "-n", "1", &commit],
        )?;
        match lineage.split_whitespace().nth(1) {
            Some(parent) => commit = parent.to_string(),
            None => break,
        }
    }
    git_output(
        process_env,
        workspace_path,
        &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
    )
}

/// Push input for a review-gate preservation.
///
/// First-time (missing origin) and fast-forward pushes ignore the lease
/// fields. A diverged origin is replaced only when the lease names the exact
/// remote SHA `git_push` currently observes. `rewrite_performed` is set by
/// this handoff even when this run's `sync_base` did not rewrite: a previous
/// preservation (or re-implementation onto the same head) still has to replace
/// the published candidate.
fn review_gate_preservation_push_input(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    branch: &str,
    workspace_path: &Path,
    local_sha: &str,
) -> Result<Value, OrbitError> {
    let mut push_input = json!({
        "branch": branch,
        "workspace_path": workspace_path,
    });
    if let Some((head_before, expected_remote_sha)) =
        review_gate_rewrite_lease(process_env, input, branch, workspace_path, local_sha)?
    {
        push_input["rewrite_performed"] = json!(true);
        push_input["rewrite_head_before"] = json!(head_before);
        push_input["expected_remote_sha"] = json!(expected_remote_sha);
    }
    Ok(push_input)
}

fn review_gate_rewrite_lease(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    branch: &str,
    workspace_path: &Path,
    local_sha: &str,
) -> Result<Option<(String, String)>, OrbitError> {
    let checkpointed_remote = pipeline_checkpoint_string(input, "sync_base", "remote_sha_before")
        .or_else(|| pipeline_checkpoint_string(input, "prepare_branch", "remote_sha"));
    let expected_remote_sha = match checkpointed_remote {
        Some(sha) => sha,
        None => match remote_branch_sha(process_env, workspace_path, branch)? {
            Some(sha) => sha,
            None => return Ok(None),
        },
    };

    let head_before = pipeline_checkpoint_string(input, "sync_base", "head_sha_before")
        .filter(|sha| sha != local_sha)
        .or_else(|| (expected_remote_sha != local_sha).then(|| expected_remote_sha.clone()));
    Ok(head_before.map(|head_before| (head_before, expected_remote_sha)))
}
