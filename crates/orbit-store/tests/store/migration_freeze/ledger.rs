//! Adoption, refusal and frozen-v1 compatibility through Store::open.

use orbit_store::contract::{BreakingMigration, COMPATIBILITY_RECORD_FORMAT, CompatibilityRecord};
use orbit_store::maintenance::migration::{
    AppliedMigration, SUPPORTED_SCHEMA_VERSION, current_schema_version,
};
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::thread;

use super::*;

/// Frozen DDL fixture of the shipped v1 baseline schema.
///
/// Real databases created at v1 recorded `migration.v0001` with this schema.
/// New schema must arrive via append-only ledger migrations, not edits to
/// `apply_baseline_schema`. Seeding the legacy test database from this frozen
/// fixture ensures that changes to `apply_baseline_schema` cannot silently
/// mask missing ledger migrations.
const SHIPPED_V1_SCHEMA: &str = r#"
CREATE TABLE tools (
    name TEXT PRIMARY KEY,
    path TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    parameters_json TEXT NOT NULL DEFAULT '[]',
    enabled INTEGER NOT NULL DEFAULT 1,
    builtin INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE agent_sessions (
    session_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    identity_id TEXT,
    identity_name TEXT,
    identity_role TEXT,
    identity_block TEXT,
    skill_names TEXT NOT NULL,
    composed_context_hash TEXT NOT NULL,
    effective_allowed_tools TEXT NOT NULL,
    tool_calls TEXT NOT NULL,
    outcome TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE audit_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    execution_id TEXT NOT NULL,
    timestamp TEXT NOT NULL,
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
    stdout_truncated TEXT,
    stderr_truncated TEXT,
    error_message TEXT,
    host TEXT,
    pid INTEGER NOT NULL,
    session_id TEXT,
    task_id TEXT,
    job_run_id TEXT,
    activity_id TEXT,
    step_index INTEGER
);

CREATE TABLE task_reservations (
    reservation_id TEXT PRIMARY KEY,
    workspace_orbit_dir TEXT NOT NULL,
    workspace_id TEXT,
    task_ids_json TEXT NOT NULL,
    files_json TEXT NOT NULL,
    actor TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    released_at TEXT,
    owner_run_id TEXT,
    owner_metadata_json TEXT,
    release_reason TEXT,
    release_metadata_json TEXT
);

CREATE TABLE invocations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL,
    job_run_id TEXT NOT NULL,
    activity_id TEXT NOT NULL,
    agent TEXT NOT NULL,
    model TEXT,
    slot TEXT,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_create_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    tool_call_count INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE invocation_tasks (
    invocation_id INTEGER NOT NULL,
    task_id TEXT NOT NULL,
    PRIMARY KEY(invocation_id, task_id),
    FOREIGN KEY(invocation_id) REFERENCES invocations(id) ON DELETE CASCADE
);

CREATE TABLE tool_calls (
    invocation_id INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    tool_name TEXT NOT NULL,
    result_bytes INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(invocation_id, seq),
    FOREIGN KEY(invocation_id) REFERENCES invocations(id) ON DELETE CASCADE
);

CREATE TABLE adrs (
    id TEXT PRIMARY KEY,
    status TEXT NOT NULL,
    title TEXT NOT NULL,
    owner TEXT NOT NULL,
    related_features TEXT NOT NULL DEFAULT '[]',
    related_tasks TEXT NOT NULL DEFAULT '[]',
    tags TEXT NOT NULL DEFAULT '[]',
    paths TEXT NOT NULL DEFAULT '[]',
    legacy_ids TEXT NOT NULL DEFAULT '[]',
    supersedes TEXT NOT NULL DEFAULT '[]',
    superseded_by TEXT,
    validation_warnings TEXT NOT NULL DEFAULT '[]',
    legacy_validation TEXT NOT NULL DEFAULT 'none',
    created_at TEXT NOT NULL,
    accepted_at TEXT,
    last_updated TEXT NOT NULL
);

CREATE TABLE v2_audit_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    workspace_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    source TEXT NOT NULL,
    schema_version INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    ts TEXT NOT NULL,
    run_id TEXT NOT NULL,
    agent_identity TEXT NOT NULL,
    parent_event_id TEXT,
    workspace_path TEXT,
    payload_json TEXT NOT NULL,
    UNIQUE(workspace_id, event_id)
);

