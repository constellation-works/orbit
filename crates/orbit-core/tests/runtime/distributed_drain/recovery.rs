//! Final recovery of claimed leaves.

use orbit_core::app::task;
use orbit_core::unit::distributed::SettlementOutcome;
use orbit_engine::{HostEnvironment, Recovery, ReviewGate, RunLifecycle};
use orbit_store::contract::{ClaimFinalRecovery, ClaimSettlementKind};
use orbit_types::workflow::{ClaimFailureClass, ShipMode};

use super::*;

const DELIVERY_BASE: &str = "agent-main";

#[derive(Debug)]
struct Checkout {
    branch: String,
    head: String,
    clean: String,
}

/// [ORB-13964, ORB-14635] The owner recovers the settled follower failure,
/// even when an unrelated local run has the same machine-local ID. Explicit
/// local and legacy bindings still use their own recorded run evidence.
#[test]
#[cfg(unix)]
fn recovery_uses_machine_bound_run_evidence_and_its_own_crew_draw() {
    use std::os::unix::fs::PermissionsExt;

    use orbit_core::app::task::{
        BLOCKED_TASK_RECOVERY_JOB, BlockedRecoveryInput, EpisodeDisposition, FinalRecoveryRecord,
    };
    use orbit_types::workflow::{ExecutorSandboxKind, FINAL_RECOVERY_CREWS_KEY};

    if !isolated(
        module_path!(),
        "recovery_uses_machine_bound_run_evidence_and_its_own_crew_draw",
    ) {
        return;
    }
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task_id = pair.claimed_task(&leaf);
    let failure = "validation failed; preserved candidate branch: fixture/candidate";
    pair.leaf_fails_with(&leaf, failure);
    pair.pass(&drain);
    assert_eq!(pair.owner_status(&task_id), "blocked");
    assert_eq!(pair.owner_claim_for_leaf(&leaf)["claim"]["phase"], "failed");

    let owner_repo = pair.wire.owner.base().paths().repo_root.clone();
    std::fs::write(owner_repo.join(".gitignore"), ".orbit/\n").unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", ".gitignore", "src"],
        vec![
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@orbit.invalid",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "base",
        ],
        vec!["branch", "fixture/candidate"],
    ] {
        let output = crate::git_test_support::run(&owner_repo, &args).expect("seed owner Git");
        assert!(output.success, "{args:?}: {}", output.stderr);
    }
    std::fs::write(
        owner_repo.join(".orbit/config.toml"),
        r#"[workflow]
default_crew = "recovery_a"
final_recovery_crews = ["recovery_a:7", "recovery_b:3"]

[crews.sol]
provider = "codex"
model = "fixture-task"

[crews.recovery_a]
provider = "codex"
model = "fixture-a"

[crews.recovery_b]
provider = "codex"
model = "fixture-b"
"#,
    )
    .unwrap();
    orbit_core::bootstrap::init::init_workspace_at_root(
        &orbit_common::Env::capture(),
        &pair.wire.owner.base().global_root(),
        orbit_core::bootstrap::init::InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("seed shipped recovery job and activities");
    let owner = calm_host(orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(
            &pair.wire.owner.base().global_root(),
            &owner_repo.join(".orbit"),
        )
        .unwrap(),
        Some(OWNER.into()),
    ));
    assert!(
        orbit_core::app::run::read_run_state(owner.stored(), &leaf)
            .unwrap()
            .is_none()
    );
    let jobs = orbit_core::runtime::JobRuns::shared(
        owner.stored().sqlite_store().unwrap(),
        owner.base().workspace_id().unwrap(),
    );
    assert!(jobs.get_job_run(&leaf).unwrap().is_none());
    let unrelated = jobs
        .insert_job_run("owner_unrelated_job", 1, Utc::now(), None, None)
        .unwrap();
    let workspace_id = owner.base().workspace_id().unwrap();
    owner.stored().sqlite_store().unwrap().with_transaction(|tx| {
        tx.connection().execute(
            "UPDATE job_runs SET run_id = ?1, resolved_crew = 'owner_only_crew', crew_model = 'gpt-6-sol' WHERE workspace_id = ?2 AND run_id = ?3",
            [leaf.as_str(), workspace_id.as_str(), unrelated.run_id.as_str()],
        ).unwrap();
        Ok(())
    }).unwrap();
    jobs.mark_job_run_running(&leaf, Utc::now(), std::process::id())
        .unwrap();
    let now = Utc::now();
    jobs.complete_job_run_step(
        &leaf,
        &JobRunStepParams {
            lock_wait_ms: None,
            step_index: 0,
            target_type: JobTargetType::Activity,
            target_id: "owner_only_step".into(),
            started_at: now,
            finished_at: now,
            duration_ms: None,
            exit_code: Some(1),
            agent_response_json: None,
            state: JobRunState::Failed,
            error_code: Some("owner_only_error".into()),
            error_message: Some("unrelated owner diagnostic".into()),
        },
    )
    .unwrap();
    jobs.finalize_job_run(&leaf, JobRunState::Failed, now, None)
        .unwrap();

    let shown = orbit_core::adapter::tool_execution::run_tool(
        &owner,
        "orbit.task.show",
        json!({"id": task_id}),
    )
    .unwrap();
    assert_eq!(shown["job_run_machine"]["machine_id"], FOLLOWER);
    assert_eq!(
        shown["resolved_crew"], "sol",
        "ORB-14635: task show must not project the colliding owner's crew"
    );
    assert_eq!(shown["crew_model"], "fixture-task");
    for input in [
        json!({"task_id": task_id}),
        json!({"task_id": task_id, "run_id": leaf}),
    ] {
        assert_eq!(
            orbit_core::test_support::EngineHost::new(&owner)
                .activity_implementer_identity(&input)
                .unwrap(),
            (None, None),
            "ORB-14635: task-derived attribution must not read a foreign run locally"
        );
    }

    // The real dispatcher selects the crew and injects execution identity;
    // only the provider's decision is deterministic in this fixture.
    let provider = pair._root.path().join("codex");
    std::fs::write(
        &provider,
        "#!/bin/sh\ncat > /dev/null\nprintf '%s\\n' '{\"schemaVersion\":1,\"status\":\"success\",\"result\":{\"decision\":\"requeue\",\"reason\":\"fixture prerequisite repaired\",\"fault\":\"infrastructure\",\"fault_evidence\":\"run fixture: the prerequisite was missing on the host\"},\"error\":null}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&provider, std::fs::Permissions::from_mode(0o755)).unwrap();
    follower_cli(&owner, "codex", "sh");
    let mut executor = owner.stored().get_executor_def("codex").unwrap().unwrap();
    executor.command = Some(provider.to_string_lossy().to_string());
    executor.sandbox = Some(ExecutorSandboxKind::Off);
    owner.stored().upsert_executor_def(&executor).unwrap();

    let views = task::blocked_recovery_view(owner.stored(), Utc::now()).unwrap();
    assert_eq!(views.len(), 1);
    let view = &views[0];
    assert_eq!(view.disposition, EpisodeDisposition::Eligible);
    assert_eq!(view.episode.failed_run_id.as_deref(), Some(leaf.as_str()));
    let input = BlockedRecoveryInput {
        task_id: task_id.clone(),
        episode_key: view.episode.key(),
        block_source: view.episode.source.as_str().to_string(),
        failed_run_id: view.episode.failed_run_id.clone(),
        observed: task::final_recovery_revision(
            owner.stored(),
            &task::get_task(owner.stored(), &task_id).unwrap(),
        )
        .unwrap(),
    };
    let job = orbit_core::app::run::show_job_catalog_entry(owner.host(), BLOCKED_TASK_RECOVERY_JOB)
        .unwrap();
    let recovery =
        orbit_core::app::run::run_job_v2_from_yaml(&owner, &job.path, input.to_json()).unwrap();
    assert!(recovery.success, "{recovery:#?}");
    let prepared = &recovery.pipeline["prepare"]["recovery"];
    assert_eq!(prepared["run_id"], leaf);
    assert_eq!(prepared["failed_step_id"], "claim_failed");
    assert_eq!(prepared["activity_name"], "");
    assert!(
        prepared["error_message"]
            .as_str()
            .unwrap()
            .contains(failure),
        "the owner supplies the settled diagnostic, including available candidate evidence: {prepared}"
    );
    let diagnostic = prepared["error_message"].as_str().unwrap();
    assert!(
        diagnostic.contains(FOLLOWER),
        "ORB-14635: recovery must name the foreign execution machine: {prepared}"
    );
    assert!(
        !diagnostic.contains("unrelated owner diagnostic"),
        "ORB-14635: recovery must not read the colliding local failure: {prepared}"
    );
    assert!(!Path::new(prepared["workspace_path"].as_str().unwrap()).exists());
    let state = orbit_core::app::run::read_run_state(owner.stored(), &recovery.run_id)
        .unwrap()
        .unwrap();
    let frozen = &state.activity_crew_draws[FINAL_RECOVERY_CREWS_KEY];
    assert_eq!(
        frozen
            .eligible_pool
            .iter()
            .map(|member| (member.name.as_str(), member.weight))
            .collect::<Vec<_>>(),
        [("recovery_a", 7), ("recovery_b", 3)]
    );
    let config = orbit_core::test_support::EngineHost::new(&owner)
        .agent_crew_config_for_input(&json!({
            "run_id": leaf,
            "job_run_id": recovery.run_id,
            "crew_config_key": FINAL_RECOVERY_CREWS_KEY,
        }))
        .unwrap()
        .unwrap();
    assert_eq!(
        config,
        orbit_core::test_support::EngineHost::new(&owner)
            .agent_crew_config_for_input(&json!({"crew": frozen.crew}))
            .unwrap()
            .unwrap()
    );
    assert_eq!(
        task::get_task(owner.stored(), &task_id)
            .unwrap()
            .status
            .to_string(),
        "backlog"
    );
    let record =
        FinalRecoveryRecord::last(&task::get_task_history(owner.stored(), &task_id).unwrap())
            .unwrap();
    assert_eq!(record.run_id, recovery.run_id);
    assert_eq!(record.decision, "requeue");
    assert_eq!(record.outcome, "requeued");
    assert!(
        orbit_core::app::run::read_run_state(owner.stored(), &leaf)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        jobs.get_job_run(&leaf).unwrap().unwrap().job_id,
        "owner_unrelated_job"
    );
    let candidate =
        crate::git_test_support::run(&owner_repo, &["rev-parse", "fixture/candidate"]).unwrap();
    assert!(candidate.success, "candidate evidence is preserved");
    assert_eq!(
        candidate.stdout.trim(),
        prepared["base_sha"].as_str().unwrap()
    );

    // Exercise the same preparation and task-show boundaries for explicit
    // local and absent legacy locations. The settled diagnostic deliberately
    // differs from the local step, so the evidence source is observable.
    for location in [
        Some(orbit_types::task::ExecutionLocation {
            machine_id: OWNER.into(),
            machine_name: Some("owner fixture".into()),
        }),
        None,
    ] {
        let local_jobs = jobs.with_execution_location(location.clone());
        let run = local_jobs
            .insert_job_run("local_failure_job", 1, Utc::now(), None, None)
            .unwrap();
        owner.stored().sqlite_store().unwrap().with_transaction(|tx| {
            tx.connection().execute(
                "UPDATE job_runs SET resolved_crew = 'recorded_local_crew', crew_model = 'gpt-6-sol' WHERE workspace_id = ?1 AND run_id = ?2",
                [workspace_id.as_str(), run.run_id.as_str()],
            ).unwrap();
            Ok(())
        }).unwrap();
        local_jobs
            .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
        local_jobs
            .complete_job_run_step(
                &run.run_id,
                &JobRunStepParams {
                    lock_wait_ms: None,
                    step_index: 0,
                    target_type: JobTargetType::Activity,
                    target_id: "local_failure_step".into(),
                    started_at: now,
                    finished_at: now,
                    duration_ms: None,
                    exit_code: Some(1),
                    agent_response_json: None,
                    state: JobRunState::Failed,
                    error_code: Some("local_failure".into()),
                    error_message: Some("local step diagnostic".into()),
                },
            )
            .unwrap();
        local_jobs
            .finalize_job_run(&run.run_id, JobRunState::Failed, Utc::now(), None)
            .unwrap();
        let task = task::add_task(
            &owner,
            orbit_core::app::task::TaskAddParams {
                title: "Local recovery evidence".into(),
                plan: "Exercise recorded run evidence".into(),
                crew: Some("sol".into()),
                complexity: orbit_types::task::TaskComplexity::Low,
                ..Default::default()
            },
        )
        .unwrap();
        orbit_core::test_support::EngineHost::new(&owner)
            .apply_task_automation_update(
                &task.id,
                orbit_engine::TaskAutomationUpdate {
                    status: Some(orbit_types::task::TaskStatus::InProgress),
                    job_run_id: Some(run.run_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        orbit_core::test_support::EngineHost::new(&owner)
            .apply_task_automation_update(
                &task.id,
                orbit_engine::TaskAutomationUpdate {
                    status: Some(orbit_types::task::TaskStatus::Blocked),
                    status_event: Some("claim_failed".into()),
                    execution_summary: Some("settled fallback diagnostic".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let task = task::get_task(owner.stored(), &task.id).unwrap();
        assert_eq!(task.job_run_machine, location);
        let shown = orbit_core::adapter::tool_execution::run_tool(
            &owner,
            "orbit.task.show",
            json!({"id": task.id}),
        )
        .unwrap();
        assert_eq!(shown["resolved_crew"], "recorded_local_crew");
        assert_eq!(shown["crew_model"], "gpt-6-sol");
        assert_eq!(
            orbit_core::test_support::EngineHost::new(&owner)
                .activity_implementer_identity(&json!({"task_id": task.id}))
                .unwrap(),
            (Some("codex".into()), Some("codex".into()))
        );
        let view = task::blocked_recovery_view(owner.stored(), Utc::now())
            .unwrap()
            .into_iter()
            .find(|view| view.episode.task_id == task.id)
            .unwrap();
        let input = BlockedRecoveryInput {
            task_id: task.id.clone(),
            episode_key: view.episode.key(),
            block_source: view.episode.source.as_str().into(),
            failed_run_id: view.episode.failed_run_id,
            observed: task::final_recovery_revision(owner.stored(), &task).unwrap(),
        };
        let recovery =
            orbit_core::app::run::run_job_v2_from_yaml(&owner, &job.path, input.to_json()).unwrap();
        assert!(recovery.success, "{recovery:#?}");
        let prepared = &recovery.pipeline["prepare"]["recovery"];
        assert_eq!(prepared["failed_step_id"], "local_failure_step");
        assert_eq!(prepared["activity_name"], "local_failure_job");
        assert_eq!(prepared["error_message"], "local step diagnostic");
    }
}

/// [ORB-14635] A foreign binding must neither borrow completion evidence
/// from a successful local collision nor be vetoed by its live process.
#[test]
fn a_foreign_run_cannot_supply_or_veto_completion_evidence() {
    use orbit_core::app::task::TaskUpdateParams;
    use orbit_types::task::TaskStatus;

    if !isolated(
        module_path!(),
        "a_foreign_run_cannot_supply_or_veto_completion_evidence",
    ) {
        return;
    }
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    pair.leaf_fails_with(&leaf, "follower stopped");
    pair.pass(&drain);
    let owner = &pair.wire.owner;
    let jobs = orbit_core::runtime::JobRuns::shared(
        owner.stored().sqlite_store().unwrap(),
        owner.base().workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run("unrelated_delivery", 1, Utc::now(), None, None)
        .unwrap();
    let workspace = owner.base().workspace_id().unwrap();
    owner
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            tx.connection()
                .execute(
                    "UPDATE job_runs SET run_id = ?1 WHERE workspace_id = ?2 AND run_id = ?3",
                    [leaf.as_str(), workspace.as_str(), run.run_id.as_str()],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    jobs.mark_job_run_running(&leaf, Utc::now(), std::process::id())
        .unwrap();
    jobs.finalize_job_run(&leaf, JobRunState::Success, Utc::now(), None)
        .unwrap();
    for status in [TaskStatus::InProgress, TaskStatus::Review] {
        task::update_task_as_human(
            owner,
            &task,
            TaskUpdateParams {
                status: Some(status),
                plan: Some("Verify completion evidence".into()),
                execution_summary: Some(String::new()),
                ..Default::default()
            },
            "human:fixture".into(),
        )
        .unwrap();
    }
    assert!(
        task::update_task_as_human(
            owner,
            &task,
            TaskUpdateParams {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
            "human:fixture".into()
        )
        .is_err(),
        "ORB-14635: a successful local collision must not supply evidence for a foreign task"
    );
    assert_eq!(
        task::get_task(owner.stored(), &task).unwrap().status,
        TaskStatus::Review
    );

    // Seed the other collision shape with the same verified live process.
    // Re-delivering Start to a terminal run is deliberately a no-op.
    owner.stored().sqlite_store().unwrap().with_transaction(|tx| {
        tx.connection().execute(
            "UPDATE job_runs SET state = 'running', finished_at = NULL, duration_ms = NULL WHERE workspace_id = ?1 AND run_id = ?2",
            [workspace.as_str(), leaf.as_str()],
        ).unwrap();
        Ok(())
    }).unwrap();
    assert_eq!(
        jobs.get_job_run(&leaf).unwrap().unwrap().state,
        JobRunState::Running
    );
    task::update_task_as_human(
        owner,
        &task,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            execution_summary: Some("Follower stopped; work independently verified".into()),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .expect("ORB-14635: an unrelated live local run must not veto foreign completion");
    assert_eq!(
        task::get_task(owner.stored(), &task).unwrap().status,
        TaskStatus::Done
    );
    assert_eq!(
        jobs.get_job_run(&leaf).unwrap().unwrap().state,
        JobRunState::Running
    );
}

/// [ORB-13907] A claimed leaf's final-recovery decision never touches the
/// owner's task from the follower: it rides on the leaf's failure settlement,
/// and the owner applies it once its journal has failed the claim. A replayed
/// settlement changes nothing more.
#[test]
fn a_claimed_leaf_final_recovery_decision_is_applied_by_the_owner_through_settlement() {
    if !isolated(
        module_path!(),
        "a_claimed_leaf_final_recovery_decision_is_applied_by_the_owner_through_settlement",
    ) {
        return;
    }
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let mut state = pair
        .follower_jobs
        .read_run_state(&leaf)
        .unwrap()
        .unwrap_or_else(|| PipelineState::new(leaf.clone(), LEAF_JOB.into(), json!({})));
    state.final_recovery = Some(FinalRecoveryCheckpoint {
        fault: Default::default(),
        key: FinalRecoveryKey {
            run_id: leaf.clone(),
            attempt: 1,
        },
        failed_step_id: "implement".into(),
        task_id: task.clone(),
        observed: None,
        repair_commit: None,
        resume_context: None,
        base_ref: Some("main".into()),
        admitted_at: Utc::now(),
        decision: Some(FinalRecoveryDecision::Reject {
            reason: "the task contradicts its own criteria".into(),
            evidence: "criterion 1 forbids the change criterion 2 requires".into(),
        }),
        outcome: Some(FinalRecoveryCheckpointOutcome::Settled {
            detail: "recorded for the claim settlement".into(),
        }),
    });
    orbit_core::app::run::write_run_state(pair.follower.stored(), &leaf, &state).unwrap();
    // The leaf ran, its final recovery decided, and the run failed.
    pair.leaf_fails_with(&leaf, "implement failed");
    let before = pair.owner_task(&task);
    // The owner's task as the settlement arrives: everything the follower
    // did during its pass, before the owner applied the decision.
    let owner = pair.wire.owner.clone();
    let task_id = task.clone();
    let at_settlement = Arc::new(Mutex::new(None));
    let seen = at_settlement.clone();
    *pair.wire.before_settle.lock().unwrap() = Some(Box::new(move || {
        let task = orbit_core::adapter::tool_execution::run_tool(
            &owner,
            "orbit.task.show",
            json!({"id": task_id}),
        );
        *seen.lock().unwrap() = Some(task.expect("owner task at settlement"));
    }));

    let settled = pair.pass(&drain);
    assert!(
        !launch_refused(&settled),
        "a failed leaf is settled, not relaunched: {settled}"
    );
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 1, "{settles:?}");
    let carried = &settles[0]["settlement"]["Fail"]["final_recovery"];
    assert_eq!(carried["run_id"], leaf.as_str(), "{settles:?}");
    assert_eq!(carried["decision"]["decision"], "reject", "{settles:?}");
    assert_eq!(
        settles[0]["settlement"]["Fail"]["failure"]["class"], "task_input",
        "a rejected task is the task's own failure: {settles:?}"
    );
    let at_settlement = at_settlement
        .lock()
        .unwrap()
        .take()
        .expect("the settlement reached the owner");
    assert_eq!(
        at_settlement, before,
        "the follower wrote nothing to the owner's task before the owner settled"
    );

    assert_eq!(pair.owner_claim_for_leaf(&leaf)["claim"]["phase"], "failed");
    let applied = pair.owner_task(&task);
    assert_eq!(applied["status"], "rejected", "{applied:#}");
    let header = format!("final_recovery run_id={leaf} decision=reject");
    let recorded = |task: &Value| {
        task["comments"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|comment| {
                comment["message"]
                    .as_str()
                    .is_some_and(|message| message.starts_with(&header))
            })
            .count()
    };
    assert_eq!(recorded(&applied), 1, "{applied:#}");

    let replay = pair
        .wire
        .call("", "orbit.drain.claim.settle", settles[0].clone())
        .expect("a replayed settlement answers with the recorded outcome");
    assert_eq!(replay["phase"], "failed", "{replay}");
    let after = pair.owner_task(&task);
    for field in ["status", "comments", "history"] {
        assert_eq!(after[field], applied[field], "{field} changed on replay");
    }
}

/// [ORB-15292] A claimed leaf's final recovery may record a friction. The
/// bridge keeps it on the owner as `claim_friction` history, which advances
/// the task's update time but is no lifecycle change: the recovery's requeue,
/// carried by the failure settlement, still returns the task to the backlog.
#[test]
fn a_friction_the_claimed_recovery_records_leaves_its_requeue_standing() {
    use orbit_core::app::task::FINAL_RECOVERY_REQUEUED_EVENT;
    use orbit_types::task::TaskStatus;
    use orbit_types::tool::WorkerInvocation;

    use super::claimed_review::ToOwner;

    if !isolated(
        module_path!(),
        "a_friction_the_claimed_recovery_records_leaves_its_requeue_standing",
    ) {
        return;
    }
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let owner = &pair.wire.owner;
    let record = pair.admission(&leaf);
    let claim = record.receipt.as_ref().unwrap().claim.clone().unwrap();
    // The leaf's worker, as its final-recovery agent calls the owner.
    let bound = orbit_core::runtime::with_worker_invocation(
        pair.follower.clone(),
        WorkerInvocation {
            owner_machine_id: OWNER.into(),
            owner_workspace_id: record.destination.owner_workspace_id.clone(),
            owner_destination: record.destination.selector.clone(),
            task_id: claim.task_id.clone(),
            claim_id: claim.claim_id.clone(),
            execution: claim.executed_on.clone(),
            bound_run_id: leaf.clone(),
        },
        Arc::new(ToOwner(owner.clone())),
    )
    .unwrap();
    let observed = task::final_recovery_revision(
        owner.stored(),
        &task::get_task(owner.stored(), &task).unwrap(),
    )
    .unwrap();

    orbit_core::adapter::tool_execution::run_tool(
        &bound,
        "orbit.friction.add",
        json!({"body": "The golden fixtures timed out.", "model": "codex"}),
    )
    .expect("the recovery records a friction during the claim");
    let history = task::get_task_history(owner.stored(), &task).unwrap();
    assert_eq!(
        history.last().map(|entry| entry.event.as_str()),
        Some("claim_friction"),
        "{history:#?}"
    );
    let current = task::final_recovery_revision(
        owner.stored(),
        &task::get_task(owner.stored(), &task).unwrap(),
    )
    .unwrap();
    assert!(
        current.updated_at > observed.updated_at,
        "the friction must advance the owner's update time"
    );
    assert!(
        !current.changed_since(&observed),
        "a friction the recovery records is not a lifecycle change"
    );

    let mut state = pair
        .follower_jobs
        .read_run_state(&leaf)
        .unwrap()
        .unwrap_or_else(|| PipelineState::new(leaf.clone(), LEAF_JOB.into(), json!({})));
    state.final_recovery = Some(FinalRecoveryCheckpoint {
        fault: Default::default(),
        key: FinalRecoveryKey {
            run_id: leaf.clone(),
            attempt: 1,
        },
        failed_step_id: "implement".into(),
        task_id: task.clone(),
        observed: None,
        repair_commit: None,
        resume_context: None,
        base_ref: Some("main".into()),
        admitted_at: Utc::now(),
        decision: Some(FinalRecoveryDecision::Requeue {
            after: None,
            reason: "the goldens now pass on the unchanged candidate".into(),
        }),
        outcome: Some(FinalRecoveryCheckpointOutcome::Settled {
            detail: "recorded for the claim settlement".into(),
        }),
    });
    orbit_core::app::run::write_run_state(pair.follower.stored(), &leaf, &state).unwrap();
    pair.leaf_fails_with(&leaf, "golden fixtures failed");
    pair.pass(&drain);

    // The owner applied the requeue; the same pass may then pull the task
    // again under a new claim.
    let claims = pair.owner_claims();
    let settled = claims
        .iter()
        .find(|entry| entry["claim"]["claim_id"] == claim.claim_id.as_str())
        .expect("the leaf's claim");
    assert_eq!(settled["claim"]["phase"], "failed", "{settled:#}");
    let applied = pair.owner_task(&task);
    let comments = comments_of(&applied);
    assert!(
        comments.contains(&format!(
            "final_recovery run_id={leaf} decision=requeue outcome=requeued"
        )),
        "{comments}"
    );
    let requeued = task::get_task_history(owner.stored(), &task)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == FINAL_RECOVERY_REQUEUED_EVENT)
        .expect("the requeue is recorded");
    assert_eq!(
        requeued.to_status,
        Some(TaskStatus::Backlog),
        "{requeued:?}"
    );
}

/// [ORB-16727] A claimed PR leaf that exhausted its review budget escalates
/// with the owner's `task requeue`, never with a resume of the leaf: generic
/// resume cannot carry the claim to a new run. Run as its action names it,
/// the requeue returns the task to the backlog. Its next claim is a new owner
/// admission bound to its own leaf and is offered the candidate the failed
/// claim kept. `landing_repair::requeued` executes such a continuation
/// through the bound worker to its handoff.
#[test]
fn an_exhausted_claimed_review_requeues_onto_a_new_claim() {
    use orbit_types::workflow::{ReviewBudget, ReviewLedger};

    if !isolated(
        module_path!(),
        "an_exhausted_claimed_review_requeues_onto_a_new_claim",
    ) {
        return;
    }
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let first = pair
        .admission(&leaf)
        .receipt
        .and_then(|receipt| receipt.claim)
        .expect("claim");

    // The leaf's before-PR review spent its claim's whole budget on the
    // candidate it synchronized.
    let follower_workspace = pair.follower.base().workspace_id().unwrap();
    let mut ledger = ReviewLedger::new(
        &format!("{follower_workspace}/{task}/main/{}", first.claim_id),
        vec![task.clone()],
        ReviewBudget { minutes: 30 },
        Utc::now(),
    );
    ledger.consumed_seconds = 1_800;
    pair.follower
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            orbit_core::test_support::review_ledger::import_claimed_ledger(
                tx,
                &follower_workspace,
                &ledger,
            )
        })
        .unwrap();
    let branch = format!("orbit/{task}-kept");
    let head = "e".repeat(40);
    let base = "c".repeat(40);
    let mut state = pair
        .follower_jobs
        .read_run_state(&leaf)
        .unwrap()
        .unwrap_or_else(|| PipelineState::new(leaf.clone(), LEAF_JOB.into(), json!({})));
    for (step, output) in [
        ("commit", json!({"commit_sha": head})),
        (
            "prepare_branch",
            json!({"head": branch, "head_sha": head, "base": "main", "base_sha": base}),
        ),
        (
            "sync_base",
            json!({"head": branch, "head_sha": head, "base": "main", "base_sha": base}),
        ),
        ("review_gate_admit", json!({"admitted": true})),
    ] {
        state.pipeline[step] = output;
    }
    state.final_recovery = Some(FinalRecoveryCheckpoint {
        fault: Default::default(),
        key: FinalRecoveryKey {
            run_id: leaf.clone(),
            attempt: 1,
        },
        failed_step_id: "review_gate_settle".into(),
        task_id: task.clone(),
        observed: None,
        repair_commit: None,
        resume_context: None,
        base_ref: Some("main".into()),
        admitted_at: Utc::now(),
        decision: Some(FinalRecoveryDecision::Escalate {
            act: None,
            diagnosis: "review budget exhausted".into(),
            human_action: "Authorize a review reset".into(),
            summary: None,
        }),
        outcome: Some(FinalRecoveryCheckpointOutcome::Settled {
            detail: "recorded for the claim settlement".into(),
        }),
    });
    orbit_core::app::run::write_run_state(pair.follower.stored(), &leaf, &state).unwrap();
    pair.leaf_fails_with(
        &leaf,
        "review_budget_exhausted: review_minutes_exhausted for this claim's lineage",
    );
    pair.pass_over(&drain, json!({"window_expired": true}));
    assert_eq!(
        pair.owner_claim(&first.claim_id)["claim"]["phase"],
        "failed"
    );
    assert_eq!(pair.owner_status(&task), "blocked");

    let comments = comments_of(&pair.owner_task(&task));
    let requeue = format!("task requeue {task} --reason ");
    assert!(
        comments.contains(&requeue) && comments.contains("continues the candidate this claim kept"),
        "the escalation names the owner's requeue onto the kept candidate: {comments}"
    );
    assert!(
        !comments.contains(&format!("job resume {leaf}"))
            && !comments.contains("task review-reset"),
        "a claimed leaf is never reset and resumed: {comments}"
    );

    // The operator runs the requeue the action names.
    task::requeue_task_as_operator(
        &pair.wire.owner,
        &task,
        "requeue after the claimed leaf exhausted its review budget",
        task::OperatorRequeueDisposition::Resume,
        None,
    )
    .expect("the owner requeues the blocked task");
    assert_eq!(pair.owner_status(&task), "backlog");

    let drain = pair.run_drain();
    let next = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&next), task, "the task is pulled again");
    let record = pair.admission(&next);
    let second = record
        .receipt
        .as_ref()
        .and_then(|receipt| receipt.claim.clone())
        .expect("a new claim");
    assert_ne!(
        second.claim_id, first.claim_id,
        "the continuation is a new admission"
    );
    assert_eq!(record.leaf_run_id.as_deref(), Some(next.as_str()));
    assert_eq!(
        pair.owner_claim(&second.claim_id)["bound_run"]["run_id"],
        next.as_str(),
        "the owner binds the new claim to the new leaf only"
    );
    let offered = super::candidate_carry::claim_candidate(&pair, &next)
        .expect("the requeue keeps the candidate");
    assert_eq!(
        (offered.branch.as_str(), offered.head_sha.as_str()),
        (branch.as_str(), head.as_str())
    );

    assert_eq!(
        pair.owner_claim(&first.claim_id)["claim"]["phase"],
        "failed",
        "the failed claim never regains authority"
    );
}

/// [ORB-16770] A claimed leaf that failed before its commit keeps no
/// candidate: the owner's task records none, and its requeue says nothing is
/// resumed. One that kept a candidate has it recorded on the task; once the
/// task's specification changes its requeue is refused, as a published
/// candidate's is, and `--discard-candidate` makes the next claim implement
/// fresh.
#[test]
fn a_claimed_requeue_resumes_only_a_kept_candidate_the_task_still_answers_to() {
    use orbit_types::task::CLAIM_CANDIDATE_KEPT_EVENT;

    if !isolated(
        module_path!(),
        "a_claimed_requeue_resumes_only_a_kept_candidate_the_task_still_answers_to",
    ) {
        return;
    }
    let pair = Pair::new(1);
    let kept_records = |task: &str| {
        task::get_task_history(pair.wire.owner.stored(), task)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.event == CLAIM_CANDIDATE_KEPT_EVENT)
            .count()
    };

    // The implementer failed before the leaf committed anything.
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    pair.leaf_fails_with(&leaf, "the implementer failed before committing");
    pair.pass_over(&drain, json!({"window_expired": true}));
    assert_eq!(pair.owner_status(&task), "blocked");
    assert_eq!(kept_records(&task), 0, "no candidate, no record");
    let requeued = task::requeue_task_as_operator(
        &pair.wire.owner,
        &task,
        "nothing to keep",
        task::OperatorRequeueDisposition::Resume,
        None,
    )
    .expect("the owner requeues the blocked task");
    assert!(requeued["resumes"].is_null(), "{requeued:#}");
    assert!(
        requeued["next_step"]
            .as_str()
            .unwrap()
            .contains("no published or kept candidate"),
        "{requeued:#}"
    );

    // The next leaf commits and pushes its candidate, then fails.
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), task, "the task is pulled again");
    let branch = format!("orbit/{task}-kept");
    let head = "e".repeat(40);
    let base = "c".repeat(40);
    let mut state = pair
        .follower_jobs
        .read_run_state(&leaf)
        .unwrap()
        .unwrap_or_else(|| PipelineState::new(leaf.clone(), LEAF_JOB.into(), json!({})));
    for (step, output) in [
        ("commit", json!({"commit_sha": head})),
        (
            "prepare_branch",
            json!({"head": branch, "head_sha": head, "base": "main", "base_sha": base}),
        ),
        (
            "sync_base",
            json!({"head": branch, "head_sha": head, "base": "main", "base_sha": base}),
        ),
        ("review_gate_admit", json!({"applies": false})),
        ("review_gate_settle", json!({"applies": false})),
        ("validate", json!({"decision": "passed"})),
        ("push", json!({"branch": branch, "local_sha": head})),
    ] {
        state.pipeline[step] = output;
    }
    orbit_core::app::run::write_run_state(pair.follower.stored(), &leaf, &state).unwrap();
    pair.leaf_fails_with(&leaf, "pr_open failed after the push");
    pair.pass_over(&drain, json!({"window_expired": true}));
    assert_eq!(pair.owner_status(&task), "blocked");
    assert_eq!(kept_records(&task), 1, "the kept candidate is recorded");

    // The operator rewrites the task: the candidate implements the old one.
    task::update_task_as_human(
        &pair.wire.owner,
        &task,
        orbit_core::app::task::TaskUpdateParams {
            description: Some("A rewritten task the candidate does not implement.".into()),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .expect("the operator edits the task");
    let refused = task::requeue_task_as_operator(
        &pair.wire.owner,
        &task,
        "keep the candidate",
        task::OperatorRequeueDisposition::Resume,
        None,
    )
    .expect_err("a candidate the task outgrew is not resumed");
    let refused = refused.to_string();
    assert!(
        refused.contains("specification changed")
            && refused.contains(&head)
            && refused.contains("--discard-candidate"),
        "{refused}"
    );
    assert_eq!(pair.owner_status(&task), "blocked", "nothing was changed");
    let owner = &pair.wire.owner;
    let freshness = || {
        orbit_core::test_support::EngineHost::new(owner)
            .kept_claim_candidate(&task)
            .unwrap()
            .expect("the claim kept a candidate")
            .fresh
            .map(|(reason, _)| reason)
    };
    assert_eq!(
        freshness(),
        Some(orbit_store::contract::CandidateFreshReason::SpecChanged)
    );
    assert!(
        task::task_has_discardable_candidate(
            owner,
            &task::get_task(owner.stored(), &task).unwrap()
        )
        .unwrap(),
        "a spec-changed candidate is discardable"
    );

    let discarded = task::requeue_task_as_operator(
        &pair.wire.owner,
        &task,
        "start over on the rewritten task",
        task::OperatorRequeueDisposition::DiscardCandidate,
        None,
    )
    .expect("the owner discards the candidate");
    assert!(discarded["resumes"].is_null(), "{discarded:#}");
    assert_eq!(discarded["candidate_discarded"], true, "{discarded:#}");
    // The discard outranks the spec change, so nothing is left to discard.
    assert_eq!(
        freshness(),
        Some(orbit_store::contract::CandidateFreshReason::Discarded)
    );
    assert!(
        !task::task_has_discardable_candidate(
            owner,
            &task::get_task(owner.stored(), &task).unwrap()
        )
        .unwrap(),
        "a discarded candidate is no longer discardable"
    );
    let repeated = task::requeue_task_as_operator(
        owner,
        &task,
        "again",
        task::OperatorRequeueDisposition::DiscardCandidate,
        Some("dashboard"),
    )
    .expect_err("a repeated discard has nothing to discard");
    assert!(
        repeated.to_string().contains("no candidate to discard"),
        "{repeated}"
    );
    let drain = pair.run_drain();
    let next = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&next), task, "the task is pulled again");
    assert!(
        super::candidate_carry::claim_candidate(&pair, &next).is_none(),
        "the next claim implements fresh"
    );
}

/// [ORB-16782] Claim A keeps a durable candidate. Claim B then fails before
/// keeping one. Requeue of B reports the candidate the next admission offers,
/// not "nothing was recorded". A specification change refuses that same
/// candidate, and discarding it leaves the following claim nothing to resume.
#[test]
fn a_later_candidateless_claim_requeues_onto_the_kept_candidate() {
    if !isolated(
        module_path!(),
        "a_later_candidateless_claim_requeues_onto_the_kept_candidate",
    ) {
        return;
    }
    let pair = Pair::new(1);
    let requeue_note = |task: &str| {
        task::get_task_history(pair.wire.owner.stored(), task)
            .unwrap()
            .into_iter()
            .rev()
            .find(|entry| entry.event == "operator_requeued")
            .and_then(|entry| entry.note)
            .unwrap_or_default()
    };

    // Claim A commits and pushes its candidate, then fails.
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let branch = format!("orbit/{task}-kept");
    let head = "e".repeat(40);
    let base = "c".repeat(40);
    let mut state = pair
        .follower_jobs
        .read_run_state(&leaf)
        .unwrap()
        .unwrap_or_else(|| PipelineState::new(leaf.clone(), LEAF_JOB.into(), json!({})));
    for (step, output) in [
        ("commit", json!({"commit_sha": head})),
        (
            "prepare_branch",
            json!({"head": branch, "head_sha": head, "base": "main", "base_sha": base}),
        ),
        (
            "sync_base",
            json!({"head": branch, "head_sha": head, "base": "main", "base_sha": base}),
        ),
        ("review_gate_admit", json!({"applies": false})),
        ("review_gate_settle", json!({"applies": false})),
        ("validate", json!({"decision": "passed"})),
        ("push", json!({"branch": branch, "local_sha": head})),
    ] {
        state.pipeline[step] = output;
    }
    orbit_core::app::run::write_run_state(pair.follower.stored(), &leaf, &state).unwrap();
    pair.leaf_fails_with(&leaf, "pr_open failed after the push");
    pair.pass_over(&drain, json!({"window_expired": true}));
    assert_eq!(pair.owner_status(&task), "blocked");

    let kept = task::requeue_task_as_operator(
        &pair.wire.owner,
        &task,
        "keep the pushed candidate",
        task::OperatorRequeueDisposition::Resume,
        None,
    )
    .expect("the owner requeues onto the candidate claim A kept");
    assert_eq!(kept["resumes"]["source"], "claim", "{kept:#}");
    assert_eq!(kept["resumes"]["head_sha"], head.as_str(), "{kept:#}");
    assert_eq!(kept["resumes"]["branch"], branch.as_str(), "{kept:#}");
    assert!(
        requeue_note(&task).contains("its claim kept"),
        "the keeping claim is the stopped run: {}",
        requeue_note(&task)
    );

    // Claim B fails before it produces a candidate, as a worktree setup
    // failure does. Admission still offered A's candidate to this claim.
    let drain = pair.run_drain();
    let later = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&later), task, "the task is pulled again");
    let offered = super::candidate_carry::claim_candidate(&pair, &later)
        .expect("claim B is offered the candidate A kept");
    assert_eq!(
        (offered.branch.as_str(), offered.head_sha.as_str()),
        (branch.as_str(), head.as_str())
    );
    pair.leaf_fails_with(&later, "worktree setup failed before a candidate");
    pair.pass_over(&drain, json!({"window_expired": true}));
    assert_eq!(pair.owner_status(&task), "blocked");

    let again = task::requeue_task_as_operator(
        &pair.wire.owner,
        &task,
        "the later claim kept nothing",
        task::OperatorRequeueDisposition::Resume,
        None,
    )
    .expect("requeue still names the candidate the next claim resumes");
    assert_eq!(again["resumes"]["source"], "claim", "{again:#}");
    assert_eq!(again["resumes"]["head_sha"], head.as_str(), "{again:#}");
    assert_eq!(again["resumes"]["branch"], branch.as_str(), "{again:#}");
    assert_eq!(again["resumes"]["host_local"], false, "{again:#}");
    assert!(
        !again["next_step"]
            .as_str()
            .unwrap()
            .contains("no published or kept candidate"),
        "{again:#}"
    );
    assert!(
        requeue_note(&task).contains("an earlier claim kept")
            && requeue_note(&task).contains(&head),
        "a candidate-less later claim is not named as the keeper: {}",
        requeue_note(&task)
    );

    // The next admission offers that same candidate.
    let drain = pair.run_drain();
    let next = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&next), task, "the task is pulled again");
    let offered = super::candidate_carry::claim_candidate(&pair, &next)
        .expect("admission offers the candidate requeue reported");
    assert_eq!(
        (offered.branch.as_str(), offered.head_sha.as_str()),
        (branch.as_str(), head.as_str())
    );

    // That claim also ends without a candidate, so the effective one is
    // still A's when the operator changes the specification.
    pair.leaf_fails_with(&next, "worktree setup failed before a candidate");
    pair.pass_over(&drain, json!({"window_expired": true}));
    assert_eq!(pair.owner_status(&task), "blocked");
    task::update_task_as_human(
        &pair.wire.owner,
        &task,
        orbit_core::app::task::TaskUpdateParams {
            description: Some("A rewritten task the candidate does not implement.".into()),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .expect("the operator edits the task");
    let refused = task::requeue_task_as_operator(
        &pair.wire.owner,
        &task,
        "keep the candidate",
        task::OperatorRequeueDisposition::Resume,
        None,
    )
    .expect_err("a candidate the task outgrew is not resumed");
    let refused = refused.to_string();
    assert!(
        refused.contains("specification changed")
            && refused.contains(&head)
            && refused.contains("--discard-candidate"),
        "{refused}"
    );
    assert_eq!(pair.owner_status(&task), "blocked", "nothing was changed");

    let discarded = task::requeue_task_as_operator(
        &pair.wire.owner,
        &task,
        "start over on the rewritten task",
        task::OperatorRequeueDisposition::DiscardCandidate,
        None,
    )
    .expect("the owner discards the candidate");
    assert!(discarded["resumes"].is_null(), "{discarded:#}");
    assert_eq!(discarded["candidate_discarded"], true, "{discarded:#}");
    let drain = pair.run_drain();
    let fresh = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&fresh), task, "the task is pulled again");
    assert!(
        super::candidate_carry::claim_candidate(&pair, &fresh).is_none(),
        "a discarded candidate is not offered for resumption"
    );
}

