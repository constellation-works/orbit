//! A commit of the worktree's uncommitted changes that moves no ref and
//! leaves the index and worktree as they are [ORB-15314].

use orbit_common::OrbitError;
use orbit_types::workflow::CommitEmails;
use std::path::Path;

use super::author::{GitAuthor, reviewer_author};
use super::scope::{
    NewPathPolicy, exact_delivery_paths, irregular_candidate_paths, task_candidate_paths,
    validate_claim_new_paths,
};
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{
    git_output, git_output_with_env, working_tree_snapshot,
};

/// Commit every uncommitted change in `workspace_path`, new files included,
/// as one commit whose sole parent is `HEAD`, authored by the reviewer of
/// `reviewer_model` (Orbit when none is known) and committed by Orbit.
///
/// The changes are staged into a scratch index, so the worktree's own index,
/// files and branch are untouched; the commit is reachable only through the
/// ref the caller points at it. `None` when nothing differs from `HEAD`.
pub(in crate::executor::automation::vcs) fn commit_worktree_detached(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    reviewer_model: Option<&str>,
    message: &str,
    commit_emails: &CommitEmails,
) -> Result<Option<String>, OrbitError> {
    let author = reviewer_model
        .map(|model| reviewer_author(model, commit_emails))
        .unwrap_or_else(|| GitAuthor::orbit(commit_emails));
    commit_detached(
        process_env,
        workspace_path,
        &author,
        message,
        None,
        commit_emails,
    )
}

/// Preserve an unfinished claimed implementation without moving its branch,
/// index or files. Refuse the entire snapshot before writing objects when a
/// protected or irregular candidate path is present; scratch is never staged.
pub(in crate::executor::automation::vcs) fn commit_claimed_partial(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    message: &str,
    commit_emails: &CommitEmails,
) -> Result<Option<String>, OrbitError> {
    super::git_ops::ensure_no_unmerged_changes(process_env, workspace_path)?;
    let mut paths = task_candidate_paths(process_env, workspace_path, NewPathPolicy::Claimed)?;
    // Ordinary worktree diffs ignore submodules to avoid executing a nested
    // repository's config. Inspect staged changes without worktree traversal
    // as well, so a newly staged gitlink cannot disappear from the refusal.
    paths.extend(exact_delivery_paths(
        process_env,
        workspace_path,
        &[
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "--ignore-submodules=none",
            "-z",
            "HEAD",
            "--",
        ],
    )?);
    let mut refused = irregular_candidate_paths(workspace_path, &paths);
    refused.extend(
        paths
            .iter()
            .filter(|path| !orbit_common::fs::selector::claim_new_path_is_safe(path))
            .cloned(),
    );
    refused.sort();
    refused.dedup();
    if !refused.is_empty() {
        return Err(OrbitError::Execution(format!(
            "partial candidate refused protected or non-regular paths: {refused:?}; \
             no candidate was carried and the branch, index and files are unchanged"
        )));
    }
    let paths = paths.into_iter().collect::<Vec<_>>();
    if paths.is_empty() {
        return Ok(None);
    }
    commit_detached(
        process_env,
        workspace_path,
        &GitAuthor::orbit(commit_emails),
        message,
        Some(&paths),
        commit_emails,
    )
}

fn commit_detached(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    author: &GitAuthor,
    message: &str,
    paths: Option<&[String]>,
    commit_emails: &CommitEmails,
) -> Result<Option<String>, OrbitError> {
    let tree = working_tree_snapshot(process_env, workspace_path, paths)?;
    commit_tree_detached(
        process_env,
        workspace_path,
        author,
        message,
        &tree,
        paths.is_some(),
        commit_emails,
    )
}

/// [`commit_worktree_detached`] for a caller that already built the working
/// tree's snapshot tree (see
/// [`working_tree_snapshot`](super::super::git::working_tree_snapshot)), so
/// the worktree is not staged a second time.
pub(in crate::executor::automation::vcs) fn commit_snapshot_detached(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    reviewer_model: Option<&str>,
    message: &str,
    tree: &str,
    commit_emails: &CommitEmails,
) -> Result<Option<String>, OrbitError> {
    let author = reviewer_model
        .map(|model| reviewer_author(model, commit_emails))
        .unwrap_or_else(|| GitAuthor::orbit(commit_emails));
    commit_tree_detached(
        process_env,
        workspace_path,
        &author,
        message,
        tree,
        false,
        commit_emails,
    )
}

/// Commit `tree` over `HEAD` as a detached commit; `None` when it is
/// `HEAD`'s own tree. `claimed` re-checks the immutable snapshot's new paths.
fn commit_tree_detached(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    author: &GitAuthor,
    message: &str,
    tree: &str,
    claimed: bool,
    commit_emails: &CommitEmails,
) -> Result<Option<String>, OrbitError> {
    commit_emails
        .validate()
        .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
    let head = git_output(
        process_env,
        workspace_path,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )?;
    let head_tree = git_output(
        process_env,
        workspace_path,
        &["rev-parse", "--verify", "HEAD^{tree}"],
    )?;
    if tree == head_tree {
        return Ok(None);
    }
    if claimed {
        // Re-check the immutable snapshot: even a path that changed type
        // during staging must never publish a symlink or gitlink.
        validate_claim_new_paths(process_env, workspace_path, &[], &head, tree)?;
    }
    let committer = GitAuthor::orbit(commit_emails);
    let commit = git_output_with_env(
        process_env,
        workspace_path,
        &["commit-tree", tree, "-p", &head, "-m", message],
        &[
            ("GIT_AUTHOR_NAME", author.name()),
            ("GIT_AUTHOR_EMAIL", author.email()),
            ("GIT_COMMITTER_NAME", committer.name()),
            ("GIT_COMMITTER_EMAIL", committer.email()),
        ],
    )?;
    Ok(Some(commit))
}
