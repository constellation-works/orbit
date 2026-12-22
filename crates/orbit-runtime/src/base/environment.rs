//! Environment-derived settings shared by runtime and application entry points.

use orbit_common::security::child_env::{
    AGENT_SUBPROCESS_BASELINE_VARS, MCP_MANAGED_BINDING_ENV_VARS,
};
use orbit_common::{Env, OrbitError, env_vars};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use super::Base;

/// Values fixed when the runtime opens, derived from its startup snapshot.
pub struct BaseEnvironment {
    /// PATH used to resolve configured host programs.
    pub search_path: Option<OsString>,
    /// Hostname recorded on mutation and dispatch audit events.
    pub hostname: Option<String>,
    /// Whether a managed agent context was declared.
    pub agent_context_declared: bool,
    /// Whether the resident had to rebuild its provider session.
    pub resident_continuity_rebuilt: bool,
    /// Explicit catalog search directories, with the legacy fallback.
    pub job_catalog_dirs: Option<String>,
    /// Inherited strict-containment directive.
    pub strict_worker_containment: Option<OsString>,
    /// Whether a test uses virtual time for pipeline waits.
    pub virtual_pipeline_wait: bool,
    /// Whether a test uses virtual time for pull request mergeability waits.
    pub virtual_mergeability_wait: bool,
    /// Override for forecast simulation time in fixtures.
    pub forecast_compute_budget: Option<std::time::Duration>,
    /// Override for the number of generated forecast items in fixtures.
    pub forecast_max_generated: Option<usize>,
    /// Run identity recorded on task mutation audit events.
    pub audit_run_id: Option<String>,
    /// Activity identity recorded on task mutation audit events.
    pub audit_activity_id: Option<String>,
    /// Step index recorded on task mutation audit events.
    pub audit_step_index: Option<i64>,
    cli_overrides: BTreeMap<String, String>,
    browser_kit_home: Option<PathBuf>,
    execution: orbit_engine::ExecutionSettings,
    validation_supervision: Env,
    config: orbit_config::ConfigReader,
    dispatch: Env,
    worker: Env,
    script: Env,
    script_launcher: Vec<(String, String)>,
    script_scope_launcher: Vec<(String, String)>,
    worker_scope_environment: std::sync::Arc<[(OsString, OsString)]>,
    /// Test synchronization directory for config writes.
    pub config_write_gate: Option<PathBuf>,
}

