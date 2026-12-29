//! Private SQLite opens refuse redirected paths, and a read-only observation
//! sees commits another process makes after it opened.

/// Read-only observation fixtures, all built around one shape: a database
/// another process may commit to while this process only observes it.
#[cfg(unix)]
mod read_only_observation {
    use orbit_common::StorageLayer;
    use orbit_common::storage::sqlite::{ObservationCurrency, open_private, sqlite_error};
    use rusqlite::Connection;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    const SQLITE_FILE_SUFFIXES: [&str; 3] = ["", "-wal", "-shm"];

    /// How long a fixture waits for its writer process to reach the next step.
    const WRITER_TIMEOUT: Duration = Duration::from_secs(30);

    /// Database the child writer opens, and the directory both halves use to
    /// hand steps back and forth.
    const WRITER_DATABASE_ENV: &str = "ORBIT_TEST_OBSERVATION_DATABASE";

    const WRITER_CONTROL_ENV: &str = "ORBIT_TEST_OBSERVATION_CONTROL";

    /// A writer holding the database open in another process.
    ///
    /// It has to be another process: SQLite shares one wal-index mapping per
    /// file within a process, so an in-process writer would let an observing
    /// connection ride on the writer's writable mapping — exactly what a
    /// separate read-only mount cannot do.
    ///
    /// The child opens the database read-write and then waits, so the fixture
    /// can make the files read-only for this process while the child keeps
    /// committing through the descriptors it already holds. That is the shape
    /// of the reported failure: a reader behind a read-only view of a database
    /// a writer still reaches from writable storage.
    struct ExternalWriter {
        child: Child,
        control: PathBuf,
        commits: usize,
    }

    impl ExternalWriter {
        /// Re-runs this test binary as the writer. The filter below names
        /// [`external_writer_process`] by its module path; renaming that test
        /// without updating it fails the entry-point guard before spawning.
        /// The ready sentinel then proves the writer actually started.
        fn start(database: &Path, control: PathBuf) -> Self {
            orbit_common::test_env::assert_child_test_exists(
                "sqlite::read_only_observation::external_writer_process",
            );
            fs::create_dir_all(&control).expect("create writer control directory");
            let child = Command::new(std::env::current_exe().expect("test binary path"))
                .args([
                    "--exact",
                    "sqlite::read_only_observation::external_writer_process",
                    "--ignored",
                ])
                .env(WRITER_DATABASE_ENV, database)
                .env(WRITER_CONTROL_ENV, &control)
                .stdout(Stdio::null())
                .spawn()
                .expect("spawn the writer process");

            let writer = Self {
                child,
                control,
                commits: 0,
            };
            wait_for(&writer.control.join("ready"), "ready");
            writer
        }

        /// Commit one row and wait for the writer to confirm it.
        fn commit(&mut self, value: &str) {
            self.commits += 1;
            let request = self.control.join(format!("commit-{}", self.commits));
            let confirmation = self.control.join(format!("committed-{}", self.commits));
            publish_bytes(&request, value.as_bytes());
            wait_for(&confirmation, "commit");
            let outcome = fs::read_to_string(&confirmation).expect("read commit outcome");
            assert_eq!(outcome, "ok", "the writer process failed to commit");
        }
    }

    impl Drop for ExternalWriter {
        fn drop(&mut self) {
            let _ = fs::write(self.control.join("stop"), b"");
            let _ = self.child.wait();
        }
    }

    fn sqlite_file(path: &Path, suffix: &str) -> PathBuf {
        PathBuf::from(format!("{}{suffix}", path.display()))
    }

    /// Make an existing file set read-only for this process, leaving the files
    /// where they are so a writer that already opened them keeps its access.
    fn publish_in_place_read_only(path: &Path) {
        for suffix in SQLITE_FILE_SUFFIXES {
            let file = sqlite_file(path, suffix);
            if file.exists() {
                fs::set_permissions(&file, fs::Permissions::from_mode(0o400))
                    .unwrap_or_else(|error| panic!("make {} read-only: {error}", file.display()));
            }
        }
    }

    fn published_bytes(path: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        SQLITE_FILE_SUFFIXES
            .iter()
            .map(|suffix| sqlite_file(path, suffix))
            .filter(|file| file.exists())
            .map(|file| {
                let bytes = fs::read(&file)
                    .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
                (file, bytes)
            })
            .collect()
    }

    /// Write a WAL database holding one checkpointed row, so the main file is
    /// complete and the `-wal` carries no frames. The writer closes, which
    /// removes both sidecars.
    fn write_checkpointed_database(path: &Path) {
        let writer = Connection::open(path).expect("open fixture writer");
        writer
            .pragma_update(None, "journal_mode", "WAL")
            .expect("enable WAL");
        writer
            .pragma_update(None, "wal_autocheckpoint", 0)
            .expect("keep later frames in the WAL");
        writer
            .execute_batch(
                "CREATE TABLE observed(value TEXT);
                 INSERT INTO observed VALUES ('checkpointed');
                 PRAGMA wal_checkpoint(TRUNCATE);",
            )
            .expect("commit and checkpoint the fixture row");
    }

    fn rows(connection: &Connection) -> Vec<String> {
        let mut statement = connection
            .prepare("SELECT value FROM observed ORDER BY rowid")
            .expect("prepare observation query");
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .expect("run observation query")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect observed rows")
    }

