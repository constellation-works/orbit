//! Thread-local rendezvous hooks for deterministic managed-asset races.

use std::cell::RefCell;
use std::thread::LocalKey;

thread_local! {
    static AFTER_MANIFEST_READ: RefCell<Option<ReadHook>> = const { RefCell::new(None) };
    static AFTER_ROUTINE_RETIRE_READ: RefCell<Option<ReadHook>> = const { RefCell::new(None) };
}

type ReadHook = Box<dyn FnOnce()>;

struct RestoreHook {
    slot: &'static LocalKey<RefCell<Option<ReadHook>>>,
    previous: Option<ReadHook>,
}

impl Drop for RestoreHook {
    fn drop(&mut self) {
        self.slot.with(|slot| slot.replace(self.previous.take()));
    }
}

fn with_hook<T>(
    slot: &'static LocalKey<RefCell<Option<ReadHook>>>,
    hook: impl FnOnce() + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    let _restore = RestoreHook {
        slot,
        previous: slot.with(|cell| cell.replace(Some(Box::new(hook)))),
    };
    operation()
}

fn fire_hook(slot: &'static LocalKey<RefCell<Option<ReadHook>>>) {
    let hook = slot.with(|cell| cell.take());
    if let Some(hook) = hook {
        hook();
    }
}

/// Run an operation with a one-shot callback after its first auto-task
/// manifest read (reconciliation or retirement). The callback runs on the
/// calling thread; other catalogs and threads are unaffected. Prior state is
/// restored even if the callback or operation unwinds.
pub fn with_auto_task_manifest_read_hook<T>(
    hook: impl FnOnce() + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    with_hook(&AFTER_MANIFEST_READ, hook, operation)
}

pub(crate) fn after_auto_task_manifest_read() {
    fire_hook(&AFTER_MANIFEST_READ);
}

/// Run an operation with a one-shot callback after doctor reads a deprecated
/// routine file during retirement (before its digest check and delete or
/// preserve). The callback runs on the calling thread; other catalogs and
/// threads are unaffected. Prior state is restored even if the callback or
/// operation unwinds.
pub fn with_routine_retire_read_hook<T>(
    hook: impl FnOnce() + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    with_hook(&AFTER_ROUTINE_RETIRE_READ, hook, operation)
}

pub(crate) fn after_routine_retire_read() {
    fire_hook(&AFTER_ROUTINE_RETIRE_READ);
}