impl BaseEnvironment {
    pub(super) fn resolve(env: &Env) -> Self {
        const CLI_OVERRIDE_PREFIX: &str = "ORBIT_V2_CLI_";
        let cli_overrides = env
            .vars()
            .filter_map(|(name, _)| {
                let name = name.to_str()?;
                if cfg!(windows) {
                    Some(std::borrow::Cow::Owned(name.to_ascii_uppercase()))
                } else {
                    Some(std::borrow::Cow::Borrowed(name))
                }
            })
            .filter_map(|name| {
                let provider = name.strip_prefix(CLI_OVERRIDE_PREFIX)?;
                let value = env.var(&name)?.to_str()?.trim();
                (!value.is_empty()).then(|| (provider.to_owned(), value.to_owned()))
            })
            .collect();
        Self {
            search_path: env.path().map(ToOwned::to_owned),
            hostname: env
                .hostname()
                .and_then(OsStr::to_str)
                .map(ToOwned::to_owned),
            agent_context_declared: orbit_common::governance::authorization::agent_context_declared(
                env,
            ),
            resident_continuity_rebuilt: env
                .orbit_activity_resident_continuity()
                .and_then(OsStr::to_str)
                == Some("rebuilt"),
            job_catalog_dirs: env
                .orbit_job_dir()
                .and_then(OsStr::to_str)
                .or_else(|| env.orbit_v2_job_dir().and_then(OsStr::to_str))
                .map(ToOwned::to_owned),
            strict_worker_containment: env.orbit_worker_containment_strict().map(ToOwned::to_owned),
            virtual_pipeline_wait: env
                .var(env_vars::ORBIT_TEST_PIPELINE_WAIT_VIRTUAL)
                .and_then(OsStr::to_str)
                == Some("1"),
            virtual_mergeability_wait: env.var(env_vars::ORBIT_TEST_MERGEABILITY_WAIT)
                == Some(OsStr::new("virtual")),
            forecast_compute_budget: env
                .var(env_vars::ORBIT_TEST_FORECAST_COMPUTE_BUDGET_MS)
                .and_then(OsStr::to_str)
                .and_then(|value| value.parse().ok())
                .map(std::time::Duration::from_millis),
            forecast_max_generated: env
                .var(env_vars::ORBIT_TEST_FORECAST_MAX_GENERATED)
                .and_then(OsStr::to_str)
                .and_then(|value| value.parse().ok())
                .filter(|count| *count > 0),
            audit_run_id: env.orbit_run_id().and_then(non_empty_text),
            audit_activity_id: env.orbit_activity_id().and_then(non_empty_text),
            audit_step_index: env
                .orbit_step_index()
                .and_then(OsStr::to_str)
                .and_then(|value| value.parse().ok()),
            cli_overrides,
            browser_kit_home: orbit_common::fs::path::home_dir(env).ok(),
            execution: orbit_engine::ExecutionSettings::resolve(env),
            validation_supervision: Env::from_vars(
                orbit_engine::SUPERVISION_VARIABLES
                    .iter()
                    .filter_map(|&name| env.var(name).map(|value| (name, value))),
            )
            .inherit_github(env),
            config: orbit_config::ConfigReader::from_startup(env),
            dispatch: project(
                env,
                MCP_MANAGED_BINDING_ENV_VARS.iter().copied().chain([
                    env_vars::HOSTNAME,
                    env_vars::ORBIT_OPERATOR,
                    env_vars::ORBIT_TASK_ID,
                    env_vars::ORBIT_ACTIVITY_ID,
                    env_vars::ORBIT_STEP_INDEX,
                    env_vars::ORBIT_PLUGIN_CALLBACK,
                    env_vars::ORBIT_PLUGIN_CALLBACK_FD,
                ]),
            ),
            worker: project(
                env,
                AGENT_SUBPROCESS_BASELINE_VARS.iter().copied().chain([
                    env_vars::USERNAME,
                    env_vars::ORBIT_MANAGED_RUN_CONTEXT,
                    env_vars::ORBIT_RUN_ID,
                    env_vars::ORBIT_WORKER_CONTAINMENT_STRICT,
                    env_vars::XDG_RUNTIME_DIR,
                    env_vars::DBUS_SESSION_BUS_ADDRESS,
                    env_vars::LLVM_PROFILE_FILE,
                ]),
            ),
            script: project(
                env,
                AGENT_SUBPROCESS_BASELINE_VARS
                    .iter()
                    .copied()
                    .chain(orbit_engine::SUPERVISION_VARIABLES.iter().copied())
                    .chain([
                        env_vars::USERNAME,
                        env_vars::CARGO_HOME,
                        env_vars::USERPROFILE,
                        env_vars::ORBIT_WORKER_CONTAINMENT_STRICT,
                        env_vars::XDG_RUNTIME_DIR,
                        env_vars::DBUS_SESSION_BUS_ADDRESS,
                    ]),
            ),
            script_launcher: orbit_common::security::child_env::allowlisted_child_env(
                env,
                &[],
                &[],
            ),
            script_scope_launcher: orbit_common::security::child_env::allowlisted_child_env(
                env,
                &[],
                &[
                    env_vars::XDG_RUNTIME_DIR,
                    env_vars::DBUS_SESSION_BUS_ADDRESS,
                ],
            ),
            worker_scope_environment: env
                .vars()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
            config_write_gate: env
                .var(env_vars::ORBIT_TEST_CONFIG_WRITE_GATE)
                .map(PathBuf::from),
        }
    }

    /// The configured executable override for a provider, if set.
    pub fn cli_override(&self, provider: &str) -> Option<&str> {
        self.cli_overrides
            .get(&provider.to_ascii_uppercase())
            .map(String::as_str)
    }

    /// Environment inputs for Git and GitHub automation.
    pub fn delivery_environment(&self) -> &Env {
        self.execution.delivery_environment()
    }

    /// The process inputs given to the job engine.
    pub fn execution(&self) -> &orbit_engine::ExecutionSettings {
        &self.execution
    }

    /// The config reader bound to this runtime's environment defaults.
    pub fn config(&self) -> &orbit_config::ConfigReader {
        &self.config
    }

