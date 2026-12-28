use orbit_common::storage::sqlite::ledger::{self, Migration};
use rusqlite::Connection;
use std::path::Path;

use crate::driver::sqlite::host::ledger::STORE_DATABASE;
use crate::driver::sqlite::host::ledger::run_store_migrations;
use crate::driver::sqlite::host::schema::MIGRATIONS;
use crate::driver::sqlite::task_index::ledger::REGISTRY_DATABASE;
use crate::driver::sqlite::task_index::schema;

/// v36 attributes a legacy invocation only when exactly one workspace ever
/// held its run id; a colliding or orphaned run id leaves it unattributed so
/// no workspace-scoped read picks it up.
#[test]
fn invocation_workspace_backfill_attributes_only_unambiguous_runs() {
    let conn = Connection::open_in_memory().expect("open legacy database");
    let before = MIGRATIONS
        .iter()
        .position(|m| m.name == "invocation_workspace_scope")
        .expect("v36 registered");
    run_store_migrations(&conn, &MIGRATIONS[..before], None).expect("migrate to v35");
    conn.execute_batch(
        r#"
            INSERT INTO job_run_id_allocations(workspace_id, run_id) VALUES
                ('ws_a', 'jrun-only-a'),
                ('ws_a', 'jrun-shared'),
                ('ws_b', 'jrun-shared');
            INSERT INTO invocations(ts, job_run_id, activity_id, agent) VALUES
                ('2026-10-04T00:00:00Z', 'jrun-only-a', 'implement_one', 'claude'),
                ('2026-10-04T00:00:00Z', 'jrun-shared', 'implement_one', 'claude'),
                ('2026-10-04T00:00:00Z', 'jrun-gone', 'implement_one', 'claude');
        "#,
    )
    .expect("seed legacy invocations");

    run_store_migrations(&conn, MIGRATIONS, None).expect("apply v36");

    let workspace_of = |run_id: &str| -> Option<String> {
        conn.query_row(
            "SELECT workspace_id FROM invocations WHERE job_run_id = ?1",
            [run_id],
            |row| row.get(0),
        )
        .expect("read invocation workspace")
    };
    assert_eq!(workspace_of("jrun-only-a").as_deref(), Some("ws_a"));
    assert_eq!(workspace_of("jrun-shared"), None);
    assert_eq!(workspace_of("jrun-gone"), None);
}

/// v70 reopens every admission-only row once, including rows from enabled
/// admissions that matched no population; those are indistinguishable from
/// rows written while experiments were disabled. A row beside an assignment
/// or exclusion stays, keeping that admission final.
/// Seeding needs the v69 ledger prefix, which no public boundary exposes.
#[test]
fn legacy_admission_only_rows_reopen_and_sticky_rows_stay() {
    let conn = Connection::open_in_memory().expect("open legacy database");
    let before = MIGRATIONS
        .iter()
        .position(|m| m.name == "reopen_legacy_experiment_admissions")
        .expect("v70 registered");
    run_store_migrations(&conn, &MIGRATIONS[..before], None).expect("migrate to v69");
    conn.execute_batch(
        r#"
            INSERT INTO experiment_admissions(workspace_id, task_id) VALUES
                ('ws_a', 'ORB-1'),
                ('ws_a', 'ORB-2'),
                ('ws_a', 'ORB-3'),
                ('ws_b', 'ORB-1');
            INSERT INTO experiment_assignments(workspace_id, experiment_id, task_id, arm, assigned_at, exclusion_reason) VALUES
                ('ws_a', 'exp-1', 'ORB-2', 'control', '2026-10-28T00:00:00Z', NULL),
                ('ws_a', 'exp-2', 'ORB-3', NULL, '2026-10-28T00:00:00Z', 'surface_conflict');
        "#,
    )
    .expect("seed legacy admissions");

    run_store_migrations(&conn, MIGRATIONS, None).expect("apply v70");

    let mut statement = conn
        .prepare("SELECT workspace_id, task_id FROM experiment_admissions ORDER BY 1, 2")
        .expect("prepare admission read");
    let admitted = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("read admissions")
        .collect::<Result<Vec<(String, String)>, _>>()
        .expect("collect admissions");
    assert_eq!(
        admitted,
        [
            ("ws_a".to_string(), "ORB-2".to_string()),
            ("ws_a".to_string(), "ORB-3".to_string()),
        ]
    );
}

