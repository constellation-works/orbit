//! Initialization, managed asset seeding, and forward-only startup migrations.

pub(crate) mod activity;
/// The host's headless browser kit, shared by `orbit config browser-kit`, onboarding
/// and `orbit doctor`. Exec owns it because the CLI runner reads it too.
/// A fixture alias only: production code names `orbit_exec::browser_kit` directly.
#[cfg(feature = "test-support")]
pub mod browser_kit {
    pub use orbit_exec::browser_kit::*;
}
pub(crate) mod global_defaults;
pub mod init;
pub(crate) mod installed_binary;
/// Host capability probe shared by explicit onboarding and read-only diagnosis.
/// Exec owns the probe shape; Core exposes it to command surfaces.
pub mod linux_sandbox_host {
    #[cfg(target_os = "linux")]
    pub use orbit_exec::probe_bwrap_fresh_for_user;
    pub use orbit_exec::{
        BUNDLED_BWRAP_PATH, BUNDLED_BWRAP_VERSION, BwrapProbeOutcome, BwrapSource,
        probe_bwrap_fresh,
    };
}
pub(crate) mod policy;
pub mod task_migration;
pub(crate) mod workspace_authority;

#[cfg(test)]
mod tests;
