use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

pub(super) fn apply(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        "CREATE TABLE consensus_lease (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            seat TEXT NOT NULL,
            mandate TEXT NOT NULL,
            term INTEGER NOT NULL CHECK (term > 0),
            expires_at_ms INTEGER NOT NULL
        );",
    )
    .map_err(sqlite_store_error)
}