/// A failure receipt is durable before best-effort recovery starts. Exercise
/// that interrupted boundary directly, then deliver the exact settlement over
/// the worker API after an operator has acted (or without any intervention).
#[test]
fn interrupted_claim_recovery_is_fenced_to_the_winning_failure_revision() {
    use orbit_core::app::task::TaskUpdateParams;
    use orbit_store::contract::ClaimFinalRecovery;
    use orbit_types::task::TaskStatus;

    if !isolated(
        module_path!(),
        "interrupted_claim_recovery_is_fenced_to_the_winning_failure_revision",
    ) {
        return;
    }
    for decision in [
        FinalRecoveryDecision::Reject {
            reason: "invalid request".into(),
            evidence: "conflicting criteria".into(),
        },
        FinalRecoveryDecision::Archive {
            reason: "obsolete request".into(),
        },
        FinalRecoveryDecision::Requeue {
            after: None,
            reason: "prerequisite repaired".into(),
        },
    ] {
        for intervention in ["description", "criteria", "episode", "none"] {
            let pair = Pair::with_crews(&[Some("sol")]);
            let drain = pair.run_drain();
            let leaf = pair.running_leaf(&drain, 1);
            let record = pair.admission(&leaf);
            let claim = record.receipt.as_ref().unwrap().claim.as_ref().unwrap();
            let owner = &pair.wire.owner;
            let evidence = ClaimEvidence {
                summary: Some("implementation failed".into()),
                final_recovery: Some(ClaimFinalRecovery {
                    fault: Default::default(),
                    run_id: leaf.clone(),
                    decision: decision.clone(),
                }),
                ..Default::default()
            };
            let context = ClaimInvocation::trusted_worker(
                claim.task_id.clone(),
                claim.claim_id.clone(),
                FOLLOWER.into(),
                Some(ClaimRun {
                    machine_id: FOLLOWER.into(),
                    run_id: leaf.clone(),
                }),
            );
            task::mutate_execution_claim(
                owner.host(),
                Some(&context),
                &format!("pull-fail:{}", claim.claim_id),
                &ClaimMutation::Fail(evidence.clone()),
            )
            .unwrap();
            assert_eq!(
                task::get_task(owner.stored(), &claim.task_id)
                    .unwrap()
                    .status,
                TaskStatus::Blocked
            );
            // No recovery marker exists yet: this is the winning committed
            // failure, interrupted before its best-effort applier ran.
            match intervention {
                "description" | "criteria" => {
                    task::update_task_as_human(
                        owner,
                        &claim.task_id,
                        TaskUpdateParams {
                            description: (intervention == "description")
                                .then(|| "operator revised request".into()),
                            acceptance_criteria: (intervention == "criteria")
                                .then(|| vec!["operator revised criterion".into()]),
                            ..Default::default()
                        },
                        "human:fixture".into(),
                    )
                    .unwrap();
                }
                "episode" => {
                    for status in [
                        TaskStatus::Backlog,
                        TaskStatus::InProgress,
                        TaskStatus::Blocked,
                    ] {
                        task::update_task_as_human(
                            owner,
                            &claim.task_id,
                            TaskUpdateParams {
                                status: Some(status),
                                ..Default::default()
                            },
                            "human:fixture".into(),
                        )
                        .unwrap();
                    }
                }
                _ => {
                    // Run bookkeeping may advance updated_at without granting
                    // a new lifecycle episode or invalidating this recovery.
                    task::update_task_as_human(
                        owner,
                        &claim.task_id,
                        TaskUpdateParams {
                            execution_summary: Some("settlement transport retried".into()),
                            ..Default::default()
                        },
                        "human:fixture".into(),
                    )
                    .unwrap();
                }
            }
            let input = json!({"claim_id": claim.claim_id, "run_id": leaf, "settlement": {"Fail": evidence}});
            let before = task::get_task(owner.stored(), &claim.task_id).unwrap();
            let replay = pair
                .wire
                .call("", "orbit.drain.claim.settle", input.clone())
                .unwrap();
            assert_eq!(replay["phase"], "failed");
            let after = task::get_task(owner.stored(), &claim.task_id).unwrap();
            if intervention == "none" {
                let expected = match decision {
                    FinalRecoveryDecision::Reject { .. } => TaskStatus::Rejected,
                    FinalRecoveryDecision::Archive { .. } => TaskStatus::Archived,
                    _ => TaskStatus::Backlog,
                };
                assert_eq!(after.status, expected, "unchanged failure resumes recovery");
            } else {
                assert_eq!(
                    after.status,
                    TaskStatus::Blocked,
                    "stale {decision:?} overrode {intervention}"
                );
                assert_eq!(after.description, before.description);
                assert_eq!(after.acceptance_criteria, before.acceptance_criteria);
            }
            let history = task::get_task_history(owner.stored(), &claim.task_id).unwrap();
            let comments = task::get_task_comments(owner.stored(), &claim.task_id).unwrap();
            pair.wire
                .call("", "orbit.drain.claim.settle", input)
                .unwrap();
            assert_eq!(
                task::get_task_history(owner.stored(), &claim.task_id).unwrap(),
                history
            );
            assert_eq!(
                task::get_task_comments(owner.stored(), &claim.task_id).unwrap(),
                comments
            );
        }
    }
}

