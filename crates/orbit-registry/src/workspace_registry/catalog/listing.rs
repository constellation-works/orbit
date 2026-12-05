//! The one catalog join every workspace listing reads: a logical workspace
//! with its machine-local checkout binding, if it has one.

use orbit_types::workspace::{
    Workspace, WorkspaceCheckout, WorkspaceCheckoutRole, WorkspaceRegistry,
};

use super::lookup::{find_checkout_by_id, local_workspaces};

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
