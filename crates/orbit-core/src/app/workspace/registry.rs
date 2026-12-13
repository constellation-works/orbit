//! The host workspace registry commands, each on the workspace the `Core` is
//! bound to.

use orbit_common::OrbitError;
use orbit_registry::workspace_registry::{
    self, WorkspaceRename, WorkspaceShipModeRebind, WorkspaceSourceRemoteRebind,
};
use orbit_registry::{MachineIdentityState, inspect_machine_identity, load_machine_identity};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workspace::{
    Workspace, WorkspaceCheckout, WorkspaceCheckoutRole, WorkspacePublicationBinding,
    WorkspaceRegistry,
};
use serde_json::json;
use std::path::Path;

use super::preset::applied_workspace_preset;
use super::{Registered, RoleAssignment, Seeding, Shown};
use super::{WorkspaceListRow, WorkspaceListSelection};
use crate::runtime::audit::system::{
    AuditRunAttribution, SystemAuditEvent, record_system_audit_event,
};
use crate::unit::seeding_policy::{SeedingPolicyExclusions, workspace_seeding_policies};
use crate::{Core, ShipMode};

pub(super) fn list(
    core: &Core,
    include_replicas: bool,
) -> Result<Vec<WorkspaceListRow>, OrbitError> {
    let registry_path = workspace_registry::registry_path_for(&core.runtime().base().global_root());
    let selection = WorkspaceListSelection::Catalog { include_replicas };
    Ok(super::list_host_workspaces(&registry_path, selection)?.rows)
}

pub(super) fn show(core: &Core) -> Result<Shown, OrbitError> {
    let runtime = core.runtime();
    let data_root = crate::runtime::data_root(runtime.base());
    let global_root = runtime.base().global_root();
    let registered = match bound_registration(core)? {
        Some((workspace, checkout)) => {
            let seeding = seeding(&global_root, &checkout.orbit_dir)?;
            Some(Registered {
                workspace,
                checkout,
                seeding,
            })
        }
        None => None,
    };
    Ok(Shown {
        data_root,
        registered,
    })
}

/// The registered workspace and checkout of the checkout this `Core` is
/// bound to, or `None` when the registry has no checkout at its root.
pub(super) fn bound_registration(
    core: &Core,
) -> Result<Option<(Workspace, WorkspaceCheckout)>, OrbitError> {
    let runtime = core.runtime();
    let registry_path = workspace_registry::registry_path_for(&runtime.base().global_root());
    let registry = workspace_registry::load_registry_from(&registry_path)?;
    // The runtime factory resolves the current checkout from cwd (or an
    // explicit --workspace selector). `orbit_dir` is not checkout identity:
    // every checkout under an explicit shared root has the same value.
    let repo_root = runtime
        .base()
        .workspace_runtime_binding()
        .map(|binding| binding.repo_root.as_path());
    Ok(registered_workspace_for_repo_root(&registry, repo_root)
        .map(|(workspace, checkout)| (workspace.clone(), checkout.clone())))
}

fn seeding(global_root: &Path, orbit_dir: &Path) -> Result<Seeding, OrbitError> {
    let policies = workspace_seeding_policies(global_root, orbit_dir)?;
    let left_out = SeedingPolicyExclusions::of(&policies);
    Ok(Seeding {
        policies,
        left_out,
        preset: applied_workspace_preset(orbit_dir)?,
    })
}

fn registered_workspace_for_repo_root<'a>(
    registry: &'a WorkspaceRegistry,
    repo_root: Option<&Path>,
) -> Option<(&'a Workspace, &'a WorkspaceCheckout)> {
    let checkout = repo_root.and_then(|repo_root| {
        registry
            .checkouts
            .iter()
            .find(|checkout| checkout.repo_root == repo_root)
    })?;
    registry
        .workspaces
        .iter()
        .find(|workspace| workspace.id == checkout.workspace_id)
        .map(|workspace| (workspace, checkout))
}

