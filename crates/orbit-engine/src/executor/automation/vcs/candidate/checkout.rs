//! Shared validation and handoff checkout checks.

use orbit_common::OrbitError;
use std::path::Path;

use crate::context::HostEnvironment;
use crate::executor::automation::vcs::git::{LocalReader, Reader, git_output};
use crate::executor::automation::vcs::worktree::Checkout;

/// A pinned, read-only view. An observed revision never follows a moving branch.
pub(super) struct Observation<'a> {
    checkout: Checkout<'a>,
    revision: &'a str,
}

impl<'a> Observation<'a> {
    pub(super) fn new(reader: &'a dyn Reader, path: &'a Path, revision: &'a str) -> Self {
        Self {
            checkout: Checkout::new(reader, path),
            revision,
        }
    }

    pub(super) fn verify(&self, subject: &str) -> Result<(), OrbitError> {
        let head = self.checkout.revision("HEAD")?;
        if head != self.revision {
            return Err(OrbitError::PolicyDenied(format!(
                "the checked-out HEAD moved from validated candidate {} to {head}; rerun validation",
                self.revision
            )));
        }
        if !self.checkout.status()?.is_empty() {
            return Err(OrbitError::PolicyDenied(format!(
                "{subject} has staged, tracked, or untracked changes; commit or remove them and \
                 rerun validation on the exact candidate"
            )));
        }
        Ok(())
    }
}

/// The tree a validation result describes is the committed HEAD only while
/// the named branch still points there and no tracked or untracked input
/// differs from it. Ignored build output is intentionally outside this check.
pub(in crate::executor::automation::vcs) fn require_clean_checkout(
    host: &(impl HostEnvironment + ?Sized),
    workspace_path: &Path,
    branch: &str,
    commit: &str,
    subject: &str,
) -> Result<(), OrbitError> {
    let settings = host.run_settings();
    let observed = git_output(
        &settings.execution.delivery,
        workspace_path,
        &["rev-parse", "--abbrev-ref", "HEAD"],
    )?;
    if observed != branch {
        return Err(OrbitError::PolicyDenied(format!(
            "the checked-out source branch moved from '{branch}' to '{observed}'; rerun validation"
        )));
    }
    let fallback = LocalReader::for_run(&settings);
    Observation::new(
        host.git_reader().unwrap_or(&fallback),
        workspace_path,
        commit,
    )
    .verify(subject)
}
