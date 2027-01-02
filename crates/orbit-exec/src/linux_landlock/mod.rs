//! Linux Landlock confinement for plugin backends.
//!
//! `cw-sandbox` compiles a boundary into grants, builds the kernel ruleset
//! and applies it between `fork` and `exec`, so the child and its descendants
//! inherit the same confinement. Orbit decides here what goes in: the host
//! paths every confined child may read (`host`, on Unix), the child's environment
//! and the wording of a refusal. See [`LandlockBoundary`].
//!
//! Off Unix only the boundary type and the spawn exist, and the spawn refuses.

#[cfg(unix)]
mod boundary;
#[cfg(unix)]
mod host;
mod model;
#[cfg(unix)]
mod probe;
mod runtime_table;
#[cfg(unix)]
mod spawn;
#[cfg(not(unix))]
mod unsupported;

#[cfg(unix)]
pub use boundary::linux_landlock_boundary_grants;
#[cfg(unix)]
pub use cw_sandbox::landlock::{
    NETWORK_ABI as NETWORK_LANDLOCK_ABI, PathGrant as LandlockPathGrant,
    WRITE_ABI as WRITE_LANDLOCK_ABI, grants_read, probe as probe_landlock,
};
pub use model::LandlockBoundary;
pub(crate) use runtime_table::{RESOLVER_FILES, RUNTIME_DIRS, RUNTIME_FILES, TRUST_DIRS};
#[cfg(unix)]
pub use spawn::spawn_under_linux_landlock_boundary;
#[cfg(not(unix))]
pub use unsupported::spawn_under_linux_landlock_boundary;

#[cfg(test)]
#[cfg(unix)]
#[path = "tests/mod.rs"]
mod tests;