pub(super) fn source_remote(core: &Core) -> Result<Workspace, OrbitError> {
    let workspace_id = selected_workspace_id(core)?;
    let registry = workspace_registry::load_registry_from(&workspace_registry::registry_path_for(
        &core.runtime().base().global_root(),
    ))?;
    workspace_registry::find_workspace_by_id(&registry, &workspace_id)
        .cloned()
        .ok_or_else(|| OrbitError::WorkspaceError(format!("unknown workspace '{workspace_id}'")))
}

pub(super) fn rebind_source_remote(
    core: &Core,
    remote: &str,
    dry_run: bool,
) -> Result<WorkspaceSourceRemoteRebind, OrbitError> {
    let runtime = core.runtime();
    let workspace_id = selected_workspace_id(core)?;
    let global_root = runtime.base().global_root();
    let local_machine_id = load_machine_identity(&global_root)?.id;
    let task_workspace_id = selected_task_workspace_id(core)?;
    let registry_path = workspace_registry::registry_path_for(&global_root);
    workspace_registry::with_registry_lock(&registry_path, || {
        let mut registry = workspace_registry::load_registry_from(&registry_path)?;
        let outcome = workspace_registry::rebind_workspace_source_remote(
            &mut registry,
            &workspace_id,
            remote,
            Some(&local_machine_id),
            dry_run,
        )?;
        if outcome.changed && !outcome.dry_run {
            workspace_registry::save_registry_to(&registry, &registry_path)?;
        }
        // Save the authoritative registration first. An interrupted/failed
        // pairing write is recovered by repeating the same audited command,
        // even when the source registration itself is already unchanged.
        if !outcome.dry_run {
            crate::app::task::rebind_task_publication_source(
                runtime.base(),
                &task_workspace_id,
                &outcome.new_remote,
            )
            .map_err(|error| {
                    OrbitError::WorkspaceError(format!(
                        "source remote is registered but its task-registry pairing could not be reconciled: {error}; repeat `orbit workspace source-remote rebind --remote <URL>` with the registered source URL"
                    ))
                })?;
        }
        Ok(outcome)
    })
}

pub(super) fn ship_mode(core: &Core) -> Result<(String, ShipMode), OrbitError> {
    let workspace_id = registered_workspace_id(core)?;
    let registry_path = workspace_registry::registry_path_for(&core.runtime().base().global_root());
    let registry = workspace_registry::load_registry_from(&registry_path)?;
    let workspace = workspace_registry::find_workspace_by_id(&registry, &workspace_id)
        .ok_or_else(|| OrbitError::WorkspaceError(format!("unknown workspace '{workspace_id}'")))?;
    let mode = crate::resolved_ship_mode(workspace);
    Ok((workspace_id, mode))
}

pub(super) fn rebind_ship_mode(
    core: &Core,
    mode: ShipMode,
) -> Result<WorkspaceShipModeRebind, OrbitError> {
    let workspace_id = registered_workspace_id(core)?;
    let registry_path = workspace_registry::registry_path_for(&core.runtime().base().global_root());
    workspace_registry::with_registry_lock(&registry_path, || {
        let mut registry = workspace_registry::load_registry_from(&registry_path)?;
        let outcome =
            workspace_registry::rebind_workspace_ship_mode(&mut registry, &workspace_id, mode)?;
        if outcome.changed {
            workspace_registry::save_registry_to(&registry, &registry_path)?;
        }
        Ok(outcome)
    })
}

/// The bound checkout's logical workspace id, which a ship-mode command
/// requires to be registered.
fn registered_workspace_id(core: &Core) -> Result<String, OrbitError> {
    core.runtime()
        .base()
        .workspace_runtime_binding()
        .map(|binding| binding.logical_workspace_id.clone())
        .ok_or_else(|| {
            OrbitError::WorkspaceError(
                "this checkout is not a registered workspace; run `orbit workspace init` \
                 first, or select one with `--workspace`"
                    .to_string(),
            )
        })
}