    /// Captured bindings used by tool admission and audit.
    pub fn tool_dispatch_environment(&self) -> &Env {
        &self.dispatch
    }

    /// Host-process inputs for the detached worker launcher and log setup.
    pub fn worker_launch_environment(&self) -> &Env {
        &self.worker
    }

    /// The native environment the trusted systemd user-scope probe receives.
    pub fn worker_scope_environment(&self) -> std::sync::Arc<[(OsString, OsString)]> {
        self.worker_scope_environment.clone()
    }

    /// The admitted script wrapper environment, with bus locators for scoped launches.
    pub fn script_launcher_environment(&self, scoped: bool) -> Vec<(String, String)> {
        if scoped {
            self.script_scope_launcher.clone()
        } else {
            self.script_launcher.clone()
        }
    }

    /// Host-process inputs for compiling and supervising a script sandbox.
    pub fn script_sandbox_environment(&self) -> &Env {
        &self.script
    }

    /// Host-process supervision inputs for a configured child command.
    pub fn validation_supervision(&self) -> &Env {
        &self.validation_supervision
    }
}

impl Base {
    /// Environment-derived settings admitted when this runtime was opened.
    pub fn environment(&self) -> &BaseEnvironment {
        &self.environment
    }

    pub(crate) fn browser_kit_layout(
        &self,
    ) -> Result<orbit_exec::browser_kit::KitLayout, OrbitError> {
        self.environment
            .browser_kit_home
            .as_deref()
            .map(orbit_exec::browser_kit::KitLayout::for_home)
            .ok_or_else(|| {
                OrbitError::WorkspaceError("cannot determine home directory".to_string())
            })
    }

    /// Resolve only the variables a script grant names, preserving the
    /// exact spelling used by that grant.
    pub fn script_grant_environment(&self, names: &[String]) -> Vec<(String, String)> {
        self.env
            .utf8_vars()
            .filter(|(name, _)| names.iter().any(|admitted| admitted == name))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    /// Run Git with the repository command policy captured at startup.
    pub fn run_repository_git_within(
        &self,
        workspace: &std::path::Path,
        args: &[&str],
        deadline: std::time::Duration,
    ) -> Result<orbit_common::fs::git::GitCommandOutput, OrbitError> {
        orbit_common::fs::git::run_git_within(&self.env, workspace, args, deadline)
    }

    /// Run an optional ref update under the repository's shared fetch lock.
    pub fn try_with_repository_fetch_lock<T, E>(
        &self,
        workspace: &std::path::Path,
        update: impl FnOnce() -> Result<T, E>,
    ) -> Result<Option<T>, E>
    where
        E: From<std::io::Error>,
    {
        orbit_common::fs::git::try_with_git_fetch_lock(&self.env, workspace, update)
    }

    /// The directory of the caller this runtime serves: the one
    /// [`Self::serving_caller`] recorded, otherwise this process's own.
    pub fn working_directory(&self) -> std::io::Result<PathBuf> {
        match &self.caller_working_directory {
            Some(directory) => Ok(directory.clone()),
            None => std::env::current_dir(),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_test_environment(&mut self, env: &Env) {
        self.env = env.clone();
        self.environment = std::sync::Arc::new(BaseEnvironment::resolve(env));
        self.store_host = super::StoreHost::of(env, &self.paths.global_dir);
    }

    /// This runtime as it serves one call for another process: `env`
    /// replaces the startup environment, and everything derived from it, the
    /// actor included, is resolved again; `working_directory` is the caller's
    /// directory. Paths, configuration, the opened stores and whose they
    /// are ([`Self::store_host`]) are unchanged.
    pub fn serving_caller(mut self, env: Env, working_directory: PathBuf) -> Self {
        self.environment = std::sync::Arc::new(BaseEnvironment::resolve(&env));
        self.set_actor(super::actor::ActorIdentity::from_env(&env));
        self.env = env;
        self.caller_working_directory = Some(working_directory);
        self
    }
}

fn non_empty_text(value: &OsStr) -> Option<String> {
    value
        .to_str()
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn project<'a>(env: &Env, names: impl IntoIterator<Item = &'a str>) -> Env {
    Env::from_vars(
        names
            .into_iter()
            .filter_map(|name| env.var(name).map(|value| (name, value))),
    )
    .inherit_github(env)
}