    fn wait_for(marker: &Path, step: &str) {
        let deadline = Instant::now() + WRITER_TIMEOUT;
        while Instant::now() < deadline {
            if marker.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the writer process never reached '{step}'");
    }

    /// Publish `contents` at `path` atomically: the waiter polls for
    /// existence, so writing directly to `path` lets it observe a
    /// half-written file (an empty commit request reads back as `""` and
    /// commits an empty row). Writing to a staging file in the same directory
    /// and renaming makes the handoff appear all at once.
    fn publish_bytes(path: &Path, contents: &[u8]) {
        let staging = PathBuf::from(format!("{}.staging-{}", path.display(), std::process::id()));
        fs::write(&staging, contents).unwrap_or_else(|error| {
            panic!("stage {}: {error}", staging.display());
        });
        fs::rename(&staging, path)
            .unwrap_or_else(|error| panic!("publish {}: {error}", path.display()));
    }

    /// The child half of [`ExternalWriter`]; never part of an ordinary run.
    #[test]
    #[ignore = "spawned by ExternalWriter as a separate writer process"]
    fn external_writer_process() {
        let Ok(database) = std::env::var(WRITER_DATABASE_ENV) else {
            return;
        };
        let control = PathBuf::from(std::env::var(WRITER_CONTROL_ENV).expect("control directory"));

        let connection = Connection::open(&database).expect("open the database for writing");
        connection
            .pragma_update(None, "wal_autocheckpoint", 0)
            .expect("keep committed frames in the WAL");
        // Force the wal-index into existence before the fixture publishes the
        // file set, so the observing side sees a real `-shm`.
        rows(&connection);
        fs::write(control.join("ready"), b"").expect("announce readiness");

        let stop = control.join("stop");
        let deadline = Instant::now() + WRITER_TIMEOUT;
        let mut commits = 0;
        while Instant::now() < deadline && !stop.exists() {
            let request = control.join(format!("commit-{}", commits + 1));
            if !request.exists() {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            commits += 1;
            let value = fs::read_to_string(&request).expect("read the requested value");
            let outcome = match connection.execute("INSERT INTO observed VALUES (?1)", [&value]) {
                Ok(_) => "ok".to_string(),
                Err(error) => format!("failed: {error}"),
            };
            publish_bytes(
                &control.join(format!("committed-{commits}")),
                outcome.as_bytes(),
            );
        }
    }

    /// ORB-12092: a checkpointed database with a published wal-index reads as
    /// current, so a commit another process makes after the open is visible to
    /// the next query. `immutable=1` used to be chosen here — the empty WAL
    /// looked like proof that nothing could hide — and a read-only mount then
    /// reported the pre-open state forever.
    ///
    /// The observing side never writes: it opens files this process cannot
    /// write, and every byte of the file set is compared around each of its
    /// reads.
    #[test]
    fn checkpointed_wal_observes_a_commit_made_after_the_open() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("late-commit.db");
        write_checkpointed_database(&path);

        let mut writer = ExternalWriter::start(&path, dir.path().join("control"));
        assert_eq!(
            fs::metadata(sqlite_file(&path, "-wal"))
                .expect("published WAL")
                .len(),
            0,
            "the fixture WAL must be empty at open"
        );
        // Read-only for this process from here on; the writer keeps committing
        // through the descriptors it opened above.
        publish_in_place_read_only(&path);
        let before_observation = published_bytes(&path);

        let opened = open_private(&path).expect("observe the published database");

        assert!(opened.read_only);
        assert_eq!(
            opened.currency,
            ObservationCurrency::Live,
            "a published wal-index must be read live, not frozen at open"
        );
        assert_eq!(rows(&opened.connection), ["checkpointed"]);
        assert_eq!(
            published_bytes(&path),
            before_observation,
            "opening and reading must not change the database, WAL, or SHM"
        );

        writer.commit("committed-after-the-open");
        let after_commit = published_bytes(&path);

        assert_eq!(
            rows(&opened.connection),
            ["checkpointed", "committed-after-the-open"],
            "the observation must show the commit that landed after it was opened"
        );

        let denied = opened
            .connection
            .execute("INSERT INTO observed VALUES ('denied')", [])
            .expect_err("observation must refuse writes");
        assert_eq!(
            denied.sqlite_error_code(),
            Some(rusqlite::ErrorCode::ReadOnly),
            "{denied}"
        );
        assert!(
            sqlite_error(StorageLayer::Store, &denied, denied.to_string())
                .is_readonly_or_access_failure(),
            "SQLITE_READONLY must classify as read-only through the translator: {denied}"
        );

        drop(opened);
        assert_eq!(
            published_bytes(&path),
            after_commit,
            "only the writer may change the file set"
        );
    }

    /// Valid privately published WAL artifacts with a missing companion must
    /// still refuse before a schema query can create a replacement sidecar.
    #[test]
    fn incomplete_published_wal_sets_refuse_without_creating_sidecars() {
        let original = tempfile::tempdir().expect("valid writer fixture");
        let path = original.path().join("source.db");
        write_checkpointed_database(&path);
        let mut writer = ExternalWriter::start(&path, original.path().join("control"));
        writer.commit("committed-frame");
        let file_set = published_bytes(&path);
        assert!(
            fs::metadata(sqlite_file(&path, "-wal"))
                .expect("valid WAL")
                .len()
                > 32
        );

        for missing in ["-wal", "-shm"] {
            let published = tempfile::tempdir().expect("private publication");
            let copy = published.path().join("published.db");
            for (source, bytes) in &file_set {
                let suffix = SQLITE_FILE_SUFFIXES
                    .iter()
                    .find(|suffix| sqlite_file(&path, suffix) == *source)
                    .expect("known artifact");
                if *suffix != missing {
                    fs::write(sqlite_file(&copy, suffix), bytes).expect("copy valid artifact");
                }
            }
            publish_in_place_read_only(&copy);
            let before = published_bytes(&copy);
            let error = match open_private(&copy) {
                Ok(_) => panic!("an incomplete WAL set cannot claim current observation"),
                Err(error) => error,
            };
            assert!(
                error
                    .to_string()
                    .contains("cannot observe current SQLite state"),
                "{error}"
            );
            assert_eq!(
                published_bytes(&copy),
                before,
                "refusal cannot change published bytes"
            );
            assert!(
                !sqlite_file(&copy, missing).exists(),
                "refusal must not create the missing companion"
            );
        }
    }
}

use orbit_common::storage::sqlite::open_private;
use rusqlite::Connection;

#[cfg(unix)]
const SQLITE_PERMISSION_PARENT_PID: &str = "ORBIT_TEST_SQLITE_PERMISSION_PARENT_PID";

/// Set to `1` in CI, where the temporary filesystem supports POSIX default
/// ACLs, so a filesystem without them fails the ACL assertions instead of
/// skipping them (STD-04 §R8).
#[cfg(target_os = "linux")]
const REQUIRE_POSIX_ACL_ENV: &str = "ORBIT_REQUIRE_POSIX_ACL";

#[test]
fn private_open_rejects_parent_directory_traversal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("nested").join("..").join("escape.db");

