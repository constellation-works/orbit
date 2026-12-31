//  Store migration compatibility paths through the public open boundary.
//  This separate integration area guards legacy schema repair and actor data
//  backfills; the schema golden covers the empty-database prefixes.

fn migration_freeze_isolated(test: &str) -> bool {
    const MARKER: &str = "ORBIT_MIGRATION_FREEZE_CHILD";
    if std::env::var(MARKER).as_deref() == Ok(test) {
        return true;
    }
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(MARKER, test)
        .env("HOME", root.path())
        .env("USERPROFILE", root.path())
        .current_dir(root.path());
    let output = test_env::run_child_test(&mut command, test, root.path());
    test_env::assert_child_test_passed(test, output.status, output.stdout, output.stderr);
    false
}

fn rewind(conn: &Connection, version: u32) {
    crate::support::drop_replayed_migration_tables(conn).unwrap();
    conn.execute(
        "DELETE FROM schema_meta WHERE key LIKE 'migration.v%' AND key >= ?1",
        [format!("migration.v{version:04}")],
    )
    .unwrap();
}

#[test]
fn defensive_recreation_survives_a_ledger_with_missing_tables() {
    if !migration_freeze_isolated("defensive_recreation_survives_a_ledger_with_missing_tables") {
        return;
    }
    for (version, table, expected_columns) in [
        (
            13,
            "task_reservations",
            vec!["workspace_id", "scope", "claim_token"],
        ),
        (
            15,
            "audit_events",
            vec!["workspace_id", "caller_machine_id", "trace_id", "caller_ip"],
        ),
    ] {
        let path = std::env::current_dir()
            .unwrap()
            .join(format!("v{version}.sqlite"));
        drop(Store::open(&path).unwrap());
        let conn = Connection::open(&path).unwrap();
        rewind(&conn, version);
        conn.execute_batch(&format!("DROP TABLE {table}")).unwrap();
        drop(conn);
        // The defensive recreation must still carry a malformed legacy
        // database through the full remaining ledger, and remain idempotent.
        for _ in 0..2 {
            drop(Store::open(&path).unwrap());
            let conn = Connection::open(&path).unwrap();
            let columns: Vec<String> = conn
                .prepare(&format!("PRAGMA table_info({table})"))
                .unwrap()
                .query_map([], |row| row.get(1))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            for column in &expected_columns {
                assert!(
                    columns.iter().any(|actual| actual == column),
                    "v{version} must recreate {table}.{column}"
                );
            }
            if version == 13 {
                conn.execute_batch(
                    "INSERT OR IGNORE INTO task_reservations
                    (reservation_id, workspace_orbit_dir, task_ids_json, files_json,
                     actor, created_at, expires_at)
                    VALUES ('legacy', '.', '[]', '[]', 'codex', '2026-01-01', '2026-01-02');",
                )
                .unwrap();
                let scope: String = conn
                    .query_row(
                        "SELECT scope FROM task_reservations WHERE reservation_id = 'legacy'",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    scope, "files",
                    "legacy reservations retain their scope default"
                );
            }
        }
    }
}

