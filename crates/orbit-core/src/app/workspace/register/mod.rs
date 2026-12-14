//! Registering a checkout in this host's workspace registry: the body of
//! `orbit workspace init`, and of the dashboard's replica registration
//! ([`register_replica`]), which calls it with a narrower request.
//!
//! One registration writes the workspace and checkout rows, binds the
//! checkout in the coordination store, seeds `.orbit/` and adds the managed
//! `.gitignore` block. It never contacts another host.

mod hub_registry;
mod identity;
mod replica;

use chrono::Utc;
use orbit_common::{Env, OrbitError};
use orbit_config::ConfigSeed;
use orbit_registry::workspace_registry;
use orbit_registry::{MachineIdentityState, inspect_machine_identity};
use orbit_types::identity::{validate_machine_id, validate_workspace_id};
use orbit_types::workspace::{
    Workspace, WorkspaceCheckout, WorkspaceCheckoutRole, WorkspaceStatus,
    validate_source_remote_credentials,
};
use std::path::{Path, PathBuf};

use super::{InitOptions, WorkspacePreset, ensure_orbit_gitignore_entry, init_workspace_at_root};
use crate::app::routine::RoutineSeedIdentity;
use identity::{
    canonical_workspace_id, conflicting_checkout_identity, identity_conflict_message,
    preserve_corrupt_workspace_identity, read_workspace_identity, registry_claims,
    reject_colliding_routine_names, validate_existing_registration,
    validate_or_recover_workspace_identity, validate_shared_root_identity,
    write_workspace_identity,
};

pub use hub_registry::HubCoordinationExecutor;
pub use replica::{
    AdmittedRegistration, DashboardRegistration, RegisterRefusal, RegisterReplicaError,
    RegisteredReplica, ReplicaRegistration, ReplicaWorkspace, admit_register_replica,
    register_replica,
};

/// One registration request: the checkout, where its data lives, and what
/// `orbit workspace init`'s flags declare.
pub struct CheckoutRegistration<'a> {
    /// The checkout being registered.
    pub checkout: &'a Path,
    /// Its Orbit data directory.
    pub orbit_dir: &'a Path,
    /// This host's global Orbit root.
    pub global_root: &'a Path,
    /// Explicit logical workspace id, when joining an existing workspace whose
    /// id may differ from `canonical_workspace_id(name)` (for example a renamed
    /// replica). When `None`, `init` reuses an existing valid id from the
    /// checkout registration or `.orbit/config.yaml` before deriving one from
    /// the name.
    pub id: Option<String>,
    /// The workspace name; the checkout directory's name when absent.
    pub name: Option<String>,
    /// Retired display names already carried by the logical workspace (used
    /// when registering a replica of a renamed workspace).
    pub retired_names: Vec<String>,
    /// The base branch; an existing record's, or the checked-out branch.
    pub base_branch: Option<String>,
    /// The ship mode, `pr` or `local`.
    pub ship_mode: Option<String>,
    /// The declared checkout role.
    pub role: Option<WorkspaceCheckoutRole>,
    /// The owner machine a replica follows.
    pub owner: Option<String>,
    /// Reconcile an existing registration.
    pub force: bool,
    /// A validated workspace preset.
    pub preset: Option<WorkspacePreset>,
    /// The global config seed, asked for only when the registration writes.
    pub config_seed: &'a dyn Fn() -> Option<ConfigSeed>,
}

/// What one registration wrote.
#[derive(Debug, Clone)]
pub struct RegisteredCheckout {
    /// The workspace id.
    pub id: String,
    /// The workspace name.
    pub name: String,
    /// The registered checkout.
    pub root: PathBuf,
    /// Its Orbit data directory.
    pub orbit_dir: PathBuf,
    /// This host's task prefix, when it has an identity.
    pub task_prefix: Option<String>,
    /// The checkout's recorded role.
    pub role: Option<WorkspaceCheckoutRole>,
    /// The workspace's recorded owner.
    pub owner_machine_id: Option<String>,
}

