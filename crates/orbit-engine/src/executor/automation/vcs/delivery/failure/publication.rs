//! Publication of a failed run's candidate: commit it, push its branch, open
//! its `[BLOCKED]` pull request, and block the task on whichever resulted.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{ExternalRef, Task, TaskComment, TaskDecision, TaskStatus};
use orbit_types::workflow::{
    FailureHandoffDecision, FailureHandoffHistoryNote, RecordedCandidateConflict,
};
use serde_json::{Value, json};
use std::path::Path;

use super::conflict::{blocked_pr_body, pipeline_checkpoint_string};
use super::preserve::recorded_spec_digest;
use super::{CONFLICT_BLOCKED_EVENT, FAILURE_HANDOFF_EVENT, PipelineFailure};
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle, TaskAutomationUpdate};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::candidate::{
    commit_failure_candidate, original_base_sha, push_batch_changes_inner, refreshed_base_tip,
};
use crate::executor::automation::vcs::commit::handoff::ensure_executing_run_not_terminal;
use crate::executor::automation::vcs::delivery::{
    UncheckedPrOutcome, UncheckedPrRequest, close_earlier_task_pull_requests,
    open_or_reuse_unchecked, section_gaps,
};
use crate::executor::automation::vcs::worktree::head_branch;

/// What the blocked-PR phases share once every hold has been ruled out.
pub(super) struct BlockedHandoff<'a, H: ?Sized> {
    pub(super) host: &'a H,
    pub(super) input: &'a Value,
    pub(super) job_input: &'a Value,
    /// The pipeline's `worktree` checkpoint.
    pub(super) worktree: &'a Value,
    pub(super) task: &'a Task,
    pub(super) failure: PipelineFailure<'a>,
    pub(super) workspace_path: &'a Path,
}

/// The committed failure candidate and the bases it is published against.
pub(super) struct PreparedCandidate {
    checkpoint_owner: String,
    head: String,
    head_sha: String,
    committed_files: Vec<String>,
    conflicting_paths: Vec<String>,
    base: String,
    /// The candidate's computed merge base. Handoff outputs prefer the
    /// worktree checkpoint's `base_sha`; the PR body and notes use this one.
    original_base_sha: String,
    target_base_sha: String,
    prepared_base_sha: Option<String>,
    synchronized_base_sha: Option<String>,
}

impl PreparedCandidate {
    fn conflict_blocked(&self) -> bool {
        !self.conflicting_paths.is_empty()
    }

    fn status_event(&self) -> &'static str {
        if self.conflict_blocked() {
            CONFLICT_BLOCKED_EVENT
        } else {
            FAILURE_HANDOFF_EVENT
        }
    }

    /// Why delivery stopped, as the task comment words it.
    fn failure_cause(&self) -> &'static str {
        if self.conflict_blocked() {
            "of a merge conflict"
        } else {
            "a delivery step failed"
        }
    }
}

/// What one publication outcome records on the blocked task.
struct PublicationRecord {
    decision: FailureHandoffDecision,
    external_refs: Vec<ExternalRef>,
    note: String,
    comment: String,
}

/// Commit what the checkout holds and resolve the bases to publish against.
/// `None` when the run changed nothing.
pub(super) fn prepare_candidate<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    handoff: &BlockedHandoff<'_, H>,
    checkpoint_owner: String,
    conflicting_paths: Vec<String>,
) -> Result<Option<PreparedCandidate>, OrbitError> {
    let &BlockedHandoff {
        host,
        input,
        job_input,
        task,
        failure,
        workspace_path,
        ..
    } = handoff;
    let (head_sha, committed_files) =
        commit_failure_candidate(host, failure.run_id, workspace_path, task)?;
    let head = head_branch(&host.run_settings().execution.delivery, workspace_path)?;
    if head == "HEAD" {
        return Err(OrbitError::Execution(
            "pr_failure_handoff: recovery candidate is detached".to_string(),
        ));
    }

    let base = input_string_field(job_input, "base_branch").unwrap_or_else(|| "main".to_string());
    let prepared_base_sha = pipeline_checkpoint_string(input, "prepare_branch", "base_sha");
    // A failed sync can leave diagnostic output, which is not a successful
    // synchronization checkpoint and must never select the publication base.
    let synchronized_base_sha = (failure.failed_step_id != "sync_base")
        .then(|| pipeline_checkpoint_string(input, "sync_base", "base_sha"))
        .flatten();
    let target_base_sha = match synchronized_base_sha
        .clone()
        .or_else(|| prepared_base_sha.clone())
    {
        Some(base_sha) => base_sha,
        None => {
            refreshed_base_tip(
                &host.run_settings().execution.delivery,
                workspace_path,
                job_input,
                &base,
            )?
            .commit
        }
    };
    let original_base_sha = original_base_sha(
        &host.run_settings().execution.delivery,
        workspace_path,
        &head_sha,
        &target_base_sha,
    )?;

    if committed_files.is_empty() && head_sha == original_base_sha {
        return Ok(None);
    }
    Ok(Some(PreparedCandidate {
        checkpoint_owner,
        head,
        head_sha,
        committed_files,
        conflicting_paths,
        base,
        original_base_sha,
        target_base_sha,
        prepared_base_sha,
        synchronized_base_sha,
    }))
}

