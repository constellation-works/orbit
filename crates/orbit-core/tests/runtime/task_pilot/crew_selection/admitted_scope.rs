//! Admission identity survives metadata edits across delivery boundaries.

use orbit_core::app::task;

use super::*;

/// ORB-19929: scope metadata must not rename the crew of an admitted delivery.
#[test]
fn admitted_scope_and_complexity_edits_preserve_execution_identity() {
    if !isolated(
        "task_pilot::crew_selection::admitted_scope::admitted_scope_and_complexity_edits_preserve_execution_identity",
    ) {
        return;
    }
    let workspace = workspace();
    let task = task(&workspace, false);
    install_delivery_job(&workspace);
    let held_worker = hold_delivery_worker();
    let admitted = orbit_core::app::run::submit_pipeline_run(
        &workspace.runtime,
        "task_local_pipeline",
        json!({"task_id": task.id}),
        None,
        Some("fixture"),
    )
    .unwrap();
    held_worker.wait_for_reap();
    let crew = workspace
        .runtime
        .host()
        .resolve_crew_for_task(None, task.crew.as_deref())
        .unwrap();
    workspace
        .jobs
        .record_job_run_crew(&admitted.run_id, &crew)
        .unwrap();
    let before = workspace
        .jobs
        .get_job_run(&admitted.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        before.input.as_ref().unwrap()["crew_selection"]["crew"],
        "low_lane"
    );
    // The run reserves the backlog task even before worktree_setup binds it.
    let updated = task::update_task_with_identity(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            complexity: Some(TaskComplexity::Hard),
            tags: Some(vec!["scope-expanded".into()]),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    assert_eq!(updated.complexity, Some(TaskComplexity::Hard));
    assert_eq!(updated.tags, vec!["scope-expanded"]);
    assert_eq!(
        updated.crew, task.crew,
        "ORB-19929: admission owns the implementation crew"
    );
    assert_eq!(updated.crew_source, task.crew_source);
    assert_eq!(redraws(&workspace, &task), 0);
    let after = workspace
        .jobs
        .get_job_run(&admitted.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(after.input, before.input);
    assert_eq!(before.crew_model.as_deref(), Some("fixture-low"));
    assert_eq!(after.crew_model, before.crew_model);
    assert_eq!(after.resolved_crew, before.resolved_crew);
    let shown = orbit_core::app::run::job_run_to_json(&after, None);
    assert_eq!(shown["requested_crew"], "low_lane");

    // Pilot's shared rerating port must respect the same backlog reservation.
    assess(&workspace, &updated, TaskComplexity::Low);
    let reserved = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
    assess(&workspace, &reserved, TaskComplexity::Hard);
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .crew,
        task.crew
    );
    assert_eq!(redraws(&workspace, &task), 0);
}

/// A linked failure and an unlinked terminal selection both retain their
/// delivery evidence while a later assessment moves future work to a new tier.
#[test]
fn only_released_deliveries_redraw() {
    if !isolated("task_pilot::crew_selection::admitted_scope::only_released_deliveries_redraw") {
        return;
    }
    use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::workflow::JobRunState;

    for (linked, same_member, terminal) in [
        (false, false, JobRunState::Failed),
        (true, false, JobRunState::Failed),
        (true, true, JobRunState::Failed),
        (true, false, JobRunState::Held),
        (true, false, JobRunState::Interrupted),
        (false, false, JobRunState::Cancelled),
    ] {
        let mut workspace = workspace();
        if same_member {
            let config = workspace.repo.join(".orbit/config.toml");
            let text = std::fs::read_to_string(&config).unwrap();
            std::fs::write(
                config,
                text.replace(
                    "hard_complexity_crews = [\"hard_lane\"]",
                    "hard_complexity_crews = [\"low_lane\"]",
                ),
            )
            .unwrap();
            workspace.runtime = runtime_at(
                &workspace.runtime.base().global_root(),
                &workspace.repo.join(".orbit"),
            );
        }
        let task = task(&workspace, false);
        install_delivery_job(&workspace);
        let worker = hold_delivery_worker();
        let run = orbit_core::app::run::submit_pipeline_run(
            &workspace.runtime,
            "task_local_pipeline",
            json!({"task_id": task.id}),
            None,
            Some("fixture"),
        )
        .unwrap();
        worker.wait_for_reap();
        if linked {
            orbit_core::test_support::EngineHost::new(&workspace.runtime)
                .apply_task_automation_update(
                    &task.id,
                    TaskAutomationUpdate {
                        job_run_id: Some(run.run_id.clone()),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let history = workspace
            .jobs
            .get_job_run(&run.run_id)
            .unwrap()
            .unwrap()
            .input;
        workspace
            .jobs
            .mark_job_run_running(&run.run_id, chrono::Utc::now(), std::process::id())
            .unwrap();
        workspace
            .jobs
            .finalize_job_run(&run.run_id, terminal, chrono::Utc::now(), None)
            .unwrap();
        drop(worker);
        let read = || task::get_task(workspace.runtime.stored(), &task.id).unwrap();
        let prior = read();
        if terminal == JobRunState::Cancelled {
            // A separate reservation can outlive the delivery that selected
            // the old crew. No running job or linked id protects this case.
            let reserved = orbit_core::app::run::reserve_task_locks(
                &workspace.runtime,
                json!({"task_ids": [task.id], "ttl_seconds": 600}),
                None,
                None,
                None,
            )
            .unwrap();
            assert_eq!(reserved["reserved"], true, "{reserved}");
        }
        assess(&workspace, &prior, TaskComplexity::Hard);
        let next = read();
        if terminal != JobRunState::Failed {
            assert_eq!(next.crew, prior.crew);
            assert_eq!(next.crew_source, prior.crew_source);
            assert_eq!(redraws(&workspace, &task), 0);
            continue;
        }
        let expected = if same_member { "low_lane" } else { "hard_lane" };
        assert_eq!(next.crew.as_deref(), Some(expected));
        orbit_core::unit::crew_pool::backfill_admitted_task_crews(workspace.runtime.stored())
            .unwrap();
        assert_eq!(read().crew, next.crew);
        assert_eq!(next.crew_source.as_ref().unwrap().to_string(), "pool:hard");
        assert_eq!(next.job_run_id, prior.job_run_id);
        assess(&workspace, &next, TaskComplexity::Hard);
        assert_eq!(redraws(&workspace, &task), 1);
        let lowered = task::update_task_with_identity(
            &workspace.runtime,
            &task.id,
            TaskUpdateParams {
                complexity: Some(TaskComplexity::Low),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(lowered.crew.as_deref(), Some("low_lane"));
        assert_eq!(redraws(&workspace, &task), 2);
        assert_eq!(
            workspace
                .jobs
                .get_job_run(&run.run_id)
                .unwrap()
                .unwrap()
                .input,
            history
        );
        assert_eq!(
            workspace
                .jobs
                .list_job_runs("task_local_pipeline")
                .unwrap()
                .len(),
            1
        );
    }
}

fn install_delivery_job(workspace: &Workspace) {
    let jobs = workspace
        .runtime
        .base()
        .global_root()
        .join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::write(jobs.join("task_local_pipeline.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: task_local_pipeline\nspec:\n  state: enabled\n  steps: []\n").unwrap();
    orbit_core::test_support::install_substitute_pipeline_worker([
        std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        "--list".to_string(),
    ]);
}

#[test]
fn admitted_type_edits_keep_crew_until_fresh_admission_and_explicit_correction() {
    if !isolated(
        "task_pilot::crew_selection::admitted_scope::admitted_type_edits_keep_crew_until_fresh_admission_and_explicit_correction",
    ) {
        return;
    }
    use orbit_engine::RunLifecycle;
    use orbit_engine::TaskAutomationUpdate;
    use orbit_types::workflow::JobRunState;
    for status in [
        TaskStatus::Backlog,
        TaskStatus::InProgress,
        TaskStatus::Review,
    ] {
        let mut workspace = workspace();
        let config = workspace.repo.join(".orbit/config.toml");
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(config, format!("{text}\n[[workflow.task_types]]\nname = \"ui\"\ntags = [\"ui\"]\npaths = [\"ui/**\"]\n[workflow.type_complexity_crews.ui]\nhard = [\"low_lane\"]\n")).unwrap();
        workspace.runtime = runtime_at(
            &workspace.runtime.base().global_root(),
            &workspace.repo.join(".orbit"),
        );
        std::fs::create_dir_all(workspace.repo.join("ui")).unwrap();
        std::fs::write(workspace.repo.join("ui/view.mjs"), "export {};\n").unwrap();
        let task = task(&workspace, false);
        let task = task::update_task_with_identity(
            &workspace.runtime,
            &task.id,
            TaskUpdateParams {
                complexity: Some(TaskComplexity::Hard),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(task.crew.as_deref(), Some("hard_lane"));
        // The identical scope change must still route an unadmitted task.
        let routed = task::update_task_with_identity(
            &workspace.runtime,
            &task.id,
            TaskUpdateParams {
                context_files: Some(vec!["file:ui/view.mjs".into()]),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(routed.crew.as_deref(), Some("low_lane"));
        assert_eq!(
            routed
                .crew_source
                .as_ref()
                .map(ToString::to_string)
                .as_deref(),
            Some("type:ui/hard")
        );
        let task = task::update_task_with_identity(
            &workspace.runtime,
            &task.id,
            TaskUpdateParams {
                context_files: Some(task.context_files),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(task.crew.as_deref(), Some("hard_lane"));
        install_delivery_job(&workspace);
        let held_worker = hold_delivery_worker();
        let run = orbit_core::app::run::submit_pipeline_run(
            &workspace.runtime,
            "task_local_pipeline",
            json!({"task_id": task.id}),
            None,
            Some("fixture"),
        )
        .unwrap();
        held_worker.wait_for_reap();
        orbit_core::test_support::EngineHost::new(&workspace.runtime)
            .apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    status: Some(status),
                    job_run_id: Some(run.run_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        let redraws_before = redraws(&workspace, &task);
        for edit in [
            TaskUpdateParams {
                context_files: Some(vec!["file:ui/view.mjs".into()]),
                ..Default::default()
            },
            TaskUpdateParams {
                tags: Some(vec!["ui".into()]),
                ..Default::default()
            },
            TaskUpdateParams {
                tags: Some(vec!["ui".into()]),
                complexity: Some(TaskComplexity::Hard),
                ..Default::default()
            },
            TaskUpdateParams {
                complexity: Some(TaskComplexity::Low),
                ..Default::default()
            },
        ] {
            let updated = task::update_task_with_identity(
                &workspace.runtime,
                &task.id,
                edit,
                None,
                Some("codex".into()),
            )
            .unwrap();
            assert_eq!(
                updated.crew, task.crew,
                "ORB-19929: {status} scope edits preserve admitted crew"
            );
            assert_eq!(updated.crew_source, task.crew_source);
            assert_eq!(updated.context_files, vec!["file:ui/view.mjs"]);
        }
        assert_eq!(redraws(&workspace, &task), redraws_before);
        assert_eq!(
            task::list_tasks(workspace.runtime.stored())
                .unwrap()
                .into_iter()
                .find(|row| row.id == task.id)
                .unwrap()
                .crew,
            task.crew
        );
        let historical = workspace
            .jobs
            .get_job_run(&run.run_id)
            .unwrap()
            .unwrap()
            .input;
        drop(held_worker);
        workspace
            .jobs
            .finalize_job_run(
                &run.run_id,
                JobRunState::Cancelled,
                chrono::Utc::now(),
                None,
            )
            .unwrap();
        // Internal recovery returns this isolated task for a genuinely fresh run.
        orbit_core::test_support::EngineHost::new(&workspace.runtime)
            .apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
        let fresh = orbit_core::app::run::submit_pipeline_run(
            &workspace.runtime,
            "task_local_pipeline",
            json!({"task_id": task.id}),
            None,
            Some("fixture"),
        )
        .unwrap();
        let fresh_input =
            orbit_core::app::run::show_job_run_observed(workspace.runtime.stored(), &fresh.run_id)
                .unwrap()
                .input
                .unwrap();
        assert_eq!(fresh_input["crew_selection"]["crew"], "low_lane");
        assert_eq!(
            task::get_task(workspace.runtime.stored(), &task.id)
                .unwrap()
                .crew
                .as_deref(),
            Some("low_lane")
        );
        let corrected = task::update_task_as_human(
            &workspace.runtime,
            &task.id,
            TaskUpdateParams {
                crew: Some(Some("hard_lane".into())),
                ..Default::default()
            },
            "human:fixture".into(),
        )
        .unwrap();
        assert_eq!(
            corrected
                .crew_source
                .as_ref()
                .map(ToString::to_string)
                .as_deref(),
            Some("explicit")
        );
        assert_eq!(
            orbit_core::app::run::show_job_run_observed(workspace.runtime.stored(), &run.run_id)
                .unwrap()
                .input,
            historical
        );
        assert!(
            task::get_task_history(workspace.runtime.stored(), &task.id)
                .unwrap()
                .iter()
                .any(|entry| entry.event == "crew_assigned" && entry.by.starts_with("human:"))
        );
    }
}

#[test]
fn admission_serializes_scope_edits_between_selection_and_insertion() {
    if !isolated(
        "task_pilot::crew_selection::admitted_scope::admission_serializes_scope_edits_between_selection_and_insertion",
    ) {
        return;
    }
    let workspace = workspace();
    let task = task(&workspace, false);
    install_delivery_job(&workspace);
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(
            &workspace.runtime.base().global_root(),
        ),
    )
    .unwrap();
    let lock_target = registry
        .canonical_task_bundle_path(&workspace.runtime.base().workspace_id().unwrap(), &task.id)
        .unwrap()
        .with_extension("bundle");
    let held_worker = hold_delivery_worker();
    // The hook is skipped silently when admission never reaches the
    // checkpoint, so record that it ran and assert it below.
    let hook_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hook_ran_in_hook = std::sync::Arc::clone(&hook_ran);
    let admitted = orbit_core::test_support::with_crew_selection_checkpoint(
        move || {
            hook_ran_in_hook.store(true, std::sync::atomic::Ordering::SeqCst);
            // Probe the same bundle write lock ordinary task updates take.
            // An independent thread cannot reenter the admitting thread's lock.
            let error = std::thread::spawn(move || {
                orbit_common::fs::io::hold_exclusive_file_lock_options(
                    &lock_target,
                    "scope-update fixture",
                    orbit_common::fs::io::FileLockOptions {
                        timeout: std::time::Duration::from_millis(20),
                        ..Default::default()
                    },
                )
                .map(|_| ())
            })
            .join()
            .unwrap()
            .expect_err("ORB-19929: selection must hold the scope-update lock through insertion");
            assert_eq!(error.kind(), std::io::ErrorKind::TimedOut, "{error}");
        },
        || {
            orbit_core::app::run::submit_pipeline_run(
                &workspace.runtime,
                "task_local_pipeline",
                json!({"task_id": task.id}),
                None,
                Some("fixture"),
            )
        },
    )
    .unwrap();
    assert!(
        hook_ran.load(std::sync::atomic::Ordering::SeqCst),
        "admission reached the selection checkpoint, so the lock ordering was probed"
    );
    held_worker.wait_for_reap();
    let updated = task::update_task_with_identity(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            complexity: Some(TaskComplexity::Hard),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let run =
        orbit_core::app::run::show_job_run_observed(workspace.runtime.stored(), &admitted.run_id)
            .unwrap();
    assert_eq!(
        run.input.unwrap()["crew_selection"]["crew"],
        updated.crew.unwrap()
    );
    assert_eq!(updated.complexity, Some(TaskComplexity::Hard));
    assert_eq!(redraws(&workspace, &task), 0);
}

/// Keep the real admitted run pending while its substitute worker is reaped.
/// Channels establish the boundary; dropping the guard always releases it.
struct HeldDeliveryWorker {
    release: std::sync::mpsc::Sender<()>,
    reaped: std::sync::mpsc::Receiver<()>,
}

impl HeldDeliveryWorker {
    fn wait_for_reap(&self) {
        self.reaped
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
    }
}

impl Drop for HeldDeliveryWorker {
    fn drop(&mut self) {
        let _ = self.release.send(());
    }
}

fn hold_delivery_worker() -> HeldDeliveryWorker {
    let (release, wait) = std::sync::mpsc::channel();
    let (notify, reaped) = std::sync::mpsc::channel();
    orbit_core::test_support::install_worker_reap_hook(
        orbit_core::test_support::WorkerReapPhase::BeforeExitRecorded,
        move |_| {
            notify.send(()).unwrap();
            let _ = wait.recv();
        },
    );
    HeldDeliveryWorker { release, reaped }
}
