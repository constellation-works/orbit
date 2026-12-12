//! Experiment lifecycle: enrollment, start gating, reweight events, and dashboard
//! authorization.
//!
//! Admissions enroll once under stale or disabled config and keep sticky rows
//! when disabled; a population miss stays final across retries. Start refuses
//! on disabled config or a legacy step-local primary and accepts once enabled.
//! Reweight events distinguish weight edits from arm retirement, and dashboard
//! writes refuse a non-operator session with a denied row.

mod admission;

use orbit_common::OrbitError;
use orbit_core::app::experiment::{
    self, ExperimentActor, ExperimentChange, ExperimentDefinitionInput,
};
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::OrbitRuntime;
use orbit_types::task::{TaskComplexity, TaskStatus, TaskType};
use serde_json::json;

#[test]
fn disabled_and_stale_admissions_enroll_once_experiments_run() {
    if !super::dispatch_admission::isolated(
        "experiment_lifecycle::disabled_and_stale_admissions_enroll_once_experiments_run",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let config_path = workspace.join("config.toml");
    std::fs::write(
        &config_path,
        "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n[experiments]\nenabled = false\n",
    )
    .unwrap();
    let job_path = capture_job(root.path());

    // This runtime keeps the disabled settings snapshot after the config is
    // enabled below, just like a long-lived drain process.
    let stale_runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let disabled_task = task::add_task(
        stale_runtime.run(),
        TaskAddParams {
            title: "Task admitted while experiments are disabled".into(),
            complexity: TaskComplexity::Medium,
            task_type: Some(TaskType::Chore),
            status: Some(TaskStatus::Backlog),
            ..TaskAddParams::default()
        },
    )
    .unwrap();

    let disabled_capture = submit_experiment_capture(&stale_runtime, &job_path, &disabled_task.id);
    assert!(
        disabled_capture["assignments"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    std::fs::write(
        &config_path,
        "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n[experiments]\nenabled = true\n",
    )
    .unwrap();
    let enabled_runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "experiment-lifecycle-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        enabled_runtime.stored(),
        "admission-recovery",
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true },
                { "name": "treatment" }
            ])),
            primary_metric: Some("total_tokens".into()),
            ..ExperimentDefinitionInput::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(
        enabled_runtime.run(),
        &experiment.id,
        ExperimentChange::Start,
        actor,
    )
    .unwrap();

    // The submission uses the runtime created before enabling. It still has
    // the old disabled settings snapshot, yet the disabled admission wrote
    // nothing, so this is the task's first admission and it enrolls.
    let recovered_disabled =
        submit_experiment_capture(&stale_runtime, &job_path, &disabled_task.id);
    assert_eq!(
        recovered_disabled["assignments"].as_array().unwrap().len(),
        1
    );
    // The assigned arm is drawn from the experiment's random salt, so pin the
    // persisted arm to the capture's arm rather than to a specific arm.
    let captured_arm = recovered_disabled["assignments"][0]["arm"].as_str();
    assert!(matches!(captured_arm, Some("control" | "treatment")));
    assert_eq!(
        experiment::task_experiments(stale_runtime.stored(), &disabled_task.id).unwrap()[0]
            .arm
            .as_deref(),
        captured_arm
    );
}

