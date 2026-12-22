//! Read-only facts about a checkout and its history, one question each.
//!
//! Delivery asks these instead of running Git. Only [`refresh_from_origin`]
//! and [`fetched_origin_tip`] reach the network, and neither moves a local
//! branch, the index or a file.

use orbit_common::OrbitError;
use orbit_types::workflow::automation::SourceRevision;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{
    self, BINARY_PATCH_DIFF_ARGS, commit_sha, fetch_remote_base, git_command_success, git_output,
    git_output_bytes, git_output_paths, git_output_raw, is_ancestor, slug, working_tree_snapshot,
};

/// The commit the checkout is on.
pub(in crate::executor::automation::vcs) fn head_commit(
    process_env: &dyn VcsEnvironment,
    checkout: &Path,
) -> Result<String, OrbitError> {
    git_output(process_env, checkout, &["rev-parse", "HEAD"])
}

/// The branch the checkout is on, or the literal `HEAD` when it is detached.
pub(in crate::executor::automation::vcs) fn head_branch(
    process_env: &dyn VcsEnvironment,
    checkout: &Path,
) -> Result<String, OrbitError> {
    git_output(
        process_env,
        checkout,
        &["rev-parse", "--abbrev-ref", "HEAD"],
    )
}

/// The branch the checkout is on, or `None` when it is detached or unreadable.
pub(in crate::executor::automation::vcs) fn attached_branch(
    process_env: &dyn VcsEnvironment,
    checkout: &Path,
) -> Option<String> {
    git_output(
        process_env,
        checkout,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )
    .ok()
}

/// The branch the checkout is on, or an empty name when it is detached.
pub(in crate::executor::automation::vcs) fn current_branch(
    process_env: &dyn VcsEnvironment,
    checkout: &Path,
) -> Result<String, OrbitError> {
    git_output(process_env, checkout, &["branch", "--show-current"])
}

/// Whether the checkout has a rebase in progress.
pub(in crate::executor::automation::vcs) fn rebase_in_progress(
    process_env: &dyn VcsEnvironment,
    checkout: &Path,
) -> Result<bool, OrbitError> {
    git::rebase_in_progress(process_env, checkout)
}

/// The tree `HEAD` plus every uncommitted change would commit. The index is
/// neither read nor written.
pub(in crate::executor::automation::vcs) fn working_tree(
    process_env: &dyn VcsEnvironment,
    checkout: &Path,
) -> Result<String, OrbitError> {
    working_tree_snapshot(process_env, checkout, None)
}

/// The commit `reference` names, verified to be a commit.
pub(in crate::executor::automation::vcs) fn commit_at(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    reference: &str,
) -> Result<String, OrbitError> {
    commit_sha(process_env, repo, reference)
}

/// The tree of the commit `reference` names, verified to be a tree.
pub(in crate::executor::automation::vcs) fn tree_at(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    reference: &str,
) -> Result<String, OrbitError> {
    git_output(
        process_env,
        repo,
        &["rev-parse", "--verify", &format!("{reference}^{{tree}}")],
    )
}

/// The commit `reference` names, with its tree.
pub(in crate::executor::automation::vcs) fn revision_at(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    reference: &str,
) -> Result<SourceRevision, OrbitError> {
    git::revision(process_env, repo, reference)
}

/// The full message of `commit`, untrimmed.
pub(in crate::executor::automation::vcs) fn commit_message(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    commit: &str,
) -> Result<String, OrbitError> {
    git_output_raw(
        process_env,
        repo,
        &["log", "-1", "--format=%B", "--end-of-options", commit],
    )
}

/// The messages of at most `limit` commits after `from` up to `to`, newest
/// first. Blank messages are left out.
pub(in crate::executor::automation::vcs) fn commit_messages(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    from: &str,
    to: &str,
    limit: usize,
) -> Result<Vec<String>, OrbitError> {
    let raw = git_output_raw(
        process_env,
        repo,
        &[
            "log",
            "--no-color",
            "--format=%B%x00",
            &format!("--max-count={limit}"),
            &format!("{from}..{to}"),
        ],
    )?;
    Ok(raw
        .split('\0')
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map(str::to_string)
        .collect())
}

/// Whether `reference` names a commit in this repository.
pub(in crate::executor::automation::vcs) fn names_commit(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    reference: &str,
) -> Result<bool, OrbitError> {
    git_command_success(
        process_env,
        repo,
        &["rev-parse", "--verify", &format!("{reference}^{{commit}}")],
    )
}

/// Whether `commit` is already part of the history of `target`.
pub(in crate::executor::automation::vcs) fn is_contained_in(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    commit: &str,
    target: &str,
) -> Result<bool, OrbitError> {
    is_ancestor(process_env, repo, commit, target)
}

/// `commit` followed by its parents, in order.
pub(in crate::executor::automation::vcs) fn commit_with_parents(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    commit: &str,
) -> Result<Vec<String>, OrbitError> {
    git_output(
        process_env,
        repo,
        &["rev-list", "--parents", "-n", "1", commit],
    )
    .map(|line| line.split_whitespace().map(str::to_string).collect())
}

