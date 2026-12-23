//! A reserved call's commits to the task registry: task creation commits at
//! its registration, and that commit stands or falls with its step.

use rusqlite::Connection;

use super::v2::{TaskStatus, TempDir, create_params, store};
use crate::AuditStepScope;
use crate::repository::task_index::task_registry_path;

const CALL: &str = "exec-registry-call";

#[test]
fn a_task_registration_whose_step_cannot_be_written_is_refused() {
    let temp = TempDir::new().expect("temp dir");
    let tasks = store(&temp);
    Connection::open(task_registry_path(temp.path()))
        .expect("open registry")
        .execute_batch(
            "CREATE TRIGGER refuse_registration_step BEFORE INSERT ON audit_steps
             WHEN NEW.code_path LIKE '%task_index/binding.rs%'
             BEGIN SELECT RAISE(ABORT, 'registration step refused'); END;",
        )
        .expect("refuse the registration's step");

    let error = {
        let _call = AuditStepScope::record_for(CALL);
        tasks
            .create_task(create_params("Unrecorded", TaskStatus::Backlog))
            .expect_err("a creation whose commit cannot be recorded is refused")
    };
    assert!(
        error.to_string().contains("registration step refused"),
        "{error}"
    );
    assert!(
        tasks
            .list_tasks_bare()
            .expect("list tasks")
            .iter()
            .all(|task| task.title != "Unrecorded"),
        "the task was never registered"
    );
    let steps = tasks.registry_audit_steps(CALL).expect("registry steps");
    assert!(
        steps
            .iter()
            .all(|step| !step.code_path.contains("task_index/binding.rs")),
        "no registration step without its registration: {steps:?}"
    );
    assert!(
        steps
            .iter()
            .any(|step| step.code_path.contains("task_index/allocator.rs")),
        "the id the call took is one of its steps: {steps:?}"
    );
}
