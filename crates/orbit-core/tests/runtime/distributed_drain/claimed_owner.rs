//! A claimed worker files follow-up work on its owner [ORB-14260].
//!
//! A claimed leaf's binding reaches the owner exactly as its run's broker
//! forwards a bridged call. The owner creates a task from it only when every
//! relation the task declares is `spawned_from` the claimed task (a review
//! task's finding may also name its culprit, see `no_diff`), and only while
//! the claim is still active; a friction the worker files is recorded
//! during the claimed task whatever the call names.
//! Its artifact writes never reach the reserved review namespace, which only
//! its gate's host-owned channel writes.

use orbit_core::app::task;
use orbit_engine::RunLifecycle;

use super::claimed_review::{ReviewedLeaf, revision};
use super::*;

pub(crate) fn terminal_claimed_mutations_are_fenced() {
    let leaf = ReviewedLeaf::admit();
    let env = orbit_common::Env::from_vars(
        leaf.bound
            .base()
            .env()
            .utf8_vars()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .filter(|(k, _)| k != "ORBIT_RUN_ID" && k != "ORBIT_MANAGED_RUN_CONTEXT")
            .chain([
                ("ORBIT_RUN_ID".to_string(), leaf.leaf.clone()),
                ("ORBIT_MANAGED_RUN_CONTEXT".to_string(), "1".to_string()),
            ]),
    );
    let bound = orbit_core::test_support::with_runtime_env(leaf.bound.clone(), env);
    let source = leaf.pair.follower_repo.join(".orbit/tmp/fence.txt");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "evidence").unwrap();
    let add = || {
        orbit_core::adapter::tool_execution::run_tool(
            &bound,
            "orbit.task.add",
            json!({
                "title": "Claimed follow-up", "description": "Worker finding",
                "complexity": "low", "relations": [{"type": "spawned_from", "target": leaf.task}],
                "model": "codex"
            }),
        )
    };
    let put = |path: &str| {
        orbit_core::adapter::tool_execution::run_tool(
            &bound,
            "orbit.task.artifact.put",
            json!({
                "id": leaf.task, "path": path, "source_path": source, "model": "codex"
            }),
        )
    };
    add().expect("live claimed add succeeds");
    put("evidence/other.txt").expect("unrelated artifact succeeds");
    let expected = json!([{"path": "evidence/live.txt", "size": 8, "media_type": "text/plain"}]);
    for _ in 0..2 {
        let receipt = put("evidence//live.txt").expect("live claimed artifact succeeds");
        assert_eq!(receipt["stored_artifacts"], expected, "{receipt}");
    }
    assert!(
        leaf.pair
            .follower_jobs
            .finalize_job_run(&leaf.leaf, JobRunState::Cancelled, Utc::now(), None)
            .unwrap()
    );
    for result in [add(), put("evidence/late.txt")] {
        let error = result.expect_err("terminal claimed mutation must fail");
        assert!(
            error
                .to_string()
                .contains("a terminal run admits no further work"),
            "{error}"
        );
    }
    let manifest =
        task::get_task_artifact_manifest(leaf.pair.wire.owner.stored(), &leaf.task).unwrap();
    assert!(
        !manifest
            .iter()
            .any(|entry| entry.path == "evidence/late.txt")
    );
}

