use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

/// v86 `evolution`: the capability-gap ledger, kept so older stores replay in order.
pub(super) fn apply_evolution(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS evolution_records (
        id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, signature TEXT NOT NULL,
        state TEXT NOT NULL, record_json TEXT NOT NULL);
        CREATE UNIQUE INDEX IF NOT EXISTS evolution_active_signature ON evolution_records(workspace_id, signature) WHERE state <> 'resolved';
        CREATE TABLE IF NOT EXISTS evolution_costs (
        workspace_id TEXT NOT NULL, source_key TEXT NOT NULL, record_id TEXT,
        event_json TEXT NOT NULL, PRIMARY KEY(workspace_id, source_key));")
        .map_err(sqlite_store_error)
}

/// v106 `remove_evolution`: retire the capability-gap ledger. The tables'
/// rows were exported to a dated archive before this migration shipped.
pub(super) fn apply_remove_evolution(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        "DROP TABLE IF EXISTS evolution_costs;
         DROP TABLE IF EXISTS evolution_records;",
    )
    .map_err(sqlite_store_error)
}
