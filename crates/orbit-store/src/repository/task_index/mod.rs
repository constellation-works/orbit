//! The task registry repository: the SQL and row mapping over
//! `tasks/index.sqlite`, split into focused query, config, and store modules.
//!
//! The file itself (its name, open call, pragmas and schema steps) belongs to
//! the `crate::driver::sqlite::task_index` driver; every module here reaches
//! it through that driver's read and write path.
//!
//! `partition_id` derives, validates, and allocates task-store partition ids.
//! `queries` contains internal SQL helpers and row-to-type mapping.
//! `store` defines `TaskRegistryStore` over the driver handle; the rest of its
//! implementation is split by concern: `workspaces` (checkout and workspace bindings), `bindings`
//! (task-bundle bindings), `index` (task index rows and projections) and `allocator`
//! (task-id allocation and prefix authority).
//! `envelope_stamps` persists the freshness scan's envelope stamps, a derived
//! cache that spares a cold listing from parsing every envelope.
//! `decision_snapshots` persists stamp-bound closed decisions and the request
//! owner index; open requests are always re-read from their bundles.
//! `relations` validates task relations: target existence, dangling targets, and cycles.
//! `listing` contains the index reads behind bounded task listing: freshness rows,
//! filtered selection, and the workspace-scoped status projection.
//! `index::snapshot` reuses freshness rows until a registry commit invalidates them.
//! `change_stamps` reuses task change stamps until a registry commit invalidates them.
//! `audit_step` reads and prunes the steps reserved calls committed here.
//! `tests` contains the registry unit tests, split to mirror the source modules.

mod action;
mod allocator;
mod audit_step;
mod binding;
mod change_stamps;
mod decision_snapshots;
mod envelope_stamps;
mod index;
mod listing;
mod partition_id;
mod queries;
mod relations;
mod store;
mod workspaces;

use orbit_common::OrbitError;
use std::sync::Arc;

use crate::driver::sqlite::task_index::TaskIndexDb;

pub use crate::contract::{
    AllocatorSeedOutcome, BindWorkspaceParams, DanglingRelationTarget, IndexedTaskRow,
    RegisterWorkspaceParams, TaskBundleBinding, TaskIndexFilter, TaskIndexSelection,
    WorkspaceBinding, WorkspaceCheckoutBinding,
};
pub use crate::driver::sqlite::task_index::{task_registry_path, task_workspaces_dir};
pub(crate) use allocator::parse_orb_task_number;
pub(crate) use index::{TaskIndexProofRow, TaskIndexSnapshot, WorkspaceIndexSnapshot};
pub(crate) use listing::ID_CHUNK;
pub use store::TaskRegistryStore;

struct VersionedConnection<T> {
    connection: rusqlite::Connection,
    cached: Option<(String, i64, Arc<T>)>,
}

/// Retains a partition value on a dedicated connection until another writer commits.
struct VersionedReader<T> {
    reader: std::sync::Mutex<Option<VersionedConnection<T>>>,
}

impl<T> VersionedReader<T> {
    fn get(
        &self,
        db: &TaskIndexDb,
        partition_id: &str,
        label: &str,
        load: impl FnOnce(&rusqlite::Connection) -> Result<Arc<T>, OrbitError>,
        hit: impl FnOnce(),
    ) -> Result<Arc<T>, OrbitError> {
        let mut guard = orbit_common::fs::lock_wait::mutex(&self.reader)
            .map_err(|error| OrbitError::Store(format!("{label} mutex poisoned: {error}")))?;
        if guard.is_none() {
            *guard = Some(VersionedConnection {
                connection: db.open_reader()?,
                cached: None,
            });
        }
        let reader = guard
            .as_mut()
            .ok_or_else(|| OrbitError::Store(format!("{label} reader missing after open")))?;
        // Sample before loading: a concurrent commit invalidates the next read.
        let version = reader
            .connection
            .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .map_err(orbit_common::storage::sqlite::sqlite_store_error)?;
        if let Some((partition, cached_version, value)) = &reader.cached
            && partition == partition_id
            && *cached_version == version
        {
            hit();
            return Ok(Arc::clone(value));
        }
        let value = load(&reader.connection)?;
        reader.cached = Some((partition_id.to_string(), version, Arc::clone(&value)));
        Ok(value)
    }
}

impl<T> Default for VersionedReader<T> {
    fn default() -> Self {
        Self {
            reader: std::sync::Mutex::new(None),
        }
    }
}

#[cfg(test)]
mod tests;
