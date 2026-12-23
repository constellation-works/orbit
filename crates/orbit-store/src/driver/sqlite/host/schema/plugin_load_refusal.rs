use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

/// v122 `plugin_load_refusals`: one row per standing refusal of an installed
/// plugin, naming the `audit_events` row written when it began
/// (`execution_id`), when a load pass last met it and how many passes did.
/// `ended_at` is set once a load pass finds the plugin no longer refused. The
/// partial unique index keeps one open row per plugin, check, message and
/// claim.
///
/// A new table only: an older binary never reads or writes it, and keeps
/// writing one audit row per refused load.
pub(super) fn apply_plugin_load_refusals(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_load_refusals (
            execution_id TEXT PRIMARY KEY,
            plugin_name TEXT NOT NULL,
            check_name TEXT NOT NULL,
            message TEXT NOT NULL,
            claim_json TEXT NOT NULL,
            first_seen_at TEXT NOT NULL,
            last_seen_at TEXT NOT NULL,
            refused_loads INTEGER NOT NULL DEFAULT 1,
            ended_at TEXT
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_plugin_load_refusals_open
            ON plugin_load_refusals (plugin_name, check_name, message, claim_json)
            WHERE ended_at IS NULL;",
    )
    .map_err(sqlite_store_error)
}
