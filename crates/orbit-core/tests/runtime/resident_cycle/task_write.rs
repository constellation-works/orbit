//! What a cycle's own task update may change.

use chrono::Utc;
use orbit_core::app::task;
use serde_json::json;

use super::fixture;

/// A cycle comments on a task it watches. The choice to skip that task's
/// review stays an operator's, whatever the host that answers the cycle may do.
#[test]
fn a_cycle_updates_a_task_without_an_operators_tags() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::task_write::a_cycle_updates_a_task_without_an_operators_tags",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Reconcile the totals");
    let mandate = fx.mandate(&watched);
    let run = fx.cycle_run(&mandate, "resident-cycle-task-write");
    fx.begin_cycle(&run, Utc::now());

    fx.as_brokered_shipped_cycle(&mandate, &run, || {
        let comment = json!({"id": watched, "comment": "Seen this cycle."});
        fx.agent_call("orbit.task.update", comment)
            .expect("a cycle comments on a watched task");
        let tags = json!({"id": watched, "tags": ["skip-review"]});
        fx.agent_call("orbit.task.update", tags)
            .expect_err("a cycle does not skip a review");
    });

    let stored = fx.runtime.stored();
    let task = task::get_task(stored, &watched).unwrap();
    assert!(!task.tags.iter().any(|tag| tag == "skip-review"));
    let comments = task::get_task_comments(stored, &watched).unwrap();
    assert!(
        comments
            .iter()
            .any(|comment| comment.message == "Seen this cycle.")
    );
}
