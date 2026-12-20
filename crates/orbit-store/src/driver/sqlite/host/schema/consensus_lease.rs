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

/// v107 `consensus_lease_elected_term`: the term an election granted. The
/// lease counts as elected only while this equals its term, so a holder an
/// older binary installs (always under a new term) is never read as elected.
pub(super) fn apply_elected_term(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch("ALTER TABLE consensus_lease ADD COLUMN elected_term INTEGER;")
        .map_err(sqlite_store_error)
}

/// v116: drop the resident consensus leader lease table with the removed
/// resident consensus feature.
pub(super) fn apply_remove_consensus_lease(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch("DROP TABLE IF EXISTS consensus_lease")
        .map_err(sqlite_store_error)
}