CREATE TABLE job_runs (
    run_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    job_id TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    state TEXT NOT NULL,
    scheduled_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT,
    duration_ms INTEGER,
    created_at TEXT NOT NULL,
    pid INTEGER,
    pid_start_time TEXT,
    input_json TEXT,
    retry_source_run_id TEXT,
    knowledge_metrics_json TEXT,
    resolved_crew TEXT,
    planner_model TEXT,
    implementer_model TEXT,
    reviewer_model TEXT,
    pipeline_state_json TEXT,
    PRIMARY KEY(workspace_id, run_id)
);

CREATE TABLE job_run_steps (
    workspace_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    step_index INTEGER NOT NULL,
    target_type TEXT NOT NULL,
    target_id TEXT NOT NULL,
    state TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT,
    duration_ms INTEGER,
    exit_code INTEGER,
    error_code TEXT,
    error_message TEXT,
    agent_response_json TEXT,
    PRIMARY KEY(workspace_id, run_id, step_index),
    FOREIGN KEY(workspace_id, run_id)
        REFERENCES job_runs(workspace_id, run_id)
        ON DELETE CASCADE
);

CREATE TABLE session_learning_state (
    workspace_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    learning_injection_state_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY(workspace_id, session_id)
);

CREATE TABLE learnings_index (
    id          TEXT PRIMARY KEY,
    status      TEXT NOT NULL,
    paths       TEXT NOT NULL,
    tags        TEXT NOT NULL,
    summary     TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    priority    INTEGER
);

CREATE TABLE schema_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

INSERT INTO schema_meta(key, value, updated_at) VALUES
    ('migration.v0001', 'baseline', '2026-07-01T00:00:00Z');

CREATE INDEX idx_adrs_status ON adrs(status);
CREATE INDEX idx_adrs_owner ON adrs(owner);
CREATE INDEX idx_v2_audit_events_ws_ts ON v2_audit_events(workspace_id, ts);
CREATE INDEX idx_v2_audit_events_ws_run ON v2_audit_events(workspace_id, run_id, ts);
CREATE INDEX idx_v2_audit_events_ws_event_type ON v2_audit_events(workspace_id, event_type);
CREATE INDEX idx_job_runs_ws_job_sched ON job_runs(workspace_id, job_id, scheduled_at DESC);
CREATE INDEX idx_job_runs_ws_state ON job_runs(workspace_id, state);
CREATE INDEX idx_job_runs_workspace_created ON job_runs(workspace_id, created_at DESC, run_id ASC);
CREATE INDEX idx_session_learning_state_ws ON session_learning_state(workspace_id, updated_at);
CREATE INDEX idx_audit_events_timestamp ON audit_events(timestamp);
CREATE INDEX idx_audit_events_tool_name ON audit_events(tool_name);
CREATE INDEX idx_audit_events_status ON audit_events(status);
CREATE INDEX idx_audit_events_role ON audit_events(role);
CREATE INDEX idx_audit_events_target ON audit_events(target_type, target_id);
CREATE UNIQUE INDEX idx_audit_events_execution_id ON audit_events(execution_id);
CREATE INDEX idx_audit_events_task_id ON audit_events(task_id);
CREATE INDEX idx_audit_events_job_run_id ON audit_events(job_run_id);
CREATE INDEX idx_task_reservations_workspace_expires ON task_reservations(workspace_orbit_dir, expires_at);
CREATE INDEX idx_task_reservations_workspace_release ON task_reservations(workspace_orbit_dir, released_at);
CREATE INDEX idx_task_reservations_workspace_owner_release ON task_reservations(workspace_orbit_dir, owner_run_id, released_at);
CREATE INDEX idx_task_reservations_workspace_id_release ON task_reservations(workspace_id, released_at);
CREATE INDEX idx_task_reservations_workspace_id_expires ON task_reservations(workspace_id, expires_at);
CREATE INDEX learnings_active ON learnings_index(status) WHERE status = 'active';
CREATE INDEX idx_invocations_job_run_id ON invocations(job_run_id);
CREATE INDEX idx_invocations_activity_id ON invocations(activity_id);
CREATE INDEX idx_invocations_ts ON invocations(ts DESC, id DESC);
CREATE INDEX idx_invocation_tasks_task_id ON invocation_tasks(task_id);
CREATE INDEX idx_tool_calls_tool_name ON tool_calls(tool_name);
"#;

