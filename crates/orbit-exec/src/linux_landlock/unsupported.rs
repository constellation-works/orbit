//! The Landlock spawn on a platform without Landlock: a refusal.

use orbit_common::OrbitError;
use std::process::Child;

use super::LandlockBoundary;
use crate::process::InheritedFd;
use crate::runner::ExecRequest;

/// Refuse `req`: this platform cannot hold the boundary, and the program never
/// starts without it.
pub fn spawn_under_linux_landlock_boundary(
    _env: &orbit_common::Env,
    _req: &ExecRequest,
    _boundary: &LandlockBoundary,
    _inherited_fds: &[InheritedFd<'_>],
) -> Result<Child, OrbitError> {
    Err(crate::sandbox_error::unsupported_platform("Linux Landlock"))
}
