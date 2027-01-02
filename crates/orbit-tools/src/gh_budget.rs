//! The request-budget clock `github_auth` and `github_quota` share: a `gh`
//! request's deadline and the monotonic instant it is compared with. A leaf
//! below both modules; it imports `orbit-exec` and `std` only.

#[cfg(any(test, feature = "test-support"))]
mod clock {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    thread_local! {
        pub(super) static OFFSET: Cell<Duration> = const { Cell::new(Duration::ZERO) };
        pub(super) static FIXED: Cell<Option<Instant>> = const { Cell::new(None) };
    }

    pub(super) fn now() -> Instant {
        FIXED.get().unwrap_or_else(|| Instant::now() + OFFSET.get())
    }
}

use orbit_exec::ExecRequest;
use std::time::{Duration, Instant};

/// The instant `request`'s finite timeout budget runs out, counted from
/// `started`; `None` for a request without one. Every wait the guard makes for
/// the request (record locks, the rate-limit probe, the child itself) is cut
/// off at this one instant. A caller that runs the child itself takes the
/// instant before admission and hands it to
/// `observe_gh_result_by_deadline` or `observe_gh_failure_by_deadline`, so the
/// post-child accounting stays inside the same budget.
pub fn gh_request_deadline(request: &ExecRequest, started: Instant) -> Option<Instant> {
    request
        .timeout_ms
        .and_then(|budget_ms| started.checked_add(Duration::from_millis(budget_ms)))
}

/// The monotonic instant admission and the request-budget checks compare with a
/// request's deadline.
pub(crate) fn monotonic_now() -> Instant {
    #[cfg(any(test, feature = "test-support"))]
    return clock::now();
    #[cfg(not(any(test, feature = "test-support")))]
    Instant::now()
}

/// Whether less than one whole millisecond of the budget ending at `deadline`
/// remains: the point where a caller's floored remaining budget reads zero and
/// it returns its timeout instead of spawning.
pub(crate) fn budget_spent(deadline: Instant) -> bool {
    deadline.saturating_duration_since(monotonic_now()) < Duration::from_millis(1)
}

/// Set this thread's clock offset to `by`. Test fixtures only.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn set_offset(by: Duration) {
    clock::OFFSET.set(by);
}

/// Freeze this thread's clock for `body`, a scoped deterministic fixture. Test
/// fixtures only.
#[cfg(any(test, feature = "test-support"))]
pub fn with_fixed_clock<T>(body: impl FnOnce() -> T) -> T {
    struct Reset(Option<Instant>);
    impl Drop for Reset {
        fn drop(&mut self) {
            clock::FIXED.set(self.0);
        }
    }
    let _reset = Reset(clock::FIXED.replace(Some(Instant::now())));
    body()
}

/// Advance this thread's clock to at least `deadline`, never back: where a
/// probe the deadline cut short leaves it in production. Test fixtures only.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reach(deadline: Instant) {
    if clock::FIXED.get().is_some() {
        clock::FIXED.set(Some(deadline));
        return;
    }
    let behind = deadline.saturating_duration_since(Instant::now());
    if behind > clock::OFFSET.get() {
        clock::OFFSET.set(behind);
    }
}
