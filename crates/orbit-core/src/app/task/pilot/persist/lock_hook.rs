use std::cell::RefCell;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app::task::pilot) enum Point {
    /// Graph discovery is about to read the assessed task, unlocked.
    BeforeDiscovery,
    /// The graph is discovered and no task lock is held yet.
    Discovered,
    /// Every lock is held and nothing has been read under them.
    Locked,
    /// The pilot write committed, its locks are released, and an invalid
    /// finding's rejection is about to run.
    BeforeFindingRejection,
}

pub(in crate::app::task::pilot) type Hook = Box<dyn FnMut(Point)>;

thread_local! {
    static HOOK: RefCell<Option<Hook>> = RefCell::new(None);
}

pub(in crate::app::task::pilot) fn set(hook: Option<Hook>) {
    HOOK.with(|slot| *slot.borrow_mut() = hook);
}

pub(in crate::app::task::pilot) fn fire(point: Point) {
    HOOK.with(|slot| {
        if let Some(hook) = slot.borrow_mut().as_mut() {
            hook(point);
        }
    });
}
