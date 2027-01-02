//! Spawning a child under a compiled Landlock ruleset, and the environment
//! that child runs with. Off Unix the spawn refuses.

#[cfg(unix)]
use cw_sandbox::landlock::{Scope, probe};
use orbit_common::OrbitError;
use std::process::Child;

use super::LandlockBoundary;
#[cfg(unix)]
use super::LandlockPathGrant;
#[cfg(unix)]
use super::boundary::linux_landlock_boundary_grants;
#[cfg(unix)]
use super::host;
#[cfg(unix)]
use super::probe::plugin_scope;
use crate::process::InheritedFd;
#[cfg(unix)]
use crate::runner::EnvironmentMode;
use crate::runner::ExecRequest;

/// Spawn `req` confined to an explicit boundary.
///
/// No Landlock, or a write or TCP right the kernel cannot hold, is a capability
/// error and never an unconfined child.
///
/// `inherited_fds` are descriptors the parent hands the child at fixed
/// numbers — the plugin callback credential — mapped between `fork` and
/// `exec` alongside the ruleset.
#[cfg(unix)]
pub fn spawn_under_linux_landlock_boundary(
    env: &orbit_common::Env,
    req: &ExecRequest,
    boundary: &LandlockBoundary,
    inherited_fds: &[InheritedFd<'_>],
) -> Result<Child, OrbitError> {
    let scope = plugin_scope(&probe(), boundary.deny_tcp)?;
    // Found once, so that `exec` cannot search `PATH` again and start another
    // file than the one granted.
    let program =
        host::locate_program(&req.program, &child_environment(env, req))?.ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "program `{}` is in no absolute `PATH` entry",
                req.program
            ))
        })?;
    let req = ExecRequest {
        program: program.display().to_string(),
        ..req.clone()
    };
    let grants = linux_landlock_boundary_grants(env, &req, boundary)?;
    spawn_restricted(env, &req, &grants, scope, inherited_fds)
}

/// Refuse `req`: this platform cannot hold the boundary, and the program never
/// starts without it.
#[cfg(not(unix))]
pub fn spawn_under_linux_landlock_boundary(
    _env: &orbit_common::Env,
    _req: &ExecRequest,
    _boundary: &LandlockBoundary,
    _inherited_fds: &[InheritedFd<'_>],
) -> Result<Child, OrbitError> {
    Err(crate::sandbox_error::unsupported_platform("Linux Landlock"))
}

/// The environment the child will actually run with, which decides the tool
/// state grants. `Inherit` means the parent's own environment reaches the
/// child, so it is what the grants must be read from.
#[cfg(unix)]
pub(super) fn child_environment(
    env: &orbit_common::Env,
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
    env: &orbit_common::Env,
    req: &ExecRequest,
    grants: &[LandlockPathGrant],
    scope: Scope,
    inherited_fds: &[InheritedFd<'_>],
) -> Result<Child, OrbitError> {
    use crate::sandbox_error::sandbox_error;

    let ruleset = cw_sandbox::landlock::Ruleset::new(grants, scope).map_err(sandbox_error)?;
    for path in ruleset.vanished() {
        orbit_common::tracing::warn!(
            target: "orbit.sandbox.landlock",
            grant = %path.display(),
            "landlock grant found by enumeration vanished before the ruleset opened it; skipping it"
        );
    }
    let mut command = crate::process::command(req);
    if matches!(req.environment_mode, EnvironmentMode::Inherit) {
        command.env_clear().envs(env.vars());
    }
    ruleset
        .inherit(&crate::process::held_fds(inherited_fds)?)
        .confine(&mut command)
        .map_err(sandbox_error)?;
    command.spawn().map_err(|error| {
        OrbitError::Execution(format!("failed to spawn `{}`: {error}", req.program))
    })
}

#[cfg(all(unix, not(target_os = "linux")))]
fn spawn_restricted(
    _env: &orbit_common::Env,
    _req: &ExecRequest,
    _grants: &[LandlockPathGrant],
    _scope: Scope,
    _inherited_fds: &[InheritedFd<'_>],
) -> Result<Child, OrbitError> {
    // `plugin_scope` has already refused: there is no Landlock here.
    Err(OrbitError::PolicyDenied(probe().detail))
}
