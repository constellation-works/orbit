use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{ExternalRef, Task, TaskComment, TaskDecision, TaskStatus};
use orbit_types::workflow::{
    FailureHandoffDecision, FailureHandoffHistoryNote, RecordedCandidateConflict,
};
use serde_json::{Value, json};
use std::path::Path;

use super::adoption_conflict::hold_unresolved_adoption_conflict;
use super::conflict::{blocked_pr_body, checkpoint_base_sha, pipeline_step};
use super::ownership::{
    ensure_failure_handoff_ownership, prepared_attempt_owns_rebase, preserve_completion_failure,
    preserve_landing_reviewer_repair, push_incomplete_landing_reviewer_commit,
    refuse_foreign_rebase, release_review_attempts,
};
use super::preserve::{
    hold_baseline_red_candidate, hold_child_timeout_candidate, hold_provider_failure_candidate,
    hold_upgrade_pending_candidate, preserve_agent_blocked_candidate,
    preserve_owner_signoff_candidate, preserve_validation_environment_candidate,
    recorded_spec_digest,
};
use super::review_gate::preserve_review_gate_candidate;
use super::{
    COMPLETION_STEPS, CONFLICT_BLOCKED_EVENT, FAILURE_HANDOFF_EVENT, PipelineFailure,
    REVIEW_GATE_STEPS,
};
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle, TaskAutomationUpdate};
use crate::executor::automation::input::{
    canonicalize_existing_dir, input_string_field, required_input_string,
};
use crate::executor::automation::vcs::candidate::commit_failure_candidate;
use crate::executor::automation::vcs::candidate::push_batch_changes_inner;
use crate::executor::automation::vcs::candidate::{
    abort_owned_handoff_rebase, original_base_sha, refreshed_base_tip, unmerged_paths,
};
use crate::executor::automation::vcs::commit::handoff::{
    comment_already_recorded, ensure_executing_run_not_terminal, review_repair_comment_key,
};
use crate::executor::automation::vcs::delivery::interrupted_review::review_in_flight;
use crate::executor::automation::vcs::delivery::{
    UncheckedPrOutcome, UncheckedPrRequest, close_earlier_task_pull_requests,
    open_or_reuse_unchecked, section_gaps,
};
use crate::executor::automation::vcs::worktree::{head_branch, rebase_in_progress};

/// How the handoff left a rebase it found in the checkout.
enum RebaseSettlement {
    /// No rebase remains. The paths are the conflicts to report, if any.
    Settled { conflicting_paths: Vec<String> },
    /// This run did not start the rebase, so it was left intact and the
    /// handoff ends with this output.
    ForeignRefused(Value),
}

/// What the blocked-PR phases share once every hold has been ruled out.
struct BlockedHandoff<'a, H: ?Sized> {
    host: &'a H,
    input: &'a Value,
    job_input: &'a Value,
    /// The pipeline's `worktree` checkpoint.
    worktree: &'a Value,
    task: &'a Task,
    failure: PipelineFailure<'a>,
    workspace_path: &'a Path,
}

/// The committed failure candidate and the bases it is published against.
struct PreparedCandidate {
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
}

/// Block on a merged pull request whose review repair was preserved.
///
/// The push step may already have recorded the handoff. This does
/// not add another, and it does not invent a blocker kind: `decision` is the
/// existing free-form failure-handoff field.
fn review_repair_after_merge_handoff<H: RunLifecycle + ?Sized>(
    host: &H,
    task: &orbit_types::task::Task,
    failed_step_id: &str,
    error_message: &str,
    run_id: &str,
) -> Result<Option<Value>, OrbitError> {
    let Some(start) = error_message.find(orbit_types::workflow::REVIEW_REPAIR_AFTER_MERGE_MARKER)
    else {
        return Ok(None);
    };
    let recipe = &error_message[start..];
    // Keyed by the merged pull request, falling back to the marker prefix
    // when the recipe carries no number.
    let (operation_id, legacy_prefix) = review_repair_comment_key(recipe).unwrap_or_else(|| {
        (
            "review-repair-after-merge:".to_string(),
            orbit_types::workflow::REVIEW_REPAIR_AFTER_MERGE_MARKER.to_string(),
        )
    });
    let already = comment_already_recorded(
        &host.get_task_comments(&task.id)?,
        &operation_id,
        &legacy_prefix,
    );
    let blocked = task.status == TaskStatus::Blocked;
    if !already || !blocked {
        let mut append_comments = Vec::new();
        if !already {
            append_comments.push(TaskComment {
                actor: None,
                at: Utc::now(),
                by: "system".to_string(),
                message: format!(
                    "Review repair handoff failed because the pull request already merged; inspect \
                     `orbit run show {run_id} --json` to recover the repair."
                ),
                operation_id: Some(operation_id),
            });
        }
        ensure_executing_run_not_terminal(host, run_id, "pr_failure_handoff")?;
        host.apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                status: (!blocked).then_some(TaskStatus::Blocked),
                status_event: (!blocked).then(|| "review_repair_after_merge".to_string()),
                status_note: (!blocked).then(|| {
                    "before-landing review repair preserved after the pull request merged"
                        .to_string()
                }),
                append_comments,
                ..TaskAutomationUpdate::default()
            },
        )?;
    }
    Ok(Some(json!({
        "phase": "failure_handoff",
        "decision": FailureHandoffDecision::ReviewRepairAfterMerge.as_str(),
        "failed_step_id": failed_step_id,
        "task_status": "blocked",
        "candidate_preserved": true,
    })))
}

