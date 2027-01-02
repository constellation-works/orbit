//! Drain-scoped promotion authority for `orbit run auto --approve-proposed`.
//!
//! A drain started with `approve_proposed` pilots the qualifying `proposed`
//! tasks it selected and hands this boundary its own run ID as the authority
//! record. The record is verified rather than trusted: the named run must be
//! a live auto drain started with the flag, and it must have dispatched the
//! very pilot run applying the results. A task that then passes the shared
//! promotion findings is approved through the ordinary approve transition,
//! with a note naming the drain; any other task stays `proposed` and its pilot
//! history entry records the hold as its typed decision, so the next pass does
//! not pilot it again until the task changes. The approval rechecks the opt-out tag and the
//! pilot-assessed material under the task lock it writes under, so an operator
//! edit racing the drain is never approved over.
//!
//! A `verified_no_diff` assessment of a task not tagged `no-diff-expected`
//! holds it as `pilot_verified_no_diff`, ahead of the readiness gaps its
//! empty selectors leave; the apply step then closes it when it qualifies.
//! A `finding_invalid` assessment holds it as `finding_invalid` ahead of
//! every other finding; the apply step then rejects it.

mod approve;
mod reuse;

pub(super) use approve::{
    Approval, DrainAdmissionDecision, DrainAdmissionTask, DrainAuthority, PromotionPolicy, approve,
    assess_drain_admission, drain_admission_hold_decision,
};
pub(crate) use approve::{
    ExplicitAssessmentReuse, approval_note, approval_readiness_gap, approved_by_drain,
    dispatched_child_pilot, drain_dispatched_pilot, held_classification, live_approving_drain,
    live_execution_claim_tasks,
};
pub(super) use reuse::classify_reuse;
pub(crate) use reuse::{
    classify_explicit_assessment_reuse, promote_reusable_assessment, reused_assessment_exclusion,
};

/// A test seam just before the drain's approval takes its locks, standing in
/// for a writer that wins the race to them.
#[cfg(test)]
pub(super) mod approval_hook {
    use std::cell::RefCell;

    use crate::runtime::Run;

    pub(in crate::app::task::pilot) type Hook = Box<dyn FnMut(&Run, &str)>;

    thread_local! {
        static BEFORE_LOCK: RefCell<Option<Hook>> = RefCell::new(None);
    }

    pub(in crate::app::task::pilot) fn set_before_lock(hook: Option<Hook>) {
        BEFORE_LOCK.with(|slot| *slot.borrow_mut() = hook);
    }

    pub(super) fn before_lock(runtime: &Run, task_id: &str) {
        BEFORE_LOCK.with(|slot| {
            if let Some(hook) = slot.borrow_mut().as_mut() {
                hook(runtime, task_id);
            }
        });
    }
}
