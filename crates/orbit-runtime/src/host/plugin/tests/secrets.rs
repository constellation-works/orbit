//! Sibling tests for `secrets.rs`: the host-owned store's versioned get,
//! compare-and-swap put, removal, and on-disk privacy.

use crate::host::plugin::paths::plugin_secret_store_dir;
#[cfg(unix)]
use crate::host::plugin::sandbox_mask::PLUGIN_MASK_SENTINEL_FILE;
use crate::host::plugin::secrets::{MAX_PLUGIN_SECRET_BYTES, PluginSecretStore, PluginSecretValue};
#[cfg(unix)]
use crate::host::plugin::secrets::{
    PluginSecretSwap, observe_secret_lock, observe_secret_syncs, observe_secret_write,
};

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
    let oversized = "s".repeat(MAX_PLUGIN_SECRET_BYTES + 1);
    let error = PluginSecretValue::new(oversized.clone())
        .expect_err("oversized value")
        .to_string();
    assert!(!error.contains(&oversized));
    assert_eq!(
        format!("{:?}", value("hunter2")),
        "PluginSecretValue(<redacted>)",
        "Debug must never print a value"
    );

    // Without owner-only files, neither write reaches the disk; the rest works.
    let mut store = store;
    store.owner_only_files = false;
    for refused in [
        store.put("demo", "token", &value("hunter2")).map(|_| ()),
        store
            .compare_and_swap("demo", "token", &value("hunter2"), None)
            .map(|_| ()),
    ] {
        assert_eq!(
            refused.expect_err("unprotected write").to_string(),
            orbit_common::OrbitError::PolicyDenied(
                "plugin secrets cannot be stored on Windows yet because Orbit cannot restrict \
                 the file to its owner there"
                    .to_string()
            )
            .to_string()
        );
    }
    assert_eq!(
        std::fs::read_dir(root.path()).expect("global root").count(),
        0,
        "a refused write creates no directory, lock or file"
    );
    assert!(store.list("demo").expect("list").is_empty());
    assert!(!store.remove("demo", "token").expect("remove"));

    // A deletion that would save the remaining value again is refused too.
    let dir = plugin_secret_store_dir(root.path());
    let file = dir.join("demo.json");
    orbit_common::fs::io::create_private_dir_all(&dir).expect("store directory");
    let seed = |names: &[&str]| {
        let secrets: serde_json::Map<String, serde_json::Value> = names
            .iter()
            .map(|name| {
                let stored = serde_json::json!({
                    "value": "hunter2", "version": "v1", "updated_at": "2027-01-01T00:00:00Z",
                });
                (name.to_string(), stored)
            })
            .collect();
        let body = serde_json::json!({
            "schema_version": 1, "plugin": "demo", "secrets": secrets,
        })
        .to_string();
        orbit_common::fs::io::atomic_write_private_text(&file, &body).expect("seed");
        body
    };
    let body = seed(&["token", "other"]);
    for refused in [
        store.remove("demo", "token").map(|_| ()),
        store.retain("demo", |name| name == "other").map(|_| ()),
    ] {
        let message = refused.expect_err("unprotected rewrite").to_string();
        assert!(message.contains("nothing was changed"), "{message}");
        assert!(
            message.contains(&file.display().to_string()) && !message.contains("hunter2"),
            "{message}"
        );
        assert_eq!(std::fs::read_to_string(&file).expect("kept file"), body);
    }
    assert_eq!(store.remove_all("demo").expect("remove all").len(), 2);
    assert!(!file.exists());
    seed(&["token"]);
    assert!(store.remove("demo", "token").expect("remove the last"));
    assert!(!file.exists());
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

#[cfg(unix)]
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

#[cfg(unix)]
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
    let _observer = observe_secret_syncs(Box::new(move |path| {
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
    }));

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
    assert!(matches!(swap, PluginSecretSwap::Applied { .. }));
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
}

#[cfg(unix)]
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
        let _observer = observe_secret_syncs(Box::new(move |path| {
            captured
                .borrow_mut()
                .push((path.to_path_buf(), observed_file.exists()));
        }));
        if stale_swap {
            assert!(matches!(
                store
                    .compare_and_swap("demo", "token", &value("secret"), Some("stale"))
                    .expect("stale swap"),
                PluginSecretSwap::Stale { .. }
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
    }
}

#[cfg(unix)]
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
        let _observer = observe_secret_lock(Box::new(move || {
            ready_tx.send(()).expect("signal directory creation");
            resume_rx.recv().expect("resume first writer");
        }));
        first.put("first", "token", &value("a"))
    });
    ready_rx.recv().expect("first writer paused");
    let dir = plugin_secret_store_dir(&global_root);
    assert!(dir.is_dir());
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured = Rc::clone(&events);
    let _observer = observe_secret_syncs(Box::new(move |path| {
        captured.borrow_mut().push(path.to_path_buf());
    }));
    let result = store.put("second", "token", &value("b"));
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

