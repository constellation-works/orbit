//! Spawning a child under a compiled Landlock ruleset, and the environment
//! that child runs with.

use orbit_common::OrbitError;
use std::process::Child;

use super::LandlockPathGrant;
use super::boundary::{LandlockBoundary, linux_landlock_boundary_grants, plugin_scope};
#[cfg(not(target_os = "linux"))]
use super::probe::landlock_unavailable_message;
use super::probe::{RulesetScope, probe_landlock};
use crate::runner::{EnvironmentMode, ExecRequest};

/// Spawn `req` confined to an explicit boundary.
///
/// No Landlock, or a write or TCP right the kernel cannot hold, is a capability
/// error and never an unconfined child.
///
/// `inherited_fds` are descriptors the parent hands the child at fixed
/// numbers — the plugin callback credential — mapped between `fork` and
/// `exec` alongside the ruleset.
pub fn spawn_under_linux_landlock_boundary(
    env: &orbit_common::EnvSnapshot,
    req: &ExecRequest,
    boundary: &LandlockBoundary,
    inherited_fds: &[crate::process::InheritedFd],
) -> Result<Child, OrbitError> {
    let probe = probe_landlock();
    let scope = plugin_scope(&probe, boundary)?;
    let grants = linux_landlock_boundary_grants(env, req, boundary)?;
    spawn_restricted(env, req, &grants, scope, inherited_fds)
}

/// The environment the child will actually run with, which decides the tool
/// state grants. `Inherit` means the parent's own environment reaches the
/// child, so it is what the grants must be read from.
pub(super) fn child_environment(
    env: &orbit_common::EnvSnapshot,
    req: &ExecRequest,
) -> Vec<(String, String)> {
    match &req.environment_mode {
        EnvironmentMode::ClearAndSet(pairs) => pairs.clone(),
        EnvironmentMode::Inherit => env
            .utf8_vars()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
    }
}

#[cfg(target_os = "linux")]
fn spawn_restricted(
    env: &orbit_common::EnvSnapshot,
    req: &ExecRequest,
    grants: &[LandlockPathGrant],
    scope: RulesetScope,
    inherited_fds: &[crate::process::InheritedFd],
) -> Result<Child, OrbitError> {
    super::ruleset::spawn_restricted(env, req, grants, scope, inherited_fds)
}

#[cfg(not(target_os = "linux"))]
fn spawn_restricted(
    _env: &orbit_common::EnvSnapshot,
    _req: &ExecRequest,
    _grants: &[LandlockPathGrant],
    _scope: RulesetScope,
    _inherited_fds: &[crate::process::InheritedFd],
) -> Result<Child, OrbitError> {
    Err(OrbitError::PolicyDenied(landlock_unavailable_message(
        &probe_landlock(),
    )))
}
