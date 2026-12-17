//! A hook run inside [`crate::task::TaskV2Store::update_task_document`] right after creating
//! `.pending-write.yaml` under the bundle write lock, so a test can pause a
//! live document write while exercising concurrent readers.

use std::cell::RefCell;

thread_local! {
    static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

/// Run `hook` once after the next document write creates `.pending-write.yaml`.
pub(crate) fn set(hook: impl FnOnce() + 'static) {
    HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

pub(super) fn run() {
    if let Some(hook) = HOOK.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}
