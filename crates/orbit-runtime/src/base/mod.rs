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
pub mod event;
mod identity;
pub mod managed_env;
mod mutation;
pub mod path;
pub mod policy;
pub mod role;

use orbit_config::{CodexExecutionPolicy, ExecutionEnvPolicy, PersistenceConfig};
use orbit_policy::PolicyEngine;
use orbit_types::tool::AgentSessionMetadata;
use orbit_types::workspace::WorkspacePaths;
use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use self::actor::ActorIdentity;
use self::binding::WorkspaceRuntimeBinding;
use self::config::OrbitRuntimeSettings;
use self::policy::OrbitPolicyContext;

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
    /// Data the registry-owning composition layer already loaded while opening
    /// this runtime. Opaque here: the runtime does not inspect it and does not
    /// load config to refill it. Composition downcasts its own snapshot.
    pub(crate) composition_snapshot: Option<Arc<dyn Any + Send + Sync>>,
    /// The observation clock for deterministic CI-failure filing. `None` is
    /// the current UTC time.
    pub(crate) ci_failure_time: Option<chrono::DateTime<chrono::Utc>>,
    /// The repository this checkout delivers to, or why it could not be
    /// read, remembered after the first read. Clones of one runtime share it.
    delivery_repository: Arc<std::sync::OnceLock<Result<String, String>>>,
    /// Keeps an in-memory runtime's roots alive. Declared last so every path
    /// above is dropped before the directory is removed.
    _temp_dir: Option<Arc<tempfile::TempDir>>,
}

impl Base {
    /// A base as a runtime opens it: this binary's host OS, an empty event
    /// log and nothing yet supplied by composition.
    pub(crate) fn new(
        paths: WorkspacePaths,
        policy: OrbitPolicyContext,
        settings: OrbitRuntimeSettings,
        config_loader: RuntimeConfigLoader,
        workspace_binding: Option<Arc<WorkspaceRuntimeBinding>>,
        worker_invocation: Option<Arc<orbit_types::tool::WorkerInvocation>>,
        temp_dir: Option<Arc<tempfile::TempDir>>,
    ) -> Self {
        let role = role::Role::resolve(workspace_binding.as_deref(), worker_invocation);
        Self {
            paths,
            policy,
            settings,
            config_loader,
            event_log: event::EventLog::default(),
            host_os: orbit_types::task::HostOs::current(),
            registered_host_oses: Vec::new(),
            workspace_binding,
            role,
            workspace_explicitly_selected: false,
            opened_registered_workspace: None,
            unregistered_write_owner: None,
            native_record_session: None,
            workspace_forward_warning: None,
            composition_snapshot: None,
            ci_failure_time: None,
            delivery_repository: Arc::default(),
            _temp_dir: temp_dir,
        }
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
        &self.settings.persistence
    }

    pub fn actor(&self) -> &ActorIdentity {
        &self.settings.actor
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

    /// Replace the role a kernel builder re-resolved. Reached only through
    /// the stores layer, which chooses its task route again for the new role.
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
    pub(crate) fn install_execution_env_policy(&mut self, policy: ExecutionEnvPolicy) {
        self.policy.execution_env_policy = policy;
    }

    pub(crate) fn set_actor(&mut self, actor: ActorIdentity) {
        self.settings.actor = actor;
    }
}
