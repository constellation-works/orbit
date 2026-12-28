//! Registry-backed resolution for Core's federated-search scope.
//!
//! Core owns federated-search fan-out, fusion, and attribution, and receives a
//! [`WorkspaceCatalog`] as part of runtime composition. This module implements
//! that interface with the machine's workspace registry and registered runtime
//! factory; `orbit-cmd` attaches it to composed runtimes. Core also directly
//! depends on Registry for its registry-backed application operations.
//!
//! It adds no dependency edge — `orbit-cmd` already joins Core to Registry.

use orbit_common::{Env, OrbitError};
use orbit_core::app::workspace::Opening;
use orbit_registry::workspace_registry;
use orbit_runtime::Stored;
use orbit_runtime::workspace::catalog::{
    FederatedWorkspaceTarget, PartialWorkspaceScope, WorkspaceCatalog, WorkspaceScope,
};
use orbit_types::workspace::{Workspace, WorkspaceCheckout, WorkspaceRegistry, WorkspaceStatus};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::registry_runtime::{RegisteredRuntimeFactory, workspace_runtime_binding};

/// Resolves federated scope against this machine's workspace registry.
///
/// One federated query reads `workspaces.json` exactly once: [`resolve_scope`]
/// keeps the records it resolved, and the fan-out's `open` calls — one per
/// workspace, running concurrently — read from that snapshot instead of
/// re-parsing the file and re-validating every checkout N more times
/// [DANI-10365].
///
/// The snapshot is *replaced* by the next `resolve_scope`, not accumulated, so
/// it is a per-query view rather than a cache that can go stale behind a
/// long-lived runtime. A target the snapshot does not cover — one resolved by
/// a different catalog, or overwritten by a concurrent query — falls back to a
/// registry lookup, so no caller loses the "no longer registered" answer.
///
/// [`resolve_scope`]: WorkspaceCatalog::resolve_scope
#[derive(Debug, Clone)]
pub struct RegistryWorkspaceCatalog {
    global_root: PathBuf,
    env: Env,
    resolved: Arc<Mutex<BTreeMap<String, RegisteredCheckout>>>,
}

impl RegistryWorkspaceCatalog {
    pub fn new(env: &Env, global_root: impl Into<PathBuf>) -> Self {
        Self {
            global_root: global_root.into(),
            env: env.clone(),
            resolved: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    fn load_registry(&self) -> Result<WorkspaceRegistry, OrbitError> {
        workspace_registry::load_registry_from(&workspace_registry::registry_path_for(
            &self.global_root,
        ))
    }

    /// Replace the snapshot with what this scope resolution covers.
    fn remember(&self, resolved: &[RegisteredCheckout]) {
        let mut snapshot = self.resolved.lock().unwrap_or_else(PoisonError::into_inner);
        *snapshot = resolved
            .iter()
            .map(|entry| (entry.workspace.id.clone(), entry.clone()))
            .collect();
    }

    /// The records `open` will use for `target`: the snapshot when it covers
    /// the workspace, a fresh registry lookup otherwise.
    pub(crate) fn resolve_target(
        &self,
        target: &FederatedWorkspaceTarget,
    ) -> Result<RegisteredCheckout, OrbitError> {
        let remembered = self
            .resolved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&target.workspace_id)
            .cloned();
        match remembered {
            Some(resolved) => Ok(resolved),
            None => self.lookup_target(target),
        }
    }

    /// Resolve `selectors` against one registry load, partitioning resolved
    /// checkouts from per-selector errors.
    fn resolve_selector_entries(
        &self,
        selectors: &[String],
    ) -> Result<PartialSelectorEntries, OrbitError> {
        let registry = RegisteredRuntimeFactory::load_registry_for_selectors(&self.global_root)?;
        let identity = orbit_registry::inspect_machine_identity(&self.global_root)?;
        let mut selected = Vec::new();
        let mut failed = Vec::new();
        let mut seen_failed = std::collections::BTreeSet::new();
        for selector in selectors {
            match RegisteredRuntimeFactory::resolve_selector_in(
                &self.env,
                &registry,
                selector,
                identity.id(),
            ) {
                Ok(entry) => selected.push(RegisteredCheckout {
                    workspace: entry.workspace,
                    checkout: entry.checkout,
                }),
                Err(error) => {
                    if seen_failed.insert(selector.clone()) {
                        failed.push((selector.clone(), error));
                    }
                }
            }
        }
        Ok(PartialSelectorEntries {
            selected: dedupe_by_workspace_id(selected),
            failed,
        })
    }

    fn lookup_target(
        &self,
        target: &FederatedWorkspaceTarget,
    ) -> Result<RegisteredCheckout, OrbitError> {
        let registry = self.load_registry()?;
        registry
            .workspaces
            .iter()
            .find(|workspace| workspace.id == target.workspace_id)
            .zip(workspace_registry::find_checkout_by_id(
                &registry,
                &target.workspace_id,
            ))
            .map(|(workspace, checkout)| RegisteredCheckout::of(workspace, checkout))
            .ok_or_else(|| {
                OrbitError::WorkspaceError(format!(
                    "workspace '{}' is no longer registered on this machine",
                    target.name
                ))
            })
    }
}

impl WorkspaceCatalog for RegistryWorkspaceCatalog {
    fn drain_owner_transport(
        &self,
        machine_id: &str,
    ) -> Option<Arc<dyn orbit_tools::DrainOwnerTransport>> {
        Some(crate::worker_coordination::drain_owner_transport(
            &self.env,
            self.global_root.clone(),
            machine_id.to_owned(),
        ))
    }

