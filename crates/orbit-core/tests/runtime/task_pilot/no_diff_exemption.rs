//! A task tagged `no-diff-expected`, `no-diff-needed` or `no-pilot` is not
//! piloted by any run started for it, unless an operator forces one, and
//! gaining a no-diff tag clears the pilot hold and warning it carried.

use orbit_common::TaskPilotRefusalCode;
use orbit_core::app::run::{TaskPilotRefusal, TaskPilotSubmitError};
use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_types::workflow::JobRunTrigger;

use super::admission::{assert_admission, assess_disposition, hu, task_at_status, to_backlog};
use super::freshness::apply_explicit_pilot_assessment;
use super::*;

const EXEMPT_TAGS: [&str; 3] = ["no-diff-expected", "no-diff-needed", "no-pilot"];

fn tag(workspace: &Workspace, task: &Task, tag: &str) {
    task::update_task_as_human(
        workspace.runtime.run(),
        &task.id,
        TaskUpdateParams {
            tags: Some(vec![tag.into()]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
}

fn pilot_runs(workspace: &Workspace) -> usize {
    workspace
        .jobs
        .list_job_runs("task_pilot_pipeline")
        .unwrap()
        .len()
}

fn prepare_explicit(workspace: &Workspace, task: &Task, force: bool) -> Value {
    let mut input = json!({
        "task_ids": [task.id], "workspace_path": workspace.repo, "base_branch": "main",
    });
    if force {
        input["force_no_diff"] = json!(true);
    }
    workspace.action("prepare_task_pilot", input)
}

/// An explicit selection, which a claimed edit-triggered member also is,
/// skips the task silently; only the operator's force pilots it.
fn explicit_preparation_skips_exempt_tasks_unless_forced() {
    for exempt in EXEMPT_TAGS {
        let workspace = Workspace::new();
        let task = workspace.task("exempt from the pilot");
        tag(&workspace, &task, exempt);

        let skipped = prepare_explicit(&workspace, &task, false);
        assert_eq!(skipped["task_ids"], json!([]), "{exempt}: {skipped}");
        assert_eq!(
            skipped["excluded"],
            json!([{"task_id": task.id, "reason": "no_diff_task"}]),
            "{exempt}: {skipped}"
        );

        let forced = prepare_explicit(&workspace, &task, true);
        assert_eq!(forced["task_ids"], json!([task.id]), "{exempt}: {forced}");
    }
}

/// The routine starts no pilot for an edited exempt task, while the same
/// edit to an untagged task does.
fn editing_an_exempt_task_starts_no_pilot() {
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exec sleep 30"]);
    let routine = pilot_routine();
    for exempt in ["none", "no-diff-expected", "no-diff-needed", "no-pilot"] {
        let workspace = Workspace::new();
        workspace.install_pilot_job();
        let task = workspace.task("edited requirements");
        apply_explicit_pilot_assessment(&workspace, &task, false);
        if exempt != "none" {
            tag(&workspace, &task, exempt);
        }
        let now = Utc::now();
        evaluate_routine(workspace.runtime.run(), &routine, false, now).unwrap();
        orbit_core::adapter::tool_execution::run_tool(
            workspace.runtime.run(),
            "orbit.task.update",
            json!({"id": task.id, "model": "codex", "description": "Changed requirements."}),
        )
        .unwrap();
        evaluate_routine(workspace.runtime.run(), &routine, false, now).unwrap();
        let due = evaluate_routine(
            workspace.runtime.run(),
            &routine,
            false,
            now + Duration::minutes(11),
        )
        .unwrap();
        let members = due.state.unwrap().members.unwrap();
        if let Some(attempt) = &members.active {
            // Cancel before asserting so a failure leaves nothing running.
            if let Some(run_id) = &attempt.action_id {
                orbit_core::app::run::cancel_job_run(workspace.runtime.run(), run_id).unwrap();
            }
        }
        if exempt == "none" {
            assert!(members.active.is_some(), "the control edit starts a pilot");
            continue;
        }
        assert!(members.active.is_none(), "{exempt}: the routine piloted it");
        assert!(!members.pending.contains_key(&task.id), "{exempt}");
        assert_eq!(pilot_runs(&workspace), 0, "{exempt}");
    }
}

/// The explicit submission refuses with the typed code naming the tag. The
/// operator surface's force and update refusal are covered through the CLI.
fn explicit_submission_refuses_exempt_tasks() {
    for exempt in EXEMPT_TAGS {
        let workspace = Workspace::new();
        workspace.install_pilot_job();
        let task = workspace.task("refused explicit pilot");
        tag(&workspace, &task, exempt);

        let refused = orbit_core::app::run::submit_explicit_task_pilot(
            workspace.runtime.run(),
            &task.id,
            Some("operator"),
            JobRunTrigger::cli(),
        )
        .expect_err("an exempt task is refused");
        match &refused {
            TaskPilotSubmitError::Refused(TaskPilotRefusal::NoDiffTask { task_id, tag }) => {
                assert_eq!((task_id.as_str(), tag.as_str()), (task.id.as_str(), exempt));
            }
            other => panic!("{exempt}: expected the no-diff refusal, got {other}"),
        }
        let expected = format!(
            "{}: task {} is tagged `{exempt}`: no pilot assesses it. An operator can pilot it anyway with `orbit task repilot {} --force`",
            TaskPilotRefusalCode::NoDiffTask,
            task.id,
            task.id
        );
        assert_eq!(
            orbit_common::OrbitError::from(refused).to_string(),
            expected
        );

        assert_eq!(pilot_runs(&workspace), 0, "{exempt}");
    }
}

/// Gaining a no-diff tag drops the hold and the warning the task carried.
fn gaining_a_no_diff_tag_clears_the_pilot_hold_and_warning() {
    let workspace = Workspace::new();
    let task = task_at_status(&workspace, TaskStatus::Proposed);
    assess_disposition(&workspace, &task, None, "host_operational");
    to_backlog(&workspace, &task);
    assert_admission(&workspace, &task, Some("host_operational_handoff"));
    hu(
        &workspace,
        &task,
        TaskUpdateParams {
            tags: Some(vec!["no-diff-expected".into()]),
            ..Default::default()
        },
    );
    assert_admission(&workspace, &task, None);

    let workspace = Workspace::new();
    let task = workspace.task("warned");
    apply_explicit_pilot_assessment(&workspace, &task, true);
    let warnings = |workspace: &Workspace| {
        let task = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
        let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
        orbit_core::app::task::task_pilot_warning_findings(
            workspace.runtime.stored(),
            &task,
            &comments,
            &|_| false,
        )
    };
    assert!(!warnings(&workspace).is_empty());
    tag(&workspace, &task, "no-diff-needed");
    assert!(warnings(&workspace).is_empty());
}

crate::scenario_table!(
    no_diff_exemption_scenarios,
    explicit_preparation_skips_exempt_tasks_unless_forced,
    editing_an_exempt_task_starts_no_pilot,
    explicit_submission_refuses_exempt_tasks,
    gaining_a_no_diff_tag_clears_the_pilot_hold_and_warning
);
