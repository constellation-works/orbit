//  Worker store readiness through public composition, separate from identity
//  allocation and coordinated admission, and how a read-only store classifies
//  the writes it refuses. Mutable fixtures run in isolated children with
//  cleared Orbit authority and a disposable home.

fn store_readiness_isolated(test: &str) -> bool {
    const MARKER: &str = "ORBIT_TEST_STORE_READINESS_CHILD";
    if std::env::var(MARKER).as_deref() == Ok(test) {
        return true;
    }
    let home = TempDir::new().unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(MARKER, test)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path());
    let output =
        process::run_bounded_capped(&mut command, test_env::CHILD_TEST_DEADLINE, 256 * 1024)
            .expect("run isolated readiness fixture");
    test_env::assert_child_test_passed(test, output.status, output.stdout, output.stderr);
    false
}

fn supported_database(root: &Path) -> std::path::PathBuf {
    let database = root.join("store.sqlite");
    drop(Store::open(&database).expect("create supported-schema store"));
    assert_eq!(
        read_schema_ledger_status(&database)
            .unwrap()
            .current_version,
        SUPPORTED_SCHEMA_VERSION
    );
    database
}

#[test]
fn writable_supported_store_is_ready_without_changing_state() {
    if !store_readiness_isolated("writable_supported_store_is_ready_without_changing_state") {
        return;
    }
    let root = TempDir::new().unwrap();
    let database = supported_database(root.path());
    let before = std::fs::read(&database).unwrap();

    orbit_store::Store::ensure_sqlite_store_ready(&database).expect("writable store is ready");

    assert_eq!(std::fs::read(&database).unwrap(), before);
    let conn = Connection::open(&database).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK;")
        .expect("readiness releases its write lock");
}

#[test]
fn observationally_read_only_supported_store_is_not_ready() {
    if !store_readiness_isolated("observationally_read_only_supported_store_is_not_ready") {
        return;
    }
    let root = TempDir::new().unwrap();
    let database = supported_database(root.path());
    let original = std::fs::metadata(&database).unwrap().permissions();
    let mut read_only = original.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&database, read_only).unwrap();
    let before = std::fs::read(&database).unwrap();

    let store = Store::open(&database).expect("supported schema remains readable");
    assert!(store.is_read_only(), "fixture must open observationally");
    assert!(store.forward_compatible_open().is_none());
    drop(store);
    let readiness = orbit_store::Store::ensure_sqlite_store_ready(&database);

    // Restore before asserting so the disposable fixture can be cleaned on
    // platforms that refuse to remove read-only files.
    std::fs::set_permissions(&database, original).unwrap();
    let error = readiness.expect_err("workers must refuse an observational store pre-claim");
    assert!(error.is_readonly_or_access_failure(), "{error}");
    assert_eq!(error.storage_layer(), Some(StorageLayer::Store));
    assert_eq!(std::fs::read(&database).unwrap(), before);
}

/// `orbit doctor` reads through one read-only handle, and its size scan holds a
/// read view for many seconds on a large store. Another read on that handle,
/// such as the task commit boundary's journal check, must not wait for it: the
/// waiter holds the commit locks every task writer needs.
#[test]
fn read_only_store_serves_a_read_while_another_read_is_open() {
    if !store_readiness_isolated("read_only_store_serves_a_read_while_another_read_is_open") {
        return;
    }
    let root = TempDir::new().unwrap();
    let database = supported_database(root.path());
    let store = Store::open_read_only(&database).expect("supported schema remains readable");
    let held = store.read().expect("open the first read view");

    let other = store.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || sender.send(other.schema_version()));
    let second = receiver.recv_timeout(std::time::Duration::from_secs(10));
    // Release the held view before asserting, so a blocked reader can finish.
    drop(held);
    reader.join().unwrap().unwrap();

    let version = second.expect("a second read finishes while the first is still open");
    assert_eq!(version.unwrap(), SUPPORTED_SCHEMA_VERSION);
}

