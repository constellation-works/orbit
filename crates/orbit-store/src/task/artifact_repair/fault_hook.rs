//! Deterministic fault injection for artifact repair tests.

use orbit_common::OrbitError;
use std::cell::RefCell;
#[cfg(unix)]
use std::path::Path;

type HookFn = Box<dyn FnOnce(&str)>;

#[cfg(unix)]
type PathHookFn = Box<dyn FnOnce(&Path)>;

thread_local! {
    static AFTER_MANIFEST_FAULT: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
    static AFTER_EVENT_FAULT: RefCell<bool> = const { RefCell::new(false) };
    static BEFORE_TASK_LOCK: RefCell<Option<HookFn>> = const { RefCell::new(None) };
    #[cfg(unix)]
    static READDIR_ERRNO: RefCell<Option<(usize, libc::c_int)>> = const { RefCell::new(None) };
    #[cfg(unix)]
    static BEFORE_SOURCE_FILE_OPEN: RefCell<Option<PathHookFn>> = const { RefCell::new(None) };
}

pub(crate) fn arm_after_manifest_fault(task_id: Option<String>) {
    AFTER_MANIFEST_FAULT.with(|slot| *slot.borrow_mut() = Some(task_id));
}

pub(crate) fn clear_after_manifest_fault() {
    AFTER_MANIFEST_FAULT.with(|slot| *slot.borrow_mut() = None);
}

pub(super) fn take_after_manifest_fault(task_id: &str) -> Option<OrbitError> {
    AFTER_MANIFEST_FAULT.with(|slot| {
        let mut guard = slot.borrow_mut();
        let matches = match guard.as_ref() {
            Some(Some(expected)) => expected == task_id,
            Some(None) => true,
            None => false,
        };
        if matches {
            *guard = None;
            Some(OrbitError::Store(format!(
                "injected crash after manifest commit before repair event for {task_id}"
            )))
        } else {
            None
        }
    })
}

pub(crate) fn set_before_task_lock(hook: impl FnOnce(&str) + 'static) {
    BEFORE_TASK_LOCK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

pub(super) fn run_before_task_lock(task_id: &str) {
    let hook = BEFORE_TASK_LOCK.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook(task_id);
    }
}

#[cfg(unix)]
pub(crate) fn arm_readdir_errno_after(entries_seen: usize, err_code: libc::c_int) {
    READDIR_ERRNO.with(|slot| *slot.borrow_mut() = Some((entries_seen, err_code)));
}

#[cfg(unix)]
pub(crate) fn clear_readdir_errno() {
    READDIR_ERRNO.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(unix)]
pub(super) fn take_readdir_errno(entries_seen: usize) -> Option<libc::c_int> {
    READDIR_ERRNO.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.is_some_and(|(after, _)| entries_seen >= after) {
            guard.take().map(|(_, code)| code)
        } else {
            None
        }
    })
}

#[cfg(unix)]
pub(crate) fn set_before_source_file_open(hook: impl FnOnce(&Path) + 'static) {
    BEFORE_SOURCE_FILE_OPEN.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(unix)]
pub(crate) fn clear_before_source_file_open() {
    BEFORE_SOURCE_FILE_OPEN.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(unix)]
pub(super) fn run_before_source_file_open(path: &Path) {
    let hook = BEFORE_SOURCE_FILE_OPEN.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook(path);
    }
}

pub(crate) fn arm_after_event_fault() {
    AFTER_EVENT_FAULT.with(|slot| *slot.borrow_mut() = true);
}

pub(super) fn take_after_event_fault() -> Option<OrbitError> {
    AFTER_EVENT_FAULT.with(|slot| {
        if std::mem::take(&mut *slot.borrow_mut()) {
            Some(OrbitError::Store(
                "injected interruption after repair event".into(),
            ))
        } else {
            None
        }
    })
}