    let error = match open_private(&path) {
        Ok(_) => panic!("reject traversal"),
        Err(error) => error,
    };

    assert!(error.to_string().contains("parent-directory traversal"));
    assert!(!dir.path().join("nested").exists());
    assert!(!dir.path().join("escape.db").exists());
}

#[cfg(unix)]
#[test]
fn private_open_rejects_symlink_database() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("target.db");
    Connection::open(&target).expect("create target");
    let link = dir.path().join("link.db");
    std::os::unix::fs::symlink(&target, &link).expect("create symlink");

    let error = match open_private(&link) {
        Ok(_) => panic!("reject symlink database"),
        Err(error) => error,
    };

    assert!(error.to_string().contains("must not be a symlink"));
}

#[cfg(unix)]
#[test]
fn private_open_rejects_symlinked_sidecars_without_touching_their_targets() {
    use std::os::unix::fs::PermissionsExt;

    for suffix in ["-wal", "-shm"] {
        for database_exists in [true, false] {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("linked.db");
            if database_exists {
                Connection::open(&path)
                    .and_then(|connection| connection.execute_batch("CREATE TABLE fixture(v);"))
                    .expect("create writable database");
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
                    .expect("make database permissive");
            }
            let target = dir.path().join("unrelated.txt");
            std::fs::write(&target, b"unrelated bytes").expect("write target");
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644))
                .expect("make target permissive");
            let sidecar = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
            std::os::unix::fs::symlink(&target, &sidecar).expect("link sidecar");

            let error = match open_private(&path) {
                Ok(_) => panic!("a {suffix} symlink must fail the writable open"),
                Err(error) => error,
            };

            assert!(
                error.to_string().contains("must not be a symlink"),
                "{suffix}: {error}"
            );
            assert_eq!(
                std::fs::read(&target).expect("read target"),
                b"unrelated bytes",
                "{suffix} target bytes (database existed: {database_exists})"
            );
            assert_eq!(
                std::fs::metadata(&target)
                    .expect("target metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o644,
                "{suffix} target mode (database existed: {database_exists})"
            );
        }
    }
}

/// Header inspection must not start a schema/WAL read before the file set's
/// observation currency has been selected. All fixtures are valid databases,
/// including SQLite's valid empty-file initial state.
#[test]
fn observing_private_database_headers_creates_no_sidecars() {
    use orbit_common::storage::sqlite::{ObservationCurrency, open_observational};

    for journal in ["empty", "delete", "wal"] {
        let directory = tempfile::tempdir().expect("private fixture");
        let path = directory.path().join("observed.db");
        if journal == "empty" {
            std::fs::write(&path, b"").expect("valid empty SQLite database");
        } else {
            let connection = rusqlite::Connection::open(&path).expect("fixture writer");
            connection
                .pragma_update(None, "journal_mode", journal)
                .expect("journal mode");
            connection
                .execute_batch("CREATE TABLE fixture(value); INSERT INTO fixture VALUES(7);")
                .expect("valid fixture");
            if journal == "wal" {
                connection
                    .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                    .expect("checkpoint fixture");
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400))
                .expect("private read-only fixture");
        }
        let before = std::fs::read(&path).expect("fixture before opening SQLite");
        let opened = open_observational(&path).expect("observe valid private database");
        assert!(opened.read_only);
        assert_eq!(
            opened.currency,
            if journal == "wal" {
                ObservationCurrency::MainFileOnly
            } else {
                ObservationCurrency::Live
            }
        );
        let count: i64 = opened
            .connection
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .expect("read schema");
        assert_eq!(count, if journal == "empty" { 0 } else { 1 });
        opened
            .connection
            .execute_batch("CREATE TABLE forbidden(value);")
            .expect_err("observation never gains write access");
        drop(opened);
        assert_eq!(
            std::fs::read(&path).expect("fixture after SQLite closed"),
            before
        );
        for suffix in ["-wal", "-shm"] {
            assert!(
                !std::path::PathBuf::from(format!("{}{suffix}", path.display())).exists(),
                "{journal}: observation must not create {suffix}"
            );
        }
    }
}

