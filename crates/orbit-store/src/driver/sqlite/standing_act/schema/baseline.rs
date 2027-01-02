//! Frozen v1 baseline creating the standing-act table.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

/// `AUTOINCREMENT` keeps a removed act's id from naming a later one, which a
/// settled request's citation relies on.
pub(super) fn apply_baseline_v1(connection: &Connection) -> Result<(), OrbitError> {
    connection
        .execute_batch(
            "CREATE TABLE standing_acts (
                 id               INTEGER PRIMARY KEY AUTOINCREMENT,
                 enabled          INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
                 line             TEXT NOT NULL,
                 cwd              TEXT NOT NULL,
                 branch           TEXT,
                 resident_only    INTEGER NOT NULL DEFAULT 1 CHECK (resident_only IN (0, 1)),
                 require_approval INTEGER NOT NULL DEFAULT 0 CHECK (require_approval IN (0, 1)),
                 timeout_seconds  INTEGER,
                 created_at       TEXT NOT NULL,
                 created_by       TEXT NOT NULL,
                 updated_at       TEXT NOT NULL,
                 updated_by       TEXT NOT NULL
             );",
        )
        .map_err(sqlite_store_error)
}
