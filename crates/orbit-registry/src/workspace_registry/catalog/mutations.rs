//! Workspace and checkout mutations: registration, source-remote and
//! ship-mode rebinding, role assignment, and removal.

use chrono::Utc;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::identity::validate_machine_id;
use orbit_types::workflow::{ShipMode, resolved_ship_mode};
use orbit_types::workspace::{
    Workspace, WorkspaceCheckout, WorkspaceCheckoutRole, WorkspaceRegistry, git_remote_identity,
    git_remotes_equivalent, redact_git_remote, validate_source_repository_fingerprint,
};

use super::{find_workspace, find_workspace_with_forward};

/// The result of renaming one logical workspace in place while keeping its
/// stable `workspace_id` fixed and forwarding its previous name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRename {
    pub workspace_id: String,
    pub old_name: String,
    pub new_name: String,
    pub retired_names: Vec<String>,
    /// Set when the rename command's own `<old>` selector matched a retired
    /// name rather than the current live name or id.
    pub forwarded_from: Option<String>,
    pub changed: bool,
}

/// The inspected result of explicitly rebinding one workspace's source remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSourceRemoteRebind {
    pub workspace_id: String,
    pub old_remote: String,
    pub old_repository_identity: Option<String>,
    pub new_remote: String,
    pub new_repository_identity: String,
    pub changed: bool,
    pub dry_run: bool,
}

/// The result of rebinding one workspace's registered ship mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceShipModeRebind {
    pub workspace_id: String,
    /// The effective mode before the rebind.
    pub previous: ShipMode,
    /// The stored value before the rebind; `None` when it was unset, which
    /// resolves to `pr`.
    pub previous_stored: Option<String>,
    pub ship_mode: ShipMode,
    /// Whether the stored value changed. Rebinding an unset mode to `pr`
    /// stores it explicitly without changing the effective mode.
    pub changed: bool,
}

/// Registers a new workspace. Errors if a workspace with the same id, name, or
/// retired name already exists.
pub fn register_workspace(
    registry: &mut WorkspaceRegistry,
    ws: Workspace,
) -> Result<(), OrbitError> {
    if registry.workspaces.iter().any(|w| w.id == ws.id) {
        return Err(OrbitError::WorkspaceError(format!(
            "workspace with id '{}' already exists",
            ws.id
        )));
    }
    if registry.workspaces.iter().any(|w| w.name == ws.name) {
        return Err(OrbitError::WorkspaceError(format!(
            "workspace with name '{}' already exists",
            ws.name
        )));
    }
    if let Some(existing) = registry
        .workspaces
        .iter()
        .find(|w| w.retired_names.iter().any(|r| r == &ws.name || r == &ws.id))
    {
        return Err(OrbitError::WorkspaceError(format!(
            "workspace name '{}' is a retired forward for '{}' ({}); choose another name",
            ws.name, existing.name, existing.id
        )));
    }
    for retired in &ws.retired_names {
        if registry.workspaces.iter().any(|w| {
            w.id == *retired || w.name == *retired || w.retired_names.iter().any(|r| r == retired)
        }) {
            return Err(OrbitError::WorkspaceError(format!(
                "retired workspace name '{retired}' collides with an existing workspace"
            )));
        }
    }
    registry.workspaces.push(ws);
    Ok(())
}

