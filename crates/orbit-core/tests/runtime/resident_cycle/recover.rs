//! A resident's `dispatch` right re-pilots and requeues through
//! `orbit.task.recover` (ORB-25959). Both were refused `capability_denied`
//! whatever the grant, because the operator row ran before the cycle guard, so
//! every re-pilot or requeue a resident needed became an escalation. The guard
//! that admits a cycle's ship also decides these actions and the separate
//! `recover` right's `resume_delivery` action.

use orbit_core::app::resident;
use orbit_core::app::task;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;

use super::*;

/// Operator recovery, run and pipeline tools outside the resident grant.
fn operator_only_calls(task: &str, run: &str, workspace: &str) -> Vec<(&'static str, Value)> {
    vec![
        (
            "orbit.task.retry_handoff",
            json!({"id": task, "workspace": workspace}),
        ),
        (
            "orbit.task.revoke_handoff",
            json!({"id": task, "workspace": workspace}),
        ),
        (
            "orbit.task.review_reset",
            json!({"id": task, "workspace": workspace}),
        ),
        (
            "orbit.task.reconcile_review",
            json!({"id": task, "workspace": workspace}),
        ),
        (
            "orbit.workflow.auto",
            json!({"mode": "start", "for_seconds": 60, "workspace": workspace}),
        ),
        (
            "orbit.workflow.run.resume",
            json!({"run_id": run, "workspace": workspace}),
        ),
        (
            "orbit.pipeline.invoke",
            json!({"job_id": "task_pilot_pipeline", "input": {"task_ids": [task]},
                   "workspace": workspace}),
        ),
        (
            "orbit.pipeline.cancel",
            json!({"run_id": run, "confirm": true, "workspace": workspace}),
        ),
    ]
}

fn blocked_task(fx: &Fixture, title: &str) -> String {
    let id = fx.task(title);
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                status_note: Some("escalated by its run".into()),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("block the task");
    id
}

fn repilot(fx: &Fixture, task: &str, workspace: &str) -> Result<Value, String> {
    fx.agent_call(
        "orbit.task.repilot",
        json!({"id": task, "workspace": workspace, "model": "codex"}),
    )
}

fn requeue(fx: &Fixture, task: &str, workspace: &str) -> Result<Value, String> {
    fx.agent_call(
        "orbit.task.requeue",
        json!({"id": task, "reason": "the outage that blocked it cleared",
               "workspace": workspace, "model": "codex"}),
    )
}

fn requeue_discarding_candidate(
    fx: &Fixture,
    task: &str,
    workspace: &str,
) -> Result<Value, String> {
    fx.agent_call(
        "orbit.task.requeue",
        json!({"id": task, "reason": "the outage that blocked it cleared",
               "workspace": workspace, "discard_candidate": true, "model": "codex"}),
    )
}

fn pilot_runs(fx: &Fixture) -> usize {
    orbit_core::app::run::list_job_runs(
        &fx.runtime,
        orbit_core::app::run::JobRunListParams::default(),
    )
    .unwrap()
    .into_iter()
    .filter(|run| run.job_id == "task_pilot_pipeline")
    .count()
}

fn assert_ledgered(reply: &Value, mandate: &str) {
    assert!(
        reply["resident_action_key"]
            .as_str()
            .is_some_and(|key| key.starts_with(&format!("resident:{mandate}:"))),
        "the write is on the cycle's ledger: {reply}"
    );
}

fn assert_operator_refusal(error: &str, tool: &str) {
    assert!(
        error.contains("capability denied:"),
        "{tool} stays operator-only (capability_denied): {error}"
    );
}

