//  Bounded retention through the public retention contract: audit rows and
//  terminal run state older than a cutoff go in short batches, everything
//  else stays.

/// Run `test` again in a child process rooted in a fresh directory, or return
/// that directory when already inside the child.
fn store_retention_isolated(test: &str, timeout: Duration) -> Option<std::path::PathBuf> {
    const CHILD: &str = "ORBIT_STORE_RETENTION_CHILD";

    if std::env::var(CHILD).as_deref() == Ok(test) {
        return Some(std::env::current_dir().unwrap());
    }
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD, test)
        .env("HOME", root.path())
        .env("USERPROFILE", root.path())
        .current_dir(root.path());
    let output = process::run_bounded_capped(&mut command, timeout, 256 * 1024).unwrap();
    test_env::assert_child_test_passed(test, output.status, output.stdout, output.stderr);
    None
}

fn workspace_only(id: &str) -> RetentionWorkspaceScope<'_> {
    RetentionWorkspaceScope {
        workspace_id: id,
        legacy_ids: None,
    }
}

fn count(store: &Store, sql: &str) -> i64 {
    store
        .connection()
        .lock()
        .unwrap()
        .query_row(sql, [], |row| row.get(0))
        .expect(sql)
}

fn insert_command_audit(store: &Store, execution_id: &str, at: DateTime<Utc>) {
    store
        .connection()
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO audit_events (execution_id, timestamp, command, role, status, \
                 exit_code, duration_ms, working_directory, pid) \
             VALUES (?1, ?2, 'task', 'codex', 'success', 0, 1, '.', 1)",
            rusqlite::params![execution_id, at.to_rfc3339()],
        )
        .unwrap();
}

/// Insert `rows` run-audit rows for `workspace_id`, one second apart from
/// `first`, in a single statement.
fn insert_run_audit(store: &Store, workspace_id: &str, first: DateTime<Utc>, rows: i64) {
    store
        .connection()
        .lock()
        .unwrap()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < ?3) \
             INSERT INTO v2_audit_events (workspace_id, event_id, source, schema_version, \
                 event_type, ts, run_id, agent_identity, payload_json) \
             SELECT ?1, 'evt-' || i, 'loop_event', 1, 'tool.call.result', \
                 strftime('%Y-%m-%dT%H:%M:%S+00:00', ?2, '+' || i || ' seconds'), \
                 'jrun-' || (i / 100), 'codex', \
                 '{\"type\":\"tool.call.result\",\"output_ref\":\"' || i || '\"}' \
             FROM n",
            rusqlite::params![
                workspace_id,
                first.format("%Y-%m-%d %H:%M:%S").to_string(),
                rows
            ],
        )
        .unwrap();
}

#[test]
fn blob_reference_scan_stops_at_its_initial_high_water_mark() {
    const TEST: &str = "blob_reference_scan_stops_at_its_initial_high_water_mark";
    let Some(root) = store_retention_isolated(TEST, Duration::from_secs(60)) else {
        return;
    };
    let store = Store::open(&root.join("references.db")).unwrap();
    let at = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    insert_run_audit(&store, "initial", at, 2_000);
    let mut visited = 0;
    orbit_store::visit_blob_reference_text(&store, None, &mut |_| {
        if visited == 0 {
            insert_run_audit(&store, "arriving", at, 1);
        }
        visited += 1;
    })
    .unwrap();
    assert_eq!(
        visited, 2_000,
        "a GC scan must not chase new audit traffic past its initial end (ORB-24645)"
    );
    assert_eq!(count(&store, "SELECT COUNT(*) FROM v2_audit_events"), 2_001);
}

/// The calling thread's CPU time. A saturated host stretches wall-clock time
/// without changing the work a batch does, so a batch's cost is read here.
#[cfg(unix)]
fn thread_cpu_time() -> Duration {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::zeroed();
    // Safety: `clock_gettime` fills the `timespec` it is handed and reads nothing else.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, time.as_mut_ptr()) },
        0
    );
    // Safety: a zero return means the kernel filled `time`.
    let time = unsafe { time.assume_init() };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

#[cfg(not(unix))]
fn thread_cpu_time() -> Duration {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed()
}

/// Run `batch` until it removes nothing. Returns the rows removed and the
/// slowest batch's thread CPU time.
fn drain(mut batch: impl FnMut() -> usize) -> (usize, Duration) {
    let mut removed = 0;
    let mut slowest = Duration::ZERO;
    loop {
        let started = thread_cpu_time();
        let n = batch();
        slowest = slowest.max(thread_cpu_time() - started);
        if n == 0 {
            return (removed, slowest);
        }
        removed += n;
    }
}

