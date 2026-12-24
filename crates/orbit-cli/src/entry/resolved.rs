//! What the entry resolves once from the captured `EnvSnapshot`, then hands to the
//! commands: the global and generation roots, the worker invocation, the
//! actor and the managed workspace selector.
//!
//! The roots are plain path arithmetic over the `EnvSnapshot` and `--root`, so they are
//! resolved eagerly and a failure is kept until a command asks for the root.
//! The worker invocation may wait on its protected record, so composition
//! reads it on the first ask and never again, and routes the workspace a
//! command opens from it. Nothing here is a static: the value lives in `run`
//! and is borrowed by the invocation value (`DispatchContext`).

use orbit_cmd::registry_runtime::{PreOpenRoute, PreOpenWorkerBinding, replay_refusal};
use orbit_common::EnvSnapshot;
use orbit_common::OrbitError;
use orbit_core::app::audit::ActorIdentity;
use orbit_types::tool::WorkerInvocation;
use std::path::{Path, PathBuf};

/// The values the entry resolves from the `EnvSnapshot` for one invocation.
pub(crate) struct Resolved {
    global_root: Result<PathBuf, OrbitError>,
    generation_root: Result<PathBuf, OrbitError>,
    process_generation_root: Result<PathBuf, OrbitError>,
    global_orbit_dir: Result<PathBuf, OrbitError>,
    worker_binding: PreOpenWorkerBinding,
    actor: ActorIdentity,
    managed_workspace: Option<String>,
}

impl Resolved {
    /// Resolve the roots, the actor and the managed workspace selector. `root`
    /// is the global `--root` override.
    pub(crate) fn resolve(env: &EnvSnapshot, root: Option<&Path>) -> Self {
        Self {
            global_root: global_root(env),
            generation_root: generation_root(env, root),
            process_generation_root: orbit_core::app::workspace::resolve_process_generation_root(
                env, root,
            ),
            global_orbit_dir: orbit_common::fs::path::global_orbit_dir(env),
            worker_binding: PreOpenWorkerBinding::default(),
            actor: ActorIdentity::from_env(env),
            managed_workspace: orbit_core::app::workspace::managed_workspace_selector_from_env(env),
        }
    }

    /// The host-global Orbit root (`~/.orbit`, or the managed run's registry root).
    pub(crate) fn global_root(&self) -> Result<&Path, OrbitError> {
        self.global_root.as_deref().map_err(replay_refusal)
    }

    /// The invoking user's `~/.orbit`, even when a managed run relocates the
    /// registry root.
    pub(crate) fn global_orbit_dir(&self) -> Result<&Path, OrbitError> {
        self.global_orbit_dir.as_deref().map_err(replay_refusal)
    }

    /// The root `--root`, `ORBIT_ROOT` or the global root selects.
    pub(crate) fn generation_root(&self) -> Result<&Path, OrbitError> {
        self.generation_root.as_deref().map_err(replay_refusal)
    }

    /// The root this process pins its executable generation to: the generation
    /// root, except for a managed macOS child, which joins its parent's registry.
    pub(crate) fn process_generation_root(&self) -> Result<&Path, OrbitError> {
        self.process_generation_root
            .as_deref()
            .map_err(replay_refusal)
    }

    /// The process's worker binding, restored from the host's protected
    /// invocation record in the global root on the first ask.
    pub(crate) fn worker_binding(
        &self,
        env: &EnvSnapshot,
    ) -> Result<Option<&WorkerInvocation>, OrbitError> {
        self.worker_binding.in_global_root(env, self.global_root())
    }

    /// The worker binding as the MCP server reads it: from the record in the
    /// generation root, which `--root` and `ORBIT_ROOT` move.
    pub(crate) fn worker_binding_in_generation_root(
        &self,
        env: &EnvSnapshot,
    ) -> Result<Option<&WorkerInvocation>, OrbitError> {
        self.worker_binding
            .in_generation_root(env, self.generation_root())
    }

    /// The workspace a command opens: the claimed-owner route for a claimed
    /// worker's owner call, otherwise `selection`. Composition reads the
    /// worker binding and decides.
    pub(crate) fn route<'a>(
        &self,
        env: &EnvSnapshot,
        claimed_owner_call: bool,
        selection: Option<&'a str>,
    ) -> Result<PreOpenRoute<'a>, OrbitError> {
        self.worker_binding
            .route(env, self.global_root(), claimed_owner_call, selection)
    }

    /// The actor this process acts as.
    pub(crate) fn actor(&self) -> &ActorIdentity {
        &self.actor
    }

    /// The workspace a managed run binds its commands to, when it is one.
    pub(crate) fn managed_workspace(&self) -> Option<&str> {
        self.managed_workspace.as_deref()
    }
}

/// The host-global Orbit root for `env`.
pub(super) fn global_root(env: &EnvSnapshot) -> Result<PathBuf, OrbitError> {
    orbit_core::app::workspace::resolve_global_root(env)
}

/// The Orbit root `root` (`--root`) or `env` selects.
pub(super) fn generation_root(
    env: &EnvSnapshot,
    root: Option<&Path>,
) -> Result<PathBuf, OrbitError> {
    orbit_core::app::workspace::resolve_generation_root(env, root)
}
