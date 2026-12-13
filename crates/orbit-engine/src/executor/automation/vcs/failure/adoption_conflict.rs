//! Unresolved candidate-adoption conflicts left in a failed run's worktree.
//!
//! `candidate_resume` squash-merges an adopted candidate onto a clean base and
//! deliberately leaves any conflict as ordinary uncommitted bytes, markers
//! included, for a repair worker to resolve. Git's unmerged index is gone by
//! then, so a terminal failure that arrives before any worker touched the
//! checkout would otherwise commit those bytes, push them to the adopted
//! branch and advance the open pull request. This module recognizes that state
//! from the recorded adoption and the bytes themselves, and keeps it out of
//! publication.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{TaskComment, TaskDecision, TaskStatus};
use orbit_types::workflow::FailureHandoffDecision;
use serde_json::{Value, json};
use std::path::{Component, Path};

use super::FAILURE_HANDOFF_EVENT;
use super::preserve::{candidate_head, recorded_spec_digest};
use crate::context::RuntimeHostRunSettings;
use crate::context::{RunLifecycle, TaskAutomationUpdate, VcsEnvironment};
use crate::executor::automation::vcs::commit::persist_uncommitted_diff_artifact;
use crate::executor::automation::vcs::git::{git_command_success, git_output_bytes};
use crate::executor::automation::vcs::handoff::rebase_in_progress;

/// Narrowest conflict marker run Git writes.
const MIN_MARKER_WIDTH: usize = 7;

/// The pipeline step that adopted the earlier candidate.
const ADOPTION_STEP: &str = "resume_candidate";

