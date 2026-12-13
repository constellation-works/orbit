//! The owner's fallback for a repair its original executor never pulls
//! [ORB-17303].
//!
//! A follower delivers, the owner's landing stops on a repairable failure, and
//! the follower's drain never asks again. The owner's own `orbit run auto`
//! drain is the only thing still running: its classify pass names the
//! executor while the repair is reserved for it, and once the fallback window
//! has passed starts a one-pass, repair-only pull against itself, whose real
//! `pull_refill` pass takes the repair through the owner's admission.

use orbit_core::app::task;
use orbit_engine::{Dispatch, ReviewGate};

use super::*;

/// [ORB-17303] A follower's stopped landing whose executor never pulls again
/// is not stranded: the owner's `orbit run auto` drain names that executor
/// while the repair is reserved for it, and once the fallback window has
/// passed starts one repair-only pull against itself, which takes the repair
/// as a pull would and revokes the superseded claim.
fn the_owner_drain_takes_a_repair_its_original_executor_never_pulls() {
    owner_fallback(false, false, false);
}

fn the_owner_repairs_beside_an_implementing_leaf_and_waits_when_full() {
    owner_fallback(true, false, false);
}

fn repair_and_backlog_share_the_owner_ceiling_with_other_pulls() {
    owner_fallback(true, true, false);
}

/// A live worker holds each unrelated delivery until the scenario ends.
fn hold_owner_leaf(owner: &Run, task: &str) -> Worker {
    let worker = Worker::spawn();
    let jobs = orbit_core::runtime::JobRuns::shared(
        owner.stored().sqlite_store().unwrap(),
        owner.base().workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run(
            "task_pr_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids": [task]})),
            None,
        )
        .unwrap();
    orbit_core::app::run::write_run_state(
        owner.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id, json!({})),
    )
    .unwrap();
    jobs.mark_job_run_running(&run.run_id, Utc::now(), worker.pid)
        .unwrap();
    worker
}

