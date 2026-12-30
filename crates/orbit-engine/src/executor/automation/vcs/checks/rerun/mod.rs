//! Shared first-failure planner; never reduce mixed jobs to a retry permission.
//!
//! [`plan`] plans and admits the failed-jobs retry, [`send`] sends a reserved
//! retry and records its history, [`classification`] holds the unchanged-head
//! classification and no-edit repair reruns, and [`conclusion`] recognizes
//! cancelled and timed-out jobs and failures that only awaited those jobs.

mod classification;
mod conclusion;
mod plan;
mod send;
mod step;
mod unreadable_log;

pub(in crate::executor::automation::vcs) use classification::{
    RerunLanding, request_no_edit_repair_rerun,
};
pub(super) use classification::{
    pending_classification_send_failure, request_classification_rerun,
};
pub(in crate::executor::automation::vcs) use plan::{CiRerunPlanInputs, plan_ci_rerun};
pub(super) use send::infrastructure_backoff;
pub(in crate::executor::automation::vcs) use step::CiRerunStep;