/// The last writer closes after the observation has inspected the sidecars and
/// before its first query. Without a lock on the main file the writer's close
/// checkpoints and unlinks both sidecars, and the query then recreates them.
#[test]
#[cfg(feature = "test-support")]
fn observation_overlapping_the_last_writer_close_creates_no_sidecars() {
    use orbit_common::storage::sqlite::{
        open_observational, with_observation_hook_after_mode_selected,
    };

    let directory = tempfile::tempdir().expect("private fixture");
    let path = directory.path().join("racing.db");
    let writer = Connection::open(&path).expect("fixture writer");
    writer
        .pragma_update(None, "journal_mode", "wal")
        .expect("journal mode");
    writer
        .execute_batch("CREATE TABLE fixture(value); INSERT INTO fixture VALUES(7);")
        .expect("valid fixture");
    let sidecars = ["-wal", "-shm"]
        .map(|suffix| std::path::PathBuf::from(format!("{}{suffix}", path.display())));
    assert!(sidecars.iter().all(|sidecar| sidecar.exists()));

    let writer = std::rc::Rc::new(std::cell::RefCell::new(Some(writer)));
    let closing = std::rc::Rc::clone(&writer);
    let after_close = std::rc::Rc::new(std::cell::RefCell::new(None));
    let recorded = std::rc::Rc::clone(&after_close);
    let hook_sidecars = sidecars.clone();
    let opened = with_observation_hook_after_mode_selected(
        move || {
            // The last writer closes cleanly in the observation's blind spot.
            if let Some(connection) = closing.borrow_mut().take() {
                drop(connection);
            }
            *recorded.borrow_mut() = Some(hook_sidecars.each_ref().map(|sidecar| sidecar.exists()));
        },
        || open_observational(&path),
    );
    let present_after_close = after_close.borrow().expect("the hook must have run");

    match opened {
        Ok(opened) => {
            let value: i64 = opened
                .connection
                .query_row("SELECT value FROM fixture", [], |row| row.get(0))
                .expect("observation reads the committed row");
            assert_eq!(value, 7);
        }
        Err(error) => assert!(
            error.to_string().contains("cannot observe"),
            "an unavailable observation must be actionable: {error}"
        ),
    }
    for (sidecar, was_present) in sidecars.iter().zip(present_after_close) {
        assert!(
            was_present || !sidecar.exists(),
            "the observation must not create {}",
            sidecar.display()
        );
    }
}

/// A cleanly checkpointed WAL-mode database with no sidecars, plus the path.
fn clean_wal_database(directory: &std::path::Path) -> std::path::PathBuf {
    let path = directory.join("inspected.db");
    let writer = Connection::open(&path).expect("fixture writer");
    writer
        .pragma_update(None, "journal_mode", "wal")
        .expect("journal mode");
    writer
        .execute_batch("CREATE TABLE fixture(value); INSERT INTO fixture VALUES(7);")
        .expect("valid fixture");
    drop(writer);
    for suffix in ["-wal", "-shm"] {
        assert!(
            !std::path::PathBuf::from(format!("{}{suffix}", path.display())).exists(),
            "a cleanly closed fixture keeps no {suffix}"
        );
    }
    path
}

fn sidecars(path: &std::path::Path) -> Vec<bool> {
    ["-wal", "-shm"]
        .iter()
        .map(|suffix| std::path::PathBuf::from(format!("{}{suffix}", path.display())).exists())
        .collect()
}

/// A root reached through a symlinked directory (macOS temp directories live
/// under the `/var` link) is observed like any other; the database file itself
/// stays refused when it is a symlink.
#[cfg(unix)]
#[test]
fn observing_through_a_symlinked_directory_reads_the_database() {
    use orbit_common::storage::sqlite::open_observational;

    let dir = tempfile::tempdir().expect("tempdir");
    let real = dir.path().join("real");
    std::fs::create_dir(&real).expect("real directory");
    let path = clean_wal_database(&real);
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("directory symlink");

    let opened = open_observational(&link.join("inspected.db")).expect("observe through link");
    assert_eq!(fixture_value(&opened.connection), 7);
    assert_eq!(sidecars(&path), [false, false]);

    let file_link = dir.path().join("file-link.db");
    std::os::unix::fs::symlink(&path, &file_link).expect("file symlink");
    assert!(open_observational(&file_link).is_err());
}

fn fixture_value(connection: &Connection) -> i64 {
    connection
        .query_row("SELECT max(value) FROM fixture", [], |row| row.get(0))
        .expect("read fixture")
}

