//! Explicit task-id allocator seeding.
//!
//! The request-time export, import and reindex use cases live in
//! [`crate::migrate::task_bundle`]; only the seeding that an operator asks for
//! stays here. Opening a runtime never moves the allocator.

use orbit_common::OrbitError;
use orbit_store::maintenance::task_registry::{
    AllocatorSeedOutcome, TaskRegistryStore, task_registry_path,
};
use std::path::Path;

/// Seed the task-id allocator so the next allocated id is `start`. Used by
/// `orbit init --task-id-start N` and `orbit workspace init --task-id-start N`
/// before a runtime exists. When a host identity supplies a prefix, adopt it
/// before advancing the counter; the counter only moves forward, so a value
/// below the current position is refused.
pub fn seed_task_id_start(
    global_root: &Path,
    task_prefix: Option<&str>,
    start: u32,
) -> Result<AllocatorSeedOutcome, OrbitError> {
    let registry = TaskRegistryStore::open(&task_registry_path(global_root))?;

    if let Some(task_prefix) = task_prefix {
        registry.set_task_prefix(task_prefix)?;
    }

    registry.seed_allocator_start(start)
}

/// Raise the allocator to a retired `tasks.id_start` floor, before the repair
/// deletes the key that holds it. A counter already past `start` is left alone.
/// `None` saves nothing: without an identity and before any id was issued, a
/// raised counter would settle the historical `ORB` prefix.
pub(crate) fn persist_retired_id_start_floor(
    global_root: &Path,
    task_prefix: Option<&str>,
    start: u32,
) -> Result<Option<AllocatorSeedOutcome>, OrbitError> {
    let registry = TaskRegistryStore::open(&task_registry_path(global_root))?;
    match task_prefix {
        Some(task_prefix) => registry.set_task_prefix(task_prefix)?,
        None if registry.allocated_task_prefix()?.is_none() => return Ok(None),
        None => {}
    }
    registry.raise_allocator_floor(start).map(Some)
}