#[test]
fn audit_retention_removes_only_rows_past_the_cutoff() {
    const TEST: &str = "audit_retention_removes_only_rows_past_the_cutoff";
    let Some(root) = store_retention_isolated(TEST, Duration::from_secs(60)) else {
        return;
    };
    let store = Store::open(&root.join("orbit.db")).unwrap();
    let cutoff = Utc.with_ymd_and_hms(2026, 9, 1, 0, 0, 0).unwrap();
    for day in 0..4 {
        insert_command_audit(
            &store,
            &format!("old-{day}"),
            cutoff - TimeDelta::days(day + 1),
        );
        insert_command_audit(&store, &format!("new-{day}"), cutoff + TimeDelta::days(day));
    }
    insert_run_audit(&store, "ws_a", cutoff - TimeDelta::seconds(250), 500);
    insert_run_audit(&store, "ws_b", cutoff - TimeDelta::days(30), 40);

    let command = store
        .read()
        .unwrap()
        .retention()
        .audit_selection(AuditRetentionTable::Command, workspace_only("ws_a"), cutoff)
        .unwrap();
    assert_eq!(command.rows, 4);
    assert!(command.bytes > 0);
    let run = store
        .read()
        .unwrap()
        .retention()
        .audit_selection(AuditRetentionTable::Run, workspace_only("ws_a"), cutoff)
        .unwrap();
    assert_eq!(
        run.rows, 250,
        "only this workspace's rows before the cutoff"
    );
    assert!(run.bytes > 0);

    // Planning wrote nothing.
    assert_eq!(count(&store, "SELECT COUNT(*) FROM audit_events"), 8);
    assert_eq!(count(&store, "SELECT COUNT(*) FROM v2_audit_events"), 540);

    let (removed, _) = drain(|| {
        store
            .write(|tx| {
                tx.retention().delete_audit_batch(
                    AuditRetentionTable::Command,
                    workspace_only("ws_a"),
                    cutoff,
                    3,
                )
            })
            .unwrap()
    });
    assert_eq!(removed, 4);
    let (removed, _) = drain(|| {
        store
            .write(|tx| {
                tx.retention().delete_audit_batch(
                    AuditRetentionTable::Run,
                    workspace_only("ws_a"),
                    cutoff,
                    64,
                )
            })
            .unwrap()
    });
    assert_eq!(removed, 250);

    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM audit_events WHERE execution_id LIKE 'new-%'"
        ),
        4
    );
    assert_eq!(count(&store, "SELECT COUNT(*) FROM audit_events"), 4);
    assert_eq!(
        count(
            &store,
            &format!(
                "SELECT COUNT(*) FROM v2_audit_events WHERE workspace_id = 'ws_a' AND ts < '{}'",
                cutoff.to_rfc3339()
            )
        ),
        0
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM v2_audit_events WHERE workspace_id = 'ws_a'"
        ),
        250
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM v2_audit_events WHERE workspace_id = 'ws_b'"
        ),
        40,
        "another workspace's run audit is out of scope"
    );
    for table in [AuditRetentionTable::Command, AuditRetentionTable::Run] {
        assert_eq!(
            store
                .read()
                .unwrap()
                .retention()
                .audit_selection(table, workspace_only("ws_a"), cutoff)
                .unwrap(),
            RetentionSelection::default()
        );
    }
    let space = store.read().unwrap().retention().space().unwrap();
    assert!(space.page_size > 0 && space.page_count > 0);
    assert!(
        space.freelist_pages > 0,
        "deleted rows leave reusable pages"
    );
}

#[test]
fn million_row_run_audit_prunes_in_sub_second_batches() {
    const TEST: &str = "million_row_run_audit_prunes_in_sub_second_batches";
    let Some(root) = store_retention_isolated(TEST, Duration::from_secs(600)) else {
        return;
    };
    let store = Store::open(&root.join("orbit.db")).unwrap();
    let cutoff = Utc.with_ymd_and_hms(2026, 9, 1, 0, 0, 0).unwrap();
    // 100_000 rows, one second apart, so half predate the cutoff. The bound
    // below is per `BATCH_ROWS` batch, which this history still exercises.
    insert_run_audit(&store, "ws_a", cutoff - TimeDelta::seconds(50_000), 100_000);
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM v2_audit_events"),
        100_000
    );

    let (removed, slowest) = drain(|| {
        store
            .write(|tx| {
                tx.retention().delete_audit_batch(
                    AuditRetentionTable::Run,
                    workspace_only("ws_a"),
                    cutoff,
                    BATCH_ROWS,
                )
            })
            .unwrap()
    });
    assert_eq!(removed, 50_000);
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM v2_audit_events"),
        50_000
    );
    assert!(
        slowest < Duration::from_secs(1),
        "one {BATCH_ROWS}-row retention batch held the write lock for {slowest:?} of CPU"
    );
}

fn insert_journal_row(
    store: &Store,
    workspace_id: &str,
    journal_id: &str,
    task_id: &str,
    state: &str,
    created_at: DateTime<Utc>,
) {
    let applied_at =
        (state == "applied").then(|| (created_at + TimeDelta::seconds(1)).to_rfc3339());
    store
        .connection()
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO task_commit_journal (journal_id, workspace_id, task_id, state, \
                 intent_json, created_at, committed_at, applied_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)",
            rusqlite::params![
                journal_id,
                workspace_id,
                task_id,
                state,
                format!(
                    "{{\"task_id\":\"{task_id}\",\"pad\":\"{}\"}}",
                    "x".repeat(512)
                ),
                created_at.to_rfc3339(),
                applied_at
            ],
        )
        .unwrap();
}

