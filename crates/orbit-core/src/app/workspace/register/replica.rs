//! The dashboard's replica registration, `POST /api/workspaces`: a narrower
//! request than `orbit workspace init` that ends in the same
//! [`register_checkout`](super::register_checkout).
//!
//! It registers a replica only, has no `force`, and offers none of init's
//! extras. Every check runs before any write. With `owner_ssh` and no host
//! entry for the owner, it adds that one entry through the host add
//! operation, kept only when the probed host is the owner. It never renames
//! or removes a host entry.

use orbit_common::governance::authorization::DASHBOARD_WORKSPACE_REGISTER;
use orbit_common::{Env, HostRegistryCode, OrbitError};
use orbit_registry::hosts::{HostEntry, load_host_registry};
use orbit_registry::workspace_registry;
use orbit_registry::{MachineIdentityState, inspect_machine_identity};
use orbit_types::identity::{validate_machine_id, validate_workspace_id};
use orbit_types::workflow::resolved_ship_mode;
use orbit_types::workspace::{
    WorkspaceCheckoutRole, git_remote_identity, git_remotes_equivalent,
    validate_source_remote_credentials,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use super::{
    CheckoutRegistration, conflicting_checkout_identity, detect_git_remote,
    identity_conflict_message, register_checkout, reject_colliding_routine_names,
};
use crate::app::exec::{self, DashboardOrigin, DashboardRow, Operation, Session};
use crate::app::host::{HostRow, Ports, Probe, ProbedHost, add_host};
use crate::app::routine::{RoutineSeedIdentity, rename_host_routine_source};
use crate::app::run::ShipMode;
use crate::app::workspace::{orbit_gitignore_entry_needed, store_opener};

/// The workspace a replica joins, as its owner records it.
#[derive(Debug, Clone)]
pub struct ReplicaWorkspace {
    /// The stable workspace id (which stays fixed if the workspace is renamed).
    pub id: String,
    /// The current registered display name.
    pub name: String,
    /// Retired display names previously held by the workspace on its owner.
    pub retired_names: Vec<String>,
    /// The base branch.
    pub base_branch: String,
    /// The ship mode, `pr` or `local`.
    pub ship_mode: String,
    /// The owner's source remote, which the checkout's `origin` must match.
    pub git_remote: String,
}

/// One dashboard registration request.
#[derive(Debug, Clone)]
pub struct ReplicaRegistration {
    /// The checkout: absolute, or `~/…` under this host's home directory.
    pub root: String,
    /// The owner's `machine_id`.
    pub owner: String,
    /// The workspace, as the owner records it.
    pub workspace: ReplicaWorkspace,
    /// The SSH target this host reaches the owner with, for a host entry.
    pub owner_ssh: Option<String>,
    /// Validate and report; write nothing.
    pub dry_run: bool,
    /// The requested role; only `replica` is accepted.
    pub role: Option<String>,
}

/// Who sent a dashboard registration, for its `dashboard.operations` row.
pub struct DashboardRegistration {
    /// The serving session.
    pub session: Session,
    /// The request's origin.
    pub origin: DashboardOrigin,
    /// The caller the serving dashboard forwarded, or this session's own.
    pub caller: Option<String>,
}

/// Why a registration was refused before it wrote anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterRefusal {
    /// A field is malformed.
    InvalidInput,
    /// The request asked for an owner registration.
    RoleNotReplica,
    /// The checkout path does not exist.
    RootMissing,
    /// The path is not the top of a git work tree.
    NotGitWorkTree,
    /// The checkout has no `origin`.
    OriginMissing,
    /// The checkout's `origin` names another repository.
    OriginMismatch,
    /// The owner is this host.
    OwnerIsLocal,
    /// The path is registered with other values.
    PathRegistered,
    /// The workspace is registered here at another path.
    WorkspaceRegistered,
    /// The checkout retains another workspace's identity.
    IdentityConflict,
}

