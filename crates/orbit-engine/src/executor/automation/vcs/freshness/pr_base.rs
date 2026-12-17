//! Resolving the base a pull request is compared against.

use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{
    base_sync_mode_from_input, commit_sha, git_output, resolve_worktree_start_point,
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

/// Resolve a pull request base tip and, when requested, its fork from the head.
pub(in crate::executor::automation::vcs) fn resolve_pr_base(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    input: &serde_json::Value,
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
