//! The one catalog join every workspace listing reads: a logical workspace
//! with its machine-local checkout binding, if it has one.

use orbit_types::workflow::{ShipMode, resolved_ship_mode};
use orbit_types::workspace::{
    Workspace, WorkspaceCheckout, WorkspaceCheckoutRole, WorkspaceRegistry, WorkspaceStatus,
    redact_git_remote,
};

use super::lookup::{find_checkout_by_id, local_workspaces};

/// Shared projected fields for one workspace-list row across CLI, HTTP, and
/// MCP discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceListProjection {
    /// Stable logical workspace identifier.
    pub id: String,
    /// Workspace display name.
    pub name: String,
    /// Registry-validated workspace status.
    pub status: WorkspaceStatus,
    /// Registered owner machine of the logical workspace, if declared.
    pub owner_machine_id: Option<String>,
    /// Redacted source remote (userinfo stripped; local paths replaced with
    /// `<local-path>`).
    pub git_remote: Option<String>,
    /// Effective ship mode resolved from the workspace record.
    pub ship_mode: ShipMode,
    /// Local checkout role declared on this host, when a checkout exists.
    pub role: Option<WorkspaceCheckoutRole>,
}

/// One listed workspace and its machine-local checkout. A checkoutless catalog
/// entry has no checkout.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceListRow {
    pub workspace: Workspace,
    pub checkout: Option<WorkspaceCheckout>,
}

impl WorkspaceListRow {
    /// The local checkout's declared role, when the workspace has one.
    pub fn role(&self) -> Option<WorkspaceCheckoutRole> {
        self.checkout.as_ref().and_then(|checkout| checkout.role)
    }

    /// Project the shared listing fields once: identity, owner, redacted
    /// `git_remote`, resolved `ship_mode`, and local checkout role.
    pub fn projection(&self) -> WorkspaceListProjection {
        WorkspaceListProjection {
            id: self.workspace.id.clone(),
            name: self.workspace.name.clone(),
            status: self.workspace.status.clone(),
            owner_machine_id: self.workspace.owner_machine_id.clone(),
            git_remote: redacted_git_remote(&self.workspace),
            ship_mode: resolved_ship_mode(&self.workspace),
            role: self.role(),
        }
    }

    /// Project this row into the `Workspace` discovery wire shape with its
    /// `git_remote` redacted through the shared listing projection.
    pub fn discovery_workspace(&self) -> Workspace {
        project_workspace_for_discovery(self.workspace.clone())
    }
}

/// Which rows a listing selects, each in the order its surface has always
/// shown them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceListSelection {
    /// Every catalog workspace in catalog order, checkoutless entries
    /// included. A workspace whose local checkout is a replica is listed only
    /// with `include_replicas`.
    Catalog { include_replicas: bool },
    /// Catalog workspaces with a local checkout, in catalog order.
    LocallyBound,
    /// One row per local checkout binding, in binding order.
    CheckoutBindings,
}

/// Join each selected workspace to its local checkout.
pub fn workspace_list_rows(
    registry: &WorkspaceRegistry,
    selection: WorkspaceListSelection,
) -> Vec<WorkspaceListRow> {
    let row = |workspace: &Workspace, checkout: Option<&WorkspaceCheckout>| WorkspaceListRow {
        workspace: workspace.clone(),
        checkout: checkout.cloned(),
    };
    let catalog = || {
        registry
            .workspaces
            .iter()
            .map(|workspace| (workspace, find_checkout_by_id(registry, &workspace.id)))
    };
    match selection {
        WorkspaceListSelection::Catalog { include_replicas } => catalog()
            .filter(|(_, checkout)| {
                include_replicas
                    || checkout.is_none_or(|checkout| {
                        checkout.role != Some(WorkspaceCheckoutRole::Replica)
                    })
            })
            .map(|(workspace, checkout)| row(workspace, checkout))
            .collect(),
        WorkspaceListSelection::LocallyBound => catalog()
            .filter(|(_, checkout)| checkout.is_some())
            .map(|(workspace, checkout)| row(workspace, checkout))
            .collect(),
        WorkspaceListSelection::CheckoutBindings => local_workspaces(registry)
            .map(|(workspace, checkout)| row(workspace, Some(checkout)))
            .collect(),
    }
}

/// Preserve the `Workspace` wire shape while applying the shared listing
/// `git_remote` redaction, including for records supplied by older peers.
pub fn project_workspace_for_discovery(mut workspace: Workspace) -> Workspace {
    workspace.git_remote = redacted_git_remote(&workspace);
    workspace
}

/// Redact a workspace's `git_remote` for listing surfaces (strips credential
/// userinfo and replaces local filesystem paths with `<local-path>`).
fn redacted_git_remote(workspace: &Workspace) -> Option<String> {
    workspace.git_remote.as_deref().map(redact_git_remote)
}
