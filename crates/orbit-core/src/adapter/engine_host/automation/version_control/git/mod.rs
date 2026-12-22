//! Git observations use the run's delivery inputs. Branch publication uses the
//! private operation environment and rechecks the bound run for every attempt.

use orbit_common::OrbitError;
use orbit_engine::{RuntimeHostRunSettings, git};
use orbit_exec::git::Command;
use orbit_exec::{NoSandbox, run_process};
use orbit_types::workflow::EngineDeterministicAction;
use std::path::Path;

use crate::adapter::engine_host::EngineHost;

impl git::Reader for EngineHost<'_> {
    fn revision(&self, workspace: &Path, reference: &str) -> Result<String, OrbitError> {
        let settings = self.run_settings();
        let env = settings.execution.delivery_environment();
        let args = ["rev-parse", "--verify", &format!("{reference}^{{commit}}")];
        let timeout_ms = git::command_timeout(&args)?;
        tracing::trace!(target: "orbit.engine.git", "run Git command");
        let output = Command::new(env, workspace, &args, timeout_ms)
            .run(&[])?
            .checked(workspace, &args)?;
        Ok(output.trim().to_owned())
    }

    fn status(&self, workspace: &Path) -> Result<Vec<u8>, OrbitError> {
        let settings = self.run_settings();
        let env = settings.execution.delivery_environment();
        let args = ["status", "--porcelain=v1", "-z", "--untracked-files=all"];
        let timeout_ms = git::command_timeout(&args)?;
        Command::new(env, workspace, &args, timeout_ms)
            .run_bytes(None, &[])?
            .checked(workspace, &args)
    }

    fn changed_paths(
        &self,
        workspace: &Path,
        base: &str,
        head: &str,
    ) -> Result<Vec<String>, OrbitError> {
        git::LocalReader::for_run(&self.run_settings()).changed_paths(workspace, base, head)
    }

    fn remote_ref(
        &self,
        workspace: &Path,
        reference: &str,
        purpose: &str,
    ) -> Result<Option<String>, OrbitError> {
        git::LocalReader::for_run(&self.run_settings()).remote_ref(workspace, reference, purpose)
    }
}

impl git::Writer for EngineHost<'_> {
    fn push(&self, request: git::Push<'_>) -> Result<git::PushResult, OrbitError> {
        let run_id = request.run_id();
        let env = self.authorize_git_push(run_id)?;
        git::publish_with(env, request, |attempt| {
            // Confirmation reads and backoff can outlive the running job.
            self.authorize_git_push(run_id)?;
            run_process(env, attempt, &NoSandbox)
        })
    }
}

impl git::IndexWriter for EngineHost<'_> {
    fn write_index(&self, request: git::IndexWrite<'_>) -> Result<(), OrbitError> {
        self.authorize_vcs_write("git_commit", None)?;
        request.execute(self.run_settings().execution.delivery_environment())
    }
}

impl git::Rewriter for EngineHost<'_> {
    fn rewrite(
        &self,
        request: git::RewriteRequest<'_>,
    ) -> Result<orbit_exec::git::Outcome<String>, OrbitError> {
        self.authorize_vcs_write("git_rebase", None)?;
        request.execute(self.run_settings().execution.delivery_environment())
    }
}

impl EngineHost<'_> {
    pub(in crate::adapter::engine_host) fn authorize_integration(
        &self,
        action: EngineDeterministicAction,
        run_id: Option<&str>,
    ) -> Result<(), OrbitError> {
        if !self.has_owner_checkout() {
            return Err(OrbitError::JobValidation(format!(
                "{} local integration requires an owner checkout",
                action.name()
            )));
        }
        self.authorize_vcs_write(action.name(), run_id)
    }
}

impl git::Integrator for EngineHost<'_> {
    fn integrate(
        &self,
        request: git::IntegrationRequest<'_>,
    ) -> Result<orbit_exec::git::Outcome<String>, OrbitError> {
        self.authorize_integration(request.action(), None)?;
        request.execute(self.run_settings().execution.delivery_environment())
    }
}