fn ledger_rows(conn: &Connection) -> Vec<(String, String)> {
    let mut stmt = conn
        .prepare("SELECT key, value FROM schema_meta WHERE key LIKE 'migration.v%' ORDER BY key")
        .expect("prepare ledger query");
    stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query ledger rows")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect ledger rows")
}

/// Stamp a database as a newer binary would have left it: an extra ledger
/// row plus the forward-compatibility record describing that version.
fn stamp_newer_database(conn: &Connection, version: u32, breaking: &[(u32, &str)]) {
    stamp_newer_database_with(conn, version, breaking, None);
}

/// [`stamp_newer_database`], with the writer classification a binary that
/// covers older writers records (`None` is a record from before it did).
fn stamp_newer_database_with(
    conn: &Connection,
    version: u32,
    breaking: &[(u32, &str)],
    read_only: Option<&[(u32, &str)]>,
) {
    conn.execute(
        "INSERT INTO schema_meta(key, value, updated_at) VALUES (?1, 'from-the-future', ?2)",
        rusqlite::params![format!("migration.v{version:04}"), "2099-01-01T00:00:00Z"],
    )
    .expect("record future migration");
    let record = CompatibilityRecord {
        format: COMPATIBILITY_RECORD_FORMAT,
        version,
        breaking: breaking
            .iter()
            .map(|(version, name)| BreakingMigration {
                version: *version,
                name: (*name).to_string(),
            })
            .collect(),
        read_only: read_only.map(|entries| {
            entries
                .iter()
                .map(|(version, name)| BreakingMigration {
                    version: *version,
                    name: (*name).to_string(),
                })
                .collect()
        }),
    };
    conn.execute(
        "INSERT INTO schema_meta(key, value, updated_at) VALUES ('migration.compat', ?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![
            record.encode().expect("encode record"),
            "2099-01-01T00:00:00Z"
        ],
    )
    .expect("record compatibility metadata");
}

fn seed_pre_ledger_fixture(path: &Path) {
    crate::support::create_owner_only_database(path);
    let conn = Connection::open(path).expect("seed pre-ledger db");
    conn.execute_batch(
        "CREATE TABLE tools (
            name TEXT PRIMARY KEY,
            path TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            is_enabled INTEGER NOT NULL DEFAULT 1,
            is_builtin INTEGER NOT NULL DEFAULT 0
        );",
    )
    .expect("pre-ledger tools table");
    conn.pragma_update(None, "journal_mode", "WAL")
        .expect("enable WAL on fixture");
}

fn assert_full_unique_ledger(applied: &[AppliedMigration]) {
    assert_eq!(applied.len(), SUPPORTED_SCHEMA_VERSION as usize);
    for (index, row) in applied.iter().enumerate() {
        assert_eq!(row.version, u32::try_from(index).expect("index") + 1);
    }
}

