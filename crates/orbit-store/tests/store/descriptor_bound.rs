//! Reads through many store handles on one database file keep the process's
//! descriptors on that file bounded. The dashboard holds one runtime per
//! registered workspace, each with its own handle on the same global
//! database, and a burst of reads across them used to leave a descriptor per
//! reader it ever opened until the server hit its open-file limit.

use orbit_store::Store;
use std::path::Path;
use std::time::Duration;

/// Handles open on the file at once, as one per dashboard workspace runtime.
const HANDLES: usize = 8;

/// Concurrent reads per handle in the burst.
const READS_PER_HANDLE: usize = 8;

/// Readers the process may keep on one database file, whatever the number of
/// handles: the store's reader bound.
const READER_BOUND: usize = 16;

fn descriptors_on(database: &Path) -> usize {
    let database = std::fs::canonicalize(database).expect("resolve the database path");
    std::fs::read_dir("/proc/self/fd")
        .expect("list descriptors")
        .filter_map(Result::ok)
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .filter(|target| *target == database)
        .count()
}

#[test]
// The case opens one handle per simulated runtime, as composition does once
// for each.
#[allow(clippy::disallowed_methods)]
fn a_read_burst_across_store_handles_keeps_descriptors_bounded() {
    let temp = tempfile::tempdir().expect("tempdir");
    let database = temp.path().join("orbit.db");
    let stores: Vec<Store> = (0..HANDLES)
        .map(|_| Store::open(&database).expect("open a store handle"))
        .collect();

    std::thread::scope(|scope| {
        for store in &stores {
            for _ in 0..READS_PER_HANDLE {
                scope.spawn(move || {
                    let snapshot = store.read().expect("open a read");
                    snapshot.plugin().get("absent").expect("read a row");
                    // Hold the reader so the burst's reads overlap.
                    std::thread::sleep(Duration::from_millis(50));
                });
            }
        }
    });

    let open = descriptors_on(&database);
    assert!(
        open <= HANDLES + READER_BOUND,
        "{open} descriptors stayed open on the database after {} reads through {HANDLES} \
         handles; the bound is one writer per handle plus {READER_BOUND} readers",
        HANDLES * READS_PER_HANDLE
    );
    drop(stores);
}