    fn attention_registered_hosts(
        &self,
    ) -> Result<Vec<orbit_runtime::workspace::catalog::RegisteredAttentionHost>, OrbitError> {
        use orbit_runtime::workspace::catalog::RegisteredAttentionHost;
        let registry = orbit_registry::hosts::load_host_registry(&self.global_root)?;
        Ok(registry
            .hosts()
            .entries()
            .iter()
            .map(|host| RegisteredAttentionHost {
                host: orbit_types::tool::AttentionHost {
                    machine_id: host.machine_id.clone(),
                    name: host.name.clone(),
                },
                offline: host.offline.clone(),
            })
            .collect())
    }

    fn attention_doctor_checks(
        &self,
        runtime: &orbit_runtime::Stored,
    ) -> Result<Option<Vec<orbit_types::tool::AttentionHealthCheck>>, OrbitError> {
        use orbit_core::app::doctor::{WorkspaceDoctorStatus, attention_workspace_doctor};
        Ok(Some(
            attention_workspace_doctor(
                &orbit_runtime::Run::open(runtime.clone())?,
                &self.env,
                &crate::doctor_host::DoctorHost,
            )?
            .into_iter()
            .filter_map(|row| {
                let status = match row.status {
                    WorkspaceDoctorStatus::Error => "error",
                    WorkspaceDoctorStatus::Warning => "warning",
                    _ => return None,
                };
                Some(orbit_types::tool::AttentionHealthCheck {
                    check: row.check_name,
                    status: status.into(),
                    message: row.message,
                    remediation: row.remediation,
                })
            })
            .collect(),
        ))
    }

    fn workspace_of_task_partition(
        &self,
        partition_id: &str,
    ) -> Result<Option<String>, OrbitError> {
        let registry = self.load_registry()?;
        // A shared root partitions by the logical id itself.
        if registry
            .workspaces
            .iter()
            .any(|workspace| workspace.id == partition_id)
        {
            return Ok(Some(partition_id.to_string()));
        }
        Ok(workspace_registry::local_workspaces(&registry)
            .find(|(workspace, checkout)| {
                // An unreadable checkout cannot be told apart from another one.
                workspace_runtime_binding(workspace, checkout)
                    .is_ok_and(|binding| binding.task_partition_id == partition_id)
            })
            .map(|(workspace, _)| workspace.id.clone()))
    }

