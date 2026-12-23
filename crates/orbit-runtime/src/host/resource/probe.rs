//! The process's shared native host probe, and its injectable test constructors.

use std::sync::{Arc, OnceLock};

use super::{HostResourceProbe, platform};

/// Native probe whose cache TTL follows `now` instead of the process clock.
///
/// Production callers use [`default_host_resource_probe`]. Tests advance `now`
/// to expire a sample without sleeping out [`super::RESOURCE_CACHE_TTL`].
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn host_resource_probe_with_clock(
    now: Arc<dyn Fn() -> std::time::Instant + Send + Sync>,
) -> Arc<dyn HostResourceProbe> {
    Arc::new(super::platform::NativeProbe::with_clock(now))
}

/// The process shares its native probe so runtime clones and callers reuse samples.
pub fn default_host_resource_probe() -> Arc<dyn HostResourceProbe> {
    static PROBE: OnceLock<Arc<platform::NativeProbe>> = OnceLock::new();
    PROBE
        .get_or_init(|| Arc::new(platform::NativeProbe::default()))
        .clone()
}

/// Native probe with an injected procfs root and cache clock for fixture observations.
/// Linux reads `loadavg`, `stat`, `meminfo`, and `pressure/io` beneath this root.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn host_resource_probe_with_proc_root(
    root: std::path::PathBuf,
    now: Arc<dyn Fn() -> std::time::Instant + Send + Sync>,
) -> Arc<dyn HostResourceProbe> {
    Arc::new(platform::NativeProbe::with_proc_root(root, now))
}