/// Push the candidate and open its `[BLOCKED]` pull request, then record
/// whichever publication resulted.
pub(super) fn publish_blocked_candidate<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    handoff: &BlockedHandoff<'_, H>,
    candidate: &PreparedCandidate,
) -> Result<Value, OrbitError> {
    let &BlockedHandoff {
        host,
        job_input,
        task,
        failure,
        workspace_path,
        ..
    } = handoff;
    ensure_executing_run_not_terminal(host, failure.run_id, "pr_failure_handoff")?;
    let pushed = push_batch_changes_inner(
        host,
        &json!({
            "run_id": failure.run_id,
            "branch": candidate.head,
            "workspace_path": workspace_path,
        }),
        workspace_path,
    )?;
    let title = input_string_field(job_input, "title")
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| format!("[BLOCKED] {}", task.title.trim()));
    let body = blocked_pr_body(
        &task.id,
        failure,
        &candidate.original_base_sha,
        &candidate.target_base_sha,
        &candidate.conflicting_paths,
        host.run_settings()
            .pr_config
            .conventions
            .withholds_task_text(&task.tags),
    );
    ensure_executing_run_not_terminal(host, failure.run_id, "pr_failure_handoff")?;
    match open_or_reuse_unchecked(
        host,
        UncheckedPrRequest {
            task,
            run_id: failure.run_id,
            workspace_path,
            head: &candidate.head,
            base: &candidate.base,
            title: &title,
            body: &body,
        },
    )? {
        UncheckedPrOutcome::Refused { missing_fields } => {
            record_refused_publication(handoff, candidate, &pushed, &missing_fields)
        }
        UncheckedPrOutcome::Reused { pr_number, pr_url } => record_blocked_publication(
            handoff,
            candidate,
            &pushed,
            &pr_number,
            pr_url.as_deref(),
            None,
        ),
        UncheckedPrOutcome::Created {
            pr_number,
            pr_url,
            draft,
            missing_fields,
        } => record_blocked_publication(
            handoff,
            candidate,
            &pushed,
            &pr_number,
            pr_url.as_deref(),
            Some((draft, missing_fields)),
        ),
    }
}

/// Block the task on its published candidate and return the handoff output
/// every publication outcome shares.
fn record_publication<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    handoff: &BlockedHandoff<'_, H>,
    candidate: &PreparedCandidate,
    pushed: &Value,
    record: PublicationRecord,
) -> Result<Value, OrbitError> {
    let &BlockedHandoff {
        host,
        worktree,
        task,
        failure,
        ..
    } = handoff;
    let run_id = failure.run_id;
    ensure_executing_run_not_terminal(host, run_id, "pr_failure_handoff")?;
    host.apply_task_automation_update(
        &task.id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            external_refs: record.external_refs,
            status_event: Some(candidate.status_event().to_string()),
            status_note: Some(record.note),
            status_decision: Some(TaskDecision::RunTransition {
                run_id: run_id.to_string(),
                failure: None,
            }),
            append_comments: vec![TaskComment {
                actor: None,
                at: Utc::now(),
                by: "system".to_string(),
                message: record.comment,
                operation_id: None,
            }],
            ..TaskAutomationUpdate::default()
        },
    )?;
    Ok(json!({
        "phase": "failure_handoff",
        "decision": record.decision.as_str(),
        "task_id": task.id,
        "handoff_run_id": run_id,
        "checkpoint_owner": candidate.checkpoint_owner,
        "preservation_commit_created": !candidate.committed_files.is_empty(),
        "failed_step_id": failure.failed_step_id,
        "branch": candidate.head,
        "head_sha": candidate.head_sha,
        // Resume authenticates against the immutable worktree base, even when
        // a recovered rebase moved the candidate's merge base forward.
        "original_base_sha": input_string_field(worktree, "base_sha")
            .unwrap_or_else(|| candidate.original_base_sha.clone()),
        "target_base_sha": candidate.target_base_sha,
        "prepared_base_sha": candidate.prepared_base_sha,
        "synchronized_base_sha": candidate.synchronized_base_sha,
        "conflicting_paths": candidate.conflicting_paths,
        "committed_files": candidate.committed_files,
        "push": pushed,
        "task_status": "blocked",
        "task_spec_digest": recorded_spec_digest(host, &task.id)?,
    }))
}