/// Validate a workspace display name accepted by `orbit workspace rename`.
pub fn validate_workspace_name(raw: &str) -> Result<String, OrbitError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(OrbitError::InvalidInput(
            "workspace name cannot be empty".to_string(),
        ));
    }
    if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(OrbitError::InvalidInput(format!(
            "workspace name '{name}' cannot look like a filesystem path"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(OrbitError::InvalidInput(format!(
            "workspace name '{name}' cannot contain control characters"
        )));
    }
    if !name.chars().any(|ch| ch.is_ascii_alphanumeric()) {
        return Err(OrbitError::InvalidInput(format!(
            "workspace name '{name}' must contain at least one letter or digit"
        )));
    }
    Ok(name.to_string())
}

/// Rename one logical workspace in place while keeping its stable `id` fixed.
///
/// The previous display name is recorded in `retired_names` so existing
/// selectors keep resolving permanently with a forwarding warning. Validation
/// refuses any collision with a live workspace id, another workspace's live
/// name, or another workspace's retired names before mutating the registry.
pub fn rename_workspace(
    registry: &mut WorkspaceRegistry,
    selector: &str,
    new_name: &str,
) -> Result<WorkspaceRename, OrbitError> {
    let new_name = validate_workspace_name(new_name)?;
    let resolved = find_workspace_with_forward(registry, selector)?
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Workspace, selector.to_string()))?;
    let workspace_id = resolved.workspace.id.clone();
    let old_name = resolved.workspace.name.clone();
    let forwarded_from = resolved.forwarded_from.map(str::to_string);

    if old_name == new_name {
        return Ok(WorkspaceRename {
            workspace_id,
            old_name,
            new_name,
            retired_names: resolved.workspace.retired_names.clone(),
            forwarded_from,
            changed: false,
        });
    }

    if let Some(conflict) = registry.workspaces.iter().find(|w| w.id == new_name) {
        return Err(OrbitError::WorkspaceError(format!(
            "cannot rename workspace '{old_name}' to '{new_name}': '{new_name}' is already the id of workspace '{}'",
            conflict.name
        )));
    }
    if let Some(conflict) = registry
        .workspaces
        .iter()
        .find(|w| w.id != workspace_id && w.name == new_name)
    {
        return Err(OrbitError::WorkspaceError(format!(
            "cannot rename workspace '{old_name}' to '{new_name}': workspace '{}' ({}) already uses that name",
            conflict.name, conflict.id
        )));
    }
    if let Some(conflict) = registry
        .workspaces
        .iter()
        .find(|w| w.id != workspace_id && w.retired_names.iter().any(|r| r == &new_name))
    {
        return Err(OrbitError::WorkspaceError(format!(
            "cannot rename workspace '{old_name}' to '{new_name}': '{new_name}' is already a retired forward for '{}' ({})",
            conflict.name, conflict.id
        )));
    }

    let workspace = registry
        .workspaces
        .iter_mut()
        .find(|w| w.id == workspace_id)
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Workspace, workspace_id.clone()))?;
    workspace
        .retired_names
        .retain(|retired| retired != &new_name);
    if old_name != workspace.id && !workspace.retired_names.contains(&old_name) {
        workspace.retired_names.push(old_name.clone());
    }
    workspace.name = new_name.clone();
    workspace.updated_at = Utc::now();
    let retired_names = workspace.retired_names.clone();

    Ok(WorkspaceRename {
        workspace_id,
        old_name,
        new_name,
        retired_names,
        forwarded_from,
        changed: true,
    })
}