/// A directory whose mode keeps write bits set but that the executing
/// identity cannot write is read-only for inspection: the open answers from
/// the clean database and creates no sidecar.
#[cfg(unix)]
#[test]
fn inspecting_a_directory_the_identity_cannot_write_creates_no_sidecars() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().expect("fixture directory");
    let path = clean_wal_database(directory.path());
    // Owner `r-x`, group and other `rwx`: some write bits stay set, and the
    // owner's own class decides access.
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o577))
        .expect("restrict directory");
    let probe = directory.path().join("probe");
    let privileged = std::fs::write(&probe, b"").is_ok();
    let result = orbit_common::storage::sqlite::open_existing_read_only(&path)
        .map(|connection| fixture_value(&connection));
    let after = sidecars(&path);
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o755))
        .expect("restore directory");
    if privileged {
        let _ = std::io::Write::write_all(
            &mut std::io::stderr(),
            b"SKIP: the current identity can write the restricted directory\n",
        );
        assert!(
            std::env::var_os("CI").is_none(),
            "CI must exercise the restricted-directory test"
        );
        return;
    }
    assert_eq!(result.expect("inspection open"), 7);
    assert_eq!(after, [false, false]);
}

/// Committed frames that live only in the `-wal` are never dropped: an open
/// beside a live writer and an open of a crashed writer's file set (no
/// `-shm`) both read them.
#[test]
fn inspecting_a_database_with_committed_wal_frames_reads_them() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let path = clean_wal_database(directory.path());
    let writer = Connection::open(&path).expect("live writer");
    writer
        .pragma_update(None, "wal_autocheckpoint", 0)
        .expect("keep frames in the wal");
    writer
        .execute_batch("INSERT INTO fixture VALUES(8);")
        .expect("committed frame");

    let published = sidecars(&path);
    assert_eq!(published, [true, true]);
    let connection =
        orbit_common::storage::sqlite::open_existing_read_only(&path).expect("inspection open");
    assert_eq!(fixture_value(&connection), 8, "live writer's frame");
    drop(connection);
    assert_eq!(sidecars(&path), published, "the sidecar set is as found");

    let crashed = tempfile::tempdir().expect("crashed copy");
    let copy = crashed.path().join("inspected.db");
    std::fs::copy(&path, &copy).expect("copy database");
    std::fs::copy(
        format!("{}-wal", path.display()),
        format!("{}-wal", copy.display()),
    )
    .expect("copy wal");
    assert_eq!(sidecars(&copy), [true, false]);
    let connection =
        orbit_common::storage::sqlite::open_existing_read_only(&copy).expect("inspection open");
    assert_eq!(fixture_value(&connection), 8, "crashed writer's frame");
    drop(writer);
}

