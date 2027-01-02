//! Deterministic fault injection for contained artifact blob tests.

pub(crate) mod restored_blob_publish_hook {
    use std::cell::RefCell;

    type HookFn = Box<dyn FnOnce()>;

    thread_local! {
        static HOOK: RefCell<Option<HookFn>> = const { RefCell::new(None) };
    }

    pub(crate) fn set(hook: impl FnOnce() + 'static) {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    pub(in crate::driver::file::task_bundle::artifact_blob) fn run() {
        let hook = HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }
}

pub(crate) mod restored_blob_published_hook {
    use std::cell::RefCell;

    type HookFn = Box<dyn FnOnce()>;

    thread_local! {
        static HOOK: RefCell<Option<HookFn>> = const { RefCell::new(None) };
    }

    pub(crate) fn set(hook: impl FnOnce() + 'static) {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    pub(in crate::driver::file::task_bundle::artifact_blob) fn run() {
        let hook = HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }
}

pub(crate) mod blob_read_fault_hook {
    use orbit_common::OrbitError;
    use std::cell::RefCell;

    use crate::driver::file::task_bundle::artifact_blob::BlobReadError;

    thread_local! {
        static TARGET_BLOB: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    pub(crate) fn arm_io_once(blob: impl Into<String>) {
        TARGET_BLOB.with(|slot| *slot.borrow_mut() = Some(blob.into()));
    }

    pub(crate) fn clear() {
        TARGET_BLOB.with(|slot| *slot.borrow_mut() = None);
    }

    pub(in crate::driver::file::task_bundle::artifact_blob) fn take_for(
        blob: &str,
    ) -> Option<BlobReadError> {
        TARGET_BLOB.with(|slot| {
            let mut guard = slot.borrow_mut();
            if guard.as_deref() == Some(blob) {
                *guard = None;
                Some(OrbitError::Io(format!("injected transient read error for '{blob}'")).into())
            } else {
                None
            }
        })
    }
}
