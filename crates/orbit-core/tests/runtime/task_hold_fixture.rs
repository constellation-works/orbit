//! Set and release a task's hold as a person does.

use orbit_core::app::task::{self, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_types::task::{TaskHoldInput, TaskHoldText};

pub(crate) fn set(runtime: &Run, task: &str) {
    write(
        runtime,
        task,
        TaskHoldInput::Set(TaskHoldText {
            reason: "Wait for the vendor".into(),
            until: "Release is confirmed".into(),
        }),
    );
}

pub(crate) fn release(runtime: &Run, task: &str) {
    write(runtime, task, TaskHoldInput::Release);
}

fn write(runtime: &Run, task: &str, hold: TaskHoldInput) {
    let params = TaskUpdateParams {
        hold: Some(hold),
        ..Default::default()
    };
    task::update_task_as_human(runtime, task, params, "human:fixture".into()).unwrap();
}