fn journal_ids(store: &Store, sql: &str) -> Vec<String> {
    let connection = store.connection();
    let conn = connection.lock().unwrap();
    let mut stmt = conn.prepare(sql).unwrap();
    stmt.query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// Applied journal rows settled before the cutoff go, oldest first, in
/// batches by key. Each task keeps its newest applied row, and prepared,
/// committed and aborted rows stay however old they are. Another registered
/// workspace is out of scope; a legacy partition the caller names is in.
#[test]
fn journal_retention_removes_old_applied_rows_and_keeps_unsettled_and_newest() {
    const TEST: &str = "journal_retention_removes_old_applied_rows_and_keeps_unsettled_and_newest";
    let Some(root) = store_retention_isolated(TEST, Duration::from_secs(60)) else {
        return;
    };
    let store = Store::open(&root.join("orbit.db")).unwrap();
    let cutoff = Utc.with_ymd_and_hms(2026, 9, 1, 0, 0, 0).unwrap();
    let days_before = |days: i64| cutoff - TimeDelta::days(days);
    for (workspace_id, journal_id, task_id, state, created_at) in [
        // Three old applied rows: the two older go, the newest stays.
        ("ws_a", "a-t1-1", "T-1", "applied", days_before(30)),
        ("ws_a", "a-t1-2", "T-1", "applied", days_before(20)),
        ("ws_a", "a-t1-3", "T-1", "applied", days_before(10)),
        // A lone old applied row is its task's newest.
        ("ws_a", "a-t2-1", "T-2", "applied", days_before(30)),
        // Old applied rows go once a newer one exists past the cutoff, which
        // itself stays.
        ("ws_a", "a-t3-1", "T-3", "applied", days_before(30)),
        ("ws_a", "a-t3-2", "T-3", "applied", days_before(5)),
        (
            "ws_a",
            "a-t3-3",
            "T-3",
            "applied",
            cutoff + TimeDelta::days(1),
        ),
        // Unsettled and aborted rows are never selected, however old.
        ("ws_a", "a-t4-prepared", "T-4", "prepared", days_before(40)),
        (
            "ws_a",
            "a-t4-committed",
            "T-4",
            "committed",
            days_before(40),
        ),
        ("ws_a", "a-t4-aborted", "T-4", "aborted", days_before(40)),
        ("ws_a", "a-t4-1", "T-4", "applied", days_before(35)),
        ("ws_a", "a-t4-2", "T-4", "applied", days_before(34)),
        // Another registered workspace keeps its own window.
        ("ws_b", "b-t1-1", "T-1", "applied", days_before(30)),
        ("ws_b", "b-t1-2", "T-1", "applied", days_before(20)),
        // A legacy partition the caller names is pruned like this one.
        ("ws_old", "old-t1-1", "T-1", "applied", days_before(30)),
        ("ws_old", "old-t1-2", "T-1", "applied", days_before(20)),
    ] {
        insert_journal_row(&store, workspace_id, journal_id, task_id, state, created_at);
    }
    assert_eq!(
        store
            .read()
            .unwrap()
            .retention()
            .workspace_ids(RetentionIdSource::CommitJournal)
            .unwrap()
            .len(),
        3
    );
    let legacy = vec!["ws_old".to_string()];
    let scope = RetentionWorkspaceScope {
        workspace_id: "ws_a",
        legacy_ids: Some(&legacy),
    };

    let plan = store
        .read()
        .unwrap()
        .retention()
        .journal_candidates(scope, cutoff)
        .unwrap();
    assert_eq!(
        plan.journal_ids,
        ["a-t4-1", "a-t1-1", "a-t3-1", "a-t1-2", "a-t3-2", "old-t1-1"],
        "old applied rows except each task's newest, oldest first per workspace"
    );
    assert!(plan.bytes >= 6 * 512, "bytes cover the stored intents");
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM task_commit_journal"),
        16,
        "planning wrote nothing"
    );

    let mut batches = plan.journal_ids.chunks(4);
    let (removed, _) = drain(|| {
        batches
            .next()
            .map(|batch| {
                store
                    .write(|tx| tx.retention().delete_applied_journal_rows(batch))
                    .unwrap()
            })
            .unwrap_or(0)
    });
    assert_eq!(removed, 6);
    assert_eq!(
        store
            .write(|tx| tx
                .retention()
                .delete_applied_journal_rows(&plan.journal_ids))
            .unwrap(),
        0,
        "a repeated batch deletes nothing"
    );
    assert_eq!(
        store
            .write(|tx| tx
                .retention()
                .delete_applied_journal_rows(&["a-t4-committed".to_string()]))
            .unwrap(),
        0,
        "a batch never deletes a row that is not applied"
    );

    assert_eq!(
        journal_ids(
            &store,
            "SELECT journal_id FROM task_commit_journal ORDER BY journal_id"
        ),
        [
            "a-t1-3",
            "a-t2-1",
            "a-t3-3",
            "a-t4-2",
            "a-t4-aborted",
            "a-t4-committed",
            "a-t4-prepared",
            "b-t1-1",
            "b-t1-2",
            "old-t1-2",
        ]
    );
    assert_eq!(
        store
            .read()
            .unwrap()
            .retention()
            .journal_candidates(scope, cutoff)
            .unwrap(),
        JournalRetentionCandidates::default()
    );
}