#[cfg(unix)]
#[test]
fn a_cycle_with_dispatch_repilots_and_requeues_and_nothing_else_is_widened() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::recover::a_cycle_with_dispatch_repilots_and_requeues_and_nothing_else_is_widened",
    ) {
        return;
    }
    let fx = fixture();
    orbit_core::bootstrap::init::init_workspace_at_root(
        &orbit_common::Env::capture(),
        &fx.global,
        orbit_core::bootstrap::init::InitOptions {
            global_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let proposed = fx.task("Re-pilot me");
    let held = blocked_task(&fx, "Requeue me");
    let mandate = fx.mandate(&proposed);
    fx.grant(&mandate, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "resident-cycle-recover");
    fx.begin_cycle(&run, Utc::now());

    fx.as_brokered_cycle(&mandate, &run, || {
        // A workspace outside the grant is refused before anything runs.
        let error = repilot(&fx, &proposed, "ws_not_granted").expect_err("foreign workspace");
        assert!(error.contains("resident_scope_refused"), "{error}");
        let error = requeue(&fx, &held, "ws_not_granted").expect_err("foreign workspace");
        assert!(error.contains("resident_scope_refused"), "{error}");
        assert_eq!(pilot_runs(&fx), 0, "a refused re-pilot submits nothing");
        assert_eq!(
            task::get_task(fx.runtime.stored(), &held).unwrap().status,
            TaskStatus::Blocked
        );

        let task_before = task::get_task(fx.runtime.stored(), &held).unwrap();
        let history_before = task::get_task_history(fx.runtime.stored(), &held).unwrap();
        let error = requeue_discarding_candidate(&fx, &held, &workspace)
            .expect_err("resident requeues cannot discard a candidate");
        assert!(
            error.contains("capability denied:") && error.contains("discard_candidate"),
            "the typed refusal names the rejected parameter: {error}"
        );
        assert_eq!(
            task::get_task(fx.runtime.stored(), &held).unwrap(),
            task_before,
            "a refused discard does not change the task"
        );
        assert_eq!(
            task::get_task_history(fx.runtime.stored(), &held).unwrap(),
            history_before,
            "a refused discard leaves no requeue history"
        );

        // Even on a non-blocked review task with a stopped published candidate,
        // resident discard stays refused and non-discard stays blocked-only.
        let review_id = fx.task("Review candidate stays protected from resident");
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &review_id,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Review),
                    ..TaskAutomationUpdate::default()
                },
            )
            .expect("move task to review");
        let stopped_run = fx
            .jobs
            .insert_job_run(
                "task_pr_pipeline",
                1,
                Utc::now(),
                Some(json!({"task_id": review_id, "task_ids": [review_id]})),
                None,
            )
            .unwrap();
        orbit_core::app::run::finalize_job_run_with_reservation_cleanup(
            &fx.runtime,
            &stopped_run.run_id,
            JobRunState::Interrupted,
            Utc::now(),
            Some(1),
            orbit_store::TaskReservationReleaseReason::RunTerminal,
        )
        .unwrap();
        let mut pipeline = orbit_types::workflow::PipelineState::new(
            stopped_run.run_id.clone(),
            stopped_run.job_id.clone(),
            json!({"task_id": review_id, "task_ids": [review_id]}),
        );
        pipeline.pipeline["push"] = json!({"branch": "orbit/resident-review", "head_sha": "abc"});
        orbit_core::app::run::write_run_state(fx.runtime.stored(), &stopped_run.run_id, &pipeline)
            .unwrap();
        let review_before = task::get_task(fx.runtime.stored(), &review_id).unwrap();
        let review_history_before =
            task::get_task_history(fx.runtime.stored(), &review_id).unwrap();
        let error = requeue_discarding_candidate(&fx, &review_id, &workspace)
            .expect_err("resident discard stays refused on review tasks with candidates");
        assert!(
            error.contains("capability denied:") && error.contains("discard_candidate"),
            "{error}"
        );
        let error = requeue(&fx, &review_id, &workspace)
            .expect_err("resident non-discard requeue stays blocked-only");
        assert!(
            error.contains("only a blocked task can be requeued"),
            "{error}"
        );
        assert_eq!(
            task::get_task(fx.runtime.stored(), &review_id).unwrap(),
            review_before
        );
        assert_eq!(
            task::get_task_history(fx.runtime.stored(), &review_id).unwrap(),
            review_history_before
        );

        let repiloted = repilot(&fx, &proposed, &workspace).expect("dispatch re-pilots");
        assert_ledgered(&repiloted, &mandate);
        assert_eq!(pilot_runs(&fx), 1, "{repiloted}");

        let requeued = requeue(&fx, &held, &workspace).expect("dispatch requeues");
        assert_ledgered(&requeued, &mandate);
        assert_eq!(
            task::get_task(fx.runtime.stored(), &held).unwrap().status,
            TaskStatus::Backlog,
            "{requeued}"
        );

        // The target task credits the run's agent identity, not the host's
        // process actor, and reads as a resident requeue, not a person's.
        let process_actor = fx
            .runtime
            .base()
            .actor()
            .resolve_write_label(None, None)
            .unwrap();
        assert_ne!(
            process_actor, "codex",
            "the host's actor is a separate identity"
        );
        let history = task::get_task_history(fx.runtime.stored(), &held).unwrap();
        let entry = history
            .iter()
            .find(|entry| entry.event == "operator_requeued")
            .expect("requeue history entry");
        assert_eq!(entry.by, "codex", "{history:?}");
        let comments = task::get_task_comments(fx.runtime.stored(), &held).unwrap();
        let comment = comments
            .iter()
            .find(|comment| comment.message.starts_with("resident requeue"))
            .expect("resident requeue comment");
        assert_eq!(comment.by, "codex", "{comments:?}");
        assert!(
            comments.iter().all(|comment| comment.by != process_actor),
            "no comment credits the host actor: {comments:?}"
        );

        // Exactly these two actions are exempt: the right reaches no other
        // operator-only recover, run or pipeline tool.
        for (tool, input) in operator_only_calls(&held, &run, &workspace) {
            let error = fx.agent_call(tool, input).expect_err(tool);
            assert_operator_refusal(&error, tool);
        }
        // Claim recovery belongs to `recover`, which this grant lacks.
        let error = fx
            .agent_call(
                "orbit.task.recover_claim",
                json!({"id": held, "workspace": workspace}),
            )
            .expect_err("recover_claim needs `recover`");
        assert!(error.contains("resident_right_refused"), "{error}");
    });
    assert_eq!(
        pilot_runs(&fx),
        1,
        "only the granted re-pilot submitted a pilot"
    );
}

#[cfg(unix)]
#[test]
fn repilot_and_requeue_need_a_live_cycle_holding_dispatch() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::recover::repilot_and_requeue_need_a_live_cycle_holding_dispatch",
    ) {
        return;
    }
    let fx = fixture();
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let proposed = fx.task("Re-pilot me");
    let held = blocked_task(&fx, "Requeue me");
    let both = |expected: &str| {
        let error = repilot(&fx, &proposed, &workspace).expect_err("re-pilot is refused");
        assert!(error.contains(expected), "repilot: {error}");
        let error = requeue(&fx, &held, &workspace).expect_err("requeue is refused");
        assert!(error.contains(expected), "requeue: {error}");
    };

    // A live cycle without the right.
    let promote_only = fx.mandate(&proposed);
    fx.grant(&promote_only, &["promote"]);
    let run = fx.cycle_run(&promote_only, "resident-cycle-no-dispatch");
    fx.begin_cycle(&run, Utc::now());
    fx.as_brokered_cycle(&promote_only, &run, || both("resident_right_refused"));

    // A cycle that holds the right but has finished.
    let dispatcher = fx.mandate(&held);
    fx.grant(&dispatcher, &["dispatch"]);
    let run = fx.cycle_run(&dispatcher, "resident-cycle-stale");
    fx.begin_cycle(&run, Utc::now());
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    fx.as_brokered_cycle(&dispatcher, &run, || both("resident_cycle_stale"));

    // A managed run that is no cycle, and a session with no run binding, stay
    // held to the operator row.
    let KeyedJobRunAdmission::Admitted(other) = fx
        .jobs
        .insert_automation_job_run("agent_explore_pipeline", json!({}), "not-a-cycle")
        .unwrap()
    else {
        panic!("a fresh run key admits its run");
    };
    fx.as_cycle_agent(&other.run_id, || {
        let error = repilot(&fx, &proposed, &workspace).unwrap_err();
        assert_operator_refusal(&error, "repilot");
        let error = requeue(&fx, &held, &workspace).unwrap_err();
        assert!(
            error.contains("managed agents cannot requeue blocked tasks"),
            "{error}"
        );
    });
    both("requires the `operator` capability");

    assert_eq!(
        task::get_task(fx.runtime.stored(), &held).unwrap().status,
        TaskStatus::Blocked
    );
    assert_eq!(pilot_runs(&fx), 0, "no refused re-pilot submitted a pilot");
}