fn schema_column_fingerprint(conn: &Connection) -> String {
    let mut table_statement = conn
        .prepare(
            "SELECT name FROM sqlite_master
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
             ORDER BY name",
        )
        .expect("prepare table list");
    let tables = table_statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query table list")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect table list");

    tables
        .into_iter()
        .map(|table| {
            let mut column_statement = conn
                .prepare(&format!("PRAGMA table_info({table})"))
                .expect("prepare column list");
            let columns = column_statement
                .query_map([], |row| row.get::<_, String>(1))
                .expect("query column list")
                .collect::<Result<Vec<_>, _>>()
                .expect("collect column list");
            format!("{table}:{}\n", columns.join(","))
        })
        .collect()
}

#[test]
fn legacy_db_adopts_versioned_ledger() {
    if !migration_freeze_isolated("ledger::legacy_db_adopts_versioned_ledger") {
        return;
    }
    // Seed an owner-only database so adoption exercises schema migration on
    // hosts that cannot repair permissions on an existing SQLite file.
    let database = tempfile::NamedTempFile::new_in(std::env::current_dir().unwrap())
        .expect("create legacy database fixture")
        .into_temp_path();
    let path: &Path = database.as_ref();
    let conn = Connection::open(path).expect("open fixture connection");

    // Schema as the pre-ledger idempotent migrations would have left an
    // old database: legacy `tools` shape, `adrs` without tags/paths, and
    // an `agent_sessions` with a foreign key to `tasks` (the shape the
    // rename-copy-drop migration rewrites). No schema_meta table at all.
    conn.execute_batch(
        r#"
            CREATE TABLE tools (
                name TEXT PRIMARY KEY,
                path TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                is_enabled INTEGER NOT NULL DEFAULT 1,
                is_builtin INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO tools(name, path, description, is_enabled, is_builtin)
            VALUES ('legacy-tool', '/bin/legacy', 'legacy tool', 0, 1);

            CREATE TABLE adrs (
                id TEXT PRIMARY KEY,
                status TEXT NOT NULL,
                title TEXT NOT NULL,
                owner TEXT NOT NULL,
                related_features TEXT NOT NULL DEFAULT '[]',
                related_tasks TEXT NOT NULL DEFAULT '[]',
                legacy_ids TEXT NOT NULL DEFAULT '[]',
                supersedes TEXT NOT NULL DEFAULT '[]',
                superseded_by TEXT,
                validation_warnings TEXT NOT NULL DEFAULT '[]',
                legacy_validation TEXT NOT NULL DEFAULT 'none',
                created_at TEXT NOT NULL,
                accepted_at TEXT,
                last_updated TEXT NOT NULL
            );

            CREATE TABLE tasks (id TEXT PRIMARY KEY);
            INSERT INTO tasks(id) VALUES ('T1');
            CREATE TABLE agent_sessions (
                session_id TEXT PRIMARY KEY,
                task_id TEXT NOT NULL,
                skill_names TEXT NOT NULL,
                composed_context_hash TEXT NOT NULL,
                effective_allowed_tools TEXT NOT NULL,
                tool_calls TEXT NOT NULL,
                outcome TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                FOREIGN KEY(task_id) REFERENCES tasks(id)
            );
            INSERT INTO agent_sessions VALUES (
                's1', 'T1', '[]', 'hash', '[]', '[]', 'ok', 'done',
                '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
            );
        "#,
    )
    .expect("create legacy schema");

    drop(conn);
    drop(Store::open(path).expect("adopt legacy db"));
    let conn = Connection::open(path).unwrap();

    // Baseline ran idempotently: new columns exist and legacy data survived.
    assert!(table_has_column(&conn, "tools", "enabled").expect("enabled column"));
    assert!(table_has_column(&conn, "adrs", "tags").expect("tags column"));
    assert!(table_has_column(&conn, "agent_sessions", "identity_id").expect("identity column"));
    let enabled: i64 = conn
        .query_row(
            "SELECT enabled FROM tools WHERE name = 'legacy-tool'",
            [],
            |row| row.get(0),
        )
        .expect("query migrated tool");
    assert_eq!(enabled, 0);
    let session_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM agent_sessions WHERE session_id = 's1'",
            [],
            |row| row.get(0),
        )
        .expect("query migrated session");
    assert_eq!(session_count, 1);

    // ...and the ledger now records the adoption.
    assert_eq!(
        current_schema_version(&conn).expect("current version"),
        SUPPORTED_SCHEMA_VERSION
    );
    assert_eq!(
        ledger_rows(&conn),
        vec![
            ("migration.v0001".to_string(), "baseline".to_string()),
            (
                "migration.v0002".to_string(),
                "learnings_index_workspace_scope".to_string()
            ),
            ("migration.v0003".to_string(), "flat_crew_model".to_string()),
            (
                "migration.v0004".to_string(),
                "job_run_archive_stage".to_string()
            ),
            (
                "migration.v0005".to_string(),
                "host_registry_core".to_string()
            ),
            (
                "migration.v0006".to_string(),
                "workspace_coordination_projections".to_string()
            ),
            (
                "migration.v0007".to_string(),
                "trusted_mcp_audit_provenance".to_string()
            ),
            (
                "migration.v0008".to_string(),
                "hub_registry_metadata".to_string()
            ),
            (
                "migration.v0009".to_string(),
                "feature_schema_ledger".to_string()
            ),
            (
                "migration.v0010".to_string(),
                "invocation_telemetry_columns".to_string()
            ),
            (
                "migration.v0011".to_string(),
                "routine_scheduler_schema".to_string()
            ),
            (
                "migration.v0012".to_string(),
                "friction_records_sqlite".to_string()
            ),
            (
                "migration.v0013".to_string(),
                "workspace_claim_scope".to_string()
            ),
            (
                "migration.v0014".to_string(),
                "remove_native_learning_subsystem".to_string()
            ),
            (
                "migration.v0015".to_string(),
                "invocation_audit_context".to_string()
            ),
            (
                "migration.v0016".to_string(),
                "audit_actor_identity".to_string()
            ),
            (
                "migration.v0017".to_string(),
                "audit_self_reported_actor".to_string()
            ),
            (
                "migration.v0018".to_string(),
                "audit_actor_alias_v2".to_string()
            ),
            (
                "migration.v0019".to_string(),
                "job_runs_created_index".to_string()
            ),
            (
                "migration.v0020".to_string(),
                "invocations_ts_index".to_string()
            ),
            (
                "migration.v0021".to_string(),
                "task_commit_journal".to_string()
            ),
            (
                "migration.v0022".to_string(),
                "execution_provenance".to_string()
            ),
            (
                "migration.v0023".to_string(),
                "audit_machine_name_columns".to_string()
            ),
            (
                "migration.v0024".to_string(),
                "plugins_and_audit_plugin_provenance".to_string()
            ),
            (
                "migration.v0025".to_string(),
                "audit_plugin_grants".to_string()
            ),
            (
                "migration.v0026".to_string(),
                "remove_operation_mode".to_string()
            ),
            (
                "migration.v0027".to_string(),
                "plugin_certified_orbit_version".to_string()
            ),
            (
                "migration.v0028".to_string(),
                "plugin_archive_digest".to_string()
            ),
            (
                "migration.v0029".to_string(),
                "friction_rehome_target".to_string()
            ),
            (
                "migration.v0030".to_string(),
                "audit_plugin_secrets".to_string()
            ),
            (
                "migration.v0031".to_string(),
                "audit_plugin_secret_updates".to_string()
            ),
            (
                "migration.v0032".to_string(),
                "audit_brokered_call".to_string()
            ),
            (
                "migration.v0033".to_string(),
                "job_run_id_allocations".to_string()
            ),
            (
                "migration.v0034".to_string(),
                "job_runs_job_created_and_retry_indexes".to_string()
            ),
            (
                "migration.v0035".to_string(),
                "plugin_build_record".to_string()
            ),
            (
                "migration.v0036".to_string(),
                "invocation_workspace_scope".to_string()
            ),
            (
                "migration.v0037".to_string(),
                "audit_tool_call_index".to_string()
            ),
            ("migration.v0038".to_string(), "job_run_states".to_string()),
            (
                "migration.v0039".to_string(),
                "job_runs_recency_index".to_string()
            ),
            (
                "migration.v0040".to_string(),
                "provider_limit_observations".to_string()
            ),
            (
                "migration.v0041".to_string(),
                "provider_limit_readings".to_string()
            ),
            (
                "migration.v0042".to_string(),
                "invocation_provider".to_string()
            ),
            (
                "migration.v0043".to_string(),
                "v2_audit_event_type_ts_index".to_string()
            ),
            (
                "migration.v0044".to_string(),
                "run_resource_minutes".to_string()
            ),
            (
                "migration.v0045".to_string(),
                "host_resource_minutes".to_string()
            ),
            (
                "migration.v0046".to_string(),
                "job_run_step_lock_wait".to_string()
            ),
            (
                "migration.v0047".to_string(),
                "admission_reservations".to_string()
            ),
            (
                "migration.v0048".to_string(),
                "admission_forecasts".to_string()
            ),
            (
                "migration.v0049".to_string(),
                "absorb_feature_ledgers".to_string()
            ),
            (
                "migration.v0050".to_string(),
                "pull_forecast_decisions".to_string()
            ),
            (
                "migration.v0051".to_string(),
                "worker_cpu_accounting".to_string()
            ),
            (
                "migration.v0052".to_string(),
                "provider_crew_outages".to_string()
            ),
            (
                "migration.v0053".to_string(),
                "forecast_attribution".to_string()
            ),
            (
                "migration.v0054".to_string(),
                "retention_analytics".to_string()
            ),
            ("migration.v0055".to_string(), "executor_census".to_string()),
            (
                "migration.v0056".to_string(),
                "provider_crew_accounts".to_string(),
            ),
            (
                "migration.v0057".to_string(),
                "handoff_settlement_sidecars".to_string(),
            ),
            (
                "migration.v0058".to_string(),
                "crew_performance_snapshot".to_string(),
            ),
            (
                "migration.v0059".to_string(),
                "job_run_task_recency".to_string(),
            ),
            (
                "migration.v0060".to_string(),
                "landed_diff_stats".to_string(),
            ),
            (
                "migration.v0061".to_string(),
                "task_reservation_leases".to_string(),
            ),
            (
                "migration.v0062".to_string(),
                "backlog_forecasts".to_string(),
            ),
            ("migration.v0063".to_string(), "experiments".to_string()),
            (
                "migration.v0064".to_string(),
                "experiment_admissions".to_string(),
            ),
            ("migration.v0065".to_string(), "lease_notices".to_string()),
            (
                "migration.v0066".to_string(),
                "task_reservation_lease_token".to_string(),
            ),
            (
                "migration.v0067".to_string(),
                "task_reservation_lease_queue".to_string(),
            ),
            (
                "migration.v0068".to_string(),
                "resource_minute_regime".to_string(),
            ),
            (
                "migration.v0069".to_string(),
                "run_resource_minutes_freshness_index".to_string(),
            ),
            (
                "migration.v0070".to_string(),
                "reopen_legacy_experiment_admissions".to_string(),
            ),
            (
                "migration.v0071".to_string(),
                "invocation_long_prompt_requests".to_string(),
            ),
            (
                "migration.v0072".to_string(),
                "decision_assistance".to_string(),
            ),
            (
                "migration.v0073".to_string(),
                "worker_resource_limits".to_string(),
            ),
            ("migration.v0074".to_string(), "script_grants".to_string(),),
            (
                "migration.v0075".to_string(),
                "delivery_runs_stamp".to_string(),
            ),
            (
                "migration.v0076".to_string(),
                "job_run_step_activity_window_index".to_string(),
            ),
            (
                "migration.v0077".to_string(),
                "condition_triggers".to_string(),
            ),
            (
                "migration.v0078".to_string(),
                "agent_execution_identity".to_string()
            ),
            (
                "migration.v0079".to_string(),
                "experiment_delete".to_string()
            ),
            (
                "migration.v0080".to_string(),
                "application_consent".to_string()
            ),
            (
                "migration.v0081".to_string(),
                "invocation_reliability_window_index".to_string()
            ),
            ("migration.v0082".to_string(), "job_run_build".to_string()),
            (
                "migration.v0083".to_string(),
                "invocation_tool_calls_incomplete".to_string()
            ),
            (
                "migration.v0084".to_string(),
                "landed_diff_reviewable_lines".to_string()
            ),
            ("migration.v0085".to_string(), "notices".to_string()),
            ("migration.v0086".to_string(), "evolution".to_string()),
            ("migration.v0087".to_string(), "crew_memory".to_string()),
            (
                "migration.v0088".to_string(),
                "audit_session_model".to_string()
            ),
            (
                "migration.v0089".to_string(),
                "task_reservation_unreleased_expires".to_string()
            ),
            (
                "migration.v0090".to_string(),
                "task_coordination_claim_indexes".to_string()
            ),
            (
                "migration.v0091".to_string(),
                "agent_task_facts".to_string()
            ),
            (
                "migration.v0092".to_string(),
                "job_run_host_id_indexes".to_string()
            ),
            (
                "migration.v0093".to_string(),
                "routine_breakers".to_string()
            ),
            (
                "migration.v0094".to_string(),
                "job_run_crew_model_backfill".to_string()
            ),
            ("migration.v0095".to_string(), "drain_intents".to_string()),
            (
                "migration.v0096".to_string(),
                "codebase_task_facts".to_string()
            ),
            (
                "migration.v0097".to_string(),
                "plugin_page_digests".to_string()
            ),
            (
                "migration.v0098".to_string(),
                "audit_decision_provenance".to_string()
            ),
            (
                "migration.v0099".to_string(),
                "friction_identity".to_string()
            ),
            (
                "migration.v0100".to_string(),
                "friction_automatic_dedupe_key".to_string()
            ),
            (
                "migration.v0101".to_string(),
                "v2_audit_body_kind_crew_index".to_string()
            ),
            (
                "migration.v0102".to_string(),
                "friction_applicability".to_string()
            ),
            ("migration.v0103".to_string(), "consensus_lease".to_string()),
            (
                "migration.v0104".to_string(),
                "remove_application_consent".to_string()
            ),
            (
                "migration.v0105".to_string(),
                "remove_crew_memory".to_string()
            ),
            (
                "migration.v0106".to_string(),
                "remove_evolution".to_string()
            ),
            (
                "migration.v0107".to_string(),
                "consensus_lease_elected_term".to_string()
            ),
            (
                "migration.v0108".to_string(),
                "compressed_terminal_pipeline".to_string()
            ),
            (
                "migration.v0109".to_string(),
                "prune_unused_command_audit_indexes".to_string()
            ),
            ("migration.v0110".to_string(), "friction_actor".to_string()),
            (
                "migration.v0111".to_string(),
                "drain_start_cutoff".to_string()
            ),
            (
                "migration.v0112".to_string(),
                "job_run_bindings".to_string()
            ),
            (
                "migration.v0113".to_string(),
                "audit_plugin_binding".to_string()
            ),
            (
                "migration.v0114".to_string(),
                "job_run_step_held_cause".to_string()
            ),
            (
                "migration.v0115".to_string(),
                "remove_path_leases".to_string()
            ),
            (
                "migration.v0116".to_string(),
                "remove_consensus_lease".to_string()
            ),
            (
                "migration.v0117".to_string(),
                "audit_reservations".to_string()
            ),
            ("migration.v0118".to_string(), "caller_reports".to_string()),
            ("migration.v0119".to_string(), "audit_steps".to_string()),
            ("migration.v0120".to_string(), "audit_call_keys".to_string()),
            (
                "migration.v0121".to_string(),
                "run_memory_pressure".to_string()
            ),
            (
                "migration.v0122".to_string(),
                "plugin_load_refusals".to_string()
            ),
            (
                "migration.v0123".to_string(),
                "routine_pass_spans".to_string()
            ),
            (
                "migration.v0124".to_string(),
                "audit_actor_alias_v5".to_string()
            ),
        ]
    );
}