/// [ORB-32197] A claimed `complete_no_diff` is judged against the owner's
/// configured delivery base. PR delivery uses the remote-tracking ref, so
/// evidence that has landed on the bare origin is accepted while the
/// same-named local branch stays stale and is not moved. Local delivery
/// keeps that local branch and does not fetch. A commit the remote does not
/// have, a missing ref or remote, and a failure revision the operator has
/// moved all stay refused, and a second settlement writes nothing more.
#[test]
fn claimed_complete_no_diff_uses_the_configured_delivery_base() {
    if !isolated(
        module_path!(),
        "claimed_complete_no_diff_uses_the_configured_delivery_base",
    ) {
        return;
    }
    pr_evidence_on_the_remote_reaches_review_without_moving_the_local_branch();
    pr_evidence_absent_from_the_remote_is_refused_after_one_refresh();
    pr_missing_ref_or_remote_is_refused_without_a_fetch();
    local_delivery_uses_the_local_branch_and_does_not_fetch();
    a_moved_failure_revision_is_refused_without_a_fetch();
    an_absorbed_sync_base_failure_completes_to_review_through_settlement();
    an_escalated_final_recovery_settlement_still_counts_as_failure();
    a_sync_base_conflict_without_a_no_diff_decision_still_releases();
}

fn pr_evidence_on_the_remote_reaches_review_without_moving_the_local_branch() {
    let pair = bound_owner(ShipMode::Pr);
    let repo = pair.owner_repo.clone();
    let (drain, leaf, task) = admitted(&pair);
    let stale = seed_local_base(&repo);
    attach_origin(&repo);
    let evidence = publish_then_rewind(&repo, &stale);
    let before = checkout_of(&repo);
    assert_eq!(tracking_tip(&repo), stale, "tracking starts stale");

    let settled = settle_through_drain(&pair, &drain, &leaf, &task, &evidence);
    assert!(
        !launch_refused(&settled),
        "a failed leaf is settled, not relaunched: {settled}"
    );
    let applied = pair.owner_task(&task);
    assert_eq!(applied["status"], "review", "{applied:#}");
    let comments = comment_text(&applied);
    assert!(
        comments.contains("outcome=completed status=review"),
        "{comments}"
    );
    assert!(
        comments.contains(&format!("base_ref: refs/remotes/origin/{DELIVERY_BASE}")),
        "the owner must name its remote-tracking base, not the follower's or the local branch: {comments}"
    );
    assert!(
        !comments.contains("status=done"),
        "claimed recovery stays at review: {comments}"
    );
    assert_eq!(
        tracking_tip(&repo),
        evidence,
        "one refresh fetched the remote"
    );
    assert_checkout_unchanged(&repo, &before);

    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 1, "{settles:?}");
    let replay = pair
        .wire
        .call("", "orbit.drain.claim.settle", settles[0].clone())
        .expect("replayed settlement");
    assert_eq!(replay["phase"], "failed", "{replay}");
    let after = pair.owner_task(&task);
    for field in ["status", "comments", "history"] {
        assert_eq!(after[field], applied[field], "{field} changed on replay");
    }
    assert_eq!(tracking_tip(&repo), evidence, "replay must not fetch again");
    assert_checkout_unchanged(&repo, &before);
}

