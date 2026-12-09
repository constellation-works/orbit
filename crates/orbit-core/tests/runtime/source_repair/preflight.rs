//! Lifecycle refusal must precede durable source-repair admission.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_engine::RunLifecycle;

use super::*;

const PLACEHOLDER: &str = "To be authored by executing agent at start time.";

fn set_plan(f: &Fixture, plan: &str) {
    task::update_task_with_identity(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            plan: Some(plan.into()),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
}

fn snapshot(f: &Fixture) -> Value {
    json!({"task":task::get_task(f.runtime.stored(), &f.task).unwrap(),
        "history":task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        "runs":orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline").unwrap(),
        "source":
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap(),
        "refs":git(&f.repo, &["ls-remote", "origin"])})
}

fn invalid_plans_refuse_before_any_admission_effect() {
    for status in [TaskStatus::Blocked, TaskStatus::Review] {
        for plan in ["", PLACEHOLDER] {
            let (f, _, _) = super::inline_publication::supported_incident();
            orbit_core::test_support::EngineHost::new(&f.runtime)
                .apply_task_automation_update(
                    &f.task,
                    TaskAutomationUpdate {
                        status: Some(status),
                        ..Default::default()
                    },
                )
                .unwrap();
            set_plan(&f, plan);
            let request = super::inline_publication::rework(&f);
            let before = snapshot(&f);
            let error = orbit_core::adapter::tool_execution::run_tool_as_human(
                &f.runtime,
                "orbit.workflow.run.resume",
                request,
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("non-empty execution plan"),
                "{status}, {plan:?}: {error}"
            );
            assert_eq!(
                snapshot(&f),
                before,
                "plan refusal must not reserve, charge, readmit, link, submit or change source"
            );
        }
    }
}

crate::scenario_table!(
    source_repair_preflight_scenarios,
    invalid_plans_refuse_before_any_admission_effect
);