impl RegisterRefusal {
    /// The wire code.
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::RoleNotReplica => "role_not_replica",
            Self::RootMissing => "root_missing",
            Self::NotGitWorkTree => "not_git_work_tree",
            Self::OriginMissing => "origin_missing",
            Self::OriginMismatch => "origin_mismatch",
            Self::OwnerIsLocal => "owner_is_local",
            Self::PathRegistered => "path_registered",
            Self::WorkspaceRegistered => "workspace_registered",
            Self::IdentityConflict => "identity_conflict",
        }
    }
}

/// A refused or failed registration.
#[derive(Debug, thiserror::Error)]
pub enum RegisterReplicaError {
    /// Refused before any write.
    #[error("{code}: {message}", code = .refusal.code())]
    Refused {
        /// Which check refused.
        refusal: RegisterRefusal,
        /// What it found.
        message: String,
    },
    /// The host entry or the registration failed.
    #[error(transparent)]
    Failed(#[from] OrbitError),
}

impl RegisterReplicaError {
    fn refused(refusal: RegisterRefusal, message: impl Into<String>) -> Self {
        Self::Refused {
            refusal,
            message: message.into(),
        }
    }
}

/// What a registration wrote, or with `dry_run` would write.
#[derive(Debug, Clone, Serialize)]
pub struct RegisteredReplica {
    /// `would_register`, `registered` or `already_registered`.
    pub outcome: &'static str,
    /// Whether this was a dry run.
    pub dry_run: bool,
    /// The workspace id.
    pub workspace_id: String,
    /// The workspace name.
    pub name: String,
    /// The checkout's absolute path.
    pub root: PathBuf,
    /// Its Orbit data directory.
    pub orbit_dir: PathBuf,
    /// The owner's `machine_id`.
    pub owner_machine_id: String,
    /// The base branch recorded.
    pub base_branch: String,
    /// The ship mode recorded.
    pub ship_mode: String,
    /// Whether `.orbit/` is (or would be) added to the checkout's `.gitignore`,
    /// leaving a tracked file modified.
    pub gitignore_entry_added: bool,
    /// The owner's host entry: `present`, `added`, `would_add` or `missing`.
    pub host_entry: &'static str,
    /// Whether this request added a host entry.
    pub host_entry_added: bool,
    /// The host entry's name, when there is one.
    pub host_entry_name: Option<String>,
    /// What the registration writes, in order.
    pub writes: Vec<&'static str>,
}

/// Every check a registration makes before it writes, and what it found.
struct Plan {
    root: PathBuf,
    orbit_dir: PathBuf,
    already_registered: bool,
    rename_sync_needed: bool,
    gitignore_entry_added: bool,
    host_entry: &'static str,
    host_entry_name: Option<String>,
}

impl Plan {
    fn report(self, request: &ReplicaRegistration) -> RegisteredReplica {
        let outcome = if self.already_registered {
            "already_registered"
        } else if request.dry_run {
            "would_register"
        } else {
            "registered"
        };
        let mut writes = Vec::new();
        if !self.already_registered {
            if matches!(self.host_entry, "would_add" | "added") {
                writes.push("host_entry");
            }
            writes.extend(["registry", "coordination", "orbit_dir"]);
            if self.gitignore_entry_added {
                writes.push("gitignore");
            }
        }
        let workspace = &request.workspace;
        RegisteredReplica {
            outcome,
            dry_run: request.dry_run,
            workspace_id: workspace.id.clone(),
            name: workspace.name.clone(),
            root: self.root,
            orbit_dir: self.orbit_dir,
            owner_machine_id: request.owner.clone(),
            base_branch: workspace.base_branch.clone(),
            ship_mode: workspace.ship_mode.clone(),
            gitignore_entry_added: self.gitignore_entry_added,
            host_entry: self.host_entry,
            host_entry_added: self.host_entry == "added",
            host_entry_name: self.host_entry_name,
            writes,
        }
    }
}

/// The host add probe, kept only when the target answers as the owner.
struct OwnerOnly<'a> {
    inner: &'a dyn Probe,
    owner: &'a str,
}