fn pr_evidence_absent_from_the_remote_is_refused_after_one_refresh() {
    let pair = bound_owner(ShipMode::Pr);
    let repo = pair.owner_repo.clone();
    let (drain, leaf, task) = admitted(&pair);
    let stale = seed_local_base(&repo);
    attach_origin(&repo);
    let remote_tip = publish_then_rewind(&repo, &stale);
    git(
        &repo,
        &["commit", "--allow-empty", "-q", "-m", "never pushed"],
    );
    let absent = git_line(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["reset", "--hard", "--quiet", &stale]);
    let before = checkout_of(&repo);
    assert_ne!(absent, remote_tip);
    assert_eq!(tracking_tip(&repo), stale);

    settle_through_drain(&pair, &drain, &leaf, &task, &absent);
    let applied = pair.owner_task(&task);
    assert_eq!(applied["status"], "blocked", "{applied:#}");
    let comments = comment_text(&applied);
    assert!(comments.contains("complete_no_diff refused"), "{comments}");
    assert!(
        comments.contains("was refreshed by one fetch"),
        "the bounded refresh must run and still refuse: {comments}"
    );
    assert_eq!(
        tracking_tip(&repo),
        remote_tip,
        "the one fetch updates the tracking ref to the remote and no further"
    );
    assert_checkout_unchanged(&repo, &before);
    let settlements =
        orbit_core::unit::distributed::leaf_settlements(pair.wire.owner.stored(), None, false)
            .unwrap();
    let [record] = settlements.as_slice() else {
        panic!("expected one refused CompleteNoDiff settlement: {settlements:?}");
    };
    assert_eq!(record.kind, Some(ClaimSettlementKind::Fail));
    assert_eq!(record.evidence, "final_recovery");
    assert_eq!(record.failure_class, Some(ClaimFailureClass::Candidate));
    assert_eq!(record.accounting.outcome, SettlementOutcome::Failure);
    assert!(record.accounting.counts_as_failure);
    assert_eq!(record.accounting.reason, "candidate_failure");
}

