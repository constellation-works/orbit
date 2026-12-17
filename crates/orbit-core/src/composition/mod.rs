//! Composition root joining resolved configuration, the runtime kernel, and adapters.

mod core;
#[cfg(any(test, feature = "test-support"))]
mod fixture;
mod opening;
mod record_session;
mod runtime;
mod services;
mod store;

pub use self::core::{
    Core, core_for_command, core_for_request, core_for_service, core_for_session,
};
#[cfg(any(test, feature = "test-support"))]
pub use self::fixture::{from_roots, from_roots_with_binding, in_memory};
pub use self::opening::Opening;
pub use self::record_session::stamp_native_record_session;
pub use self::runtime::{
    from_resolved_roots, initialize, initialize_from_resolved_roots, pin_executable_generation_as,
    resolve_bootstrap_roots_for_cwd_with_hint, resolve_roots_for_cwd,
    resolve_roots_for_cwd_with_hint,
};
pub use self::services::host_resource_monitor;
pub use self::store::store_opener;
pub(crate) use self::store::{open_store, open_store_read_only};
pub use crate::bootstrap::workspace_authority::{
    AuthorityAdoptionEvidence, WorkspaceAuthorityAdoption, adopt_workspace_layout_authority,
    layout_migration_fenced_authorities, verify_workspace_layout_authority,
};
pub use orbit_store::migrate::compiled_compatibility;

#[cfg(test)]
pub(crate) mod tests;