impl Probe for OwnerOnly<'_> {
    fn remote_row(&self, target: &HostEntry, caller_machine_id: &str) -> HostRow {
        self.inner.remote_row(target, caller_machine_id)
    }

    fn doctor_row(&self, target: &HostEntry, caller_machine_id: &str) -> HostRow {
        self.inner.doctor_row(target, caller_machine_id)
    }

    fn probe_ssh(&self, ssh: &str, caller_machine_id: &str) -> Result<ProbedHost, OrbitError> {
        let live = self.inner.probe_ssh(ssh, caller_machine_id)?;
        if live.machine_id != self.owner {
            return Err(OrbitError::host_registry(
                HostRegistryCode::HostIdentityMismatch,
                format!(
                    "'{ssh}' answered as machine_id {}, not the owner {}; no host entry was \
                     added and nothing was registered",
                    live.machine_id, self.owner
                ),
            ));
        }
        Ok(live)
    }
}

/// A dashboard registration whose session holds the operator capability: the
/// only value [`register_replica`] accepts, so a request cannot reach the
/// write without [`admit_register_replica`] having decided it.
pub struct AdmittedRegistration(DashboardRegistration);

/// Authorize `audit.session` against `&DASHBOARD_WORKSPACE_REGISTER` before
/// the request body is read, recording one denied `dashboard.operations` row
/// on refusal.
///
/// An authorized session records nothing here; [`register_replica`] records
/// the registration's outcome once it runs.
pub fn admit_register_replica(
    global_root: &Path,
    env: &Env,
    audit: DashboardRegistration,
) -> Result<AdmittedRegistration, OrbitError> {
    exec::admit_global_request(
        Some(global_root),
        env,
        audit.session,
        Operation::dashboard_read("workspace", "register-replica")
            .requires(&DASHBOARD_WORKSPACE_REGISTER)
            .dashboard_row(
                &DASHBOARD_WORKSPACE_REGISTER,
                "unread",
                json!({"caller": audit.caller}),
                audit.origin.clone(),
            ),
    )?;
    Ok(AdmittedRegistration(audit))
}

/// Register `request.root` as a replica, or with `dry_run` report what that
/// would write, and leave one `dashboard.operations` row either way.
pub fn register_replica(
    ports: Ports<'_>,
    global_root: &Path,
    env: &Env,
    admitted: AdmittedRegistration,
    request: ReplicaRegistration,
) -> Result<RegisteredReplica, RegisterReplicaError> {
    let audit = admitted.0;
    let arguments = json!({
        "caller": audit.caller,
        "workspace": request.workspace.id,
        "root": request.root,
        "owner": request.owner,
        "owner_ssh": request.owner_ssh,
        "dry_run": request.dry_run,
        "host_entry_added": false,
    });
    let mut origin = audit.origin;
    origin
        .workspace
        .get_or_insert_with(|| request.workspace.id.clone());
    let operation = Operation::dashboard_read("workspace", "register-replica")
        .requires(&DASHBOARD_WORKSPACE_REGISTER)
        .dashboard_row(
            &DASHBOARD_WORKSPACE_REGISTER,
            request.workspace.id.clone(),
            arguments,
            origin,
        );
    exec::run_global(
        global_root,
        env,
        audit.session,
        operation,
        |mut arguments| {
            let mut host_entry_added = false;
            let result = run(ports, global_root, env, &request, &mut host_entry_added);
            if let Some(object) = arguments.as_object_mut() {
                // A request that added the entry and then failed still wrote it.
                object.insert("host_entry_added".into(), Value::Bool(host_entry_added));
                if let Ok(registered) = &result {
                    object.insert("root".into(), json!(registered.root));
                    object.insert("outcome".into(), json!(registered.outcome));
                }
            }
            let row = DashboardRow {
                failure: result.as_ref().err().map(ToString::to_string),
                target: None,
                arguments,
            };
            (result, row)
        },
    )
}

