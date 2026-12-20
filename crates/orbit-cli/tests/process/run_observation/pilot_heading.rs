//! The pilot-off readiness heading agrees with the count it names.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_types::task::{TaskComplexity, TaskStatus};

use super::{Fixture, isolated_run_observation};

#[test]
fn pilot_off_heading_matches_unprepared_count() {
    if !isolated_run_observation(
        "run_observation::pilot_heading::pilot_off_heading_matches_unprepared_count",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    let runtime = fixture.registered_runtime();
    let add_backlog = |title: &str| {
        task::add_task(
            &runtime,
            TaskAddParams {
                title: title.into(),
                acceptance_criteria: vec!["Observable".into()],
                complexity: TaskComplexity::Medium,
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap();
    };

    let zero = fixture.text(&["run", "readiness"]);
    assert!(
        zero.contains("applies to 0 unprepared backlog tasks now:"),
        "zero stays plural: {zero}"
    );

    add_backlog("Unprepared one");
    let one = fixture.text(&["run", "readiness"]);
    assert!(
        one.contains("applies to 1 unprepared backlog task now:"),
        "one is singular: {one}"
    );
    assert!(
        !one.contains("applies to 1 unprepared backlog tasks now:"),
        "one is not plural: {one}"
    );

    add_backlog("Unprepared two");
    let two = fixture.text(&["run", "readiness"]);
    assert!(
        two.contains("applies to 2 unprepared backlog tasks now:"),
        "two stays plural: {two}"
    );
}