/// Terminal hook for `task_pr_pipeline`.
///
/// The original job error remains authoritative. Failures before publication
/// make the candidate recoverable and block the task for reconciliation.
/// Completion failures after publication preserve that exact PR and keep the
/// task in review so an operator can fix the named merge gate and safely retry.
pub(in crate::executor::automation) fn pr_failure_handoff<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    let failed_step_id = required_input_string(input, "failed_step_id")?;
    let error_code = required_input_string(input, "error_code")?;
    let error_message = required_input_string(input, "error_message")?;
    let run_id = required_input_string(input, "run_id")?;
    let failure = PipelineFailure {
        run_id,
        failed_step_id,
        error_code,
        error_message,
    };
    ensure_executing_run_not_terminal(host, run_id, "pr_failure_handoff")?;
    // Before anything that may refuse the handoff — a bundle, a missing
    // task — so every attempt this run admitted is closed.
    release_review_attempts(host, input, run_id);
    // [ORB-17710] `worktree` is the pipeline's first step. When it failed
    // before writing its checkpoint, the run created no checkout and so has no
    // candidate to preserve. `no_candidate` is the outcome consumers already
    // read as "published nothing"; any other decision would count as
    // publication evidence. Only this step with no checkpoint qualifies: a
    // missing checkpoint after a later step is still refused below.
    if failed_step_id == "worktree" && pipeline_step(input, "worktree").is_err() {
        return Ok(json!({
            "phase": "failure_handoff",
            "decision": FailureHandoffDecision::NoCandidate.as_str(),
            "failed_step_id": failed_step_id,
        }));
    }
    let job_input = input
        .get("job_input")
        .ok_or_else(|| OrbitError::InvalidInput("missing required input.job_input".to_string()))?;
    let task_ids = job_input
        .get("task_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            OrbitError::InvalidInput(
                "pr_failure_handoff: job_input.task_ids must be an array".to_string(),
            )
        })?;
    let [task_id] = task_ids.as_slice() else {
        return Err(OrbitError::InvalidInput(format!(
            "pr_failure_handoff expected exactly one task id, got {}",
            task_ids.len()
        )));
    };
    let task_id = task_id.as_str().ok_or_else(|| {
        OrbitError::InvalidInput(
            "pr_failure_handoff: task id must be a non-empty string".to_string(),
        )
    })?;
    let task = host.get_task(task_id)?;
    ensure_failure_handoff_ownership(host, input, &task, run_id)?;

    // A before-landing repair whose pull request merged at the leased head is
    // already preserved. Leave the task blocked with the recipe in the failed step,
    // instead of the completion path that keeps a task in review.
    if let Some(outcome) =
        review_repair_after_merge_handoff(host, &task, failed_step_id, error_message, run_id)?
    {
        return Ok(outcome);
    }

    // [ORB-14258] Completion failures normally preserve their published PR,
    // but a required check that the base shares is not a candidate failure.
    // Handle it before that preservation path so the task is held with the
    // typed base condition instead of left in review indefinitely.
    if orbit_types::workflow::is_baseline_red_failure(Some(error_code), Some(error_message))
        && let Some(hold) = orbit_types::workflow::BaselineRedHold::from_text(error_message)
    {
        let worktree = pipeline_step(input, "worktree")?;
        let workspace_path = canonicalize_existing_dir(
            required_input_string(worktree, "workspace_path")?,
            "pipeline.worktree.workspace_path",
        )?;
        return hold_baseline_red_candidate(
            host,
            &task,
            run_id,
            failed_step_id,
            error_message,
            &hold,
            &workspace_path,
        );
    }

    // An agent an Orbit upgrade refused did not judge the published PR
    // either; it is held below like any other candidate, not left in review.
    let upgrade_pending =
        orbit_types::workflow::is_upgrade_pending(Some(error_code), Some(error_message));
    if COMPLETION_STEPS.contains(&failed_step_id)
        && !upgrade_pending
        && let Some(pr_number) = task.github_pr_number().map(ToOwned::to_owned)
    {
        return hand_off_completion_failure(host, input, &task, failure, &pr_number);
    }

    let worktree = pipeline_step(input, "worktree")?;
    let checkpoint_owner = input_string_field(worktree, "job_run_id")
        .or_else(|| input_string_field(worktree, "batch_id"))
        .ok_or_else(|| {
            OrbitError::Execution(format!(
                "pr_failure_handoff: run '{run_id}' has no worktree ownership checkpoint"
            ))
        })?;
    let workspace_path = canonicalize_existing_dir(
        required_input_string(worktree, "workspace_path")?,
        "pipeline.worktree.workspace_path",
    )?;

    // [ORB-14269] The implementer, or step recovery [ORB-14268], declared a
    // blocker. The worktree may be dirty. Leave it: do not abort a rebase, commit, push,
    // or open a `[BLOCKED]` PR. Checked before those mutations.
    if orbit_types::workflow::is_task_blocked_by_agent(Some(error_code), Some(error_message)) {
        return preserve_agent_blocked_candidate(
            host,
            &task,
            run_id,
            failed_step_id,
            error_message,
            &workspace_path,
        );
    }

    // A candidate adopted with a merge conflict reaches here with its markers
    // as ordinary uncommitted bytes when no worker resolved them. Committing
    // them would push the conflict to the adopted branch and advance the open
    // pull request, and every hold below commits what the checkout holds.
    if let Some(held) = hold_unresolved_adoption_conflict(
        host,
        input,
        &task,
        run_id,
        failed_step_id,
        &workspace_path,
    )? {
        return Ok(held);
    }

    // [ORB-23956] The implementer stopped because owner approval is not
    // recorded yet. That is a wait, not a candidate failure: do not abort a
    // rebase, push a branch, or open a PR. [ORB-23966] The handoff commits
    // and carries the candidate instead of stranding it in the worktree,
    // and records it for the task's next run. Run finalization holds the
    // run and blocks the task with the declared message, so this handoff
    // does not write task status.
    if orbit_types::workflow::is_owner_signoff_required(Some(error_code), Some(error_message)) {
        return preserve_owner_signoff_candidate(
            host,
            &task,
            run_id,
            failed_step_id,
            error_message,
            &workspace_path,
        );
    }

    let reported_conflicts = conflicting_paths_from_failure_input(input)?;
    let conflicting_paths = match settle_handoff_rebase(
        host,
        input,
        &task,
        failure,
        &workspace_path,
        reported_conflicts,
    )? {
        RebaseSettlement::Settled { conflicting_paths } => conflicting_paths,
        RebaseSettlement::ForeignRefused(refused) => return Ok(refused),
    };

    // [ORB-13987] Required validation lacked a tool. Nothing about the
    // candidate is known, so it is neither published as a `[BLOCKED]` PR nor
    // repaired: it stays exactly as validated for `orbit job resume`. Checked
    // before the review-gate branch because `rework_validate` fails inside
    // that loop.
    if orbit_types::workflow::is_validation_environment_failure(
        Some(error_code),
        Some(error_message),
    ) {
        return preserve_validation_environment_candidate(
            host,
            &task,
            run_id,
            failed_step_id,
            error_message,
            &workspace_path,
        );
    }

    // An Orbit upgrade refused the agent's own `orbit` commands mid-step:
    // the host is mid-upgrade, and the candidate was not judged. Commit what
    // the agent left, carry it to its durable ref and open no PR; run
    // finalization returns the task to the backlog, and its next run resumes
    // the candidate after the upgrade. Checked before the review-gate branch,
    // because a reviewer is refused the same way.
    if upgrade_pending {
        return hold_upgrade_pending_candidate(
            host,
            &task,
            run_id,
            failed_step_id,
            error_message,
            &workspace_path,
        );
    }

    // [ORB-15643] The parent's wait on this run expired and it cancelled the
    // run: nothing judged the candidate. Keep it like an upgrade refusal;
    // the cancellation requeues the task naming the timeout. Checked before
    // the review-gate branch, because a review can be what was stopped.
    if error_code == orbit_types::workflow::CHILD_TIMEOUT_ERROR_CODE {
        let review_stopped = input.get("pipeline").and_then(review_in_flight).is_some();
        return hold_child_timeout_candidate(
            host,
            &task,
            run_id,
            failed_step_id,
            error_message,
            review_stopped,
            &workspace_path,
        );
    }

    // [ORB-14266] The provider failed the run, not the candidate: capacity,
    // an unusable provider, or a content-policy refusal. Commit what the
    // agent left so the next run resumes it, open no `[BLOCKED]` PR, and
    // leave the task's status to run finalization, which holds it in the
    // backlog with the failing provider's crews excluded. Checked before the
    // review-gate branch because the reviewer's provider can fail too.
    if orbit_types::workflow::is_provider_failure(Some(error_code), Some(error_message)) {
        return hold_provider_failure_candidate(
            host,
            &task,
            run_id,
            failed_step_id,
            error_message,
            &workspace_path,
        );
    }

    // [ORB-11333] A review-gate failure keeps the implementation and any
    // partial reviewer repairs attributed to their authors, pushes the
    // candidate so the evidence survives, and opens no PR: publication is
    // exactly what the gate withheld.
    if REVIEW_GATE_STEPS.contains(&failed_step_id) {
        return preserve_review_gate_candidate(host, input, &task, failure, &workspace_path);
    }

    let handoff = BlockedHandoff {
        host,
        input,
        job_input,
        worktree,
        task: &task,
        failure,
        workspace_path: &workspace_path,
    };
    let Some(candidate) = prepare_candidate(&handoff, checkpoint_owner, conflicting_paths)? else {
        return Ok(json!({
            "phase": "failure_handoff",
            "decision": FailureHandoffDecision::NoCandidate.as_str(),
            "failed_step_id": failed_step_id,
            "workspace_path": workspace_path,
        }));
    };
    publish_blocked_candidate(&handoff, &candidate)
}

