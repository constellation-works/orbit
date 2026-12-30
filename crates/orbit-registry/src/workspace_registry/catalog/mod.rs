//! Versioned logical workspace catalog and machine-local checkout bindings.

mod listing;
mod lookup;
mod mutations;
mod validation;

pub use listing::{
    WorkspaceListProjection, WorkspaceListRow, WorkspaceListSelection,
    project_workspace_for_discovery, workspace_list_rows,
};
pub use lookup::{
    ResolvedLogicalWorkspace, WorkspaceSelectorMatch, find_checkout_by_id, find_checkout_by_path,
    find_workspace, find_workspace_by_id, find_workspace_by_path, find_workspace_for_selector,
    find_workspace_with_forward, local_workspaces, match_workspace_selector,
    resolve_logical_workspace, resolve_logical_workspace_with_forward, workspace_forward_warning,
};
pub use mutations::{
    WorkspaceRename, WorkspaceShipModeRebind, WorkspaceSourceRemoteRebind, assign_checkout_role,
    rebind_workspace_ship_mode_by_id, rebind_workspace_source_remote_by_id,
    reconcile_workspace_source_remote, register_checkout, register_workspace, remove_workspace,
    rename_workspace, sync_replica_workspace_name, validate_workspace_name,
};
pub use validation::{parse_workspace_registry, validate_workspace_registry, validate_workspaces};

/// Machine identity facts used while validating a local registry file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceRegistryMachineContext {
    pub machine_id: Option<String>,
}
