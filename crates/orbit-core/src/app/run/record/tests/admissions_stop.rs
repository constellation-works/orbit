//! Deterministic first-checkpoint and terminalization races for admissions stop.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::workflow::JobRunState;
use std::cell::Cell;
use std::rc::Rc;

use super::run::{
    assert_worker_checkpoint_preserved, running_run_without_state, test_runtime, worker_checkpoint,
};
use crate::app;
use crate::app::run::DrainAdmissionsStopOutcome;
use crate::app::run::DrainAdmissionsStopRequest;
use crate::app::run::record::state_write::set_run_state_write_hook;
use crate::app::run::stop_workspace_auto_admissions;
use crate::runtime::run_isolated_test;

fn request() -> DrainAdmissionsStopRequest<'static> {
    DrainAdmissionsStopRequest {
        actor: "operator",
        source: "fixture",
        reason: Some("close admissions"),
        claim_token: None,
        force: false,
    }
}

#[test]
fn admissions_stop_initialization_preserves_worker_checkpoint_and_merges_control() {
    if run_isolated_test(std::any::type_name_of_val(
        &admissions_stop_initialization_preserves_worker_checkpoint_and_merges_control,
    )) {
        return;
    }
    for worker_wins in [false, true] {
        let (_root, runtime) = test_runtime();
        let run = running_run_without_state(&runtime, "workspace_auto_pipeline");
        let checkpoint = worker_wins.then(|| worker_checkpoint(&runtime, &run));
        let reached = Rc::new(Cell::new(false));
        let worker = runtime.clone();
        let run_id = run.run_id.clone();
        let progress = checkpoint.clone();
        let observed = reached.clone();
        set_run_state_write_hook(move || {
            assert!(!observed.replace(true), "NoState seam must run once");
            assert!(
                app::run::read_run_state(worker.stored(), &run_id)
                    .unwrap()
                    .is_none()
            );
            if let Some(state) = progress {
                assert!(
                    worker
                        .stored()
                        .stores()
                        .jobs()
                        .initialize_run_state(&run_id, &state)
                        .unwrap()
                );
            }
        });

        let result = stop_workspace_auto_admissions(&runtime, request()).unwrap();
        assert!(reached.get(), "force the NoState initialization window");
        assert_eq!(result.outcome, DrainAdmissionsStopOutcome::Stopped);
        assert_eq!(result.coordinators.len(), 1);
        let state = app::run::read_run_state(runtime.stored(), &run.run_id)
            .unwrap()
            .unwrap();
        let stop = state.pull_drain.drain_admissions_stop.as_ref().unwrap();
        assert_eq!(stop.actor, "operator");
        assert_eq!(stop.reason.as_deref(), request().reason);
        if let Some(checkpoint) = checkpoint {
            assert_worker_checkpoint_preserved(&state, &checkpoint);
            assert_eq!(result.coordinators[0].remaining_children.len(), 1);
            assert_eq!(
                result.coordinators[0].remaining_children[0].run_id,
                checkpoint.child_dispatches[0].child_run_id
            );
        }
        let repeated = stop_workspace_auto_admissions(&runtime, request()).unwrap();
        assert_eq!(
            repeated.coordinators[0].outcome,
            DrainAdmissionsStopOutcome::Unchanged
        );
        assert_eq!(
            app::run::read_run_state(runtime.stored(), &run.run_id)
                .unwrap()
                .unwrap(),
            state
        );
    }
}

#[test]
fn admissions_stop_initialization_refuses_concurrent_terminalization() {
    if run_isolated_test(std::any::type_name_of_val(
        &admissions_stop_initialization_refuses_concurrent_terminalization,
    )) {
        return;
    }
    for terminal in [JobRunState::Success, JobRunState::Failed] {
        for worker_wins in [false, true] {
            let (_root, runtime) = test_runtime();
            let run = running_run_without_state(&runtime, "workspace_auto_pipeline");
            let checkpoint = worker_wins.then(|| worker_checkpoint(&runtime, &run));
            let worker = runtime.clone();
            let run_id = run.run_id.clone();
            let progress = checkpoint.clone();
            set_run_state_write_hook(move || {
                assert!(
                    app::run::read_run_state(worker.stored(), &run_id)
                        .unwrap()
                        .is_none()
                );
                if let Some(state) = progress {
                    assert!(
                        worker
                            .stored()
                            .stores()
                            .jobs()
                            .initialize_run_state(&run_id, &state)
                            .unwrap()
                    );
                }
                assert!(
                    worker
                        .stored()
                        .stores()
                        .jobs()
                        .finalize_job_run(&run_id, terminal, Utc::now(), None)
                        .unwrap()
                );
            });

            let error = stop_workspace_auto_admissions(&runtime, request()).unwrap_err();
            assert!(
                matches!(error, OrbitError::JobValidation(ref message) if message.contains("terminal run admits no further work")),
                "fresh terminal state must refuse admissions stop: {error}"
            );
            assert_eq!(
                app::run::get_job_run_backend(runtime.stored(), &run.run_id)
                    .unwrap()
                    .unwrap()
                    .state,
                terminal
            );
            let state = app::run::read_run_state(runtime.stored(), &run.run_id).unwrap();
            let Some(mut checkpoint) = checkpoint else {
                assert_eq!(state, None, "a refused control stores nothing");
                continue;
            };
            let state = state.expect("the worker's checkpoint survives the refusal");
            assert!(
                !state.admissions_stopped(),
                "a terminal drain must receive no new control"
            );
            checkpoint.compact_for_terminal(terminal);
            assert_worker_checkpoint_preserved(&state, &checkpoint);
        }
    }
}
