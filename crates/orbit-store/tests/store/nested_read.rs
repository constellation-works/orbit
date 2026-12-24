//! A store with one connection refuses its holding thread a second use of it
//! instead of deadlocking (F2026-12-521).

use orbit_store::Store;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

/// Long enough that only a deadlock, never ordinary scheduling, reaches it.
const DEADLOCK: Duration = Duration::from_secs(10);

/// Run `body` on its own thread, so a self-deadlock fails the test instead of
/// hanging the suite.
fn bounded<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, result) = mpsc::channel();
    thread::spawn(move || done.send(body()));
    result
        .recv_timeout(DEADLOCK)
        .expect("the store calls return")
}

#[test]
fn nested_access_on_an_in_memory_store_fails_instead_of_hanging() {
    let refusals = bounded(|| {
        let store = Store::open_in_memory().unwrap();
        let first = store.read().unwrap();
        // A clone shares the connection.
        let second_read = store.clone().read().map(drop);
        let write_under_read = store.write(|_| Ok(()));
        drop(first);
        let read_in_write = store.write(|_| Ok(store.read().map(drop))).unwrap();
        let write_in_write = store.write(|_| Ok(store.write(|_| Ok(())))).unwrap();
        // Sequential reads still work after the refusals.
        drop(store.read().unwrap());
        drop(store.read().unwrap());
        [second_read, write_under_read, read_in_write, write_in_write]
    });
    for refusal in refusals {
        let message = refusal.expect_err("nested access is refused").to_string();
        assert!(
            message.contains("bind the first read") && message.contains("drop that read"),
            "{message}"
        );
    }
}

#[test]
fn another_thread_waits_for_an_in_memory_snapshot() {
    bounded(|| {
        let store = Store::open_in_memory().unwrap();
        let held = store.read().unwrap();
        let (done, other_read) = mpsc::channel();
        let other = store.clone();
        thread::spawn(move || done.send(other.read().map(drop)));
        assert!(
            other_read.recv_timeout(Duration::from_millis(100)).is_err(),
            "the other thread waits while the snapshot is held"
        );
        drop(held);
        other_read.recv().unwrap().unwrap();
    });
}

#[test]
fn a_file_backed_store_serves_two_snapshots_to_one_thread() {
    bounded(|| {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join(Store::FILE_NAME)).unwrap();
        let _first = store.read().unwrap();
        store.read().unwrap();
    });
}
