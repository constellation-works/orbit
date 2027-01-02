//! Guarded desktop authoring and evidence-bound review.

mod authorization;
mod execution;
mod review;
mod snapshot;
mod validation;
mod write;

pub(crate) use execution::{
    HandoffPullRequest, desktop_foreign_execution, observe_handoff_pull_request,
    observe_pull_request_status, observe_pull_request_status_with_base_tip, pull_number,
    pull_request_unreadable, read_pull_request_status,
};
pub use snapshot::desktop_task_snapshot;
pub(crate) use snapshot::desktop_task_snapshot_page;
pub(crate) use validation::{bounded_text, criteria};
pub use write::desktop_task_write;

#[cfg(test)]
mod tests;
