//! Staging and committing a reviewer's repairs under the reviewer's identity.

use orbit_common::OrbitError;
use orbit_types::workflow::CommitEmails;
use std::path::Path;

use super::author::{orbit_committers_accepted, reviewer_author, reviewer_authors_accepted};
use super::git_ops::{
    Index, ensure_named_branch, ensure_no_unmerged_changes, staged_changed_files,
};
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::git_success;

/// Stage every worktree change for a reviewer repair commit [ORB-11333].
pub(in crate::executor::automation::vcs) fn stage_everything(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<(), OrbitError> {
    ensure_named_branch(process_env, workspace_path)?;
    ensure_no_unmerged_changes(process_env, workspace_path)?;
    git_success(process_env, workspace_path, &["add", "--all", "--", "."])
}

/// The staged paths, relative to the worktree.
pub(in crate::executor::automation::vcs) fn staged_paths(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<Vec<String>, OrbitError> {
    staged_changed_files(process_env, workspace_path)
}

/// Commit the staged reviewer repairs under the reviewer's own identity.
pub(in crate::executor::automation::vcs) fn commit_reviewer_repairs_in(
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
