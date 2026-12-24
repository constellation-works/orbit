//! Long-lived workspace runtime reuse and invalidation.

use orbit_cmd::registry_runtime::{RegisteredRuntimeStamp, ResolvedWorkspaceSelection};
use orbit_common::OrbitError;
use orbit_core::Core;
use orbit_types::plugin::InstalledPlugin;
use orbit_types::workspace::{Workspace, WorkspaceCheckout};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Tracing target and message emitted once per workspace runtime this process
/// opens.
///
/// Together they are the observable seam for "this server reuses what it
/// opens": the MCP integration test enables this target and counts the lines
/// across calls, so both strings are matched there literally.
pub(super) const RUNTIME_OPEN_LOG_TARGET: &str = "orbit.mcp.runtime";

pub(super) const OPENED_WORKSPACE_RUNTIME_LOG: &str = "opened a workspace runtime";

/// The runtimes this process has built, keyed by logical workspace ID.
///
/// The host keeps what it opens, but the
/// server used to drop each runtime at the end of the call that built it — so
/// every workspace-scoped call re-parsed the host identity, reopened the task
/// registry and all workspace stores, and started a fresh embed worker. An
/// entry is reused only while everything it was composed from still holds: the
/// registry records this call resolved, plus a [`RegisteredRuntimeStamp`] over
/// the files behind them and over both `config.toml` layers, so an edit to the
/// runtime configuration takes effect on the next call rather than at the next
/// server restart.
///
/// Writable opens and observation opens stay in separate maps. An observation
/// runtime does not reconcile stale runs or repair tasks; publishing it into
/// the writable map would make a later ordinary tool skip that reconciliation.
///
/// Where another process owns the stores (beside a run's broker, or below a
/// confined plugin backend) nothing is kept: every open there is write-free,
/// and a write-free view does not see what that host commits later, so each
/// call opens its own.
pub(super) struct WorkspaceRuntimeCache {
    reopen_per_call: bool,
    writable: Mutex<HashMap<String, CachedRuntime>>,
    observation: Mutex<HashMap<String, CachedRuntime>>,
}

impl WorkspaceRuntimeCache {
    /// An empty cache for a server running with `env` over `global_root`.
    pub(super) fn for_host(env: &orbit_common::EnvSnapshot, global_root: &Path) -> Self {
        Self {
            reopen_per_call: orbit_core::app::workspace::StoreHost::of(env, global_root).is_some(),
            writable: Mutex::new(HashMap::new()),
            observation: Mutex::new(HashMap::new()),
        }
    }

    /// Reuse the writable runtime already built for `selected`, or build one
    /// and keep it.
    ///
    /// `build` runs outside the cache lock: opening stores blocks on I/O, and
    /// two concurrent builds for the same facts are interchangeable.
    pub(super) fn resolve(
        &self,
        global_root: &Path,
        selected: &ResolvedWorkspaceSelection,
        host_plugins: Vec<InstalledPlugin>,
        build: impl FnOnce() -> Result<Core, OrbitError>,
    ) -> Result<Arc<Core>, OrbitError> {
        resolve_kind(
            self.reopen_per_call,
            &self.writable,
            global_root,
            selected,
            host_plugins,
            build,
        )
    }

    /// Reuse the observation core already built for `selected`, or build
    /// one and keep it. Never consults or publishes the writable map.
    pub(super) fn resolve_observation(
        &self,
        global_root: &Path,
        selected: &ResolvedWorkspaceSelection,
        host_plugins: Vec<InstalledPlugin>,
        build: impl FnOnce() -> Result<Core, OrbitError>,
    ) -> Result<Arc<Core>, OrbitError> {
        resolve_kind(
            self.reopen_per_call,
            &self.observation,
            global_root,
            selected,
            host_plugins,
            build,
        )
    }
}

/// One built workspace core together with the facts it was composed from.
struct CachedRuntime {
    workspace: Workspace,
    checkout: WorkspaceCheckout,
    stamp: RegisteredRuntimeStamp,
    value: Arc<Core>,
}

impl CachedRuntime {
    /// `ResolvedWorkspaceSelection::local_root` is deliberately not compared:
    /// the writable open and the observation open both compose against the
    /// registered checkout's own `.orbit` for both roots, so a selection that
    /// differs only there yields the same runtime.
    fn matches(
        &self,
        selected: &ResolvedWorkspaceSelection,
        stamp: &RegisteredRuntimeStamp,
    ) -> bool {
        self.workspace == selected.workspace
            && self.checkout == selected.checkout
            && self.stamp == *stamp
    }
}

fn resolve_kind(
    reopen_per_call: bool,
    entries: &Mutex<HashMap<String, CachedRuntime>>,
    global_root: &Path,
    selected: &ResolvedWorkspaceSelection,
    host_plugins: Vec<InstalledPlugin>,
    build: impl FnOnce() -> Result<Core, OrbitError>,
) -> Result<Arc<Core>, OrbitError> {
    // A write-free view opened beside a run's broker reads only what the
    // run's host had committed when it opened, so each call opens its own.
    if reopen_per_call {
        return build().map(Arc::new);
    }
    let stamp = RegisteredRuntimeStamp::read_with_host_plugins(
        global_root,
        &selected.checkout,
        host_plugins,
    );
    if let Some(value) = reusable(entries, selected, &stamp) {
        return Ok(value);
    }
    let value = Arc::new(build()?);
    let mut guard = lock(entries);
    // A racing call may have published an equivalent entry while this one
    // built; prefer the published runtime so the session converges on one.
    if let Some(published) = guard
        .get(&selected.workspace.id)
        .filter(|cached| cached.matches(selected, &stamp))
    {
        return Ok(Arc::clone(&published.value));
    }
    // Otherwise this build becomes the entry, replacing whatever stale one
    // a rebind or an edited registry left behind for this workspace.
    guard.insert(
        selected.workspace.id.clone(),
        CachedRuntime {
            workspace: selected.workspace.clone(),
            checkout: selected.checkout.clone(),
            stamp,
            value: Arc::clone(&value),
        },
    );
    Ok(value)
}

/// The cached runtime for this selection iff every fact it was built from
/// is unchanged. A mismatch reports absent, so the caller rebuilds.
fn reusable(
    entries: &Mutex<HashMap<String, CachedRuntime>>,
    selected: &ResolvedWorkspaceSelection,
    stamp: &RegisteredRuntimeStamp,
) -> Option<Arc<Core>> {
    lock(entries)
        .get(&selected.workspace.id)
        .filter(|cached| cached.matches(selected, stamp))
        .map(|cached| Arc::clone(&cached.value))
}

/// Poisoning is recoverable here: the map is an idempotent build cache, so
/// a panic in another call cannot leave it logically inconsistent.
fn lock(
    entries: &Mutex<HashMap<String, CachedRuntime>>,
) -> MutexGuard<'_, HashMap<String, CachedRuntime>> {
    entries.lock().unwrap_or_else(PoisonError::into_inner)
}