/// The paths `candidate_resume` handed its repair worker as a conflict, from
/// the adoption checkpoint in `input.pipeline`.
fn adopted_conflict_paths(input: &Value) -> Vec<String> {
    let Some(repair) = input
        .get("pipeline")
        .and_then(|pipeline| pipeline.get(ADOPTION_STEP))
        .and_then(|adopted| adopted.get("repair"))
        .filter(|repair| repair.get("trigger").and_then(Value::as_str) == Some("conflict"))
    else {
        return Vec::new();
    };
    repair
        .get("conflicting_paths")
        .and_then(Value::as_array)
        .map(|paths| {
            paths
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Width of a line made only of `marker`, optionally followed by a space and a
/// label (`allow_label`).
fn marker_run(line: &[u8], marker: u8, allow_label: bool) -> Option<usize> {
    let width = line.iter().take_while(|&&byte| byte == marker).count();
    let rest = &line[width..];
    let labelled = allow_label && rest.first() == Some(&b' ');
    (width >= MIN_MARKER_WIDTH && (rest.is_empty() || labelled)).then_some(width)
}

/// How many complete `<<<<<<<` / `=======` / `>>>>>>>` blocks `bytes` holds.
fn conflict_blocks(bytes: &[u8]) -> usize {
    let mut blocks = 0;
    // Width of the open block and whether its separator has been seen.
    let mut open: Option<(usize, bool)> = None;
    for raw in bytes.split(|byte| *byte == b'\n') {
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        if let Some(width) = marker_run(line, b'<', true) {
            open = Some((width, false));
        } else if let Some(width) = marker_run(line, b'=', false) {
            if let Some((open_width, separated)) = open.as_mut()
                && *open_width == width
            {
                *separated = true;
            }
        } else if let Some(width) = marker_run(line, b'>', true)
            && open == Some((width, true))
        {
            blocks += 1;
            open = None;
        }
    }
    blocks
}

/// The bytes of regular file `path` in the worktree, or `None` for a missing
/// path, a symlink, a directory or a path that leaves the worktree.
fn worktree_bytes(workspace_path: &Path, path: &str) -> Result<Option<Vec<u8>>, OrbitError> {
    if !Path::new(path)
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return Ok(None);
    }
    let full = workspace_path.join(path);
    match std::fs::symlink_metadata(&full) {
        Ok(metadata) if metadata.file_type().is_file() => std::fs::read(&full)
            .map(Some)
            .map_err(|error| OrbitError::Io(format!("read '{}': {error}", full.display()))),
        Ok(_) => Ok(None),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(OrbitError::Io(format!(
            "read '{}': {error}",
            full.display()
        ))),
    }
}

/// Whether `path` in `workspace_path` is a regular file holding more conflict
/// marker blocks than its committed `HEAD` version.
fn path_has_unresolved_conflict(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    path: &str,
) -> Result<bool, OrbitError> {
    let Some(bytes) = worktree_bytes(workspace_path, path)? else {
        return Ok(false);
    };
    let current = conflict_blocks(&bytes);
    if current == 0 {
        return Ok(false);
    }
    let spec = format!("HEAD:{path}");
    let committed = if git_command_success(process_env, workspace_path, &["cat-file", "-e", &spec])?
    {
        conflict_blocks(&git_output_bytes(
            process_env,
            workspace_path,
            &["cat-file", "blob", &spec],
        )?)
    } else {
        0
    };
    Ok(current > committed)
}

/// Whether every path in `paths` still exists as a regular file in
/// `workspace_path` with more complete conflict marker blocks than its
/// committed `HEAD` version, and no rebase is in progress.
pub fn paths_have_unresolved_adoption_conflicts(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    paths: &[&str],
) -> Result<bool, OrbitError> {
    if paths.is_empty() || rebase_in_progress(process_env, workspace_path)? {
        return Ok(false);
    }
    for path in paths {
        if !path_has_unresolved_conflict(process_env, workspace_path, path)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The checked-out paths from the adoption's conflict that still carry more
/// conflict blocks than their committed version.
///
/// A path counts only while its worktree bytes hold a block the committed
/// `HEAD` version does not. Marker text that is already committed, whether
/// ordinary source from the base or bytes a worker committed after review, is
/// not an adoption conflict, so a genuinely resolved repair is untouched. A
/// rebase in progress is another handoff's evidence and is left to it.
fn unresolved_adoption_conflicts(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace_path: &Path,
) -> Result<Vec<String>, OrbitError> {
    let adopted = adopted_conflict_paths(input);
    if adopted.is_empty() || rebase_in_progress(process_env, workspace_path)? {
        return Ok(Vec::new());
    }
    let mut unresolved = Vec::new();
    for path in adopted {
        if path_has_unresolved_conflict(process_env, workspace_path, &path)? {
            unresolved.push(path);
        }
    }
    Ok(unresolved)
}

/// Keep a worktree whose adoption conflict nobody resolved.
///
/// Nothing is committed, pushed or opened, so the task's pull request stays on
/// its previously published head and its `github-pr` reference is untouched.
/// The checkout stays exactly as found, and a redacted patch of it is saved as
/// a task artifact. The task blocks naming the unresolved paths; a later
/// authorized repair recovers the work from that checkout or patch under the
/// task's ordinary lease and review checks.
fn preserve_adoption_conflict<H: RunLifecycle + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    process_env: &dyn VcsEnvironment,
    task: &orbit_types::task::Task,
    run_id: &str,
    failed_step_id: &str,
    paths: &[String],
    workspace_path: &Path,
) -> Result<Value, OrbitError> {
    let (branch, head_sha) = candidate_head(process_env, workspace_path)?;
    let artifact_path = format!("adoption-conflict-{run_id}.patch");
    let retained = persist_uncommitted_diff_artifact(
        host,
        &task.id,
        workspace_path,
        &artifact_path,
    )
    .unwrap_or_else(|error| {
        tracing::warn!(run_id, task_id = %task.id, %error, "adoption conflict patch not saved");
        None
    });
    let pull_request = task.github_pr_number().map(ToOwned::to_owned);
    let published = pull_request.as_ref().map_or_else(
        || "no pull request is open".to_string(),
        |number| format!("pull request #{number} stays on its previously published head"),
    );
    let listed = paths.join(", ");
    // `conflicts=` ends the note: attribution readers split it on `, `.
    let note = format!(
        "an adoption conflict was left unresolved and nothing was published; {published}: \
         run={run_id}, failed_step={failed_step_id}, candidate={head_sha}, branch={branch}, \
         conflicts={listed}"
    );
    let comment = format!(
        "Delivery stopped with the adopted candidate's merge conflict unresolved in {}; the \
         conflict markers are kept in run `{run_id}`'s worktree and nothing was committed or \
         pushed, so {published}. Recover that checkout{} with an authorized repair \
         (`orbit run show {run_id} --json`).",
        paths
            .iter()
            .map(|path| format!("`{path}`"))
            .collect::<Vec<_>>()
            .join(", "),
        retained
            .as_ref()
            .map_or_else(String::new, |place| format!(" or its patch ({place})")),
    );
    host.apply_task_automation_update(
        &task.id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            status_event: Some(FAILURE_HANDOFF_EVENT.to_string()),
            status_note: Some(note),
            status_decision: Some(TaskDecision::RunTransition {
                run_id: run_id.to_string(),
            }),
            append_comments: vec![TaskComment {
                actor: None,
                at: Utc::now(),
                by: "system".to_string(),
                message: comment,
                operation_id: None,
            }],
            ..TaskAutomationUpdate::default()
        },
    )?;
    Ok(json!({
        "phase": "failure_handoff",
        "decision": FailureHandoffDecision::BlockedAdoptionConflict.as_str(),
        "task_id": task.id,
        "handoff_run_id": run_id,
        "failed_step_id": failed_step_id,
        "branch": branch,
        "head_sha": head_sha,
        "conflicting_paths": paths,
        "worktree": workspace_path,
        "retained_patch": retained,
        "pull_request": pull_request,
        "candidate_preserved": true,
        "published": false,
        "pr_created": false,
        "task_status": "blocked",
        "task_spec_digest": recorded_spec_digest(host, &task.id)?,
    }))
}

/// Keep the worktree out of publication when the adoption's conflict is still
/// in it: the handoff output, or `None` when nothing is unresolved.
pub(super) fn hold_unresolved_adoption_conflict<
    H: RunLifecycle + RuntimeHostRunSettings + ?Sized,
>(
    host: &H,
    input: &Value,
    task: &orbit_types::task::Task,
    run_id: &str,
    failed_step_id: &str,
    workspace_path: &Path,
) -> Result<Option<Value>, OrbitError> {
    let process_env = host.run_settings().execution.delivery.clone();
    let unresolved = unresolved_adoption_conflicts(&process_env, input, workspace_path)?;
    if unresolved.is_empty() {
        return Ok(None);
    }
    preserve_adoption_conflict(
        host,
        &process_env,
        task,
        run_id,
        failed_step_id,
        &unresolved,
        workspace_path,
    )
    .map(Some)
}
