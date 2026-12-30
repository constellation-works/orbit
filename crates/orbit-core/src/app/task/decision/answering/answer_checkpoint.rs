//! Deterministic interleavings at the decision paths: one hook runs after the
//! request lookup and before the read that judges the request (the task lock
//! under which an answer is applied, or a show's recommendation check), and one
//! runs after a landing answer's unlocked forge reads
//! and before its locked pre-merge fence, so a test can land a competing
//! task write in either window. A lock probe marks the span of a landing
//! admission's task write lock so a test can see git commands that run
//! inside it.

use std::cell::RefCell;
use std::path::PathBuf;

thread_local! {
    static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    static WITHDRAWAL_HOOK: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    static LANDING_HOOK: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    static LOCK_PROBE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

type Slot = std::thread::LocalKey<RefCell<Option<Box<dyn FnOnce()>>>>;

/// Exists while a landing admission holds the task write lock, when a test
/// installed [`with_handoff_landing_lock_probe`]. Drop removes the marker.
pub struct HandoffLandingLockProbe {
    path: PathBuf,
}

impl Drop for HandoffLandingLockProbe {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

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

pub(in crate::app::task::decision) fn notify() {
    take_and_run(&HOOK);
}

pub(in crate::app::task::decision) fn notify_withdrawal() {
    take_and_run(&WITHDRAWAL_HOOK);
}

/// Run `hook` once after the owner pass finds a stale act, before it locks the holder.
pub fn with_act_withdrawal_checkpoint<T>(
    hook: impl FnOnce() + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    with_hook(&WITHDRAWAL_HOOK, hook, operation)
}

pub(in crate::app::task::decision) fn notify_landing_merge() {
    take_and_run(&LANDING_HOOK);
}

/// Run `operation` with `hook` called once, on this thread, between a
/// decision answer's request lookup and its locked apply, or between a shown
/// request's read and its recommendation check.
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

/// Create the marker file while a landing admission's task write lock is held.
/// `None` when no test installed a probe.
pub(in crate::app::task::decision) fn enter_handoff_landing_lock_probe()
-> Option<HandoffLandingLockProbe> {
    let path = LOCK_PROBE.with(|slot| slot.borrow().clone())?;
    let _ = std::fs::write(&path, "");
    Some(HandoffLandingLockProbe { path })
}

/// Run `operation` with `path` present only while a landing admission holds
/// the task write lock.
pub fn with_handoff_landing_lock_probe<T>(path: PathBuf, operation: impl FnOnce() -> T) -> T {
    LOCK_PROBE.with(|slot| *slot.borrow_mut() = Some(path.clone()));
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            LOCK_PROBE.with(|slot| {
                if let Some(path) = slot.borrow_mut().take() {
                    let _ = std::fs::remove_file(path);
                }
            });
        }
    }
    let _clear = Clear;
    operation()
}
