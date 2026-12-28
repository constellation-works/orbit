//! What a step recovery's repair commits add to the delivery record.
//!
//! The implementer writes the execution summary before any recovery runs, so
//! a repair that edits files leaves that text describing an older candidate.
//! Orbit states the repair itself, from the repair commits in Git: a
//! paragraph in the squash message and one entry per commit at the end of the
//! task's execution summary. The implementer's own text is never edited.

use orbit_common::OrbitError;
use orbit_types::workflow::{TrailerKey, collect_trailers};
use std::path::Path;

use super::convention::{meaningful_execution_summary, single_line};
use crate::context::{RunLifecycle, RuntimeHostRunSettings, TaskAutomationUpdate, VcsEnvironment};
use crate::executor::automation::vcs::git::{git_output_paths, git_output_raw};

/// Task history event recorded when Orbit appends repair entries.
const REPAIR_RECORDED_EVENT: &str = "execution_summary_repair_recorded";

/// Cap on the files one repair names in a squash message; the rest are a
/// count. The execution summary names them all.
const MAX_MESSAGE_FILES: usize = 25;

/// One recovery repair commit that changed files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct RepairCommit {
    pub(super) sha: String,
    /// The strict ISO author date, which a later rebase keeps.
    pub(super) at: String,
    pub(super) run_id: String,
    pub(super) step_id: String,
    pub(super) task_ids: Vec<String>,
    pub(super) paths: Vec<String>,
}

impl RepairCommit {
    /// The entry's opening words. They hold no commit id, so they identify
    /// the repair after a rebase has rewritten its commit.
    fn identity(&self) -> String {
        format!(
            "Run `{}` repaired the failed step `{}` at {}",
            self.run_id, self.step_id, self.at
        )
    }

    fn summary_entry(&self) -> String {
        let date = self.at.split('T').next().unwrap_or_default();
        let files = self
            .paths
            .iter()
            .map(|path| format!("- `{}`", single_line(path)))
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "## Repair {date}\n\n{}, in commit `{}`. It changed the files below; earlier \
             claims about them may no longer hold.\n\n{files}",
            self.identity(),
            self.sha
        )
    }
}

/// The repair commits of `range`, oldest first. A commit without recovery
/// trailers or without a file change is not a repair.
pub(in crate::executor::automation::vcs) fn repair_commits(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    range: &str,
) -> Result<Vec<RepairCommit>, OrbitError> {
    let grep = format!("--grep=^{}: ", TrailerKey::OrbitRecoveryRun.as_str());
    let log = git_output_raw(
        process_env,
        repo,
        &[
            "log",
            "--no-merges",
            "--reverse",
            &grep,
            "--format=%H%x1f%aI%x1f%B%x1e",
            "--end-of-options",
            range,
        ],
    )?;
    let mut repairs = Vec::new();
    for record in log.split('\u{1e}') {
        let mut fields = record.trim_start_matches('\n').splitn(3, '\u{1f}');
        let (Some(sha), Some(at), Some(message)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let trailers = collect_trailers(message);
        let values = |key: TrailerKey| {
            trailers
                .iter()
                .filter(move |trailer| trailer.key == key)
                .map(|trailer| trailer.value.clone())
        };
        let (Some(run_id), Some(step_id)) = (
            values(TrailerKey::OrbitRecoveryRun).next(),
            values(TrailerKey::OrbitRecoveryStep).next(),
        ) else {
            continue;
        };
        let paths = git_output_paths(
            process_env,
            repo,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "--no-renames",
                "-r",
                "-z",
                sha,
            ],
        )?;
        if paths.is_empty() {
            continue;
        }
        repairs.push(RepairCommit {
            sha: sha.to_string(),
            at: at.to_string(),
            run_id,
            step_id,
            task_ids: values(TrailerKey::OrbitTask).collect(),
            paths,
        });
    }
    Ok(repairs)
}

/// `summary` with one entry appended per repair of `task_id` it does not
/// record yet, or `None` when there is nothing to add.
pub(in crate::executor::automation::vcs) fn with_repair_entries(
    summary: &str,
    task_id: &str,
    repairs: &[RepairCommit],
) -> Option<String> {
    let entries = repairs
        .iter()
        .filter(|repair| repair.task_ids.iter().any(|id| id == task_id))
        .filter(|repair| !summary.contains(&repair.identity()))
        .map(|repair| format!("\n\n{}", repair.summary_entry()))
        .collect::<String>();
    (!entries.is_empty()).then(|| format!("{summary}{entries}"))
}

/// The squash body's paragraph naming each repair and its files.
pub(super) fn repair_paragraph(repairs: &[RepairCommit]) -> Option<String> {
    let changes = repairs
        .iter()
        .map(|repair| {
            let mut files = repair
                .paths
                .iter()
                .take(MAX_MESSAGE_FILES)
                .map(|path| format!("`{}`", single_line(path)))
                .collect::<Vec<_>>()
                .join(", ");
            let more = repair.paths.len().saturating_sub(MAX_MESSAGE_FILES);
            if more > 0 {
                files.push_str(&format!(" and {more} more"));
            }
            format!(
                "the repair of failed step `{}` changed {files}",
                repair.step_id
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    (!changes.is_empty())
        .then(|| format!("The text above predates automatic repair of this change: {changes}."))
}

/// Append the repairs of `range` to each task's execution summary, once per
/// repair commit.
///
/// A claimed run writes nothing here: its handoff carries the entries and the
/// owner stores them on acceptance. An unreadable task is skipped, and so is
/// one without a meaningful summary: an entry alone must not satisfy the
/// delivery gate that refuses an empty summary.
pub(crate) fn record_repairs<H: RunLifecycle + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    workspace_path: &Path,
    range: &str,
    task_ids: &[String],
) -> Result<(), OrbitError> {
    if host.worker_claim().is_some() {
        return Ok(());
    }
    let repairs = repair_commits(
        &host.run_settings().execution.delivery,
        workspace_path,
        range,
    )?;
    if repairs.is_empty() {
        return Ok(());
    }
    for task_id in task_ids {
        let task = match host.get_task(task_id) {
            Ok(task) => task,
            Err(error) => {
                tracing::warn!(%task_id, %error, "repair not recorded: task unreadable");
                continue;
            }
        };
        if meaningful_execution_summary(&task.execution_summary).is_none() {
            tracing::warn!(%task_id, "repair not recorded: task has no execution summary");
            continue;
        }
        let Some(summary) = with_repair_entries(&task.execution_summary, task_id, &repairs) else {
            continue;
        };
        host.apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                expected_status: Some(task.status),
                execution_summary: Some(summary),
                status_event: Some(REPAIR_RECORDED_EVENT.to_string()),
                status_note: Some(
                    "automation: recorded the files an automatic repair changed in the \
                     execution summary"
                        .to_string(),
                ),
                ..TaskAutomationUpdate::default()
            },
        )?;
    }
    Ok(())
}
