//! Process inputs resolved from the startup snapshot when a host is composed.

use orbit_common::EnvSnapshot;
use orbit_common::env_vars;
use orbit_common::security::child_env::AGENT_SUBPROCESS_BASELINE_VARS;
use std::ffi::OsString;
use std::path::PathBuf;

/// Inputs consumed by the process supervisor, independent of the child's
/// environment.
pub const SUPERVISION_VARIABLES: &[&str] = &[
    env_vars::ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES,
    env_vars::ORBIT_STOPPED_DESCENDANT_THRESHOLD_MS,
];

/// Independent inputs for Git/GitHub operations and provider launches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecutionSettings {
    pub(crate) delivery: DeliverySettings,
    pub(crate) provider: EnvSnapshot,
    pub(crate) launcher: LauncherSettings,
}

impl ExecutionSettings {
    /// Project the process inputs each execution lane needs. Agent credentials
    /// and passthrough variables are resolved by the host's child policy.
    pub fn resolve(env: &EnvSnapshot) -> Self {
        Self {
            delivery: DeliverySettings::resolve(env),
            provider: project(
                env,
                SUPERVISION_VARIABLES.iter().copied().chain([
                    env_vars::HOME,
                    env_vars::USERPROFILE,
                    env_vars::CARGO_HOME,
                    env_vars::CLAUDE_CONFIG_DIR,
                    env_vars::CODEX_HOME,
                    env_vars::GROK_HOME,
                    env_vars::COPILOT_HOME,
                    env_vars::XDG_RUNTIME_DIR,
                    env_vars::XDG_CACHE_HOME,
                    env_vars::XDG_DATA_HOME,
                    env_vars::XDG_CONFIG_HOME,
                    env_vars::ORBIT_CLI_RUNNER_OUTPUT_CAPTURE_LIMIT_BYTES,
                    env_vars::USERNAME,
                ]),
            ),
            launcher: LauncherSettings::resolve(env),
        }
    }

    /// The inputs shared by the engine's and Core's Git and GitHub command
    /// adapters.
    pub fn delivery_environment(&self) -> &EnvSnapshot {
        self.delivery.command_inputs()
    }
}

/// Process inputs used by delivery operations. External entry points can
/// supply their own explicit snapshot through this interface.
pub trait VcsEnvironment: Send + Sync {
    /// Inputs to the allowlisted Git and GitHub launch policies.
    fn command_inputs(&self) -> &EnvSnapshot;

    /// The host supplies transport only while executing a bound forge operation.
    fn forge_transport(&self) -> Option<&dyn super::pr_observation::Transport> {
        None
    }

    /// Standalone callers retain the original JSON codec.
    fn decode_forge_response(&self, stdout: &str) -> serde_json::Result<serde_json::Value> {
        match self.forge_transport() {
            Some(transport) => transport.decode(stdout),
            None => serde_json::from_str(stdout),
        }
    }

    /// Find the shared Git directory under the native repository command policy.
    fn git_common_dir(
        &self,
        workspace: &std::path::Path,
    ) -> Result<PathBuf, orbit_common::OrbitError>;

    /// Run a bounded command under the native repository command policy.
    fn native_git_within(
        &self,
        workspace: &std::path::Path,
        args: &[&str],
        deadline: std::time::Duration,
    ) -> Result<orbit_common::fs::git::GitCommandOutput, orbit_common::OrbitError>;

    /// Retain the resolved launch inputs for work that outlives this borrow.
    fn delivery_settings(&self) -> DeliverySettings;
}

/// Resolved Git, GitHub and supervision inputs for a delivery.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliverySettings {
    commands: EnvSnapshot,
    native_git: orbit_common::fs::git::GitCommandEnvironment,
}

impl DeliverySettings {
    fn resolve(env: &EnvSnapshot) -> Self {
        Self {
            commands: delivery_environment(env),
            native_git: orbit_common::fs::git::GitCommandEnvironment::from_startup(env),
        }
    }

    pub(crate) fn command_inputs(&self) -> &EnvSnapshot {
        &self.commands
    }
}

impl VcsEnvironment for DeliverySettings {
    fn command_inputs(&self) -> &EnvSnapshot {
        self.command_inputs()
    }

    fn git_common_dir(
        &self,
        workspace: &std::path::Path,
    ) -> Result<PathBuf, orbit_common::OrbitError> {
        self.native_git.common_dir(workspace)
    }

    fn native_git_within(
        &self,
        workspace: &std::path::Path,
        args: &[&str],
        deadline: std::time::Duration,
    ) -> Result<orbit_common::fs::git::GitCommandOutput, orbit_common::OrbitError> {
        self.native_git.run_git_within(workspace, args, deadline)
    }

    fn delivery_settings(&self) -> DeliverySettings {
        self.clone()
    }
}

impl VcsEnvironment for EnvSnapshot {
    fn command_inputs(&self) -> &EnvSnapshot {
        self
    }

    fn git_common_dir(
        &self,
        workspace: &std::path::Path,
    ) -> Result<PathBuf, orbit_common::OrbitError> {
        orbit_common::fs::git::git_common_dir(self, workspace)
    }

    fn native_git_within(
        &self,
        workspace: &std::path::Path,
        args: &[&str],
        deadline: std::time::Duration,
    ) -> Result<orbit_common::fs::git::GitCommandOutput, orbit_common::OrbitError> {
        orbit_common::fs::git::run_git_within(self, workspace, args, deadline)
    }

    fn delivery_settings(&self) -> DeliverySettings {
        DeliverySettings::resolve(self)
    }
}

/// The OS-native paths used to resolve provider and Orbit executables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LauncherSettings {
    pub(crate) search_path: Option<OsString>,
    pub(crate) home: Option<PathBuf>,
    pub(crate) executable_extensions: Option<OsString>,
    pub(crate) orbit_binary: Option<OsString>,
}

impl LauncherSettings {
    pub(crate) fn resolve(env: &EnvSnapshot) -> Self {
        Self {
            search_path: env.path().map(ToOwned::to_owned),
            home: env.home().map(PathBuf::from),
            executable_extensions: env.pathext().map(ToOwned::to_owned),
            orbit_binary: env.orbit_bin().map(ToOwned::to_owned),
        }
    }
}

fn delivery_environment(env: &EnvSnapshot) -> EnvSnapshot {
    let fixed = AGENT_SUBPROCESS_BASELINE_VARS
        .iter()
        .chain(orbit_tools::github_auth::GH_ALLOWLIST)
        .chain(SUPERVISION_VARIABLES)
        .copied()
        .chain([
            env_vars::CARGO_HOME,
            env_vars::SSH_AUTH_SOCK,
            env_vars::ORBIT_ROOT,
            env_vars::ORBIT_WORKTREE_ROOT,
            env_vars::USERPROFILE,
            env_vars::ORBIT_TEST_SOURCE_ELAPSED_MS,
        ]);
    project(env, fixed)
}

fn project<'a>(env: &EnvSnapshot, names: impl IntoIterator<Item = &'a str>) -> EnvSnapshot {
    EnvSnapshot::from_vars(
        names
            .into_iter()
            .filter_map(|name| env.var(name).map(|value| (name, value))),
    )
    .inherit_github(env)
}
