use orbit_common::OrbitError;
use std::cell::RefCell;

type Failure = Box<dyn FnOnce() -> OrbitError>;

type Checkpoint = Box<dyn FnOnce(&[(String, String)])>;

thread_local! {
    static HOOK: RefCell<Option<Failure>> = RefCell::new(None);
    static CHECKPOINT: RefCell<Option<Checkpoint>> = RefCell::new(None);
}

pub(super) fn after_forecast(reserved: &[(String, String)]) {
    if let Some(checkpoint) = CHECKPOINT.with(|slot| slot.borrow_mut().take()) {
        checkpoint(reserved);
    }
}

/// Run an operation with a one-shot checkpoint after forecast reservation and
/// before the owner-wave section reads its current claims.
pub fn with_post_forecast_checkpoint<T>(
    checkpoint: impl FnOnce(&[(String, String)]) + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            CHECKPOINT.with(|slot| *slot.borrow_mut() = None);
        }
    }
    CHECKPOINT.with(|slot| *slot.borrow_mut() = Some(Box::new(checkpoint)));
    let _guard = Clear;
    operation()
}

pub(super) fn take() -> Option<OrbitError> {
    HOOK.with(|slot| slot.borrow_mut().take())
        .map(|fail| fail())
}

/// Run `operation` with the first admission-reservation release a drain
/// pass attempts on this thread failing with `fail()`.
pub fn with_reservation_release_failure<T>(
    fail: impl FnOnce() -> OrbitError + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            HOOK.with(|slot| *slot.borrow_mut() = None);
        }
    }
    HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(fail)));
    let _guard = Clear;
    operation()
}