// Safety invariant: every shipped ledger prefix has a stable schema. The
// public open boundary always runs the latest registry, so it cannot expose
// historical prefixes without widening production visibility (criterion 3).
#[test]
fn store_schema_prefix_goldens() {
    check_schema_prefix_goldens(
        "driver::sqlite::host::schema::tests::ledger::registry::store_schema_prefix_goldens",
        &STORE_DATABASE,
        MIGRATIONS,
        "src/driver/sqlite/host/schema/tests/store_schema.golden",
    );
}

// The same safety invariant for the task registry's own ledger, a separate
// SQLite file with a separate registry (criterion 3).
#[test]
fn task_registry_schema_prefix_goldens() {
    check_schema_prefix_goldens(
        "driver::sqlite::host::schema::tests::ledger::registry::task_registry_schema_prefix_goldens",
        &REGISTRY_DATABASE,
        schema::MIGRATIONS,
        "src/driver/sqlite/task_index/schema/tests/registry_schema.golden",
    );
}

fn check_schema_prefix_goldens(
    test: &str,
    database: &ledger::LedgeredDatabase,
    migrations: &[Migration],
    golden: &str,
) {
    const CHILD_ENV: &str = "ORBIT_STORE_SCHEMA_GOLDEN_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
        let root = tempfile::tempdir_in(orbit_common::test_env::canonical_temp_dir())
            .expect("isolated golden root");
        orbit_common::test_env::clear_inherited_authority(|key| {
            command.env_remove(key);
        });
        command
            .args(["--exact", test, "--nocapture"])
            .env(CHILD_ENV, "1")
            .env("HOME", root.path())
            .env("USERPROFILE", root.path())
            .current_dir(root.path());
        let output = orbit_common::test_env::run_child_test(&mut command, test, root.path());
        orbit_common::test_env::assert_child_test_passed(
            test,
            output.status,
            output.stdout,
            output.stderr,
        );
        return;
    }

    let mut previous = std::collections::BTreeSet::new();
    let mut actual = String::new();
    // Extend one database prefix by prefix. The runner applies migrations one
    // at a time, each in its own transaction, and writes the compatibility
    // record from the registry it is given, so after step N the schema and
    // record are exactly those of a binary whose registry ended at version N.
    let conn = Connection::open_in_memory().expect("schema fixture");
    for end in 1..=migrations.len() {
        ledger::run_database_migrations(&conn, database, &migrations[..end], None)
            .expect("apply ledger prefix");
        let mut stmt = conn
            .prepare(
                "SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name, tbl_name",
            )
            .expect("schema dump");
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .expect("schema rows");
        let current: std::collections::BTreeSet<String> = rows
            .map(|row| {
                let (kind, name, table, sql) = row.expect("schema row");
                // Normalize outer layout only; retain every byte inside SQL so
                // whitespace within string literals stays significant. Keep
                // NULL SQL on automatic indexes; omit physical root pages.
                let sql = sql.map(|sql| sql.trim().to_owned());
                serde_json::to_string(&(kind, name, table, sql)).expect("serialize schema row")
            })
            .collect();
        let migration = &migrations[end - 1];
        actual.push_str(&format!("v{} {}\n", migration.version, migration.name));
        // Lossless deltas keep all cumulative dumps reviewable: replaying
        // these removals/additions reconstructs the full dump at every N.
        for removed in previous.difference(&current) {
            actual.push_str(&format!("- {removed}\n"));
        }
        for added in current.difference(&previous) {
            actual.push_str(&format!("+ {added}\n"));
        }
        actual.push('\n');
        previous = current;
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(golden);
    if std::env::var_os("ORBIT_UPDATE_STORE_SCHEMA_GOLDENS").is_some() {
        std::fs::write(&path, &actual).expect("write schema golden");
    }
    let expected = std::fs::read_to_string(&path).expect("read schema golden");
    assert_eq!(
        actual, expected,
        "shipped {} schema changed; append a migration instead of editing a shipped body; \
         regenerate intentional additions with make goldens UPDATE=1",
        database.noun
    );
}
