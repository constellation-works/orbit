//! Frozen registry ledger v4 body: the steps reserved tool calls committed
//! to the registry, each written in the transaction it records.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

pub(super) fn apply_registry_audit_steps(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        "CREATE TABLE audit_steps (
            execution_id TEXT NOT NULL,
            step INTEGER NOT NULL,
            recorded_at TEXT NOT NULL,
            kind TEXT NOT NULL,
            code_path TEXT NOT NULL,
            PRIMARY KEY (execution_id, step)
        ) WITHOUT ROWID;
        CREATE INDEX idx_audit_steps_recorded_at ON audit_steps(recorded_at);",
    )
    .map_err(sqlite_store_error)
}
