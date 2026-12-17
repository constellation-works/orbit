/// The permission change goes to the descriptor that was type-checked, so a
/// final component swapped for a symlink after the open cannot redirect it.
#[cfg(unix)]
#[test]
fn private_permission_hardening_follows_the_opened_file_across_a_swap() {
    use std::os::unix::fs::PermissionsExt;

    let mode = |path: &std::path::Path| {
        std::fs::symlink_metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let sidecar = dir.path().join("swapped.db-wal");
    let target = dir.path().join("unrelated.txt");
    for file in [&sidecar, &target] {
        std::fs::write(file, b"bytes").expect("write fixture");
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644))
            .expect("make fixture permissive");
    }

    let opened = crate::fs::io::open_sqlite_permission_handle_no_follow(&sidecar);
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let error = opened.expect_err("unsupported online repair refuses before mutation");
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        assert_eq!(mode(&sidecar), 0o644);
        assert_eq!(mode(&target), 0o644);
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let moved = dir.path().join("moved.db-wal");
        let opened = opened.expect("pin sidecar without a data descriptor");
        std::fs::rename(&sidecar, &moved).expect("move the opened file away");
        std::os::unix::fs::symlink(&target, &sidecar).expect("swap in a symlink");
        match crate::fs::io::set_private_permissions_for_sqlite_handle(&opened, false) {
            Ok(()) => assert_eq!(mode(&moved), 0o600, "the pinned file is hardened"),
            Err(error) => {
                assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
                assert_eq!(mode(&moved), 0o644, "unsupported kernels change nothing");
            }
        }
        assert_eq!(mode(&target), 0o644, "the swapped-in target is untouched");

        let error = crate::fs::io::open_sqlite_permission_handle_no_follow(&sidecar)
            .expect_err("a no-follow open must refuse the swapped-in symlink");
        assert_eq!(error.raw_os_error(), Some(libc::ELOOP), "{error}");
        assert_eq!(mode(&target), 0o644, "a refused open changes nothing");
    }
}

/// `PRAGMA temp_store` is an integer. `2` is MEMORY. A post-statement scan of
/// the temp directory cannot prove this: SQLite deletes a file journal when
/// the statement ends.
#[test]
fn default_pragmas_keep_temp_store_in_memory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("store.db");
    let opened = crate::storage::sqlite::open_private(&path).expect("open");
    let temp_store: i64 = crate::storage::sqlite::pragma::get(&opened.connection, "temp_store")
        .expect("read temp_store");
    assert_eq!(temp_store, 2, "MEMORY");
    let journal: String = crate::storage::sqlite::pragma::get(&opened.connection, "journal_mode")
        .expect("read journal_mode");
    assert!(
        journal.eq_ignore_ascii_case("wal"),
        "a private open still requests WAL, got {journal}"
    );
}

#[test]
fn pin_does_not_create_a_missing_database() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("orbit.db");
    let pinned = crate::storage::sqlite::pin_wal_file_set(&missing).expect("pin missing");
    assert!(pinned.is_none());
    assert!(!missing.exists(), "a missing store stays absent");
    let directory = crate::storage::SqliteWalPin::pin(dir.path()).expect("pin directory");
    assert!(directory.is_none());
}

/// Removing the sidecars is the rotation a confined child cannot repair.
/// The pin recreates them outside that child, and a second writer's close
/// must not replace the inode the pin is holding.
#[cfg(unix)]
#[test]
fn pin_recreates_wal_sidecars_and_holds_their_inodes() {
    use std::os::unix::fs::MetadataExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("orbit.db");
    let opened = crate::storage::sqlite::open_private(&path).expect("seed open");
    opened
        .connection
        .execute_batch(
            "CREATE TABLE fixture(id INTEGER PRIMARY KEY, body TEXT); \
             INSERT INTO fixture(id, body) VALUES(1, 'a') \
             ON CONFLICT(id) DO UPDATE SET body = excluded.body;",
        )
        .expect("seed");
    drop(opened);

    let wal = dir.path().join("orbit.db-wal");
    let shm = dir.path().join("orbit.db-shm");
    for sidecar in [&wal, &shm] {
        match std::fs::remove_file(sidecar) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove {}: {error}", sidecar.display()),
        }
    }

    let pin = crate::storage::SqliteWalPin::pin(&path)
        .expect("pin")
        .expect("existing wal database is held");
    assert!(wal.is_file(), "pin recreates the wal");
    assert!(shm.is_file(), "pin recreates the shm");
    let wal_ino = std::fs::metadata(&wal).expect("wal metadata").ino();

    let writer = crate::storage::sqlite::open_private(&path).expect("second writer");
    writer
        .connection
        .execute(
            "INSERT INTO fixture(id, body) VALUES(1, 'b') \
             ON CONFLICT(id) DO UPDATE SET body = excluded.body",
            [],
        )
        .expect("upsert while the pin is held");
    drop(writer);

    assert!(
        wal.is_file() && shm.is_file(),
        "sidecars survive the other close"
    );
    assert_eq!(
        std::fs::metadata(&wal).expect("wal metadata").ino(),
        wal_ino,
        "the pinned wal inode is not replaced"
    );
    drop(pin);
}
