//! Terminal run publication precedes coupled-task cleanup at the injected publication seam.

use chrono::Utc;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::{TaskCreateParams, TaskReservationReleaseReason};
use orbit_types::task::{TaskComplexity, TaskStatus};
use orbit_types::workflow::{JobRun, JobRunState};
use tempfile::tempdir;

use crate::adapter::engine_host::EngineHost;
use crate::app::run::finalize_job_run_with_reservation_cleanup;
use crate::app::task;
use crate::app::task::TaskRecords;
use crate::runtime::Run;
use crate::task_params_test_support::task_create_params;

const PIPELINE_JOB: &str = "task_pr_pipeline";

fn test_runtime() -> (tempfile::TempDir, Run, std::path::PathBuf) {
    let root = tempdir().expect("create tempdir");
    let global_root = root.path().join("global");
    let repo_root = root.path().join("repo");
    let workspace_root = repo_root.join(".orbit");
    std::fs::create_dir_all(&global_root).expect("create global root");
    std::fs::create_dir_all(&workspace_root).expect("create workspace root");
    let runtime =
        crate::composition::from_roots(&global_root, &workspace_root).expect("build test runtime");
    (root, runtime, repo_root)
}

fn create_backlog_task(runtime: &Run, _repo_root: &std::path::Path, id_hint: &str) -> String {
    create_task(runtime, id_hint, None, Vec::new())
}

/// A backlog task, with `complexity` when admission needs one assessed.
fn create_task(
    runtime: &Run,
    id_hint: &str,
    complexity: Option<TaskComplexity>,
    context_files: Vec<String>,
) -> String {
    runtime
        .stored()
        .stores()
        .task_records()
        .create(TaskCreateParams {
            context_files,
            complexity,
            ..task_create_params(format!("task {id_hint}"), "test", TaskStatus::Backlog)
        })
        .expect("create task")
        .id
}

/// Mirror `worktree_setup`'s coupling-in: stamp the run's `job_run_id` and move
/// the task to `status`.
fn couple_task(runtime: &Run, task_id: &str, run_id: &str, status: TaskStatus) {
    EngineHost::new(runtime)
        .apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                status: Some(status),
                job_run_id: Some(run_id.to_string()),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("couple task to run");
}

fn insert_running_pipeline_run(runtime: &Run) -> JobRun {
    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run(PIPELINE_JOB, 1, Utc::now(), None, None)
        .expect("insert pipeline run");
    runtime
        .stored()
        .stores()
        .jobs()
        .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .expect("mark run running");
    run
}

fn finalize_failed(runtime: &Run, run_id: &str) -> bool {
    finalize_job_run_with_reservation_cleanup(
        runtime,
        run_id,
        JobRunState::Failed,
        Utc::now(),
        Some(1),
        TaskReservationReleaseReason::RunTerminal,
    )
    .expect("finalize failed run")
}

/// Deterministic interleaving: a task commit held by another participant delays
/// cleanup after the terminal run write. Run state alone is not completion of
/// the finalizer, which detached resume fixtures must wait for.
#[test]
fn terminal_run_publication_precedes_coupled_task_cleanup() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &terminal_run_publication_precedes_coupled_task_cleanup,
    )) {
        return;
    }
    let (_root, runtime, repo_root) = test_runtime();
    let runtime = std::sync::Arc::new(runtime);
    let task_id = create_backlog_task(&runtime, &repo_root, "cleanup-order");
    let run = insert_running_pipeline_run(&runtime);
    couple_task(&runtime, &task_id, &run.run_id, TaskStatus::InProgress);
    let mut finalizer = None;
    let mut at_terminal = None;
    runtime
        .stored()
        .stores()
        .tasks()
        .with_task_write_lock(&task_id, &mut || {
            let worker_runtime = runtime.clone();
            let run_id = run.run_id.clone();
            finalizer = Some(std::thread::spawn(move || {
                finalize_failed(&worker_runtime, &run_id);
            }));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while EngineHost::new(&runtime)
                .get_job_run(&run.run_id)?
                .unwrap()
                .state
                != JobRunState::Failed
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "run must terminalize while coupled-task cleanup waits for the task commit"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            at_terminal = Some(task::get_task(runtime.stored(), &task_id)?.status);
            Ok(())
        })
        .unwrap();
    // Release the task commit before joining, including on assertion failure.
    finalizer.unwrap().join().unwrap();
    assert_eq!(
        at_terminal,
        Some(TaskStatus::InProgress),
        "terminal publication alone does not establish coupled-task cleanup"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &task_id).unwrap().status,
        TaskStatus::Blocked,
        "waiting for finalizer exit observes completed task cleanup"
    );
}
