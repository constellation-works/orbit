//! Whether the first task id of a machine may be issued yet.

use orbit_common::OrbitError;
use orbit_registry::{MachineIdentityState, inspect_machine_identity};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use std::path::Path;

/// Whether the next task id, or a reservation of ids, would settle the prefix
/// of a machine that has no identity yet. It would use the historical `ORB`
/// prefix, and no identity could then choose another. A store that already
/// issued ids keeps its prefix, since `orbit init` cannot give it an identity.
pub fn first_task_id_needs_identity(global_root: &Path) -> Result<bool, OrbitError> {
    if let MachineIdentityState::Present(_) = inspect_machine_identity(global_root)? {
        return Ok(false);
    }
    let registry = task_registry_path(global_root);
    if !registry.exists() {
        // A lost registry had issued ids, and reserving is how it recovers.
        return Ok(TaskRegistryStore::refuse_lost(&registry).is_ok());
    }
    TaskRegistryStore::open_read_only(&registry)?.is_unused()
}