/// Validate and persist one checkout role declaration.
pub(super) fn assign_role(
    core: &Core,
    workspace: &str,
    role: WorkspaceCheckoutRole,
    owner: Option<&str>,
) -> Result<RoleAssignment, OrbitError> {
    let global_root = core.runtime().base().global_root();
    let local_machine_id = match inspect_machine_identity(&global_root)? {
        MachineIdentityState::Present(identity) => Some(identity.id),
        MachineIdentityState::Absent => None,
    };
    let registry_path = workspace_registry::registry_path_for(&global_root);
    workspace_registry::with_registry_lock(&registry_path, || {
        let mut registry = workspace_registry::load_registry_from(&registry_path)?;

        workspace_registry::assign_checkout_role(
            &mut registry,
            workspace,
            role,
            owner,
            local_machine_id.as_deref(),
        )?;
        let (workspace_id, owner_machine_id) =
            workspace_registry::find_workspace(&registry, workspace)?
                .map(|found| (found.id.clone(), found.owner_machine_id.clone()))
                .unwrap_or_else(|| (workspace.to_string(), None));
        // save_registry_to validates a clone before writing, so a contradictory
        // declaration (owner role on a non-owner machine, replica of self, …)
        // fails here and leaves the previous registry file byte-valid.
        workspace_registry::save_registry_to(&registry, &registry_path)?;

        Ok(RoleAssignment {
            workspace_id,
            role,
            owner_machine_id,
        })
    })
}

pub(super) fn bind_publication(
    core: &Core,
    remote: &str,
    publication_id: &str,
    branch: &str,
    rebind: bool,
) -> Result<WorkspacePublicationBinding, OrbitError> {
    let runtime = core.runtime();
    let workspace_id = selected_workspace_id(core)?;
    let task_workspace_id = selected_task_workspace_id(core)?;
    let global_root = runtime.base().global_root();
    let machine_id = load_machine_identity(&global_root)?.id;
    let registry_path = workspace_registry::registry_path_for(&global_root);
    workspace_registry::with_registry_lock(&registry_path, || {
        let mut registry = workspace_registry::load_registry_from(&registry_path)?;
        let binding = if rebind {
            workspace_registry::rebind_publication_by_id(
                &mut registry,
                &workspace_id,
                remote,
                branch,
                publication_id,
                Some(&machine_id),
            )?
        } else {
            workspace_registry::bind_publication_by_id(
                &mut registry,
                &workspace_id,
                remote,
                branch,
                publication_id,
                Some(&machine_id),
            )?
        };
        crate::app::task::record_task_publication_source(
            runtime.base(),
            &task_workspace_id,
            &binding.source_repository_fingerprint,
        )?;
        workspace_registry::save_registry_to(&registry, &registry_path)?;

        Ok(binding)
    })
}

pub(super) fn publication(
    core: &Core,
) -> Result<(String, Option<WorkspacePublicationBinding>), OrbitError> {
    let workspace_id = selected_workspace_id(core)?;
    let registry = workspace_registry::load_registry_from(&workspace_registry::registry_path_for(
        &core.runtime().base().global_root(),
    ))?;
    let binding =
        workspace_registry::find_publication_binding_by_id(&registry, &workspace_id).cloned();
    Ok((workspace_id, binding))
}

pub(super) fn unbind_publication(core: &Core) -> Result<WorkspacePublicationBinding, OrbitError> {
    let workspace_id = selected_workspace_id(core)?;
    let global_root = core.runtime().base().global_root();
    let machine_id = load_machine_identity(&global_root)?.id;
    let registry_path = workspace_registry::registry_path_for(&global_root);
    workspace_registry::with_registry_lock(&registry_path, || {
        let mut registry = workspace_registry::load_registry_from(&registry_path)?;
        let removed = workspace_registry::unbind_publication_by_id(
            &mut registry,
            &workspace_id,
            Some(&machine_id),
        )?;
        workspace_registry::save_registry_to(&registry, &registry_path)?;
        Ok(removed)
    })
}