fn pr_missing_ref_or_remote_is_refused_without_a_fetch() {
    let pair = bound_owner(ShipMode::Pr);
    let repo = pair.owner_repo.clone();
    let (drain, leaf, task) = admitted(&pair);
    let tip = seed_local_base(&repo);
    let before = checkout_of(&repo);
    assert!(!ref_exists(&repo, &tracking_ref()));

    settle_through_drain(&pair, &drain, &leaf, &task, &tip);
    let applied = pair.owner_task(&task);
    assert_eq!(applied["status"], "blocked", "{applied:#}");
    let comments = comment_text(&applied);
    assert!(comments.contains("does not resolve"), "{comments}");
    assert!(
        comments.contains("no refresh fetch was performed"),
        "{comments}"
    );
    assert!(
        !ref_exists(&repo, &tracking_ref()),
        "a missing ref is not created"
    );
    assert_checkout_unchanged(&repo, &before);

    let pair = bound_owner(ShipMode::Pr);
    let repo = pair.owner_repo.clone();
    let (drain, leaf, task) = admitted(&pair);
    let stale = seed_local_base(&repo);
    git(
        &repo,
        &["commit", "--allow-empty", "-q", "-m", "only local"],
    );
    let evidence = git_line(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["update-ref", &tracking_ref(), &stale]);
    git(&repo, &["reset", "--hard", "--quiet", &stale]);
    let before = checkout_of(&repo);
    assert_eq!(tracking_tip(&repo), stale);

    settle_through_drain(&pair, &drain, &leaf, &task, &evidence);
    let applied = pair.owner_task(&task);
    assert_eq!(applied["status"], "blocked", "{applied:#}");
    let comments = comment_text(&applied);
    assert!(
        comments.contains("not a remote-tracking ref"),
        "a ref with no configured remote is not fetched: {comments}"
    );
    assert!(
        comments.contains("no refresh fetch was performed"),
        "{comments}"
    );
    assert_eq!(
        tracking_tip(&repo),
        stale,
        "no fetch moved the tracking ref"
    );
    assert_checkout_unchanged(&repo, &before);
}

