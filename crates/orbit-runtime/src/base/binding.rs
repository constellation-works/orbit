//! The registry-neutral workspace binding a runtime is constructed with.

use orbit_common::OrbitError;
use orbit_store::workspace_id_for_orbit_dir;
use orbit_types::workflow::{ShipMode, resolved_ship_mode};
use orbit_types::workspace::{Workspace, WorkspaceCheckout, WorkspaceCheckoutRole};
use std::path::{Path, PathBuf};

/// Job-run partition used when an explicit `--root` data directory is opened
/// without a selected checkout. Never written to `config.yaml` and never
/// inserted as a `workspace_checkout_bindings` row.
///
/// Public because it is the one partition id no registry ever claims: host
/// maintenance that decides whether a task-store partition is orphaned must
/// recognize it rather than delete the tasks every `--root` write lands in
/// [ORB-12119].
///
/// A write-free read from an unregistered checkout has no partition and is
/// refused: it must not observe this shared id, which an unrelated explicit
/// `--root` data directory writes to [ORB-19676].
pub const UNBOUND_DATA_DIR_PARTITION_ID: &str = "ws_unbound-data-dir";

/// Registry-neutral metadata supplied by a higher-level workspace catalog.
///
/// `orbit-core` can construct a runtime without this binding for standalone
/// compatibility. Multi-host composition supplies it explicitly so runtime
/// path and ship-mode decisions do not have to reopen a registry owned by a
/// higher feature crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRuntimeBinding {
    /// Logical catalog ID (`ws_*`). Nested managed CLI/MCP calls use this
    /// selector instead of rediscovering ownership from a linked-worktree cwd.
    pub logical_workspace_id: String,
    /// Task-store partition id: the checkout identity from
    /// `.orbit/config.yaml` that the task registry partitions task bundles by
    /// (`workspace_bindings.workspace_id`). A different namespace from
    /// `logical_workspace_id` above, which the workspace registry mints, and
    /// the two genuinely differ for any checkout bound before `workspace init`
    /// supplied an id (L-0098).
    pub task_partition_id: String,
    /// Registered owner of the logical workspace. Automation resolves the
    /// default owner of a delivery definition from it, so an unambiguously
    /// owned workspace needs no redundant per-definition configuration.
    /// Absent on standalone registries that predate machine identity.
    pub owner_machine_id: Option<String>,
    /// This machine's role for the selected checkout, when it came from the
    /// workspace registry. Core uses it to keep replica control writes local.
    pub checkout_role: Option<WorkspaceCheckoutRole>,
    pub repo_root: PathBuf,
    pub ship_mode: ShipMode,
    /// Registered integration branch; absent for standalone runtimes.
    pub base_branch: Option<String>,
}

/// Build the neutral Core binding for one registered local checkout.
pub fn workspace_runtime_binding(
    workspace: &Workspace,
    checkout: &WorkspaceCheckout,
) -> Result<WorkspaceRuntimeBinding, OrbitError> {
    Ok(WorkspaceRuntimeBinding {
        logical_workspace_id: workspace.id.clone(),
        task_partition_id: workspace_id_for_orbit_dir(&checkout.orbit_dir)?,
        owner_machine_id: workspace.owner_machine_id.clone(),
        checkout_role: checkout.role,
        repo_root: checkout.repo_root.clone(),
        ship_mode: resolved_ship_mode(workspace),
        base_branch: Some(workspace.base_branch.clone()),
    })
}

/// A shared explicit root's compatibility config names only its first
/// workspace. The selected logical binding is authoritative there; ordinary
/// checkout roots retain their persisted partition identity.
pub(crate) fn selected_explicit_root_workspace_id<'a>(
    global_root: &Path,
    orbit_dir: &Path,
    binding: Option<&'a WorkspaceRuntimeBinding>,
) -> Option<&'a str> {
    binding
        .filter(|_| is_explicit_data_dir(global_root, orbit_dir))
        .map(|binding| binding.logical_workspace_id.as_str())
}

pub fn is_explicit_data_dir(global_root: &Path, orbit_dir: &Path) -> bool {
    if global_root == orbit_dir {
        return true;
    }
    match (
        std::fs::canonicalize(global_root),
        std::fs::canonicalize(orbit_dir),
    ) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Refusal when an observation runs inside a checkout that is not registered
/// in this host's workspace or task registry.
pub fn unregistered_workspace_error(repo_root: &Path) -> OrbitError {
    OrbitError::WorkspaceError(format!(
        "current directory is not inside a registered workspace ({}); run `orbit workspace init` first or pass `--workspace <name>` or `--root <path/to/.orbit>`",
        repo_root.display()
    ))
}
