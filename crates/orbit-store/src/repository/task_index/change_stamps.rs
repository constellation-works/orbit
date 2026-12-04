//! Reuse task change stamps until a registry commit.
//!
//! A dedicated query-only connection gives `data_version` a stable identity:
//! SQLite versions are comparable only on the same connection. Registry writes
//! use other connections and invalidate this cache. The version is sampled
//! before the row load, so a commit during the load leaves the cache labelled
//! with the old version and the next read refreshes it.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;
use std::sync::Arc;

use crate::contract::TaskChangeStamp;
use crate::driver::sqlite::task_index::TaskIndexDb;

/// The index read a change watcher compares between scans.
const TASK_CHANGE_STAMP_SQL: &str =
    "SELECT task_id, status, updated_at FROM task_bundle_index WHERE workspace_id = ?1";

/// One retained partition stamp list per registry handle, shared by its clones.
#[derive(Default)]
pub(super) struct TaskChangeStamps {
    reader: super::VersionedReader<Vec<TaskChangeStamp>>,
}

impl TaskChangeStamps {
    /// Stamps for `partition_id`, or the snapshot from the last read when the
    /// registry has not committed since. The version is sampled before the
    /// row load.
    pub(super) fn change_stamps_for(
        &self,
        db: &TaskIndexDb,
        partition_id: &str,
    ) -> Result<Arc<Vec<TaskChangeStamp>>, OrbitError> {
        self.reader.get(
            db,
            partition_id,
            "task change stamp",
            |connection| Ok(Arc::new(read_task_change_stamps(connection, partition_id)?)),
            || {
                orbit_common::tracing::debug!(
                    target: "orbit.store.task_query",
                    partition_id = %partition_id,
                    path = "cache",
                    index_rows = 0,
                    "task change stamps unchanged",
                );
            },
        )
    }
}

/// Read one partition's stamps from `conn`. `partition_id` is already validated.
pub(super) fn read_task_change_stamps(
    conn: &Connection,
    partition_id: &str,
) -> Result<Vec<TaskChangeStamp>, OrbitError> {
    let mut stmt = conn
        .prepare_cached(TASK_CHANGE_STAMP_SQL)
        .map_err(sqlite_store_error)?;
    let rows = stmt
        .query_map([partition_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sqlite_store_error)?;
    let mut stamps = Vec::new();
    for row in rows {
        let (id, raw_status, raw_updated_at) = row.map_err(sqlite_store_error)?;
        let status = super::listing::parse_indexed_status(&id, &raw_status)?;
        let updated_at = chrono::DateTime::parse_from_rfc3339(&raw_updated_at)
            .map_err(|error| {
                OrbitError::Store(format!(
                    "invalid indexed updated_at '{raw_updated_at}' for task '{id}': {error}"
                ))
            })?
            .with_timezone(&chrono::Utc);
        stamps.push(TaskChangeStamp {
            id,
            status,
            updated_at,
        });
    }
    orbit_common::tracing::debug!(
        target: "orbit.store.task_query",
        partition_id = %partition_id,
        path = "index",
        index_rows = stamps.len(),
        "task change stamps loaded",
    );
    Ok(stamps)
}
