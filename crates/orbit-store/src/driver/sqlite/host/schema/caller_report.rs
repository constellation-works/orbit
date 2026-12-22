use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

/// v118 `caller_reports`: what a run's caller said about one invocation that
/// ran in the caller, stored by the run's host. Kept apart from
/// `audit_events`, which holds only rows Orbit recorded itself.
/// `report_scope` is the run the host authenticated the report under and
/// `report_key` the caller's key for the invocation; one report is kept per
/// pair. Identity fields are the host's stamps, never the caller's.
/// Additive: an older binary never reads the table.
pub(super) fn apply_caller_reports(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        r#"
            CREATE TABLE IF NOT EXISTS caller_reports (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                execution_id TEXT NOT NULL,
                timestamp TEXT NOT NULL,
                report_scope TEXT NOT NULL,
                report_key TEXT NOT NULL,
                command TEXT NOT NULL,
                subcommand TEXT,
                tool_name TEXT,
                target_type TEXT,
                target_id TEXT,
                role TEXT NOT NULL,
                status TEXT NOT NULL,
                exit_code INTEGER NOT NULL,
                duration_ms INTEGER NOT NULL,
                working_directory TEXT NOT NULL,
                arguments_json TEXT,
                error_message TEXT,
                host TEXT,
                pid INTEGER NOT NULL,
                peer_pid INTEGER,
                workspace_id TEXT,
                task_id TEXT,
                job_run_id TEXT,
                activity_id TEXT
            );
            CREATE UNIQUE INDEX IF NOT EXISTS idx_caller_reports_key
                ON caller_reports(report_scope, report_key);
            CREATE INDEX IF NOT EXISTS idx_caller_reports_timestamp
                ON caller_reports(timestamp);
        "#,
    )
    .map_err(sqlite_store_error)
}