/// A pulled leaf deduplicates against owner records through the public tool API.
fn a_claimed_worker_searches_and_lists_only_its_owners_workspace() {
    let leaf = ReviewedLeaf::admit();
    let owner = &leaf.pair.wire.owner;
    let found = orbit_core::adapter::tool_execution::run_tool(
        owner,
        "orbit.task.add",
        json!({
            "title": "Distinctive audit duplicate", "description": "Owner-only dedupe record.",
            "complexity": "low", "model": "codex", "workspace": leaf.pair.owner_repo,
        }),
    )
    .unwrap();
    let duplicate = found["id"].as_str().unwrap();
    let listed = orbit_core::adapter::tool_execution::run_tool(
        &leaf.bound,
        "orbit.task.list",
        json!({"fields": ["id", "title"]}),
    )
    .unwrap();
    assert!(
        listed["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|task| task["id"] == duplicate),
        "{listed}"
    );
    let query = json!({"query": "Distinctive audit duplicate", "kind": "task"});
    let searched =
        orbit_core::adapter::tool_execution::run_tool(&leaf.bound, "orbit.search", query.clone())
            .unwrap();
    assert_eq!(searched["results"][0]["id"], duplicate, "{searched}");
    for scope in [
        json!({"workspaces": ["ws_other"]}),
        json!({"workspace_scope": ["ws_other"]}),
        json!({"all_workspaces": true}),
        json!({"allWorkspaces": "true"}),
    ] {
        let mut input = query.clone();
        input
            .as_object_mut()
            .unwrap()
            .extend(scope.as_object().unwrap().clone());
        assert!(
            orbit_core::adapter::tool_execution::run_tool(
                &leaf.bound,
                "orbit.search",
                input.clone()
            )
            .is_err()
        );
        // The owner also refuses scope widening if a worker bypasses the broker.
        let binding = leaf
            .bound
            .claim_owner()
            .map(|owner| owner.binding())
            .unwrap()
            .clone();
        input["workspace"] = json!(binding.owner_workspace_id);
        assert!(
            orbit_core::adapter::tool_execution::execute_owner_coordination(
                owner,
                "orbit.search",
                input,
                ToolSessionContext {
                    worker_invocation: Some(binding),
                    effective_capabilities: BTreeSet::from([McpCapability::Agent]),
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
    // Each tool's own schema-valid input works as sent, so naming another
    // workspace is what is refused.
    for (tool, input) in [
        ("orbit.search", json!({"query": "duplicate"})),
        ("orbit.task.list", json!({"fields": ["id", "title"]})),
    ] {
        orbit_core::adapter::tool_execution::run_tool(&leaf.bound, tool, input.clone())
            .unwrap_or_else(|error| panic!("{tool} accepts {input}: {error}"));
        let mut widened = input;
        widened["workspace"] = json!("ws_other");
        let error =
            orbit_core::adapter::tool_execution::run_tool(&leaf.bound, tool, widened.clone())
                .expect_err("a claimed worker cannot name another workspace");
        let message = error.to_string();
        assert!(
            message.contains("workspace"),
            "{tool} {widened} is refused by the workspace binding: {message}"
        );
    }
}

/// A worker's update reaches its owner as the worker's. It comments on its
/// task, and leaves the choice to skip review to an operator.
fn a_claimed_worker_edits_its_task_without_an_operators_tags() {
    let leaf = ReviewedLeaf::admit();
    let update = |fields: Value| {
        let mut input = fields;
        input["id"] = json!(leaf.task);
        orbit_core::adapter::tool_execution::run_tool(&leaf.bound, "orbit.task.update", input)
    };
    let owner = leaf.pair.wire.owner.stored();

    update(json!({"comment": "Halfway there."})).expect("a worker comments on its task");
    update(json!({"tags": ["skip-review"]})).expect_err("a worker does not skip its review");

    let task = task::get_task(owner, &leaf.task).unwrap();
    assert!(!task.tags.iter().any(|tag| tag == "skip-review"));
    let comments = task::get_task_comments(owner, &leaf.task).unwrap();
    assert!(
        comments
            .iter()
            .any(|comment| comment.message == "Halfway there.")
    );
}

fn a_claimed_worker_files_follow_up_work_only_from_its_active_claim() {
    let leaf = ReviewedLeaf::admit();
    let add = |relations: Value| {
        orbit_core::adapter::tool_execution::run_tool(
            &leaf.bound,
            "orbit.task.add",
            json!({
                "title": "Follow up on the claimed work",
                "description": "Found while implementing the claimed task.",
                "complexity": "low", "relations": relations, "model": "codex",
            }),
        )
        .map_err(|error| error.to_string())
    };
    let spawned = json!([{"type": "spawned_from", "target": leaf.task}]);

    let created = add(spawned.clone()).expect("a follow-up spawned from the claim");
    let id = created["id"].as_str().expect("the new task's id");
    let stored = orbit_core::adapter::tool_execution::run_tool(
        &leaf.pair.wire.owner,
        "orbit.task.show",
        json!({"id": id}),
    )
    .expect("the owner holds the new task");
    assert_eq!(stored["relations"], spawned, "{stored}");

    for (case, relations) in [
        ("no relation", json!([])),
        (
            "another task",
            json!([{"type": "spawned_from", "target": "TSO-999"}]),
        ),
        (
            "an extra relation",
            json!([{"type": "spawned_from", "target": leaf.task},
                   {"type": "blocks", "target": "TSO-999"}]),
        ),
        (
            "a culprit from a task that is not a review [ORB-14792]",
            json!([{"type": "spawned_from", "target": leaf.task},
                   {"type": "regression_from", "target": leaf.task}]),
        ),
    ] {
        let refused = add(relations).unwrap_err();
        assert!(refused.contains("spawned_from"), "{case}: {refused}");
    }

    let friction = orbit_core::adapter::tool_execution::run_tool(
        &leaf.bound,
        "orbit.friction.add",
        json!({"body": "The owner route was slow.", "model": "codex"}),
    )
    .expect("a friction during the claim");
    assert_eq!(friction["during_task"], leaf.task, "{friction}");

    let (_, worker) = leaf.claim();
    task::mutate_execution_claim(
        leaf.pair.wire.owner.host(),
        Some(&worker),
        "release",
        &ClaimMutation::Release(ClaimEvidence {
            summary: Some("The executor gave the claim back.".into()),
            ..ClaimEvidence::default()
        }),
    )
    .expect("the executor releases its claim");
    let stale = add(spawned).unwrap_err();
    assert!(stale.contains("stale_claim"), "{stale}");
}

/// [ORB-25665] A claimed worker with no session model files friction under
/// attribution the owner resolves from the claim, recorded during the
/// claimed task; once the claim is released the same call files nothing.
fn a_claimed_workers_model_free_friction_uses_claim_attribution() {
    let leaf = ReviewedLeaf::admit();
    let owner = &leaf.pair.wire.owner;
    let friction_count = || {
        orbit_core::adapter::tool_execution::run_tool(owner, "orbit.friction.list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len()
    };
    let before = friction_count();

    let friction = orbit_core::adapter::tool_execution::run_tool(
        &leaf.bound,
        "orbit.friction.add",
        json!({"body": "Model-free friction from the claimed worker."}),
    )
    .expect("a model-free friction during the claim");
    assert_eq!(friction["during_task"], leaf.task, "{friction}");
    let model = friction["model"].as_str().expect("attribution");
    assert!(!model.trim().is_empty(), "{friction}");
    let stored = orbit_core::adapter::tool_execution::run_tool(
        owner,
        "orbit.friction.show",
        json!({"id": friction["id"]}),
    )
    .unwrap();
    assert_eq!(stored["model"], model, "{stored}");
    assert_eq!(stored["during_task"], leaf.task, "{stored}");
    assert_eq!(friction_count(), before + 1);

    // A caller-supplied `model` is not attribution: the record carries the
    // claim's attribution, exactly as the model-free call does.
    let spoofed = orbit_core::adapter::tool_execution::run_tool(
        &leaf.bound,
        "orbit.friction.add",
        json!({
            "body": "Friction naming a model the caller chose.",
            "model": "gpt-5-caller-spoof",
        }),
    )
    .expect("a friction call that names a model");
    assert_eq!(spoofed["model"], model, "{spoofed}");
    assert_eq!(friction_count(), before + 2);

    let repeated = orbit_core::adapter::tool_execution::run_tool(
        &leaf.bound,
        "orbit.friction.add",
        json!({
            "body": "Friction naming a model the caller chose.",
            "model": "gpt-5-caller-spoof",
        }),
    )
    .expect("an identical second filing");
    assert_ne!(repeated["canonical_id"], spoofed["canonical_id"]);
    assert_eq!(friction_count(), before + 3);

    let (_, worker) = leaf.claim();
    task::mutate_execution_claim(
        owner.host(),
        Some(&worker),
        "model-free-friction-release",
        &ClaimMutation::Release(ClaimEvidence {
            summary: Some("The executor gave the claim back.".into()),
            ..ClaimEvidence::default()
        }),
    )
    .expect("the executor releases its claim");
    let stale = orbit_core::adapter::tool_execution::run_tool(
        &leaf.bound,
        "orbit.friction.add",
        json!({"body": "Friction after the claim ended."}),
    )
    .unwrap_err()
    .to_string();
    assert!(stale.contains("stale_claim"), "{stale}");
    assert_eq!(
        friction_count(),
        before + 3,
        "a refused claim files no friction"
    );
}

/// [ORB-25701] Run IDs are machine-local. A follower claim whose bound run
/// ID collides with an unrelated owner-local run must not inherit that
/// run's model; an owner-local claim still does.
fn a_colliding_owner_run_does_not_supply_a_followers_friction_model() {
    let leaf = ReviewedLeaf::admit();
    let owner = &leaf.pair.wire.owner;
    let baseline = orbit_core::adapter::tool_execution::run_tool(
        &leaf.bound,
        "orbit.friction.add",
        json!({"body": "Baseline friction before the collision."}),
    )
    .expect("baseline friction");
    let trusted = baseline["model"]
        .as_str()
        .expect("baseline model")
        .to_string();
    assert_ne!(trusted, "owner-colliding-model");

    // An unrelated owner-local run that happens to share the follower's
    // bound run ID, with a distinguishable model.
    let workspace = owner.base().workspace_id().unwrap();
    let colliding = orbit_types::workflow::JobRun {
        build: None,
        executed_on: Some(orbit_types::task::ExecutionLocation {
            machine_id: OWNER.into(),
            machine_name: None,
        }),
        run_id: leaf.leaf.clone(),
        job_id: "owner_local_job".into(),
        attempt: 1,
        state: orbit_types::workflow::JobRunState::Success,
        scheduled_at: Utc::now(),
        started_at: None,
        finished_at: None,
        duration_ms: None,
        created_at: Utc::now(),
        pid: None,
        pid_start_time: None,
        input: None,
        retry_source_run_id: None,
        knowledge_metrics: None,
        resolved_crew: None,
        crew_model: Some("owner-colliding-model".into()),
        steps: Vec::new(),
    };
    owner
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.job_run().put(&workspace, &colliding, None))
        .unwrap();
    assert_eq!(
        orbit_core::app::run::show_job_run_observed(owner.stored(), &leaf.leaf)
            .unwrap()
            .crew_model
            .as_deref(),
        Some("owner-colliding-model"),
        "the colliding owner-local run is planted"
    );

    let fenced = orbit_core::adapter::tool_execution::run_tool(
        &leaf.bound,
        "orbit.friction.add",
        json!({"body": "Friction while the IDs collide.", "model": "gpt-5-caller-spoof"}),
    )
    .expect("friction during the collision");
    assert_eq!(fenced["model"], trusted, "{fenced}");
    assert_ne!(
        fenced["model"], "owner-colliding-model",
        "a follower claim must not use an unrelated owner-local run's model: {fenced}"
    );
    let stored = orbit_core::adapter::tool_execution::run_tool(
        owner,
        "orbit.friction.show",
        json!({"id": fenced["id"]}),
    )
    .unwrap();
    assert_eq!(stored["model"], trusted, "{stored}");
}

/// [ORB-25701] An owner-local claim's bound run lives in the owner's store,
/// so its crew model remains the friction attribution.
fn an_owner_local_claim_still_uses_its_bound_runs_model() {
    let base = Pair::new(1);
    let local = Pair::follower_of(
        base._root.clone(),
        base.wire.owner.clone(),
        base.owner_repo.clone(),
        base.tasks.clone(),
        OWNER,
    );
    *local.wire.local.lock().unwrap() = true;
    let drain = local.run_drain();
    let leaf_id = local.launched_leaf(&drain, 1, std::process::id());
    let record = local.admission(&leaf_id);
    let claim = record.receipt.clone().unwrap().claim.unwrap();

    let mut run = local
        .follower_jobs
        .get_job_run(&leaf_id)
        .unwrap()
        .expect("the owner-local leaf run");
    run.crew_model = Some("owner-local-model".into());
    let workspace = local.follower.base().workspace_id().unwrap();
    local
        .follower
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.job_run().put(&workspace, &run, None))
        .unwrap();

    let bound = orbit_core::runtime::with_worker_invocation(
        local.follower.clone(),
        orbit_types::tool::WorkerInvocation {
            owner_machine_id: OWNER.into(),
            owner_workspace_id: record.destination.owner_workspace_id.clone(),
            owner_destination: record.destination.selector.clone(),
            task_id: claim.task_id.clone(),
            claim_id: claim.claim_id.clone(),
            execution: claim.executed_on.clone(),
            bound_run_id: leaf_id.clone(),
        },
        Arc::new(super::claimed_review::ToOwner(local.wire.owner.clone())),
    )
    .unwrap();
    let friction = orbit_core::adapter::tool_execution::run_tool(
        &bound,
        "orbit.friction.add",
        json!({"body": "Friction from the owner-local worker.", "model": "gpt-5-caller-spoof"}),
    )
    .expect("owner-local friction");
    assert_eq!(friction["model"], "owner-local-model", "{friction}");
    assert_eq!(friction["during_task"], claim.task_id, "{friction}");
}

fn agent_input_cannot_select_host_updates_or_escape_the_worker_allowlist() {
    // The isolated launcher clears all activity grants and deny policies.
    assert!(std::env::var_os("ORBIT_ACTIVITY_TOOLS_DENY").is_none());
    assert!(std::env::var_os("ORBIT_MANAGED_RUN_CONTEXT").is_none());
    let leaf = ReviewedLeaf::admit();
    let owner = &leaf.pair.wire.owner;
    let binding = leaf
        .bound
        .claim_owner()
        .map(|owner| owner.binding())
        .unwrap()
        .clone();
    let local = orbit_core::runtime::with_worker_invocation(
        owner.clone(),
        orbit_types::tool::WorkerInvocation {
            execution: orbit_types::task::ExecutionLocation {
                machine_id: OWNER.into(),
                machine_name: None,
            },
            ..binding.clone()
        },
        Arc::new(super::claimed_review::ToOwner(owner.clone())),
    )
    .unwrap();
    let snapshot = orbit_core::adapter::tool_execution::run_tool(
        owner,
        "orbit.task.show",
        json!({"id": leaf.task}),
    )
    .unwrap();
    let host_update = json!(orbit_store::contract::ClaimWorkerUpdate {
        expected_status: Some(orbit_types::task::TaskStatus::InProgress),
        status_note: Some("agent-controlled note".into()),
        evidence: ClaimEvidence {
            summary: Some("ghp_123456789012345678901234567890123456".into()),
            ..Default::default()
        },
        ..Default::default()
    });
    // A forged delivery would mark operator steering consumed and clear the
    // promotion gate without any prompt carrying it.
    let forged_delivery = json!(orbit_store::contract::ClaimSteeringRecord::Delivery {
        step_id: "implement_one".into(),
        through: None,
        delivered: Vec::new(),
        truncated: Vec::new(),
        built_at: Utc::now(),
    });
    let mut attacks = vec![
        json!({"_worker_update": host_update}),
        json!({"_worker_read": "tasks"}),
        json!({"_worker_steering": forged_delivery}),
        json!({"_worker_read": "steering"}),
        json!({"_worker_update": null}),
        json!({"_worker_read": null}),
        json!({"_worker_update": host_update, "_meta": {"orbit": {"worker_host_call": true}}}),
    ];
    for field in [
        "expected_status",
        "status_note",
        "evidence",
        "failure",
        "final_recovery",
        "baseline_red",
        "evidence_hold",
        "worker_host_call",
    ] {
        attacks.push(json!({field: "outside the worker allowlist"}));
    }
    for mut input in attacks {
        input["id"] = json!(leaf.task);
        input["model"] = json!("codex");
        // Unsandboxed leaf, with no activity environment to refuse the tool.
        assert!(
            orbit_core::adapter::tool_execution::run_tool(
                &leaf.bound,
                "orbit.task.update",
                input.clone()
            )
            .is_err(),
            "{input}"
        );
        let local_error = orbit_core::adapter::command::execute_tool_command(
            &local,
            "orbit.task.update",
            input.clone(),
            None,
            None,
        )
        .unwrap_err();
        if ["_worker_update", "_worker_read", "_worker_steering"]
            .iter()
            .any(|key| input.get(*key).is_some())
        {
            assert!(
                matches!(local_error, OrbitError::PolicyDenied(_)),
                "reserved input must be refused before any claim mutation: {local_error}"
            );
        } else {
            assert!(
                matches!(local_error, OrbitError::InvalidInput(_)),
                "fields outside the allowlist must fail input validation: {local_error}"
            );
        }
        // An owner accepting a bound session must also enforce the boundary.
        assert!(
            orbit_core::adapter::tool_execution::execute_owner_coordination(
                owner,
                "orbit.task.update",
                input.clone(),
                ToolSessionContext {
                    worker_invocation: Some(binding.clone()),
                    effective_capabilities: BTreeSet::from([McpCapability::Agent]),
                    ..Default::default()
                }
            )
            .is_err(),
            "owner accepted {input}"
        );
        assert_eq!(
            orbit_core::adapter::tool_execution::run_tool(
                owner,
                "orbit.task.show",
                json!({"id": leaf.task})
            )
            .unwrap(),
            snapshot,
            "a refused request must not commit a claim mutation: {input}"
        );
    }
    assert!(
        orbit_core::adapter::tool_execution::run_tool(
            &leaf.bound,
            "orbit.task.show",
            json!({"id": leaf.task, "_worker_read": "tasks"})
        )
        .is_err()
    );

    // The engine's typed call uses host provenance and can supply these fields.
    orbit_core::test_support::EngineHost::new(&leaf.bound)
        .apply_task_automation_update(
            &leaf.task,
            orbit_engine::TaskAutomationUpdate {
                status: Some(orbit_types::task::TaskStatus::InProgress),
                status_note: Some("host-owned note".into()),
                execution_summary: Some("host-owned summary".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let updated = orbit_core::adapter::tool_execution::run_tool(
        owner,
        "orbit.task.show",
        json!({"id": leaf.task}),
    )
    .unwrap();
    assert_eq!(updated["execution_summary"], "host-owned summary");
    assert!(
        task::get_task_history(owner.stored(), &leaf.task)
            .unwrap()
            .iter()
            .any(|entry| entry.note.as_deref() == Some("host-owned note"))
    );
    // PR evidence reservations must survive the host-only worker route.
    // A replay reads the owner's history before spending another turn.
    let host = orbit_core::test_support::EngineHost::new(&leaf.bound);
    let turn = orbit_types::task::TaskDecision::PrEvidenceFollowup(
        orbit_types::workflow::PrEvidenceFollowup {
            run_id: binding.bound_run_id.clone(),
            outcome: orbit_types::workflow::PrEvidenceOutcome::Requested,
            fields: String::new(),
            sections: Default::default(),
        },
    );
    let event = orbit_types::workflow::PR_EVIDENCE_FOLLOWUP_EVENT;
    host.apply_task_automation_update(
        &leaf.task,
        orbit_engine::TaskAutomationUpdate {
            append_history: vec![
                orbit_types::task::TaskHistoryEntry::new(Utc::now(), "system", event)
                    .with_decision(Some(turn.clone()))
                    .with_note(Some("Requested fields".into())),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        host.get_task_history(&leaf.task)
            .unwrap()
            .iter()
            .any(|entry| entry.by == "system"
                && entry.event == event
                && entry.decision.as_ref() == Some(&turn))
    );
    let task = RunLifecycle::update_task_from_activity(
        &orbit_core::test_support::EngineHost::new(&leaf.bound),
        &leaf.task,
        orbit_engine::TaskActivityUpdate {
            status: orbit_types::task::TaskStatus::InProgress,
            expected_status: orbit_types::task::TaskStatus::InProgress,
            note: Some("activity host note".into()),
            status_decision: None,
            execution_summary: Some("activity host summary".into()),
            comment: None,
            calling_run_id: None,
            agent: None,
            model: None,
        },
    )
    .unwrap();
    assert_eq!(task.execution_summary, "activity host summary");
}

fn a_worker_update_persists_redacted_text_and_a_task_scoped_audit() {
    let leaf = ReviewedLeaf::admit();
    let secret = "ghp_123456789012345678901234567890123456";
    let result = orbit_core::adapter::tool_execution::run_tool(
        &leaf.bound,
        "orbit.task.update",
        json!({
            "id": leaf.task, "execution_summary": format!("Credential {secret}"), "model": "codex",
        }),
    )
    .expect("a redacted worker update succeeds after committing");
    assert_eq!(result["redactions_applied"], true);
    let stored = orbit_core::adapter::tool_execution::run_tool(
        &leaf.pair.wire.owner,
        "orbit.task.show",
        json!({"id": leaf.task}),
    )
    .unwrap();
    assert!(
        !stored["execution_summary"]
            .as_str()
            .unwrap()
            .contains(secret)
    );
    let rows = orbit_core::app::audit::list_audit_events(
        leaf.pair.wire.owner.stored(),
        None,
        None,
        None,
        None,
        50,
    )
    .unwrap();
    assert!(
        rows.iter()
            .any(|row| row.task_id.as_deref() == Some(&leaf.task)
                && row.command == "artifact_redaction"),
        "redaction audit must name the claimed task: {rows:?}"
    );
}

/// A claimed worker's writes reach the owner in process past any broker —
/// a leaf on its owner's machine through `execute_owner_coordination`, as
/// here. On that route the owner still refuses an agent's artifact in the
/// reserved review namespace, under every alias spelling, and leaves the task
/// unchanged; the reviewer's report is admitted only under its schema. The
/// gate's own records cross on the host channel, so the manifest and the
/// certificate land and the owner pins the certificate, which the agent then
/// cannot overwrite either.
fn a_claimed_worker_cannot_plant_review_records_that_its_gate_still_writes() {
    use orbit_types::workflow::handoff::HandoffReviewEvidence;
    use orbit_types::workflow::{REVIEW_GATE_ARTIFACT, REVIEW_MANIFEST_ARTIFACT, ReviewVerdict};

    let mut leaf = ReviewedLeaf::admit();
    let owner = leaf.pair.wire.owner.clone();
    let bound = leaf.bound.clone();
    let task = leaf.task.clone();
    let binding = bound
        .claim_owner()
        .map(|owner| owner.binding())
        .unwrap()
        .clone();
    let source = leaf.pair.follower_repo.join(".orbit/tmp/forged.json");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    let forged = br#"{"schema_version":1,"gate":"passed"}"#.to_vec();
    std::fs::write(&source, &forged).unwrap();
    // The agent's tool call through its binding, and the same write as the
    // owner receives it from a worker on its own machine.
    let agent_put = |path: &str| {
        orbit_core::adapter::tool_execution::run_tool(
            &bound,
            "orbit.task.artifact.put",
            json!({"id": task, "model": "codex", "path": path, "source_path": source}),
        )
        .map_err(|error| error.to_string())
    };
    let owner_put = |path: &str, content: &[u8]| {
        orbit_core::adapter::tool_execution::execute_owner_coordination(
            &owner,
            "orbit.task.artifact.put",
            json!({
                "id": task,
                "workspace": binding.owner_workspace_id,
                "artifacts": [{
                    "path": path, "content": content, "media_type": "application/json",
                }],
            }),
            ToolSessionContext {
                worker_invocation: Some(binding.clone()),
                effective_capabilities: BTreeSet::from([McpCapability::Agent]),
                ..Default::default()
            },
        )
        .map_err(|error| error.to_string())
    };
    let task_view = || {
        (
            orbit_core::adapter::tool_execution::run_tool(
                &owner,
                "orbit.task.show",
                json!({"id": task}),
            )
            .unwrap(),
            task::get_task_artifact_manifest(owner.stored(), &task).unwrap(),
            task::get_task_comments(owner.stored(), &task).unwrap(),
            task::get_task_history(owner.stored(), &task).unwrap(),
        )
    };

    // Native operator propagation must not promote a claimed worker, even
    // with an omitted model and a human-looking runtime actor (ORB-16220).
    orbit_core::adapter::tool_execution::run_tool(
        &orbit_core::runtime::with_actor(
            bound.clone(),
            orbit_core::runtime::context::ActorIdentity::human("human:operator"),
        ),
        "orbit.task.artifact.put",
        json!({
            "id": task, "path": "evidence/worker.json", "source_path": source,
        }),
    )
    .unwrap();
    owner_put("evidence/owner-worker.json", &forged).unwrap();
    let manifest = task::get_task_artifact_manifest(owner.stored(), &task).unwrap();
    for path in ["evidence/worker.json", "evidence/owner-worker.json"] {
        assert_eq!(
            manifest
                .iter()
                .find(|file| file.path == path)
                .unwrap()
                .writer,
            None,
            "a claimed worker's artifact cannot acquire operator provenance"
        );
    }

    let before = task_view();
    for path in [
        "review-gate.json",
        "./review-gate.json",
        "  review-gate.json  ",
        "Review-Gate.JSON",
        "review-evidence-hold.json",
        "./REVIEW-MANIFEST.json",
        "review-baseline.json",
    ] {
        for refused in [agent_put(path), owner_put(path, &forged)] {
            let refused = refused.expect_err(path);
            assert!(
                refused.contains("reserved for the review gate's system writer"),
                "{path}: {refused}"
            );
        }
    }
    let malformed = owner_put("./review-report.json", &forged).unwrap_err();
    assert!(
        malformed.contains("does not match the review report contract"),
        "{malformed}"
    );
    assert_eq!(
        task_view(),
        before,
        "a refused write must leave the owner's task unchanged"
    );

    let admitted = leaf.admit_review();
    let attempt_id = admitted["attempt_id"].as_str().unwrap().to_string();
    assert!(
        leaf.owner_artifact(REVIEW_MANIFEST_ARTIFACT).is_some(),
        "the gate's manifest crosses on the host channel"
    );
    leaf.reviewer_reports(&attempt_id, ReviewVerdict::AcceptWithFixes, true);
    let settled = leaf.settle().expect("an accepted review passes");
    assert_eq!(settled["gate"], "passed", "{settled}");
    let certificate = leaf
        .owner_artifact(REVIEW_GATE_ARTIFACT)
        .expect("the gate's certificate crosses on the host channel");
    let evidence: HandoffReviewEvidence =
        serde_json::from_value(settled["handoff_evidence"].clone()).expect("handoff evidence");
    leaf.owner_accepts(evidence, &revision(&leaf.pair.follower_repo, "HEAD"))
        .expect("the owner accepts the reviewed handoff");
    assert!(
        owner
            .stored()
            .sqlite_store()
            .unwrap()
            .read()
            .and_then(|snapshot| snapshot
                .review()
                .certificate(&owner.base().workspace_id().unwrap(), &attempt_id))
            .unwrap()
            .is_some(),
        "the owner pins the gate's certificate"
    );

    for refused in [
        agent_put(REVIEW_GATE_ARTIFACT),
        owner_put(REVIEW_GATE_ARTIFACT, &forged),
    ] {
        assert!(refused.is_err(), "the pinned certificate was overwritten");
    }
    assert_eq!(
        leaf.owner_artifact(REVIEW_GATE_ARTIFACT),
        Some(certificate),
        "the pinned certificate is unchanged"
    );
}

/// Claim evidence committed on an already indexed task is found by an
/// ordinary owner search immediately, with no reindex or later task write:
/// the claim seam refreshes the task's chunks from its settled row, so its
/// recorded sidecar coverage never vouches for stale text. A replay of the
/// same mutation commits nothing and duplicates no comment, and a
/// settlement's comment is searchable on the same terms.
fn claim_evidence_is_searchable_without_reindex() {
    use orbit_core::app::search::{GlobalSearchKind, GlobalSearchParams};
    use orbit_store::contract::ClaimWorkerUpdate;

    let pair = Pair::new(1);
    let owner = pair.wire.owner.clone();
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let claim = pair.admission(&leaf).receipt.unwrap().claim.unwrap();
    let worker = ClaimInvocation::trusted_worker(
        task.clone(),
        claim.claim_id.clone(),
        FOLLOWER.into(),
        Some(ClaimRun {
            machine_id: FOLLOWER.into(),
            run_id: leaf.clone(),
        }),
    );
    let search = |query: &str| {
        orbit_core::app::search::global_search(
            &owner,
            GlobalSearchParams {
                query: Some(query.into()),
                kind: GlobalSearchKind::Task,
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap()
        .results
        .iter()
        .any(|hit| hit.id.as_deref() == Some(task.as_str()))
    };
    // The task was indexed when it was created and planned, before either
    // token existed.
    assert!(!search("quasarclaimcomment"), "negative control");
    assert!(!search("quasarsettlementcomment"), "negative control");

    let update = ClaimMutation::Update(ClaimWorkerUpdate {
        evidence: ClaimEvidence {
            summary: Some("Summary quasarclaimsummary recorded by the claim.".into()),
            comment: Some("Comment quasarclaimcomment recorded by the claim.".into()),
            ..Default::default()
        },
        ..Default::default()
    });
    task::mutate_execution_claim(
        owner.host(),
        Some(&worker),
        "search-evidence-update",
        &update,
    )
    .expect("the bound worker's update commits");
    assert!(
        search("quasarclaimcomment"),
        "the committed claim comment is searchable without a reindex"
    );
    assert!(
        search("quasarclaimsummary"),
        "the committed claim summary is searchable without a reindex"
    );

    // Replay: the receipt returns the original result, commits nothing,
    // and the evidence stays singly recorded and searchable.
    task::mutate_execution_claim(
        owner.host(),
        Some(&worker),
        "search-evidence-update",
        &update,
    )
    .expect("the same mutation replays its receipt");
    assert_eq!(
        task::get_task_comments(owner.stored(), &task)
            .unwrap()
            .iter()
            .filter(|comment| comment.message.contains("quasarclaimcomment"))
            .count(),
        1,
        "a replay duplicates no claim comment"
    );
    assert!(search("quasarclaimcomment"));

    task::mutate_execution_claim(
        owner.host(),
        Some(&worker),
        "search-evidence-release",
        &ClaimMutation::Release(ClaimEvidence {
            summary: Some("The leaf gave the claim back.".into()),
            comment: Some("Settlement quasarsettlementcomment recorded.".into()),
            ..Default::default()
        }),
    )
    .expect("the bound worker releases its claim");
    assert!(
        search("quasarsettlementcomment"),
        "the settlement comment is searchable without a reindex"
    );
    assert!(
        search("quasarclaimcomment"),
        "earlier claim evidence remains searchable after settlement"
    );
}

/// A claimed worker's tasks are its owner's, and the owner's task reads recover
/// an interrupted commit. A delivery-hold readout on the worker leaves the
/// owner's pending journal alone and still names the `in-progress` routes.
fn a_claimed_workers_delivery_hold_readout_leaves_the_owners_pending_journal() {
    let local = Pair::new(1);
    let drain = local.run_drain();
    let leaf_id = local.launched_leaf(&drain, 1, std::process::id());
    let record = local.admission(&leaf_id);
    let claim = record.receipt.clone().unwrap().claim.unwrap();
    let bound = orbit_core::runtime::with_worker_invocation(
        local.follower.clone(),
        orbit_types::tool::WorkerInvocation {
            owner_machine_id: OWNER.into(),
            owner_workspace_id: record.destination.owner_workspace_id.clone(),
            owner_destination: record.destination.selector.clone(),
            task_id: claim.task_id.clone(),
            claim_id: claim.claim_id.clone(),
            execution: claim.executed_on.clone(),
            bound_run_id: leaf_id.clone(),
        },
        Arc::new(super::claimed_review::ToOwner(local.wire.owner.clone())),
    )
    .unwrap();

    // A held source-repair run in the worker's own job store, naming the task.
    let now = chrono::Utc::now();
    let mut input = json!({"task_ids": [claim.task_id]});
    input[orbit_types::workflow::SOURCE_REPAIR_KEY] = json!({});
    let jobs = bound.stored().stores().jobs();
    let run = jobs
        .insert_job_run("task_pr_pipeline", 1, now, Some(input), None)
        .unwrap();
    jobs.mark_job_run_running(&run.run_id, now, std::process::id())
        .unwrap();
    jobs.complete_job_run_step(
        &run.run_id,
        &orbit_store::contract::JobRunStepParams {
            step_index: 0,
            target_type: orbit_types::workflow::JobTargetType::Job,
            target_id: "task_pr_pipeline".into(),
            started_at: now,
            finished_at: now,
            duration_ms: Some(1),
            exit_code: None,
            lock_wait_ms: None,
            agent_response_json: None,
            state: orbit_types::workflow::JobRunState::Held,
            error_code: Some("delivery_merge_quota_unsent".into()),
            error_message: Some("held".into()),
        },
    )
    .unwrap();
    jobs.finalize_job_run(
        &run.run_id,
        orbit_types::workflow::JobRunState::Held,
        now,
        None,
    )
    .unwrap();

    let owner_db = local.wire.owner.base().global_root().join("orbit.db");
    let owner_workspace = local.wire.owner.base().workspace_id().unwrap();
    let connection = rusqlite::Connection::open(&owner_db).unwrap();
    connection
        .execute(
            "INSERT INTO task_commit_journal (journal_id, workspace_id, task_id, state, intent_json, created_at) \
             VALUES ('claimed-hold-readout', ?1, ?2, 'prepared', '{}', ?3)",
            rusqlite::params![owner_workspace, claim.task_id, now.to_rfc3339()],
        )
        .unwrap();

    let waited = orbit_core::adapter::tool_execution::run_tool(
        &bound,
        "orbit.pipeline.wait",
        json!({"run_ids": [run.run_id], "timeout_seconds": 0}),
    )
    .expect("the worker reads its own run");

    let state: String = connection
        .query_row(
            "SELECT state FROM task_commit_journal WHERE journal_id = 'claimed-hold-readout'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        state, "prepared",
        "the readout must not make the owner recover its pending commit"
    );
    let next = waited["results"][0]["delivery_holds"][0]["next"]
        .as_str()
        .unwrap_or_else(|| panic!("no hold guidance: {waited}"));
    assert!(
        next.contains("`orbit task requeue <task-id> --discard-candidate --reason '<why>'`"),
        "{next}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_claimed_worker_files_follow_up_work_only_from_its_active_claim_scenarios,
    a_claimed_worker_files_follow_up_work_only_from_its_active_claim,
    a_claimed_workers_model_free_friction_uses_claim_attribution,
    a_colliding_owner_run_does_not_supply_a_followers_friction_model,
    an_owner_local_claim_still_uses_its_bound_runs_model,
    a_claimed_worker_searches_and_lists_only_its_owners_workspace,
    agent_input_cannot_select_host_updates_or_escape_the_worker_allowlist,
    a_worker_update_persists_redacted_text_and_a_task_scoped_audit,
    a_claimed_worker_cannot_plant_review_records_that_its_gate_still_writes,
    claim_evidence_is_searchable_without_reindex,
    a_claimed_worker_edits_its_task_without_an_operators_tags,
    a_claimed_workers_delivery_hold_readout_leaves_the_owners_pending_journal
);
