//! [`Base`]: what every operation has — the resolved configuration, the
//! paths, the actor, the clock, the event log, the host OS, the workspace
//! this process was opened for, and the process's role.
//!
//! The lowest of the four runtime layers. It holds no store and nothing that
//! belongs to one machine's work or one run.

mod accessors;
pub mod actor;
pub mod binding;
pub mod config;
mod environment;
pub mod event;
mod identity;
pub mod managed_env;
mod mutation;
mod open;
pub mod path;
pub mod policy;
pub mod role;
mod store_host;
mod validation_warning;

use orbit_config::{CodexExecutionPolicy, ExecutionEnvPolicy, PersistenceConfig};
use orbit_policy::PolicyEngine;
use orbit_types::tool::{AgentSessionMetadata, McpCapability, ToolSessionContext};
use orbit_types::workspace::WorkspacePaths;
use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use self::actor::ActorIdentity;
use self::binding::WorkspaceRuntimeBinding;
use self::config::OrbitRuntimeSettings;
use self::policy::OrbitPolicyContext;

pub use environment::BaseEnvironment;
pub use open::OrbitRuntimeRoots;
pub use store_host::StoreHost;

/// The confinement observation for every runtime a fixture process opens, for
/// a server that opens its runtimes itself.
#[cfg(any(test, feature = "test-support"))]
static FIXTURE_PROCESS_CONFINEMENT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

#[cfg(test)]
mod tests;

/// Configuration reload supplied by the composition root. Runtime policy
/// refreshes may call it after config files change, but runtime never opens
/// config layers itself.
pub type RuntimeConfigLoader =
    Arc<dyn Fn() -> Result<orbit_config::ResolvedConfig, orbit_common::OrbitError> + Send + Sync>;

/// The layer every operation runs against.
#[derive(Clone)]
pub struct Base {
    pub(crate) paths: WorkspacePaths,
    pub(crate) policy: OrbitPolicyContext,
    /// The admitted settings, which carry the actor.
    pub(crate) settings: OrbitRuntimeSettings,
    env: orbit_common::Env,
    environment: Arc<BaseEnvironment>,
    /// The process that owns this runtime's stores when this one does not,
    /// decided once at open: a session that ends later does not hand the
    /// stores back to this process.
    store_host: Option<StoreHost>,
    pub(crate) plugins: Arc<std::collections::BTreeMap<String, serde_json::Value>>,
    pub(crate) plugin_enablement: Arc<std::collections::BTreeMap<String, bool>>,
    pub(crate) config_loader: RuntimeConfigLoader,
    pub(crate) event_log: event::EventLog,
    /// The operating system admission matches a task's `os:` tags against.
    /// This binary's own by default; a fixture composes another so one process
    /// can stand in for a host of each OS.
    pub(crate) host_os: Option<orbit_types::task::HostOs>,
    /// Registered remote hosts by machine id with their recorded operating
    /// system, supplied by the registry-owning composition layer.
    /// Registration alone does not make a host serve this workspace: a
    /// registered host counts for creation-time complexity draws only when
    /// this workspace's own claim records show it pulled work recently (see
    /// `serving_host_oses`). Admission and activity draws keep checking
    /// only `host_os`. Empty on a standalone runtime, which then
    /// draws exactly as a single-host owner always has.
    pub(crate) registered_host_oses: Vec<(String, orbit_types::task::HostOs)>,
    pub(crate) workspace_binding: Option<Arc<WorkspaceRuntimeBinding>>,
    /// What kind of process this runtime serves, resolved once at open from the
    /// workspace binding and the worker invocation.
    role: role::Role,
    /// The workspace was named by an explicit selector rather than discovered
    /// from the caller's working directory. Supplied by the composition layer
    /// that resolved the selector; never inferred by the runtime.
    pub(crate) workspace_explicitly_selected: bool,
    /// Registry identity `(id, name)` of this runtime's checkout, resolved
    /// from the `workspaces.json` the registry-owning layer loaded for this
    /// open. The outer `None` means the open carried no registry; the inner
    /// `None` is a recorded miss (an unregistered checkout).
    pub(crate) opened_registered_workspace: Option<Option<(String, String)>>,
    pub(crate) unregistered_write_owner: Option<String>,
    /// Native CLI session identifier and attribution supplied by composition.
    pub(crate) native_record_session: Option<Arc<(String, AgentSessionMetadata)>>,
    /// Warning text when this runtime was opened via a retired workspace name
    /// that forwarded to the workspace's current name.
    pub(crate) workspace_forward_warning: Option<String>,
    pub(crate) pending_migration_warning: Option<String>,
    /// Data the registry-owning composition layer already loaded while opening
    /// this runtime. Opaque here: the runtime does not inspect it and does not
    /// load config to refill it. Composition downcasts its own snapshot.
    pub(crate) composition_snapshot: Option<Arc<dyn Any + Send + Sync>>,
    /// The observation clock for deterministic CI-failure filing. `None` is
    /// the current UTC time.
    pub(crate) ci_failure_time: Option<chrono::DateTime<chrono::Utc>>,
    /// The directory of the caller this runtime serves one call for, when
    /// that caller is another, confined process. `None` is this process's own.
    caller_working_directory: Option<std::path::PathBuf>,
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fixture_confinement: Option<bool>,
    /// The repository this checkout delivers to, or why it could not be
    /// read, remembered after the first read. Clones of one runtime share it.
    delivery_repository: Arc<std::sync::OnceLock<Result<String, String>>>,
    /// Keeps an in-memory runtime's roots alive. Declared last so every path
    /// above is dropped before the directory is removed.
    _temp_dir: Option<Arc<tempfile::TempDir>>,
}

