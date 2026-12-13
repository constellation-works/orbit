//! One unreadable task history must not abort the baseline-hold tick.

use orbit_engine::RunLifecycle;
use orbit_engine::baseline_red_hold_update;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{
    BASELINE_RED_HOLD_VERDICT_EVENT, BaselineRedFailures, BaselineRedHold,
};
use std::time::{Duration, Instant};

use super::task::{enter_isolated_child, test_runtime};
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::app::task::TaskAddParams;
use crate::app::task::baseline_hold::FAIL_BASELINE_HOLD_HISTORY;

fn hold(run_id: &str) -> BaselineRedHold {
    BaselineRedHold {
        base_ref: String::new(),
        base_sha: "a".repeat(40),
        command: "true".into(),
        run_id: run_id.into(),
        selection: None,
        failures: BaselineRedFailures::default(),
    }
}

#[test]
fn one_unreadable_history_does_not_abort_the_baseline_hold_tick() {
    if !enter_isolated_child(
        module_path!(),
        "one_unreadable_history_does_not_abort_the_baseline_hold_tick",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let mut held = Vec::new();
    for index in 0..2 {
        let task = task::add_task(
            runtime.run(),
            TaskAddParams {
                title: format!("Held task {index}"),
                description: "A task under a baseline hold.".into(),
                acceptance_criteria: vec!["The hold is judged.".into()],
                ..Default::default()
            },
        )
        .expect("add task");
        RunLifecycle::apply_task_automation_update(
            &runtime.run().engine_host(),
            &task.id,
            baseline_red_hold_update("task_pr_pipeline", &hold(&format!("jrun-hold-{index}"))),
        )
        .expect("record the hold");
        assert_eq!(
            task::get_task(runtime.stored(), &task.id)
                .expect("task")
                .status,
            TaskStatus::Backlog
        );
        held.push(task.id);
        std::thread::sleep(Duration::from_millis(5));
    }

    let listed = task::list_tasks_filtered(
        runtime.stored(),
        Some(TaskStatus::Backlog),
        None,
        None,
        None,
        None,
        None,
    )
    .expect("backlog");
    assert_eq!(listed.len(), 2, "{listed:?}");
    let unreadable = listed[0].id.clone();
    let readable = listed[1].id.clone();
    assert!(held.contains(&unreadable) && held.contains(&readable));

    FAIL_BASELINE_HOLD_HISTORY.with(|fail| *fail.borrow_mut() = Some(unreadable.clone()));
    let refresh =
        task::run_baseline_hold_tick(runtime.run(), Instant::now() + Duration::from_secs(60))
            .expect("one unreadable history does not fail the tick");
    assert!(
        refresh.held.contains(&readable),
        "the later hold is still judged: {refresh:?}"
    );
    assert!(
        !refresh.held.contains(&unreadable),
        "the unreadable task is skipped, not failed: {refresh:?}"
    );

    let judged = task::get_task_history(runtime.stored(), &readable).expect("readable history");
    assert!(
        judged
            .iter()
            .any(|entry| entry.event == BASELINE_RED_HOLD_VERDICT_EVENT),
        "the readable hold records a verdict: {judged:?}"
    );
    let skipped = task::get_task_history(runtime.stored(), &unreadable)
        .expect("the history is readable outside the seam");
    assert!(
        skipped
            .iter()
            .all(|entry| entry.event != BASELINE_RED_HOLD_VERDICT_EVENT),
        "the unreadable task gets no verdict from the aborted read: {skipped:?}"
    );
}
