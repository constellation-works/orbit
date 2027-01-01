//! The four runtime layers. Composition opens each from the one below.
//! Applications borrow the lowest layer that gives them the capabilities
//! they use. No layer depends on an application or protocol adapter.

#![deny(clippy::print_stderr, clippy::print_stdout)]
// Legacy runtime command surfaces still need a focused documentation pass.
#![allow(missing_docs)]
// Unit tests use unwrap/expect for fixture setup; production call sites remain linted.
#![cfg_attr(test, allow(clippy::expect_used, clippy::unwrap_used))]
#![cfg_attr(
    not(any(test, feature = "test-support")),
    deny(clippy::disallowed_methods)
)]

pub mod base;
pub mod host;
pub mod run;
pub mod stored;

/// Compatibility re-exports for actor identity, admitted settings and stores.
pub mod context {
    pub use crate::base::actor::{
        ActorIdentity, ActorKind, resolve_write_actor_label, trusted_write_identity,
    };
    pub use crate::base::config::OrbitRuntimeSettings;
    pub use crate::stored::stores::OrbitStores;
}

// Public module paths used by composition and application code.
pub use base::event as event_bus;
pub use base::path::paths;
pub use base::policy as authorization;
pub use host::exec::assets;
pub use host::exec::command_exec;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use host::exec::git_sandbox;
pub use host::exec::scripts;
pub use host::exec::tool_exec;
// Preserve the public forge path without exposing task runtime internals.
pub use base::Base;
pub use base::binding::{
    WorkspaceRuntimeBinding, is_explicit_data_dir, unregistered_workspace_error,
    workspace_runtime_binding,
};
pub use base::config::{CONFIG_TOML_FILE, existing_config_file_path};
pub use base::managed_env::managed_workspace_selector_from_env;
pub use base::path::resolve::{resolve_bootstrap_roots, resolve_initialize_roots};
pub use base::role::Role;
pub use base::{OrbitRuntimeRoots, RuntimeConfigLoader, StoreHost};
pub use host::Host;
pub use host::admission::AdmissionCrewSettings;
pub use host::forge as task_pr_forge;
pub use host::plugin;
pub use host::resource as host_resource;
pub use host::signal as host_signal;
pub use run::Run;
pub use run::engine;
pub use run::record_actor;
pub use run::recovery_decision;
pub use run::run_input;
pub use run::transport::{
    check_worker_host_input, check_worker_search_scope, is_coordination_tool,
};
pub use run::upgrade_handover;
pub use stored::StateAccess;
pub use stored::Stored;
pub use stored::audit;
pub use stored::job_runs::{JobRuns, ResumeAdmission};
pub use stored::recovery_authority;
pub use stored::workspace;
// `pub` for the runtime-less `orbit migrate --dry-run` inspection that moved
// to `orbit-cmd` [ORB-10016]. `is_initialized_orbit_root` is `pub` for
// workspace sync, which refuses a selected checkout whose data directory is
// not initialized.
pub use base::path::resolve::{
    ResolvedOrbitRoots, WorkspaceRootHint, initialized_explicit_workspace_root,
    is_initialized_orbit_root, resolve_bootstrap_roots_with_hint,
    resolve_initialize_roots_with_hint, try_resolve_initialized_cwd_roots_with_hint,
    try_resolve_initialized_roots_with_hint,
};
// `pub` for the runtime-less `orbit migrate --dry-run` inspection that moved
// to `orbit-cmd` [ORB-10016].
pub use base::path::resolve::{
    is_global_orbit_root, refuse_indirect_uninitialized_caller_orbit,
    resolve_existing_root_traversal, resolve_generation_root, resolve_global_root,
    resolve_process_generation_root, resolve_root_path_value, try_resolve_initialized_roots,
};
// `pub` for host task-store maintenance in `orbit-cmd`, which must recognize
// the one partition id no registry claims [ORB-12119].
pub use base::binding::UNBOUND_DATA_DIR_PARTITION_ID;
/// Guard this process's `gh` reads with the host's GitHub quota record. Only
/// the `orbit` binary calls it, so test and library processes stay unguarded.
pub use orbit_tools::github_quota::enable_host_guard as enable_github_quota_guard;

#[cfg(feature = "test-support")]
pub use host::resource::with_host_load_sampling_wait;
#[cfg(feature = "test-support")]
pub use run::worker_coordination::pipeline_poll_wait_override;
#[cfg(feature = "test-support")]
pub use run::worker_coordination::with_pipeline_poll_wait;
#[cfg(feature = "test-support")]
pub use stored::task_access::with_owner_read_retry_wait;

// A bare `cargo test` from a managed-run shell must match one from a clean shell.
#[cfg(test)]
orbit_common::isolate_test_process!();
