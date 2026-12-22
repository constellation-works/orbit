use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

/// v117 `audit_reservations`: the record a mutating tool call reserves under
/// its audit execution id before it runs. Completion inserts the
/// `audit_events` row and deletes the reservation in one transaction.
/// `unresolved_at` is stamped once when this host finds the reserving process
/// ended without completing it; such a reservation is kept, never turned into
/// a row. Identity and correlation only: no output or free text, and of the
/// input only `target`, the identifiers the call names. `workspace_id` is the
/// caller's authenticated origin; `destination_workspace_id`, when set, is
/// the workspace a write that may reach another one was resolved to before
/// it ran.
/// Additive: an older binary never reads the table.
pub(super) fn apply_audit_reservations(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        r#"
            CREATE TABLE IF NOT EXISTS audit_reservations (
                execution_id TEXT PRIMARY KEY,
                created_at TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                entry_point TEXT NOT NULL,
                role TEXT NOT NULL,
                workspace_id TEXT,
                task_id TEXT,
                job_run_id TEXT,
                activity_id TEXT,
                pid INTEGER NOT NULL,
                pid_start_time TEXT,
                peer_pid INTEGER,
                host TEXT,
                target TEXT,
                unresolved_at TEXT,
                destination_workspace_id TEXT
            ) WITHOUT ROWID;
        "#,
    )
    .map_err(sqlite_store_error)
}
