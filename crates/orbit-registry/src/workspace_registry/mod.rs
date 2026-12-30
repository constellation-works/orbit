//! Logical workspace catalog and machine-local persistence.

mod catalog;
mod io;
mod publication;

pub use catalog::{
    ResolvedLogicalWorkspace, WorkspaceListProjection, WorkspaceListRow, WorkspaceListSelection,
    WorkspaceRegistryMachineContext, WorkspaceRename, WorkspaceSelectorMatch,
    WorkspaceShipModeRebind, WorkspaceSourceRemoteRebind, assign_checkout_role,
    find_checkout_by_id, find_checkout_by_path, find_workspace, find_workspace_by_id,
    find_workspace_by_path, find_workspace_for_selector, find_workspace_with_forward,
    local_workspaces, match_workspace_selector, parse_workspace_registry,
    project_workspace_for_discovery, rebind_workspace_ship_mode_by_id,
    rebind_workspace_source_remote_by_id, reconcile_workspace_source_remote, register_checkout,
    register_workspace, remove_workspace, rename_workspace, resolve_logical_workspace,
    resolve_logical_workspace_with_forward, sync_replica_workspace_name, validate_workspace_name,
    validate_workspace_registry, validate_workspaces, workspace_forward_warning,
    workspace_list_rows,
};
#[cfg(test)]
pub(crate) use io::load_registry_from_with_context_and_writer;
pub use io::{
    ReadOnlyRegistryLoad, WorkspaceValidationMode, global_orbit_dir, load_registry,
    load_registry_from, load_registry_from_read_only, load_registry_from_with_machine,
    load_validated_registry_from, load_validated_registry_from_with_machine,
    registry_file_fingerprint, registry_path, registry_path_for, save_registry_to,
    with_registry_lock,
};
pub use publication::{
    bind_publication, bind_publication_by_id, find_publication_binding_by_id,
    rebind_publication_by_id, record_publication_success_by_id, unbind_publication_by_id,
};