/// ORB-34138: a destination leaf swapped to a symlink after the initial read
/// is refused before staging, leaving the link, its referent, and the store
/// directory intact without a timing race.
#[cfg(unix)]
#[test]
fn staging_refuses_destination_leaf_symlink_leaving_link_and_referent_intact() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let root = tempfile::tempdir().expect("tempdir");
    let store = PluginSecretStore::new(root.path());
    let dir = plugin_secret_store_dir(root.path());
    let file = dir.join("demo.json");

    let assert_no_staging_leftovers = || {
        let entries: Vec<String> = std::fs::read_dir(&dir)
            .expect("read secret dir")
            .map(|entry| {
                entry
                    .expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert!(
            entries.iter().all(|name| !name.ends_with(".tmp")),
            "staging left temp files behind: {entries:?}"
        );
    };

    // 1. First write: destination absent at read, swapped to a symlink to an
    //    existing referent immediately before staging.
    let outside_first = root.path().join("outside-first.txt");
    std::fs::write(&outside_first, "referent-first").expect("write first referent");
    let planted_first = outside_first.clone();
    let observer = observe_secret_write(Box::new(move |target| {
        symlink(&planted_first, target).expect("plant first-write symlink");
    }));
    let err = store
        .put("demo", "token", &value("s3cret-first"))
        .expect_err("first write to symlinked leaf must be refused")
        .to_string();
    drop(observer);
    assert!(err.contains("symlink"), "expected symlink refusal: {err}");
    assert!(
        !err.contains("s3cret-first"),
        "refusal must not echo secret value: {err}"
    );
    assert!(
        std::fs::symlink_metadata(&file)
            .expect("symlink metadata")
            .file_type()
            .is_symlink(),
        "destination symlink must remain intact"
    );
    assert_eq!(
        std::fs::read_link(&file).expect("read symlink"),
        outside_first
    );
    assert_eq!(
        std::fs::read_to_string(&outside_first).expect("read referent"),
        "referent-first"
    );
    assert_no_staging_leftovers();

    // 2. Dangling symlink at staging time is also refused and stays dangling.
    std::fs::remove_file(&file).expect("remove first symlink");
    let dangling_target = root.path().join("does-not-exist");
    let planted_dangling = dangling_target.clone();
    let observer = observe_secret_write(Box::new(move |target| {
        symlink(&planted_dangling, target).expect("plant dangling symlink");
    }));
    let err = store
        .put("demo", "token", &value("s3cret-dangling"))
        .expect_err("dangling symlink leaf must be refused")
        .to_string();
    drop(observer);
    assert!(err.contains("symlink"), "expected symlink refusal: {err}");
    assert!(
        std::fs::symlink_metadata(&file)
            .expect("dangling symlink metadata")
            .file_type()
            .is_symlink(),
        "dangling symlink must remain intact"
    );
    assert!(
        std::fs::symlink_metadata(&dangling_target).is_err(),
        "dangling referent must not be created"
    );
    assert_no_staging_leftovers();

    // 3. Normal first write succeeds atomically at 0o600 after removing the link.
    std::fs::remove_file(&file).expect("remove dangling symlink");
    let v1 = store
        .put("demo", "token", &value("v1"))
        .expect("normal first write succeeds");
    assert_eq!(
        std::fs::metadata(&file)
            .expect("file metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        store
            .get("demo", "token")
            .expect("get v1")
            .expect("stored v1")
            .value
            .expose(),
        "v1"
    );

    // 4. Compare-and-swap replacement: regular file read at v1, swapped to a
    //    symlink before staging.
    let outside_swap = root.path().join("outside-swap.txt");
    std::fs::write(&outside_swap, "referent-swap").expect("write swap referent");
    let planted_swap = outside_swap.clone();
    let observer = observe_secret_write(Box::new(move |target| {
        std::fs::remove_file(target).expect("remove regular target before symlink");
        symlink(&planted_swap, target).expect("plant swap symlink");
    }));
    let err = store
        .compare_and_swap("demo", "token", &value("v2-secret"), Some(&v1))
        .expect_err("swap to symlinked leaf must be refused")
        .to_string();
    drop(observer);
    assert!(err.contains("symlink"), "expected symlink refusal: {err}");
    assert!(
        !err.contains("v2-secret"),
        "refusal must not echo secret value: {err}"
    );
    assert!(
        std::fs::symlink_metadata(&file)
            .expect("swap symlink metadata")
            .file_type()
            .is_symlink(),
        "swap symlink must remain intact"
    );
    assert_eq!(
        std::fs::read_to_string(&outside_swap).expect("read swap referent"),
        "referent-swap"
    );
    assert_no_staging_leftovers();
}

#[cfg(unix)]
#[test]
fn symlinked_state_is_refused_before_any_secret_access() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    symlink(elsewhere.path(), root.path().join("state")).unwrap();
    let store = PluginSecretStore::new(root.path());
    assert!(store.get("demo", "token").is_err());
    assert!(store.put("demo", "token", &value("fixture")).is_err());
    assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}