    fn resolve_scope(
        &self,
        scope: &WorkspaceScope,
    ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError> {
        let selected = match scope {
            // Core never asks a catalog to resolve its own checkout.
            WorkspaceScope::Current => Vec::new(),
            WorkspaceScope::AllRegistered => {
                let registry = self.load_registry()?;
                workspace_registry::local_workspaces(&registry)
                    .filter(|(workspace, _)| workspace.status == WorkspaceStatus::Active)
                    .map(|(workspace, checkout)| RegisteredCheckout::of(workspace, checkout))
                    .collect()
            }
            // A selector is resolved through the same fail-closed grammar the
            // `--workspace` binder uses, so an unknown or ambiguous name is
            // named rather than quietly dropped from the scope. Every selector
            // reads the one registry load, not its own.
            WorkspaceScope::Selectors(selectors) => {
                let PartialSelectorEntries { selected, failed } =
                    self.resolve_selector_entries(selectors)?;
                if let Some((_, error)) = failed.into_iter().next() {
                    return Err(error);
                }
                selected
            }
        };

        let selected = dedupe_by_workspace_id(selected);
        let targets = selected
            .iter()
            .map(|entry| target_for(&entry.workspace, &entry.checkout))
            .collect();
        self.remember(&selected);
        Ok(targets)
    }

    fn resolve_selectors_partial(
        &self,
        selectors: &[String],
    ) -> Result<PartialWorkspaceScope, OrbitError> {
        let PartialSelectorEntries { selected, failed } =
            self.resolve_selector_entries(selectors)?;
        let targets = selected
            .iter()
            .map(|entry| target_for(&entry.workspace, &entry.checkout))
            .collect();
        self.remember(&selected);
        Ok(PartialWorkspaceScope { targets, failed })
    }

    fn open_observational(&self, target: &FederatedWorkspaceTarget) -> Result<Stored, OrbitError> {
        let resolved = self.resolve_target(target)?;
        RegisteredRuntimeFactory::open_registered_checkout_observational(
            &self.env,
            &self.global_root,
            &resolved.workspace,
            &resolved.checkout,
        )
        .and_then(Opening::into_stored)
    }

    fn open(&self, target: &FederatedWorkspaceTarget) -> Result<Stored, OrbitError> {
        let resolved = self.resolve_target(target)?;
        RegisteredRuntimeFactory::open_registered_checkout(
            &self.env,
            &self.global_root,
            &resolved.workspace,
            &resolved.checkout,
        )
        .and_then(Opening::into_stored)
    }
}

/// The registry records needed to open one checkout, resolved once.
#[derive(Debug, Clone)]
pub(crate) struct RegisteredCheckout {
    workspace: Workspace,
    checkout: WorkspaceCheckout,
}

impl RegisteredCheckout {
    fn of(workspace: &Workspace, checkout: &WorkspaceCheckout) -> Self {
        Self {
            workspace: workspace.clone(),
            checkout: checkout.clone(),
        }
    }
}

struct PartialSelectorEntries {
    selected: Vec<RegisteredCheckout>,
    failed: Vec<(String, OrbitError)>,
}

fn target_for(workspace: &Workspace, checkout: &WorkspaceCheckout) -> FederatedWorkspaceTarget {
    FederatedWorkspaceTarget {
        workspace_id: workspace.id.clone(),
        name: workspace.name.clone(),
        repo_root: checkout.repo_root.clone(),
    }
}

/// Two selectors can name the same workspace (`ws_*`, name, and path all
/// resolve to one checkout). Opening it twice would double-count its hits in
/// the fused list, so the first mention wins and order is preserved.
fn dedupe_by_workspace_id(selected: Vec<RegisteredCheckout>) -> Vec<RegisteredCheckout> {
    let mut seen = std::collections::BTreeSet::new();
    selected
        .into_iter()
        .filter(|entry| seen.insert(entry.workspace.id.clone()))
        .collect()
}

/// Attach registry-backed federated search to a runtime this crate opened.
pub(crate) fn attach(runtime: Opening, global_root: &Path) -> Opening {
    let catalog = RegistryWorkspaceCatalog::new(runtime.env(), global_root);
    runtime.with_workspace_catalog(Arc::new(catalog))
}
