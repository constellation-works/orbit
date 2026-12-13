//! Deterministic stop-time interleavings: work persisted by the selected
//! drain before its stop is confirmed must not escape forced cancellation.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::contract::{
    AdmissionReceipt, AdmissionRequest, AdmissionRunContext, AdmissionShipContract,
    AdmissionTaskSummary, ClaimMutation, ExecutionClaim, ExecutionClaimPhase, ExecutionLocation,
    LocalPullAdmission, LocalPullMutation, LocalPullPhase, PullDestination,
};
use orbit_store::contract::{TaskCreateParams, TaskReservationReleaseReason};
use orbit_tools::{DrainOwnerTransport, OwnerCoordinator};
use orbit_types::task::{TaskComplexity, TaskStatus, TaskType};
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::{ChildDispatch, JobRun, JobRunState, PipelineState};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use super::run::{
    assert_worker_checkpoint_preserved, insert_pending_run, running_run_without_state,
    test_runtime, worker_checkpoint,
};
use crate::app::run::JobRunCancelOutcome;
use crate::app::run::record::action::CancellationRequest;
use crate::app::run::record::state_write::set_run_state_write_hook;
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::app::task::TaskRecords;
use crate::composition::tests::fixture::{admission_receipt, admission_request};
use crate::runtime::Run;
use crate::runtime::run_isolated_test;
use crate::task_params_test_support::task_create_params;

/// State at the owner transport boundary: a received Release removes the
/// claim. Retain receipts to exercise an admission whose reply was lost.
#[derive(Default)]
struct Owner {
    receipts: Mutex<BTreeMap<String, AdmissionReceipt>>,
    claims: Mutex<BTreeSet<String>>,
}

impl DrainOwnerTransport for Owner {
    fn call(&self, _selector: &str, name: &str, input: Value) -> Result<Value, OrbitError> {
        match name {
            "orbit.drain.receipt.lookup" => {
                let receipts = self.receipts.lock().unwrap();
                let receipt = receipts.get(input["request_id"].as_str().unwrap()).unwrap();
                Ok(json!({"outcome": "found", "receipt": receipt}))
            }
            "orbit.drain.claim.settle" => {
                let settlement: ClaimMutation =
                    serde_json::from_value(input["settlement"].clone()).unwrap();
                assert!(matches!(settlement, ClaimMutation::Release(_)), "{input}");
                assert!(
                    self.claims
                        .lock()
                        .unwrap()
                        .remove(input["claim_id"].as_str().unwrap()),
                    "only a live claim can be released: {input}"
                );
                Ok(json!({"phase": "revoked"}))
            }
            _ => panic!("unexpected owner call: {name}"),
        }
    }

    fn show_task(&self, _: &str, _: Value) -> Result<Value, OrbitError> {
        panic!("cancellation does not read an owner task")
    }

    fn worker_coordinator(&self) -> Arc<dyn OwnerCoordinator> {
        Arc::new(Self::default())
    }
}

impl OwnerCoordinator for Owner {
    fn call(&self, _: &str, _: Value, _: ToolSessionContext) -> Result<Value, OrbitError> {
        panic!("no worker starts in the stop-time interleaving")
    }
}