fn run(
    ports: Ports<'_>,
    global_root: &Path,
    env: &Env,
    request: &ReplicaRegistration,
    host_entry_added: &mut bool,
) -> Result<RegisteredReplica, RegisterReplicaError> {
    let plan = plan(global_root, env, request)?;
    if plan.already_registered && !plan.rename_sync_needed || request.dry_run {
        return Ok(plan.report(request));
    }
    if plan.already_registered && plan.rename_sync_needed {
        let registry_path = workspace_registry::registry_path_for(global_root);
        workspace_registry::with_registry_lock(&registry_path, || {
            let mut registry =
                workspace_registry::load_registry_from_read_only(&registry_path)?.registry;
            let new_name = request.workspace.name.trim();
            let old_name =
                workspace_registry::find_workspace_by_id(&registry, &request.workspace.id)
                    .map(|recorded| recorded.name.clone());
            let changed = workspace_registry::sync_replica_workspace_name(
                &mut registry,
                &request.workspace.id,
                new_name,
                &request.workspace.retired_names,
            )?;
            if changed {
                // Host-local breaker and fire rows are keyed by workspace name;
                // move them before the registry save so a failure here leaves the
                // rename pending for a retry rather than hiding open breakers.
                if let Some(old_name) = old_name.filter(|old| old != new_name) {
                    rename_host_routine_source(
                        store_opener(),
                        env,
                        global_root,
                        &old_name,
                        new_name,
                    )?;
                }
                workspace_registry::save_registry_to(&registry, &registry_path)?;
            }
            Ok(())
        })?;
        return Ok(plan.report(request));
    }
    let mut plan = plan;
    if plan.host_entry == "would_add"
        && let Some(ssh) = request.owner_ssh.as_deref()
    {
        let probe = OwnerOnly {
            inner: ports.probe,
            owner: &request.owner,
        };
        let change = add_host(
            Ports {
                probe: &probe,
                pull_drains: ports.pull_drains,
            },
            global_root,
            ssh,
            None,
        )?;
        *host_entry_added = true;
        plan.host_entry = "added";
        plan.host_entry_name = Some(change.entry.name);
    }
    let workspace = &request.workspace;
    let no_seed = || None;
    register_checkout(
        CheckoutRegistration {
            checkout: &plan.root,
            orbit_dir: &plan.orbit_dir,
            global_root,
            id: Some(workspace.id.clone()),
            name: Some(workspace.name.clone()),
            retired_names: workspace.retired_names.clone(),
            base_branch: Some(workspace.base_branch.clone()),
            ship_mode: Some(workspace.ship_mode.clone()),
            role: Some(WorkspaceCheckoutRole::Replica),
            owner: Some(request.owner.clone()),
            force: false,
            preset: None,
            config_seed: &no_seed,
        },
        env,
    )?;
    Ok(plan.report(request))
}

