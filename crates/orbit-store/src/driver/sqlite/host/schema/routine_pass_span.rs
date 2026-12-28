use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

/// v123 `routine_pass_spans`: which routines the scheduler's passes saw off and
/// which workspaces they could not load, so a missed routine slot can say why.
/// One row covers consecutive passes that saw the same. Timestamps are
/// fixed-width UTC RFC3339 text. A new table only: an older binary never reads
/// or writes it.
pub(super) fn apply_routine_pass_spans(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        r#"
            CREATE TABLE IF NOT EXISTS routine_pass_spans (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                first_at TEXT NOT NULL,
                last_at TEXT NOT NULL,
                off_routines TEXT NOT NULL,
                unloaded_workspaces TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_routine_pass_spans_last
            ON routine_pass_spans(last_at);
        "#,
    )
    .map_err(sqlite_store_error)
}