#[test]
fn actor_backfills_stamp_the_map_and_preserve_roles_and_current_rows() {
    if !migration_freeze_isolated(
        "actor_backfills_stamp_the_map_and_preserve_roles_and_current_rows",
    ) {
        return;
    }
    let labels = [
        " HUMAN ",
        "human:daniel",
        "HUMAN:Daniel",
        "human:",
        "dashboard",
        "admin",
        "hook",
        "unverified",
        "",
        "claude",
        "Fable-5.1",
        "gpt-6-luna",
        "haiku",
        "custom-model",
    ];
    for version in [16, 18] {
        let path = std::env::current_dir()
            .unwrap()
            .join(format!("actors-v{version}.sqlite"));
        drop(Store::open(&path).unwrap());
        let conn = Connection::open(&path).unwrap();
        rewind(&conn, version);
        for (index, label) in labels.iter().enumerate() {
            conn.execute(
                "INSERT INTO audit_events (execution_id, timestamp, command, role, status,
                 exit_code, duration_ms, working_directory, pid, actor_alias_version)
                 VALUES (?1, '2026-01-01', 'tool', ?2, 'success', 0, 0, '.', 1, ?3)",
                rusqlite::params![
                    index.to_string(),
                    label,
                    if version == 16 { None } else { Some(1) }
                ],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO audit_events (execution_id, timestamp, command, role, status,
             exit_code, duration_ms, working_directory, pid, actor_alias_version, actor_id)
             VALUES ('current', '2026-01-01', 'tool', 'claude', 'success', 0, 0, '.', 1, ?1, 'preserved')",
            [ACTOR_ALIAS_MAP_VERSION],
        ).unwrap();
        drop(conn);
        for _ in 0..2 {
            drop(Store::open(&path).unwrap());
            let conn = Connection::open(&path).unwrap();
            for (index, label) in labels.iter().enumerate() {
                let expected = canonical_actor_for_role_label(label);
                let actual = conn
                    .query_row(
                        "SELECT role, actor_kind, actor_id, actor_vendor, actor_family,
                     actor_model, actor_alias_version FROM audit_events WHERE execution_id = ?1",
                        [index.to_string()],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, Option<String>>(3)?,
                                row.get::<_, Option<String>>(4)?,
                                row.get::<_, Option<String>>(5)?,
                                row.get::<_, u32>(6)?,
                            ))
                        },
                    )
                    .unwrap();
                assert_eq!(
                    actual,
                    (
                        label.to_string(),
                        expected.kind.as_str().to_string(),
                        expected.id,
                        expected.vendor,
                        expected.family,
                        expected.model,
                        expected.alias_version
                    ),
                    "v{version} backfills {label:?} without rewriting its trust label"
                );
            }
            let preserved: String = conn
                .query_row(
                    "SELECT actor_id FROM audit_events WHERE execution_id = 'current'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                preserved, "preserved",
                "already-stamped actor rows are untouched"
            );
        }
    }
}

/// Rows stamped by alias map v4 recorded `human:<user>` and `dashboard` as
/// agents with the label as the model. Reopening a store that owes only the
/// v124 migration re-derives them as human with no model, and the per-actor
/// aggregate reports them under the human kind.
#[test]
fn alias_v5_migration_rederives_v4_human_and_dashboard_rows() {
    if !migration_freeze_isolated("alias_v5_migration_rederives_v4_human_and_dashboard_rows") {
        return;
    }
    assert_eq!(ACTOR_ALIAS_MAP_VERSION, 5);
    let path = std::env::current_dir()
        .unwrap()
        .join("actors-v5.sqlite");
    drop(Store::open(&path).unwrap());
    let conn = Connection::open(&path).unwrap();
    rewind(&conn, 124);
    for (execution_id, role) in [("v4-human", "human:daniel"), ("v4-dashboard", "dashboard")] {
        conn.execute(
            "INSERT INTO audit_events (execution_id, timestamp, command, role, status,
             exit_code, duration_ms, working_directory, pid, actor_kind, actor_id,
             actor_model, actor_alias_version)
             VALUES (?1, '2026-01-01', 'tool', ?2, 'success', 0, 0, '.', 1,
                     'agent', ?2, ?2, 4)",
            rusqlite::params![execution_id, role],
        )
        .unwrap();
    }
    drop(conn);

    let store = Store::open(&path).unwrap();
    let conn = Connection::open(&path).unwrap();
    for (execution_id, role) in [("v4-human", "human:daniel"), ("v4-dashboard", "dashboard")] {
        let actual = conn
            .query_row(
                "SELECT role, actor_kind, actor_id, actor_model, actor_alias_version
                 FROM audit_events WHERE execution_id = ?1",
                [execution_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, u32>(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            actual,
            (
                role.to_string(),
                "human".to_string(),
                canonical_actor_for_role_label(role).id,
                None,
                ACTOR_ALIAS_MAP_VERSION
            ),
            "v124 re-derives the v4-stamped {role} row without rewriting its role"
        );
    }
    drop(conn);

    let since = "2025-01-01T00:00:00Z".parse().unwrap();
    let aggregates = store
        .read()
        .unwrap()
        .audit_event()
        .aggregates_by_actor(&since)
        .unwrap();
    for actor in ["human:daniel", "dashboard"] {
        let entry = aggregates
            .iter()
            .find(|entry| entry.actor == actor)
            .unwrap_or_else(|| panic!("aggregate for {actor} is present"));
        assert_eq!(entry.kind, "human", "{actor} aggregates as human");
        assert_eq!(entry.vendor, None);
        assert_eq!(entry.family, None);
        assert_eq!(entry.total, 1);
    }
}

#[test]
fn forecast_attribution_migrates_legacy_rows_and_reopens_idempotently() {
    if !migration_freeze_isolated(
        "forecast_attribution_migrates_legacy_rows_and_reopens_idempotently",
    ) {
        return;
    }
    let path = std::env::current_dir().unwrap().join("attribution.sqlite");
    drop(Store::open(&path).unwrap());
    let conn = Connection::open(&path).unwrap();
    rewind(&conn, 53);
    conn.execute_batch(
        "ALTER TABLE admission_forecasts DROP COLUMN baseline_cpu_cores;
         ALTER TABLE admission_forecasts DROP COLUMN baseline_memory_bytes;
         ALTER TABLE admission_forecasts DROP COLUMN covered_deliveries_json;
         INSERT INTO admission_forecasts (
             workspace_id, run_id, forecast_at, mode, points_json,
             admitted_json, fit_admitted_json, fit_skipped_json
         ) VALUES ('ws_old', 'drain-old', '2026-10-17T00:00:00.000000Z', 'shadow',
                   '[{\"offset_minutes\":5,\"cpu_cores\":2.0,\"memory_bytes\":4096}]',
                   '[]', '[]', '[]');",
    )
    .unwrap();
    drop(conn);
    let since = "2026-10-16T00:00:00Z".parse().unwrap();
    for _ in 0..2 {
        let store = Store::open(&path).unwrap();
        let records = store
            .read()
            .unwrap()
            .resource_usage()
            .forecasts(since)
            .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].points[0].cpu_cores, 2.0);
        assert_eq!(records[0].baseline_cpu_cores, None);
        assert_eq!(records[0].baseline_memory_bytes, None);
        assert_eq!(records[0].covered_deliveries, None);
        drop(store);
        // Replaying the additive migration with its columns already present
        // must preserve legacy evidence too.
        let conn = Connection::open(&path).unwrap();
        rewind(&conn, 53);
    }
    drop(Store::open(&path).unwrap());
}

