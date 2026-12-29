//! Inspect the checkout holding the landing branch before accepting a write.
//! The caller records intent and decides how to handle a divergent candidate.

use orbit_common::OrbitError;
use std::path::{Path, PathBuf};

use super::merge::{checkout_holding_branch, ensure_base_checkout_ready, ensure_clean_checkout};
use crate::context::VcsEnvironment;
use crate::executor::automation::merge_clearance::MergeClearance;
use crate::executor::automation::vcs::git::{Integration, git_output, is_ancestor};

pub(in crate::executor::automation::vcs) enum LocalBase<'a> {
    WrongBranch(String),
    Ready(FastForward<'a>),
}

impl<'a> LocalBase<'a> {
    pub(in crate::executor::automation::vcs) fn inspect(
        env: &dyn VcsEnvironment,
        workspace: &Path,
        branch: &str,
        candidate: &'a str,
    ) -> Result<Self, OrbitError> {
        let path = checkout_holding_branch(env, workspace, branch)?
            .unwrap_or_else(|| workspace.to_path_buf());
        ensure_clean_checkout(env, &path, "owner landing checkout")?;
        ensure_base_checkout_ready(env, &path, Some(candidate))?;
        let current = git_output(env, &path, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        if current.trim() != branch {
            return Ok(Self::WrongBranch(format!(
                "owner checkout '{}' has '{}' checked out, not landing branch '{}'",
                path.display(),
                current.trim(),
                branch
            )));
        }
        let before = git_output(env, &path, &["rev-parse", "HEAD"])?;
        Ok(Self::Ready(FastForward {
            path,
            before,
            candidate,
        }))
    }
}

pub(in crate::executor::automation::vcs) struct FastForward<'a> {
    path: PathBuf,
    before: String,
    candidate: &'a str,
}

impl FastForward<'_> {
    pub(in crate::executor::automation::vcs) fn before(&self) -> &str {
        self.before.trim()
    }

    pub(in crate::executor::automation::vcs) fn possible(
        &self,
        env: &dyn VcsEnvironment,
    ) -> Result<bool, OrbitError> {
        is_ancestor(env, &self.path, self.before(), self.candidate)
    }

    pub(in crate::executor::automation::vcs) fn apply(
        self,
        integration: &Integration<'_>,
        clearance: MergeClearance,
    ) -> Result<bool, OrbitError> {
        integration.fast_forward(&self.path, self.candidate, clearance)
    }
}
