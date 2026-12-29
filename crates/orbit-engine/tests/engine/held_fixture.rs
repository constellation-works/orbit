//! One task record with and without a hold, for the merge paths that ask.

use orbit_types::task::{Task, TaskHold};
use serde_json::json;

pub(crate) fn hold() -> TaskHold {
    TaskHold {
        reason: "Wait for the release".into(),
        until: "the release is out".into(),
        set_by: "orbit-lt".into(),
        set_at: chrono::Utc::now(),
    }
}

pub(crate) fn task(id: &str, held: bool) -> Task {
    let mut task: Task = serde_json::from_value(json!({
        "id": id,
        "title": "Fixture",
        "description": "Fixture",
        "status": "review",
        "priority": "medium",
        "task_type": "bug",
        "context_files": [],
        "created_at": chrono::Utc::now(),
        "updated_at": chrono::Utc::now(),
    }))
    .expect("fixture task");
    task.hold = held.then(hold);
    task
}