/// The first journal pass ranked rows with a correlated subquery per
/// candidate, which took 60 s on 40,000 rows inside its write transaction.
/// The selection must be one indexed read whose cost is a sort, and each
/// 1,000-row delete batch must stay short.
#[test]
fn forty_thousand_row_journal_selects_once_and_deletes_in_short_batches() {
    const TEST: &str = "forty_thousand_row_journal_selects_once_and_deletes_in_short_batches";
    const ROWS: i64 = 40_000;
    const TASKS: i64 = 397;
    let Some(root) = store_retention_isolated(TEST, Duration::from_secs(300)) else {
        return;
    };
    let store = Store::open(&root.join("orbit.db")).unwrap();
    let cutoff = Utc.with_ymd_and_hms(2026, 9, 1, 0, 0, 0).unwrap();
    let first = cutoff - TimeDelta::seconds(ROWS / 2);
    let state_of = |i: i64| match i % 10 {
        0 => "committed",
        1 => "prepared",
        2 => "aborted",
        _ => "applied",
    };
    store
        .connection()
        .lock()
        .unwrap()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < ?2) \
             INSERT INTO task_commit_journal (journal_id, workspace_id, task_id, state, \
                 intent_json, created_at, committed_at, applied_at) \
             SELECT printf('commit-%06d', i), 'ws_a', 'T-' || (i % ?3), \
                 CASE i % 10 WHEN 0 THEN 'committed' WHEN 1 THEN 'prepared' \
                     WHEN 2 THEN 'aborted' ELSE 'applied' END, \
                 '{\"pad\":\"' || hex(randomblob(256)) || '\"}', \
                 strftime('%Y-%m-%dT%H:%M:%S+00:00', ?1, '+' || i || ' seconds'), NULL, \
                 CASE WHEN i % 10 > 2 THEN \
                     strftime('%Y-%m-%dT%H:%M:%S+00:00', ?1, '+' || (i + 1) || ' seconds') END \
             FROM n",
            rusqlite::params![first.format("%Y-%m-%d %H:%M:%S").to_string(), ROWS, TASKS],
        )
        .unwrap();
    // The oracle: applied rows settled before the cutoff that are not their
    // task's newest applied row.
    let mut newest = std::collections::HashMap::new();
    for i in (0..ROWS).filter(|i| state_of(*i) == "applied") {
        newest.insert(i % TASKS, i);
    }
    let expected = (0..ROWS)
        .filter(|i| state_of(*i) == "applied")
        .filter(|i| first + TimeDelta::seconds(i + 1) < cutoff)
        .filter(|i| newest[&(i % TASKS)] != *i)
        .count();
    assert!(expected > 10_000, "the fixture selects a large history");

    let started = thread_cpu_time();
    let plan = store
        .read()
        .unwrap()
        .retention()
        .journal_candidates(workspace_only("ws_a"), cutoff)
        .unwrap();
    let selection = thread_cpu_time() - started;
    assert_eq!(plan.journal_ids.len(), expected);
    assert!(
        selection < Duration::from_secs(5),
        "selecting from {ROWS} journal rows took {selection:?} of CPU"
    );

    let mut batches = plan.journal_ids.chunks(BATCH_ROWS);
    let (removed, slowest) = drain(|| {
        batches
            .next()
            .map(|batch| {
                store
                    .write(|tx| tx.retention().delete_applied_journal_rows(batch))
                    .unwrap()
            })
            .unwrap_or(0)
    });
    assert_eq!(removed, expected);
    assert!(
        slowest < Duration::from_secs(1),
        "one {BATCH_ROWS}-row journal batch held the write lock for {slowest:?} of CPU"
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM task_commit_journal WHERE state <> 'applied'"
        ),
        ROWS * 3 / 10,
        "prepared, committed and aborted rows all stay"
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(DISTINCT task_id) FROM task_commit_journal WHERE state = 'applied'"
        ),
        TASKS,
        "every task keeps an applied row"
    );
    assert!(
        store
            .read()
            .unwrap()
            .retention()
            .journal_candidates(workspace_only("ws_a"), cutoff)
            .unwrap()
            .journal_ids
            .is_empty()
    );
}

fn insert_backlog_forecast(store: &Store, workspace_id: &str, at: DateTime<Utc>) {
    insert_versioned_forecast(store, workspace_id, at, 8);
}

fn insert_versioned_forecast(
    store: &Store,
    workspace_id: &str,
    at: DateTime<Utc>,
    model_version: u32,
) {
    store
        .write(|tx| {
            tx.backlog_forecast()
                .put(&orbit_store::contract::StoredBacklogForecast {
                    workspace_id: workspace_id.to_string(),
                    forecast_at: at,
                    model_version,
                    inputs_json: format!("{{\"pad\":\"{}\"}}", "x".repeat(64)),
                    result_json: "{\"p50\":1}".to_string(),
                    tasks_json: "[]".to_string(),
                })
        })
        .unwrap();
}

