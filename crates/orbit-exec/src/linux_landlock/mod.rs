//! Linux Landlock confinement for plugin backends.
//!
//! The plugin boundary carries explicit read and write roots, read denies and
//! exclusions, and an optional TCP denial. The kernel ruleset applies those
//! grants between `fork` and `exec`, so the child and its descendants inherit
//! the same confinement. See [`LandlockBoundary`] and [`workspace`] for how
//! grants are compiled while preserving the requested read restrictions.

mod boundary;
mod grants;
mod host;
mod probe;
mod spawn;
mod workspace;

#[cfg(target_os = "linux")]
mod ruleset;

pub use boundary::{LandlockBoundary, linux_landlock_boundary_grants};
pub use grants::{LandlockPathGrant, grants_read};
pub(crate) use host::{RESOLVER_FILES, RUNTIME_DIRS, RUNTIME_FILES, TRUST_DIRS};
pub use probe::{NETWORK_LANDLOCK_ABI, WRITE_LANDLOCK_ABI, probe_landlock};
#[cfg(target_os = "linux")]
pub(crate) use ruleset::{abi_version, restrict_child_tcp_connect_to_port};
pub use spawn::spawn_under_linux_landlock_boundary;

#[cfg(test)]
#[path = "tests/mod.rs"]
mod tests;
