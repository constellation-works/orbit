use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

/// v121: one row per run whose worker is stalled on its own memory limit, or
/// whose follower reports it to the claim's owner. A new table only: an older
/// binary never reads or writes it.
pub(super) fn apply_run_memory_pressure(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        "CREATE TABLE run_memory_pressure (
            workspace_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            stalled_since TEXT,
            observed_at TEXT,
            report_attempted_at TEXT,
            reported_stall INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (workspace_id, run_id),
            FOREIGN KEY (workspace_id, run_id) REFERENCES job_runs(workspace_id, run_id)
                ON DELETE CASCADE
        );",
    )
    .map_err(sqlite_store_error)
}
