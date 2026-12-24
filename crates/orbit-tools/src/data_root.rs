//! The Orbit data root as the host-side stores under it resolve it.

use std::path::PathBuf;

/// The Orbit data root: `ORBIT_ROOT` when set and not blank, else the
/// machine-global `~/.orbit`. `None` when neither resolves.
pub(crate) fn orbit_data_root(env: &orbit_common::EnvSnapshot) -> Option<PathBuf> {
    match env.orbit_root().and_then(std::ffi::OsStr::to_str) {
        Some(root) if !root.trim().is_empty() => Some(PathBuf::from(root)),
        _ => orbit_common::fs::path::global_orbit_dir(env).ok(),
    }
}