fn plan(
    global_root: &Path,
    env: &Env,
    request: &ReplicaRegistration,
) -> Result<Plan, RegisterReplicaError> {
    use RegisterRefusal as R;
    let workspace = &request.workspace;
    if let Some(role) = request.role.as_deref()
        && role != WorkspaceCheckoutRole::Replica.as_str()
    {
        return Err(RegisterReplicaError::refused(
            R::RoleNotReplica,
            format!(
                "role '{role}' is refused: the dashboard registers a replica only, and a \
                 workspace is created with `orbit workspace init` on its owner"
            ),
        ));
    }
    validate_machine_id(&request.owner).map_err(|error| {
        RegisterReplicaError::refused(
            R::InvalidInput,
            format!(
                "owner '{}' is not a usable machine_id ({error})",
                request.owner
            ),
        )
    })?;
    validate_workspace_id(&workspace.id).map_err(|error| {
        RegisterReplicaError::refused(
            R::InvalidInput,
            format!("workspace id '{}' is invalid ({error})", workspace.id),
        )
    })?;
    workspace_registry::validate_workspace_name(&workspace.name)
        .map_err(|error| RegisterReplicaError::refused(R::InvalidInput, error.to_string()))?;
    if workspace.base_branch.trim().is_empty() {
        return Err(RegisterReplicaError::refused(
            R::InvalidInput,
            "workspace base_branch is empty",
        ));
    }
    let ship_mode = ShipMode::parse(&workspace.ship_mode)
        .map_err(|error| RegisterReplicaError::refused(R::InvalidInput, error.to_string()))?;
    if let MachineIdentityState::Present(identity) = inspect_machine_identity(global_root)?
        && identity.id == request.owner
    {
        return Err(RegisterReplicaError::refused(
            R::OwnerIsLocal,
            format!(
                "owner '{}' is this host; a replica follows another host's workspace",
                request.owner
            ),
        ));
    }

    let root = checkout_root(&request.root, env)?;
    let orbit_dir = root.join(".orbit");
    let origin = match detect_git_remote(&root, env)? {
        None => {
            return Err(RegisterReplicaError::refused(
                R::OriginMissing,
                format!(
                    "'{}' has no `origin` remote, so it cannot be told apart from another \
                     repository",
                    root.display()
                ),
            ));
        }
        Some(origin) => origin,
    };
    // A listing placeholder (`***`, `<local-path>`) or any other value with no
    // Git identity cannot be compared with the checkout. That is the owner's
    // remote, not a mismatch of this checkout's `origin`.
    if git_remote_identity(&workspace.git_remote).is_err() {
        return Err(RegisterReplicaError::refused(
            R::InvalidInput,
            "the workspace remote is redacted or not a usable Git remote; register this \
             replica from a terminal on this host",
        ));
    }
    if !git_remotes_equivalent(&origin, &workspace.git_remote).unwrap_or(false) {
        return Err(RegisterReplicaError::refused(
            R::OriginMismatch,
            format!(
                "the `origin` of '{}' is not the workspace's remote",
                root.display()
            ),
        ));
    }

    // Observational: planning (a dry run, or a refusal) must not persist a
    // registry migration. `register_checkout` migrates under the registry lock
    // when an accepted request writes.
    let mut registry = workspace_registry::load_registry_from_read_only(
        &workspace_registry::registry_path_for(global_root),
    )?
    .registry;
    let mut already_registered = false;
    let mut rename_sync_needed = false;
    if let Some(checkout) = registry
        .checkouts
        .iter()
        .find(|checkout| checkout.repo_root == root)
    {
        let recorded = workspace_registry::find_workspace_by_id(&registry, &checkout.workspace_id);
        let same_replica_binding = checkout.workspace_id == workspace.id
            && checkout.role == Some(WorkspaceCheckoutRole::Replica)
            && checkout.owner_machine_id.as_deref() == Some(request.owner.as_str())
            && checkout.orbit_dir == orbit_dir
            && recorded.is_some_and(|recorded| {
                recorded.base_branch == workspace.base_branch
                    && resolved_ship_mode(recorded) == ship_mode
            });
        if !same_replica_binding {
            return Err(RegisterReplicaError::refused(
                R::PathRegistered,
                format!(
                    "'{}' is already registered as workspace '{}' with other values; change it \
                     from a terminal on this host",
                    root.display(),
                    checkout.workspace_id
                ),
            ));
        }
        already_registered = true;
        if let Some(recorded) = recorded
            && (recorded.name != workspace.name
                || workspace
                    .retired_names
                    .iter()
                    .any(|retired| !recorded.retired_names.contains(retired)))
        {
            // Preflight the same mutation that run rechecks under the lock.
            // This snapshot is discarded and planning leaves the registry untouched.
            rename_sync_needed = workspace_registry::sync_replica_workspace_name(
                &mut registry,
                &workspace.id,
                &workspace.name,
                &workspace.retired_names,
            )?;
        }
    } else if let Some(checkout) = registry
        .checkouts
        .iter()
        .find(|checkout| checkout.workspace_id == workspace.id)
    {
        return Err(RegisterReplicaError::refused(
            R::WorkspaceRegistered,
            format!(
                "workspace '{}' is already registered on this host at '{}'",
                workspace.id,
                checkout.repo_root.display()
            ),
        ));
    }

    if !already_registered {
        // The checks `register_checkout` makes inside the registry lock for a
        // new workspace, run here so a refusal precedes the host entry write.
        let registered_shared_root = global_root == orbit_dir
            && registry
                .checkouts
                .iter()
                .any(|checkout| checkout.orbit_dir == orbit_dir);
        if !registered_shared_root
            && let Some(retained) = conflicting_checkout_identity(&orbit_dir, &workspace.id)?
        {
            return Err(RegisterReplicaError::refused(
                R::IdentityConflict,
                identity_conflict_message(&retained, &orbit_dir, &workspace.id),
            ));
        }
        validate_source_remote_credentials(&origin)
            .map_err(|error| RegisterReplicaError::refused(R::InvalidInput, error.to_string()))?;
        if let MachineIdentityState::Present(identity) = inspect_machine_identity(global_root)? {
            let seed =
                RoutineSeedIdentity::new(&workspace.name, &identity.id, &workspace.base_branch)
                    .map_err(|error| {
                        RegisterReplicaError::refused(R::InvalidInput, error.to_string())
                    })?;
            reject_colliding_routine_names(
                &registry,
                &workspace.id,
                &orbit_dir,
                &seed,
                &workspace.name,
            )
            .map_err(|error| RegisterReplicaError::refused(R::InvalidInput, error.to_string()))?;
        }
    }

    let hosts = load_host_registry(global_root)?;
    let entry: Option<&HostEntry> = hosts
        .hosts()
        .entries()
        .iter()
        .find(|entry| entry.machine_id == request.owner);
    let (host_entry, host_entry_name) = match (entry, request.owner_ssh.as_deref()) {
        (Some(entry), _) => ("present", Some(entry.name.clone())),
        (None, Some(_)) if !already_registered => ("would_add", None),
        (None, _) => ("missing", None),
    };
    let gitignore_entry_added =
        !already_registered && orbit_gitignore_entry_needed(&root, &orbit_dir)?;
    Ok(Plan {
        root,
        orbit_dir,
        already_registered,
        rename_sync_needed,
        gitignore_entry_added,
        host_entry,
        host_entry_name,
    })
}