/// `(reservation id, kind, files, released at)` of every reservation row.
fn path_lease_era_reservations(conn: &Connection) -> Vec<(String, String, String, Option<String>)> {
    let mut stmt = conn
        .prepare(
            "SELECT reservation_id, kind, files_json, released_at
             FROM task_reservations ORDER BY reservation_id",
        )
        .unwrap();
    stmt.query_map([], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// A database that held a path lease and its notices: v115 drops the notice
/// table and its indexes, leaves every reservation row as it was, and the
/// row the lease left behind is no task reservation to a reader.
#[test]
fn path_lease_removal_drops_notices_and_leaves_reservation_rows() {
    if !migration_freeze_isolated("path_lease_removal_drops_notices_and_leaves_reservation_rows") {
        return;
    }
    let root = std::env::current_dir().unwrap();
    let path = root.join("leases.sqlite");
    drop(Store::open(&path).unwrap());
    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "DELETE FROM schema_meta WHERE key LIKE 'migration.v%' AND key >= 'migration.v0115'",
        [],
    )
    .unwrap();
    conn.execute_batch(
        "DROP TABLE run_memory_pressure;
         CREATE TABLE lease_notices (
             seq INTEGER PRIMARY KEY AUTOINCREMENT,
             workspace_id TEXT,
             workspace_orbit_dir TEXT NOT NULL,
             lease_id TEXT NOT NULL REFERENCES task_reservations(reservation_id),
             kind TEXT NOT NULL,
             payload_json TEXT NOT NULL,
             event_key TEXT NOT NULL,
             UNIQUE(lease_id, event_key)
         );
         CREATE INDEX lease_notices_workspace_seq ON lease_notices(workspace_id, seq);
         CREATE INDEX lease_notices_dir_seq ON lease_notices(workspace_orbit_dir, seq);
         INSERT INTO task_reservations(
             reservation_id, workspace_orbit_dir, workspace_id, task_ids_json, files_json,
             actor, created_at, expires_at, scope, kind, mode
         ) VALUES
             ('reservation-1', '/ws', 'ws', '[\"t\"]', '[\"src/a.rs\"]', 'actor',
              '2026-01-01T00:00:01Z', '2099-01-01T00:00:00Z', 'files', 'task_reservation', 'hard'),
             ('lease-1', '/ws', 'ws', '[]', '[\"src/b.rs\"]', 'actor',
              '2026-01-01T00:00:02Z', '2099-01-01T00:00:00Z', 'files', 'lease', 'hard');
         INSERT INTO lease_notices(
             workspace_id, workspace_orbit_dir, lease_id, kind, payload_json, event_key
         ) VALUES ('ws', '/ws', 'lease-1', 'overlap', '{}', 'reservation:reservation-1');",
    )
    .unwrap();
    let before = path_lease_era_reservations(&conn);
    drop(conn);

    let store = Store::open(&path).unwrap();
    let active = reservation_repository(&root, store)
        .inspect_active_task_reservations("/ws", Some("ws"))
        .unwrap();
    assert_eq!(
        active
            .iter()
            .map(|row| row.reservation_id.as_str())
            .collect::<Vec<_>>(),
        ["reservation-1"],
        "a row a lease left behind is not a task reservation"
    );

    let conn = Connection::open(&path).unwrap();
    let leftovers: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'lease_notices%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(leftovers, 0, "the notice table and its indexes are gone");
    assert_eq!(path_lease_era_reservations(&conn), before);
    drop(conn);
    // The step is recorded: reopening applies nothing further.
    drop(Store::open(&path).unwrap());
}

/// A v114 store holding a stale `consensus_lease` row migrates through v115
/// and v116, drops the `consensus_lease` table, and reopens idempotently at
/// the newest schema.
#[test]
fn consensus_lease_removal_migrates_from_v114_and_drops_lease_row() {
    if !migration_freeze_isolated("consensus_lease_removal_migrates_from_v114_and_drops_lease_row")
    {
        return;
    }
    let root = std::env::current_dir().unwrap();
    let path = root.join("consensus-v114.sqlite");
    drop(Store::open(&path).unwrap());
    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "DELETE FROM schema_meta WHERE key LIKE 'migration.v%' AND key >= 'migration.v0115'",
        [],
    )
    .unwrap();
    conn.execute_batch(
        "CREATE TABLE lease_notices (
             seq INTEGER PRIMARY KEY AUTOINCREMENT,
             workspace_id TEXT,
             workspace_orbit_dir TEXT NOT NULL,
             lease_id TEXT NOT NULL REFERENCES task_reservations(reservation_id),
             kind TEXT NOT NULL,
             payload_json TEXT NOT NULL,
             event_key TEXT NOT NULL,
             UNIQUE(lease_id, event_key)
         );
         CREATE INDEX lease_notices_workspace_seq ON lease_notices(workspace_id, seq);
         CREATE INDEX lease_notices_dir_seq ON lease_notices(workspace_orbit_dir, seq);
         DROP TABLE run_memory_pressure;
         CREATE TABLE consensus_lease (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             seat TEXT NOT NULL,
             mandate TEXT NOT NULL,
             term INTEGER NOT NULL CHECK (term > 0),
             expires_at_ms INTEGER NOT NULL,
             elected_term INTEGER
         );
         INSERT INTO consensus_lease (id, seat, mandate, term, expires_at_ms, elected_term)
         VALUES (1, 'orbit', 'ORB-1', 3, 1797638400000, 3);",
    )
    .unwrap();
    let seeded_rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM consensus_lease", [], |row| row.get(0))
        .unwrap();
    assert_eq!(seeded_rows, 1);
    drop(conn);

    let pending = read_schema_ledger_status(&path).unwrap();
    assert_eq!(pending.current_version, 114);
    assert_eq!(
        pending
            .pending
            .iter()
            .map(|entry| (entry.version, entry.name))
            .take(2)
            .collect::<Vec<_>>(),
        [(115, "remove_path_leases"), (116, "remove_consensus_lease"),]
    );

    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SUPPORTED_SCHEMA_VERSION);
    drop(store);

    let conn = Connection::open(&path).unwrap();
    let leftovers: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'consensus_lease%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(leftovers, 0, "the consensus_lease table must be dropped");
    drop(conn);

    // The step is recorded: reopening applies nothing further.
    let reopened = Store::open(&path).unwrap();
    assert_eq!(reopened.schema_version().unwrap(), SUPPORTED_SCHEMA_VERSION);
}