#[test]
fn graceful_cancel_initialization_preserves_worker_checkpoint_and_merges_control() {
    if run_isolated_test(std::any::type_name_of_val(
        &graceful_cancel_initialization_preserves_worker_checkpoint_and_merges_control,
    )) {
        return;
    }
    for worker_wins in [false, true] {
        let (_root, runtime) = test_runtime();
        let run = running_run_without_state(&runtime, crate::app::run::PULL_DRAIN_JOB);
        let checkpoint = worker_wins.then(|| worker_checkpoint(&runtime, &run));
        let reached = std::rc::Rc::new(std::cell::Cell::new(false));
        let worker = runtime.clone();
        let run_id = run.run_id.clone();
        let progress = checkpoint.clone();
        let observed = reached.clone();
        set_run_state_write_hook(move || {
            assert!(!observed.replace(true), "NoState seam must run once");
            assert!(
                crate::app::run::read_run_state(worker.stored(), &run_id)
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

        let cancel = || {
            crate::app::run::cancel_job_run_with_options_and_policy(
                &runtime,
                &run.run_id,
                "operator",
                "fixture",
                Some("finish admitted work"),
                false,
                false,
            )
            .unwrap()
        };
        let result = cancel();
        assert!(reached.get(), "force the NoState initialization window");
        assert_eq!(result.outcome, JobRunCancelOutcome::Cancelling);
        assert_eq!(result.final_state, "running");
        assert!(!result.signal_attempted);
        let state = crate::app::run::read_run_state(runtime.stored(), &run.run_id)
            .unwrap()
            .unwrap();
        assert!(state.admissions_stopped());
        let control = state.pull_drain.drain_cancel.as_ref().unwrap();
        assert_eq!(control.actor, "operator");
        assert_eq!(control.source, "fixture");
        assert_eq!(control.reason.as_deref(), Some("finish admitted work"));
        let policy = state.task_cancellation_policy.as_ref().unwrap();
        assert!(!policy.block);
        assert!(!policy.note.is_empty());
        if let Some(checkpoint) = checkpoint {
            assert_worker_checkpoint_preserved(&state, &checkpoint);
        }
        assert_eq!(cancel().outcome, JobRunCancelOutcome::Cancelling);
        assert_eq!(
            crate::app::run::read_run_state(runtime.stored(), &run.run_id)
                .unwrap()
                .unwrap(),
            state
        );
    }
}

#[test]
fn graceful_cancel_initialization_refuses_concurrent_terminalization() {
    if run_isolated_test(std::any::type_name_of_val(
        &graceful_cancel_initialization_refuses_concurrent_terminalization,
    )) {
        return;
    }
    for terminal in [JobRunState::Success, JobRunState::Failed] {
        for worker_wins in [false, true] {
            let (_root, runtime) = test_runtime();
            let run = running_run_without_state(&runtime, crate::app::run::PULL_DRAIN_JOB);
            let checkpoint = worker_wins.then(|| worker_checkpoint(&runtime, &run));
            let worker = runtime.clone();
            let run_id = run.run_id.clone();
            let progress = checkpoint.clone();
            set_run_state_write_hook(move || {
                assert!(
                    crate::app::run::read_run_state(worker.stored(), &run_id)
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

            let result = crate::app::run::cancel_job_run_with_options_and_policy(
                &runtime,
                &run.run_id,
                "operator",
                "fixture",
                Some("finish admitted work"),
                false,
                false,
            )
            .unwrap();
            assert_eq!(result.outcome, JobRunCancelOutcome::AlreadyTerminal);
            assert_eq!(result.final_state, terminal.to_string());
            assert!(!result.signal_attempted);
            assert_eq!(
                crate::app::run::get_job_run_backend(runtime.stored(), &run.run_id)
                    .unwrap()
                    .unwrap()
                    .state,
                terminal
            );
            let state = crate::app::run::read_run_state(runtime.stored(), &run.run_id)
                .unwrap()
                .unwrap();
            assert!(
                !state.drain_cancelling(),
                "a terminal drain must receive no new control"
            );
            assert!(!state.admissions_stopped());
            assert!(state.task_cancellation_policy.is_none());
            if let Some(mut checkpoint) = checkpoint {
                checkpoint.compact_for_terminal(terminal);
                assert_worker_checkpoint_preserved(&state, &checkpoint);
            }
        }
    }
}

fn destination() -> PullDestination {
    PullDestination {
        owner_machine_id: "owner".into(),
        owner_workspace_id: "workspace".into(),
        selector: "owner/workspace".into(),
        execution_machine_id: "follower".into(),
    }
}

fn drain(runtime: &Run, job: &str, input: Value) -> JobRun {
    let jobs = runtime.stored().stores().jobs();
    let run = jobs
        .insert_job_run(job, 1, Utc::now(), Some(input.clone()), None)
        .unwrap();
    crate::app::run::write_run_state(
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id.clone(), input),
    )
    .unwrap();
    // Only the injected parent stop sees this PID; it never signals it.
    jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .unwrap();
    run
}

pub(super) fn in_progress_task(runtime: &Run, run: &JobRun) -> String {
    let task = runtime
        .stored()
        .stores()
        .task_records()
        .create(TaskCreateParams {
            plan: "Resume the candidate after cancellation".into(),
            context_files: vec!["file:src/candidate.rs".into()],
            complexity: Some(TaskComplexity::Low),
            task_type: TaskType::Bug,
            ..task_create_params(
                "cancel candidate",
                "candidate should remain available",
                TaskStatus::Backlog,
            )
        })
        .expect("create task");
    runtime
        .engine_host()
        .apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(run.run_id.clone()),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("couple task to run");
    task.id
}

#[test]
fn operator_leaf_cancel_requeues_with_reason_by_default_and_block_preserves_legacy_behavior() {
    if run_isolated_test(std::any::type_name_of_val(
        &operator_leaf_cancel_requeues_with_reason_by_default_and_block_preserves_legacy_behavior,
    )) {
        return;
    }
    let (_root, runtime) = test_runtime();

    let run = insert_pending_run(&runtime, "task_pr_pipeline");
    let task_id = in_progress_task(&runtime, &run);
    let cancelled = crate::app::run::record::drain_cancel::cancel_job_run_with_options_and_signal(
        &runtime,
        &run.run_id,
        CancellationRequest {
            actor: "operator",
            source: "fixture",
            reason: Some("preserve the candidate for later"),
            block_task: false,
            keep_candidate: false,
        },
        false,
        |_| unreachable!("pending run must not signal its owner"),
    )
    .expect("cancel task leaf");
    assert_eq!(cancelled.outcome, JobRunCancelOutcome::Cancelled);
    let task = task::get_task(runtime.stored(), &task_id).expect("task after cancel");
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(task.plan, "Resume the candidate after cancellation");
    assert_eq!(
        task.context_files,
        vec!["file:src/candidate.rs".to_string()]
    );
    assert_eq!(task.job_run_id.as_deref(), Some(run.run_id.as_str()));
    let cancellation_policy = crate::app::run::read_run_state(runtime.stored(), &run.run_id)
        .expect("run state")
        .and_then(|state| state.task_cancellation_policy)
        .expect("durable cancellation policy");
    assert!(!cancellation_policy.block);
    assert!(!cancellation_policy.note.is_empty());
    let history = task::get_task_history(runtime.stored(), &task_id).expect("task history");
    let entry = history.last().expect("cancel history");
    assert_eq!(entry.event, "workflow_run_cancelled");
    assert_eq!(entry.from_status, Some(TaskStatus::InProgress));
    assert_eq!(entry.to_status, Some(TaskStatus::Backlog));
    assert!(
        entry.note.as_deref().is_some_and(|note| !note.is_empty()),
        "cancellation history must retain a note"
    );

    let run = insert_pending_run(&runtime, "task_pr_pipeline");
    let task_id = in_progress_task(&runtime, &run);
    let cancelled = crate::app::run::record::drain_cancel::cancel_job_run_with_options_and_signal(
        &runtime,
        &run.run_id,
        CancellationRequest {
            actor: "operator",
            source: "fixture",
            reason: Some("keep the old blocked behavior"),
            block_task: true,
            keep_candidate: false,
        },
        false,
        |_| unreachable!("pending run must not signal its owner"),
    )
    .expect("cancel task leaf with block");
    assert_eq!(cancelled.outcome, JobRunCancelOutcome::Cancelled);
    let task = task::get_task(runtime.stored(), &task_id).expect("blocked task");
    assert_eq!(task.status, TaskStatus::Blocked);
    assert_eq!(
        task.context_files,
        vec!["file:src/candidate.rs".to_string()]
    );
    let cancellation_policy = crate::app::run::read_run_state(runtime.stored(), &run.run_id)
        .expect("run state")
        .and_then(|state| state.task_cancellation_policy)
        .expect("durable cancellation policy");
    assert!(cancellation_policy.block);
    let history = task::get_task_history(runtime.stored(), &task_id).expect("task history");
    let entry = history.last().expect("cancel history");
    assert_eq!(entry.event, "workflow_run_failed");
    assert_eq!(entry.from_status, Some(TaskStatus::InProgress));
    assert_eq!(entry.to_status, Some(TaskStatus::Blocked));
}

#[test]
fn cancellation_policy_is_durable_before_the_owner_is_signalled() {
    if run_isolated_test(std::any::type_name_of_val(
        &cancellation_policy_is_durable_before_the_owner_is_signalled,
    )) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let run = insert_pending_run(&runtime, "task_pr_pipeline");
    runtime
        .stored()
        .stores()
        .jobs()
        .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .expect("mark run running");
    let task_id = in_progress_task(&runtime, &run);

    let cancelled = crate::app::run::record::drain_cancel::cancel_job_run_with_options_and_signal(
        &runtime,
        &run.run_id,
        CancellationRequest {
            actor: "operator",
            source: "fixture",
            reason: Some("worker saw the cancel request"),
            block_task: false,
            keep_candidate: false,
        },
        false,
        |_| {
            crate::app::run::finalize_job_run_with_reservation_cleanup(
                &runtime,
                &run.run_id,
                JobRunState::Cancelled,
                Utc::now(),
                Some(1),
                TaskReservationReleaseReason::RunTerminal,
            )
            .expect("worker terminalizes during cancellation signal");
            Ok("worker_observed_cancel".into())
        },
    )
    .expect("cancel run");

    assert_eq!(cancelled.outcome, JobRunCancelOutcome::AlreadyTerminal);
    assert_eq!(cancelled.final_state, "cancelled");
    assert_eq!(
        task::get_task(runtime.stored(), &task_id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );
    let history = task::get_task_history(runtime.stored(), &task_id).expect("task history");
    let entry = history.last().expect("cancel history");
    assert_eq!(entry.event, "workflow_run_cancelled");
    assert_eq!(entry.from_status, Some(TaskStatus::InProgress));
    assert_eq!(entry.to_status, Some(TaskStatus::Backlog));
}

fn admission(
    runtime: &Run,
    owner: &Owner,
    drain: &JobRun,
    phase: LocalPullPhase,
) -> LocalPullAdmission {
    let destination = destination();
    let jobs = runtime.stored().stores().jobs();
    let request = AdmissionRequest {
        caller_before_pr: false,
        review_gate: false,
        selective_review: false,
        visual_resolution: 0,
        ..admission_request(
            format!("request-{}", owner.receipts.lock().unwrap().len()),
            AdmissionRunContext {
                run_id: drain.run_id.clone(),
                job_name: drain.job_id.clone(),
                machine_name: None,
            },
            AdmissionShipContract {
                mode: "pr".into(),
                base_branch: "agent-main".into(),
                landing_branch: "agent-main".into(),
                before_pr: false,
                before_landing: false,
                completion: "review".into(),
                authorization_reference: None,
                review: None,
            },
        )
    };
    let record = jobs
        .allocate_pull_request(&destination, &request, 10)
        .unwrap()
        .unwrap();
    let id = record.request.request_id.clone();
    let claim_id = format!("claim-{id}");
    let receipt = admission_receipt(
        record.request.clone(),
        destination.execution_machine_id.clone(),
        ExecutionClaim {
            claim_id: claim_id.clone(),
            task_id: format!("task-{id}"),
            request_id: id.clone(),
            executed_on: ExecutionLocation {
                machine_id: destination.execution_machine_id.clone(),
                machine_name: None,
            },
            run_context: record.request.run_context.clone(),
            footprint: vec![],
            reservation_id: format!("reservation-{id}"),
            reservation_expires_at: (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
            repair: None,
            phase: ExecutionClaimPhase::Claimed,
        },
        AdmissionTaskSummary {
            id: format!("task-{id}"),
            title: "stop-time admission".into(),
            complexity: None,
            crew: None,
            crew_source: None,
            context_files: vec![],
            resume_candidate: None,
        },
    );
    owner.claims.lock().unwrap().insert(claim_id);
    owner
        .receipts
        .lock()
        .unwrap()
        .insert(id.clone(), receipt.clone());
    if phase == LocalPullPhase::Requested {
        return record;
    }
    let mut record = jobs
        .mutate_local_pull(
            &destination,
            &id,
            &LocalPullMutation::Receive(Box::new(receipt)),
        )
        .unwrap();
    if phase == LocalPullPhase::Claimed {
        return record;
    }
    // Launch intent is durable while the leaf is still pending, immediately
    // before the worker is started. No real process is needed for this race.
    for mutation in [
        LocalPullMutation::CreateLeaf,
        LocalPullMutation::Bound,
        LocalPullMutation::LaunchIntent,
    ] {
        record = jobs
            .mutate_local_pull(&destination, &id, &mutation)
            .unwrap();
    }
    record
}

#[test]
fn forced_pull_cancel_releases_admissions_persisted_during_stop_and_keeps_inherited_work() {
    if run_isolated_test(std::any::type_name_of_val(
        &forced_pull_cancel_releases_admissions_persisted_during_stop_and_keeps_inherited_work,
    )) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let owner = Arc::new(Owner::default());
    let runtime = crate::runtime::with_drain_owner_transport(runtime, owner.clone());
    let previous = drain(
        &runtime,
        "workspace_pull_pipeline",
        json!({"destination": destination()}),
    );
    let inherited = admission(&runtime, &owner, &previous, LocalPullPhase::Claimed);
    runtime
        .stored()
        .stores()
        .jobs()
        .finalize_job_run(&previous.run_id, JobRunState::Cancelled, Utc::now(), None)
        .unwrap();
    let selected = drain(
        &runtime,
        "workspace_pull_pipeline",
        json!({"destination": destination()}),
    );
    assert_eq!(
        crate::unit::distributed::pull_drain_admissions(runtime.stored(), &selected.run_id)
            .unwrap(),
        vec![inherited]
    );

    let cancel = crate::app::run::record::drain_cancel::cancel_job_run_with_options_and_signal(
        &runtime,
        &selected.run_id,
        CancellationRequest {
            actor: "operator",
            source: "fixture",
            reason: None,
            block_task: true,
            keep_candidate: false,
        },
        true,
        |_| {
            // This runs after the initial carried snapshot, while the worker
            // is stopping. The owner committed even the unanswered request.
            for phase in [LocalPullPhase::Requested, LocalPullPhase::Claimed] {
                admission(&runtime, &owner, &selected, phase);
            }
            Ok("confirmed_fixture_stop".into())
        },
    )
    .unwrap();

    assert_eq!(cancel.outcome, JobRunCancelOutcome::Cancelled);
    assert_eq!(
        cancel.pull_settlements.len(),
        3,
        "late and inherited claims must all settle"
    );
    assert!(
        owner.claims.lock().unwrap().is_empty(),
        "no owner claim may be stranded after confirmed stop"
    );
    let records = runtime
        .stored()
        .stores()
        .jobs()
        .local_pull_admissions()
        .unwrap();
    assert_eq!(records.len(), 3);
    assert!(
        records
            .iter()
            .all(|record| record.phase == LocalPullPhase::Settled
                && matches!(record.settlement, Some(ClaimMutation::Release(_))))
    );
    assert!(
        runtime
            .stored()
            .stores()
            .jobs()
            .unsettled_local_pull_admissions()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn forced_pull_cancel_stops_a_late_launch_without_touching_another_live_drains_admission() {
    if run_isolated_test(std::any::type_name_of_val(
        &forced_pull_cancel_stops_a_late_launch_without_touching_another_live_drains_admission,
    )) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let owner = Arc::new(Owner::default());
    let runtime = crate::runtime::with_drain_owner_transport(runtime, owner.clone());
    let selected = drain(
        &runtime,
        "workspace_pull_pipeline",
        json!({"destination": destination()}),
    );
    let other = drain(
        &runtime,
        "workspace_pull_pipeline",
        json!({"destination": destination()}),
    );
    let theirs = admission(&runtime, &owner, &other, LocalPullPhase::Launching);
    assert!(
        crate::unit::distributed::pull_drain_admissions(runtime.stored(), &selected.run_id)
            .unwrap()
            .is_empty()
    );
    let mut late_leaf = None;
    let cancel = crate::app::run::record::drain_cancel::cancel_job_run_with_options_and_signal(
        &runtime,
        &selected.run_id,
        CancellationRequest {
            actor: "operator",
            source: "fixture",
            reason: None,
            block_task: true,
            keep_candidate: false,
        },
        true,
        |_| {
            late_leaf =
                admission(&runtime, &owner, &selected, LocalPullPhase::Launching).leaf_run_id;
            Ok("confirmed_fixture_stop".into())
        },
    )
    .unwrap();

    assert_eq!(cancel.forced_runs, vec![late_leaf.clone().unwrap()]);
    assert_eq!(
        runtime
            .stored()
            .stores()
            .jobs()
            .get_job_run(&late_leaf.unwrap())
            .unwrap()
            .unwrap()
            .state,
        JobRunState::Cancelled
    );
    let remaining = runtime
        .stored()
        .stores()
        .jobs()
        .unsettled_local_pull_admissions()
        .unwrap();
    assert_eq!(
        remaining,
        vec![theirs.clone()],
        "another live drain for the same owner must keep its admission"
    );
    assert_eq!(
        runtime
            .stored()
            .stores()
            .jobs()
            .get_job_run(theirs.leaf_run_id.as_ref().unwrap())
            .unwrap()
            .unwrap()
            .state,
        JobRunState::Pending
    );
    assert_eq!(
        *owner.claims.lock().unwrap(),
        BTreeSet::from([theirs.receipt.unwrap().claim.unwrap().claim_id])
    );
}

fn record_child(runtime: &Run, parent: &JobRun, child: &str) {
    let mut state = crate::app::run::read_run_state(runtime.stored(), &parent.run_id)
        .unwrap()
        .unwrap();
    state.record_child_dispatch(ChildDispatch::submitted(
        child.into(),
        "task_auto_pipeline".into(),
        "invoke_detached".into(),
        false,
        false,
        Utc::now(),
    ));
    crate::app::run::write_run_state(runtime.stored(), &parent.run_id, &state).unwrap();
}

#[test]
fn forced_local_cancel_handles_children_persisted_during_stop_and_preserves_other_drains() {
    if run_isolated_test(std::any::type_name_of_val(
        &forced_local_cancel_handles_children_persisted_during_stop_and_preserves_other_drains,
    )) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let selected = drain(&runtime, "workspace_auto_pipeline", json!({}));
    let other = drain(&runtime, "workspace_auto_pipeline", json!({}));
    let theirs = insert_pending_run(&runtime, "task_auto_pipeline");
    record_child(&runtime, &other, &theirs.run_id);
    let stoppable = insert_pending_run(&runtime, "task_auto_pipeline");
    let unstoppable = drain(&runtime, "task_auto_pipeline", json!({}));
    let missing = "missing-child";
    assert_eq!(
        crate::app::run::read_run_state(runtime.stored(), &selected.run_id)
            .unwrap()
            .unwrap()
            .open_child_dispatches()
            .count(),
        0
    );

    let cancel = crate::app::run::record::drain_cancel::cancel_job_run_with_options_and_signal(
        &runtime,
        &selected.run_id,
        CancellationRequest {
            actor: "operator",
            source: "fixture",
            reason: None,
            block_task: true,
            keep_candidate: false,
        },
        true,
        |_| {
            for child in [&stoppable.run_id, &unstoppable.run_id, missing] {
                record_child(&runtime, &selected, child);
            }
            Ok("confirmed_fixture_stop".into())
        },
    )
    .unwrap();

    assert_eq!(cancel.forced_runs, vec![stoppable.run_id.clone()]);
    assert_eq!(
        runtime
            .stored()
            .stores()
            .jobs()
            .get_job_run(&stoppable.run_id)
            .unwrap()
            .unwrap()
            .state,
        JobRunState::Cancelled
    );
    assert_eq!(
        cancel
            .unstopped_children
            .iter()
            .map(|child| child.child_run_id.as_str())
            .collect::<Vec<_>>(),
        vec![unstoppable.run_id.as_str(), missing]
    );
    assert!(
        cancel
            .unstopped_children
            .iter()
            .all(|child| !child.reason.is_empty())
    );
    assert_eq!(
        runtime
            .stored()
            .stores()
            .jobs()
            .get_job_run(&theirs.run_id)
            .unwrap()
            .unwrap()
            .state,
        JobRunState::Pending
    );
    assert_eq!(
        runtime
            .stored()
            .stores()
            .jobs()
            .get_job_run(&other.run_id)
            .unwrap()
            .unwrap()
            .state,
        JobRunState::Running
    );
    assert_eq!(
        crate::app::run::read_run_state(runtime.stored(), &selected.run_id)
            .unwrap()
            .unwrap()
            .open_child_dispatches()
            .count(),
        0,
        "the final scan must include lineage closed by the parent's cancellation"
    );
}

#[test]
fn forced_pull_cancel_applies_the_operators_block_choice_to_a_stopped_leaf_and_always_releases_the_claim()
 {
    if run_isolated_test(std::any::type_name_of_val(
        &forced_pull_cancel_applies_the_operators_block_choice_to_a_stopped_leaf_and_always_releases_the_claim,
    )) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let owner = Arc::new(Owner::default());
    let runtime = crate::runtime::with_drain_owner_transport(runtime, owner.clone());

    for (block_task, expected) in [(false, TaskStatus::Backlog), (true, TaskStatus::Blocked)] {
        let selected = drain(
            &runtime,
            "workspace_pull_pipeline",
            json!({"destination": destination()}),
        );
        let mut leaf = None;
        let mut task_id = None;
        let cancel = crate::app::run::record::drain_cancel::cancel_job_run_with_options_and_signal(
            &runtime,
            &selected.run_id,
            CancellationRequest {
                actor: "operator",
                source: "fixture",
                reason: None,
                block_task,
                keep_candidate: false,
            },
            true,
            |_| {
                let record = admission(&runtime, &owner, &selected, LocalPullPhase::Launching);
                let leaf_run = runtime
                    .stored()
                    .stores()
                    .jobs()
                    .get_job_run(record.leaf_run_id.as_ref().unwrap())
                    .unwrap()
                    .unwrap();
                task_id = Some(in_progress_task(&runtime, &leaf_run));
                leaf = Some(leaf_run.run_id);
                Ok("confirmed_fixture_stop".into())
            },
        )
        .unwrap();
        let leaf = leaf.unwrap();

        assert_eq!(cancel.forced_runs, vec![leaf.clone()]);
        let policy = crate::app::run::read_run_state(runtime.stored(), &leaf)
            .unwrap()
            .and_then(|state| state.task_cancellation_policy)
            .expect("the stopped leaf persists the cancellation policy");
        assert_eq!(
            policy.block, block_task,
            "the operator's choice reaches the stopped leaf, not a forced default"
        );
        assert_eq!(
            task::get_task(runtime.stored(), &task_id.unwrap())
                .unwrap()
                .status,
            expected
        );
        // The release promise is independent of the choice: the owner's claim
        // is released (its task returns to backlog) even under `--block`.
        assert!(
            owner.claims.lock().unwrap().is_empty(),
            "block_task={block_task} must not keep the owner's claim"
        );
        assert!(
            runtime
                .stored()
                .stores()
                .jobs()
                .local_pull_for_run(&leaf)
                .unwrap()
                .is_some_and(|record| matches!(record.settlement, Some(ClaimMutation::Release(_)))),
            "block_task={block_task} must leave the recorded settlement a release"
        );
    }
}

#[test]
fn cancelled_parent_cascades_the_operators_block_choice_to_its_blocking_child() {
    if run_isolated_test(std::any::type_name_of_val(
        &cancelled_parent_cascades_the_operators_block_choice_to_its_blocking_child,
    )) {
        return;
    }
    let (_root, runtime) = test_runtime();

    for (block_task, expected) in [(false, TaskStatus::Backlog), (true, TaskStatus::Blocked)] {
        let parent = drain(&runtime, "task_pr_pipeline", json!({}));
        let child = insert_pending_run(&runtime, "task_pr_pipeline");
        let task_id = in_progress_task(&runtime, &child);
        let mut state = crate::app::run::read_run_state(runtime.stored(), &parent.run_id)
            .unwrap()
            .unwrap();
        state.record_child_dispatch(ChildDispatch::submitted(
            child.run_id.clone(),
            "task_pr_pipeline".into(),
            "invoke".into(),
            true,
            false,
            Utc::now(),
        ));
        crate::app::run::write_run_state(runtime.stored(), &parent.run_id, &state).unwrap();

        crate::app::run::record::drain_cancel::cancel_job_run_with_options_and_signal(
            &runtime,
            &parent.run_id,
            CancellationRequest {
                actor: "operator",
                source: "fixture",
                reason: None,
                block_task,
                keep_candidate: false,
            },
            false,
            |_| Ok("confirmed_fixture_stop".into()),
        )
        .unwrap();

        assert_eq!(
            crate::app::run::get_job_run_backend(runtime.stored(), &child.run_id)
                .unwrap()
                .unwrap()
                .state,
            JobRunState::Cancelled
        );
        assert_eq!(
            task::get_task(runtime.stored(), &task_id).unwrap().status,
            expected,
            "the cascaded child follows block_task={block_task}"
        );
    }
}