/// Delete `keys` through the writer, `batch` rows per transaction.
fn delete_in_batches(store: &Store, keys: &[(String, String)], batch: usize) -> usize {
    keys.chunks(batch)
        .map(|chunk| {
            store
                .write(|tx| tx.retention().delete_backlog_forecast_rows(chunk))
                .unwrap()
        })
        .sum()
}

/// Backlog forecast retention selects rows past the cutoff in batches but
/// never a workspace's newest rows, and never another workspace's rows.
/// Rows of a model version below the mature cohorts' first have no cohort.
#[test]
fn backlog_forecast_retention_keeps_newest_and_prunes_past_cutoff() {
    const TEST: &str = "backlog_forecast_retention_keeps_newest_and_prunes_past_cutoff";
    let Some(root) = store_retention_isolated(TEST, Duration::from_secs(60)) else {
        return;
    };
    let store = Store::open(&root.join("orbit.db")).unwrap();
    let cutoff = Utc.with_ymd_and_hms(2026, 9, 1, 0, 0, 0).unwrap();
    let keep = BacklogForecastKeep {
        newest: 60,
        mature_per_version: 60,
    };
    // `ws_a` holds 100 hourly rows ending one day past the cutoff: 75 are
    // older than the cutoff, but the newest 60 stay whatever their age, so
    // only 40 are candidates.
    let newest_a = cutoff + TimeDelta::days(1);
    for i in 0..100 {
        insert_backlog_forecast(&store, "ws_a", newest_a - TimeDelta::hours(i));
    }
    // `ws_b` is older than the cutoff throughout: its newest 60 stay, so
    // only its oldest 10 are candidates.
    let newest_b = cutoff - TimeDelta::days(1);
    for i in 0..70 {
        insert_backlog_forecast(&store, "ws_b", newest_b - TimeDelta::hours(i));
    }
    assert_eq!(
        store
            .read()
            .unwrap()
            .retention()
            .workspace_ids(RetentionIdSource::BacklogForecast)
            .unwrap()
            .len(),
        2
    );

    let plan = store
        .read()
        .unwrap()
        .retention()
        .backlog_forecast_candidates(workspace_only("ws_a"), cutoff, keep)
        .unwrap();
    assert_eq!(plan.keys.len(), 40);
    assert!(plan.bytes > 40 * 64, "bytes cover the stored documents");
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM backlog_forecasts"),
        170,
        "planning wrote nothing"
    );

    let legacy = vec!["ws_b".to_string()];
    let scope = RetentionWorkspaceScope {
        workspace_id: "ws_a",
        legacy_ids: Some(&legacy),
    };
    assert_eq!(
        store
            .read()
            .unwrap()
            .retention()
            .backlog_forecast_candidates(scope, cutoff, keep)
            .unwrap()
            .keys
            .len(),
        50,
        "a named legacy partition is pruned like this one"
    );

    let removed = delete_in_batches(&store, &plan.keys, 15);
    assert_eq!(removed, 40);
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM backlog_forecasts WHERE workspace_id = 'ws_a'"
        ),
        60
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM backlog_forecasts WHERE workspace_id = 'ws_b'"
        ),
        70,
        "another workspace is out of scope"
    );
    assert_eq!(
        store
            .connection()
            .lock()
            .unwrap()
            .query_row(
                "SELECT MIN(forecast_at) FROM backlog_forecasts WHERE workspace_id = 'ws_a'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        (newest_a - TimeDelta::hours(59)).to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        "the newest 60 rows stay"
    );
    assert_eq!(
        store
            .read()
            .unwrap()
            .retention()
            .backlog_forecast_candidates(workspace_only("ws_a"), cutoff, keep)
            .unwrap(),
        BacklogForecastCandidates::default()
    );
}

