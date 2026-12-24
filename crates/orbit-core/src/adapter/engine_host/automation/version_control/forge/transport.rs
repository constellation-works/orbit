//! One operation, with a stable quota class through every provider attempt.

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_engine::{DeliverySettings, VcsEnvironment, pr};
use orbit_exec::{ExecRequest, ExecutionResult};
use orbit_tools::github_quota::{self, GithubCaller};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) struct Forge<'a> {
    env: &'a EnvSnapshot,
    caller: GithubCaller,
}

impl<'a> Forge<'a> {
    pub(super) fn new(env: &'a EnvSnapshot, operation: &str, input: &Value) -> Self {
        let caller = if pr::spends_delivery_reserve(operation, input) {
            GithubCaller::DeliveryMutation
        } else {
            GithubCaller::Delivery
        };
        Self { env, caller }
    }
}

impl pr::Transport for Forge<'_> {
    fn send(
        &self,
        request: &ExecRequest,
        budget: Option<pr::Budget<'_>>,
    ) -> Result<ExecutionResult, OrbitError> {
        match budget {
            None => github_quota::run_gh_request(self.env, self.caller, request),
            Some(budget) => github_quota::run_gh_request_within(
                self.env,
                self.caller,
                request,
                budget.started,
                budget.timeout_ms,
                budget.remaining,
            ),
        }
    }

    fn decode(&self, stdout: &str) -> serde_json::Result<Value> {
        serde_json::from_str(stdout)
    }
}

impl VcsEnvironment for Forge<'_> {
    fn command_inputs(&self) -> &EnvSnapshot {
        self.env
    }

    fn forge_transport(&self) -> Option<&dyn pr::Transport> {
        Some(self)
    }

    fn git_common_dir(&self, workspace: &Path) -> Result<PathBuf, OrbitError> {
        VcsEnvironment::git_common_dir(self.env, workspace)
    }

    fn native_git_within(
        &self,
        workspace: &Path,
        args: &[&str],
        deadline: Duration,
    ) -> Result<orbit_common::fs::git::GitCommandOutput, OrbitError> {
        self.env.native_git_within(workspace, args, deadline)
    }

    fn delivery_settings(&self) -> DeliverySettings {
        self.env.delivery_settings()
    }
}