/// Unsupported platforms must refuse an online repair instead of opening and
/// closing an ordinary descriptor beside other SQLite users. Generic lock-file
/// permission repair remains covered independently in the filesystem suite.
#[cfg(unix)]
#[test]
fn sqlite_permission_repair_is_safe_or_explicitly_refused() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().expect("private fixture");
    let path = directory.path().join("permissions.db");
    {
        let writer = Connection::open(&path).expect("fixture writer");
        writer
            .execute_batch("CREATE TABLE fixture(value); INSERT INTO fixture VALUES(7);")
            .expect("valid fixture");
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
        .expect("permissive fixture");
    let before = std::fs::read(&path).expect("closed fixture bytes");
    let result = open_private(&path);
    #[cfg(target_os = "linux")]
    {
        match result {
            Ok(opened) => {
                assert!(!opened.read_only);
                assert_eq!(
                    std::fs::metadata(&path)
                        .expect("hardened file")
                        .permissions()
                        .mode()
                        & 0o7777,
                    0o600
                );
                let value: i64 = opened
                    .connection
                    .query_row("SELECT value FROM fixture", [], |row| row.get(0))
                    .expect("preserved data");
                assert_eq!(value, 7);
            }
            Err(error) => {
                assert!(
                    error
                        .to_string()
                        .contains("safe SQLite permission repair is unavailable"),
                    "only the documented unsupported-kernel refusal is accepted: {error}"
                );
                assert_eq!(
                    std::fs::metadata(&path)
                        .expect("unchanged file")
                        .permissions()
                        .mode()
                        & 0o7777,
                    0o644
                );
                assert_eq!(std::fs::read(&path).expect("unchanged bytes"), before);
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let error = match result {
            Ok(_) => panic!("unsafe online repair must be refused"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("safe SQLite permission repair is unavailable"),
            "{error}"
        );
        assert_eq!(
            std::fs::metadata(&path)
                .expect("unchanged file")
                .permissions()
                .mode()
                & 0o7777,
            0o644
        );
        assert_eq!(std::fs::read(&path).expect("unchanged bytes"), before);
        for suffix in ["-wal", "-shm"] {
            assert!(!std::path::PathBuf::from(format!("{}{suffix}", path.display())).exists());
        }
    }
}

/// A SQLite busy result keeps its lock-busy class through the translators,
/// reports `lock_busy` on the wire, and reads and serializes as the `Store`
/// or `Migration` error it would otherwise have been; quoting SQLite's words
/// is not the class.
#[test]
fn busy_sqlite_error_classifies_as_lock_busy_and_reads_as_its_layer() {
    use orbit_common::storage::sqlite::{sqlite_error, sqlite_store_error};
    use orbit_common::{OrbitError, StorageLayer};

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("busy.db");
    let holder = rusqlite::Connection::open(&path).expect("open holder");
    holder
        .execute_batch("CREATE TABLE t(v TEXT); BEGIN IMMEDIATE;")
        .expect("hold the writer lock");
    let busy = || {
        let waiter = rusqlite::Connection::open(&path).expect("open waiter");
        waiter
            .busy_timeout(std::time::Duration::ZERO)
            .expect("no busy wait");
        waiter
            .execute_batch("BEGIN IMMEDIATE;")
            .expect_err("the writer lock is held")
    };

    let error = busy();
    assert_eq!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy),
        "{error}"
    );
    let text = error.to_string();
    let store = sqlite_store_error(error);
    assert!(store.is_lock_busy(), "{store:?}");
    assert!(!store.is_readonly_or_access_failure(), "{store:?}");
    assert_eq!(store.storage_layer(), Some(StorageLayer::Store));
    let plain = OrbitError::Store(text.clone());
    assert_eq!(store.to_string(), plain.to_string());
    assert_eq!(
        serde_json::to_value(&store).expect("serialize"),
        serde_json::to_value(&plain).expect("serialize"),
        "the classified error must serialize as Store(string)"
    );

    let migration = sqlite_error(StorageLayer::Migration, &busy(), format!("apply: {text}"));
    assert!(migration.is_lock_busy(), "{migration:?}");
    let plain = OrbitError::Migration(format!("apply: {text}"));
    assert_eq!(migration.to_string(), plain.to_string());
    assert_eq!(
        serde_json::to_value(&migration).expect("serialize"),
        serde_json::to_value(&plain).expect("serialize"),
        "the classified error must serialize as Migration(string)"
    );

    assert!(
        !OrbitError::Store(text).is_lock_busy(),
        "a Store error that only quotes SQLite's words is not lock-busy"
    );
}

/// When a read-only open's sidecar-probe query hits an exclusive lock,
/// `open_existing_store_read_only` must fail immediately with lock-busy rather
/// than returning a handle whose pooled readers or first query wait again.
#[test]
fn open_existing_store_read_only_returns_lock_busy_on_exclusive_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("locked.db");
    let blocker = Connection::open(&path).expect("open database");
    blocker
        .execute_batch(
            "PRAGMA locking_mode = EXCLUSIVE; \
             BEGIN EXCLUSIVE; \
             CREATE TABLE t (id INTEGER);",
        )
        .expect("hold exclusive lock");

    let error = orbit_common::storage::sqlite::open_existing_store_read_only(&path, "test store")
        .err()
        .expect("exclusive lock must fail open_existing_store_read_only as lock-busy");
    assert!(
        error.is_lock_busy(),
        "expected lock-busy error, got {error:?}"
    );
}

/// ORB-11032 guard, restored after ORB-13829 retired its unit-test copy: a
/// database created through the public open path is owner-only under a
/// permissive umask, and so are its WAL and SHM sidecars and the parent
/// directories the open created. Set the process-wide umask before the child
/// execs so the shared libtest process keeps its own mask.
#[cfg(unix)]
#[test]
fn new_database_is_owner_only_under_permissive_umask() {
    use std::os::unix::process::CommandExt;

    crate::run_isolated_test_with(
        "sqlite::new_database_is_owner_only_under_permissive_umask_child",
        |command| {
            command.env(SQLITE_PERMISSION_PARENT_PID, std::process::id().to_string());
            // SAFETY: umask is async-signal-safe and runs only in the child
            // between fork and exec. The closure does not allocate or lock.
            unsafe {
                command.pre_exec(|| {
                    libc::umask(0o000);
                    Ok(())
                });
            }
        },
    );
}

/// A directly selected ignored entry must leave the libtest process mask alone.
#[cfg(target_os = "linux")]
#[test]
fn direct_permission_child_selection_preserves_umask() {
    fn current_mask() -> String {
        std::fs::read_to_string("/proc/self/status")
            .expect("process status")
            .lines()
            .find(|line| line.starts_with("Umask:"))
            .expect("process umask")
            .to_owned()
    }

    let before = current_mask();
    new_database_is_owner_only_under_permissive_umask_child();
    assert_eq!(current_mask(), before);
}

