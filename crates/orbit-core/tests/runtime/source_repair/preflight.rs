//! Lifecycle refusal must precede durable source-repair admission.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_engine::RunLifecycle;
use orbit_store::contract::TaskDocumentUpdateParams;

use super::*;

const CREW_SOURCE: &str = "FIXTURE_REPAIR_CREW_UNSET_SOURCE";

const PLACEHOLDER: &str = "To be authored by executing agent at start time.";

fn set_plan(f: &Fixture, plan: &str) {
    task::update_task_with_identity(
        f.runtime.run(),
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
        "runs":orbit_core::app::run::job_history(f.runtime.run(), "task_pr_pipeline").unwrap(),
        "source":
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap(),
        "refs":git(&f.repo, &["ls-remote", "origin"])})
}

fn invalid_plans_refuse_before_any_admission_effect() {
    for status in [TaskStatus::Blocked, TaskStatus::Review] {
        for plan in ["", PLACEHOLDER] {
            let (f, _, _) = super::inline_publication::supported_incident();
            orbit_core::test_support::EngineHost::new(f.runtime.run())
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
                f.runtime.run(),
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

fn unset_crew_source_refuses_before_any_admission_effect() {
    let (mut f, _, _) = super::inline_publication::supported_incident();
    f.set_crew_env(&format!("FIXTURE_CREW_TOKEN={CREW_SOURCE}"));
    let request = super::inline_publication::rework(&f);
    let before = snapshot(&f);
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        f.runtime.run(),
        "orbit.workflow.run.resume",
        request.clone(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("crew `fixture`") && error.contains(CREW_SOURCE),
        "{error}"
    );
    assert!(
        !error.contains("fixture-secret-never-print"),
        "names only: {error}"
    );
    assert_eq!(
        snapshot(&f),
        before,
        "a crew that cannot start must not reserve, charge, readmit, link, submit or change source"
    );
    // The same request is admitted once its source is held.
    f.runtime
        .apply_child_env_defaults(&[(CREW_SOURCE.into(), "fixture-secret-never-print".into())]);
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        f.runtime.run(),
        "orbit.workflow.run.resume",
        request,
    )
    .unwrap();
    assert_eq!(admitted["completion"], "review", "{admitted}");
}

fn mixed_crew_pool_refuses_before_any_admission_effect() {
    let (mut f, _, _) = super::inline_publication::supported_incident();
    let config = f.repo.join(".orbit/config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    let pool = "[workflow]\nmedium_complexity_crews = [\"fixture\", \"ready\"]\n";
    std::fs::write(
        &config,
        format!(
            "{}\n[crews.ready]\nprovider = \"codex\"\nmodel = \"ready-model\"\nbackend = \"cli\"\n",
            text.replacen("[workflow]\n", pool, 1)
        ),
    )
    .unwrap();
    f.set_crew_env(&format!("FIXTURE_CREW_TOKEN={CREW_SOURCE}"));
    f.runtime
        .stores()
        .task_documents()
        .update_task_document(
            &f.task,
            TaskDocumentUpdateParams {
                actor: "system".into(),
                crew: Some(None),
                crew_source: Some(None),
                complexity: Some(orbit_types::task::TaskComplexity::Medium),
                ..Default::default()
            },
        )
        .unwrap();
    let request = super::inline_publication::rework(&f);
    let before = snapshot(&f);
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        f.runtime.run(),
        "orbit.workflow.run.resume",
        request,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("crew `fixture`") && error.contains(CREW_SOURCE),
        "{error}"
    );
    assert_eq!(
        snapshot(&f),
        before,
        "mixed pool refusal must precede reservation, charge and readmission"
    );
}

crate::scenario_table!(
    source_repair_preflight_scenarios,
    invalid_plans_refuse_before_any_admission_effect,
    unset_crew_source_refuses_before_any_admission_effect,
    mixed_crew_pool_refuses_before_any_admission_effect
);
