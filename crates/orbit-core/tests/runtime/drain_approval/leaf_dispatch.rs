//! A detached leaf stays `submitted` with no status until the drain's
//! admission pass sees the child run end. The pass then records `terminal`
//! and the child's final status. Before that record, the same assertion
//! sees `phase=submitted` and no status. A leaf that ends after the drain's
//! last pass is recorded by the next reconciling read of the drain run
//! [ORB-23198].

use chrono::{DateTime, Utc};
use orbit_core::app::run::DrainAdmissionsStopRequest;
use orbit_engine::RunLifecycle;
use orbit_types::workflow::ChildDispatchPhase;

use super::*;

fn leaf_dispatch(workspace: &Workspace, drain: &str, leaf: &str) -> ChildDispatch {
    orbit_core::app::run::read_run_state(workspace.runtime.stored(), drain)
        .unwrap()
        .unwrap()
        .child_dispatches
        .into_iter()
        .find(|child| child.child_run_id == leaf)
        .unwrap_or_else(|| panic!("drain {drain} has no dispatch for {leaf}"))
}

fn pass_recorded_at(workspace: &Workspace, drain: &str) -> Option<DateTime<Utc>> {
    orbit_core::app::run::read_run_state(workspace.runtime.stored(), drain)
        .unwrap()
        .and_then(|state| {
            state
                .pull_drain
                .drain_last_pass
                .map(|pass| pass.recorded_at)
        })
}

/// The next admission pass whose record is strictly after `after`.
///
/// A pass that started before the leaf finished can record its timestamp
/// afterwards without having seen the terminal run. The caller waits for
/// two such records so the second pass started after the finish.
fn wait_for_later_pass(workspace: &Workspace, drain: &str, after: DateTime<Utc>) -> DateTime<Utc> {
    workspace.wait_for(drain, "an admission pass after the leaf finished", || {
        pass_recorded_at(workspace, drain).filter(|recorded_at| *recorded_at > after)
    })
}

#[test]
fn a_finished_leaf_is_recorded_terminal_on_the_drain() {
    if !crate::dispatch_admission::isolated(
        "drain_approval::leaf_dispatch::a_finished_leaf_is_recorded_terminal_on_the_drain",
    ) {
        return;
    }
    let workspace = Workspace::with_shipped_jobs();
    let release = workspace._root.path().join("release-workers");
    let mut owned_workers =
        crate::worker_fixture::install_owned_workers(&release, workspace.repo.clone());
    owned_workers.retain_workspace(workspace._root.clone());
    let task = workspace.backlog_task("leaf-dispatch");

    let drain = orbit_core::app::run::submit_pipeline_run(
        workspace.runtime.run(),
        "workspace_auto_pipeline",
        json!({
            "for_seconds": 3600,
            "max_active_leaf_runs": 1,
            "completion": "review",
            "approve_proposed": false,
            "poll_sleep_seconds": 1,
            "idle_sleep_seconds": 1,
        }),
        None,
        None,
    )
    .unwrap()
    .run_id;
    let executor = {
        let runtime = workspace.runtime.clone();
        let drain = drain.clone();
        std::thread::spawn(move || {
            orbit_core::app::run::execute_pipeline_run_worker(runtime.run(), &drain)
        })
    };

    let leaf = workspace.wait_for(&drain, "the admitted leaf", || {
        workspace.leaf_for(&drain, &task)
    });
    let open = leaf_dispatch(&workspace, &drain, &leaf);
    assert_eq!(
        open.phase,
        ChildDispatchPhase::Submitted,
        "a live leaf is still submitted"
    );
    assert_eq!(open.child_status, None, "a live leaf has no status yet");
    assert!(
        !workspace.run(&leaf).state.is_terminal(),
        "the leaf must still be running when the open dispatch is observed"
    );

    let finished_at = Utc::now();
    orbit_core::test_support::EngineHost::new(workspace.runtime.run())
        .apply_task_automation_update(
            &task.id,
            orbit_engine::TaskAutomationUpdate {
                status: Some(TaskStatus::Archived),
                ..Default::default()
            },
        )
        .unwrap();
    workspace.finish(&leaf, JobRunState::Failed);
    let first_pass = wait_for_later_pass(&workspace, &drain, finished_at);
    let _second_pass = wait_for_later_pass(&workspace, &drain, first_pass);
    let settled = leaf_dispatch(&workspace, &drain, &leaf);
    assert_eq!(
        settled.phase,
        ChildDispatchPhase::Terminal,
        "a finished leaf stays phase=submitted with no status until the admission pass records it: {settled:?}"
    );
    assert_eq!(
        settled.child_status.as_deref(),
        Some("failed"),
        "the dispatch status is the child's final status: {settled:?}"
    );

    orbit_core::app::run::stop_workspace_auto_admissions(
        workspace.runtime.run(),
        DrainAdmissionsStopRequest {
            actor: "operator",
            source: "fixture",
            reason: None,
            claim_token: None,
            force: false,
        },
    )
    .unwrap();
    executor.join().unwrap().unwrap();
    let mut expected_workers = vec![drain.clone()];
    expected_workers.extend(
        orbit_core::app::run::read_run_state(workspace.runtime.stored(), &drain)
            .unwrap()
            .unwrap()
            .child_dispatches
            .iter()
            .map(|child| child.child_run_id.clone()),
    );
    owned_workers.release_and_wait(&expected_workers);
}