#[cfg(unix)]
#[test]
#[ignore = "permission assertions for the isolated permissive-umask child"]
fn new_database_is_owner_only_under_permissive_umask_child() {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    // SAFETY: getppid reads the parent PID without modifying process state.
    let parent_pid = unsafe { libc::getppid() };
    let launcher_pid = std::env::var(SQLITE_PERMISSION_PARENT_PID)
        .ok()
        .and_then(|pid| pid.parse().ok());
    if launcher_pid != Some(parent_pid) {
        // Libtest can select this entry directly with --include-ignored or --ignored.
        return;
    }

    fn mode_of(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o7777
    }

    // This entry only runs its assertions in the isolated child. Restore the
    // observed value immediately, including when the launcher got it wrong.
    // SAFETY: this process runs only this fixture; the mask is restored below.
    let inherited_mask = unsafe { libc::umask(0) };
    // SAFETY: restore the mask returned by the preceding call.
    unsafe { libc::umask(inherited_mask) };
    assert_eq!(inherited_mask, 0, "child must inherit umask 000");

    let root = tempfile::tempdir().expect("tempdir");
    let plain = root.path().join("plain");
    std::fs::create_dir(&plain).expect("plain root");

    // The default-ACL assertions need a filesystem that supports POSIX ACLs.
    // Where it does not, they skip visibly and the plain assertions still run.
    #[cfg(target_os = "linux")]
    {
        if let Err(error) = assert_default_acl_restricts_new_files(root.path(), &plain) {
            skip_default_acl_check(root.path(), &error);
        }
    }
    assert_private_sqlite_permissions(&plain);

    /// Sets (`Some`) or removes (`None`) the POSIX default-ACL xattr on `path`.
    #[cfg(target_os = "linux")]
    fn default_acl_xattr(path: &Path, value: Option<&[u8]>) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;

        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path without NUL");
        let name = c"system.posix_acl_default";
        // SAFETY: the path and attribute name are valid NUL-terminated strings,
        // and a set passes a live buffer of the length it names.
        let status = unsafe {
            match value {
                Some(acl) => libc::setxattr(
                    path.as_ptr(),
                    name.as_ptr(),
                    acl.as_ptr().cast(),
                    acl.len(),
                    0,
                ),
                None => libc::removexattr(path.as_ptr(), name.as_ptr()),
            }
        };
        if status == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    /// Asserts that a default ACL limits new files under `root/restricted` to
    /// 0700 while `plain` keeps 0777. Returns `Err` only when the filesystem
    /// rejects default ACLs with `EOPNOTSUPP`; any other xattr failure panics.
    #[cfg(target_os = "linux")]
    fn assert_default_acl_restricts_new_files(root: &Path, plain: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;

        // Clear any inherited default ACL so `plain` starts unrestricted. A
        // directory with none reports ENODATA.
        if let Err(error) = default_acl_xattr(plain, None) {
            match error.raw_os_error() {
                Some(libc::ENODATA) => {}
                Some(libc::EOPNOTSUPP) => return Err(error),
                _ => panic!("remove inherited ACL: {error}"),
            }
        }

        let restricted = root.join("restricted");
        std::fs::create_dir(&restricted).expect("ACL root");
        // Linux POSIX ACL xattr: version 2, then user, group, and other
        // entries. The default ACL limits a mode-0777 file to 0700.
        let mut acl = 2_u32.to_le_bytes().to_vec();
        for (tag, permissions) in [(1_u16, 7_u16), (4, 0), (32, 0)] {
            acl.extend_from_slice(&tag.to_le_bytes());
            acl.extend_from_slice(&permissions.to_le_bytes());
            acl.extend_from_slice(&u32::MAX.to_le_bytes());
        }
        if let Err(error) = default_acl_xattr(&restricted, Some(&acl)) {
            match error.raw_os_error() {
                Some(libc::EOPNOTSUPP) => return Err(error),
                _ => panic!("set default ACL: {error}"),
            }
        }
        for (directory, expected) in [(plain, 0o777), (restricted.as_path(), 0o700)] {
            let probe = directory.join("acl-probe");
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o777)
                .open(&probe)
                .expect("create ACL probe");
            assert_eq!(
                mode_of(&probe),
                expected,
                "default ACL on {}",
                directory.display()
            );
        }
        assert_private_sqlite_permissions(&restricted);
        Ok(())
    }

    /// Reports the default-ACL assertions as skipped. The `SKIP:` line names the
    /// missing capability and reaches the parent's stderr through the child-test
    /// check. With `ORBIT_REQUIRE_POSIX_ACL=1` the skip fails instead.
    #[cfg(target_os = "linux")]
    fn skip_default_acl_check(root: &Path, error: &std::io::Error) {
        if std::env::var(REQUIRE_POSIX_ACL_ENV).as_deref() == Ok("1") {
            panic!(
                "{REQUIRE_POSIX_ACL_ENV}=1: {} does not support POSIX default ACLs: {error}",
                root.display()
            );
        }
        // Written past the harness capture, as the landlock ruleset skip is.
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "SKIP: default ACL assertions: {} does not support POSIX default ACLs ({error}); set {REQUIRE_POSIX_ACL_ENV}=1 to fail instead of skipping",
            root.display()
        );
    }

    fn assert_private_sqlite_permissions(root: &Path) {
        let state_dir = root.join("private").join("state");
        let path = state_dir.join("orbit.db");
        let opened = open_private(&path).expect("open a new database");
        opened
            .connection
            .execute_batch(
                "CREATE TABLE permission_fixture(value TEXT NOT NULL);
                 INSERT INTO permission_fixture VALUES ('secret');",
            )
            .expect("write a row so the WAL and SHM exist");

        // SQLite removes the sidecars when the last connection closes.
        for directory in [state_dir.parent().expect("private parent"), &state_dir] {
            assert_eq!(
                mode_of(directory),
                0o700,
                "private directory {}",
                directory.display()
            );
        }
        for suffix in ["", "-wal", "-shm"] {
            let file = PathBuf::from(format!("{}{suffix}", path.display()));
            assert!(file.exists(), "{} must exist while open", file.display());
            assert_eq!(
                mode_of(&file),
                0o600,
                "private SQLite file {}",
                file.display()
            );
        }
    }
}