/// Keep a published pull request open after a completion step failed on it.
fn hand_off_completion_failure<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    task: &Task,
    failure: PipelineFailure<'_>,
    pr_number: &str,
) -> Result<Value, OrbitError> {
    let PipelineFailure {
        run_id,
        failed_step_id,
        error_message,
        ..
    } = failure;
    // [ORB-15329] An incomplete before-landing review's reviewer commit
    // is pushed to the PR before the PR is left unmerged. Non-accept
    // landing review failures preserve fixes on a durable candidate ref
    // (never the PR head branch) or save uncommitted diffs as artifacts.
    // A push the PR branch refused (`push_failed`, such as a lost lease)
    // leaves the commit only in this worktree, so it takes the same
    // preservation fallback and the PR branch stays untouched.
    let reviewer_push =
        push_incomplete_landing_reviewer_commit(host, input, failed_step_id, error_message);
    let push_refused = reviewer_push
        .as_ref()
        .and_then(|push| push.get("decision"))
        .and_then(Value::as_str)
        == Some("push_failed");
    let (reviewer_preservation, preservation_artifact) = if reviewer_push.is_none() || push_refused
    {
        preserve_landing_reviewer_repair(host, task, run_id, input, failed_step_id, error_message)
            .map(|(value, artifact)| (Some(value), artifact))
            .unwrap_or((None, None))
    } else {
        (None, None)
    };
    preserve_completion_failure(
        host,
        task,
        failure,
        pr_number,
        reviewer_push.as_ref(),
        reviewer_preservation.as_ref(),
        preservation_artifact,
    )
}