fn owner_fallback(busy: bool, with_backlog: bool, distinct_logical: bool) {
    let pair = Pair::with_owner(1, |unbound| {
        if !distinct_logical {
            return unbound;
        }
        let partition = unbound.base().workspace_id().unwrap();
        calm_host(orbit_core::runtime::with_automation_machine_identity(
            orbit_core::composition::from_roots_with_binding(
                &unbound.base().global_root(),
                &unbound.base().paths().repo_root.join(".orbit"),
                orbit_core::runtime::WorkspaceRuntimeBinding {
                    logical_workspace_id: "ws_catalog_owner".into(),
                    task_partition_id: partition,
                    owner_machine_id: None,
                    checkout_role: None,
                    repo_root: unbound.base().paths().repo_root.clone(),
                    ship_mode: orbit_core::app::run::ShipMode::Pr,
                    base_branch: Some("main".into()),
                },
            )
            .unwrap(),
            Some(OWNER.into()),
        ))
    });
    let task = pair.tasks[0].clone();
    let follower_drain = pair.run_drain();
    let leaf = pair.running_leaf(&follower_drain, 1);
    let delivered = handoff(&pair.admission(&leaf));
    pair.leaf_hands_off(&leaf);
    let settled = pair.pass(&follower_drain);
    assert!(settled["error"].is_null(), "{settled}");
    let itself = to_itself(&pair.wire.owner);
    let owner =
        orbit_core::runtime::with_drain_owner_transport(pair.wire.owner.clone(), itself.clone());
    launchable_providers(&owner);
    let handoff_id =
        orbit_core::app::review::accepted_task_handoff(owner.stored(), &delivered.claim_id)
            .unwrap()
            .handoff_id;
    let landing = ClaimInvocation::trusted_operator(
        task.clone(),
        delivered.claim_id.clone(),
        "owner-landing".into(),
    )
    .with_handoff_observation(HandoffObservation {
        candidate: delivered.candidate.clone(),
        footprint_widening: vec![],
        required_commands: vec![],
        owner_completion_authority: None,
        review: None,
        known_red: vec![],
        light_delivery: Vec::new(),
    });
    for (id, mutation) in [
        (
            "approve-landing",
            ClaimMutation::ApproveHandoff {
                handoff_id: handoff_id.clone(),
                candidate: delivered.candidate.clone(),
            },
        ),
        (
            "dispatch-landing",
            ClaimMutation::DispatchLanding {
                handoff_id: handoff_id.clone(),
                job_run_id: None,
            },
        ),
    ] {
        task::mutate_execution_claim(owner.host(), Some(&landing), id, &mutation).unwrap();
    }
    ReviewGate::record_handoff_landing(
        &orbit_core::test_support::EngineHost::new(&owner),
        &orbit_engine::HandoffLandingUpdate {
            handoff_id,
            step: orbit_engine::HandoffLandingStep::Stop { repairable: true },
            observed: None,
            evidence: "candidate-caused CI failure".into(),
        },
    )
    .unwrap();
    assert_eq!(
        pair.owner_claim(&delivered.claim_id)["claim"]["phase"],
        "repair_pending"
    );
    assert_eq!(pair.owner_status(&task), "in-progress");

    // The owner's own drain is running; the follower never pulls again.
    let workers = LandingWorkers::new();
    let jobs = owner.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/jobs/workspace_pull_pipeline.yaml"),
        jobs.join("workspace_pull_pipeline.yaml"),
    )
    .unwrap();
    let owner_jobs = orbit_core::runtime::JobRuns::shared(
        owner.stored().sqlite_store().unwrap(),
        owner.base().workspace_id().unwrap(),
    );
    let auto = owner_jobs
        .insert_job_run("workspace_auto_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    orbit_core::app::run::write_run_state(
        owner.stored(),
        &auto.run_id,
        &PipelineState::new(auto.run_id.clone(), auto.job_id, json!({})),
    )
    .unwrap();
    let auto = auto.run_id;
    let mut held_workers = Vec::new();
    if busy {
        let unrelated = backlog_task(&owner, &pair.owner_repo, "src/unrelated.rs", None);
        orbit_core::adapter::tool_execution::run_tool(
            &owner,
            "orbit.task.update",
            json!({"id": unrelated, "status": "in-progress", "model": "codex"}),
        )
        .unwrap();
        held_workers.push(hold_owner_leaf(&owner, &unrelated));
        assert_eq!(owner_jobs.drain_leaf_occupancy().unwrap().occupied, 1);
    }
    let auto_pass = |ceiling| {
        let wave = orbit_core::test_support::EngineHost::new(&owner)
            .run_deterministic(
                "classify_workspace_auto_tasks",
                &json!({}),
                &json!({"run_id": auto, "max_active_leaf_runs": ceiling}),
                ToolContext::default(),
            )
            .expect("classify");
        let pass = orbit_core::app::run::read_run_state(owner.stored(), &auto)
            .unwrap()
            .unwrap()
            .pull_drain
            .drain_last_pass
            .expect("last pass");
        let waiting = pass
            .deferred
            .iter()
            .find(|waiting| waiting.task_id == task)
            .cloned()
            .unwrap_or_else(|| panic!("the pass reports the pending repair: {pass:#?}"));
        (wave, waiting)
    };

    let (wave, waiting) = auto_pass(4);
    assert_eq!(
        waiting.reason.as_deref(),
        Some("repair_reserved"),
        "{waiting:?}"
    );
    let detail = waiting.detail.unwrap_or_default();
    assert!(
        detail.contains(FOLLOWER),
        "names the original executor: {detail}"
    );
    assert!(wave["owner_repair_pull"].is_null(), "{wave}");
    assert!(
        owner_jobs
            .list_job_runs("workspace_pull_pipeline")
            .unwrap()
            .is_empty(),
        "no repair pull inside the fallback window"
    );

    orbit_core::test_support::with_repair_owner_fallback_elapsed(|| {
        if busy {
            // A due repair starts nothing when the unrelated leaf fills the
            // entire owner ceiling; no retry delay or child is created.
            let (full, _) = auto_pass(1);
            assert_eq!(full["free_slots"], 0, "{full}");
            assert!(full["owner_repair_pull"].is_null(), "{full}");
            assert!(
                owner_jobs
                    .list_job_runs("workspace_pull_pipeline")
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                pair.owner_claim(&delivered.claim_id)["claim"]["phase"],
                "repair_pending"
            );
        }
        if with_backlog {
            for n in 0..3 {
                backlog_task(
                    &owner,
                    &pair.owner_repo,
                    &format!("src/backlog{n}.rs"),
                    None,
                );
            }
        }
        let (wave, waiting) = auto_pass(4);
        let pull = wave["owner_repair_pull"]
            .as_str()
            .unwrap_or_else(|| panic!("the window passed, so a repair pull starts: {waiting:?}"))
            .to_string();
        assert_eq!(
            waiting.reason.as_deref(),
            Some("repair_owner_fallback"),
            "{waiting:?}"
        );
        assert!(
            waiting
                .detail
                .as_deref()
                .unwrap_or_default()
                .contains(&pull),
            "{waiting:?}"
        );
        workers.own(&pull).expect("the repair pull's worker");
        if with_backlog {
            // Interleave the owner's selected backlog wave before the repair
            // pull allocates. One slot remains reserved for the repair.
            let selected = wave["loose_task_ids"].as_array().unwrap();
            assert_eq!(selected.len(), 2, "{wave}");
            for task in selected {
                held_workers.push(hold_owner_leaf(&owner, task.as_str().unwrap()));
            }
            assert_eq!(owner_jobs.drain_leaf_occupancy().unwrap().occupied, 3);
        } else {
            // A pull already taking it is not started twice.
            let (again, _) = auto_pass(4);
            assert!(again["owner_repair_pull"].is_null(), "{again}");
        }
        assert_eq!(
            owner_jobs
                .list_job_runs("workspace_pull_pipeline")
                .unwrap()
                .len(),
            1
        );

        if orbit_core::app::run::read_run_state(owner.stored(), &pull)
            .unwrap()
            .is_none()
        {
            orbit_core::app::run::write_run_state(
                owner.stored(),
                &pull,
                &PipelineState::new(pull.clone(), "workspace_pull_pipeline".into(), json!({})),
            )
            .unwrap();
        }
        let input = owner_jobs
            .get_job_run(&pull)
            .unwrap()
            .unwrap()
            .input
            .unwrap();
        assert_eq!(
            input["destination"]["owner_workspace_id"],
            owner.base().workspace_id().unwrap()
        );
        let logical = owner
            .base()
            .workspace_runtime_binding()
            .map(|b| b.logical_workspace_id.clone())
            .unwrap_or_else(|| owner.base().workspace_id().unwrap());
        assert_eq!(
            input["destination"]["selector"],
            format!("{OWNER}/{logical}")
        );
        if distinct_logical {
            assert_ne!(logical, owner.base().workspace_id().unwrap());
        }
        // The pass stops after the leaf exists and the owner bound its claim.
        itself.lose_next_reply("orbit.drain.claim.bind");
        let pass = orbit_core::test_support::EngineHost::new(&owner)
            .run_deterministic(
                "pull_refill",
                &json!({}),
                &json!({
                    "run_id": pull,
                    "destination": input["destination"],
                    "window_expired": true,
                    "for_seconds": input["for_seconds"],
                    "max_active_leaf_runs": input["max_active_leaf_runs"],
                }),
                ToolContext::default(),
            )
            .expect("a pass reports its errors instead of failing the drain");
        assert!(error_of(&pass).contains("dropped"), "{pass}");
        assert_eq!(
            owner_jobs.drain_leaf_occupancy().unwrap().occupied,
            if with_backlog {
                4
            } else if busy {
                2
            } else {
                1
            },
            "the repair occupies one shared slot beside the held deliveries"
        );
        if with_backlog {
            // Another pull races for the remaining backlog after the repair
            // bound its leaf: the same atomic workspace ceiling refuses it.
            let competitor = owner_jobs
                .insert_job_run("workspace_pull_pipeline", 1, Utc::now(), None, None)
                .unwrap();
            orbit_core::app::run::write_run_state(
                owner.stored(),
                &competitor.run_id,
                &PipelineState::new(competitor.run_id.clone(), competitor.job_id, json!({})),
            )
            .unwrap();
            let claims_before = pair.owner_claims().len();
            let full = orbit_core::test_support::EngineHost::new(&owner)
                .run_deterministic(
                    "pull_refill",
                    &json!({}),
                    &json!({"run_id": competitor.run_id, "destination": input["destination"],
                    "window_expired": true, "for_seconds": 0, "max_active_leaf_runs": 4}),
                    ToolContext::default(),
                )
                .unwrap();
            assert!(error_of(&full).is_empty(), "{full}");
            assert_eq!(full["admitted"], 0, "{full}");
            assert_eq!(pair.owner_claims().len(), claims_before);
            assert_eq!(owner_jobs.drain_leaf_occupancy().unwrap().occupied, 4);
        }
        workers
            .release(&pull)
            .expect("release the repair pull's worker");
    });

    let superseded = pair.owner_claim(&delivered.claim_id);
    assert_eq!(superseded["claim"]["phase"], "revoked", "{superseded}");
    let repair = pair
        .owner_claims()
        .into_iter()
        .find(|claim| claim["claim"]["repair"]["repairs_claim_id"] == delivered.claim_id.as_str())
        .unwrap_or_else(|| panic!("a repair claim: {:#?}", pair.owner_claims()));
    assert_eq!(repair["claim"]["task_id"], task.as_str());
    assert_eq!(
        repair["claim"]["executed_on"]["machine_id"], OWNER,
        "{repair}"
    );
    assert_eq!(pair.owner_status(&task), "in-progress");
    if distinct_logical {
        let leaf = repair["bound_run"]["run_id"]
            .as_str()
            .expect("repair leaf bound");
        let record = owner_jobs.local_pull_for_run(leaf).unwrap().unwrap();
        let claimed = record.receipt.as_ref().unwrap().claim.as_ref().unwrap();
        let binding = orbit_types::tool::WorkerInvocation {
            owner_machine_id: OWNER.into(),
            owner_workspace_id: record.destination.owner_workspace_id.clone(),
            owner_destination: record.destination.selector.clone(),
            task_id: task.clone(),
            claim_id: claimed.claim_id.clone(),
            execution: claimed.executed_on.clone(),
            bound_run_id: leaf.into(),
        };
        let bound = orbit_core::runtime::with_worker_invocation(
            owner.clone(),
            binding.clone(),
            Arc::new(RepairOwnerCoordinator(owner.clone())),
        )
        .unwrap();
        let source = owner
            .base()
            .paths()
            .repo_root
            .join(".orbit/tmp/repair-context.txt");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, "owner evidence").unwrap();
        orbit_core::adapter::tool_execution::run_tool(
            &bound,
            "orbit.task.artifact.put",
            json!({
                "id": task, "path": "repair-context.txt", "source_path": source, "model": "codex"
            }),
        )
        .unwrap();
        assert_eq!(task::get_task(bound.stored(), &task).unwrap().id, task);
        assert_eq!(
            task::get_task_artifact(bound.stored(), &task, "repair-context.txt")
                .unwrap()
                .unwrap()
                .content,
            b"owner evidence"
        );
        orbit_core::adapter::tool_execution::run_tool(&bound, "orbit.task.update", json!({
            "id": task, "execution_summary": "repair advanced through owner coordination", "model": "codex"
        })).unwrap();
        assert_eq!(
            task::get_task(owner.stored(), &task)
                .unwrap()
                .execution_summary,
            "repair advanced through owner coordination"
        );
        let mut wrong = binding;
        wrong.owner_workspace_id = "ws_catalog_owner".into();
        let wrong = orbit_core::runtime::with_worker_invocation(
            owner.clone(),
            wrong,
            Arc::new(RepairOwnerCoordinator(owner.clone())),
        )
        .unwrap();
        assert!(
            task::get_task(wrong.stored(), &task)
                .unwrap_err()
                .to_string()
                .contains("worker owner destination mismatch")
        );
    }
}

