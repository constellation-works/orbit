//! Reading Git's worktree list for a cycle's worktree, through
//! `orbit_common::fs::git::list_worktrees`: NUL-delimited `--porcelain -z`
//! first, line-delimited `--porcelain` as the fallback on Git versions
//! without `-z`.

use orbit_common::fs::git::{GitWorktreePorcelainRecord, list_worktrees};
use orbit_common::security::redaction::redact_home_dir;
use orbit_common::{Env, OrbitError};
use std::path::Path;

use super::lifecycle::{path_text, preserved};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RegisteredWorktree {
    NotRegistered,
    Registered { locked: bool },
}

pub(super) fn worktree_is_registered(
    env: &Env,
    repo_root: &Path,
    path: &Path,
) -> Result<bool, OrbitError> {
    Ok(matches!(
        registered_worktree_state(env, repo_root, path)?,
        RegisteredWorktree::Registered { .. }
    ))
}

pub(super) fn registered_worktree_state(
    env: &Env,
    repo_root: &Path,
    path: &Path,
) -> Result<RegisteredWorktree, OrbitError> {
    // `list_worktrees` tries `-z` first, so a path or lock reason holding a
    // newline arrives whole instead of splitting a record; on Git versions
    // without `-z` (pre-2.36) it falls back to line-delimited `--porcelain`
    // and refuses ambiguous legacy listings. Every failure to list or
    // decode therefore stays a `preserved(...)` refusal for this path.
    let records = list_worktrees(env, repo_root).map_err(|error| match error {
        OrbitError::Execution(reason) => preserved(&path_text(path), &redact_home_dir(&reason)),
        other => preserved(&path_text(path), &redact_home_dir(&other.to_string())),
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