/// The checkout `raw` names: absolute or `~/…`, existing, and the top of a
/// git work tree.
fn checkout_root(raw: &str, env: &Env) -> Result<PathBuf, RegisterReplicaError> {
    use RegisterRefusal as R;
    let raw = raw.trim();
    let path = match raw.strip_prefix("~/") {
        Some(rest) => orbit_common::fs::path::home_dir(env)?.join(rest),
        None => PathBuf::from(raw),
    };
    if !path.is_absolute() {
        return Err(RegisterReplicaError::refused(
            R::InvalidInput,
            format!("root '{raw}' is not an absolute path"),
        ));
    }
    let root = path.canonicalize().map_err(|_| {
        RegisterReplicaError::refused(
            R::RootMissing,
            format!("'{}' does not exist on this host", path.display()),
        )
    })?;
    if !root.is_dir() {
        return Err(RegisterReplicaError::refused(
            R::RootMissing,
            format!("'{}' is not a directory", root.display()),
        ));
    }
    let toplevel =
        match orbit_common::fs::git::run_git(env, &root, &["rev-parse", "--show-toplevel"]) {
            Ok(output) if output.success => Some(PathBuf::from(output.stdout.trim())),
            Ok(_) => None,
            Err(error @ OrbitError::ProcessTimeout { .. }) => return Err(error.into()),
            Err(error) => {
                tracing::warn!("cannot read the git work tree: {error}");
                None
            }
        };
    if toplevel.and_then(|top| top.canonicalize().ok()).as_deref() != Some(root.as_path()) {
        return Err(RegisterReplicaError::refused(
            R::NotGitWorkTree,
            format!("'{}' is not the top of a git work tree", root.display()),
        ));
    }
    Ok(root)
}
