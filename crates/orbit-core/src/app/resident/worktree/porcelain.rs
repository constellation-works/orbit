//! Reading Git's `worktree list --porcelain -z` output for a cycle's worktree.

use orbit_common::OrbitError;
use orbit_common::fs::git::{
    GIT_LOCAL_TIMEOUT, GitWorktreePorcelainRecord, decode_worktree_porcelain, run_git_bytes_within,
};
use std::path::Path;

use super::lifecycle::{git_stderr_detail, path_text, preserved};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RegisteredWorktree {
    NotRegistered,
    Registered { locked: bool },
}

pub(super) fn worktree_is_registered(repo_root: &Path, path: &Path) -> Result<bool, OrbitError> {
    Ok(matches!(
        registered_worktree_state(repo_root, path)?,
        RegisteredWorktree::Registered { .. }
    ))
}

pub(super) fn registered_worktree_state(
    repo_root: &Path,
    path: &Path,
) -> Result<RegisteredWorktree, OrbitError> {
    // `-z` makes Git emit each field NUL-terminated and unquoted, so a path
    // or lock reason holding a newline arrives whole instead of splitting a
    // record.
    let output = run_git_bytes_within(
        &orbit_common::Env::capture(),
        repo_root,
        &["worktree", "list", "--porcelain", "-z"],
        GIT_LOCAL_TIMEOUT,
    )?;
    if !output.status.success() {
        return Err(preserved(
            &path_text(path),
            &format!(
                "could not list registered worktrees: {}",
                git_stderr_detail(&output.stderr, output.status.code())
            ),
        ));
    }
    let records = decode_worktree_porcelain(&output.stdout).map_err(|error| match error {
        OrbitError::Execution(reason) => preserved(&path_text(path), &reason),
        other => preserved(&path_text(path), &other.to_string()),
    })?;
    select_registered_worktree(&records, path)
}

fn select_registered_worktree(
    records: &[GitWorktreePorcelainRecord],
    path: &Path,
) -> Result<RegisteredWorktree, OrbitError> {
    // Fast path: Git lists the canonical absolute path, so raw equality
    // normally settles this without resolving every registered worktree
    // on the host (there may be many) through the filesystem.
    for record in records {
        if record.path == path {
            return Ok(RegisteredWorktree::Registered {
                locked: record.locked,
            });
        }
    }
    let canonical = std::fs::canonicalize(path).map_err(|error| {
        preserved(
            &path_text(path),
            &format!("could not resolve it to compare with git's worktree list: {error}"),
        )
    })?;
    for record in records {
        if record.path == canonical
            || std::fs::canonicalize(&record.path).ok().as_ref() == Some(&canonical)
        {
            return Ok(RegisteredWorktree::Registered {
                locked: record.locked,
            });
        }
    }
    Ok(RegisteredWorktree::NotRegistered)
}
