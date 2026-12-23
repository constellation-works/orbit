use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

/// v120 `audit_call_keys`: the key a caller gave one call, claimed in the
/// transaction that reserves the call's audit record. A key is claimed once
/// per authenticated `origin`, `run_id` and `workspace_id` (empty when the run
/// names no workspace), and is bound to the call's `execution_id`, its tool
/// and `input_digest`, the digest of what the request named. A claim goes
/// with its call's final `audit_events` row when that row is pruned, and is
/// never removed while the call is reserved or its row is held.
///
/// Additive: an older binary never reads the table.
pub(super) fn apply_audit_call_keys(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        r#"
            CREATE TABLE IF NOT EXISTS audit_call_keys (
                origin TEXT NOT NULL,
                run_id TEXT NOT NULL,
                workspace_id TEXT NOT NULL,
                call_key TEXT NOT NULL,
                execution_id TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                input_digest TEXT NOT NULL,
                claimed_at TEXT NOT NULL,
                PRIMARY KEY (origin, run_id, workspace_id, call_key)
            ) WITHOUT ROWID;
            CREATE INDEX IF NOT EXISTS idx_audit_call_keys_execution
                ON audit_call_keys (execution_id);
            CREATE INDEX IF NOT EXISTS idx_audit_call_keys_scope_time
                ON audit_call_keys (origin, run_id, workspace_id, claimed_at);
        "#,
    )
    .map_err(sqlite_store_error)
}
