//! A shorter acquisition deadline for the boundary sections one thread
//! enters, so a downstream test of what follows a lock timeout waits seconds
//! instead of the production 30 s.

use orbit_common::fs::io::FileLockOptions;
use std::cell::Cell;
use std::time::Duration;

thread_local! {
    static TIMEOUT: Cell<Option<Duration>> = const { Cell::new(None) };
}

pub(crate) fn applied(mut options: FileLockOptions) -> FileLockOptions {
    if let Some(timeout) = TIMEOUT.with(Cell::get) {
        options.timeout = timeout;
    }
    options
}

/// Run `operation` with every task-commit boundary section it enters on
/// this thread failing acquisition after `timeout`, restoring the
/// previous deadline on return or unwind. Other threads keep theirs.
pub fn with_task_commit_lock_timeout<T>(timeout: Duration, operation: impl FnOnce() -> T) -> T {
    struct Restore(Option<Duration>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TIMEOUT.with(|slot| slot.set(self.0));
        }
    }
    let _restore = Restore(TIMEOUT.with(|slot| slot.replace(Some(timeout))));
    operation()
}
