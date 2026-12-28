//! Lock acquisition and holder record timing for synchronous execution
//! scopes, and whether anyone still wants what a scope is waiting for.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::LocalKey;
use std::time::{Duration, Instant};

type Total = LocalKey<Cell<Option<Duration>>>;

thread_local! {
    static WAIT: Cell<Option<Duration>> = const { Cell::new(None) };

    static HOLDER_RECORDS: Cell<Option<Duration>> = const { Cell::new(None) };

    /// The flag this thread's current [`while_wanted`] scope watches.
    static UNWANTED: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Run a read whose requester can leave, setting `unwanted` when it does.
/// From then on a shared lock wait or a database reader checkout made by `op`
/// on this thread fails as busy instead of holding its place for a result
/// nobody will take. Only for work that is safe to stop between two reads.
pub fn while_wanted<T>(unwanted: Arc<AtomicBool>, op: impl FnOnce() -> T) -> T {
    scoped(Some(unwanted), op)
}

/// Run a step that must finish once begun, whether or not its requester is
/// still there: [`unwanted`] is false throughout `op`.
pub fn to_completion<T>(op: impl FnOnce() -> T) -> T {
    scoped(None, op)
}

/// Whether the requester of this thread's current work has left.
pub fn unwanted() -> bool {
    UNWANTED.with(|flag| {
        flag.borrow()
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    })
}

/// Whether this thread's current work can become [`unwanted`], so a wait
/// must look again now and then rather than sleep until it is woken.
pub fn can_become_unwanted() -> bool {
    UNWANTED.with(|flag| flag.borrow().is_some())
}

fn scoped<T>(flag: Option<Arc<AtomicBool>>, op: impl FnOnce() -> T) -> T {
    struct Restore(Option<Arc<AtomicBool>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            UNWANTED.with(|flag| flag.replace(self.0.take()));
        }
    }
    let _restore = Restore(UNWANTED.with(|current| current.replace(flag)));
    op()
}

/// Run a synchronous operation and return its accumulated lock wait in milliseconds.
/// Nested scopes own their waits. Other threads and child processes are excluded.
/// The previous scope is restored even if the operation unwinds.
pub fn measure<T>(op: impl FnOnce() -> T) -> (T, u64) {
    measure_total(&WAIT, op)
}

/// Account for an acquisition's elapsed wait in the current scope, if any.
pub fn record(waited: Duration) {
    add_to(&WAIT, waited);
}

/// As [`measure`], for the time spent creating and deleting the holder records
/// beside locks ([`holder_record`]).
pub fn measure_holder_records<T>(op: impl FnOnce() -> T) -> (T, u64) {
    measure_total(&HOLDER_RECORDS, op)
}

/// Run one creation or deletion of a holder record, counting its time in the
/// current [`measure_holder_records`] scope, if any.
pub fn holder_record<T>(op: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let value = op();
    add_to(&HOLDER_RECORDS, started.elapsed());
    value
}

fn measure_total<T>(total: &'static Total, op: impl FnOnce() -> T) -> (T, u64) {
    struct Restore(&'static Total, Option<Duration>);
    impl Drop for Restore {
        fn drop(&mut self) {
            self.0.with(|total| total.set(self.1));
        }
    }
    let _restore = Restore(
        total,
        total.with(|total| total.replace(Some(Duration::ZERO))),
    );
    let value = op();
    let millis = total.with(|total| total.get().unwrap_or_default().as_millis());
    (value, u64::try_from(millis).unwrap_or(u64::MAX))
}

fn add_to(total: &'static Total, elapsed: Duration) {
    total.with(|total| {
        if let Some(sum) = total.get() {
            total.set(Some(sum.saturating_add(elapsed)));
        }
    });
}

/// Acquire a store mutex and account for time waiting to obtain its guard.
pub fn mutex<T>(
    mutex: &std::sync::Mutex<T>,
) -> std::sync::LockResult<std::sync::MutexGuard<'_, T>> {
    let started = Instant::now();
    let guard = mutex.lock();
    record(started.elapsed());
    guard
}