#[test]
fn blob_scan_reads_compressed_terminal_pipeline() {
    const TEST: &str = "blob_scan_reads_compressed_terminal_pipeline";
    let Some(root) = store_retention_isolated(TEST, Duration::from_secs(60)) else {
        return;
    };
    let store = Store::open(&root.join("references.db")).unwrap();
    let mut state = orbit_types::workflow::PipelineState::new(
        "jrun-compressed".into(),
        "job".into(),
        serde_json::json!({}),
    );
    state.pipeline = serde_json::json!({"collect": {"output_ref": "blob:unique-reference"}});
    state.compact_for_terminal(orbit_types::workflow::JobRunState::Success);
    let raw = serde_json::to_string(&state).unwrap();
    {
        let db = store.connection();
        let db = db.lock().unwrap();
        db.execute(
            "INSERT INTO job_runs (workspace_id, run_id, job_id, attempt, state, scheduled_at, created_at) VALUES ('ws', 'jrun-compressed', 'job', 1, 'success', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        ).unwrap();
        db.execute(
            "INSERT INTO job_run_states (workspace_id, run_id, pipeline_state_json) VALUES ('ws', 'jrun-compressed', ?1)",
            [raw],
        ).unwrap();
    }
    let mut texts = Vec::new();
    orbit_store::visit_blob_reference_text(&store, None, &mut |text| texts.push(text.to_string()))
        .unwrap();
    assert!(
        texts
            .iter()
            .any(|text| text.contains("blob:unique-reference"))
    );
    store
        .connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE job_run_states SET pipeline_state_json = ?1 WHERE run_id = 'jrun-compressed'",
            [r#"{"terminal_pipeline_compressed":true,"#],
        )
        .unwrap();
    assert!(orbit_store::visit_blob_reference_text(&store, None, &mut |_| {}).is_err());
}

/// Pruning keeps each model version's newest mature rows beside the newest
/// rows overall, so calibration's per-version mature read survives a sweep
/// that finds more than 60 younger rows; another workspace stays untouched.
/// A row exactly at the cutoff is mature, so it takes a version-25 slot: the
/// mature boundary is inclusive.
#[test]
fn backlog_forecast_retention_keeps_mature_cohort_per_version() {
    const TEST: &str = "backlog_forecast_retention_keeps_mature_cohort_per_version";
    let Some(root) = store_retention_isolated(TEST, Duration::from_secs(60)) else {
        return;
    };
    let store = Store::open(&root.join("orbit.db")).unwrap();
    let cutoff = Utc.with_ymd_and_hms(2026, 9, 1, 0, 0, 0).unwrap();
    let keep = BacklogForecastKeep {
        newest: 60,
        mature_per_version: 60,
    };
    // 60 young rows, then 122 older ones split over versions 24 and 25
    // (61 each), one row of version 8 and one of version 25 exactly at the
    // cutoff. The cutoff row is past the newest-60 protection and never a
    // candidate (candidates are strictly older than the cutoff), but it
    // counts toward version 25's mature rank.
    for i in 1..=60 {
        insert_versioned_forecast(&store, "ws_a", cutoff + TimeDelta::hours(i), 25);
    }
    insert_versioned_forecast(&store, "ws_a", cutoff, 25);
    for i in 1..=61 {
        insert_versioned_forecast(&store, "ws_a", cutoff - TimeDelta::hours(2 * i), 25);
        insert_versioned_forecast(&store, "ws_a", cutoff - TimeDelta::hours(2 * i + 1), 24);
    }
    insert_versioned_forecast(&store, "ws_a", cutoff - TimeDelta::days(200), 8);
    insert_versioned_forecast(&store, "ws_b", cutoff - TimeDelta::days(200), 25);
    let mature_per_version = |version: u32| {
        count(
            &store,
            &format!(
                "SELECT COUNT(*) FROM backlog_forecasts WHERE workspace_id = 'ws_a' \
                 AND model_version = {version} AND forecast_at <= '{}'",
                cutoff.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
            ),
        )
    };

    // Version-25 mature rows: the cutoff row, then 61 older ones. Keeping 60
    // leaves the two oldest to plan. Version 24 has 61 and no cutoff row, so
    // its oldest is planned. Version 8 has no cohort and is planned whole.
    let mature_v25 = || {
        store
            .read()
            .unwrap()
            .backlog_forecast()
            .list_mature(
                "ws_a",
                cutoff,
                orbit_store::contract::MATURE_MIN_MODEL_VERSION,
                60,
            )
            .unwrap()
            .into_iter()
            .filter(|row| row.model_version == 25)
            .map(|row| row.forecast_at)
            .collect::<Vec<_>>()
    };
    assert!(
        mature_v25().contains(&cutoff),
        "the cutoff row is in version 25's mature cohort"
    );

    let plan = store
        .read()
        .unwrap()
        .retention()
        .backlog_forecast_candidates(workspace_only("ws_a"), cutoff, keep)
        .unwrap();
    let micros = |at: DateTime<Utc>| at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let mut planned = plan.keys.clone();
    planned.sort();
    let mut expected = vec![
        ("ws_a".to_string(), micros(cutoff - TimeDelta::days(200))),
        ("ws_a".to_string(), micros(cutoff - TimeDelta::hours(123))),
        ("ws_a".to_string(), micros(cutoff - TimeDelta::hours(122))),
        ("ws_a".to_string(), micros(cutoff - TimeDelta::hours(120))),
    ];
    expected.sort();
    assert_eq!(
        planned, expected,
        "the cutoff row takes a version-25 slot, so two version-25 rows are planned"
    );
    // Every fixture row is the same size: the 64-byte pad inside inputs_json
    // with its JSON (74), then result_json (9) and tasks_json (2).
    const ROW_BYTES: u64 = 74 + 9 + 2;
    assert_eq!(plan.bytes, 4 * ROW_BYTES, "bytes cover the planned rows");

    let removed = delete_in_batches(&store, &plan.keys, 2);
    assert_eq!(removed, 4, "apply removes what the dry run planned");
    assert!(
        mature_v25().contains(&cutoff),
        "the cutoff row survives in its cohort"
    );
    assert_eq!(mature_per_version(25), 60);
    assert_eq!(mature_per_version(24), 60);
    assert_eq!(mature_per_version(8), 0);
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM backlog_forecasts WHERE workspace_id = 'ws_b'"
        ),
        1
    );
    assert_eq!(
        store
            .read()
            .unwrap()
            .retention()
            .backlog_forecast_candidates(workspace_only("ws_a"), cutoff, keep)
            .unwrap(),
        BacklogForecastCandidates::default()
    );
}