/// Paths on the failure-activity input.
///
/// Absent for every failure that is not a recoverable VCS conflict. A
/// present value must already be a string array, including a path that
/// contains `", "`.
fn conflicting_paths_from_failure_input(input: &Value) -> Result<Vec<String>, OrbitError> {
    let Some(value) = input.get("conflicting_paths") else {
        return Ok(Vec::new());
    };
    serde_json::from_value(value.clone()).map_err(|_| {
        OrbitError::InvalidInput(
            "pr_failure_handoff: conflicting_paths must be an array of strings".to_string(),
        )
    })
}

/// Abort the rebase this run started and report the conflicts it left.
fn settle_handoff_rebase<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    task: &Task,
    failure: PipelineFailure<'_>,
    workspace_path: &Path,
    reported_conflicts: Vec<String>,
) -> Result<RebaseSettlement, OrbitError> {
    let process_env = host.run_settings().execution.delivery.clone();
    let unmerged = unmerged_paths(&process_env, workspace_path)?;
    // [ORB-13455] Task and run ownership do not prove this run started the
    // Git rebase. Only the rebase `sync_base` started from the prepared
    // checkpoint may be aborted; any other rebase is left exactly as found.
    let rebase_aborted = if rebase_in_progress(&process_env, workspace_path)? {
        if !prepared_attempt_owns_rebase(&process_env, input, workspace_path)? {
            return refuse_foreign_rebase(
                host,
                task,
                failure.run_id,
                failure.failed_step_id,
                failure.error_code,
                failure.error_message,
                workspace_path,
            )
            .map(RebaseSettlement::ForeignRefused);
        }
        abort_owned_handoff_rebase(host, input, &process_env, workspace_path)?
    } else {
        false
    };
    if !unmerged.is_empty() && !rebase_aborted {
        return Err(OrbitError::Execution(
            "pr_failure_handoff: conflicts exist but the in-progress rebase could not be aborted"
                .to_string(),
        ));
    }
    // The index is empty once the stop was resolved or never left unmerged
    // entries. The typed activity input is that stop; splitting the rendered
    // message would break a path that contains ", ".
    let conflicting_paths = if unmerged.is_empty() && rebase_aborted {
        reported_conflicts
    } else {
        unmerged
    };
    Ok(RebaseSettlement::Settled { conflicting_paths })
}

