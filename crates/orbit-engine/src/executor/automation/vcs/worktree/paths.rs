use orbit_common::OrbitError;
use std::path::{Path, PathBuf};

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::worktree_directory;

const SHARED_WORKTREE_NAME_PREFIX: &str = "parallel-batch";

pub(in crate::executor::automation) fn sanitize_worktree_token(
    value: &str,
) -> Result<String, OrbitError> {
    sanitize_worktree_component("run_id", value)
}

/// One worktree directory component. `/`, `\`, and every other character
/// outside `[A-Za-z0-9._-]` become `-`. Leading and trailing `-` and `.`
/// are stripped so the result cannot be `.`, `..`, or a flag-like name.
pub(super) fn sanitize_worktree_component(label: &str, value: &str) -> Result<String, OrbitError> {
    let sanitized: String = value
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = sanitized
        .trim_matches(|c: char| c == '-' || c == '.')
        .to_string();
    if trimmed.is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "{label} '{value}' sanitizes to an empty string"
        )));
    }
    Ok(trimmed)
}

/// `..` would leave the worktree root if the prefix were joined raw, and a
/// leading `-` would be another argv word to `git worktree add -b`. A slash
/// is a real branch namespace (`team/x/<task>`); the directory form is
/// sanitized separately.
pub(super) fn reject_unsafe_branch_prefix(prefix: &str) -> Result<(), OrbitError> {
    if prefix.contains("..") {
        return Err(OrbitError::InvalidInput(format!(
            "branch_prefix '{prefix}' must not contain '..'"
        )));
    }
    if prefix.starts_with('-') {
        return Err(OrbitError::InvalidInput(format!(
            "branch_prefix '{prefix}' must not start with '-'"
        )));
    }
    Ok(())
}

pub fn resolve_worktree_path_from_prefix(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    prefix: &str,
    run_id: &str,
) -> Result<PathBuf, OrbitError> {
    let prefix = sanitize_worktree_component("branch_prefix", prefix)?;
    let run_id = sanitize_worktree_component("run_id", run_id)?;
    worktree_directory(process_env, repo_root, &format!("{prefix}-{run_id}"))
}

pub fn resolve_shared_worktree_path(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    run_id: &str,
) -> Result<PathBuf, OrbitError> {
    worktree_directory(process_env, repo_root, &shared_worktree_dir_name(run_id)?)
}

fn shared_worktree_dir_name(run_id: &str) -> Result<String, OrbitError> {
    Ok(format!(
        "{SHARED_WORKTREE_NAME_PREFIX}-{}",
        sanitize_worktree_token(run_id)?
    ))
}