/// [ORB-19423] An enabled first admission that misses every running
/// population is final: tagging the task into a population and retrying must
/// not enroll it, while assignments and surface-conflict exclusions stay put.
#[test]
fn enabled_population_miss_stays_final_across_retries() {
    if !super::dispatch_admission::isolated(
        "experiment_lifecycle::enabled_population_miss_stays_final_across_retries",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n[experiments]\nenabled = true\n",
    )
    .unwrap();
    let job_path = capture_job(root.path());
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "experiment-lifecycle-test".into(),
        reason: None,
    };
    let start = |name: &str, tag: &str, overlay: serde_json::Value| {
        let experiment = experiment::create_experiment(
            runtime.stored(),
            name,
            ExperimentDefinitionInput {
                arms: Some(json!([
                    { "name": "control", "control": true, "overlay": overlay },
                    { "name": "treatment", "overlay": overlay }
                ])),
                population: Some(json!({ "tags_include": [tag] })),
                primary_metric: Some("total_tokens".into()),
                ..ExperimentDefinitionInput::default()
            },
            actor.clone(),
        )
        .unwrap();
        experiment::change_experiment(
            runtime.run(),
            &experiment.id,
            ExperimentChange::Start,
            actor.clone(),
        )
        .unwrap();
        experiment.id
    };
    let tagged = start("tagged", "eligible", json!({}));
    let crew_overlay = json!({ "crew": { "pool": [{ "crew": "sol", "weight": 1 }] } });
    let first_crew = start("crew-first", "contested", crew_overlay.clone());
    let second_crew = start("crew-second", "contested", crew_overlay);
    let add = |title: &str, tags: &[&str]| {
        task::add_task(
            runtime.run(),
            TaskAddParams {
                title: title.into(),
                complexity: TaskComplexity::Medium,
                task_type: Some(TaskType::Chore),
                status: Some(TaskStatus::Backlog),
                tags: tags.iter().map(|tag| tag.to_string()).collect(),
                ..TaskAddParams::default()
            },
        )
        .unwrap()
        .id
    };

    // A task carrying the tag enrolls, so the filter is the only difference.
    let matched = add("Task in the tagged population", &["eligible"]);
    let matched_capture = submit_experiment_capture(&runtime, &job_path, &matched);
    assert_eq!(matched_capture["assignments"][0]["experiment"], tagged);

    let missed = add("Task outside every population", &[]);
    let missed_capture = submit_experiment_capture(&runtime, &job_path, &missed);
    assert!(missed_capture["assignments"].as_array().unwrap().is_empty());
    task::update_task_with_identity(
        runtime.run(),
        &missed,
        TaskUpdateParams {
            tags: Some(vec!["eligible".into()]),
            ..TaskUpdateParams::default()
        },
        None,
        None,
    )
    .unwrap();
    let retried = submit_experiment_capture(&runtime, &job_path, &missed);
    assert!(
        retried["assignments"].as_array().unwrap().is_empty(),
        "a retry after the edit enrolled the task: {retried}"
    );
    assert!(
        experiment::task_experiments(runtime.stored(), &missed)
            .unwrap()
            .is_empty()
    );

    let contested = add("Task in two crew experiments", &["contested"]);
    submit_experiment_capture(&runtime, &job_path, &contested);
    let rows = experiment::task_experiments(runtime.stored(), &contested).unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].experiment, first_crew);
    assert!(rows[0].arm.is_some(), "{rows:?}");
    assert_eq!(rows[1].experiment, second_crew);
    assert_eq!(
        rows[1].exclusion_reason.as_deref(),
        Some("surface_conflict")
    );
    submit_experiment_capture(&runtime, &job_path, &contested);
    let retried_rows = experiment::task_experiments(runtime.stored(), &contested).unwrap();
    assert_eq!(
        (
            retried_rows[0].arm.as_deref(),
            retried_rows[1].exclusion_reason.as_deref()
        ),
        (rows[0].arm.as_deref(), Some("surface_conflict"))
    );
}

#[test]
fn disabled_setting_stops_new_enrollment_but_keeps_sticky_rows() {
    if !super::dispatch_admission::isolated(
        "experiment_lifecycle::disabled_setting_stops_new_enrollment_but_keeps_sticky_rows",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let config_path = workspace.join("config.toml");
    std::fs::write(
        &config_path,
        "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n[experiments]\nenabled = true\n",
    )
    .unwrap();
    let job_path = capture_job(root.path());

    let enabled_runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "experiment-lifecycle-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        enabled_runtime.stored(),
        "disabled-after-start",
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true },
                { "name": "treatment" }
            ])),
            primary_metric: Some("total_tokens".into()),
            ..ExperimentDefinitionInput::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(
        enabled_runtime.run(),
        &experiment.id,
        ExperimentChange::Start,
        actor,
    )
    .unwrap();
    let sticky_task = task::add_task(
        enabled_runtime.run(),
        TaskAddParams {
            title: "Task enrolled while the experiment runs".into(),
            complexity: TaskComplexity::Medium,
            task_type: Some(TaskType::Chore),
            status: Some(TaskStatus::Backlog),
            ..TaskAddParams::default()
        },
    )
    .unwrap();
    let fresh_task = task::add_task(
        enabled_runtime.run(),
        TaskAddParams {
            title: "Task admitted after experiments were disabled".into(),
            complexity: TaskComplexity::Medium,
            task_type: Some(TaskType::Chore),
            status: Some(TaskStatus::Backlog),
            ..TaskAddParams::default()
        },
    )
    .unwrap();

    let sticky_capture = submit_experiment_capture(&enabled_runtime, &job_path, &sticky_task.id);
    assert_eq!(sticky_capture["assignments"].as_array().unwrap().len(), 1);
    let sticky_rows =
        experiment::task_experiments(enabled_runtime.stored(), &sticky_task.id).unwrap();

    // Turn experiments off without pausing the running experiment, then open a
    // fresh runtime that reads the disabled setting.
    std::fs::write(
        &config_path,
        "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n[experiments]\nenabled = false\n",
    )
    .unwrap();
    let disabled_runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();

    let fresh_capture = submit_experiment_capture(&disabled_runtime, &job_path, &fresh_task.id);
    assert!(fresh_capture["assignments"].as_array().unwrap().is_empty());
    assert!(
        experiment::task_experiments(disabled_runtime.stored(), &fresh_task.id)
            .unwrap()
            .is_empty()
    );

    // The sticky assignment is still captured and stored, unchanged.
    let kept_capture = submit_experiment_capture(&disabled_runtime, &job_path, &sticky_task.id);
    assert_eq!(kept_capture["assignments"], sticky_capture["assignments"]);
    assert_eq!(
        experiment::task_experiments(disabled_runtime.stored(), &sticky_task.id).unwrap(),
        sticky_rows
    );
}