/// Reconcile a local replica's workspace name and retired forwards with its
/// owner's logical workspace record, keeping `workspace_id` unchanged.
/// All conflicts are checked before changing the in-memory record.
pub fn sync_replica_workspace_name(
    registry: &mut WorkspaceRegistry,
    workspace_id: &str,
    new_name: &str,
    owner_retired_names: &[String],
) -> Result<bool, OrbitError> {
    let new_name = validate_workspace_name(new_name)?;
    let existing = super::find_workspace_by_id(registry, workspace_id)
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Workspace, workspace_id.to_string()))?;
    let old_name = existing.name.clone();
    let mut merged_retired = existing.retired_names.clone();
    if old_name != new_name && old_name != workspace_id && !merged_retired.contains(&old_name) {
        merged_retired.push(old_name.clone());
    }
    for retired in owner_retired_names {
        let trimmed = retired.trim();
        if trimmed.is_empty() || trimmed == new_name || trimmed == workspace_id {
            continue;
        }
        if !merged_retired.iter().any(|existing| existing == trimmed) {
            merged_retired.push(trimmed.to_string());
        }
    }
    merged_retired.retain(|retired| retired != &new_name && retired != workspace_id);

    if let Some(conflict) = registry
        .workspaces
        .iter()
        .find(|w| w.id != workspace_id && (w.id == new_name || w.name == new_name))
    {
        return Err(OrbitError::WorkspaceError(format!(
            "cannot sync renamed workspace '{workspace_id}' to '{new_name}': conflicts with workspace '{}' ({})",
            conflict.name, conflict.id
        )));
    }
    if let Some(conflict) = registry
        .workspaces
        .iter()
        .find(|w| w.id != workspace_id && w.retired_names.contains(&new_name))
    {
        return Err(OrbitError::InvalidInput(format!(
            "cannot sync renamed workspace '{workspace_id}' to '{new_name}': '{new_name}' is a retired forward for '{}' ({})",
            conflict.name, conflict.id
        )));
    }
    for retired in &merged_retired {
        if retired.is_empty() || retired.trim() != retired {
            return Err(OrbitError::InvalidInput(format!(
                "cannot sync workspace '{workspace_id}': previous name '{retired}' cannot be kept as a retired forward"
            )));
        }
        if let Some(conflict) = registry.workspaces.iter().find(|w| {
            w.id != workspace_id
                && (w.id == *retired
                    || w.name == *retired
                    || w.retired_names.iter().any(|r| r == retired))
        }) {
            return Err(OrbitError::WorkspaceError(format!(
                "cannot sync retired name '{retired}' for workspace '{workspace_id}': conflicts with workspace '{}' ({})",
                conflict.name, conflict.id
            )));
        }
    }

    let workspace = registry
        .workspaces
        .iter_mut()
        .find(|w| w.id == workspace_id)
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Workspace, workspace_id.to_string()))?;
    let changed = workspace.name != new_name || workspace.retired_names != merged_retired;
    if changed {
        workspace.name = new_name;
        workspace.retired_names = merged_retired;
        workspace.updated_at = Utc::now();
    }
    Ok(changed)
}

/// Registers a machine-local checkout for an existing logical workspace.
pub fn register_checkout(
    registry: &mut WorkspaceRegistry,
    checkout: WorkspaceCheckout,
) -> Result<(), OrbitError> {
    if !registry
        .workspaces
        .iter()
        .any(|workspace| workspace.id == checkout.workspace_id)
    {
        return Err(OrbitError::not_found(
            NotFoundKind::Workspace,
            checkout.workspace_id,
        ));
    }
    if registry
        .checkouts
        .iter()
        .any(|existing| existing.workspace_id == checkout.workspace_id)
    {
        return Err(OrbitError::WorkspaceError(format!(
            "local checkout for workspace '{}' already exists",
            checkout.workspace_id
        )));
    }
    if let Some(existing) = registry
        .checkouts
        .iter()
        .find(|existing| existing.repo_root == checkout.repo_root)
    {
        return Err(OrbitError::WorkspaceError(format!(
            "checkout path '{}' is already registered to workspace '{}'",
            checkout.repo_root.display(),
            existing.workspace_id
        )));
    }
    registry.checkouts.push(checkout);
    Ok(())
}

/// Reconcile a detected origin during explicit initialization of an existing workspace.
///
/// Only the declared local owner can establish a missing source identity.
/// Exact matches preserve even non-portable registered origins. Equivalent portable
/// origins preserve the registered URL (and publication fingerprint); changing a
/// registered source requires the audited rebind command.
/// All validation precedes mutation. An absent origin leaves the identity intact.
pub fn reconcile_workspace_source_remote(
    registry: &mut WorkspaceRegistry,
    workspace_id: &str,
    detected_remote: Option<&str>,
    local_machine_id: Option<&str>,
) -> Result<(), OrbitError> {
    let Some(remote) = detected_remote else {
        return Ok(());
    };
    let workspace = super::find_workspace_by_id(registry, workspace_id)
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Workspace, workspace_id.to_string()))?;
    if let Some(registered_remote) = workspace.git_remote.as_deref() {
        if registered_remote == remote
            || (validate_source_repository_fingerprint(registered_remote).is_ok()
                && validate_source_repository_fingerprint(remote).is_ok()
                && git_remotes_equivalent(registered_remote, remote).unwrap_or(false))
        {
            return Ok(());
        }
        return Err(OrbitError::WorkspaceError(format!(
            "workspace '{workspace_id}' already has a different registered source remote; from the declared owner's checkout, inspect it with `orbit workspace source-remote show --json`, then use `orbit workspace source-remote rebind --remote <URL>`"
        )));
    }
    validate_source_repository_fingerprint(remote)
        .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
    validate_source_remote_owner(registry, workspace, local_machine_id)?;
    let workspace = registry
        .workspaces
        .iter_mut()
        .find(|workspace| workspace.id == workspace_id)
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Workspace, workspace_id.to_string()))?;
    workspace.git_remote = Some(remote.to_string());
    workspace.updated_at = Utc::now();
    Ok(())
}