/// The forecast delete runs under the shared writer, so it must do no
/// ranking or sorting there: it executes one primary-key statement per row,
/// whose plan is a single-row search with no temporary B-tree, and removes
/// exactly the rows the read-side dry run named, bytes included.
#[test]
fn backlog_forecast_delete_ranks_nothing_under_the_writer() {
    const TEST: &str = "backlog_forecast_delete_ranks_nothing_under_the_writer";
    let Some(root) = store_retention_isolated(TEST, Duration::from_secs(60)) else {
        return;
    };
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    use std::sync::Mutex;

    let store = Store::open(&root.join("orbit.db")).unwrap();
    let cutoff = Utc.with_ymd_and_hms(2026, 9, 1, 0, 0, 0).unwrap();
    let keep = BacklogForecastKeep {
        newest: 5,
        mature_per_version: 5,
    };
    for i in 0..40 {
        insert_backlog_forecast(&store, "ws_a", cutoff - TimeDelta::hours(i));
    }
    insert_backlog_forecast(&store, "ws_other", cutoff - TimeDelta::days(300));
    let plan = store
        .read()
        .unwrap()
        .retention()
        .backlog_forecast_candidates(workspace_only("ws_a"), cutoff, keep)
        .unwrap();
    // The newest 5 stay; version 8 has no mature cohort, so the other 35
    // are candidates.
    assert_eq!(plan.keys.len(), 35);

    let statements = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = statements.clone();
    store
        .connection()
        .lock()
        .unwrap()
        .trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(move |event: TraceEvent<'_>| {
                if let TraceEvent::Stmt(statement, _) = event {
                    seen.lock().unwrap().push(statement.sql().to_string());
                }
            }),
        )
        .unwrap();
    let removed = delete_in_batches(&store, &plan.keys, 10);
    store
        .connection()
        .lock()
        .unwrap()
        .trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
        .unwrap();
    assert_eq!(removed, 35, "apply removes what the dry run planned");
    let statements = statements.lock().unwrap().clone();
    let deletes: Vec<&String> = statements
        .iter()
        .filter(|sql| sql.contains("backlog_forecasts"))
        .collect();
    assert!(!deletes.is_empty(), "the delete was observed");
    for sql in deletes {
        let upper = sql.to_ascii_uppercase();
        assert!(
            !upper.contains("ROW_NUMBER") && !upper.contains("OVER (") && !upper.contains("SELECT"),
            "no ranking or subquery runs under the writer: {sql}"
        );
        let plan = {
            let db = store.connection();
            let db = db.lock().unwrap();
            let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            stmt.query_map(rusqlite::params!["ws_a", "x"], |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
        };
        assert!(
            plan.iter().all(|line| !line.contains("TEMP B-TREE")
                && !line.contains("SCAN")
                && !line.contains("CO-ROUTINE")),
            "the delete is a primary-key search with no temporary sort: {plan:?}"
        );
    }
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM backlog_forecasts WHERE workspace_id = 'ws_a'"
        ),
        5,
        "both newest protections stay"
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM backlog_forecasts WHERE workspace_id = 'ws_other'"
        ),
        1,
        "another workspace is out of scope"
    );
}