impl Base {
    /// Supply that observation for the rest of this process. The first call
    /// wins.
    #[cfg(any(test, feature = "test-support"))]
    pub fn install_fixture_process_confinement(confined: bool) {
        let _ = FIXTURE_PROCESS_CONFINEMENT.set(confined);
    }

    pub fn with_coordination_write_owner(mut self, owner: Option<String>) -> Self {
        self.role = self
            .role
            .with_replica_owner_override(self.workspace_binding.as_deref(), owner);
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_ci_failure_time(mut self, now: chrono::DateTime<chrono::Utc>) -> Self {
        self.ci_failure_time = Some(now);
        self
    }

    /// Whether the decision is made for a confined caller. A base serving a
    /// brokered caller ([`Base::serving_caller`]) always is, though the host
    /// process running the call is not. Only test fixtures supply a
    /// confinement observation.
    pub fn decision_process_confined(&self) -> bool {
        if self.caller_working_directory.is_some() {
            return true;
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(value) = self
            .fixture_confinement
            .or_else(|| FIXTURE_PROCESS_CONFINEMENT.get().copied())
        {
            return value;
        }
        orbit_common::governance::authorization::process_is_confined()
    }

    /// Whether a task write made under `session` in this process is an
    /// operator's: its caller is positively known to hold operator capability
    /// and is not confined.
    ///
    /// The capability comes from the resolution governed operations use, so a
    /// write that names nobody is nobody's. A call this process makes for
    /// someone else, a sandboxed worker or a plugin backend, counts as
    /// confined although this process is not.
    pub fn is_operator_write(&self, session: &ToolSessionContext) -> bool {
        !self.decision_process_confined()
            && !orbit_tools::plugin::answering_host_routed_callback()
            && policy::resolved_caller_capabilities(&self.env, session)
                .contains(&McpCapability::Operator)
    }

    /// The repository this checkout delivers to, read with `read` the first
    /// time and remembered, failure included.
    pub fn delivery_repository(
        &self,
        read: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String> {
        self.delivery_repository.get_or_init(read).clone()
    }

    /// The process's role, resolved once when this base was built.
    pub fn role(&self) -> &role::Role {
        &self.role
    }

    /// The shared `.orbit/` data directory.
    pub fn shared_root(&self) -> PathBuf {
        self.paths.orbit_dir.clone()
    }

    /// The worktree-local `.orbit/` data directory.
    pub fn local_root(&self) -> PathBuf {
        self.paths.local_dir.clone()
    }

    /// The global `~/.orbit/` directory.
    pub fn global_root(&self) -> PathBuf {
        self.paths.global_dir.clone()
    }

    /// The resolved workspace paths.
    pub fn paths(&self) -> &WorkspacePaths {
        &self.paths
    }

    pub fn execution_env_policy(&self) -> &ExecutionEnvPolicy {
        &self.policy.execution_env_policy
    }

    pub fn codex_execution_policy(&self) -> &CodexExecutionPolicy {
        &self.policy.codex_execution_policy
    }

    /// Where this workspace's state is persisted.
    pub fn persistence(&self) -> &PersistenceConfig {
        &self.settings.host.persistence
    }

    pub fn actor(&self) -> &ActorIdentity {
        &self.settings.host.actor
    }

    /// The admitted settings.
    pub fn settings(&self) -> &OrbitRuntimeSettings {
        &self.settings
    }

    /// The shared `.orbit/` data directory, borrowed.
    pub(crate) fn shared_root_path(&self) -> &Path {
        &self.paths.orbit_dir
    }

    /// The global `~/.orbit/` directory, borrowed.
    pub(crate) fn global_root_path(&self) -> &Path {
        &self.paths.global_dir
    }

    pub(crate) fn policy(&self) -> &PolicyEngine {
        &self.policy.policy
    }

    pub(crate) fn set_role(&mut self, role: role::Role) {
        self.role = role;
    }

    pub(crate) fn apply_child_env_defaults(&mut self, defaults: &[(String, String)]) {
        self.policy.execution_env_policy = self
            .policy
            .execution_env_policy
            .clone()
            .with_defaults(defaults);
    }

    /// Replace the child-environment policy. The process environment is unchanged.
    pub fn install_execution_env_policy(&mut self, policy: ExecutionEnvPolicy) {
        self.policy.execution_env_policy = policy;
    }

    pub(crate) fn set_actor(&mut self, actor: ActorIdentity) {
        self.settings.host.actor = actor;
    }

    /// Resolve the owner role before opening the task route.
    pub fn without_worker_routing(mut self) -> Self {
        self.role = role::Role::resolve(self.workspace_binding.as_deref(), None);
        self
    }
}