/// Set the registered ship mode for a resolved workspace ID.
/// Updates only the mode and timestamp on that workspace record.
pub fn rebind_workspace_ship_mode_by_id(
    registry: &mut WorkspaceRegistry,
    workspace_id: &str,
    ship_mode: ShipMode,
) -> Result<WorkspaceShipModeRebind, OrbitError> {
    let workspace = registry
        .workspaces
        .iter_mut()
        .find(|workspace| workspace.id == workspace_id)
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Workspace, workspace_id.to_string()))?;
    let previous = resolved_ship_mode(workspace);
    let previous_stored = workspace.ship_mode.clone();
    let stored = ship_mode.as_input_value();
    let changed = previous_stored.as_deref() != Some(stored);
    if changed {
        workspace.ship_mode = Some(stored.to_string());
        workspace.updated_at = Utc::now();
    }
    Ok(WorkspaceShipModeRebind {
        workspace_id: workspace_id.to_string(),
        previous,
        previous_stored,
        ship_mode,
        changed,
    })
}

/// Rebind an owned workspace's portable source-repository identity by its
/// resolved workspace ID.
///
/// Every refusal happens before the registry is mutated. Publication bindings
/// deliberately fail closed because their source fingerprint is part of the
/// published lineage; the operator must remove and recreate that binding
/// explicitly around a repository move.
pub fn rebind_workspace_source_remote_by_id(
    registry: &mut WorkspaceRegistry,
    workspace_id: &str,
    new_remote: &str,
    local_machine_id: Option<&str>,
    dry_run: bool,
) -> Result<WorkspaceSourceRemoteRebind, OrbitError> {
    validate_source_repository_fingerprint(new_remote)
        .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
    let new_repository_identity = git_remote_identity(new_remote)
        .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;

    let workspace = super::find_workspace_by_id(registry, workspace_id)
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Workspace, workspace_id.to_string()))?;
    let old_remote = workspace.git_remote.clone().ok_or_else(|| {
        OrbitError::WorkspaceError(format!(
            "workspace '{workspace_id}' has no registered source remote; set a portable Git origin on the declared owner's checkout, then run `orbit workspace init --name {} --force` there to bind its first source identity",
            workspace.name
        ))
    })?;
    let old_repository_identity = git_remote_identity(&old_remote).ok();
    let old_remote_is_portable = validate_source_repository_fingerprint(&old_remote).is_ok();

    validate_source_remote_owner(registry, workspace, local_machine_id)?;

    let changed = !old_remote_is_portable
        || old_repository_identity.as_deref() != Some(&new_repository_identity);
    let outcome = WorkspaceSourceRemoteRebind {
        workspace_id: workspace_id.to_string(),
        old_remote,
        old_repository_identity,
        new_remote: new_remote.to_string(),
        new_repository_identity,
        changed,
        dry_run,
    };
    if !changed {
        return Ok(outcome);
    }

    if let Some(binding) = registry
        .publication_bindings
        .iter()
        .find(|binding| binding.workspace_id == workspace_id)
    {
        return Err(OrbitError::WorkspaceError(format!(
            "workspace '{workspace_id}' has publication binding '{}' tied to source '{}'; refusing to rewrite publication lineage. From the declared owner's checkout, inspect it with `orbit workspace publication show --json`, record its settings, remove it with `orbit workspace publication remove --confirm`, perform the source-remote rebind, then restore it with `orbit workspace publication bind --remote <reviewed-publication-remote> --publication-id <new-publication-id> --branch <unused-publication-branch>`. Choose a fresh publication ID and a branch absent from that publication repository; `publication rebind` requires an existing binding and is for replacing its lineage",
            binding.publication_id,
            redact_git_remote(&binding.source_repository_fingerprint),
        )));
    }
    if dry_run {
        return Ok(outcome);
    }

    let workspace = registry
        .workspaces
        .iter_mut()
        .find(|workspace| workspace.id == workspace_id)
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Workspace, workspace_id.to_string()))?;
    workspace.git_remote = Some(new_remote.to_string());
    workspace.updated_at = Utc::now();

    Ok(outcome)
}

