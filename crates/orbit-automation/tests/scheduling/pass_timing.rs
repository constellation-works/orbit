//! The timing line of a sweep pass: its size bound and what it folds away.

use orbit_automation::routines::sweep::{
    PassTimer, PassTiming, SlowestStep, SlowestWorkspace, StepTiming, SweepStep,
};

#[test]
fn line_with_every_step_and_long_names_stays_under_one_kilobyte() {
    // Far past the five-minute deadline, so no real pass prints wider numbers.
    let ms = 9_999_900;
    let name = "é".repeat(200);
    let timing = PassTiming {
        wall_ms: ms,
        cpu_ms: ms,
        lock_wait_ms: ms,
        lock_records_ms: ms,
        deferred_workspaces: 9_999,
        slowest_workspace: Some(SlowestWorkspace {
            workspace: name.clone(),
            wall_ms: ms,
        }),
        slowest_step: Some(SlowestStep {
            step: SweepStep::BlockedRecovery.name(),
            workspace: Some(name),
            wall_ms: ms,
        }),
        steps: SweepStep::ALL
            .iter()
            .map(|step| step.name())
            .chain(["other"])
            .map(|step| StepTiming {
                step,
                wall_ms: ms,
                cpu_ms: ms,
            })
            .collect(),
    };

    let line = timing.to_string();
    assert!(line.len() < 1024, "{} bytes: {line}", line.len());
    assert!(!line.contains('\n'), "{line}");
    for step in SweepStep::ALL {
        assert!(line.contains(step.name()), "{line}");
    }
}

#[test]
fn short_steps_add_up_as_other_and_still_name_the_slowest_workspace() {
    let mut timer = PassTimer::start();
    timer.time(SweepStep::Discovery, None, || {});
    timer.time(SweepStep::AutoTasks, Some("alpha"), || {});

    let timing = timer.timing(0);

    let steps: Vec<&str> = timing.steps.iter().map(|step| step.step).collect();
    assert_eq!(steps, ["other"]);
    assert_eq!(
        timing.slowest_workspace.map(|slowest| slowest.workspace),
        Some("alpha".to_string())
    );
}