#[test]
fn environment_only_cycle_cannot_exercise_operator_rights() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::recover::environment_only_cycle_cannot_exercise_operator_rights",
    ) {
        return;
    }
    let fx = fixture();
    let task = fx.task("Watched task");
    let mandate = fx.mandate(&task);
    fx.grant(&mandate, &["dispatch", "merge"]);
    let run = fx.cycle_run(&mandate, "resident-scope-only");
    fx.begin_cycle(&run, Utc::now());
    let history = task::get_task_history(fx.runtime.stored(), &mandate).unwrap();
    fx.as_cycle_agent(&run, || {
        // No target is needed. Authorization must refuse before validating the
        // operation's input, submitting work, or opening a ledger entry.
        for tool in [
            "orbit.task.repilot",
            "orbit.task.requeue",
            "orbit.workflow.ship",
            "orbit.workflow.land",
        ] {
            let error = fx.agent_call(tool, json!({})).expect_err(tool);
            assert_operator_refusal(&error, tool);
        }
    });
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &mandate).unwrap(),
        history
    );
}

#[cfg(unix)]
#[test]
fn delivery_recovery_refuses_missing_right_scope_and_irreversible_decisions() {
    use orbit_types::task::{
        DecisionAction, DecisionAnswer, DecisionBinding, DecisionGate, DecisionOption,
        DecisionRequest, DecisionRequestState, DecisionRiskTier,
    };

    if !crate::dispatch_admission::isolated(
        "resident_cycle::recover::delivery_recovery_refuses_missing_right_scope_and_irreversible_decisions",
    ) {
        return;
    }
    let mut fx = fixture();
    let (other_workspace, other_runtime, _keep_other) =
        super::friction_update::add_host_workspace(&mut fx);
    let task = blocked_task(&fx, "Delivery requires a human decision");
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let request_call =
        |workspace: &str| {
            fx.agent_call("orbit.task.resume_delivery", json!({
            "id": task, "run_id": "jrun-unobserved", "diagnosis": "Repair the preserved change",
            "workspace": workspace
        }))
        };
    let limited = fx.mandate(&task);
    fx.grant(&limited, &["dispatch", "refresh"]);
    let run = fx.cycle_run(&limited, "limited-recovery");
    fx.begin_cycle(&run, Utc::now());
    fx.as_brokered_cycle(&limited, &run, || {
        let error = request_call(&workspace).unwrap_err();
        assert!(error.contains("resident_right_refused"), "{error}");
    });

    let mandate = fx.mandate(&task);
    fx.grant(&mandate, &["recover"]);
    let run = fx.cycle_run(&mandate, "authorized-recovery");
    fx.begin_cycle(&run, Utc::now());
    let episode = task::get_task_history(fx.runtime.stored(), &task)
        .unwrap()
        .into_iter()
        .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
        .unwrap();
    let mut reject = DecisionAnswer::plain("reject", "Reject the task", "End the delivery");
    reject.option = Some(DecisionOption {
        summary: "Reject the task".into(),
        rewrite: None,
        action: Some(DecisionAction::Reject),
    });
    let request = DecisionRequest::new(
        task.clone(),
        DecisionGate::BlockTriage,
        vec![reject],
        DecisionBinding::BlockEpisode {
            episode: episode
                .at
                .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        },
        "final_recovery".into(),
        Utc::now(),
    );
    assert_eq!(request.answers[0].risk_tier, DecisionRiskTier::Irreversible);
    fx.runtime
        .stored()
        .stores()
        .task_history()
        .update_task_history(
            &task,
            orbit_store::contract::TaskHistoryUpdateParams {
                actor: "system".into(),
                append_history: vec![request.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    fx.as_brokered_cycle(&mandate, &run, || {
        let error = request_call(&other_workspace).unwrap_err();
        assert!(error.contains("resident_scope_refused"), "{error}");
        let error = fx
            .agent_call(
                "orbit.decision.answer",
                json!({"id": request.id, "answer": "reject"}),
            )
            .unwrap_err();
        // A cycle reaches the answer only through `answer_triage`.
        assert!(
            error.contains("resident_right_refused") && error.contains("answer_triage"),
            "{error}"
        );
        let error = request_call(&workspace).unwrap_err();
        assert!(
            error.contains("resident_recovery_decision_refused"),
            "{error}"
        );
        let error = request_call(&workspace).unwrap_err();
        assert!(error.contains("resident_recovery_limit"), "{error}");
    });
    let requests = task::get_task_decision_requests(&fx.runtime, &task).unwrap();
    let still_open = requests.iter().find(|item| item.id == request.id).unwrap();
    assert_eq!(still_open.state, DecisionRequestState::Open);
    assert!(still_open.resolution.is_none());
    assert_eq!(
        task::get_task(fx.runtime.stored(), &task).unwrap().status,
        TaskStatus::Blocked
    );

    // A second mandate covers the other workspace. Its recovery reaches the
    // exact target there and accounts for the attempt on the home mandate.
    let foreign_task = task::add_task(
        &other_runtime,
        TaskAddParams {
            title: "Foreign workspace's held task".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    orbit_core::test_support::EngineHost::new(&other_runtime)
        .apply_task_automation_update(
            &foreign_task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
    let covered = super::friction_update::multi_workspace_mandate(
        &fx,
        &task,
        &[&workspace, &other_workspace],
        &["recover"],
    );
    let run = fx.cycle_run(&covered, "covered-workspace-recovery");
    let brief = fx.begin_cycle(&run, Utc::now());
    fx.as_brokered_cycle(&covered, &run, || {
        let refusal = call(
            &other_runtime,
            "orbit.task.resume_delivery",
            json!({
                "id": foreign_task, "run_id": "jrun-unobserved",
                "workspace": other_workspace, "diagnosis": "Continue the held delivery",
            }),
            McpCapability::Agent,
        )
        .unwrap_err();
        assert!(refusal.contains("source run missing"), "{refusal}");
    });
    let row = fx.latest_action_row(&covered, brief["cycle"].as_str().unwrap());
    assert_eq!(row.tool, "orbit.task.resume_delivery");
    assert_eq!(row.subject.as_deref(), Some(foreign_task.as_str()));
}

#[cfg(unix)]
#[test]
fn delivery_recovery_refuses_a_recommended_archive_but_allows_an_alternative_one() {
    use orbit_types::task::{
        DecisionAction, DecisionAnswer, DecisionBinding, DecisionGate, DecisionOption,
        DecisionRequest, DecisionRiskTier,
    };

    if !crate::dispatch_admission::isolated(
        "resident_cycle::recover::delivery_recovery_refuses_a_recommended_archive_but_allows_an_alternative_one",
    ) {
        return;
    }
    let fx = fixture();
    let workspace = fx.runtime.base().workspace_id().unwrap();
    for archive in [true, false] {
        let task = blocked_task(&fx, "Recovery decision options");
        let mandate = fx.mandate(&task);
        fx.grant(&mandate, &["recover"]);
        let run = fx.cycle_run(
            &mandate,
            if archive {
                "recovery-archive"
            } else {
                "recovery-allowed"
            },
        );
        fx.begin_cycle(&run, Utc::now());
        let episode = task::get_task_history(fx.runtime.stored(), &task)
            .unwrap()
            .into_iter()
            .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
            .unwrap();
        let answer = |id: &str, action| {
            let mut answer = DecisionAnswer::plain(id, id, "Apply this option");
            answer.option = Some(DecisionOption {
                summary: id.into(),
                rewrite: None,
                action: Some(action),
            });
            answer
        };
        let answers = vec![
            answer("requeue", DecisionAction::Requeue),
            answer("archive", DecisionAction::Archive),
        ];
        let request = DecisionRequest::new(
            task.clone(),
            DecisionGate::BlockTriage,
            answers,
            DecisionBinding::BlockEpisode {
                episode: episode
                    .at
                    .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            },
            "final_recovery".into(),
            Utc::now(),
        )
        .with_summary(
            "Recovery decision options".into(),
            Some(if archive { "archive" } else { "requeue" }.into()),
        );
        assert_eq!(request.risk_tier, DecisionRiskTier::Reversible);
        assert!(
            request
                .answers
                .iter()
                .all(|answer| answer.risk_tier == DecisionRiskTier::Reversible)
        );
        assert!(request.human_action.is_none());
        fx.runtime
            .stored()
            .stores()
            .task_history()
            .update_task_history(
                &task,
                orbit_store::contract::TaskHistoryUpdateParams {
                    actor: "system".into(),
                    append_history: vec![request.history_entry("system")],
                    ..Default::default()
                },
            )
            .unwrap();
        fx.as_brokered_cycle(&mandate, &run, || {
            let error = fx.agent_call("orbit.task.resume_delivery", json!({
                "id": task, "run_id": "jrun-unobserved", "diagnosis": "Repair the preserved change",
                "workspace": workspace
            })).unwrap_err();
            if archive {
                assert!(
                    error.contains("resident_recovery_decision_refused"),
                    "{error}"
                );
            } else {
                assert!(error.contains("source run missing"), "{error}");
            }
        });
    }
}

/// A run cancelled in each of two covered workspaces, each call stopped before its
/// outcome is recorded: each held reservation names the caller's workspace as
/// its origin and the workspace its write was resolved to as its destination.
#[cfg(unix)]
#[test]
fn each_interrupted_cross_workspace_write_reservation_names_its_destination() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::recover::each_interrupted_cross_workspace_write_reservation_names_its_destination",
    ) {
        return;
    }
    let mut fx = fixture();
    let (other_id, _other, _other_root) = super::friction_update::add_host_workspace(&mut fx);
    let home_id = fx.runtime.base().workspace_id().unwrap();
    let watched = fx.task("Cancel subject");
    let mandate = super::friction_update::multi_workspace_mandate(
        &fx,
        &watched,
        &[&home_id, &other_id],
        &["jobs"],
    );
    let run = fx.cycle_run(&mandate, "resident-interrupted-cancel");
    fx.begin_cycle(&run, Utc::now());
    // Every call stops before its outcome row: the reservation stays held,
    // as it does when the process ends mid-call.
    rusqlite::Connection::open(fx.global.join("orbit.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER stop_cancel_rows BEFORE INSERT ON audit_events
             WHEN NEW.tool_name = 'orbit.pipeline.cancel'
             BEGIN SELECT RAISE(ABORT, 'stopped before the outcome'); END;",
        )
        .unwrap();
    for workspace in [&home_id, &other_id] {
        fx.as_brokered_cycle(&mandate, &run, || {
            let _ = fx.agent_call(
                "orbit.pipeline.cancel",
                json!({"run_id": "jrun-absent", "workspace": workspace, "model": "codex"}),
            );
        });
    }
    let held = fx
        .runtime
        .stored()
        .stores()
        .host_store()
        .read()
        .unwrap()
        .audit_reservation()
        .list()
        .unwrap();
    let mut destinations: Vec<_> = held
        .iter()
        .filter(|held| held.reservation.tool_name == "orbit.pipeline.cancel")
        .map(|held| held.reservation.destination_workspace_id.clone())
        .collect();
    destinations.sort();
    let mut expected = vec![Some(home_id.clone()), Some(other_id.clone())];
    expected.sort();
    assert_eq!(destinations, expected, "{held:?}");
}

/// A run is host-local execution, so an operator cancels one on a replica
/// checkout; a resident's rights cover owned workspaces, so its call for the
/// same run is refused before the cycle ledgers or records anything.
#[cfg(unix)]
#[test]
fn a_replica_run_is_cancelled_for_an_operator_and_refused_for_a_resident() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::recover::a_replica_run_is_cancelled_for_an_operator_and_refused_for_a_resident",
    ) {
        return;
    }
    use orbit_core::runtime::workspace::catalog::FederatedWorkspaceTarget;

    let mut fx = fixture();
    let (other_id, other, _other_root) = super::friction_update::add_host_workspace(&mut fx);
    let home_id = fx.runtime.base().workspace_id().unwrap();
    let watched = fx.task("Replica cancel subject");
    let mandate = super::friction_update::multi_workspace_mandate(
        &fx,
        &watched,
        &[&home_id, &other_id],
        &["jobs"],
    );
    let cycle = fx.cycle_run(&mandate, "resident-replica-cancel");
    fx.begin_cycle(&cycle, Utc::now());

    // The covered workspace is now a replica of another machine's.
    let replica =
        orbit_core::runtime::with_coordination_write_owner(other, Some("owner-machine".into()));
    let target = |rt: &Run, id: &str| FederatedWorkspaceTarget {
        workspace_id: id.into(),
        name: rt.base().workspace_label(),
        repo_root: rt.base().paths().repo_root.clone(),
    };
    let catalog = super::drain_status_read::HostWorkspaces::new(
        vec![target(&fx.runtime, &home_id), target(&replica, &other_id)],
        vec![fx.runtime.clone(), replica.clone()],
    );
    fx.runtime = orbit_core::runtime::with_workspace_catalog(fx.runtime.clone(), catalog);

    let jobs = orbit_core::runtime::JobRuns::shared(
        replica.stored().sqlite_store().unwrap(),
        other_id.clone(),
    );
    let run = jobs
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
        .unwrap()
        .run_id;
    let state = || jobs.get_job_run(&run).unwrap().unwrap().state;
    let cancel_records = || {
        fx.db()
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE tool_name LIKE 'pipeline.run.cancel%'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    let input = json!({"run_id": run, "confirm": true, "workspace": other_id});

    let refused = fx.as_brokered_shipped_cycle(&mandate, &cycle, || {
        fx.agent_call("orbit.pipeline.cancel", input.clone())
            .unwrap_err()
    });
    assert!(refused.contains("owner-machine"), "{refused}");
    assert_eq!(state(), JobRunState::Pending);
    assert_eq!(cancel_records(), 0);
    assert!(
        super::friction_update::cycle_action_rows(&fx, &mandate, &cycle).is_empty(),
        "a refused cancel takes no action key"
    );

    let operator = |input: Value| {
        call(
            &replica,
            "orbit.pipeline.cancel",
            input,
            McpCapability::Operator,
        )
    };
    // The tool offers neither an unconfirmed cancel nor the wider options.
    let unconfirmed = operator(json!({"run_id": run})).unwrap_err();
    assert!(unconfirmed.contains("confirm"), "{unconfirmed}");
    for option in ["force", "block", "reason", "queued_only"] {
        let mut wider = json!({"run_id": run, "confirm": true});
        wider[option] = json!(true);
        let error = operator(wider).unwrap_err();
        assert!(error.contains(option), "{error}");
    }
    assert_eq!(state(), JobRunState::Pending);

    let cancelled = operator(json!({"run_id": run, "confirm": true})).unwrap();
    assert_eq!(cancelled["outcome"], "cancelled", "{cancelled}");
    assert_eq!(cancelled["previous_state"], "pending", "{cancelled}");
    assert_eq!(cancelled["source"], "orbit.pipeline.cancel", "{cancelled}");
    assert!(cancelled["actor"].is_string(), "{cancelled}");
    assert_eq!(state(), JobRunState::Cancelled);
}

/// A job, cancel or recovery write takes its target from its input's
/// `workspace`. Opened in another covered workspace without one, it was
/// applied to the cycle's home workspace (ORB-40924).
#[cfg(unix)]
#[test]
fn a_write_opened_in_another_workspace_without_a_named_target_never_reaches_home() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::recover::a_write_opened_in_another_workspace_without_a_named_target_never_reaches_home",
    ) {
        return;
    }
    let mut fx = fixture();
    let (other_id, other, _other_root) = super::friction_update::add_host_workspace(&mut fx);
    orbit_core::bootstrap::init::init_workspace_at_root(
        &orbit_common::Env::capture(),
        &fx.global,
        orbit_core::bootstrap::init::InitOptions {
            global_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let home_id = fx.runtime.base().workspace_id().unwrap();
    fx.managed_workspace.replace(Some(home_id.clone()));
    let task = blocked_task(&fx, "Home's held delivery");
    let mandate = super::friction_update::multi_workspace_mandate(
        &fx,
        &task,
        &[&home_id, &other_id],
        &["jobs", "recover"],
    );
    let cycle = fx.cycle_run(&mandate, "resident-opened-elsewhere");
    fx.begin_cycle(&cycle, Utc::now());
    let pending = || {
        fx.jobs
            .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
            .unwrap()
            .run_id
    };
    let (run, named_run) = (pending(), pending());
    let invoke = json!({"job_name": "task_pilot_pipeline", "input": {"task_ids": [task]}});
    let cancel = json!({"run_id": run, "confirm": true});
    let resume = json!({"id": task, "run_id": "jrun-unobserved", "diagnosis": "Repair it"});

    fx.as_brokered_shipped_cycle(&mandate, &cycle, || {
        for (tool, input) in [
            ("orbit.pipeline.invoke", &invoke),
            ("orbit.pipeline.cancel", &cancel),
            ("orbit.task.resume_delivery", &resume),
        ] {
            let error = call(&other, tool, input.clone(), McpCapability::Agent).expect_err(tool);
            assert!(
                error.contains("serves only this run's workspace") && error.contains(&other_id),
                "{tool} names the selector it refused: {error}"
            );
        }
    });
    assert_eq!(fx.run_state(&run), "pending");
    assert_eq!(pilot_runs(&fx), 0);
    assert!(
        super::friction_update::cycle_action_rows(&fx, &mandate, &cycle).is_empty(),
        "a refused write takes no action key"
    );

    // Named in the input from elsewhere, or opened at home with no name, the
    // write reaches home.
    fx.as_brokered_shipped_cycle(&mandate, &cycle, || {
        let mut named = json!({"run_id": named_run, "confirm": true});
        named["workspace"] = json!(home_id);
        call(&other, "orbit.pipeline.cancel", named, McpCapability::Agent).unwrap();
        for (tool, input) in [
            ("orbit.pipeline.invoke", invoke.clone()),
            ("orbit.pipeline.cancel", cancel.clone()),
        ] {
            fx.agent_call(tool, input).expect(tool);
        }
        let error = fx
            .agent_call("orbit.task.resume_delivery", resume.clone())
            .unwrap_err();
        assert!(error.contains("source run missing"), "{error}");
    });
    assert_eq!(fx.run_state(&named_run), "cancelled");
    assert_eq!(fx.run_state(&run), "cancelled");
    assert_eq!(pilot_runs(&fx), 1);
}

/// A brokered resident cycle holding `jobs` cannot invoke a pipeline with
/// `default_input: true`: the broker applies the `orbit.routine.control` input
/// floor before the tool host runs, admitting no run and taking no action key.
#[cfg(unix)]
#[test]
fn a_resident_pipeline_invoke_with_default_input_is_refused() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::recover::a_resident_pipeline_invoke_with_default_input_is_refused",
    ) {
        return;
    }
    let fx = fixture();
    let home_id = fx.runtime.base().workspace_id().unwrap();
    let task = blocked_task(&fx, "Default input refusal");
    let mandate = fx.mandate(&task);
    fx.grant(&mandate, &["jobs"]);
    let cycle = fx.cycle_run(&mandate, "resident-default-input-refused");
    fx.begin_cycle(&cycle, Utc::now());

    let error = fx.as_brokered_shipped_cycle(&mandate, &cycle, || {
        fx.agent_call(
            "orbit.pipeline.invoke",
            json!({
                "job_name": "task_pilot_pipeline",
                "default_input": true,
                "workspace": home_id,
            }),
        )
        .unwrap_err()
    });
    assert!(error.contains("capability denied"), "{error}");
    assert!(error.contains("orbit.routine.control"), "{error}");
    assert_eq!(pilot_runs(&fx), 0);
    assert!(
        super::friction_update::cycle_action_rows(&fx, &mandate, &cycle).is_empty(),
        "a floor-refused invoke takes no action key"
    );
}

#[cfg(unix)]
#[cfg(unix)]
#[test]
fn delivery_recovery_proceeds_when_recommended_requeue_is_refused_only_for_checks_or_conflict() {
    use orbit_core::runtime::task_pr_forge::{ForgePullRequest, PullRequestBlockers, TaskPrForge};
    use orbit_types::task::{
        DecisionAction, DecisionAnswer, DecisionBinding, DecisionGate, DecisionOption,
        DecisionRequest, ExternalRef,
    };

    if !crate::dispatch_admission::isolated(
        "resident_cycle::recover::delivery_recovery_proceeds_when_recommended_requeue_is_refused_only_for_checks_or_conflict",
    ) {
        return;
    }

    struct BlockerForge(PullRequestBlockers);
    impl TaskPrForge for BlockerForge {
        fn open_pull_requests(
            &self,
            _: &std::path::Path,
        ) -> Result<Vec<ForgePullRequest>, orbit_common::OrbitError> {
            Ok(vec![self.0.pull.clone()])
        }

        fn authenticated_login(
            &self,
            _: &std::path::Path,
        ) -> Result<String, orbit_common::OrbitError> {
            Ok(self.0.pull.author.clone())
        }

        fn close_pull_request(
            &self,
            _: &std::path::Path,
            _: u64,
            _: &str,
        ) -> Result<(), orbit_common::OrbitError> {
            Ok(())
        }

        fn pull_request_blockers(
            &self,
            _: &std::path::Path,
            number: u64,
        ) -> Result<Option<PullRequestBlockers>, orbit_common::OrbitError> {
            Ok((number == 17).then(|| self.0.clone()))
        }
    }

    let make_blockers = |head: &str,
                         branch: &str,
                         conflicting: bool,
                         failed: &[&str],
                         pending: &[&str],
                         passed: &[&str]| {
        PullRequestBlockers {
            pull: ForgePullRequest {
                number: 17,
                head_branch: branch.to_string(),
                body: String::new(),
                author: "orbit-bot".into(),
            },
            head_sha: head.to_string(),
            conflicting,
            failed_required_checks: failed.iter().map(|s| (*s).to_string()).collect(),
            pending_required_checks: pending.iter().map(|s| (*s).to_string()).collect(),
            passed_required_checks: passed.iter().map(|s| (*s).to_string()).collect(),
            inconclusive_required_checks: Vec::new(),
            unreported_required_checks: Vec::new(),
            requires_status_checks: Some(true),
            policy_read_failure: None,
            merged_proof_gap: None,
            merge_base: None,
        }
    };

    for (case, conflicting, failed, pending, passed, expect_refused, human_action, add_reject) in [
        (
            "failed_required_check",
            false,
            &["Check/Clippy/Test"][..],
            &[][..],
            &[][..],
            false,
            None,
            false,
        ),
        (
            "pending_required_check",
            false,
            &[][..],
            &["Test shard 1"][..],
            &[][..],
            false,
            None,
            false,
        ),
        (
            "conflicting_pr",
            true,
            &[][..],
            &[][..],
            &["Check/Clippy/Test"][..],
            false,
            None,
            false,
        ),
        (
            "human_action_still_refused",
            true,
            &[][..],
            &[][..],
            &[][..],
            true,
            Some("Rotate the secret first."),
            false,
        ),
        (
            "higher_risk_answer_still_refused",
            true,
            &[][..],
            &[][..],
            &[][..],
            true,
            None,
            true,
        ),
    ] {
        let mut fx = fixture();
        orbit_core::bootstrap::init::init_workspace_at_root(
            &orbit_common::Env::capture(),
            &fx.global,
            orbit_core::bootstrap::init::InitOptions {
                global_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        let task_id = fx.task(&format!("Published blocked task ({case})"));
        let branch = format!("orbit/{task_id}-01234567");
        let pipeline_yaml: serde_yaml::Value =
            serde_yaml::from_str(include_str!("../../../assets/jobs/task_pr_pipeline.yaml"))
                .unwrap();
        let step_index = |step_id: &str| -> u32 {
            pipeline_yaml["spec"]["steps"]
                .as_sequence()
                .unwrap()
                .iter()
                .position(|step| step["id"].as_str() == Some(step_id))
                .unwrap_or_else(|| panic!("task_pr_pipeline.yaml missing step `{step_id}`"))
                as u32
        };
        let repo_head = String::from_utf8(
            crate::git_test_support::command()
                .args(["rev-parse", "HEAD"])
                .current_dir(&fx.repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();
        let bare_remote = fx._root.path().join("origin.git");
        assert!(
            crate::git_test_support::command()
                .args(["init", "--bare", "-q", bare_remote.to_str().unwrap()])
                .status()
                .unwrap()
                .success()
        );
        let instead_of = format!("url.{}.insteadOf", bare_remote.display());
        for args in [
            vec!["branch", &branch, "HEAD"],
            vec!["remote", "add", "origin", "https://github.com/o/r.git"],
            vec!["config", &instead_of, "https://github.com/o/r.git"],
            vec!["push", "-q", "origin", "HEAD:refs/heads/main"],
            vec!["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")],
            vec!["fetch", "-q", "origin"],
        ] {
            assert!(
                crate::git_test_support::command()
                    .args(args)
                    .current_dir(&fx.repo)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let pr_json = fx._root.path().join("pr.json");
        std::fs::write(
            &pr_json,
            json!({
                "number": 17,
                "state": "OPEN",
                "headRefName": branch,
                "headRefOid": repo_head,
                "baseRefName": "main",
                "url": "https://github.com/o/r/pull/17",
                "autoMergeRequest": null,
                "mergedAt": null,
                "mergeCommit": null,
                "mergeable": if conflicting { "CONFLICTING" } else { "MERGEABLE" },
                "mergeStateStatus": if conflicting { "DIRTY" } else { "BLOCKED" },
                "statusCheckRollup": [],
                "reviewDecision": "",
                "isDraft": true,
            })
            .to_string(),
        )
        .unwrap();
        let bin = fx._root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let gh = bin.join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\n[ \"$1 $2 $3\" = \"pr view 17\" ] || exit 99\ncat '{}'\n",
                pr_json.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path_val = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .unwrap();
        let mut env_vars: Vec<(std::ffi::OsString, std::ffi::OsString)> =
            orbit_common::Env::capture()
                .vars()
                .filter(|(k, _)| *k != "PATH")
                .map(|(k, v)| (k.to_os_string(), v.to_os_string()))
                .collect();
        env_vars.push((std::ffi::OsString::from("PATH"), path_val));
        let test_env = orbit_common::Env::from_vars(env_vars);
        let forge = Arc::new(BlockerForge(make_blockers(
            &repo_head,
            &branch,
            conflicting,
            failed,
            pending,
            passed,
        )));
        fx.runtime = orbit_core::test_support::with_runtime_env(
            orbit_core::runtime::with_automation_execution_location(
                orbit_core::runtime::with_task_pr_forge(fx.runtime.clone(), forge),
                Some(orbit_types::task::ExecutionLocation {
                    machine_id: "hm_fixture".into(),
                    machine_name: None,
                }),
            ),
            test_env,
        );

        let workspace = fx.runtime.base().workspace_id().unwrap();
        let source_run = orbit_core::test_support::EngineHost::new(&fx.runtime)
            .insert_job_run(
                "task_pr_pipeline",
                1,
                Utc::now(),
                Some(json!({"task_id": task_id, "task_ids": [task_id]})),
                None,
            )
            .unwrap();
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .mark_job_run_running(&source_run.run_id, Utc::now(), 999_999_999)
            .unwrap();
        let task_spec = task::get_task(fx.runtime.stored(), &task_id)
            .unwrap()
            .spec_digest();
        let mut pipeline = orbit_types::workflow::PipelineState::new(
            source_run.run_id.clone(),
            source_run.job_id.clone(),
            json!({"task_id": task_id, "task_ids": [task_id]}),
        );
        for (id, output) in [
            (
                "worktree",
                json!({
                    "head_ref": branch,
                    "base_sha": repo_head,
                    "job_run_id": source_run.run_id,
                }),
            ),
            (
                "commit",
                json!({
                    "phase": "commit",
                    "decision": "performed",
                    "committed": true,
                    "task_id": task_id,
                    "job_run_id": source_run.run_id,
                    "base_sha": repo_head,
                    "commit_sha": repo_head,
                }),
            ),
            (
                "prepare_branch",
                json!({
                    "phase": "prepare",
                    "base": "main",
                    "base_ref": "origin/main",
                    "base_sha": repo_head,
                    "head": branch,
                    "head_sha": repo_head,
                    "remote_sha": null,
                    "sync_required": true,
                }),
            ),
            (
                "sync_base",
                json!({
                    "phase": "rebase",
                    "base": "main",
                    "base_ref": "origin/main",
                    "base_sha": repo_head,
                    "head": branch,
                    "head_sha_before": repo_head,
                    "head_sha": repo_head,
                    "rewritten": false,
                    "remote_sha_before": null,
                }),
            ),
            (
                "push",
                json!({
                    "phase": "push",
                    "local_sha": repo_head,
                    "branch": branch,
                    "remote_sha_before": null,
                }),
            ),
            (
                "pr_open",
                json!({
                    "phase": "pr_open",
                    "pr_number": "17",
                    "head": branch,
                    "base": "main",
                    "base_ref": "origin/main",
                    "base_sha": repo_head,
                    "pr_url": "https://github.com/o/r/pull/17",
                }),
            ),
        ] {
            let index = step_index(id);
            pipeline.record_step(index, JobRunState::Success, Some(output.clone()), None);
            pipeline.record_pipeline_output(id, output);
            orbit_core::test_support::EngineHost::new(&fx.runtime)
                .complete_job_run_step(
                    &source_run.run_id,
                    &orbit_store::JobRunStepParams {
                        step_index: index as usize,
                        target_type: orbit_types::workflow::JobTargetType::Activity,
                        target_id: id.into(),
                        state: JobRunState::Success,
                        started_at: source_run.created_at,
                        finished_at: Utc::now(),
                        duration_ms: Some(1),
                        exit_code: Some(0),
                        lock_wait_ms: None,
                        agent_response_json: None,
                        error_code: None,
                        error_message: None,
                    },
                )
                .unwrap();
        }
        orbit_core::app::run::finalize_job_run_with_reservation_cleanup(
            &fx.runtime,
            &source_run.run_id,
            JobRunState::Failed,
            Utc::now(),
            Some(1),
            orbit_store::TaskReservationReleaseReason::RunTerminal,
        )
        .unwrap();
        pipeline.record_failure_activity(
            "pr_failure_handoff".into(),
            "complete_pr".into(),
            json!({
                "decision": "review_completion_failure",
                "candidate_preserved": true,
                "failed_step_id": "complete_pr",
                "handoff_run_id": source_run.run_id,
                "task_id": task_id,
                "task_spec_digest": task_spec,
                "pr_number": "17",
            }),
        );
        orbit_core::app::run::write_run_state(fx.runtime.stored(), &source_run.run_id, &pipeline)
            .unwrap();
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &task_id,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Blocked),
                    status_note: Some("PR checks failed or conflicted".into()),
                    job_run_id: Some(source_run.run_id.clone()),
                    external_refs: vec![ExternalRef {
                        system: "github-pr".into(),
                        id: "17".into(),
                        url: Some("https://github.com/o/r/pull/17".into()),
                    }],
                    ..TaskAutomationUpdate::default()
                },
            )
            .unwrap();
        let episode = task::get_task_history(fx.runtime.stored(), &task_id)
            .unwrap()
            .into_iter()
            .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
            .unwrap();
        let mut requeue_opt = DecisionAnswer::plain("requeue", "Requeue", "Return to backlog");
        requeue_opt.option = Some(DecisionOption {
            summary: "Requeue".into(),
            rewrite: None,
            action: Some(DecisionAction::Requeue),
        });
        let mut answers = vec![requeue_opt];
        if add_reject {
            let mut reject_opt = DecisionAnswer::plain("reject", "Reject", "Drop the task");
            reject_opt.option = Some(DecisionOption {
                summary: "Reject".into(),
                rewrite: None,
                action: Some(DecisionAction::Reject),
            });
            answers.push(reject_opt);
        }
        let mut request = DecisionRequest::new(
            task_id.clone(),
            DecisionGate::BlockTriage,
            answers,
            DecisionBinding::BlockEpisode {
                episode: episode
                    .at
                    .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            },
            "final_recovery".into(),
            Utc::now(),
        )
        .with_summary("Published candidate stopped".into(), Some("requeue".into()));
        if let Some(action) = human_action {
            request.human_action = Some(action.into());
        }
        fx.runtime
            .stored()
            .stores()
            .task_history()
            .update_task_history(
                &task_id,
                orbit_store::contract::TaskHistoryUpdateParams {
                    actor: "system".into(),
                    append_history: vec![request.history_entry("system")],
                    ..Default::default()
                },
            )
            .unwrap();

        // Confirm the requeue is refused specifically for checks or conflict.
        let requeue_err = task::update_task_as_human(
            &fx.runtime,
            &task_id,
            TaskUpdateParams {
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
            "human:operator".into(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            requeue_err.contains("required checks")
                || requeue_err.contains("conflicts with its base"),
            "{case}: expected checks/conflict requeue refusal, got: {requeue_err}"
        );

        // Normal derived reads still clear `recommended` when requeue is refused.
        let derived = task::get_task_decision_requests(&fx.runtime, &task_id).unwrap();
        let shown = derived.iter().find(|r| r.id == request.id).unwrap();
        assert_eq!(
            shown.recommended, None,
            "{case}: derived read clears refused requeue recommendation"
        );

        let mandate = fx.mandate(&task_id);
        fx.grant(&mandate, &["recover"]);
        let cycle = fx.cycle_run(&mandate, &format!("recover-checks-{case}"));
        fx.begin_cycle(&cycle, Utc::now());
        fx.as_brokered_cycle(&mandate, &cycle, || {
            let error = fx
                .agent_call(
                    "orbit.task.resume_delivery",
                    json!({
                        "id": task_id,
                        "run_id": "jrun-unobserved",
                        "diagnosis": "Repair failing checks or conflict",
                        "workspace": workspace,
                    }),
                )
                .unwrap_err();
            if expect_refused {
                assert!(
                    error.contains("resident_recovery_decision_refused"),
                    "{case}: expected decision refusal, got: {error}"
                );
            } else {
                assert!(
                    !error.contains("resident_recovery_decision_refused")
                        && error.contains("source run missing"),
                    "{case}: recovery must proceed past open requeue decision, got: {error}"
                );
            }
        });
    }
}