/// Rename one registered workspace in place while keeping its stable id fixed.
///
/// The old name is appended to `retired_names` so existing selectors keep
/// resolving permanently with a forwarding warning. Host-local routine state
/// (`routine_breakers` and `routine_fires`) and the task-index workspace slug
/// metadata are updated to match the new name without rewriting any task
/// record, comment, event, artifact, or history. Records a `workspace.renamed`
/// workspace audit event when the name changed.
pub(super) fn rename(
    core: &Core,
    workspace: &str,
    new_name: &str,
) -> Result<WorkspaceRename, OrbitError> {
    let runtime = core.runtime();
    let global_root = runtime.base().global_root();
    let registry_path = workspace_registry::registry_path_for(&global_root);
    // Serialize publication and state migration with other workspace renames.
    let outcome = workspace_registry::with_registry_lock(&registry_path, || {
        let mut registry = workspace_registry::load_registry_from(&registry_path)?;
        let outcome = workspace_registry::rename_workspace(&mut registry, workspace, new_name)?;
        if outcome.changed {
            workspace_registry::save_registry_to(&registry, &registry_path)?;
            // Keep task-registry workspace slug metadata aligned so subsequent
            // `workspace init --force` and publication exports observe the new
            // slug; this never touches any task, comment, event, or artifact row.
            let partition_id = runtime
                .base()
                .workspace_runtime_binding()
                .filter(|binding| binding.logical_workspace_id == outcome.workspace_id)
                .map(|binding| binding.task_partition_id.clone())
                .unwrap_or_else(|| outcome.workspace_id.clone());
            let task_reg_path = task_registry_path(&global_root);
            if task_reg_path.exists()
                && let Ok(store) = TaskRegistryStore::open(&task_reg_path)
                && let Err(error) = store.rename_workspace_slug(&partition_id, &outcome.new_name)
            {
                tracing::warn!(
                    workspace_id = %outcome.workspace_id,
                    %error,
                    "failed to update task-registry workspace slug after rename"
                );
            }
        }
        // Retired names remain reserved for this workspace. Reconcile all of
        // them on every rename, including a same-name retry after a failed
        // migration. Keep the updates in one transaction under the registry
        // lock so a later rename cannot overtake them.
        if let Ok(store) = runtime.stored().sqlite_store()
            && let Err(error) = store.write(|tx| {
                for source in outcome
                    .retired_names
                    .iter()
                    .map(String::as_str)
                    .chain([outcome.old_name.as_str(), outcome.workspace_id.as_str()])
                {
                    if source != outcome.new_name {
                        tx.routine()
                            .rename_source_workspace(source, &outcome.new_name)?;
                    }
                }
                Ok(())
            })
        {
            tracing::warn!(
                workspace_id = %outcome.workspace_id,
                %error,
                "failed to update host routine state after workspace rename"
            );
        }
        Ok(outcome)
    })?;

    if outcome.changed {
        // Record the rename as a durable workspace event in the audit log.
        let payload = json!({
            "event": "workspace.renamed",
            "workspace_id": outcome.workspace_id,
            "old_name": outcome.old_name,
            "new_name": outcome.new_name,
            "retired_names": outcome.retired_names,
        });
        if let Err(error) = record_system_audit_event(
            runtime.stored(),
            SystemAuditEvent {
                execution_id_prefix: "audit-workspace-rename",
                command: "workspace",
                subcommand: Some("renamed"),
                tool_name: Some("workspace.renamed"),
                target_type: "workspace",
                target_id: Some(&outcome.workspace_id),
                role: runtime.base().actor().audit_role(),
                status: AuditEventStatus::Success,
                arguments_json: payload.to_string(),
                error_message: None,
                workspace_id: Some(&outcome.workspace_id),
                task_id: None,
                attribution: AuditRunAttribution::Environment { run_id: None },
            },
        ) {
            tracing::warn!(
                workspace_id = %outcome.workspace_id,
                %error,
                "failed to record workspace rename audit event"
            );
        }
    }

    Ok(outcome)
}

/// The bound checkout's logical workspace id, or the runtime's own.
fn selected_workspace_id(core: &Core) -> Result<String, OrbitError> {
    let runtime = core.runtime();
    runtime
        .base()
        .workspace_runtime_binding()
        .map(|binding| binding.logical_workspace_id.clone())
        .map_or_else(|| runtime.base().workspace_id(), Ok)
}

/// The bound checkout's task partition, or the runtime's own workspace id.
fn selected_task_workspace_id(core: &Core) -> Result<String, OrbitError> {
    let runtime = core.runtime();
    runtime
        .base()
        .workspace_runtime_binding()
        .map(|binding| binding.task_partition_id.clone())
        .map_or_else(|| runtime.base().workspace_id(), Ok)
}