/// Block the task on its pushed branch when repository policy refused the
/// pull request.
fn record_refused_publication<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    handoff: &BlockedHandoff<'_, H>,
    candidate: &PreparedCandidate,
    pushed: &Value,
    missing_fields: &[String],
) -> Result<Value, OrbitError> {
    let PipelineFailure {
        run_id,
        failed_step_id,
        error_code,
        ..
    } = handoff.failure;
    let PreparedCandidate {
        head,
        head_sha,
        conflicting_paths,
        original_base_sha,
        target_base_sha,
        ..
    } = candidate;
    let paths = if conflicting_paths.is_empty() {
        "none reported".to_string()
    } else {
        conflicting_paths.join(", ")
    };
    let record = PublicationRecord {
        decision: FailureHandoffDecision::BlockedPrRefused,
        external_refs: Vec::new(),
        note: format!(
            "failure handoff refused PR (missing required fields: {}): run={run_id}, \
             failed_step={failed_step_id}, branch={head}, head_sha={head_sha}, \
             original_base={original_base_sha}, target_base={target_base_sha}, \
             conflicts={paths}",
            missing_fields.join(", "),
        ),
        comment: format!(
            "Delivery failed because {} and opening a blocked pull request was \
             refused (pr.missing_required_section = \"refuse\"): {}. \
             Candidate preserved on branch `{head}` at `{head_sha}` \
             (error_code `{error_code}`, failed_step `{failed_step_id}`); \
             inspect `orbit run show {run_id} --json` before retrying.",
            candidate.failure_cause(),
            section_gaps(&[], missing_fields),
        ),
    };
    let mut output = record_publication(handoff, candidate, pushed, record)?;
    output["error_code"] = json!(error_code);
    output["pr_created"] = json!(false);
    output["pr_refused_reason"] = json!("pr_required_section_missing");
    output["missing_required_fields"] = json!(missing_fields);
    output["candidate_preserved"] = json!(true);
    Ok(output)
}

/// Block the task on its open `[BLOCKED]` pull request. `creation` is the new
/// pull request's draft state and missing required fields, or `None` when an
/// existing one was reused.
fn record_blocked_publication<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    handoff: &BlockedHandoff<'_, H>,
    candidate: &PreparedCandidate,
    pushed: &Value,
    pr_number: &str,
    pr_url: Option<&str>,
    creation: Option<(bool, Vec<String>)>,
) -> Result<Value, OrbitError> {
    let &BlockedHandoff {
        host,
        task,
        failure,
        workspace_path,
        ..
    } = handoff;
    let run_id = failure.run_id;
    let record = PublicationRecord {
        decision: if candidate.conflict_blocked() {
            FailureHandoffDecision::BlockedConflictPr
        } else {
            FailureHandoffDecision::BlockedFailurePr
        },
        external_refs: vec![ExternalRef::github_pr_with_url(pr_number, pr_url)?],
        note: FailureHandoffHistoryNote::encode(
            &RecordedCandidateConflict {
                failed_step: Some(failure.failed_step_id.into()),
                conflicting_paths: candidate.conflicting_paths.clone(),
            },
            pr_number,
            run_id,
            &candidate.original_base_sha,
            &candidate.target_base_sha,
        ),
        comment: format!(
            "Delivery failed because {}; inspect `orbit run show {run_id} --json` \
             before retrying.",
            candidate.failure_cause(),
        ),
    };
    let mut output = record_publication(handoff, candidate, pushed, record)?;
    // A new `[BLOCKED]` PR now holds the task's newest candidate, so an
    // earlier attempt's pull request would only sit open beside it. A reused
    // one was published by this lineage, which closed the others then.
    let pr_created = creation.is_some();
    output["closed_stale_pull_requests"] = if pr_created {
        close_earlier_task_pull_requests(
            host,
            workspace_path,
            std::slice::from_ref(task),
            pr_number,
            pr_url,
            &candidate.head,
        )
    } else {
        json!([])
    };
    output["pr_number"] = json!(pr_number);
    output["pr_url"] = json!(pr_url);
    output["pr_created"] = json!(pr_created);
    if let Some((draft, missing_fields)) = creation {
        output["draft"] = json!(draft);
        if !host
            .run_settings()
            .pr_config
            .conventions
            .required_fields
            .is_empty()
        {
            output["missing_required_fields"] = json!(missing_fields);
        }
    }
    Ok(output)
}