fn validate_source_remote_owner(
    registry: &WorkspaceRegistry,
    workspace: &Workspace,
    local_machine_id: Option<&str>,
) -> Result<(), OrbitError> {
    let local_machine_id = local_machine_id.ok_or_else(|| {
        OrbitError::WorkspaceError(
            "source-remote binding requires a local machine identity; run `orbit init` first"
                .to_string(),
        )
    })?;
    validate_machine_id(local_machine_id)?;
    let workspace_id = &workspace.id;
    let checkout = registry
        .checkouts
        .iter()
        .find(|checkout| checkout.workspace_id == *workspace_id)
        .ok_or_else(|| {
            OrbitError::WorkspaceError(format!(
                "workspace '{workspace_id}' has no local checkout; source-remote rebinding is owner-local"
            ))
        })?;
    match checkout.role {
        Some(WorkspaceCheckoutRole::Owner) => {}
        Some(WorkspaceCheckoutRole::Replica) => {
            return Err(OrbitError::WorkspaceError(format!(
                "workspace '{workspace_id}' is a replica checkout; bind the source remote on its declared owner machine"
            )));
        }
        None => {
            return Err(OrbitError::WorkspaceError(format!(
                "workspace '{workspace_id}' has no declared local checkout role; reassert its owner role before rebinding the source remote"
            )));
        }
    }
    let owner_machine_id = workspace.owner_machine_id.as_deref().ok_or_else(|| {
        OrbitError::WorkspaceError(format!(
            "workspace '{workspace_id}' has no declared owner; reassert its owner role before rebinding the source remote"
        ))
    })?;
    if owner_machine_id != local_machine_id {
        return Err(OrbitError::WorkspaceError(format!(
            "workspace '{workspace_id}' is owned by machine '{owner_machine_id}'; local machine '{local_machine_id}' cannot rebind its source remote"
        )));
    }

    Ok(())
}

