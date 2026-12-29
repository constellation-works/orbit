//! Shared SQLite connection defaults for every Orbit SQLite store.
//!
//! Historically each store (orbit-store `Store`, its ID allocator and task
//! registry, and orbit-search's `LexicalStore`) hand-rolled its own pragma
//! setup, and the copies drifted (missing `foreign_keys` here, missing
//! `busy_timeout` there). [`apply_default_pragmas`] is the single source of
//! truth: call it on every freshly opened connection, then layer any
//! store-specific overrides (e.g. the task registry's `synchronous=FULL`)
//! on top.

mod connection;
mod errors;
mod hardening;
mod header;
pub mod ledger;
pub mod pragma;

pub use connection::{
    ObservationCurrency, OpenedConnection, PragmaOutcome, apply_default_pragmas,
    filesystem_is_read_only, open_existing_read_only, open_existing_store_read_only,
    open_observational, open_private,
};
pub use errors::{
    is_lock_busy_sqlite_error, is_readonly_or_access_sqlite_error, sqlite_error, sqlite_store_error,
};
pub use hardening::create_private_dir_all;

/// Default `busy_timeout` applied to every Orbit SQLite connection, in
/// milliseconds. Writers under WAL still serialize; this bounds how long a
/// contending connection spins before surfacing `database is locked`.
pub const DEFAULT_BUSY_TIMEOUT_MS: u32 = 5_000;

thread_local! {
    static SQLITE_DEADLINE: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
}

/// Bound busy waits on connections opened by this operation to an absolute deadline.
/// The connection must not outlive the operation.
pub fn with_sqlite_deadline<T>(deadline: std::time::Instant, operation: impl FnOnce() -> T) -> T {
    struct Restore(Option<std::time::Instant>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SQLITE_DEADLINE.with(|slot| slot.set(self.0));
        }
    }
    let limit = std::time::Instant::now()
        + std::time::Duration::from_millis(u64::from(sqlite_busy_timeout_ms()));
    let _restore = Restore(SQLITE_DEADLINE.with(|slot| slot.replace(Some(deadline.min(limit)))));
    operation()
}

fn deadline_busy_handler(_: i32) -> bool {
    SQLITE_DEADLINE.with(|slot| {
        let Some(deadline) = slot.get() else {
            return false;
        };
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(std::time::Duration::from_millis(5)));
        std::time::Instant::now() < deadline
    })
}

fn has_sqlite_deadline() -> bool {
    SQLITE_DEADLINE.with(|slot| slot.get().is_some())
}

fn configure_busy_handler(conn: &mut rusqlite::Connection) -> rusqlite::Result<()> {
    if SQLITE_DEADLINE.with(|slot| slot.get().is_some()) {
        conn.busy_handler(Some(deadline_busy_handler))
    } else {
        conn.busy_timeout(std::time::Duration::from_millis(u64::from(
            sqlite_busy_timeout_ms(),
        )))
    }
}

/// The busy timeout for a connection or audit write on this thread.
/// Production builds always use the default.
pub fn sqlite_busy_timeout_ms() -> u32 {
    #[cfg(feature = "test-support")]
    if let Some(timeout) = SQLITE_BUSY_TIMEOUT.with(std::cell::Cell::get) {
        return timeout;
    }
    DEFAULT_BUSY_TIMEOUT_MS
}

#[cfg(feature = "test-support")]
thread_local! {
    static SQLITE_BUSY_TIMEOUT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// Override SQLite's busy timeout on this thread for the duration of a test.
#[cfg(feature = "test-support")]
pub fn with_sqlite_busy_timeout<T>(timeout_ms: u32, operation: impl FnOnce() -> T) -> T {
    struct Restore(Option<u32>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SQLITE_BUSY_TIMEOUT.with(|slot| slot.set(self.0));
        }
    }
    let _restore = Restore(SQLITE_BUSY_TIMEOUT.with(|slot| slot.replace(Some(timeout_ms))));
    operation()
}

#[cfg(feature = "test-support")]
thread_local! {
    static AFTER_MODE_SELECTED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `hook` once on this thread at the point an observational open has
/// selected its read mode and not yet queried the database, for the duration
/// of `operation`.
#[cfg(feature = "test-support")]
pub fn with_observation_hook_after_mode_selected<T>(
    hook: impl FnOnce() + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            AFTER_MODE_SELECTED.with(|slot| slot.borrow_mut().take());
        }
    }
    AFTER_MODE_SELECTED.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    let _clear = Clear;
    operation()
}

#[cfg(feature = "test-support")]
fn run_after_mode_selected_hook() {
    if let Some(hook) = AFTER_MODE_SELECTED.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}
