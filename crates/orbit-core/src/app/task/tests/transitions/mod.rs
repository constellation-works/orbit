//! Human task transitions and deletion guard against stale status reads.

mod approve;
mod reject;

use orbit_types::task::TaskStatus;

use super::task::{enter_isolated_child, test_runtime};
use crate::app::task;
use crate::app::task::{TaskAddParams, TaskUpdateParams};

pub(super) fn add_task(runtime: &crate::runtime::Run, title: &str) -> orbit_types::task::Task {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.to_string(),
            description: "Exercise transition compare-and-set behavior.".to_string(),
            acceptance_criteria: vec![
                "The transition must not overwrite a newer status.".to_string(),
            ],
            plan: "Use the transition lock.".to_string(),
            ..Default::default()
        },
    )
    .expect("add task")
}

pub(super) fn set_status(runtime: &crate::runtime::Run, id: &str, status: TaskStatus) {
    task::update_task(
        runtime,
        id,
        TaskUpdateParams {
            status: Some(status),
            ..Default::default()
        },
    )
    .expect("set status through the store");
}

pub(super) fn with_changed_status(runtime: &crate::runtime::Run, id: &str, test: impl FnOnce()) {
    runtime
        .stored()
        .set_transition_read_hook_status(Some(id), Some(TaskStatus::Rejected));
    test();
    runtime.stored().set_transition_read_hook_status(None, None);
}