#[test]
fn standing_plugin_refusal_keeps_its_audit_row_until_ended() {
    const TEST: &str = "standing_plugin_refusal_keeps_its_audit_row_until_ended";
    let Some(root) = store_retention_isolated(TEST, Duration::from_secs(60)) else {
        return;
    };
    use orbit_store::contract::PluginLoadRefusalReason;

    let store = Store::open(&root.join("orbit.db")).unwrap();
    let cutoff = Utc.with_ymd_and_hms(2026, 9, 1, 0, 0, 0).unwrap();
    let old = cutoff - TimeDelta::days(10);
    let ended_at = cutoff - TimeDelta::days(1);

    let refusal = |plugin: &str| PluginLoadRefusalReason {
        plugin_name: plugin.to_string(),
        check_name: "verify_grants".to_string(),
        message: format!("plugin {plugin} refused"),
        claim_json: format!("{{\"plugin\":\"{plugin}\",\"claimed_grants\":[\"fs\"]}}"),
    };
    let insert_step = |store: &Store, execution_id: &str, outcome: &str| {
        store
            .connection()
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO audit_steps (execution_id, step, recorded_at, kind, code_path, outcome) \
                 VALUES (?1, 1, ?2, 'effect', 'test', ?3)",
                rusqlite::params![execution_id, old.to_rfc3339(), outcome],
            )
            .unwrap();
    };

    insert_command_audit(&store, "ordinary-old", old);
    insert_command_audit(&store, "refusal-batch", old);
    insert_command_audit(&store, "refusal-direct", old);
    insert_step(&store, "ordinary-old", "committed");
    insert_step(&store, "refusal-batch", "committed");
    insert_step(&store, "refusal-direct", "committed");
    store
        .write(|tx| {
            tx.plugin_load_refusal()
                .begin(&refusal("plugin-a"), "refusal-batch", old)?;
            tx.plugin_load_refusal()
                .begin(&refusal("plugin-b"), "refusal-direct", old)
        })
        .unwrap();

    // While both refusals stand, only the ordinary old row is selectable and removed.
    let announced = store
        .read()
        .unwrap()
        .retention()
        .audit_selection(AuditRetentionTable::Command, workspace_only("ws_a"), cutoff)
        .unwrap()
        .rows;
    assert_eq!(announced, 1, "standing refusals hold their audit rows");
    let (removed, _) = drain(|| {
        store
            .write(|tx| {
                tx.retention().delete_audit_batch(
                    AuditRetentionTable::Command,
                    workspace_only("ws_a"),
                    cutoff,
                    10,
                )
            })
            .unwrap()
    });
    assert_eq!(removed as u64, announced, "announced count equals removed");
    assert_eq!(
        store
            .read()
            .unwrap()
            .retention()
            .audit_selection(AuditRetentionTable::Command, workspace_only("ws_a"), cutoff)
            .unwrap()
            .rows,
        0
    );
    let direct_removed = store.write(|tx| tx.audit_event().prune(&cutoff)).unwrap();
    assert_eq!(
        direct_removed, 0,
        "direct prune keeps both standing refusals"
    );
    assert_eq!(count(&store, "SELECT COUNT(*) FROM audit_events"), 2);
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM audit_steps"),
        2,
        "step clean-up agrees with the prune keep-rule"
    );
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM plugin_load_refusals"),
        2
    );

    // Ending plugin-a releases its audit row for retention batches while plugin-b stays.
    assert_eq!(
        store
            .write(|tx| tx.plugin_load_refusal().end("plugin-a", ended_at))
            .unwrap(),
        1
    );
    let announced = store
        .read()
        .unwrap()
        .retention()
        .audit_selection(AuditRetentionTable::Command, workspace_only("ws_a"), cutoff)
        .unwrap()
        .rows;
    assert_eq!(announced, 1, "ended refusal's audit row becomes prunable");
    let (removed, _) = drain(|| {
        store
            .write(|tx| {
                tx.retention().delete_audit_batch(
                    AuditRetentionTable::Command,
                    workspace_only("ws_a"),
                    cutoff,
                    10,
                )
            })
            .unwrap()
    });
    assert_eq!(removed as u64, announced, "announced count equals removed");
    store
        .write(|tx| tx.retention().delete_ended_refusals_before(cutoff))
        .unwrap();
    assert_eq!(count(&store, "SELECT COUNT(*) FROM audit_events"), 1);
    assert_eq!(count(&store, "SELECT COUNT(*) FROM audit_steps"), 1);
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM plugin_load_refusals"),
        1
    );

    // Ending plugin-b releases its row for direct prune as well.
    assert_eq!(
        store
            .write(|tx| tx.plugin_load_refusal().end("plugin-b", ended_at))
            .unwrap(),
        1
    );
    let announced = store
        .read()
        .unwrap()
        .retention()
        .audit_selection(AuditRetentionTable::Command, workspace_only("ws_a"), cutoff)
        .unwrap()
        .rows;
    assert_eq!(announced, 1);
    let direct_removed = store.write(|tx| tx.audit_event().prune(&cutoff)).unwrap();
    assert_eq!(direct_removed as u64, announced);
    assert_eq!(count(&store, "SELECT COUNT(*) FROM audit_events"), 0);
    assert_eq!(count(&store, "SELECT COUNT(*) FROM audit_steps"), 0);
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM plugin_load_refusals"),
        0
    );

    // A store without `plugin_load_refusals` keeps prepared-step retention working.
    let legacy = Store::open(&root.join("without-refusals.db")).unwrap();
    legacy
        .connection()
        .lock()
        .unwrap()
        .execute("DROP TABLE plugin_load_refusals", [])
        .unwrap();
    insert_command_audit(&legacy, "legacy-old", old);
    insert_command_audit(&legacy, "legacy-held", old);
    insert_step(&legacy, "legacy-held", "prepared");

    let announced = legacy
        .read()
        .unwrap()
        .retention()
        .audit_selection(AuditRetentionTable::Command, workspace_only("ws_a"), cutoff)
        .unwrap()
        .rows;
    assert_eq!(announced, 1);
    let (removed, _) = drain(|| {
        legacy
            .write(|tx| {
                tx.retention().delete_audit_batch(
                    AuditRetentionTable::Command,
                    workspace_only("ws_a"),
                    cutoff,
                    10,
                )
            })
            .unwrap()
    });
    assert_eq!(removed as u64, announced);
    legacy
        .write(|tx| tx.retention().delete_ended_refusals_before(cutoff))
        .unwrap();

    insert_command_audit(&legacy, "legacy-direct", old);
    let announced = legacy
        .read()
        .unwrap()
        .retention()
        .audit_selection(AuditRetentionTable::Command, workspace_only("ws_a"), cutoff)
        .unwrap()
        .rows;
    assert_eq!(announced, 1);
    let direct_removed = legacy.write(|tx| tx.audit_event().prune(&cutoff)).unwrap();
    assert_eq!(direct_removed as u64, announced);
    assert_eq!(
        count(&legacy, "SELECT COUNT(*) FROM audit_events"),
        1,
        "prepared-step row stays when plugin_load_refusals is absent"
    );
}