/// A refresh swaps in a writable open, which migrates. An observational handle
/// must refuse it and stay read-only.
#[test]
fn read_only_store_refuses_to_refresh_into_a_writable_one() {
    if !store_readiness_isolated("read_only_store_refuses_to_refresh_into_a_writable_one") {
        return;
    }
    let root = TempDir::new().unwrap();
    let database = supported_database(root.path());
    let store = Store::open_read_only(&database).expect("supported schema remains readable");

    store
        .refresh_file_connections(&database)
        .expect_err("an observational handle never becomes writable");

    assert!(store.is_read_only());
}

/// With no wal-index to read, the handle's first connection does not see later
/// commits. A second reader opened once a writer publishes one would, so the
/// handle's answers would go forward and back again.
#[cfg(unix)]
#[test]
fn static_read_only_store_does_not_mix_older_and_newer_reads() {
    use std::os::unix::fs::PermissionsExt;

    if !store_readiness_isolated("static_read_only_store_does_not_mix_older_and_newer_reads") {
        return;
    }
    let root = TempDir::new().unwrap();
    let directory = root.path().join("state");
    std::fs::create_dir(&directory).unwrap();
    let database = supported_database(&directory);
    Connection::open(&database)
        .unwrap()
        .execute_batch("CREATE TABLE probe(x)")
        .unwrap();
    let writable = std::fs::metadata(&directory).unwrap().permissions();
    let read_only = std::fs::Permissions::from_mode(0o555);
    let count = |store: &Store| {
        store
            .with_read_connection(|conn| {
                Ok(conn
                    .query_row("SELECT count(*) FROM probe", [], |row| row.get::<_, i64>(0))
                    .unwrap())
            })
            .unwrap()
    };

    std::fs::set_permissions(&directory, read_only.clone()).unwrap();
    let store = Store::open_read_only(&database).expect("static storage remains readable");
    let first = count(&store);

    std::fs::set_permissions(&directory, writable.clone()).unwrap();
    let writer = Connection::open(&database).unwrap();
    writer.execute("INSERT INTO probe VALUES (1)", []).unwrap();
    std::fs::set_permissions(&directory, read_only).unwrap();

    let held = store.read().expect("hold one read view");
    let other = store.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || sender.send(count(&other)));
    // A second connection would answer while the view is held.
    let early = receiver.recv_timeout(std::time::Duration::from_secs(1));
    drop(held);
    let second = early.unwrap_or_else(|_| receiver.recv().expect("second read"));
    reader.join().unwrap().unwrap();
    let third = count(&store);

    std::fs::set_permissions(&directory, writable).unwrap();
    assert_eq!([first, second, third], [0, 0, 0]);
}

/// A read-only directory refuses the WAL sidecars, so SQLite reports the
/// denial natively; the translator, not the message text, must classify it so
/// the store degrades to observational reads instead of failing the open.
#[cfg(unix)]
#[test]
fn store_in_read_only_directory_degrades_to_observational_reads() {
    use std::os::unix::fs::PermissionsExt;

    if !store_readiness_isolated("store_in_read_only_directory_degrades_to_observational_reads") {
        return;
    }
    let root = TempDir::new().unwrap();
    let directory = root.path().join("state");
    std::fs::create_dir(&directory).unwrap();
    let database = supported_database(&directory);
    // Leave a cleanly closed file set with no sidecars, so any write needs a
    // new file in the directory.
    Connection::open(&database)
        .unwrap()
        .pragma_update(None, "journal_mode", "DELETE")
        .unwrap();
    let before = std::fs::read(&database).unwrap();
    let original = std::fs::metadata(&directory).unwrap().permissions();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(directory.join("probe"), b"").is_ok() {
        // Privileged users bypass directory modes; the fixture cannot deny.
        std::fs::set_permissions(&directory, original).unwrap();
        return;
    }

    let opened = Store::open(&database);
    let readiness = orbit_store::Store::ensure_sqlite_store_ready(&database);

    std::fs::set_permissions(&directory, original).unwrap();
    let store = opened.expect("a denied directory degrades instead of failing the open");
    assert!(store.is_read_only(), "the store must open observationally");
    drop(store);
    let error = readiness.expect_err("workers must refuse an observational store pre-claim");
    assert!(error.is_readonly_or_access_failure(), "{error}");
    assert_eq!(error.storage_layer(), Some(StorageLayer::Store));
    assert_eq!(std::fs::read(&database).unwrap(), before);
}

