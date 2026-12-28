//! Registry-neutral seam for reads that span more than one workspace.
//!
//! The runtime crate stays registry-neutral: its catalog seam lets the
//! composition layer (`orbit-cmd`) resolve which checkouts a federated scope
//! covers and open a runtime for each one. Core keeps ownership of fan-out,
//! fusion, attribution, and degradation notes [ORB-11027].
//!
//! The seam mirrors [`Stored::with_coordination_write_owner`]: a
//! standalone runtime constructed without a catalog still works, and simply
//! refuses any scope wider than its own workspace.

use orbit_common::OrbitError;
use std::path::PathBuf;

use crate::Stored;

/// Which workspaces one search covers.
///
/// [`WorkspaceScope::Current`] is the default and is not merely "a scope of
/// one": it takes the untouched single-workspace path, so an existing caller
/// observes byte-identical results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum WorkspaceScope {
    #[default]
    Current,
    /// Explicit selectors — registered name, logical `ws_*` ID, or an absolute
    /// local checkout path. Resolution belongs to the catalog implementation.
    Selectors(Vec<String>),
    /// Every active checkout registered on this machine.
    AllRegistered,
}

impl WorkspaceScope {
    /// Build a scope from the two independent inputs every surface collects:
    /// a list of selectors and an "everything registered" switch.
    ///
    /// Blank selectors are dropped so an empty list is indistinguishable from
    /// no list at all, which keeps `--workspace ""` from silently federating.
    pub fn from_inputs(selectors: Vec<String>, all_registered: bool) -> Self {
        let selectors = selectors
            .into_iter()
            .map(|selector| selector.trim().to_string())
            .filter(|selector| !selector.is_empty())
            .collect::<Vec<_>>();
        match (selectors.is_empty(), all_registered) {
            (_, true) => Self::AllRegistered,
            (true, false) => Self::Current,
            (false, false) => Self::Selectors(selectors),
        }
    }

    /// Whether this scope needs a catalog to answer.
    pub fn is_federated(&self) -> bool {
        !matches!(self, Self::Current)
    }
}

/// One local checkout a federated read may open.
///
/// Deliberately plain data: no `Workspace`, `WorkspaceCheckout`, or registry
/// handle crosses into Core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FederatedWorkspaceTarget {
    /// Logical `ws_*` catalog ID.
    pub workspace_id: String,
    /// Registered workspace name, as `orbit workspace list` shows it.
    pub name: String,
    pub repo_root: PathBuf,
}

/// A registered peer and its stored offline mark, read without a probe.
pub struct RegisteredAttentionHost {
    pub host: orbit_types::tool::AttentionHost,
    pub offline: Option<orbit_types::identity::HostOffline>,
}

/// A partial selector resolution: resolved checkouts plus selectors that failed.
pub struct PartialWorkspaceScope {
    /// Targets resolved from the catalog.
    pub targets: Vec<FederatedWorkspaceTarget>,
    /// Selectors that failed to resolve, paired with their error.
    pub failed: Vec<(String, OrbitError)>,
}

/// Resolves a [`WorkspaceScope`] and opens runtimes for what it covers.
///
/// Two methods rather than one `Vec<(target, runtime)>` so that a single
/// unopenable checkout — stale path, another machine's replica, a removed
/// worktree — degrades to a note on that workspace instead of failing the
/// whole query.
pub trait WorkspaceCatalog: Send + Sync {
    /// A registered machine can reach owners outside this checkout. Request
    /// its route only when a run is built, including for a peer checkout.
    fn drain_owner_transport(
        &self,
        _machine_id: &str,
    ) -> Option<std::sync::Arc<dyn orbit_tools::DrainOwnerTransport>> {
        None
    }

    /// Registered remote identities used to validate a local attention host filter.
    /// The local host is supplied by the runtime; no network probe is performed.
    fn attention_registered_hosts(&self) -> Result<Vec<RegisteredAttentionHost>, OrbitError> {
        Ok(Vec::new())
    }

    /// The `orbit doctor` workspace checks for one opened checkout that are
    /// not marked slow, the local `host_unhealthy` source. `None` means this catalog has no doctor
    /// (an in-memory catalog), not that every check passed.
    fn attention_doctor_checks(
        &self,
        _runtime: &Stored,
    ) -> Result<Option<Vec<orbit_types::tool::AttentionHealthCheck>>, OrbitError> {
        Ok(None)
    }

    /// The logical id of the registered workspace whose tasks the task store
    /// keeps under `partition_id`. The two differ for a checkout bound before
    /// its workspace had an id. `None` when the catalog knows no such checkout.
    fn workspace_of_task_partition(
        &self,
        _partition_id: &str,
    ) -> Result<Option<String>, OrbitError> {
        Ok(None)
    }

    /// Checkouts covered by `scope`, in a stable order.
    fn resolve_scope(
        &self,
        scope: &WorkspaceScope,
    ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError>;

    /// Resolve `selectors`, preserving resolved targets when individual
    /// selectors fail.
    fn resolve_selectors_partial(
        &self,
        selectors: &[String],
    ) -> Result<PartialWorkspaceScope, OrbitError> {
        let scope = WorkspaceScope::Selectors(selectors.to_vec());
        match self.resolve_scope(&scope) {
            Ok(targets) => Ok(PartialWorkspaceScope {
                targets,
                failed: Vec::new(),
            }),
            Err(_) => {
                let mut targets = Vec::new();
                let mut failed = Vec::new();
                for selector in selectors {
                    match self.resolve_scope(&WorkspaceScope::Selectors(vec![selector.clone()])) {
                        Ok(resolved) => targets.extend(resolved),
                        Err(error) => failed.push((selector.clone(), error)),
                    }
                }
                Ok(PartialWorkspaceScope { targets, failed })
            }
        }
    }

    /// Open for a derived read, without stale-run reconciliation or task repair.
    /// In-memory catalogs may retain their ordinary no-maintenance open.
    fn open_observational(&self, target: &FederatedWorkspaceTarget) -> Result<Stored, OrbitError> {
        self.open(target)
    }

    /// Open a runtime bound to one resolved target.
    fn open(&self, target: &FederatedWorkspaceTarget) -> Result<Stored, OrbitError>;
}
