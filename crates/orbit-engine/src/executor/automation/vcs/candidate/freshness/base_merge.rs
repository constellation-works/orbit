//! Merging a diagnosed base into a candidate's checked-out branch.
//!
//! The caller owns the live-run check and the audit row, so checking the
//! merge and making it are separate steps with room for both in between.

use orbit_common::OrbitError;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{GitOutcome, git_run, git_success};

/// Why a base merge could be neither made nor called a conflict.
#[derive(Debug, thiserror::Error)]
pub(in crate::executor::automation::vcs) enum BaseMergeError {
    #[error("{0}")]
    Command(OrbitError),
    #[error("cannot check the base merge: {0}")]
    Check(String),
    #[error("cannot merge the diagnosed base: {0}")]
    Merge(String),
    #[error("cannot abort the conflicted base merge: {0}")]
    Abort(OrbitError),
}

/// One base commit to merge into the branch checked out at `head`.
pub(in crate::executor::automation::vcs) struct BaseMerge<'a> {
    pub(in crate::executor::automation::vcs) env: &'a dyn VcsEnvironment,
    pub(in crate::executor::automation::vcs) checkout: &'a Path,
    pub(in crate::executor::automation::vcs) head: &'a str,
    pub(in crate::executor::automation::vcs) base: &'a str,
}

impl BaseMerge<'_> {
    /// The tree a clean merge produces, or `None` when it conflicts. Writes
    /// objects only: the branch, index and files stay as they are.
    pub(in crate::executor::automation::vcs) fn check(
        &self,
    ) -> Result<Option<String>, BaseMergeError> {
        let merge = self.run(&[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "-z",
            "--no-messages",
            self.head,
            self.base,
        ])?;
        if merge.success {
            let tree = merge.stdout.split('\0').next().unwrap_or_default().trim();
            return Ok(Some(tree.to_string()));
        }
        if merge.exit_code == Some(1) {
            return Ok(None);
        }
        Err(BaseMergeError::Check(merge.stderr))
    }

    /// Merge the base into the checked-out branch. A conflict is aborted and
    /// answers `false`.
    pub(in crate::executor::automation::vcs) fn apply(&self) -> Result<bool, BaseMergeError> {
        let merged = self.run(&["merge", "--no-ff", "--no-edit", self.base])?;
        if merged.success {
            return Ok(true);
        }
        if merged.exit_code == Some(1) {
            git_success(self.env, self.checkout, &["merge", "--abort"])
                .map_err(BaseMergeError::Abort)?;
            return Ok(false);
        }
        Err(BaseMergeError::Merge(merged.stderr))
    }

    fn run(&self, args: &[&str]) -> Result<GitOutcome, BaseMergeError> {
        git_run(self.env, self.checkout, args).map_err(BaseMergeError::Command)
    }
}
