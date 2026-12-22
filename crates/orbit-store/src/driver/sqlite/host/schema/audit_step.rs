use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

use super::introspect::add_column_if_missing;

/// v119 `audit_steps`: what a reserved tool call committed. A write
/// transaction to this store that changed a row inserts its step inside that
/// transaction, so that step exists exactly when its commit does, as
/// `committed`. A task bundle write inserts its step as `prepared`, with the
/// task (`target`) and the write's `generation`, before it changes a file;
/// its receipt, taken under the bundle's write lock, sets `committed` or
/// `aborted`. An effect outside Orbit's databases (a forge request, a call
/// to a remote owner, a worker run, a child process, a push) inserts its step
/// as `prepared`, with what it acts on (`target`), before it is attempted;
/// the answer that settles it is its `receipt`. `step` orders a call's steps;
/// `code_path` names the writer. Steps stay with the call's final
/// `audit_events` row and go when it is pruned; those of a call still
/// reserved, or with a step still prepared that no owner's finding covers,
/// are never removed.
///
/// `task_bundle_generations` holds each task bundle's last write generation.
/// It rises with every bundle write and is never lowered, so a generation is
/// not reused after the bundle is restored or imported.
///
/// `audit_reservations.records_steps` is set on every reservation made by a
/// binary that records steps; a reservation without it was made before, and
/// its lack of steps proves nothing. `audit_events.owner_finding` and
/// `owner_note` are set only on the one row an owner wrote to settle a call
/// whose outcome Orbit did not observe.
///
/// Additive: an older binary never reads the table or the new columns.
pub(super) fn apply_audit_steps(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        r#"
            CREATE TABLE IF NOT EXISTS audit_steps (
                execution_id TEXT NOT NULL,
                step INTEGER NOT NULL,
                recorded_at TEXT NOT NULL,
                kind TEXT NOT NULL,
                code_path TEXT NOT NULL,
                target TEXT,
                generation INTEGER,
                outcome TEXT NOT NULL DEFAULT 'committed'
                    CHECK (outcome IN ('prepared', 'committed', 'aborted')),
                receipt TEXT,
                PRIMARY KEY (execution_id, step)
            ) WITHOUT ROWID;
            CREATE INDEX IF NOT EXISTS idx_audit_steps_prepared
                ON audit_steps (execution_id) WHERE outcome = 'prepared';
            CREATE TABLE IF NOT EXISTS task_bundle_generations (
                task_id TEXT PRIMARY KEY,
                generation INTEGER NOT NULL CHECK (generation > 0),
                updated_at TEXT NOT NULL
            ) WITHOUT ROWID;
        "#,
    )
    .map_err(sqlite_store_error)?;
    add_column_if_missing(conn, "audit_reservations", "records_steps", "INTEGER")?;
    add_column_if_missing(conn, "audit_events", "owner_finding", "TEXT")?;
    add_column_if_missing(conn, "audit_events", "owner_note", "TEXT")
}
