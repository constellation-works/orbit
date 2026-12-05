//! Deterministic interleavings at the answer path: one hook runs after the
//! request lookup and before the task lock under which the answer is judged
//! and applied, and one runs after a landing answer's unlocked forge reads
//! and before its locked pre-merge fence, so a test can land a competing
//! task write in either window.

use std::cell::RefCell;

thread_local! {
    static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    static LANDING_HOOK: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
}

type Slot = std::thread::LocalKey<RefCell<Option<Box<dyn FnOnce()>>>>;

/// Take the hook before running it, so a hook that answers again does
/// not run itself a second time.
fn take_and_run(slot: &'static Slot) {
    let hook = slot.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

fn with_hook<T>(
    slot: &'static Slot,
    hook: impl FnOnce() + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    struct Clear(&'static Slot);
    impl Drop for Clear {
        fn drop(&mut self) {
            self.0.with(|slot| *slot.borrow_mut() = None);
        }
    }
    slot.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    let _clear = Clear(slot);
    operation()
}

pub(super) fn notify() {
    take_and_run(&HOOK);
}

pub(in crate::app::task::decision) fn notify_landing_merge() {
    take_and_run(&LANDING_HOOK);
}

/// Run `operation` with `hook` called once, on this thread, between a
/// decision answer's request lookup and its locked apply.
pub fn with_decision_answer_checkpoint<T>(
    hook: impl FnOnce() + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    with_hook(&HOOK, hook, operation)
}

/// Run `operation` with `hook` called once, on this thread, after a handoff
/// landing answer's unlocked forge reads and preflight return and before its
/// locked pre-merge fence.
pub fn with_handoff_landing_merge_checkpoint<T>(
    hook: impl FnOnce() + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    with_hook(&LANDING_HOOK, hook, operation)
}
