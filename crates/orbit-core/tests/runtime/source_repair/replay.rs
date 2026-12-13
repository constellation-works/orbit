//! Lost-reply reconciliation through the public operator request.

use chrono::Utc;
use orbit_core::app::task;
use orbit_engine::RunLifecycle;
use orbit_types::workflow::JobRunState;
use serde_json::json;

use super::fixture::Fixture;

pub(super) fn lost_spawn_reply_reconciles_the_reserved_run_after_older_retries() {
    let f = Fixture::new();
    // Historical retries are real store rows, with no workers or source effects.
    for _ in 0..5 {
        let mut run = orbit_core::test_support::EngineHost::new(&f.runtime)
            .insert_job_run(
                "task_pr_pipeline",
                2,
                Utc::now(),
                Some(json!({"task_ids":[f.task]})),
                Some(f.source.run_id.clone()),
            )
            .unwrap();
        run.state = JobRunState::Failed;
        run.finished_at = Some(Utc::now());
        f.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                tx.job_run()
                    .put(&f.runtime.base().workspace_id().unwrap(), &run, None)
            })
            .unwrap();
    }
    let request = f.submit(f.inspect());
    let missing = f._root.path().join("missing-worker");
    orbit_core::test_support::install_substitute_pipeline_worker([missing
        .to_string_lossy()
        .into_owned()]);
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request.clone(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("spawn pipeline worker"),
        "{error}"
    );
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|e| e.event == "source_repair_reserved")
            .count(),
        1
    );
    assert!(!history.iter().any(|e| e.event == "source_repair_linked"));
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let replay = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request.clone(),
    )
    .unwrap();
    assert_eq!(replay["replayed"], true);
    let state: JobRunState = serde_json::from_value(replay["state"].clone()).unwrap();
    assert!(
        state.is_terminal(),
        "a replay reconciles the stopped attempt without restarting it"
    );
    let again = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request,
    )
    .unwrap();
    assert_eq!(again["run_id"], replay["run_id"]);
    assert_eq!(
        orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline")
            .unwrap()
            .len(),
        7,
        "reconciliation must not create another run or spawn the restored worker"
    );
    f.assert_original();
}