fn a_registered_owner_binds_its_partition_instead_of_its_catalog_id() {
    owner_fallback(false, false, true);
}

crate::scenario_table!(
    the_owner_drain_takes_a_repair_its_original_executor_never_pulls_scenarios,
    the_owner_drain_takes_a_repair_its_original_executor_never_pulls,
    the_owner_repairs_beside_an_implementing_leaf_and_waits_when_full,
    repair_and_backlog_share_the_owner_ceiling_with_other_pulls,
    a_registered_owner_binds_its_partition_instead_of_its_catalog_id,
    a_repair_pull_routing_failure_fails_durably_and_leaves_the_claim_repair_pending
);

/// The owner's repair worker uses its own machine as the authenticated caller.
struct RepairOwnerCoordinator(Run);

impl OwnerCoordinator for RepairOwnerCoordinator {
    fn call(
        &self,
        name: &str,
        mut input: Value,
        mut session: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        let binding = session.worker_invocation.clone().unwrap();
        input["workspace"] = json!(binding.owner_workspace_id);
        session.workspace = Some(binding.owner_workspace_id);
        session.caller_machine_id = Some(binding.execution.machine_id);
        session.transport = Some(McpTransport::SshMcp);
        session.effective_capabilities = BTreeSet::from([McpCapability::Agent]);
        orbit_core::adapter::tool_execution::execute_owner_coordination(
            &self.0, name, input, session,
        )
    }
}

