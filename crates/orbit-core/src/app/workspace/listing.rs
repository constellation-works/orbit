//! The host-scoped workspace listing the CLI, the dashboard and the MCP hosts
//! (direct and federated destination) share.
//!
//! A listing only reads: it validates checkout status in memory and never
//! persists a schema migration or a status change. Repair and registration
//! keep their own explicit writes.

use orbit_common::OrbitError;
use orbit_registry::workspace_registry::{self, WorkspaceValidationMode};
use orbit_types::workspace::WorkspaceRegistry;
use std::path::Path;

pub use orbit_registry::workspace_registry::{
    WorkspaceListProjection, WorkspaceListRow, WorkspaceListSelection,
};

/// One validated registry snapshot and the rows a listing selected from it.
pub struct HostWorkspaceListing {
    /// The snapshot the rows were read from, for callers that also resolve
    /// selectors against the same generation (the dashboard's default).
    pub registry: WorkspaceRegistry,
    /// The selected workspaces, each joined to its local checkout.
    pub rows: Vec<WorkspaceListRow>,
}

/// List the workspaces of the registry at `registry_path` that `selection`
/// picks, with each workspace's status validated against its checkout.
pub fn list_host_workspaces(
    registry_path: &Path,
    selection: WorkspaceListSelection,
) -> Result<HostWorkspaceListing, OrbitError> {
    let registry = workspace_registry::load_validated_registry_from(
        registry_path,
        WorkspaceValidationMode::ReadOnly,
    )?;
    let rows = workspace_registry::workspace_list_rows(&registry, selection);
    Ok(HostWorkspaceListing { registry, rows })
}