/// Record a machine-local checkout role for an existing logical workspace.
///
/// `Owner` requires no replica owner and leaves the logical owner to be
/// declared explicitly from the validated local `machine_id`. `Replica`
/// requires an explicit non-local `owner_machine_id`, which is mirrored onto
/// both the checkout binding and the logical workspace record so the stable
/// owner identity stays consistent. The optional local identity exists only
/// for pre-machine-identity standalone compatibility. This mutates the in-memory
/// registry only; the caller persists via [`super::super::save_registry_to`], which validates a clone and
/// therefore leaves the previous file byte-valid on any contradiction. Owner
/// and replica declarations are never inferred from paths, workspace names,
/// presence, hostnames, or Git remotes.
pub fn assign_checkout_role(
    registry: &mut WorkspaceRegistry,
    id_or_name: &str,
    role: WorkspaceCheckoutRole,
    owner_machine_id: Option<&str>,
    local_machine_id: Option<&str>,
) -> Result<(), OrbitError> {
    let workspace = find_workspace(registry, id_or_name)?
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Workspace, id_or_name.to_string()))?;
    let workspace_id = workspace.id.clone();
    let declared_owner = workspace.owner_machine_id.clone();
    let checkout_index = registry
        .checkouts
        .iter()
        .position(|checkout| checkout.workspace_id == workspace_id)
        .ok_or_else(|| {
            OrbitError::WorkspaceError(format!(
                "workspace '{workspace_id}' has no local checkout binding"
            ))
        })?;

    match role {
        WorkspaceCheckoutRole::Owner => {
            if owner_machine_id.is_some() {
                return Err(OrbitError::WorkspaceError(format!(
                    "workspace '{workspace_id}' owner role does not take an owner machine_id; drop \
                     `--owner` (only `replica` names an owner)"
                )));
            }
            if let Some(local_machine_id) = local_machine_id {
                validate_machine_id(local_machine_id)?;
                if let Some(existing_owner) = declared_owner.as_deref()
                    && existing_owner != local_machine_id
                {
                    return Err(OrbitError::WorkspaceError(format!(
                        "workspace '{workspace_id}' is declared owned by machine \
                         '{existing_owner}'; local machine '{local_machine_id}' cannot assign \
                         itself the owner role"
                    )));
                }
                if declared_owner.is_none()
                    && let Some(workspace) = registry
                        .workspaces
                        .iter_mut()
                        .find(|workspace| workspace.id == workspace_id)
                {
                    workspace.owner_machine_id = Some(local_machine_id.to_string());
                }
            }
        }
        WorkspaceCheckoutRole::Replica => {
            let owner = owner_machine_id.ok_or_else(|| {
                OrbitError::WorkspaceError(format!(
                    "workspace '{workspace_id}' replica role requires an owner machine_id; pass \
                     `--owner <machine_id>` with the owner's `machine.id` (run `orbit config get \
                     machine.id` on the owner host)"
                ))
            })?;
            validate_machine_id(owner).map_err(|error| {
                OrbitError::InvalidInput(format!(
                    "owner machine_id '{owner}' is not usable ({error}); pass the owner host's \
                     `machine.id` as `--owner <machine_id>` (`orbit config get machine.id` there)"
                ))
            })?;
            if local_machine_id == Some(owner) {
                return Err(OrbitError::WorkspaceError(format!(
                    "workspace '{workspace_id}' cannot declare the local machine '{owner}' as \
                     its replica owner; `--owner` must name the other host that owns the \
                     workspace (use the owner role on the owner's own checkout)"
                )));
            }
            if let Some(existing_owner) = declared_owner.as_deref()
                && existing_owner != owner
            {
                return Err(OrbitError::WorkspaceError(format!(
                    "workspace '{workspace_id}' is already owned by machine '{existing_owner}'; \
                     refusing to rebind it to '{owner}' while assigning a replica role. To demote \
                     an owner checkout, run `ORBIT_OPERATOR=1 orbit workspace remove \
                     {workspace_id}` (registry only; `.orbit` is kept), then `orbit workspace init \
                     --role replica --owner {owner}`"
                )));
            }
            if let Some(existing_owner) = registry.checkouts[checkout_index]
                .owner_machine_id
                .as_deref()
                && existing_owner != owner
            {
                return Err(OrbitError::WorkspaceError(format!(
                    "workspace '{workspace_id}' checkout already mirrors owner machine \
                     '{existing_owner}'; refusing contradictory owner '{owner}'"
                )));
            }
            if let Some(workspace) = registry
                .workspaces
                .iter_mut()
                .find(|workspace| workspace.id == workspace_id)
            {
                workspace.owner_machine_id = Some(owner.to_string());
            }
        }
    }

    let checkout = &mut registry.checkouts[checkout_index];
    checkout.role = Some(role);
    checkout.owner_machine_id = match role {
        WorkspaceCheckoutRole::Owner => None,
        WorkspaceCheckoutRole::Replica => owner_machine_id.map(str::to_string),
    };
    Ok(())
}

/// Removes a workspace by id or name. Returns the removed workspace.
pub fn remove_workspace(
    registry: &mut WorkspaceRegistry,
    id_or_name: &str,
) -> Result<Workspace, OrbitError> {
    let workspace_id = find_workspace(registry, id_or_name)?
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Workspace, id_or_name.to_string()))?
        .id
        .clone();
    let idx = registry
        .workspaces
        .iter()
        .position(|workspace| workspace.id == workspace_id)
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Workspace, id_or_name.to_string()))?;
    let removed = registry.workspaces.remove(idx);
    registry
        .checkouts
        .retain(|checkout| checkout.workspace_id != removed.id);
    registry
        .publication_bindings
        .retain(|binding| binding.workspace_id != removed.id);
    Ok(removed)
}
