//! Linux Landlock confinement for plugin backends.
//!
//! `cw-sandbox` compiles a boundary into grants, builds the kernel ruleset
//! and applies it between `fork` and `exec`, so the child and its descendants
//! inherit the same confinement. Orbit decides here what goes in: the host
//! paths every confined child may read ([`host`]), the child's environment
//! and the wording of a refusal. See [`LandlockBoundary`].

mod boundary;
mod host;
mod probe;
mod spawn;

pub use boundary::{LandlockBoundary, linux_landlock_boundary_grants};
pub use cw_sandbox::landlock::{
    NETWORK_ABI as NETWORK_LANDLOCK_ABI, PathGrant as LandlockPathGrant,
    WRITE_ABI as WRITE_LANDLOCK_ABI, grants_read, probe as probe_landlock,
};
pub(crate) use host::{RESOLVER_FILES, RUNTIME_DIRS, RUNTIME_FILES, TRUST_DIRS};
pub use spawn::spawn_under_linux_landlock_boundary;

#[cfg(test)]
#[path = "tests/mod.rs"]
mod tests;