/// SQLite's own read-only refusal of a store write keeps its class through
/// the driver, so fail-open callers can tell it from any other store failure.
/// The deferred transaction opens; the statement is what SQLite refuses.
#[test]
fn write_to_read_only_store_is_classified_access_denied() {
    if !store_readiness_isolated("write_to_read_only_store_is_classified_access_denied") {
        return;
    }
    let root = TempDir::new().unwrap();
    let database = supported_database(root.path());
    let before = std::fs::read(&database).unwrap();

    let store = Store::open_read_only(&database).expect("supported schema remains readable");
    assert!(store.is_read_only(), "fixture must open observationally");
    let written = store.write(|tx| tx.tool().set_enabled("fixture", false));

    let error = written.expect_err("a read-only store refuses the write");
    assert!(
        matches!(error, OrbitError::StorageAccessDenied { .. }),
        "{error:?}"
    );
    assert!(error.is_readonly_or_access_failure(), "{error}");
    assert_eq!(error.storage_layer(), Some(StorageLayer::Store));
    assert_eq!(std::fs::read(&database).unwrap(), before);
}

#[test]
fn forward_compatible_read_only_store_keeps_migration_refusal() {
    if !store_readiness_isolated("forward_compatible_read_only_store_keeps_migration_refusal") {
        return;
    }
    let root = TempDir::new().unwrap();
    let database = supported_database(root.path());
    let newer = SUPPORTED_SCHEMA_VERSION + 1;
    let record = CompatibilityRecord::for_registry(
        newer,
        [(
            newer,
            "newer_read_only_fixture",
            MigrationCompatibility::ReadCompatible,
        )],
    );
    let conn = Connection::open(&database).unwrap();
    conn.execute(
        "INSERT INTO schema_meta(key, value, updated_at) VALUES (?1, ?2, 'fixture')",
        rusqlite::params![format!("migration.v{newer:04}"), "newer_read_only_fixture"],
    )
    .unwrap();
    conn.execute(
        "UPDATE schema_meta SET value = ?1 WHERE key = 'migration.compat'",
        [serde_json::to_string(&record).unwrap()],
    )
    .unwrap();
    drop(conn);
    let before = std::fs::read(&database).unwrap();
    let store = Store::open(&database).expect("newer schema remains readable");
    let forward = store.forward_compatible_open().expect("newer schema");
    assert_eq!(forward.state_version, newer);
    assert!(!forward.writable);
    drop(store);

    let error = orbit_store::Store::ensure_sqlite_store_ready(&database)
        .expect_err("workers must refuse a newer read-only schema");

    assert!(matches!(error, OrbitError::Migration(_)), "{error}");
    assert_eq!(std::fs::read(&database).unwrap(), before);
}

fn sidecars(database: &Path) -> Vec<std::path::PathBuf> {
    ["-wal", "-shm"]
        .into_iter()
        .map(|suffix| {
            let mut name = database.as_os_str().to_owned();
            name.push(suffix);
            std::path::PathBuf::from(name)
        })
        .collect()
}

