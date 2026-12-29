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

/// What the last read before a merge finds after everything else was judged.
#[derive(Clone, Copy, Debug)]
pub(crate) enum LastRead {
    Held,
    Unreadable,
}

impl LastRead {
    pub(crate) const ALL: [Self; 2] = [Self::Held, Self::Unreadable];
}

/// `text` carries nothing of [`hold`], which can name private reasons.
pub(crate) fn assert_no_hold_text(what: &str, text: &str) {
    let hold = hold();
    for private in [&hold.reason, &hold.until] {
        assert!(!text.contains(private.as_str()), "{what}: {text}");
    }
}
