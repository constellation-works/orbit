//! Staging and committing a reviewer's repairs under the reviewer's identity.

use orbit_common::OrbitError;
use orbit_types::workflow::{CommitEmails, CommitIdentity};
use std::path::Path;

use super::author::{orbit_committers_accepted, reviewer_author, reviewer_authors_accepted};
use super::git_ops::{
    Index, ensure_named_branch, ensure_no_unmerged_changes, staged_changed_files,
};
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{git_output_raw, git_success, revision};

/// Commits in `base..head` with the attribution Git recorded, oldest first.
pub fn commits_between(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    base: &str,
    head: &str,
) -> Result<Vec<CommitIdentity>, OrbitError> {
    let raw = git_output_raw(
        process_env,
        workspace_path,
        &[
            "log",
            "--reverse",
            "--first-parent",
            "--format=%H%x1f%T%x1f%an <%ae>%x1f%cn <%ce>%x1f%s%x1e",
            &format!("{base}..{head}"),
        ],
    )?;
    raw.split('\u{1e}')
        .map(str::trim)
        .filter(|record| !record.is_empty())
        .map(|record| {
            let mut fields = record.split('\u{1f}');
            let mut next = |name: &str| {
                fields.next().map(str::to_string).ok_or_else(|| {
                    OrbitError::Execution(format!(
                        "git log omitted the {name} field for a candidate commit"
                    ))
                })
            };
            Ok(CommitIdentity {
                commit: next("commit")?,
                tree: next("tree")?,
                author: next("author")?,
                committer: next("committer")?,
                subject: next("subject")?,
            })
        })
        .collect()
}

/// Paths the reviewer changed in the worktree and has not committed,
/// including new files.
pub fn uncommitted_paths(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<Vec<String>, OrbitError> {
    let status = git_output_raw(
        process_env,
        workspace_path,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let mut paths = Vec::new();
    let mut fields = status.split('\0');
    while let Some(entry) = fields.next() {
        if entry.is_empty() {
            continue;
        }
        let mut codes = entry.chars();
        let (Some(index_state), Some(worktree_state)) = (codes.next(), codes.next()) else {
            continue;
        };
        // A rename or copy is followed by a second NUL-terminated field holding
        // the source path, which belongs to the record before it rather than
        // starting a new record. An intent-to-add rename is reported with only
        // the worktree column set (` R`), so either column marks it. Both names
        // changed, so both are reported.
        let renamed = matches!(index_state, 'R' | 'C') || matches!(worktree_state, 'R' | 'C');
        let source = if renamed {
            fields.next().filter(|source| !source.is_empty())
        } else {
            None
        };
        let Some(path) = entry.get(3..) else {
            continue;
        };
        if !path.is_empty() {
            paths.push(path.to_string());
        }
        if let Some(source) = source {
            paths.push(source.to_string());
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Commit every uncommitted change as one reviewer-attributed repair commit.
/// Returns `None` when the worktree was clean.
pub fn commit_reviewer_repairs(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    reviewer_model: &str,
    message: &str,
    commit_emails: &CommitEmails,
) -> Result<Option<CommitIdentity>, OrbitError> {
    stage_everything(process_env, workspace_path)?;
    if staged_paths(process_env, workspace_path)?.is_empty() {
        return Ok(None);
    }
    commit_reviewer_repairs_in(
        process_env,
        workspace_path,
        reviewer_model,
        message,
        commit_emails,
    )?;
    let head = revision(process_env, workspace_path, "HEAD")?;
    let mut commits = commits_between(
        process_env,
        workspace_path,
        &format!("{}^", head.commit),
        &head.commit,
    )?;
    commits
        .pop()
        .map(Some)
        .ok_or_else(|| OrbitError::Execution("reviewer repair commit was not recorded".into()))
}

/// The `name <email>` author and committer pairs Git may record on a
/// reviewer repair commit: the configured identities, the built-in
/// `orbit.invalid` identities, and for the compatibility window the legacy
/// `orbit.local` identities written before the single scheme.
pub(in crate::executor::automation::vcs) fn reviewer_repair_identities(
    reviewer_model: &str,
    commit_emails: &CommitEmails,
) -> Vec<(String, String)> {
    let committers = orbit_committers_accepted(commit_emails);
    reviewer_authors_accepted(reviewer_model, commit_emails)
        .iter()
        .flat_map(|author| {
            committers
                .iter()
                .map(|committer| (author.spec(), committer.spec()))
        })
        .collect()
}

/// Stage every worktree change for a reviewer repair commit [ORB-11333].
fn stage_everything(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<(), OrbitError> {
    ensure_named_branch(process_env, workspace_path)?;
    ensure_no_unmerged_changes(process_env, workspace_path)?;
    git_success(process_env, workspace_path, &["add", "--all", "--", "."])
}

/// The staged paths, relative to the worktree.
fn staged_paths(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<Vec<String>, OrbitError> {
    staged_changed_files(process_env, workspace_path)
}

/// Commit the staged reviewer repairs under the reviewer's own identity.
fn commit_reviewer_repairs_in(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    reviewer_model: &str,
    message: &str,
    commit_emails: &CommitEmails,
) -> Result<(), OrbitError> {
    Index::new(None, process_env, workspace_path, commit_emails).commit_as(
        message,
        &reviewer_author(reviewer_model, commit_emails),
        None,
    )
}