/// `orbit migrate --dry-run` observes the ledger of a checkpointed WAL
/// database without creating `-wal`/`-shm` and without migrating it.
#[test]
fn ledger_inspection_of_a_checkpointed_wal_store_creates_no_sidecars() {
    if !store_readiness_isolated(
        "ledger_inspection_of_a_checkpointed_wal_store_creates_no_sidecars",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let database = supported_database(root.path());
    let conn = Connection::open(&database).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal", "fixture must be a WAL database");
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    drop(conn);
    for sidecar in sidecars(&database) {
        let _ = std::fs::remove_file(sidecar);
    }
    let before = std::fs::read(&database).unwrap();

    let status = read_schema_ledger_status(&database).expect("inspect checkpointed store");

    assert_eq!(status.current_version, SUPPORTED_SCHEMA_VERSION);
    assert!(status.pending.is_empty());
    assert_eq!(
        std::fs::read(&database).unwrap(),
        before,
        "nothing migrated"
    );
    for sidecar in sidecars(&database) {
        assert!(!sidecar.exists(), "{} was created", sidecar.display());
    }
}

/// While a writer holds the database open its wal-index is live, and the
/// inspection reads through it without disturbing either sidecar.
#[test]
fn ledger_inspection_of_an_already_open_wal_store_reads_the_live_ledger() {
    if !store_readiness_isolated(
        "ledger_inspection_of_an_already_open_wal_store_reads_the_live_ledger",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let database = supported_database(root.path());
    let store = Store::open(&database).expect("open store");

    let status = read_schema_ledger_status(&database).expect("inspect open store");

    assert_eq!(status.current_version, SUPPORTED_SCHEMA_VERSION);
    assert!(status.pending.is_empty());
    for sidecar in sidecars(&database) {
        assert!(sidecar.exists(), "{} is the writer's", sidecar.display());
    }
    store
        .write(|tx| tx.tool().set_enabled("fixture", false))
        .unwrap();
    drop(store);
}

/// An unavailable observation keeps the shared opener's typed error instead
/// of falling back to a raw open that would create the missing wal-index.
#[test]
fn ledger_inspection_of_a_wal_store_with_orphaned_shm_is_refused() {
    if !store_readiness_isolated("ledger_inspection_of_a_wal_store_with_orphaned_shm_is_refused") {
        return;
    }
    let root = TempDir::new().unwrap();
    let database = supported_database(root.path());
    let [wal, shm] = <[_; 2]>::try_from(sidecars(&database)).unwrap();
    let _ = std::fs::remove_file(&wal);
    std::fs::write(&shm, b"orphan").unwrap();

    let error = read_schema_ledger_status(&database).expect_err("unusable wal-index");

    assert!(error.to_string().contains("-shm"), "{error}");
    assert!(!wal.exists(), "no -wal is created");
}

/// A read-only store cannot import a legacy Friction corpus, so preparing the
/// partition reports it as pending rather than as complete; a writable open
/// imports it and reports it covered.
#[test]
fn read_only_store_reports_pending_legacy_friction_import() {
    if !store_readiness_isolated("read_only_store_reports_pending_legacy_friction_import") {
        return;
    }
    let root = TempDir::new().unwrap();
    let database = supported_database(root.path());
    let empty = root.path().join("empty_frictions");
    let legacy = root.path().join("frictions");
    std::fs::create_dir_all(legacy.join("2026-09")).unwrap();
    std::fs::write(
        legacy.join("2026-09").join("F001.md"),
        "---\nid: F2026-09-001\nmodel: codex\ncreated_at: 2026-09-01T00:00:00Z\n\
         status: open\ntags: []\n---\n\nLegacy report\n",
    )
    .unwrap();

    let observed = Store::open_read_only(&database).expect("supported schema remains readable");
    assert!(observed.is_read_only(), "fixture must open observationally");
    assert!(
        !orbit_store::migrate::friction::prepare_workspace_frictions(
            &observed,
            "ws_legacy",
            &legacy
        )
        .unwrap(),
        "an unimported legacy report leaves the partition pending"
    );
    assert!(
        orbit_store::migrate::friction::prepare_workspace_frictions(&observed, "ws_empty", &empty)
            .unwrap(),
        "a partition with no legacy corpus is complete"
    );
    drop(observed);

    let store = Store::open(&database).unwrap();
    assert!(
        orbit_store::migrate::friction::prepare_workspace_frictions(&store, "ws_legacy", &legacy)
            .unwrap()
    );
    drop(store);
    let observed = Store::open_read_only(&database).unwrap();
    assert!(
        orbit_store::migrate::friction::prepare_workspace_frictions(
            &observed,
            "ws_legacy",
            &legacy
        )
        .unwrap(),
        "a completed import marker covers the partition"
    );
}
