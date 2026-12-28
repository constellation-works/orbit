//! Resolving the base a pull request is compared against.

use orbit_common::OrbitError;
use serde_json::Value;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{
    BaseSyncMode, base_sync_mode_from_input, commit_sha, git_output, normalize_base_branch,
    resolve_worktree_start_point,
};

/// A pull request's base as observed now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct PrBase {
    /// The fork point of the requested head from the base tip, when a head
    /// was asked for.
    pub(in crate::executor::automation::vcs) fork_point: Option<String>,
    /// The base branch name without its `origin/` prefix.
    pub(in crate::executor::automation::vcs) branch: String,
    /// The base tip commit.
    pub(in crate::executor::automation::vcs) tip: String,
}

/// Why a pull request's base could not be resolved.
#[derive(Debug, thiserror::Error)]
pub(in crate::executor::automation::vcs) enum PrBaseError {
    #[error("{0}")]
    Sync(String),
    #[error("base '{base}' could not be resolved: {reason}")]
    Base { base: String, reason: String },
    #[error("{0}")]
    Tip(String),
    #[error("the fork point of {head} could not be read: {reason}")]
    Fork { head: String, reason: String },
}

/// A base ref and the commit it names now.
pub(in crate::executor::automation::vcs) struct BaseTip {
    pub(in crate::executor::automation::vcs) reference: String,
    pub(in crate::executor::automation::vcs) commit: String,
}

/// How this run reads its base: from `origin`, or the local branch alone.
pub(in crate::executor::automation::vcs) fn base_sync(
    input: &Value,
) -> Result<BaseSyncMode, OrbitError> {
    base_sync_mode_from_input(input)
}

/// The branch name `base` stands for, without its `origin/` prefix.
pub(in crate::executor::automation::vcs) fn base_branch_name(
    base: &str,
) -> Result<String, OrbitError> {
    normalize_base_branch(base)
}

/// The ref to compare `base` through, refreshed as this run's sync mode asks.
pub(in crate::executor::automation::vcs) fn refreshed_base_ref(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    input: &Value,
    base: &str,
) -> Result<String, OrbitError> {
    resolve_worktree_start_point(process_env, workspace, base, base_sync(input)?)
}

/// [`refreshed_base_ref`] with the commit it names.
pub(in crate::executor::automation::vcs) fn refreshed_base_tip(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    input: &Value,
    base: &str,
) -> Result<BaseTip, OrbitError> {
    let reference = refreshed_base_ref(process_env, workspace, input, base)?;
    let commit = commit_sha(process_env, workspace, &reference)?;
    Ok(BaseTip { reference, commit })
}

/// The commit where `head` forked from `base_ref`.
pub(in crate::executor::automation::vcs) fn fork_point(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    head: &str,
    base_ref: &str,
) -> Result<String, OrbitError> {
    git_output(process_env, workspace, &["merge-base", head, base_ref])
}

/// Resolve a pull request base tip and, when requested, its fork from the head.
pub(in crate::executor::automation::vcs) fn resolve_pr_base(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    input: &Value,
    base_name: &str,
    head: Option<&str>,
) -> Result<PrBase, PrBaseError> {
    let sync =
        base_sync_mode_from_input(input).map_err(|error| PrBaseError::Sync(error.to_string()))?;
    let base_ref =
        resolve_worktree_start_point(process_env, workspace, base_name, sync).map_err(|error| {
            PrBaseError::Base {
                base: base_name.to_string(),
                reason: error.to_string(),
            }
        })?;
    let tip = commit_sha(process_env, workspace, &base_ref)
        .map_err(|error| PrBaseError::Tip(error.to_string()))?;
    let fork_point = head
        .map(|head| {
            git_output(process_env, workspace, &["merge-base", head, &tip])
                .map(|base| base.trim().to_string())
                .map_err(|error| PrBaseError::Fork {
                    head: head.to_string(),
                    reason: error.to_string(),
                })
        })
        .transpose()?;
    let branch = base_name
        .strip_prefix("origin/")
        .unwrap_or(base_name)
        .to_string();
    Ok(PrBase {
        fork_point,
        branch,
        tip,
    })
}
