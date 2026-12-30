//! Monotonic time for the continuation budget, with a scoped test clock.

#[cfg(feature = "test-support")]
mod fixture {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Instant;

    type Clock = Rc<dyn Fn() -> Instant>;

    thread_local! {
        static CLOCK: RefCell<Option<Clock>> = const { RefCell::new(None) };
    }

    struct Restore(Option<Clock>);

    impl Drop for Restore {
        fn drop(&mut self) {
            CLOCK.with(|slot| slot.replace(self.0.take()));
        }
    }

    /// Replace the continuation budget's clock on this thread for `run`.
    pub fn with_cli_continuation_clock<T>(
        clock: impl Fn() -> Instant + 'static,
        run: impl FnOnce() -> T,
    ) -> T {
        let _restore = Restore(CLOCK.with(|slot| slot.replace(Some(Rc::new(clock)))));
        run()
    }

    pub(super) fn now() -> Option<Instant> {
        CLOCK
            .with(|slot| slot.borrow().clone())
            .map(|clock| clock())
    }
}

use std::time::Instant;

#[cfg(feature = "test-support")]
pub use fixture::with_cli_continuation_clock;

pub(super) fn now() -> Instant {
    #[cfg(feature = "test-support")]
    if let Some(now) = fixture::now() {
        return now;
    }
    Instant::now()
}
