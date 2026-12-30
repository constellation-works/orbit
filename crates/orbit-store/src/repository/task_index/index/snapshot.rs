//! Reuse the registry half of task freshness scans until SQLite changes.
//!
//! A dedicated query-only connection gives `data_version` a stable identity:
//! SQLite versions are comparable only on the same connection. All registry
//! writes, including this handle's writer, use other connections and invalidate
//! it. This never caches filesystem freshness; every scan still probes every
//! registered envelope and reports strict read failures as before.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::task::TaskStatus;
use std::sync::{Arc, Mutex};

use crate::contract::{EnvelopeStampRecord, IndexedTaskRow, TaskBundleBinding};
use crate::repository::task_index::VersionedReader;
use crate::repository::task_index::store::TaskRegistryStore;

pub(crate) struct TaskIndexSnapshot {
    /// Every registration of the partition; empty in a snapshot of the open
    /// tasks, which cannot name the others.
    pub(crate) registered: Vec<TaskBundleBinding>,
    pub(crate) indexed_count: usize,
    /// Registry rows aligned with the bindings; absent for an incomplete index.
    pub(crate) rows: Option<Vec<Arc<TaskIndexProofRow>>>,
}

/// One immutable index row and its proof, from the same registry refresh.
pub(crate) struct TaskIndexProofRow {
    pub(crate) task_id: String,
    pub(crate) indexed: IndexedTaskRow,
    pub(crate) fingerprint: String,
    pub(crate) recorded: Option<EnvelopeStampRecord>,
}

type CachedSnapshot = (String, i64, Arc<TaskIndexSnapshot>);

/// One retained partition snapshot per registry handle, shared by its clones.
#[derive(Default)]
pub(in crate::repository::task_index) struct TaskIndexSnapshots {
    reader: VersionedReader<TaskIndexSnapshot>,
    /// Cache for read-only handles, keyed by `PRAGMA data_version` on the
    /// handle's own connection so immutable mounts open no second connection.
    read_only: Mutex<Option<CachedSnapshot>>,
}

impl TaskIndexSnapshots {
    pub(super) fn snapshot_for_read_only(
        &self,
        registry: &TaskRegistryStore,
        partition_id: &str,
    ) -> Result<Arc<TaskIndexSnapshot>, OrbitError> {
        let mut cached = orbit_common::fs::lock_wait::mutex(&self.read_only)
            .map_err(|error| OrbitError::Store(format!("task snapshot mutex poisoned: {error}")))?;
        // Sample BEFORE loading rows so a concurrent commit from another
        // connection leaves the cache labelled with the old version.
        let version = {
            let conn = registry.read()?;
            conn.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
                .ok()
        };
        if let Some(version) = version
            && let Some((partition, cached_version, snapshot)) = cached.as_ref()
            && partition == partition_id
            && *cached_version == version
        {
            return Ok(Arc::clone(snapshot));
        }
        let snapshot = load_task_index_snapshot(registry, partition_id)?;
        if let Some(version) = version {
            *cached = Some((partition_id.to_string(), version, Arc::clone(&snapshot)));
        }
        Ok(snapshot)
    }

    pub(super) fn snapshot_for(
        &self,
        registry: &TaskRegistryStore,
        partition_id: &str,
    ) -> Result<Arc<TaskIndexSnapshot>, OrbitError> {
        self.reader.get(
            &registry.db,
            partition_id,
            "task snapshot",
            |_| load_task_index_snapshot(registry, partition_id),
            || {},
        )
    }
}

impl TaskRegistryStore {
    pub(crate) fn task_index_snapshot(
        &self,
        partition_id: &str,
    ) -> Result<Arc<TaskIndexSnapshot>, OrbitError> {
        // Read-only admission may have fallen back to an immutable main-file
        // connection on a mount without writable WAL sidecars. Preserve that
        // connection's read semantics instead of requiring another live one.
        if self.is_read_only()? {
            return self
                .index_snapshots
                .snapshot_for_read_only(self, partition_id);
        }
        self.index_snapshots.snapshot_for(self, partition_id)
    }
}

impl TaskRegistryStore {
    /// The rows a freshness scan of the open tasks compares: every index row
    /// whose status is not terminal, with its recorded proof. `None` when the
    /// index holds no row at all for a partition with registered tasks, so it
    /// cannot say which tasks are open.
    ///
    /// Read from SQLite each time: the rows are few, and the retained
    /// snapshot above is the whole partition's.
    pub(crate) fn open_task_index_snapshot(
        &self,
        partition_id: &str,
    ) -> Result<Option<TaskIndexSnapshot>, OrbitError> {
        let open = open_statuses();
        let indexed = self.indexed_task_rows(partition_id, &open)?;
        if indexed.is_empty() && !self.has_index_row_or_no_binding(partition_id)? {
            return Ok(None);
        }
        let mut recorded = self.envelope_stamps_for_statuses(partition_id, &open)?;
        let rows = indexed
            .into_iter()
            .map(|(task_id, row)| {
                let fingerprint = row.fingerprint();
                let recorded = recorded.remove(&task_id);
                Arc::new(TaskIndexProofRow {
                    task_id,
                    indexed: row,
                    fingerprint,
                    recorded,
                })
            })
            .collect::<Vec<_>>();
        Ok(Some(TaskIndexSnapshot {
            registered: Vec::new(),
            indexed_count: rows.len(),
            rows: Some(rows),
        }))
    }

    fn has_index_row_or_no_binding(&self, partition_id: &str) -> Result<bool, OrbitError> {
        self.read()?
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM task_bundle_index WHERE workspace_id = ?1)
                     OR NOT EXISTS (SELECT 1 FROM task_bundle_bindings WHERE workspace_id = ?1)",
                [partition_id],
                |row| row.get(0),
            )
            .map_err(sqlite_store_error)
    }
}

/// Every status that is not terminal.
fn open_statuses() -> Vec<TaskStatus> {
    TaskStatus::ALL
        .into_iter()
        .filter(|status| !status.is_terminal())
        .collect()
}

fn load_task_index_snapshot(
    registry: &TaskRegistryStore,
    partition_id: &str,
) -> Result<Arc<TaskIndexSnapshot>, OrbitError> {
    let registered = registry.tasks_for_workspace(partition_id)?;
    let mut indexed = registry.indexed_task_rows_for_workspace(partition_id)?;
    let indexed_count = indexed.len();
    // As in an uncached scan, a row-count mismatch goes straight to fallback
    // without consulting persisted proofs.
    let rows = if registered.len() == indexed_count {
        let mut recorded = registry.envelope_stamps_for_workspace(partition_id)?;
        registered
            .iter()
            .map(|binding| {
                let row = indexed.remove(&binding.task_id)?;
                let task_id = binding.task_id.clone();
                let fingerprint = row.fingerprint();
                Some(Arc::new(TaskIndexProofRow {
                    task_id,
                    indexed: row,
                    fingerprint,
                    recorded: recorded.remove(&binding.task_id),
                }))
            })
            .collect()
    } else {
        None
    };
    Ok(Arc::new(TaskIndexSnapshot {
        registered,
        indexed_count,
        rows,
    }))
}