#[test]
fn apply_default_pragmas_sets_busy_timeout_inside_sqlite_deadline() {
    use orbit_common::storage::sqlite;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("store.db");
    let private_path = dir.path().join("private.db");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);

    sqlite::with_sqlite_deadline(deadline, || {
        let expected_timeout = i64::from(sqlite::sqlite_busy_timeout_ms());
        let sentinel_timeout = if expected_timeout == 17 { 23 } else { 17 };
        let external = rusqlite::Connection::open(&path).expect("open external");
        sqlite::pragma::set(&external, "busy_timeout", &sentinel_timeout)
            .expect("set contrasting external busy_timeout");
        let before: i64 =
            sqlite::pragma::get(&external, "busy_timeout").expect("read initial busy_timeout");
        assert_eq!(before, sentinel_timeout);
        assert_ne!(before, expected_timeout);

        sqlite::apply_default_pragmas(&external).expect("apply default pragmas");
        let busy_timeout: i64 =
            sqlite::pragma::get(&external, "busy_timeout").expect("read external busy_timeout");
        assert_eq!(busy_timeout, expected_timeout);

        let opened = sqlite::open_private(&private_path).expect("open private");
        let private_busy_timeout: i64 = sqlite::pragma::get(&opened.connection, "busy_timeout")
            .expect("read private busy_timeout");
        assert_eq!(
            private_busy_timeout, 0,
            "open_private retains its custom deadline busy handler"
        );
    });
}

#[cfg(feature = "test-support")]
#[test]
fn sqlite_deadline_bounds_each_busy_wait_and_preserves_tighter_outer_deadline() {
    use std::time::{Duration, Instant};

    use orbit_common::storage::sqlite;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("deadline.db");
    let init = sqlite::open_private(&path).expect("init private");
    init.connection
        .execute_batch("CREATE TABLE items (value INTEGER);")
        .expect("create table");
    drop(init);
    let lock = rusqlite::Connection::open(&path).expect("open lock");

    let busy_timeout = Duration::from_millis(80);
    sqlite::with_sqlite_busy_timeout(80, || {
        let deadline = Instant::now() + Duration::from_secs(5);
        sqlite::with_sqlite_deadline(deadline, || {
            let opened = sqlite::open_private(&path).expect("open deadline conn");

            // First contended write is capped at one busy-timeout interval, not the 5s deadline.
            lock.execute_batch("BEGIN IMMEDIATE").expect("lock first");
            let first_started = Instant::now();
            let first_err = opened
                .connection
                .execute("INSERT INTO items (value) VALUES (1)", [])
                .expect_err("first write hits lock");
            let first_elapsed = first_started.elapsed();
            lock.execute_batch("ROLLBACK").expect("unlock first");
            assert!(
                sqlite::is_lock_busy_sqlite_error(&first_err),
                "expected lock busy error, got {first_err}"
            );
            assert!(
                first_elapsed >= busy_timeout,
                "first wait ended too early: {first_elapsed:?} < {busy_timeout:?}"
            );
            assert!(
                first_elapsed < Duration::from_secs(2),
                "first wait exceeded per-wait cap: {first_elapsed:?}"
            );

            // Simulate uncontended work longer than one busy timeout while deadline remains.
            std::thread::sleep(Duration::from_millis(120));

            lock.execute_batch("BEGIN IMMEDIATE").expect("lock second");
            let second_started = Instant::now();
            let second_err = opened
                .connection
                .execute("INSERT INTO items (value) VALUES (2)", [])
                .expect_err("second write hits lock");
            let second_elapsed = second_started.elapsed();
            lock.execute_batch("ROLLBACK").expect("unlock second");
            assert!(
                sqlite::is_lock_busy_sqlite_error(&second_err),
                "expected lock busy error, got {second_err}"
            );
            assert!(
                second_elapsed >= busy_timeout,
                "second wait after >1 busy timeout ended too early: \
                 {second_elapsed:?} < {busy_timeout:?}"
            );
            assert!(
                second_elapsed < Duration::from_secs(2),
                "second wait exceeded per-wait cap: {second_elapsed:?}"
            );
        });
    });

    // Nested scopes keep the tighter outer deadline even when inner limits are larger.
    sqlite::with_sqlite_busy_timeout(4_000, || {
        let outer_deadline = Instant::now() + Duration::from_millis(150);
        sqlite::with_sqlite_deadline(outer_deadline, || {
            sqlite::with_sqlite_deadline(Instant::now() + Duration::from_secs(10), || {
                let opened = sqlite::open_private(&path).expect("open nested conn");
                lock.execute_batch("BEGIN IMMEDIATE").expect("lock nested");
                let nested_started = Instant::now();
                let nested_err = opened
                    .connection
                    .execute("INSERT INTO items (value) VALUES (3)", [])
                    .expect_err("nested write hits lock");
                let finished = Instant::now();
                let nested_elapsed = nested_started.elapsed();
                lock.execute_batch("ROLLBACK").expect("unlock nested");
                assert!(
                    sqlite::is_lock_busy_sqlite_error(&nested_err),
                    "expected lock busy error, got {nested_err}"
                );
                assert!(
                    finished >= outer_deadline,
                    "nested wait ended before outer deadline: {finished:?} < {outer_deadline:?}"
                );
                assert!(
                    nested_elapsed < Duration::from_secs(2),
                    "nested wait ignored tighter outer deadline: {nested_elapsed:?}"
                );
            });
        });
    });
}