/// [ORB-23198] A default single-tick drain ends with its leaf still live, so
/// no admission pass ever sees the leaf finish. The next reconciling read of
/// the finished drain records the dispatch terminal with the leaf's status.
#[test]
fn a_leaf_finished_after_the_drain_ended_is_recorded_terminal() {
    if !crate::dispatch_admission::isolated(
        "drain_approval::leaf_dispatch::a_leaf_finished_after_the_drain_ended_is_recorded_terminal",
    ) {
        return;
    }
    let workspace = Workspace::with_shipped_jobs();
    let release = workspace._root.path().join("release-workers");
    let mut owned_workers =
        crate::worker_fixture::install_owned_workers(&release, workspace.repo.clone());
    owned_workers.retain_workspace(workspace._root.clone());
    let task = workspace.backlog_task("late-leaf-dispatch");

    let drain = orbit_core::app::run::submit_pipeline_run(
        workspace.runtime.run(),
        "workspace_auto_pipeline",
        json!({
            "max_active_leaf_runs": 1,
            "completion": "review",
            "approve_proposed": false,
        }),
        None,
        None,
    )
    .unwrap()
    .run_id;
    orbit_core::app::run::execute_pipeline_run_worker(workspace.runtime.run(), &drain).unwrap();
    let drain_run = workspace.jobs().get_job_run(&drain).unwrap().unwrap();
    assert_eq!(
        drain_run.state,
        JobRunState::Success,
        "a single-tick drain ends after its only pass"
    );
    let leaf = workspace
        .leaf_for(&drain, &task)
        .expect("the drain admitted the leaf");
    assert!(
        !workspace.run(&leaf).state.is_terminal(),
        "the leaf must outlive the drain"
    );
    let open = leaf_dispatch(&workspace, &drain, &leaf);
    assert_eq!(open.phase, ChildDispatchPhase::Submitted, "{open:?}");
    assert_eq!(open.child_status, None, "{open:?}");

    orbit_core::test_support::EngineHost::new(workspace.runtime.run())
        .apply_task_automation_update(
            &task.id,
            orbit_engine::TaskAutomationUpdate {
                status: Some(TaskStatus::Archived),
                ..Default::default()
            },
        )
        .unwrap();
    workspace.finish(&leaf, JobRunState::Failed);
    let shown = workspace.run(&drain);
    assert_eq!(shown.state, JobRunState::Success);
    let settled = leaf_dispatch(&workspace, &drain, &leaf);
    assert_eq!(
        settled.phase,
        ChildDispatchPhase::Terminal,
        "a leaf that ended after the drain's last pass must be recorded by the read: {settled:?}"
    );
    assert_eq!(
        settled.child_status.as_deref(),
        Some("failed"),
        "the dispatch status is the child's final status: {settled:?}"
    );

    owned_workers.release_and_wait(&[drain, leaf]);
}