#[test]
fn start_refuses_after_experiments_are_disabled_on_an_open_runtime() {
    if !super::dispatch_admission::isolated(
        "experiment_lifecycle::start_refuses_after_experiments_are_disabled_on_an_open_runtime",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let config_path = workspace.join("config.toml");
    std::fs::write(&config_path, "[experiments]\nenabled = true\n").unwrap();
    let actor = ExperimentActor {
        actor: "experiment-lifecycle-test".into(),
        reason: None,
    };

    // This runtime keeps the enabled settings snapshot after the operator
    // disables experiments, just like a long-lived drain process.
    let stale_runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let experiment_id = draft_experiment(&stale_runtime, "disabled-before-start", actor.clone());

    std::fs::write(&config_path, "[experiments]\nenabled = false\n").unwrap();

    let error = experiment::change_experiment(
        stale_runtime.run(),
        &experiment_id,
        ExperimentChange::Start,
        actor,
    )
    .unwrap_err();
    assert!(
        matches!(&error, OrbitError::PolicyDenied(message) if message.contains("experiments.enabled")),
        "start must refuse on the current config, got {error:?}"
    );
    assert_eq!(
        experiment::experiment_view(stale_runtime.stored(), &experiment_id)
            .unwrap()
            .status,
        "draft"
    );
}

#[test]
fn start_accepts_after_experiments_are_enabled_on_an_open_runtime() {
    if !super::dispatch_admission::isolated(
        "experiment_lifecycle::start_accepts_after_experiments_are_enabled_on_an_open_runtime",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let config_path = workspace.join("config.toml");
    std::fs::write(&config_path, "[experiments]\nenabled = false\n").unwrap();
    let actor = ExperimentActor {
        actor: "experiment-lifecycle-test".into(),
        reason: None,
    };

    // This runtime keeps the disabled settings snapshot after the operator
    // enables experiments, so start must read the current config as admission does.
    let stale_runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let experiment_id = draft_experiment(&stale_runtime, "enabled-before-start", actor.clone());

    std::fs::write(&config_path, "[experiments]\nenabled = true\n").unwrap();

    let started = experiment::change_experiment(
        stale_runtime.run(),
        &experiment_id,
        ExperimentChange::Start,
        actor,
    )
    .unwrap();
    assert_eq!(started.status, "running");
}

/// [ORB-20670] A legacy draft whose stored primary metric is step-local is
/// refused at start with the whole-task alternatives, before any enrollment;
/// a draft with a whole-task primary still starts.
#[test]
fn start_refuses_legacy_step_local_primary() {
    if !super::dispatch_admission::isolated(
        "experiment_lifecycle::start_refuses_legacy_step_local_primary",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n[experiments]\nenabled = true\n",
    )
    .unwrap();
    let job_path = capture_job(root.path());
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "experiment-lifecycle-test".into(),
        reason: None,
    };

    // A draft stored before step-local primaries were refused on write.
    let legacy_id = draft_experiment(&runtime, "legacy-step-local", actor.clone());
    runtime
        .sqlite_store()
        .unwrap()
        .connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE experiments SET primary_metric = 'implement_tokens' WHERE id = ?1",
            [&legacy_id],
        )
        .unwrap();

    let error = experiment::change_experiment(
        runtime.run(),
        &legacy_id,
        ExperimentChange::Start,
        actor.clone(),
    )
    .unwrap_err();
    assert!(
        matches!(&error, OrbitError::InvalidInput(message) if message.contains("implement_tokens") && message.contains("step-local") && message.contains("choose a whole-task metric") && message.contains("total_tokens")),
        "start must refuse a step-local stored primary with the whole-task alternatives, got {error:?}"
    );
    let legacy = experiment::experiment_view(runtime.stored(), &legacy_id).unwrap();
    assert_eq!(legacy.status, "draft");
    assert!(
        legacy.events.iter().all(|event| event.kind != "started"),
        "a refused start must not record a start event: {:?}",
        legacy.events
    );

    // The refused start enrolls nothing.
    let task = task::add_task(
        runtime.run(),
        TaskAddParams {
            title: "Task admitted after a refused legacy start".into(),
            complexity: TaskComplexity::Medium,
            task_type: Some(TaskType::Chore),
            status: Some(TaskStatus::Backlog),
            ..TaskAddParams::default()
        },
    )
    .unwrap();
    let capture = submit_experiment_capture(&runtime, &job_path, &task.id);
    assert!(
        capture["assignments"].as_array().unwrap().is_empty(),
        "a refused start enrolled the task: {capture}"
    );
    assert!(
        experiment::task_experiments(runtime.stored(), &task.id)
            .unwrap()
            .is_empty()
    );

    // A draft with a whole-task primary still starts.
    let started = experiment::change_experiment(
        runtime.run(),
        &draft_experiment(&runtime, "whole-task-primary", actor.clone()),
        ExperimentChange::Start,
        actor,
    )
    .unwrap();
    assert_eq!(started.status, "running");
}