/// A reservation row written before v61 added the lease columns reads back as
/// an exclusive task reservation after the upgrade: the v61 `kind` default
/// makes it a task reservation, and the public conflict check names it as the
/// holder of its file. The schema and listing checks do not seed such a row.
#[test]
fn pre_lease_reservation_row_holds_its_file_after_upgrade() {
    use orbit_store::contract::{TaskLockConflict, TaskLockHolder, TaskReservationCheckParams};
    if !migration_freeze_isolated("pre_lease_reservation_row_holds_its_file_after_upgrade") {
        return;
    }
    let root = std::env::current_dir().unwrap();
    let path = root.join("pre-lease.sqlite");
    drop(Store::open(&path).unwrap());
    let conn = Connection::open(&path).unwrap();
    // Rewind to the shape before v61 and drop every reservation column that
    // v61, v65, v66 and v67 added, so the reopen replays v61 through v115 over
    // a legacy row.
    rewind(&conn, 61);
    conn.execute_batch(
        "DROP INDEX idx_task_reservations_kind_release;
         ALTER TABLE task_reservations DROP COLUMN kind;
         ALTER TABLE task_reservations DROP COLUMN mode;
         ALTER TABLE task_reservations DROP COLUMN principal;
         ALTER TABLE task_reservations DROP COLUMN principal_class;
         ALTER TABLE task_reservations DROP COLUMN machine_id;
         ALTER TABLE task_reservations DROP COLUMN priority;
         ALTER TABLE task_reservations DROP COLUMN tags_json;
         ALTER TABLE task_reservations DROP COLUMN base_branch;
         ALTER TABLE task_reservations DROP COLUMN bound_branch;
         ALTER TABLE task_reservations DROP COLUMN heartbeat_at;
         ALTER TABLE task_reservations DROP COLUMN token_id;
         ALTER TABLE task_reservations DROP COLUMN queued_files_json;
         ALTER TABLE task_reservations DROP COLUMN queued_at;
         ALTER TABLE task_reservations DROP COLUMN queue_kind;
         ALTER TABLE task_reservations DROP COLUMN notice_cursor;
         INSERT INTO task_reservations(
             reservation_id, workspace_orbit_dir, workspace_id, task_ids_json, files_json,
             actor, created_at, expires_at, scope
         ) VALUES ('reservation-legacy', 'fixture', NULL, '[\"T-1\"]', '[\"file:shared.txt\"]',
                   'operator', '2026-01-01T00:00:01Z', '2099-01-01T00:00:00Z', 'files');",
    )
    .unwrap();
    let seeded: Vec<String> = conn
        .prepare("SELECT name FROM pragma_table_info('task_reservations')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        seeded,
        [
            "reservation_id",
            "workspace_orbit_dir",
            "workspace_id",
            "task_ids_json",
            "files_json",
            "actor",
            "created_at",
            "expires_at",
            "released_at",
            "owner_run_id",
            "owner_metadata_json",
            "release_reason",
            "release_metadata_json",
            "scope",
            "claim_token",
        ],
        "the seeded reservation has the pre-v61 columns, without the v65 notice cursor"
    );
    drop(conn);

    let store = reservation_repository(&root, Store::open(&path).unwrap());
    let active = store
        .inspect_active_task_reservations("fixture", None)
        .unwrap();
    assert_eq!(
        active
            .iter()
            .map(|row| row.reservation_id.as_str())
            .collect::<Vec<_>>(),
        ["reservation-legacy"],
        "a pre-lease row reads back as an active task reservation"
    );
    let check = store
        .check_task_reservation_conflicts(TaskReservationCheckParams {
            workspace_orbit_dir: "fixture".into(),
            workspace_id: None,
            requested_files: vec!["file:shared.txt".into()],
        })
        .unwrap();
    assert_eq!(
        check.conflicts,
        [TaskLockConflict {
            file: "file:shared.txt".into(),
            held_by: TaskLockHolder::Reservation,
            held_by_id: "reservation-legacy".into(),
        }],
        "a pre-lease reservation stays an exclusive holder of its file"
    );
}
