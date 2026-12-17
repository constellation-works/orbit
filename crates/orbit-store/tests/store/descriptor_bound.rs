//! Reads through many store handles on one database file keep the process's
//! descriptors on that file bounded. The dashboard holds one runtime per
//! registered workspace, each with its own handle on the same global
//! database, and a burst of reads across them used to leave a descriptor per
//! reader it ever opened until the server hit its open-file limit.

use orbit_store::Store;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Handles open on the file at once, as one per dashboard workspace runtime.
const HANDLES: usize = 8;

/// Concurrent reads per handle in the burst.
const READS_PER_HANDLE: usize = 8;

/// Readers the process may keep on one database file, whatever the number of
/// handles: the store's reader bound.
const READER_BOUND: usize = 16;

/// Readers one process may hold on one database file however long a burst
/// of reads keeps them busy: the store's reader ceiling.
const READER_CEILING: usize = 32;

/// Reads in the sustained burst: more than the ceiling, so some must wait.
const SLOW_READS: usize = READER_CEILING + 8;

/// How long each slow read holds its reader: past the two seconds a checkout
/// waits before it opens a reader beyond the pool bound.
const SLOW_READ_HOLD: Duration = Duration::from_millis(2_500);

// The guard lives inside the scope, so unwinding signals the sampler before
// the scope waits for its threads, including if spawning a reader fails.
struct StopSampler<'a>(&'a AtomicBool);

impl Drop for StopSampler<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn sampled_reads(sample: impl Fn(&AtomicBool) + Sync, read: impl Fn() + Sync, count: usize) {
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let sampler = scope.spawn(|| sample(&done));
        let stop = StopSampler(&done);
        let reads: Vec<_> = (0..count).map(|_| scope.spawn(&read)).collect();
        for read in reads {
            if let Err(panic) = read.join() {
                std::panic::resume_unwind(panic);
            }
        }
        drop(stop);
        sampler.join().expect("the sampler stops");
    });
}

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

#[test]
// The case opens one handle, as composition does for a runtime.
#[allow(clippy::disallowed_methods)]
fn a_sustained_burst_of_slow_reads_stays_under_the_reader_ceiling() {
    use std::sync::atomic::AtomicUsize;

    // Exercise the same scoped sampler on a deterministic reader failure.
    let stopped = AtomicBool::new(false);
    let failure = std::panic::catch_unwind(|| {
        sampled_reads(
            |done| {
                while !done.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                stopped.store(true, Ordering::Release);
            },
            || panic!("injected reader failure"),
            1,
        );
    })
    .expect_err("the reader failure must propagate");
    assert_eq!(
        failure.downcast_ref::<&str>(),
        Some(&"injected reader failure")
    );
    assert!(
        stopped.load(Ordering::Acquire),
        "sampler must stop on failure"
    );

    let temp = tempfile::tempdir().expect("tempdir");
    let database = temp.path().join("orbit.db");
    let store = Store::open(&database).expect("open a store handle");
    let writers = descriptors_on(&database);
    let peak = AtomicUsize::new(0);

    sampled_reads(
        |done| {
            while !done.load(Ordering::Acquire) {
                peak.fetch_max(descriptors_on(&database), Ordering::AcqRel);
                std::thread::sleep(Duration::from_millis(10));
            }
        },
        || {
            let snapshot = store.read().expect("open a read");
            snapshot.plugin().get("absent").expect("read a row");
            std::thread::sleep(SLOW_READ_HOLD);
        },
        SLOW_READS,
    );

    let peak = peak.load(Ordering::Acquire);
    assert!(
        peak <= writers + READER_CEILING,
        "{peak} descriptors were open on the database during {SLOW_READS} concurrent slow \
         reads; the ceiling is the {writers} the handle opened plus {READER_CEILING} readers"
    );
    assert!(
        peak > writers + READER_BOUND,
        "{peak} descriptors at peak: the burst never pushed the pool past its \
         {READER_BOUND}-reader bound, so it did not test the ceiling"
    );
}