fn capture_job(root: &std::path::Path) -> std::path::PathBuf {
    let job_path = root.join("task_local_pipeline.yaml");
    std::fs::write(
        &job_path,
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: task_local_pipeline\nspec:\n  state: enabled\n  steps: []\n",
    )
    .unwrap();
    orbit_core::test_support::install_substitute_pipeline_worker([
        std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        "--list".to_string(),
    ]);
    job_path
}

fn submit_experiment_capture(
    runtime: &OrbitRuntime,
    job_path: &std::path::Path,
    task_id: &str,
) -> serde_json::Value {
    let submitted = orbit_core::app::run::submit_job_run(
        runtime.run(),
        job_path.to_str().unwrap(),
        json!({ "task_id": task_id, "crew": "sol" }),
        Some("experiment-lifecycle-test"),
    )
    .unwrap();
    let run =
        orbit_core::app::run::show_job_run_observed(runtime.stored(), &submitted.run_id).unwrap();
    run.input.unwrap()["experiment_capture"].clone()
}

#[test]
fn reweight_events_classify_weight_edits_separately_from_retirements() {
    if !super::dispatch_admission::isolated(
        "experiment_lifecycle::reweight_events_classify_weight_edits_separately_from_retirements",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();

    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "experiment-lifecycle-test".into(),
        reason: None,
    };

    let retire_only_id = started_experiment(&runtime, "retire-only", actor.clone());
    experiment::change_experiment(
        runtime.run(),
        &retire_only_id,
        ExperimentChange::Reweight {
            weights: None,
            retire: vec!["treatment-a".into()],
        },
        actor.clone(),
    )
    .unwrap();
    let retire_only = experiment::experiment_view(runtime.stored(), &retire_only_id)
        .unwrap()
        .events
        .pop()
        .unwrap();
    assert_eq!(retire_only.kind, "arm_retired");
    assert_eq!(retire_only.detail["weights_changed"], false);
    assert_eq!(retire_only.detail["retired"], json!(["treatment-a"]));

    let weight_only_id = started_experiment(&runtime, "weight-only", actor.clone());
    experiment::change_experiment(
        runtime.run(),
        &weight_only_id,
        ExperimentChange::Reweight {
            weights: Some(json!({"treatment-a": 3})),
            retire: vec![],
        },
        actor.clone(),
    )
    .unwrap();
    let weight_only = experiment::experiment_view(runtime.stored(), &weight_only_id)
        .unwrap()
        .events
        .pop()
        .unwrap();
    assert_eq!(weight_only.kind, "reweighted");
    assert_eq!(weight_only.detail["weights_changed"], true);
    assert_eq!(weight_only.detail["retired"], json!([]));

    let combined_id = started_experiment(&runtime, "combined", actor.clone());
    experiment::change_experiment(
        runtime.run(),
        &combined_id,
        ExperimentChange::Reweight {
            weights: Some(json!({"treatment-b": 4})),
            retire: vec!["treatment-a".into()],
        },
        actor,
    )
    .unwrap();
    let combined = experiment::experiment_view(runtime.stored(), &combined_id)
        .unwrap()
        .events
        .pop()
        .unwrap();
    assert_eq!(combined.kind, "reweighted");
    assert_eq!(combined.detail["weights_changed"], true);
    assert_eq!(combined.detail["retired"], json!(["treatment-a"]));
    assert_eq!(combined.detail["weights_after"]["treatment-b"], 4);
}

