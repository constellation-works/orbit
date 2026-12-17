use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_store::TaskV2Store;
use std::sync::Arc;

pub(super) fn jobs(runtime: &Run) -> Arc<JobRuns> {
    orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    )
}

pub(super) fn plugins(runtime: &Run) -> orbit_store::Store {
    runtime.stored().sqlite_store().unwrap()
}

pub(super) fn tasks(runtime: &Run) -> Arc<TaskV2Store> {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    let registry =
        TaskRegistryStore::open(&task_registry_path(&runtime.base().global_root())).unwrap();
    orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
        registry,
        runtime.base().workspace_id().unwrap(),
        runtime.stored().sqlite_store().unwrap(),
    )
    .unwrap()
    .task
    .task
}