/// [ORB-29594] When a single-pass owner repair pull cannot route to its owner
/// (such as the reproduced self-SSH failure), its durable run state fails
/// visibly with `last_pass_error` and `DrainPassOutcome::Failed` instead of
/// ending `Success`, and the original claim stays `repair_pending`.
fn a_repair_pull_routing_failure_fails_durably_and_leaves_the_claim_repair_pending() {
    struct SelfSshRoutingFailure;

    impl DrainOwnerTransport for SelfSshRoutingFailure {
        fn call(&self, _: &str, _: &str, _: Value) -> Result<Value, OrbitError> {
            Err(OrbitError::UnreachableDestination(format!(
                "{OWNER}: invalid input: local destination '{OWNER}' cannot be opened over SSH"
            )))
        }

        fn show_task(&self, _: &str, _: Value) -> Result<Value, OrbitError> {
            Err(OrbitError::UnreachableDestination(format!(
                "{OWNER}: invalid input: local destination '{OWNER}' cannot be opened over SSH"
            )))
        }

        fn worker_coordinator(&self) -> Arc<dyn OwnerCoordinator> {
            Arc::new(NoWorkerRoute)
        }
    }

    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    let follower_drain = pair.run_drain();
    let leaf = pair.running_leaf(&follower_drain, 1);
    let delivered = handoff(&pair.admission(&leaf));
    pair.leaf_hands_off(&leaf);
    let settled = pair.pass(&follower_drain);
    assert!(settled["error"].is_null(), "{settled}");

    let broken_owner = orbit_core::runtime::with_drain_owner_transport(
        pair.wire.owner.clone(),
        Arc::new(SelfSshRoutingFailure),
    );
    launchable_providers(&broken_owner);
    let handoff_id =
        orbit_core::app::review::accepted_task_handoff(broken_owner.stored(), &delivered.claim_id)
            .unwrap()
            .handoff_id;
    let landing = ClaimInvocation::trusted_operator(
        task.clone(),
        delivered.claim_id.clone(),
        "owner-landing".into(),
    )
    .with_handoff_observation(HandoffObservation {
        candidate: delivered.candidate.clone(),
        footprint_widening: vec![],
        required_commands: vec![],
        owner_completion_authority: None,
        review: None,
        known_red: vec![],
        light_delivery: Vec::new(),
    });
    for (id, mutation) in [
        (
            "approve-landing",
            ClaimMutation::ApproveHandoff {
                handoff_id: handoff_id.clone(),
                candidate: delivered.candidate.clone(),
            },
        ),
        (
            "dispatch-landing",
            ClaimMutation::DispatchLanding {
                handoff_id: handoff_id.clone(),
                job_run_id: None,
            },
        ),
    ] {
        task::mutate_execution_claim(broken_owner.host(), Some(&landing), id, &mutation).unwrap();
    }
    ReviewGate::record_handoff_landing(
        &orbit_core::test_support::EngineHost::new(&broken_owner),
        &orbit_engine::HandoffLandingUpdate {
            handoff_id,
            step: orbit_engine::HandoffLandingStep::Stop { repairable: true },
            observed: None,
            evidence: "PR conflicts with agent-main".into(),
        },
    )
    .unwrap();
    assert_eq!(
        pair.owner_claim(&delivered.claim_id)["claim"]["phase"],
        "repair_pending"
    );

    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let resources = broken_owner.base().global_root().join("resources");
    for (kind, name) in [
        ("jobs", "workspace_pull_pipeline"),
        ("activities", "drain_window"),
        ("activities", "pull_refill"),
        ("activities", "sleep"),
    ] {
        let file = format!("{name}.yaml");
        std::fs::create_dir_all(resources.join(kind)).unwrap();
        std::fs::copy(
            assets.join(kind).join(&file),
            resources.join(kind).join(&file),
        )
        .unwrap();
    }

    let workers = LandingWorkers::new();
    let owner_jobs = orbit_core::runtime::JobRuns::shared(
        broken_owner.stored().sqlite_store().unwrap(),
        broken_owner.base().workspace_id().unwrap(),
    );
    let auto = owner_jobs
        .insert_job_run("workspace_auto_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    orbit_core::app::run::write_run_state(
        broken_owner.stored(),
        &auto.run_id,
        &PipelineState::new(auto.run_id.clone(), auto.job_id, json!({})),
    )
    .unwrap();

    let pull = orbit_core::test_support::with_repair_owner_fallback_elapsed(|| {
        let wave = orbit_core::test_support::EngineHost::new(&broken_owner)
            .run_deterministic(
                "classify_workspace_auto_tasks",
                &json!({}),
                &json!({"run_id": auto.run_id, "max_active_leaf_runs": 4}),
                ToolContext::default(),
            )
            .expect("classify");
        wave["owner_repair_pull"]
            .as_str()
            .expect("owner repair pull started")
            .to_string()
    });
    workers.own(&pull).expect("hold repair pull worker");

    let failed = orbit_core::app::run::execute_pipeline_run_worker(&broken_owner, &pull)
        .expect_err("routing failure on single-pass repair pull must fail the run");
    assert!(
        failed.to_string().contains(&format!(
            "local destination '{OWNER}' cannot be opened over SSH"
        )),
        "{failed}"
    );
    workers.release(&pull).expect("release repair pull worker");

    let run = owner_jobs
        .get_job_run(&pull)
        .unwrap()
        .expect("repair pull job run");
    assert_eq!(
        run.state,
        JobRunState::Failed,
        "durable run state must distinguish routing failure from successful delivery: {run:#?}"
    );
    let state = orbit_core::app::run::read_run_state(broken_owner.stored(), &pull)
        .unwrap()
        .expect("repair pull durable state");
    let last_pass = state
        .pull_drain
        .drain_last_pass
        .as_ref()
        .expect("recorded last pass");
    assert_eq!(last_pass.consecutive_pass_failures, 1, "{last_pass:#?}");
    assert!(
        last_pass
            .last_pass_error
            .as_deref()
            .unwrap_or_default()
            .contains("cannot be opened over SSH"),
        "{last_pass:#?}"
    );
    let counters = state
        .pull_drain
        .drain_pass_counters
        .as_ref()
        .expect("recorded pass counters");
    assert_eq!(
        counters.outcome(orbit_types::workflow::DrainPassOutcome::Failed),
        1
    );
    assert_eq!(
        counters.outcome(orbit_types::workflow::DrainPassOutcome::Admitted),
        0
    );
    assert_eq!(
        pair.owner_claim(&delivered.claim_id)["claim"]["phase"],
        "repair_pending"
    );
}