fn started_experiment(runtime: &OrbitRuntime, name: &str, actor: ExperimentActor) -> String {
    let experiment_id = draft_experiment(runtime, name, actor.clone());
    experiment::change_experiment(
        runtime.run(),
        &experiment_id,
        ExperimentChange::Start,
        actor,
    )
    .unwrap();
    experiment_id
}

fn draft_experiment(runtime: &OrbitRuntime, name: &str, actor: ExperimentActor) -> String {
    experiment::create_experiment(
        runtime.stored(),
        name,
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true, "weight": 1 },
                { "name": "treatment-a", "weight": 1 },
                { "name": "treatment-b", "weight": 1 }
            ])),
            primary_metric: Some("total_tokens".into()),
            ..ExperimentDefinitionInput::default()
        },
        actor,
    )
    .unwrap()
    .id
}

/// A session without operator authority is refused by the experiment app
/// itself, for each dashboard write, before any flow runs, and the refusal is
/// recorded as a denied `dashboard.operations` row.
#[test]
fn experiment_dashboard_writes_refuse_a_non_operator_session() {
    use orbit_core::app::experiment::{Command, DashboardChange};
    use orbit_core::app::{DashboardOrigin, Session};
    use orbit_types::telemetry::AuditEventStatus;

    let runtime = orbit_core::composition::in_memory().unwrap();
    let actor = || ExperimentActor {
        actor: "dashboard".into(),
        reason: None,
    };
    let origin = DashboardOrigin::default;
    let session = |operator| {
        orbit_core::composition::core_for_session(runtime.clone(), Session::new(operator))
    };
    let reader = session(false);

    let created = experiment::exec(
        &reader,
        Command::create_experiment(
            "gated",
            ExperimentDefinitionInput::default(),
            actor(),
            origin(),
        ),
    );
    let updated = experiment::exec(
        &reader,
        Command::update_experiment(
            "gated",
            ExperimentDefinitionInput::default(),
            actor(),
            origin(),
        ),
    );
    let changes = [
        (DashboardChange::Start, "experiment.start"),
        (DashboardChange::Pause, "experiment.pause"),
        (DashboardChange::Resume, "experiment.resume"),
        (
            DashboardChange::Conclude { arm: None },
            "experiment.conclude",
        ),
    ];
    let mut refused = vec![
        (created.err(), "experiment.create"),
        (updated.err(), "experiment.update"),
    ];
    for (change, operation) in changes {
        let result = experiment::exec(
            &reader,
            Command::change_experiment("gated", change, actor(), origin()),
        );
        refused.push((result.err(), operation));
    }
    for (error, operation) in refused {
        assert!(
            matches!(error, Some(OrbitError::AuthorizationDenied(_))),
            "{operation}: {error:?}"
        );
        let rows = orbit_core::app::audit::list_audit_events_with_kind(
            runtime.stored(),
            None,
            None,
            Some(operation.into()),
            Some(AuditEventStatus::Denied),
            None,
            50,
        )
        .unwrap();
        assert_eq!(
            rows.iter()
                .filter(|row| row.command == "dashboard.operations")
                .count(),
            1,
            "{operation}"
        );
    }
    assert!(
        experiment::exec(&reader, Command::experiment_progress())
            .unwrap()
            .into_value()
            .is_empty(),
        "no refused write created an experiment"
    );

    // The malformed-body admission refuses the same session and records its row.
    let error = experiment::admit_malformed_dashboard(
        &reader,
        experiment::DashboardOperation::Create,
        String::new(),
        origin(),
    )
    .unwrap_err();
    assert!(
        matches!(error, OrbitError::AuthorizationDenied(_)),
        "{error:?}"
    );
    // An operator's malformed body passes admission and records nothing.
    experiment::admit_malformed_dashboard(
        &session(true),
        experiment::DashboardOperation::Create,
        String::new(),
        origin(),
    )
    .unwrap();
}
