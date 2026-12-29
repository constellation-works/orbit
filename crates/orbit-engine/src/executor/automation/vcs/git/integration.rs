//! The local integration grant covers only the checkout, fast-forward,
//! reconciliation and recovery operations used by worktree integration.

use orbit_common::OrbitError;
use orbit_types::workflow::{CommitEmails, EngineDeterministicAction};
use std::path::Path;

use super::{
    GitOutcome, IntegrationRequest, Integrator, command_timeout, git_timeout_error,
    orbit_committer_identity,
};
use crate::context::git::IntegrationStep;
use crate::context::{HostEnvironment, VcsEnvironment};
use crate::executor::automation::merge_clearance::MergeClearance;

pub(in crate::executor::automation::vcs) struct Integration<'a> {
    env: &'a dyn VcsEnvironment,
    port: &'a dyn Integrator,
    action: EngineDeterministicAction,
    commit_emails: CommitEmails,
}

impl<'a> Integration<'a> {
    pub(in crate::executor::automation::vcs) fn bind<H: HostEnvironment + ?Sized>(
        host: &'a H,
        env: &'a dyn VcsEnvironment,
        action: EngineDeterministicAction,
        run_id: Option<&str>,
    ) -> Result<Self, OrbitError> {
        let port = host.git_integrator(action, run_id)?.ok_or_else(|| {
            OrbitError::JobValidation(format!(
                "{} local integration capability unavailable",
                action.name()
            ))
        })?;
        Ok(Self {
            env,
            port,
            action,
            commit_emails: host
                .run_settings()
                .pr_config
                .conventions
                .commit_emails
                .clone(),
        })
    }

    pub(in crate::executor::automation::vcs) fn environment(&self) -> &dyn VcsEnvironment {
        self.env
    }

    pub(in crate::executor::automation::vcs) fn checkout(
        &self,
        path: &Path,
        base: &str,
        start: Option<&str>,
    ) -> Result<(), OrbitError> {
        self.checked(path, IntegrationStep::Checkout { base, start })
    }

    /// Move the base to a candidate, which is a merge. [`Self::advance_base`]
    /// only catches up with the remote.
    pub(in crate::executor::automation::vcs) fn fast_forward(
        &self,
        path: &Path,
        target: &str,
        _clearance: MergeClearance,
    ) -> Result<bool, OrbitError> {
        let step = IntegrationStep::FastForward(target);
        let result = self.run(path, step)?;
        if result.timed_out {
            return Err(git_timeout_error(
                path,
                &step.args(),
                result.timeout_ms,
                &result.stderr,
            ));
        }
        Ok(result.success)
    }

    pub(in crate::executor::automation::vcs) fn advance_base(
        &self,
        path: &Path,
        target: &str,
    ) -> Result<(), OrbitError> {
        self.checked(path, IntegrationStep::FastForward(target))
    }

    pub(in crate::executor::automation::vcs) fn merge_remote(
        &self,
        path: &Path,
        message: &str,
        target: &str,
    ) -> Result<GitOutcome, OrbitError> {
        let (name, email) = orbit_committer_identity(&self.commit_emails)?;
        self.run_as(
            path,
            IntegrationStep::MergeRemote { message, target },
            Some((&name, &email)),
        )
    }

    pub(in crate::executor::automation::vcs) fn abort_merge(
        &self,
        path: &Path,
    ) -> Result<(), OrbitError> {
        self.checked(path, IntegrationStep::AbortMerge)
    }

    pub(in crate::executor::automation::vcs) fn rebase(
        &self,
        path: &Path,
        target: &str,
    ) -> Result<GitOutcome, OrbitError> {
        let (name, email) = orbit_committer_identity(&self.commit_emails)?;
        self.run_as(path, IntegrationStep::Rebase(target), Some((&name, &email)))
    }

    pub(in crate::executor::automation::vcs) fn abort_rebase(
        &self,
        path: &Path,
    ) -> Result<(), OrbitError> {
        self.checked(path, IntegrationStep::AbortRebase)
    }

    fn checked(&self, path: &Path, step: IntegrationStep<'_>) -> Result<(), OrbitError> {
        self.run(path, step)?
            .checked(path, &step.args())
            .map(|_| ())
    }

    fn run(&self, path: &Path, step: IntegrationStep<'_>) -> Result<GitOutcome, OrbitError> {
        self.run_as(path, step, None)
    }

    fn run_as(
        &self,
        path: &Path,
        step: IntegrationStep<'_>,
        committer: Option<(&str, &str)>,
    ) -> Result<GitOutcome, OrbitError> {
        let timeout_ms = command_timeout(&step.args())?;
        super::command::record_git_run();
        self.port.integrate(IntegrationRequest {
            action: self.action,
            workspace: path,
            step,
            timeout_ms,
            committer,
        })
    }
}
