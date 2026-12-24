//! Registering a checkout in this host's workspace registry: the body of
//! `orbit workspace init`, and of the dashboard's replica registration
//! ([`register_replica`]), which calls it with a narrower request.
//!
//! One registration writes the workspace and checkout rows, binds the
//! checkout in the coordination store, seeds `.orbit/` and adds the managed
//! `.gitignore` block. It never contacts another host.

mod checkout;
mod hub_registry;
mod identity;
mod replica;

use chrono::Utc;
use orbit_common::{EnvSnapshot, OrbitError};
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
use checkout::detect_git_remote;
use identity::{
    canonical_workspace_id, conflicting_checkout_identity, identity_conflict_message,
    preserve_corrupt_workspace_identity, read_workspace_identity, registry_claims,
    reject_colliding_routine_names, validate_existing_registration,
    validate_or_recover_workspace_identity, validate_shared_root_identity,
    write_workspace_identity,
};

pub use checkout::register_checkout;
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
