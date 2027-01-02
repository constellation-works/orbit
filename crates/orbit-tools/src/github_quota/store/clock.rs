//! The deadline clock's refusal seams. Test fixtures only (`test-support`).

/// A deadline clock a fixture can advance while a record's refusal is being
/// evaluated, the instant between the record lock and the deadline check.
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

use std::time::Duration;

/// Make this thread's next refusal evaluation advance the admission deadline
/// clock by `by` for the rest of the thread, so a request deadline crosses
/// during that evaluation. Test fixtures only.
pub fn advance_deadline_clock_at_next_refusal(by: Duration) {
    refusal_clock::arm(by);
}

/// Make this thread's next refusal, once its decision is published and before
/// its caller delivers it, advance the admission deadline clock by `by` for the
/// rest of the thread, so a request deadline crosses after the quota decision.
/// Test fixtures only.
pub fn advance_deadline_clock_after_next_refusal_decision(by: Duration) {
    refusal_clock::arm_after_decision(by);
}