fn local_delivery_uses_the_local_branch_and_does_not_fetch() {
    let pair = bound_owner(ShipMode::Local);
    let repo = pair.owner_repo.clone();
    let (drain, leaf, task) = admitted(&pair);
    let stale = seed_local_base(&repo);
    attach_origin(&repo);
    git(
        &repo,
        &["commit", "--allow-empty", "-q", "-m", "on the local branch"],
    );
    let evidence = git_line(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["update-ref", &tracking_ref(), &stale]);
    git(
        &repo,
        &["remote", "set-url", "origin", "/this/origin/does/not/exist"],
    );
    let before = checkout_of(&repo);
    assert_eq!(before.branch, evidence, "evidence is the local branch tip");

    settle_through_drain(&pair, &drain, &leaf, &task, &evidence);
    let applied = pair.owner_task(&task);
    assert_eq!(applied["status"], "review", "{applied:#}");
    let comments = comment_text(&applied);
    assert!(
        comments.contains(&format!("base_ref: {DELIVERY_BASE}")),
        "{comments}"
    );
    assert!(
        !comments.contains("refs/remotes/"),
        "local delivery must not name a remote-tracking ref: {comments}"
    );
    assert_eq!(tracking_tip(&repo), stale, "local delivery does not fetch");
    assert_checkout_unchanged(&repo, &before);

    let pair = bound_owner(ShipMode::Local);
    let repo = pair.owner_repo.clone();
    let (drain, leaf, task) = admitted(&pair);
    let stale = seed_local_base(&repo);
    attach_origin(&repo);
    let evidence = publish_then_rewind(&repo, &stale);
    let before = checkout_of(&repo);
    assert_eq!(tracking_tip(&repo), stale);

    settle_through_drain(&pair, &drain, &leaf, &task, &evidence);
    let applied = pair.owner_task(&task);
    assert_eq!(applied["status"], "blocked", "{applied:#}");
    let comments = comment_text(&applied);
    assert!(
        comments.contains("not a remote-tracking ref"),
        "evidence that exists only on the remote is not fetched for local delivery: {comments}"
    );
    assert_eq!(tracking_tip(&repo), stale, "local refusal does not fetch");
    assert_checkout_unchanged(&repo, &before);
}