#[test]
fn breaking_newer_database_refuses_and_names_the_first_missing_migration() {
    if !migration_freeze_isolated(
        "ledger::breaking_newer_database_refuses_and_names_the_first_missing_migration",
    ) {
        return;
    }
    let path = std::env::current_dir().unwrap().join("orbit.db");
    crate::support::create_owner_only_database(&path);
    let conn = Connection::open(&path).expect("open fixture connection");
    drop(conn);
    drop(Store::open(&path).expect("apply schema"));
    let conn = Connection::open(&path).unwrap();
    stamp_newer_database(
        &conn,
        SUPPORTED_SCHEMA_VERSION + 2,
        &[
            (SUPPORTED_SCHEMA_VERSION + 1, "split_job_runs"),
            (SUPPORTED_SCHEMA_VERSION + 2, "drop_audit_events"),
        ],
    );

    drop(conn);
    let err = Store::open(&path)
        .err()
        .expect("must refuse a breaking newer schema");
    let message = err.to_string();
    assert!(
        message.contains(&format!("schema version {}", SUPPORTED_SCHEMA_VERSION + 2)),
        "{message}"
    );
    assert!(
        message.contains(&format!(
            "v{} (split_job_runs)",
            SUPPORTED_SCHEMA_VERSION + 1
        )),
        "{message}"
    );
    assert!(!message.contains("drop_audit_events"), "{message}");
    assert!(message.contains("upgrade orbit"), "{message}");
}

