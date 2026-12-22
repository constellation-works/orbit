/// A deadline clock a fixture can advance while a record's refusal is being
/// evaluated, the instant between the record lock and the deadline check.
#[cfg(any(test, feature = "test-support"))]
pub(super) mod refusal_clock {
    use std::cell::Cell;
    use std::time::Duration;

    thread_local! {
        static ADVANCE_AT_REFUSAL: Cell<Option<Duration>> = const { Cell::new(None) };
        static ADVANCE_AFTER_DECISION: Cell<Option<Duration>> = const { Cell::new(None) };
    }

    pub(super) fn arm(by: Duration) {
        crate::gh_budget::set_offset(Duration::ZERO);
        ADVANCE_AT_REFUSAL.set(Some(by));
    }

    pub(super) fn arm_after_decision(by: Duration) {
        crate::gh_budget::set_offset(Duration::ZERO);
        ADVANCE_AFTER_DECISION.set(Some(by));
    }

    pub(in crate::github_quota::store) fn at_refusal_evaluation() {
        if let Some(by) = ADVANCE_AT_REFUSAL.take() {
            crate::gh_budget::set_offset(by);
        }
    }

    pub(in crate::github_quota::store) fn after_refusal_decision() {
        if let Some(by) = ADVANCE_AFTER_DECISION.take() {
            crate::gh_budget::set_offset(by);
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
use std::time::{Duration, Instant};

pub(crate) use crate::gh_budget::{budget_spent, monotonic_now};

/// Advance this thread's admission deadline clock to `deadline`, where a
/// probe the deadline cut short leaves it in production. Test fixtures only:
/// the probe-timeout seam in `request.rs` calls it when it ends a probe early.
#[cfg(any(test, feature = "test-support"))]
pub(in crate::github_quota) fn reach_deadline(deadline: Instant) {
    crate::gh_budget::reach(deadline);
}

/// Make this thread's next refusal evaluation advance the admission deadline
/// clock by `by` for the rest of the thread, so a request deadline crosses
/// during that evaluation. Test fixtures only.
#[cfg(any(test, feature = "test-support"))]
pub fn advance_deadline_clock_at_next_refusal(by: Duration) {
    refusal_clock::arm(by);
}

/// Make this thread's next refusal, once its decision is published and before
/// its caller delivers it, advance the admission deadline clock by `by` for the
/// rest of the thread, so a request deadline crosses after the quota decision.
/// Test fixtures only.
#[cfg(any(test, feature = "test-support"))]
pub fn advance_deadline_clock_after_next_refusal_decision(by: Duration) {
    refusal_clock::arm_after_decision(by);
}

/// Freeze the deadline clock for a scoped deterministic fixture.
#[cfg(any(test, feature = "test-support"))]
pub fn with_fixed_clock<T>(body: impl FnOnce() -> T) -> T {
    crate::gh_budget::with_fixed(body)
}
