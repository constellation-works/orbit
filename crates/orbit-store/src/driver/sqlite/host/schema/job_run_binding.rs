use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

/// v112 `job_run_bindings`: the owner-issued run binding a bound run was
/// issued at admission (design `docs/design/plugins/2_design.md` §4.2, "Run
/// bindings"). `binding_json` is written once, in the run's insert
/// transaction, and never updated; `actor_json` is stamped once when the run's
/// crew resolves. Additive: an older binary never reads the table, and a run
/// marked as bound must have a matching row.
pub(super) fn apply_job_run_bindings(conn: &Connection) -> Result<(), OrbitError> {
    super::introspect::add_column_if_missing(
        conn,
        "job_runs",
        "binding_required",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    conn.execute_batch(
        r#"
            CREATE TABLE IF NOT EXISTS job_run_bindings (
                workspace_id TEXT NOT NULL,
                run_id TEXT NOT NULL,
                binding_json TEXT NOT NULL,
                actor_json TEXT,
                PRIMARY KEY(workspace_id, run_id)
            ) WITHOUT ROWID;
        "#,
    )
    .map_err(sqlite_store_error)
}
