//! Host services composed from global configuration and host stores.

use orbit_common::OrbitError;
use std::path::Path;

use crate::runtime::host_resource::{HostResourceMonitor, default_host_resource_probe};

/// Compose a serving-host resource monitor from global configuration only,
/// without opening or repairing a workspace runtime.
pub fn host_resource_monitor(
    env: &orbit_common::EnvSnapshot,
    global_root: &Path,
) -> Result<HostResourceMonitor, OrbitError> {
    let snapshot = orbit_config::ConfigStore::open(
        env,
        orbit_config::ConfigScope::Global,
        global_root.join("config.toml"),
    )?
    .snapshot()?;
    Ok(
        HostResourceMonitor::new(default_host_resource_probe(), snapshot.resource_throttle())
            .with_shared_history(global_root),
    )
}