fn a_moved_failure_revision_is_refused_without_a_fetch() {
    let pair = bound_owner(ShipMode::Pr);
    let repo = pair.owner_repo.clone();
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let record = pair.admission(&leaf);
    let claim = record.receipt.as_ref().unwrap().claim.as_ref().unwrap();
    let stale = seed_local_base(&repo);
    attach_origin(&repo);
    let evidence_commit = publish_then_rewind(&repo, &stale);
    let before = checkout_of(&repo);
    let owner = &pair.wire.owner;
    let evidence = ClaimEvidence {
        summary: Some("implementation failed".into()),
        final_recovery: Some(ClaimFinalRecovery {
            fault: Default::default(),
            run_id: leaf.clone(),
            decision: FinalRecoveryDecision::CompleteNoDiff {
                evidence_commit,
                rationale: "landed on the remote base".into(),
            },
        }),
        ..Default::default()
    };
    let context = ClaimInvocation::trusted_worker(
        claim.task_id.clone(),
        claim.claim_id.clone(),
        FOLLOWER.into(),
        Some(ClaimRun {
            machine_id: FOLLOWER.into(),
            run_id: leaf.clone(),
        }),
    );
    task::mutate_execution_claim(
        owner.host(),
        Some(&context),
        &format!("pull-fail:{}", claim.claim_id),
        &ClaimMutation::Fail(evidence.clone()),
    )
    .unwrap();
    assert_eq!(
        task::get_task(owner.stored(), &claim.task_id)
            .unwrap()
            .status,
        orbit_types::task::TaskStatus::Blocked
    );
    task::update_task_as_human(
        owner,
        &claim.task_id,
        task::TaskUpdateParams {
            description: Some("operator revised request".into()),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let input = json!({
        "claim_id": claim.claim_id,
        "run_id": leaf,
        "settlement": {"Fail": evidence}
    });
    let settled = pair
        .wire
        .call("", "orbit.drain.claim.settle", input.clone())
        .unwrap();
    assert_eq!(settled["phase"], "failed", "{settled}");
    let applied = task::get_task(owner.stored(), &claim.task_id).unwrap();
    assert_eq!(applied.status, orbit_types::task::TaskStatus::Blocked);
    assert_eq!(applied.description, "operator revised request");
    let comments = task::get_task_comments(owner.stored(), &claim.task_id).unwrap();
    let text = comments
        .iter()
        .map(|comment| comment.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("changed after the failure"),
        "a moved failure revision stays fail-closed: {text}"
    );
    assert_eq!(tracking_tip(&repo), stale, "the refusal does not fetch");
    assert_checkout_unchanged(&repo, &before);

    let history = task::get_task_history(owner.stored(), &claim.task_id).unwrap();
    let comments = task::get_task_comments(owner.stored(), &claim.task_id).unwrap();
    pair.wire
        .call("", "orbit.drain.claim.settle", input)
        .unwrap();
    assert_eq!(
        task::get_task_history(owner.stored(), &claim.task_id).unwrap(),
        history
    );
    assert_eq!(
        task::get_task_comments(owner.stored(), &claim.task_id).unwrap(),
        comments
    );
    assert_checkout_unchanged(&repo, &before);
}

/// [ORB-32229] A leaf that stopped at `sync_base` because its candidate was
/// absorbed by the base, with a verified `complete_no_diff` decision, fails its
/// claim carrying the decision instead of releasing as a `base_conflict`, and
/// the owner applies it to `review`.
fn an_absorbed_sync_base_failure_completes_to_review_through_settlement() {
    let pair = bound_owner(ShipMode::Pr);
    let repo = pair.owner_repo.clone();
    let (drain, leaf, task) = admitted(&pair);
    let stale = seed_local_base(&repo);
    attach_origin(&repo);
    let evidence = publish_then_rewind(&repo, &stale);

    let settled = settle_sync_base_through_drain(
        &pair,
        &drain,
        &leaf,
        &task,
        Some(&evidence),
        "[candidate_absorbed] git_rebase: conflict recovery left 'orbit/claimed-candidate' on \
         base 'main' with no candidate commit",
    );
    assert!(!launch_refused(&settled), "{settled}");
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 1, "{settles:?}");
    let fail = &settles[0]["settlement"]["Fail"];
    assert!(
        settles[0]["settlement"].get("Release").is_none(),
        "an absorbed candidate is not released: {settles:?}"
    );
    assert_eq!(fail["final_recovery"]["run_id"], leaf.as_str(), "{fail}");
    assert_eq!(
        fail["final_recovery"]["decision"]["decision"], "complete_no_diff",
        "{fail}"
    );
    assert_eq!(fail["failure"]["class"], "candidate", "{fail}");
    assert_eq!(pair.owner_claim_for_leaf(&leaf)["claim"]["phase"], "failed");
    let applied = pair.owner_task(&task);
    assert_eq!(applied["status"], "review", "{applied:#}");
    assert!(
        comment_text(&applied).contains("outcome=completed status=review"),
        "{applied:#}"
    );
    let history = task::get_task_history(pair.wire.owner.stored(), &task).unwrap();
    assert!(
        history.iter().any(|entry| {
            entry.event == "final_recovery_completed"
                && entry.transition_run_id() == Some(leaf.as_str())
        }),
        "owner history recorded final_recovery_completed for {leaf}: {history:#?}"
    );
    let settlements =
        orbit_core::unit::distributed::leaf_settlements(pair.wire.owner.stored(), None, false)
            .unwrap();
    let [record] = settlements.as_slice() else {
        panic!("expected one verified CompleteNoDiff settlement: {settlements:?}");
    };
    assert_eq!(record.leaf_run_id.as_deref(), Some(leaf.as_str()));
    assert_eq!(record.kind, Some(ClaimSettlementKind::Fail));
    assert_eq!(record.evidence, "final_recovery");
    assert_eq!(record.failure_class, Some(ClaimFailureClass::Candidate));
    assert_eq!(record.accounting.outcome, SettlementOutcome::CompleteNoDiff);
    assert!(!record.accounting.counts_as_failure);
    assert_eq!(record.accounting.reason, "final_recovery_completed");
    assert_eq!(
        serde_json::to_value(record).unwrap()["accounting"],
        json!({
            "outcome": "complete_no_diff",
            "counts_as_failure": false,
            "reason": "final_recovery_completed",
        })
    );
    assert_eq!(
        pair.owner_status(&task),
        "review",
        "settlement accounting is read-only and keeps the task in review"
    );
}

/// An ordinary `escalate` `final_recovery` settlement has no owner-verified
/// `final_recovery_completed` entry for its leaf run id and stays a counted
/// `candidate_failure`, even if a later claim on the same task completes via
/// `CompleteNoDiff`.
fn an_escalated_final_recovery_settlement_still_counts_as_failure() {
    let pair = bound_owner(ShipMode::Pr);
    let repo = pair.owner_repo.clone();
    let (drain, first_leaf, task) = admitted(&pair);
    let stale = seed_local_base(&repo);
    attach_origin(&repo);
    let evidence = publish_then_rewind(&repo, &stale);

    let mut state = pair
        .follower_jobs
        .read_run_state(&first_leaf)
        .unwrap()
        .unwrap_or_else(|| {
            let run = pair
                .follower_jobs
                .get_job_run(&first_leaf)
                .unwrap()
                .expect("leaf run");
            PipelineState::new(first_leaf.clone(), run.job_id, json!({}))
        });
    state.final_recovery = Some(FinalRecoveryCheckpoint {
        fault: Default::default(),
        key: FinalRecoveryKey {
            run_id: first_leaf.clone(),
            attempt: 1,
        },
        failed_step_id: "implement".into(),
        task_id: task.clone(),
        observed: None,
        repair_commit: None,
        resume_context: None,
        base_ref: Some(DELIVERY_BASE.into()),
        admitted_at: Utc::now(),
        decision: Some(FinalRecoveryDecision::Escalate {
            diagnosis: "candidate build failed deterministically".into(),
            human_action: "inspect the failure and requeue".into(),
            summary: Some("candidate build failed".into()),
            act: None,
        }),
        outcome: Some(FinalRecoveryCheckpointOutcome::Settled {
            detail: "recorded for the claim settlement".into(),
        }),
    });
    orbit_core::app::run::write_run_state(pair.follower.stored(), &first_leaf, &state).unwrap();
    pair.leaf_fails_with(&first_leaf, "implement failed");
    pair.pass(&drain);

    assert_eq!(pair.owner_status(&task), "blocked");
    let first_settlement =
        orbit_core::unit::distributed::leaf_settlements(pair.wire.owner.stored(), None, false)
            .unwrap()
            .into_iter()
            .find(|row| row.leaf_run_id.as_deref() == Some(first_leaf.as_str()))
            .expect("escalated leaf settlement");
    assert_eq!(first_settlement.kind, Some(ClaimSettlementKind::Fail));
    assert_eq!(first_settlement.evidence, "final_recovery");
    assert_eq!(
        first_settlement.failure_class,
        Some(ClaimFailureClass::Candidate)
    );
    assert_eq!(
        first_settlement.accounting.outcome,
        SettlementOutcome::Failure
    );
    assert!(first_settlement.accounting.counts_as_failure);
    assert_eq!(first_settlement.accounting.reason, "candidate_failure");

    // A later claim on the same task completes via owner-verified CompleteNoDiff;
    // the earlier escalated claim must remain counted as a failure because
    // `final_recovery_completed` is matched by bound leaf run id.
    task::requeue_task_as_operator(
        &pair.wire.owner,
        &task,
        "retry on updated base",
        task::OperatorRequeueDisposition::DiscardCandidate,
        None,
    )
    .expect("requeue escalated task");
    let second_leaf = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&second_leaf), task);
    settle_sync_base_through_drain(
        &pair,
        &drain,
        &second_leaf,
        &task,
        Some(&evidence),
        "[candidate_absorbed] git_rebase: conflict recovery left 'orbit/claimed-candidate' on \
         base 'agent-main' with no candidate commit",
    );
    assert_eq!(pair.owner_status(&task), "review");
    let all =
        orbit_core::unit::distributed::leaf_settlements(pair.wire.owner.stored(), None, false)
            .unwrap();
    let first = all
        .iter()
        .find(|row| row.leaf_run_id.as_deref() == Some(first_leaf.as_str()))
        .expect("first claim settlement");
    let second = all
        .iter()
        .find(|row| row.leaf_run_id.as_deref() == Some(second_leaf.as_str()))
        .expect("second claim settlement");
    assert_eq!(first.accounting.outcome, SettlementOutcome::Failure);
    assert!(first.accounting.counts_as_failure);
    assert_eq!(first.accounting.reason, "candidate_failure");
    assert_eq!(second.accounting.outcome, SettlementOutcome::CompleteNoDiff);
    assert!(!second.accounting.counts_as_failure);
    assert_eq!(second.accounting.reason, "final_recovery_completed");
}

