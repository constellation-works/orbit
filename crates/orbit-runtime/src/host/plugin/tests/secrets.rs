//! Sibling tests for `secrets.rs`: the host-owned store's versioned get,
//! compare-and-swap put, removal, and on-disk privacy.

use crate::host::plugin::paths::plugin_secret_store_dir;
use crate::host::plugin::sandbox_mask::PLUGIN_MASK_SENTINEL_FILE;
use crate::host::plugin::secrets::{PluginSecretStore, PluginSecretValue};

/// Restores a directory's mode on drop so a failed assertion still lets the
/// tempdir clean up.
#[cfg(unix)]
struct RestoreMode(std::path::PathBuf);

#[cfg(unix)]
impl Drop for RestoreMode {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;

        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

fn value(text: &str) -> PluginSecretValue {
    PluginSecretValue::new(text.to_string()).expect("valid secret value")
}

#[test]
fn invalid_names_and_values_are_refused_without_echoing_the_value() {
    let root = tempfile::tempdir().expect("tempdir");
    let store = PluginSecretStore::new(root.path());
    assert!(store.put("demo", "Bad Name", &value("x")).is_err());
    assert!(store.put("../demo", "token", &value("x")).is_err());
    assert!(PluginSecretValue::new(String::new()).is_err());
    let oversized = "s".repeat(super::super::secrets::MAX_PLUGIN_SECRET_BYTES + 1);
    let error = PluginSecretValue::new(oversized.clone())
        .expect_err("oversized value")
        .to_string();
    assert!(!error.contains(&oversized));
    assert_eq!(
        format!("{:?}", value("hunter2")),
        "PluginSecretValue(<redacted>)",
        "Debug must never print a value"
    );
}

/// Permission drift is refused without echoing the value, while private
/// files, absent secrets and a restored store keep working.
#[cfg(unix)]
#[test]
fn permission_drift_is_refused_without_echoing_the_value() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("tempdir");
    let store = PluginSecretStore::new(root.path());
    let dir = plugin_secret_store_dir(root.path());
    let file = dir.join("demo.json");

    // Absent secrets read as empty before anything is stored.
    assert!(store.get("demo", "token").expect("absent get").is_none());
    assert!(store.list("demo").expect("absent list").is_empty());

    store.put("demo", "token", &value("s3cret")).expect("put");
    assert_eq!(
        store
            .get("demo", "token")
            .expect("get")
            .expect("stored secret")
            .value
            .expose(),
        "s3cret"
    );

