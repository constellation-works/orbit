//! Linux Bubblewrap write-confinement for CLI-backed agents.
//!
//! The backend deliberately keeps the host filesystem readable and materializes
//! `ResolvedFsProfile::modify` as ordered bind mounts. It is therefore honest
//! write confinement, not a general read-policy implementation. It has two
//! read boundaries, both masks emitted after policy mounts: the fixed
//! well-known credential locations (`~/.ssh`, `~/.aws`, `~/.config/gh`, cargo
//! publish tokens, and the default Linux browser profile roots) that the macOS
//! profile also denies, shared through
//! [`crate::credential_paths`], and an explicit caller-named mask of
//! directories hidden behind a read-only stand-in (see [`LinuxBwrapMask`]).
//! Linux additionally masks `/run/user/<uid>` and an absolute
//! `XDG_RUNTIME_DIR`, hiding session-bus, systemd, SSH and GPG agent sockets
//! from workers and their descendants. Every other host read stays delegated;
//! sharing the network namespace also leaves abstract Unix sockets reachable.

mod argv;
mod credentials;
mod git;
mod mask;
mod mounts;
mod probe;
mod root;
mod rules;
mod spawn;
mod types;
mod wrapper;
mod write_grants;

use orbit_common::OrbitError;
use std::collections::BTreeSet;
use std::path::PathBuf;

#[cfg(test)]
use mask::host_alias;
use rules::expand_rules;
#[cfg(all(test, target_os = "linux"))]
use spawn::inherit_mount_sources;

pub use argv::{
    compile_linux_bwrap_argv, compile_linux_bwrap_argv_with_authority,
    compile_linux_bwrap_scoped_argv,
};
#[cfg(target_os = "linux")]
pub use probe::probe_bwrap_fresh_for_user;
pub use probe::{
    bwrap_deferral_notice, bwrap_path, bwrap_program_for_audit, probe_bwrap, probe_bwrap_fresh,
    report_bwrap_deferral,
};
pub use spawn::{launch_under_linux_bwrap, spawn_under_linux_bwrap};
pub use types::{
    BwrapProbeOutcome, LINUX_STABLE_BUILD_MOUNT, LINUX_STABLE_WORKSPACE_MOUNT, LinuxBwrapCommand,
    LinuxBwrapMask, LinuxBwrapMountAuthority, LinuxBwrapPlan, LinuxBwrapPostRunGuard,
    LinuxBwrapScratchRemoval, LinuxBwrapSpawnRequest,
};
pub use wrapper::{BUNDLED_BWRAP_PATH, BUNDLED_BWRAP_VERSION, BwrapSource, HOST_BWRAP_PATH};
pub use write_grants::{
    UnsatisfiedWriteGrant, WriteAnchorKind, linux_bwrap_write_grant_diagnostic,
    linux_bwrap_write_grants, prepare_linux_bwrap_write_grants,
};

#[cfg(all(feature = "test-support", target_os = "linux"))]
pub use argv::compile_linux_bwrap_golden_argv;
#[cfg(feature = "test-support")]
pub use probe::{defer_in_worker_sandbox, defer_in_worker_sandbox_on, is_nested_sandbox_refusal};
#[cfg(all(feature = "test-support", target_os = "linux"))]
pub use root::render_test_host_entries;

/// Every existing path matched by any of `rules`: absolute globs in the
/// profile grammar, resolved canonically from one walk per search root. A
/// matched dangling symlink is returned as its own entry, so an exclusion
/// still names it; any other resolution failure is an error.
///
/// A kernel ruleset binds inodes, so a caller compiling one from glob rules
/// needs the paths those rules name today: the plugin backend's boundary
/// ([`crate::linux_landlock::LandlockBoundary::read_exclusions`]) and the
/// write roots a brokered backend may keep.
pub fn existing_glob_matches(rules: &[String]) -> Result<BTreeSet<PathBuf>, OrbitError> {
    expand_rules(rules)
}

/// Every existing path that each `(directory, tail)` rule matches: the
/// directory is walked as a path and only the tail, which starts with `/`,
/// is matched as a glob against each path below it. The plugin backend's
/// boundary uses it for a wildcard read exclusion whose directory it has
/// already resolved physically, so the resolved name is never reread as
/// glob syntax and keeps every byte.
pub(crate) fn existing_glob_matches_beneath(
    rules: &[(PathBuf, String)],
) -> Result<BTreeSet<PathBuf>, OrbitError> {
    rules::expand_beneath(rules)
}

#[cfg(test)]
mod tests;