/// The tree `commit` records.
pub(in crate::executor::automation::vcs) fn commit_tree(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    commit: &str,
) -> Result<String, OrbitError> {
    git_output(
        process_env,
        repo,
        &["rev-parse", &format!("{commit}^{{tree}}")],
    )
}

/// The first-parent commits after `from` up to `to`, newest first.
pub(in crate::executor::automation::vcs) fn first_parent_commits(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    from: &str,
    to: &str,
) -> Result<Vec<String>, OrbitError> {
    git_output(
        process_env,
        repo,
        &["rev-list", "--first-parent", &format!("{from}..{to}")],
    )
    .map(|history| history.lines().map(str::to_string).collect())
}

/// The paths `head` changes since it forked from `base`.
pub(in crate::executor::automation::vcs) fn paths_changed_since_fork(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    base: &str,
    head: &str,
) -> Result<Vec<String>, OrbitError> {
    git_output(
        process_env,
        repo,
        &["diff", "--name-only", &format!("{base}...{head}")],
    )
    .map(|paths| {
        paths
            .lines()
            .filter(|path| !path.is_empty())
            .map(str::to_string)
            .collect()
    })
}

/// The paths that differ between `from` and `to`. A rename is listed as its
/// deletion and its addition.
pub(in crate::executor::automation::vcs) fn paths_between(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    from: &str,
    to: &str,
) -> Result<Vec<String>, OrbitError> {
    git_output_paths(
        process_env,
        repo,
        &["diff", "--no-renames", "--name-only", "-z", from, to],
    )
}

/// A binary patch from `from` to `to`, limited to `pathspecs`.
pub(in crate::executor::automation::vcs) fn binary_patch(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    from: &str,
    to: &str,
    pathspecs: &[String],
) -> Result<Vec<u8>, OrbitError> {
    let mut args = vec!["diff"];
    args.extend_from_slice(BINARY_PATCH_DIFF_ARGS);
    args.extend([from, to, "--"]);
    args.extend(pathspecs.iter().map(String::as_str));
    git_output_bytes(process_env, repo, &args)
}

/// The names of the files directly in `directory` at `revision`; an empty
/// `directory` is the repository root.
pub(in crate::executor::automation::vcs) fn files_in_directory(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    revision: &str,
    directory: &str,
) -> Result<Vec<String>, OrbitError> {
    let tree = if directory.is_empty() {
        revision.to_string()
    } else {
        format!("{revision}:{directory}")
    };
    let listing = git_output_raw(process_env, repo, &["ls-tree", "-z", &tree])?;
    Ok(listing
        .split('\0')
        .filter_map(|entry| entry.split_once('\t'))
        .filter(|(meta, _)| meta.split_whitespace().nth(1) == Some("blob"))
        .map(|(_, file)| file.to_string())
        .collect())
}

/// The text of the file at `path` in `revision`, untrimmed.
pub(in crate::executor::automation::vcs) fn file_at(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    revision: &str,
    path: &str,
) -> Result<String, OrbitError> {
    git_output_raw(process_env, repo, &["show", &format!("{revision}:{path}")])
}

/// The bytes of the file at `path` in the checkout's `HEAD`, or `None` when
/// `HEAD` has no such path.
pub(in crate::executor::automation::vcs) fn committed_file(
    process_env: &dyn VcsEnvironment,
    checkout: &Path,
    path: &str,
) -> Result<Option<Vec<u8>>, OrbitError> {
    let spec = format!("HEAD:{path}");
    if !git_command_success(process_env, checkout, &["cat-file", "-e", &spec])? {
        return Ok(None);
    }
    git_output_bytes(process_env, checkout, &["cat-file", "blob", &spec]).map(Some)
}

/// Whether the repository has an `origin` remote. Failing to run Git is an
/// error.
pub(in crate::executor::automation::vcs) fn find_origin(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
) -> Result<bool, OrbitError> {
    git_command_success(process_env, repo, &["remote", "get-url", "origin"])
}

/// Whether the repository has an `origin` remote. Unreadable counts as no.
pub(in crate::executor::automation::vcs) fn has_origin(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
) -> bool {
    find_origin(process_env, repo).unwrap_or(false)
}

/// The `owner/name` that `origin` names, when it names one.
pub(in crate::executor::automation::vcs) fn origin_repository(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
) -> Option<String> {
    find_origin_repository(process_env, repo).ok().flatten()
}

/// The `owner/name` that `origin` names, when it names one. A missing or
/// unreadable `origin` is an error.
pub(in crate::executor::automation::vcs) fn find_origin_repository(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
) -> Result<Option<String>, OrbitError> {
    git_output(process_env, repo, &["remote", "get-url", "origin"]).map(|url| slug(&url))
}

/// Refresh the remote-tracking ref of `branch` from `origin`.
pub(in crate::executor::automation::vcs) fn refresh_from_origin(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    branch: &str,
) -> Result<(), OrbitError> {
    fetch_remote_base(process_env, repo, branch)
}

/// The commit `branch` is at on `origin`, read after a required fetch.
pub(in crate::executor::automation::vcs) fn fetched_origin_tip(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    branch: &str,
) -> Result<String, OrbitError> {
    fetch_remote_base(process_env, repo, branch)?;
    git_output(
        process_env,
        repo,
        &["rev-parse", &format!("refs/remotes/origin/{branch}")],
    )
}