/// Register `request.checkout`, refusing before any write when a flag,
/// identity or existing registration does not allow it.
pub fn register_checkout(
    mut request: CheckoutRegistration<'_>,
    env: &Env,
) -> Result<RegisteredCheckout, OrbitError> {
    let cwd = request.checkout;
    let orbit_dir = request.orbit_dir;
    let global_root = request.global_root;
    let registry_path = workspace_registry::registry_path_for(global_root);
    let registry_path = registry_path.as_path();
    // Validate before bootstrapping any workspace state so invalid modes
    // fail closed at the command boundary.
    if let Some(mode) = request.ship_mode.as_deref() {
        crate::app::run::ShipMode::parse(mode)?;
    }
    let (local_machine_id, task_prefix) = match inspect_machine_identity(global_root)? {
        MachineIdentityState::Present(identity) => (Some(identity.id), Some(identity.task_prefix)),
        MachineIdentityState::Absent => (None, None),
    };
    let explicit_role = request.role;
    match (explicit_role, request.owner.as_deref()) {
        (None, Some(_)) => {
            return Err(OrbitError::InvalidInput(
                "--owner requires `--role replica`".to_string(),
            ));
        }
        (Some(WorkspaceCheckoutRole::Owner), Some(_)) => {
            return Err(OrbitError::InvalidInput(
                "--role owner does not take --owner".to_string(),
            ));
        }
        (Some(WorkspaceCheckoutRole::Replica), None) => {
            return Err(OrbitError::InvalidInput(
                "--role replica requires --owner <machine_id>".to_string(),
            ));
        }
        (Some(WorkspaceCheckoutRole::Replica), Some(owner)) => {
            validate_machine_id(owner).map_err(|error| {
                OrbitError::InvalidInput(format!(
                    "--owner '{owner}' is not a usable machine_id ({error}); pass the owner \
                         host's `machine.id` (`orbit config get machine.id` on that host)"
                ))
            })?;
            if local_machine_id.as_deref() == Some(owner) {
                return Err(OrbitError::InvalidInput(format!(
                    "--role replica owner '{owner}' is this local machine; `--owner` must name \
                         the other host that owns the workspace (omit --role, or pass `--role \
                         owner`, to register the owner's own checkout)"
                )));
            }
        }
        _ => {}
    }

    if let Some(explicit_id) = request.id.as_deref() {
        validate_workspace_id(explicit_id).map_err(|error| {
            OrbitError::InvalidInput(format!("invalid workspace id '{explicit_id}': {error}"))
        })?;
    }
    let requested_name = request.name;
    let explicit_id = request.id;
    let retired_names = request.retired_names;
    let git_remote = detect_git_remote(cwd, env)?;
    let default_base_branch = checked_out_branch(cwd, env)?;
    // Every read of the registry below feeds the write at the end; the lock
    // keeps a concurrent sweep or init from saving over this registration.
    let (id, name, reconciling_existing, registered_shared_root, checkout_role, owner_machine_id) =
        workspace_registry::with_registry_lock(registry_path, || {
            let mut registry = workspace_registry::load_registry_from(registry_path)?;
            let registered_shared_root = global_root == orbit_dir
                && registry
                    .checkouts
                    .iter()
                    .any(|checkout| checkout.orbit_dir == orbit_dir);
            if registered_shared_root {
                validate_shared_root_identity(orbit_dir)?;
            }

            let existing_checkout = registry
                .checkouts
                .iter()
                .find(|checkout| checkout.repo_root == cwd);
            let existing_by_checkout = existing_checkout.and_then(|checkout| {
                registry
                    .workspaces
                    .iter()
                    .find(|workspace| workspace.id == checkout.workspace_id)
            });

            let name = requested_name.clone().unwrap_or_else(|| {
                existing_by_checkout
                    .map(|workspace| workspace.name.clone())
                    .unwrap_or_else(|| dir_name_or_fallback(cwd))
            });
            let id = if let Some(explicit_id) = explicit_id.clone() {
                explicit_id
            } else if let Some(existing_workspace) = existing_by_checkout {
                existing_workspace.id.clone()
            } else if !registered_shared_root
                && let Ok(Some(stored)) = read_workspace_identity(orbit_dir)
                && validate_workspace_id(&stored.workspace_id).is_ok()
                && !registry_claims(&registry, &stored.workspace_id)
            {
                stored.workspace_id
            } else {
                canonical_workspace_id(&name)
            };

            let existing_workspace = registry
                .workspaces
                .iter()
                .find(|workspace| workspace.id == id);
            // Registration never renames a registered workspace: that is
            // `orbit workspace rename`, which keeps the old name forwarding.
            if let Some(existing) = existing_workspace
                && let Some(requested) = requested_name.as_deref()
                && requested != existing.name
            {
                return Err(OrbitError::WorkspaceError(format!(
                    "workspace '{id}' is registered as '{}', not '{requested}'; rename it with `orbit workspace rename {} {requested}` or rerun without --name",
                    existing.name, existing.name
                )));
            }
            let reconciling_existing = existing_workspace.is_some() || existing_checkout.is_some();
            // The delivery defaults are rendered against the base branch
            // this registration will record, so the seeded file and the
            // registry never disagree about which branch is observed.
            let seeded_base_branch = request
                .base_branch
                .clone()
                .or_else(|| existing_workspace.map(|workspace| workspace.base_branch.clone()))
                .unwrap_or_else(|| default_base_branch.clone());
            let seeded_ship_mode = request
                .ship_mode
                .as_deref()
                .map(crate::app::run::ShipMode::parse)
                .transpose()?
                .or_else(|| existing_workspace.map(crate::app::run::resolved_ship_mode))
                .unwrap_or(crate::app::run::ShipMode::Pr);
            // Seeded routine names are suffixed with the registered workspace
            // name, not the checkout directory, so two checkouts sharing a
            // basename stay distinct on one host [ORB-12107]. Validate the
            // name before any write. Cron definitions are machine-independent
            // [ORB-12236]; the state-triggered task-pilot default names this
            // host as its owner and the branch above as what it observes
            // [ORB-12745]. An uninitialized host seeds none, because
            // `orbit init` owns the host state the clock evaluates them against.
            let routine_identity = local_machine_id
                .as_deref()
                .map(|machine_id| RoutineSeedIdentity::new(&name, machine_id, &seeded_base_branch))
                .transpose()?;

            if reconciling_existing && !request.force {
                return Err(OrbitError::WorkspaceError(format!(
                    "workspace registration already exists for '{}' or '{}'; rerun with --force to reconcile it",
                    id,
                    cwd.display()
                )));
            }

            if !reconciling_existing && let Some(remote) = git_remote.as_deref() {
                validate_source_remote_credentials(remote)
                    .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
            }

            let mut identity_recovery = None;
            if reconciling_existing {
                validate_existing_registration(
                    existing_workspace,
                    existing_checkout,
                    cwd,
                    orbit_dir,
                    &id,
                )?;
                // Validate role declarations before bootstrap as well: a
                // refused owner/replica change must not refresh local state
                // while attempting to establish a first source identity.
                if let Some(role) = explicit_role {
                    workspace_registry::assign_checkout_role(
                        &mut registry,
                        &id,
                        role,
                        request.owner.as_deref(),
                        local_machine_id.as_deref(),
                    )?;
                }
                workspace_registry::reconcile_workspace_source_remote(
                    &mut registry,
                    &id,
                    git_remote.as_deref(),
                    local_machine_id.as_deref(),
                )?;
                if !registered_shared_root {
                    identity_recovery = validate_or_recover_workspace_identity(orbit_dir, &id)?;
                }
            } else if !registered_shared_root
                && let Some(retained) = conflicting_checkout_identity(orbit_dir, &id)?
            {
                // A checkout can carry an identity the registry never recorded:
                // any command that opens a runtime in an uninitialized checkout
                // seeds a bootstrap id. Replacing one is explicit reconciliation,
                // so it needs --force — but --force must not detach an identity a
                // durable registration still claims.
                if !request.force {
                    return Err(OrbitError::WorkspaceError(format!(
                        "{}; rerun with --force to reconcile it",
                        identity_conflict_message(&retained, orbit_dir, &id)
                    )));
                }
                if registry_claims(&registry, &retained) {
                    return Err(OrbitError::WorkspaceError(format!(
                        "cannot reconcile workspace '{}': checkout identity '{}' at '{}' is claimed by an existing registration",
                        id,
                        retained,
                        orbit_dir.join("config.yaml").display()
                    )));
                }
            }

            if let Some(identity) = routine_identity.as_ref() {
                reject_colliding_routine_names(&registry, &id, orbit_dir, identity, &name)?;
            }

            init_workspace_at_root(
                env,
                orbit_dir,
                InitOptions {
                    refresh_defaults: true,
                    global_root_override: Some(global_root.to_path_buf()),
                    routine_seed_identity: routine_identity.clone(),
                    workspace_base_branch: Some(seeded_base_branch),
                    workspace_ship_mode: Some(seeded_ship_mode),
                    // Host detection is the caller's concern: Core seeds config from
                    // the families its adapter reports, never by probing PATH itself.
                    config_seed: (request.config_seed)(),
                    workspace_preset: request.preset.take(),
                    ..Default::default()
                },
            )?;
            ensure_orbit_gitignore_entry(cwd, orbit_dir)?;
            let mut checkout_added = false;
            if let Some(existing) = registry.workspaces.iter_mut().find(|w| w.id == id) {
                if let Some(ship_mode) = request.ship_mode {
                    existing.ship_mode = Some(ship_mode);
                }
                if let Some(base_branch) = request.base_branch {
                    existing.base_branch = base_branch;
                }
                existing.updated_at = Utc::now();
                if let Some(checkout) = registry
                    .checkouts
                    .iter_mut()
                    .find(|checkout| checkout.workspace_id == id)
                {
                    checkout.repo_root = cwd.to_path_buf();
                    checkout.orbit_dir = orbit_dir.to_path_buf();
                } else {
                    workspace_registry::register_checkout(
                        &mut registry,
                        unassigned_checkout(&id, cwd, orbit_dir),
                    )?;
                    checkout_added = true;
                }
            } else {
                let now = Utc::now();
                let ws = Workspace {
                    id: id.clone(),
                    name: name.clone(),
                    retired_names: retired_names.clone(),
                    // The explicit role assignment below writes owner identity
                    // and checkout role together before this registry is saved.
                    owner_machine_id: None,
                    git_remote,
                    ship_mode: request.ship_mode,
                    base_branch: request.base_branch.unwrap_or(default_base_branch),
                    status: WorkspaceStatus::Active,
                    created_at: now,
                    updated_at: now,
                };
                workspace_registry::register_workspace(&mut registry, ws)?;
                workspace_registry::register_checkout(
                    &mut registry,
                    unassigned_checkout(&id, cwd, orbit_dir),
                )?;
                checkout_added = true;
            }

            // A new checkout defaults compatibly to the local owner. An explicit
            // replica declaration supplies its stable owner in this same in-memory
            // mutation, so no transient local-owner binding is ever persisted.
            if checkout_added || (!reconciling_existing && explicit_role.is_some()) {
                let assigned_role = explicit_role.unwrap_or(WorkspaceCheckoutRole::Owner);
                workspace_registry::assign_checkout_role(
                    &mut registry,
                    &id,
                    assigned_role,
                    request.owner.as_deref(),
                    local_machine_id.as_deref(),
                )?;
            }
            HubCoordinationExecutor::register_workspace(global_root, &id, &name)?;
            // A first checkout for this data dir must land in sqlite before the
            // JSON catalog is saved. Shared-root follow-on checkouts reuse one
            // orbit_dir (UNIQUE) and must not steal that row. `--force` rebinds
            // a leftover synthetic parent(data-dir) mint.
            if !registered_shared_root {
                HubCoordinationExecutor::bind_checkout(
                    global_root,
                    &id,
                    &name,
                    cwd,
                    orbit_dir,
                    request.force,
                )?;
            }
            let checkout_role = registry
                .checkouts
                .iter()
                .find(|checkout| checkout.workspace_id == id)
                .and_then(|checkout| checkout.role);
            let owner_machine_id = registry
                .workspaces
                .iter()
                .find(|workspace| workspace.id == id)
                .and_then(|workspace| workspace.owner_machine_id.clone());
            workspace_registry::save_registry_to(&registry, registry_path)?;
            if let Some(recovery) = identity_recovery {
                preserve_corrupt_workspace_identity(orbit_dir, &recovery)?;
                write_workspace_identity(orbit_dir, &id)?;
            }
            Ok((
                id,
                name,
                reconciling_existing,
                registered_shared_root,
                checkout_role,
                owner_machine_id,
            ))
        })?;
    if !reconciling_existing && !registered_shared_root {
        write_workspace_identity(orbit_dir, &id)?;
    }

    Ok(RegisteredCheckout {
        id,
        name,
        root: cwd.to_path_buf(),
        orbit_dir: orbit_dir.to_path_buf(),
        task_prefix,
        role: checkout_role,
        owner_machine_id,
    })
}