/// [ORB-32229] A genuine `sync_base` conflict, with no no-diff decision, keeps
/// releasing as a `base_conflict` back to the backlog.
fn a_sync_base_conflict_without_a_no_diff_decision_still_releases() {
    let pair = bound_owner(ShipMode::Pr);
    let (drain, leaf, task) = admitted(&pair);

    settle_sync_base_through_drain(
        &pair,
        &drain,
        &leaf,
        &task,
        None,
        "sync_base: rebase onto origin/main conflicted in src/f0.rs; conflict recovery could \
         not resolve it",
    );
    // The released task is pulled again, so pick this leaf's settlement.
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    let settlement = &settles
        .iter()
        .find(|settle| settle["run_id"] == leaf.as_str())
        .expect("the leaf's settlement")["settlement"];
    assert_eq!(
        settlement["Release"]["failure"]["class"], "base_conflict",
        "{settlement}"
    );
    assert!(settlement.get("Fail").is_none(), "{settlement}");
    assert_eq!(
        pair.owner_claim_for_leaf(&leaf)["claim"]["phase"],
        "revoked"
    );
}

fn bound_owner(mode: ShipMode) -> Pair {
    let pair = Pair::with_owner_host("", "", &[None], |owner| {
        let repo = owner.base().paths().repo_root.clone();
        calm_host(orbit_core::runtime::with_automation_machine_identity(
            orbit_core::composition::from_roots_with_binding(
                &owner.base().global_root(),
                &repo.join(".orbit"),
                orbit_core::runtime::WorkspaceRuntimeBinding {
                    logical_workspace_id: owner.base().workspace_id().unwrap(),
                    task_partition_id: owner.base().workspace_id().unwrap(),
                    owner_machine_id: Some(OWNER.into()),
                    checkout_role: None,
                    repo_root: repo,
                    ship_mode: mode,
                    base_branch: Some(DELIVERY_BASE.into()),
                },
            )
            .unwrap(),
            Some(OWNER.into()),
        ))
    });
    if mode == ShipMode::Local {
        let local = Pair::follower_of(
            pair._root.clone(),
            pair.wire.owner.clone(),
            pair.owner_repo.clone(),
            pair.tasks.clone(),
            OWNER,
        );
        *local.wire.local.lock().unwrap() = true;
        local
    } else {
        pair
    }
}

fn admitted(pair: &Pair) -> (String, String, String) {
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    (drain, leaf, task)
}

fn settle_through_drain(pair: &Pair, drain: &str, leaf: &str, task: &str, evidence: &str) -> Value {
    settle_decision_through_drain(pair, drain, leaf, task, Some(evidence), "implement failed")
}

/// [`settle_through_drain`] for a leaf whose committed candidate stopped at
/// `sync_base`, failing with `error`; `evidence` is the covering commit of a
/// `complete_no_diff` decision, or no decision at all.
fn settle_sync_base_through_drain(
    pair: &Pair,
    drain: &str,
    leaf: &str,
    task: &str,
    evidence: Option<&str>,
    error: &str,
) -> Value {
    let mut state = pair
        .follower_jobs
        .read_run_state(leaf)
        .unwrap()
        .unwrap_or_else(|| {
            let run = pair
                .follower_jobs
                .get_job_run(leaf)
                .unwrap()
                .expect("leaf run");
            PipelineState::new(leaf.to_string(), run.job_id, json!({}))
        });
    state.pipeline["commit"] = json!({"commit_sha": "c0ffee0000000000000000000000000000000001"});
    state.pipeline["prepare_branch"] = json!({
        "head": "orbit/claimed-candidate",
        "head_sha": "c0ffee0000000000000000000000000000000001",
        "base": DELIVERY_BASE,
        "base_sha": "b0",
    });
    orbit_core::app::run::write_run_state(pair.follower.stored(), leaf, &state).unwrap();
    settle_decision_through_drain(pair, drain, leaf, task, evidence, error)
}

fn settle_decision_through_drain(
    pair: &Pair,
    drain: &str,
    leaf: &str,
    task: &str,
    evidence: Option<&str>,
    error: &str,
) -> Value {
    let mut state = pair
        .follower_jobs
        .read_run_state(leaf)
        .unwrap()
        .unwrap_or_else(|| {
            let run = pair
                .follower_jobs
                .get_job_run(leaf)
                .unwrap()
                .expect("leaf run");
            PipelineState::new(leaf.to_string(), run.job_id, json!({}))
        });
    state.final_recovery = Some(FinalRecoveryCheckpoint {
        fault: Default::default(),
        key: FinalRecoveryKey {
            run_id: leaf.to_string(),
            attempt: 1,
        },
        failed_step_id: "implement".into(),
        task_id: task.to_string(),
        observed: None,
        repair_commit: None,
        resume_context: None,
        base_ref: Some("main".into()),
        admitted_at: Utc::now(),
        decision: evidence.map(|evidence| FinalRecoveryDecision::CompleteNoDiff {
            evidence_commit: evidence.to_string(),
            rationale: "the covering commit is already on the delivery base".into(),
        }),
        outcome: Some(FinalRecoveryCheckpointOutcome::Settled {
            detail: "recorded for the claim settlement".into(),
        }),
    });
    orbit_core::app::run::write_run_state(pair.follower.stored(), leaf, &state).unwrap();
    pair.leaf_fails_with(leaf, error);
    pair.pass(drain)
}

fn checkout_of(repo: &Path) -> Checkout {
    Checkout {
        branch: git_line(repo, &["rev-parse", &format!("refs/heads/{DELIVERY_BASE}")]),
        head: git_line(repo, &["symbolic-ref", "HEAD"]),
        clean: git(repo, &["status", "--porcelain"]).trim().to_string(),
    }
}

fn assert_checkout_unchanged(repo: &Path, before: &Checkout) {
    let after = checkout_of(repo);
    assert_eq!(after.branch, before.branch, "the owner branch moved");
    assert_eq!(after.head, before.head, "the owner HEAD moved");
    assert_eq!(after.clean, before.clean, "the owner worktree changed");
    assert_eq!(
        before.clean, "",
        "the fixture checkout was not clean: {before:?}"
    );
}

fn comment_text(task: &Value) -> String {
    task["comments"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|comment| comment["message"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn tracking_ref() -> String {
    format!("refs/remotes/origin/{DELIVERY_BASE}")
}

fn tracking_tip(repo: &Path) -> String {
    git_line(repo, &["rev-parse", &tracking_ref()])
}

fn ref_exists(repo: &Path, spec: &str) -> bool {
    crate::git_test_support::command()
        .arg("-C")
        .arg(repo)
        .args(["show-ref", "--verify", "--quiet", spec])
        .status()
        .expect("git show-ref")
        .success()
}

fn git_line(repo: &Path, args: &[&str]) -> String {
    git(repo, args).trim().to_string()
}

fn seed_local_base(repo: &Path) -> String {
    std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
    git(repo, &["init", "-q", "-b", DELIVERY_BASE]);
    git(repo, &["config", "core.bare", "false"]);
    git(repo, &["config", "protocol.file.allow", "always"]);
    git(
        repo,
        &[
            "symbolic-ref",
            "HEAD",
            &format!("refs/heads/{DELIVERY_BASE}"),
        ],
    );
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "stale local base"]);
    git_line(repo, &["rev-parse", "HEAD"])
}

fn attach_origin(repo: &Path) {
    let bare = repo.parent().unwrap().join("origin.git");
    git(
        repo.parent().unwrap(),
        &[
            "init",
            "--bare",
            "-q",
            "-b",
            DELIVERY_BASE,
            bare.to_str().unwrap(),
        ],
    );
    git(repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(
        repo,
        &[
            "push",
            "--quiet",
            "origin",
            &format!("HEAD:refs/heads/{DELIVERY_BASE}"),
        ],
    );
    git(
        repo,
        &[
            "fetch",
            "--quiet",
            "origin",
            &format!("+refs/heads/{DELIVERY_BASE}:refs/remotes/origin/{DELIVERY_BASE}"),
        ],
    );
}

fn publish_then_rewind(repo: &Path, stale: &str) -> String {
    git(
        repo,
        &[
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "landed on the remote",
        ],
    );
    let evidence = git_line(repo, &["rev-parse", "HEAD"]);
    git(
        repo,
        &[
            "push",
            "--quiet",
            "origin",
            &format!("HEAD:refs/heads/{DELIVERY_BASE}"),
        ],
    );
    git(repo, &["update-ref", &tracking_ref(), stale]);
    git(repo, &["reset", "--hard", "--quiet", stale]);
    evidence
}
