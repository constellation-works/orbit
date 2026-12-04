//! Paths and identifiers shared by the native clock modules.

use orbit_common::OrbitError;
use std::fs;
use std::path::{Path, PathBuf};

/// launchd agent label (macOS).
pub const LAUNCHD_LABEL: &str = "com.orbit.sweep";

/// systemd unit base name (Linux).
pub const SYSTEMD_UNIT: &str = "orbit-sweep";

/// Marker written next to `clock.toml` when a convergence pass rewrote a
/// registered unit but the manager would not re-register it.
///
/// `launchctl load` failing after the `unload` leaves the job unloaded, which
/// is exactly what a clock the operator paused looks like to `launchctl list`.
/// The marker is the only signal that tells the next pass apart from a paused
/// clock, so it retries activation instead of reporting the unit current.
const CLOCK_RELOAD_PENDING_FILE: &str = "clock.reload-pending";

/// Path launchd redirects `orbit clock tick` stdout/stderr to on macOS, and the
/// file `run_sweep` rotates so it stays bounded on an always-on host. Single
/// source of truth shared by the installer and the sweep
/// pass so the writer and the rotator never disagree. (Linux logs to the
/// journal, which rotates on its own, so only macOS needs this file.)
pub fn sweep_log_path(global_root: &Path) -> PathBuf {
    global_root.join("logs").join("sweep.log")
}

/// Per-user launchd agent path written by the installer.
pub(crate) fn launchd_plist_path(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist"))
}

/// Per-user systemd service path written by the installer.
pub(crate) fn systemd_service_path(home: &Path) -> PathBuf {
    home.join(".config/systemd/user")
        .join(format!("{SYSTEMD_UNIT}.service"))
}

pub(super) fn systemd_timer_path(home: &Path) -> PathBuf {
    home.join(".config/systemd/user")
        .join(format!("{SYSTEMD_UNIT}.timer"))
}

/// Where the reload-pending marker lives for this Orbit root.
pub(super) fn clock_reload_pending_path(global_root: &Path) -> PathBuf {
    global_root.join(CLOCK_RELOAD_PENDING_FILE)
}

/// Forget a pending reload: activation succeeded, or the operator set the
/// clock's state explicitly and a retry would second-guess them.
pub(super) fn clear_clock_reload_pending(global_root: &Path) -> Result<(), OrbitError> {
    let path = clock_reload_pending_path(global_root);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(OrbitError::Io(format!(
            "remove {}: {error}",
            path.display()
        ))),
    }
}