/// Commit what the checkout holds and resolve the bases to publish against.
/// `None` when the run changed nothing.
fn prepare_candidate<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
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
    let prepared_base_sha = checkpoint_base_sha(input, "prepare_branch");
    // A failed sync can leave diagnostic output, which is not a successful
    // synchronization checkpoint and must never select the publication base.
    let synchronized_base_sha = (failure.failed_step_id != "sync_base")
        .then(|| checkpoint_base_sha(input, "sync_base"))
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
fn publish_blocked_candidate<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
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

/// Block the task on its pushed branch when repository policy refused the
/// pull request.
fn record_refused_publication<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    handoff: &BlockedHandoff<'_, H>,
    candidate: &PreparedCandidate,
    pushed: &Value,
    missing_fields: &[String],
) -> Result<Value, OrbitError> {
    let &BlockedHandoff {
        host,
        worktree,
        task,
        failure,
        ..
    } = handoff;
    let PipelineFailure {
        run_id,
        failed_step_id,
        error_code,
        ..
    } = failure;
    let PreparedCandidate {
        checkpoint_owner,
        head,
        head_sha,
        committed_files,
        conflicting_paths,
        original_base_sha,
        target_base_sha,
        prepared_base_sha,
        synchronized_base_sha,
        ..
    } = candidate;
    let paths = if conflicting_paths.is_empty() {
        "none reported".to_string()
    } else {
        conflicting_paths.join(", ")
    };
    let note = format!(
        "failure handoff refused PR (missing required fields: {}): run={run_id}, \
         failed_step={failed_step_id}, branch={head}, head_sha={head_sha}, \
         original_base={original_base_sha}, target_base={target_base_sha}, \
         conflicts={paths}",
        missing_fields.join(", "),
    );
    let gap_summary = section_gaps(&[], missing_fields);
    ensure_executing_run_not_terminal(host, run_id, "pr_failure_handoff")?;
    host.apply_task_automation_update(
        &task.id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            status_event: Some(candidate.status_event().to_string()),
            status_note: Some(note),
            status_decision: Some(TaskDecision::RunTransition {
                run_id: run_id.to_string(),
                failure: None,
            }),
            append_comments: vec![TaskComment {
                actor: None,
                at: Utc::now(),
                by: "system".to_string(),
                message: format!(
                    "Delivery failed because {} and opening a blocked pull request was \
                     refused (pr.missing_required_section = \"refuse\"): {gap_summary}. \
                     Candidate preserved on branch `{head}` at `{head_sha}` \
                     (error_code `{error_code}`, failed_step `{failed_step_id}`); \
                     inspect `orbit run show {run_id} --json` before retrying.",
                    if candidate.conflict_blocked() {
                        "of a merge conflict"
                    } else {
                        "a delivery step failed"
                    }
                ),
                operation_id: None,
            }],
            ..TaskAutomationUpdate::default()
        },
    )?;
    Ok(json!({
        "phase": "failure_handoff",
        "decision": FailureHandoffDecision::BlockedPrRefused.as_str(),
        "task_id": task.id,
        "handoff_run_id": run_id,
        "checkpoint_owner": checkpoint_owner,
        "preservation_commit_created": !committed_files.is_empty(),
        "failed_step_id": failed_step_id,
        "error_code": error_code,
        "branch": head,
        "head_sha": head_sha,
        "original_base_sha":
            input_string_field(worktree, "base_sha").unwrap_or_else(|| original_base_sha.clone()),
        "target_base_sha": target_base_sha,
        "prepared_base_sha": prepared_base_sha,
        "synchronized_base_sha": synchronized_base_sha,
        "conflicting_paths": conflicting_paths,
        "committed_files": committed_files,
        "push": pushed,
        "pr_created": false,
        "pr_refused_reason": "pr_required_section_missing",
        "missing_required_fields": missing_fields,
        "candidate_preserved": true,
        "task_status": "blocked",
        "task_spec_digest": recorded_spec_digest(host, &task.id)?,
    }))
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
        worktree,
        task,
        failure,
        workspace_path,
        ..
    } = handoff;
    let PipelineFailure {
        run_id,
        failed_step_id,
        ..
    } = failure;
    let PreparedCandidate {
        checkpoint_owner,
        head,
        head_sha,
        committed_files,
        conflicting_paths,
        original_base_sha,
        target_base_sha,
        prepared_base_sha,
        synchronized_base_sha,
        ..
    } = candidate;
    let conflict = RecordedCandidateConflict {
        failed_step: Some(failed_step_id.into()),
        conflicting_paths: conflicting_paths.clone(),
    };
    let note = FailureHandoffHistoryNote::encode(
        &conflict,
        pr_number,
        run_id,
        original_base_sha,
        target_base_sha,
    );
    ensure_executing_run_not_terminal(host, run_id, "pr_failure_handoff")?;
    host.apply_task_automation_update(
        &task.id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            external_refs: vec![ExternalRef::github_pr_with_url(pr_number, pr_url)?],
            status_event: Some(candidate.status_event().to_string()),
            status_note: Some(note),
            status_decision: Some(TaskDecision::RunTransition {
                run_id: run_id.to_string(),
                failure: None,
            }),
            append_comments: vec![TaskComment {
                actor: None,
                at: Utc::now(),
                by: "system".to_string(),
                message: format!(
                    "Delivery failed because {}; inspect `orbit run show {run_id} --json` \
                     before retrying.",
                    if candidate.conflict_blocked() {
                        "of a merge conflict"
                    } else {
                        "a delivery step failed"
                    }
                ),
                operation_id: None,
            }],
            ..TaskAutomationUpdate::default()
        },
    )?;
    // A new `[BLOCKED]` PR now holds the task's newest candidate, so an
    // earlier attempt's pull request would only sit open beside it. A reused
    // one was published by this lineage, which closed the others then.
    let pr_created = creation.is_some();
    let closed_stale = if pr_created {
        close_earlier_task_pull_requests(
            host,
            workspace_path,
            std::slice::from_ref(task),
            pr_number,
            pr_url,
            head,
        )
    } else {
        json!([])
    };

    let decision = if candidate.conflict_blocked() {
        FailureHandoffDecision::BlockedConflictPr
    } else {
        FailureHandoffDecision::BlockedFailurePr
    };
    let mut output = json!({
        "phase": "failure_handoff",
        "decision": decision.as_str(),
        "task_id": task.id,
        "handoff_run_id": run_id,
        "checkpoint_owner": checkpoint_owner,
        "preservation_commit_created": !committed_files.is_empty(),
        "failed_step_id": failed_step_id,
        "branch": head,
        "head_sha": head_sha,
        // Resume authenticates against the immutable worktree base, even when
        // a recovered rebase moved the candidate's merge base forward.
        "original_base_sha":
            input_string_field(worktree, "base_sha").unwrap_or_else(|| original_base_sha.clone()),
        "target_base_sha": target_base_sha,
        "prepared_base_sha": prepared_base_sha,
        "synchronized_base_sha": synchronized_base_sha,
        "conflicting_paths": conflicting_paths,
        "committed_files": committed_files,
        "push": pushed,
        "pr_number": pr_number,
        "pr_url": pr_url,
        "pr_created": pr_created,
        "closed_stale_pull_requests": closed_stale,
        "task_status": "blocked",
        "task_spec_digest": recorded_spec_digest(host, &task.id)?,
    });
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
