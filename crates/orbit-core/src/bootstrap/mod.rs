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

/// A fixture alias only: production code names `orbit_exec` directly.
#[cfg(feature = "test-support")]
pub mod linux_sandbox_host {
    pub use orbit_exec::{
        BUNDLED_BWRAP_PATH, BUNDLED_BWRAP_VERSION, BwrapProbeOutcome, BwrapSource,
    };
}

pub(crate) mod policy;
pub mod task_migration;
pub(crate) mod workspace_authority;
#[cfg(test)]
// Keep tests last for the module-order gate; rustfmt otherwise reorders this declaration.
#[rustfmt::skip]
mod tests;