#[test]
fn concurrent_store_open_on_pre_ledger_fixture_applies_each_version_once() {
    if !migration_freeze_isolated(
        "ledger::concurrent_store_open_on_pre_ledger_fixture_applies_each_version_once",
    ) {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("orbit.db");
    seed_pre_ledger_fixture(&path);

    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                Store::open(&path)
            })
        })
        .collect();

    let stores: Vec<_> = handles
        .into_iter()
        .map(|handle| {
            handle
                .join()
                .expect("join")
                .expect("concurrent Store::open")
        })
        .collect();

    for store in &stores {
        let applied = store.applied_migrations().expect("applied migrations");
        assert_full_unique_ledger(&applied);
    }
}

/// A database that recorded shipped v1 and then advances through every
/// registered migration must expose the same table/column structure as a
/// database created fresh by the current binary.
#[test]
fn v1_upgrade_and_fresh_database_have_identical_columns() {
    if !migration_freeze_isolated("ledger::v1_upgrade_and_fresh_database_have_identical_columns") {
        return;
    }
    let root = std::env::current_dir().unwrap();
    let fresh_path = root.join("fresh.db");
    drop(Store::open(&fresh_path).expect("migrate fresh database"));
    let fresh = Connection::open(fresh_path).unwrap();
    let legacy_path = root.join("legacy.db");
    crate::support::create_owner_only_database(&legacy_path);
    let legacy = Connection::open(&legacy_path).expect("open legacy database");
    legacy
        .execute_batch(SHIPPED_V1_SCHEMA)
        .expect("seed frozen shipped v1 database");
    drop(legacy);
    let store = Store::open(&legacy_path).expect("upgrade through registry");
    assert_eq!(
        store.applied_migrations().unwrap().len(),
        SUPPORTED_SCHEMA_VERSION as usize
    );
    let legacy = Connection::open(legacy_path).unwrap();
    assert_eq!(
        schema_column_fingerprint(&legacy),
        schema_column_fingerprint(&fresh)
    );
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    Ok(conn
        .prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .any(|name| name == column))
}
