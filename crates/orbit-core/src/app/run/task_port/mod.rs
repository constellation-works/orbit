//! Job dispatch's side of the task-owned job ports [ORB-17936], and the run
//! facts a task page shows: delivery attention, the run's stage and worktree,
//! and why a task is stuck.
//!
//! [`TaskPort`] implements the crew-pool, publication, run-read and dispatch
//! ports that `task` owns; each lives in its own child module, bound in
//! `app::port`.

mod crew;
mod delivery_attention;
mod dispatch;
mod publication;
mod run_read;
mod run_stage;
mod run_worktree;
mod why_stuck;

use crate::runtime::Run;

pub(in crate::app::run) use delivery_attention::active_review_deliveries;
#[cfg(test)]
pub(in crate::app::run) use delivery_attention::delivery_attention_value;
pub use delivery_attention::{
    DeliveryHold, DeliveryHoldReadError, delivery_attention, delivery_attention_map,
};
pub(crate) use delivery_attention::{
    LANDING_REVIEW_SETTLE_STEP, ReviewDeliverySource, StalledReviewDelivery, delivery_hold,
    landing_review_gate_facts, latest_delivery_holds, newest_delivery_run,
    newest_single_task_delivery_run, stalled_review_deliveries,
};
pub(crate) use run_stage::job_run_stage;
pub(crate) use run_worktree::{job_run_worktree, local_run_branches, recorded_run_worktree};

#[cfg(feature = "test-support")]
pub use delivery_attention::with_review_read_budget_for_test;

/// Run's implementation of the task-owned job ports.
pub(crate) struct TaskPort<'a>(pub(crate) &'a Run);