    // Fresh writes stay private.
    let file_mode = std::fs::metadata(&file)
        .expect("file metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600, "secret files are owner-only");
    let dir_mode = std::fs::metadata(&dir)
        .expect("dir metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "the store directory is owner-only");

    // A file other users can reach is refused without quoting the value.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))
        .expect("drift file mode");
    let error = store
        .get("demo", "token")
        .expect_err("drifted file is refused")
        .to_string();
    assert!(
        !error.contains("s3cret"),
        "the refusal must not echo the value: {error}"
    );
    assert!(
        store.list("demo").is_err(),
        "listing a drifted file is refused"
    );
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
        .expect("restore file mode");
    assert!(
        store.get("demo", "token").expect("restored get").is_some(),
        "a repaired file loads again"
    );

    // A directory other users can reach is refused the same way.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("drift dir mode");
    let error = store
        .get("demo", "token")
        .expect_err("drifted dir is refused")
        .to_string();
    assert!(
        !error.contains("s3cret"),
        "the refusal must not echo the value: {error}"
    );
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .expect("restore dir mode");
    assert!(
        store.get("demo", "token").expect("restored get").is_some(),
        "a repaired directory loads again"
    );
}

#[test]
fn masked_store_stays_unreadable() {
    let root = tempfile::tempdir().expect("tempdir");
    let store = PluginSecretStore::new(root.path());
    store.put("demo", "token", &value("s3cret")).expect("put");
    std::fs::write(
        plugin_secret_store_dir(root.path()).join(PLUGIN_MASK_SENTINEL_FILE),
        "sentinel",
    )
    .expect("sentinel");
    let error = store
        .get("demo", "token")
        .expect_err("masked store is refused")
        .to_string();
    assert!(
        error.contains("not visible"),
        "masked refusal names the sandbox boundary: {error}"
    );
    assert!(
        !error.contains("s3cret"),
        "the refusal must not echo the value: {error}"
    );
    assert!(
        store.list("demo").is_err(),
        "listing a masked store is refused"
    );
}

#[test]
fn directory_entries_are_synced_after_create_and_final_removal_under_lock() {
    use fs2::FileExt;
    use std::cell::RefCell;
    use std::rc::Rc;

    let root = tempfile::tempdir().expect("tempdir");
    // The global root exists, below an ancestor that can be traversed but not
    // opened: syncing stops at the global root and never reaches it.
    let guarded = root.path().join("guarded");
    let global_root = guarded.join("global");
    orbit_common::fs::io::create_private_dir_all(&global_root).expect("global root");
    #[cfg(unix)]
    let _restore = {
        use std::os::unix::fs::PermissionsExt;

        std::fs::set_permissions(&guarded, std::fs::Permissions::from_mode(0o111))
            .expect("traverse-only ancestor");
        RestoreMode(guarded.clone())
    };
    let store = PluginSecretStore::new(&global_root);
    let dir = plugin_secret_store_dir(&global_root);
    let file = dir.join("demo.json");
    let lock = dir.join("demo.lock");
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured = Rc::clone(&events);
    let observed_file = file.clone();
    let observed_lock = lock.clone();
    crate::host::plugin::secrets::observe_secret_syncs(Some(Box::new(move |path| {
        let lock_file = std::fs::OpenOptions::new()
            .write(true)
            .open(&observed_lock)
            .expect("plugin lock exists");
        assert!(
            lock_file.try_lock_exclusive().is_err(),
            "plugin lock is held"
        );
        captured
            .borrow_mut()
            .push((path.to_path_buf(), observed_file.exists()));
    })));

    let syncs_before_create = orbit_common::fs::io::durability_syncs_requested();
    let first = store.put("demo", "token", &value("secret")).expect("put");
    let create = events.replace(Vec::new());
    // The store directory comes first, followed by each new ancestor and the
    // deepest one that already existed. The atomic helper syncs the first.
    let expected: Vec<_> = dir
        .ancestors()
        .take_while(|path| *path != global_root)
        .map(std::path::Path::to_path_buf)
        .chain(std::iter::once(global_root.clone()))
        .collect();
    assert!(
        expected.len() >= 3,
        "the first write creates several levels"
    );
    assert_eq!(
        create.iter().map(|(path, _)| path).collect::<Vec<_>>(),
        expected.iter().skip(1).collect::<Vec<_>>(),
        "the atomic helper syncs the store directory; the store syncs its new ancestors"
    );
    assert!(
        create.iter().all(|(_, exists)| *exists),
        "rename precedes directory syncs"
    );
    assert_eq!(
        orbit_common::fs::io::durability_syncs_requested() - syncs_before_create,
        expected.len() as u64 + 1,
        "the atomic helper syncs the staged file and store directory, then the store syncs each new ancestor"
    );

    let syncs_before_swap = orbit_common::fs::io::durability_syncs_requested();
    let swap = store
        .compare_and_swap("demo", "token", &value("rotated"), Some(&first))
        .expect("compare and swap");
    assert!(matches!(
        swap,
        crate::host::plugin::secrets::PluginSecretSwap::Applied { .. }
    ));
    assert_eq!(
        events.replace(Vec::new()),
        expected
            .iter()
            .skip(1)
            .map(|path| (path.clone(), true))
            .collect::<Vec<_>>(),
        "each write syncs the bounded ancestor chain"
    );
    assert_eq!(
        orbit_common::fs::io::durability_syncs_requested() - syncs_before_swap,
        expected.len() as u64 + 1,
        "the file and bounded directory chain are synced"
    );

    let syncs_before_remove = orbit_common::fs::io::durability_syncs_requested();
    assert!(store.remove("demo", "token").expect("remove"));
    assert_eq!(
        events.replace(Vec::new()),
        vec![(dir, false)],
        "unlink precedes directory sync"
    );
    assert_eq!(
        orbit_common::fs::io::durability_syncs_requested() - syncs_before_remove,
        1,
        "last-secret removal syncs the directory containing the deleted file"
    );
    assert!(!store.remove("demo", "token").expect("absent removal"));
    assert_eq!(
        events
            .borrow()
            .iter()
            .map(|(path, _)| path)
            .collect::<Vec<_>>(),
        expected.iter().collect::<Vec<_>>()
    );
    crate::host::plugin::secrets::observe_secret_syncs(None);
}

#[test]
fn first_noop_publishes_directories_before_later_put() {
    use std::cell::RefCell;
    use std::rc::Rc;

    for stale_swap in [false, true] {
        let root = tempfile::tempdir().expect("tempdir");
        let guarded = root.path().join("guarded");
        let global_root = guarded.join("global");
        orbit_common::fs::io::create_private_dir_all(&global_root).expect("global root");
        #[cfg(unix)]
        let _restore = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&guarded, std::fs::Permissions::from_mode(0o111))
                .expect("traverse-only ancestor");
            RestoreMode(guarded.clone())
        };
        let store = PluginSecretStore::new(&global_root);
        let dir = plugin_secret_store_dir(&global_root);
        let file = dir.join("demo.json");
        let events = Rc::new(RefCell::new(Vec::new()));
        let captured = Rc::clone(&events);
        let observed_file = file.clone();
        crate::host::plugin::secrets::observe_secret_syncs(Some(Box::new(move |path| {
            captured
                .borrow_mut()
                .push((path.to_path_buf(), observed_file.exists()));
        })));
        if stale_swap {
            assert!(matches!(
                store
                    .compare_and_swap("demo", "token", &value("secret"), Some("stale"))
                    .expect("stale swap"),
                crate::host::plugin::secrets::PluginSecretSwap::Stale { .. }
            ));
        } else {
            assert!(!store.remove("demo", "token").expect("absent removal"));
        }
        store.put("demo", "token", &value("secret")).expect("put");
        let events = events.borrow();
        let expected: Vec<_> = dir
            .ancestors()
            .take_while(|path| *path != global_root)
            .map(std::path::Path::to_path_buf)
            .chain(std::iter::once(global_root.clone()))
            .collect();
        assert_eq!(
            events.iter().map(|(path, _)| path).collect::<Vec<_>>(),
            expected
                .iter()
                .chain(expected.iter().skip(1))
                .collect::<Vec<_>>()
        );
        assert!(
            events
                .iter()
                .take(expected.len())
                .all(|(_, exists)| !exists)
        );
        assert!(
            events
                .iter()
                .skip(expected.len())
                .all(|(_, exists)| *exists)
        );
        assert!(file.exists(), "the later put publishes the secret file");
        drop(events);
        crate::host::plugin::secrets::observe_secret_syncs(None);
    }
}

