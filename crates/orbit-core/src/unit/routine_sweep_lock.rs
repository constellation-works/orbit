//! Host-global sweep advisory lock.

use orbit_common::OrbitError;
use orbit_common::fs::io::{FileLockGuard, try_acquire_exclusive_file_lock};
use std::path::Path;

/// Lock file name under the global state dir guarding one sweep pass per host.
const SWEEP_LOCK_FILE: &str = "routine-sweep.lock";

/// RAII guard over the host-global sweep advisory lock
/// (`docs/design-patterns/raii_guard.md`): dropping it releases the lock.
#[derive(Debug)]
#[must_use = "the sweep lock is released as soon as the guard is dropped"]
pub(crate) struct RoutineSweepLock {
    _guard: FileLockGuard,
}

/// Try to take the host lock shared by sweeps and automation pin cleanup.
/// `Ok(None)` means a recorded holder prevented acquisition, or an unclaimed
/// refusal persisted past the grace period. The caller should retry later; the
/// refusal alone does not identify the operation holding the lock.
pub(crate) fn try_acquire_routine_sweep_lock(
    global_state_dir: &Path,
) -> Result<Option<RoutineSweepLock>, OrbitError> {
    let path = global_state_dir.join(SWEEP_LOCK_FILE);
    Ok(try_acquire_exclusive_file_lock(&path, "routine sweep")
        .map_err(OrbitError::from)?
        .map(|guard| RoutineSweepLock { _guard: guard }))
}