fn dir_name_or_fallback(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("default")
        .to_string()
}

/// The `origin` URL, or `None` when there is none. A Git that timed out is
/// an error, never read as no remote; one that could not start (no `git` on
/// `PATH`) is logged and reads as no remote.
fn detect_git_remote(cwd: &Path, env: &Env) -> Result<Option<String>, OrbitError> {
    match orbit_common::fs::git::run_git(env, cwd, &["remote", "get-url", "origin"]) {
        Ok(output) => Ok(output.success.then(|| output.stdout.trim().to_string())),
        Err(error @ OrbitError::ProcessTimeout { .. }) => Err(error),
        Err(error) => {
            tracing::warn!("cannot read the origin remote URL: {error}");
            Ok(None)
        }
    }
}

/// Returns the current local branch for a newly registered checkout.
///
/// An explicit `--base-branch` always wins. Repositories without a checked-out
/// branch retain the long-standing `main` fallback. A Git that timed out is an
/// error rather than that fallback.
fn checked_out_branch(cwd: &Path, env: &Env) -> Result<String, OrbitError> {
    let branch = match orbit_common::fs::git::run_git(env, cwd, &["branch", "--show-current"]) {
        Ok(output) if output.success => output.stdout.trim().to_string(),
        Ok(_) => String::new(),
        Err(error @ OrbitError::ProcessTimeout { .. }) => return Err(error),
        Err(error) => {
            tracing::warn!("cannot read the checked-out branch: {error}");
            String::new()
        }
    };
    Ok(if branch.is_empty() {
        "main".to_string()
    } else {
        branch
    })
}

fn unassigned_checkout(
    workspace_id: &str,
    repo_root: &Path,
    orbit_dir: &Path,
) -> WorkspaceCheckout {
    WorkspaceCheckout {
        workspace_id: workspace_id.to_string(),
        repo_root: repo_root.to_path_buf(),
        orbit_dir: orbit_dir.to_path_buf(),
        role: None,
        owner_machine_id: None,
        path_overrides: Vec::new(),
    }
}