#[test]
fn concurrent_first_writers_publish_ancestor_chain() {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::mpsc;

    let root = tempfile::tempdir().expect("tempdir");
    let guarded = root.path().join("guarded");
    let global_root = guarded.join("global");
    orbit_common::fs::io::create_private_dir_all(&global_root).expect("global root");
    #[cfg(unix)]
    let _restore = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&guarded, std::fs::Permissions::from_mode(0o111))
            .expect("traverse-only ancestor");
        RestoreMode(guarded.clone())
    };
    let store = PluginSecretStore::new(&global_root);
    let first = store.clone();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        crate::host::plugin::secrets::observe_secret_lock(Some(Box::new(move || {
            ready_tx.send(()).expect("signal directory creation");
            resume_rx.recv().expect("resume first writer");
        })));
        first.put("first", "token", &value("a"))
    });
    ready_rx.recv().expect("first writer paused");
    let dir = plugin_secret_store_dir(&global_root);
    assert!(dir.is_dir());
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured = Rc::clone(&events);
    crate::host::plugin::secrets::observe_secret_syncs(Some(Box::new(move |path| {
        captured.borrow_mut().push(path.to_path_buf());
    })));
    let result = store.put("second", "token", &value("b"));
    crate::host::plugin::secrets::observe_secret_syncs(None);
    resume_tx.send(()).expect("release first writer");
    handle
        .join()
        .expect("first writer thread")
        .expect("first put");
    result.expect("second put while first is paused");
    let expected: Vec<_> = dir
        .ancestors()
        .take_while(|path| *path != global_root)
        .map(std::path::Path::to_path_buf)
        .chain(std::iter::once(global_root.clone()))
        .skip(1)
        .collect();
    assert_eq!(
        *events.borrow(),
        expected,
        "second writer syncs every ancestor through the global root"
    );
}
