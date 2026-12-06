use orbit_common::OrbitError;
use rusqlite::Connection;

pub(super) fn completion_core_quota_holds(connection: &Connection) -> Result<(), OrbitError> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS completion_core_quota_hold (
                 run_id TEXT PRIMARY KEY,
                 evidence_json TEXT NOT NULL
             ) WITHOUT ROWID;",
        )
        .map_err(|error| {
            crate::driver::sqlite::authority::authority_error(
                "create completion quota holds",
                error,
            )
        })
}
