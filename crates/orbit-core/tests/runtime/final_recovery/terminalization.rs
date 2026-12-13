//! Final recovery through failing engine execution and real runtime cleanup.
//! [ORB-13994] The run failure must preserve its own requeue while ordinary
//! backlog tasks and the other recovery outcomes keep their behavior.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_engine::activity_job::{load_activity_asset, load_job_asset};
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{
    DispatchError, FinalRecoveryAdmission, FinalRecoveryAdmissionRequest, FinalRecoveryApplication,
    FinalRecoveryApplied, TaskAutomationUpdate, V2AuditWriter, WORKFLOW_RUN_FAILED_EVENT,
    execute_job_with_resume,
};
use orbit_engine::{Recovery, RunLifecycle};
use orbit_store::contract::JobRunStepParams;
use orbit_tools::ToolContext;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::activity_job::{JobV2, V2AuditEventKind};
use orbit_types::workflow::{
    FinalRecoveryCheckpointOutcome, FinalRecoveryDecision, JobRunState, JobTargetType,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Fixture, fixture};

/// Script only the activity results; admission, application, checkpoints and
/// failed-run cleanup use the composed runtime and its real stores.
struct FailingPipeline<'a> {
    fixture: &'a Fixture,
    run: &'a str,
    task: &'a str,
    decision: Value,
    failure_status: TaskStatus,
    /// Leave the task status alone. An already-settled task cannot be moved
    /// back to in progress by the failing step.
    keep_status: bool,
    /// Counts invocations of the job's failure activity.
    handoffs: Option<&'a AtomicUsize>,
}

impl_test_host! {
    impl Dispatch for FailingPipeline<'_> {
        fn run_deterministic(
            &self,
            action: &str,
            _config: &Value,
            _input: &Value,
            _context: ToolContext,
        ) -> Result<Value, DispatchError> {
            match action {
                "setup" => {
                    if !self.keep_status {
                        orbit_core::test_support::EngineHost::new(self.fixture.runtime.run())
                            .apply_task_automation_update(
                                self.task,
                                TaskAutomationUpdate {
                                    status: Some(TaskStatus::InProgress),
                                    job_run_id: Some(self.run.to_string()),
                                    ..Default::default()
                                },
                            )
                            .map_err(|error| DispatchError::JobExecution(error.to_string()))?;
                    }
                    Ok(json!({"workspace_path": self.fixture.repo, "base_ref": "main"}))
                }
                "implement" => {
                    // A task may have returned to backlog before the failure.
                    if !self.keep_status {
                        orbit_core::test_support::EngineHost::new(self.fixture.runtime.run())
                            .apply_task_automation_update(
                                self.task,
                                TaskAutomationUpdate {
                                    status: Some(self.failure_status),
                                    ..Default::default()
                                },
                            )
                            .map_err(|error| DispatchError::JobExecution(error.to_string()))?;
                    }
                    Err(DispatchError::DeterministicActionFailed {
                        action: action.to_string(),
                        message: "injected implementation failure".to_string(),
                    })
                }
                "decide" => Ok(self.decision.clone()),
                "handoff" => {
                    if let Some(handoffs) = self.handoffs {
                        handoffs.fetch_add(1, Ordering::SeqCst);
                    }
                    Ok(json!({"blocked": true}))
                }
                _ => panic!("unexpected fixture action: {action}"),
            }
        }
    }
}

impl_test_host! { impl HostEnvironment for FailingPipeline<'_> {} }

impl_test_host! { impl RuntimeHostRunSettings for FailingPipeline<'_> {} }

impl_test_host! {
    impl RunLifecycle for FailingPipeline<'_> {
        fn apply_task_automation_update(
            &self,
            task_id: &str,
            update: TaskAutomationUpdate,
        ) -> Result<(), OrbitError> {
            orbit_core::test_support::EngineHost::new(self.fixture.runtime.run())
                .apply_task_automation_update(task_id, update)
        }
    }
}

impl_test_host! {
    impl Recovery for FailingPipeline<'_> {
        fn checkpoint_step(
            &self,
            run_id: &str,
            index: u32,
            step_id: &str,
            output: &Value,
            compound: &BTreeMap<String, Value>,
            script_outputs: &BTreeMap<String, orbit_types::workflow::activity_job::ScriptOutputSet>,
        ) -> Result<(), DispatchError> {
            orbit_core::test_support::EngineHost::new(self.fixture.runtime.run()).checkpoint_step(
                run_id,
                index,
                step_id,
                output,
                compound,
                script_outputs,
            )
        }

        fn final_recovery_log_tail(&self, run_id: &str) -> Result<Option<String>, OrbitError> {
            Recovery::final_recovery_log_tail(
                &orbit_core::test_support::EngineHost::new(self.fixture.runtime.run()),
                run_id,
            )
        }

        fn admit_final_recovery(
            &self,
            run_id: &str,
            request: &FinalRecoveryAdmissionRequest,
        ) -> Result<FinalRecoveryAdmission, OrbitError> {
            orbit_core::test_support::EngineHost::new(self.fixture.runtime.run())
                .admit_final_recovery(run_id, request)
        }

        fn apply_final_recovery(
            &self,
            run_id: &str,
            application: &FinalRecoveryApplication,
        ) -> Result<FinalRecoveryApplied, OrbitError> {
            Recovery::apply_final_recovery(
                &orbit_core::test_support::EngineHost::new(self.fixture.runtime.run()),
                run_id,
                application,
            )
        }
    }
}

impl_test_host! { impl ReviewGate for FailingPipeline<'_> {} }

impl_test_host! {
    impl RuntimeHostProcessEnvironment for FailingPipeline<'_> {}
}

fn failing_job() -> JobV2 {
    let step =
        |id: &str| json!({"id": id, "spec": {"type": "deterministic", "action": id, "config": {}}});
    let mut job = load_job_asset(
        &json!({
            "schemaVersion": 2,
            "kind": "Job",
            "metadata": {"name": "final_recovery_fixture"},
            "spec": {
                "state": "enabled",
                "kind": "workflow",
                "steps": [step("setup"), step("implement"), step("deliver")],
            },
        })
        .to_string(),
    )
    .unwrap()
    .spec;
    let activity = |name| {
        load_activity_asset(
            &json!({
                "schemaVersion": 2,
                "kind": "Activity",
                "metadata": {"name": name},
                "spec": {"type": "deterministic", "description": name, "action": name, "config": {}},
            })
            .to_string(),
        )
        .unwrap()
        .spec
    };
    job.failure_activity = Some("handoff".to_string());
    job.resolved_failure_activity = Some(activity("handoff"));
    job.final_recovery_activity = Some("decide".to_string());
    job.resolved_final_recovery_activity = Some(activity("decide"));
    job
}

/// Extra controls for a failing pipeline. The ordinary path moves the task
/// and does not count the failure activity.
struct PipelineFailure<'a> {
    keep_status: bool,
    handoffs: Option<&'a AtomicUsize>,
}

/// Fail a real engine step, apply its final decision and terminalize through
/// Core's ordinary cleanup. Return the task's snapshot before cleanup so the
/// assertions detect any later status, history or comment write.
fn fail_pipeline(
    fixture: &Fixture,
    run: &str,
    task: &str,
    decision: Value,
    completion: &str,
    failure_status: TaskStatus,
) -> (Value, Vec<(String, Option<String>)>) {
    fail_pipeline_with(
        fixture,
        run,
        task,
        decision,
        completion,
        failure_status,
        PipelineFailure {
            keep_status: false,
            handoffs: None,
        },
    )
}

fn fail_pipeline_with(
    fixture: &Fixture,
    run: &str,
    task: &str,
    decision: Value,
    completion: &str,
    failure_status: TaskStatus,
    failure: PipelineFailure<'_>,
) -> (Value, Vec<(String, Option<String>)>) {
    let audit = V2AuditWriter::with_disk_sinks(
        &fixture.repo.join("audit"),
        orbit_store::Store::open_in_memory().unwrap(),
        "ws_fixture",
        run,
        "fixture",
        Some(&fixture.repo),
    )
    .unwrap();
    let result = execute_job_with_resume(
        &failing_job(),
        json!({"task_ids": [task], "completion": completion}),
        run,
        audit.clone(),
        &FailingPipeline {
            fixture,
            run,
            task,
            decision,
            failure_status,
            keep_status: failure.keep_status,
            handoffs: failure.handoffs,
        },
        None,
    );
    assert!(
        !result.as_ref().is_ok_and(|outcome| outcome.success),
        "the implementation step failed: {result:?}"
    );
    let before = orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.task.show",
        json!({"id": task}),
    )
    .unwrap();
    let now = Utc::now();
    orbit_core::test_support::EngineHost::new(fixture.runtime.run())
        .complete_job_run_step(
            run,
            &JobRunStepParams {
                lock_wait_ms: None,
                step_index: 1,
                target_type: JobTargetType::Activity,
                target_id: "implement".to_string(),
                started_at: now,
                finished_at: now,
                duration_ms: Some(1),
                exit_code: Some(1),
                agent_response_json: None,
                state: JobRunState::Failed,
                error_code: Some("STEP_FAILED".to_string()),
                error_message: Some("injected implementation failure".to_string()),
            },
        )
        .unwrap();
    orbit_core::test_support::EngineHost::new(fixture.runtime.run())
        .finalize_job_run(run, JobRunState::Failed, now, Some(1))
        .unwrap();
    assert_eq!(
        fixture.jobs.get_job_run(run).unwrap().unwrap().state,
        JobRunState::Failed
    );
    let attempts = audit
        .events_snapshot()
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind {
            V2AuditEventKind::FinalRecoveryAttempted {
                outcome, decision, ..
            } => Some((outcome, decision)),
            _ => None,
        })
        .collect();
    (before, attempts)
}

fn a_later_resume_target_records_the_downgrade_on_the_task() {
    let fixture = fixture("[\"sol\"]");
    let task = fixture.task();
    let run = fixture.pipeline_run(&task, "task_pr_pipeline");
    let (before, attempts) = fail_pipeline(
        &fixture,
        &run,
        &task,
        json!({"decision": "resume", "fault": "implementer", "fault_evidence": "run fixture: the candidate failed its check", "step_id": "deliver", "rationale": "repair is ready"}),
        "review",
        TaskStatus::InProgress,
    );
    let comments = task::get_task_comments(fixture.runtime.stored(), &task).unwrap();
    let downgrades: Vec<_> = comments
        .iter()
        .filter(|comment| {
            comment
                .message
                .contains("downgraded resume from `deliver` to failed step `implement`")
        })
        .collect();
    assert_eq!(
        downgrades.len(),
        1,
        "the real task store retains the downgrade"
    );
    assert_eq!(downgrades[0].by, "system");
    assert!(downgrades[0].message.contains(&run));
    assert_eq!(
        serde_json::from_value::<TaskStatus>(before["status"].clone()).unwrap(),
        TaskStatus::InProgress,
        "the comment does not settle the task"
    );
    assert_eq!(
        attempts,
        [
            ("resume".to_string(), Some("resume".to_string())),
            ("skipped".to_string(), None),
        ]
    );
    assert_eq!(
        fixture.state(&run).final_recovery.unwrap().decision,
        Some(FinalRecoveryDecision::Resume {
            step_id: "implement".to_string(),
            rationale: "repair is ready".to_string(),
        })
    );
}

fn a_requeue_survives_failed_run_terminalization_even_if_the_outcome_write_fails() {
    for job in ["task_pr_pipeline", "task_local_pipeline"] {
        for failure_status in [TaskStatus::InProgress, TaskStatus::Backlog] {
            for lose_outcome in [false, true] {
                let fixture = fixture("[\"sol\"]");
                let task = fixture.task();
                let run = fixture.pipeline_run(&task, job);
                let fault = lose_outcome.then(|| fixture.fail_outcome_writes());
                let (before, attempts) = fail_pipeline(
                    &fixture,
                    &run,
                    &task,
                    json!({"decision": "requeue", "fault": "implementer", "fault_evidence": "run fixture: the candidate failed its check", "reason": "the environment is repaired"}),
                    "review",
                    failure_status,
                );
                drop(fault);
                assert_eq!(before["status"], "backlog");
                assert_eq!(
                    fixture.status(&task),
                    "backlog",
                    "the run failure must preserve its requeue decision [ORB-13994]: {job}, lose_outcome={lose_outcome}"
                );
                let after = orbit_core::adapter::tool_execution::run_tool(
                    fixture.runtime.run(),
                    "orbit.task.show",
                    json!({"id": task}),
                )
                .unwrap();
                for field in ["status", "history", "comments", "updated_at", "job_run_id"] {
                    assert_eq!(after[field], before[field], "cleanup changed {field}");
                }
                assert_eq!(after["job_run_id"], run, "keep the run link for diagnosis");
                let history = task::get_task_history(fixture.runtime.stored(), &task).unwrap();
                let requeues: Vec<_> = history
                    .iter()
                    .filter(|entry| entry.event == "final_recovery_requeued")
                    .collect();
                assert_eq!(requeues.len(), 1);
                let transition = failure_status != TaskStatus::Backlog;
                assert_eq!(
                    requeues[0].from_status,
                    transition.then_some(failure_status)
                );
                assert_eq!(
                    requeues[0].to_status,
                    transition.then_some(TaskStatus::Backlog)
                );
                assert!(
                    history
                        .iter()
                        .all(|entry| entry.event != WORKFLOW_RUN_FAILED_EVENT)
                );
                assert_eq!(fixture.decision_comments(&task), 1);
                assert_eq!(
                    attempts,
                    [("settled".to_string(), Some("requeue".to_string()))]
                );
                assert_eq!(
                    fixture
                        .state(&run)
                        .final_recovery
                        .unwrap()
                        .outcome
                        .is_none(),
                    lose_outcome,
                    "the fault must exercise settlement without a durable run outcome"
                );
            }
        }
    }
}

fn other_recovery_outcomes_survive_failed_run_terminalization() {
    let fixture = fixture("[\"sol\"]");
    let git = |args: &[&str]| {
        let output = crate::git_test_support::run(&fixture.repo, args).unwrap();
        assert!(output.success, "git {args:?}: {}", output.stderr);
        output.stdout.trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&[
        "-c",
        "user.name=fixture",
        "-c",
        "user.email=fixture@orbit.invalid",
        "commit",
        "--allow-empty",
        "-q",
        "-m",
        "landed",
    ]);
    let commit = git(&["rev-parse", "HEAD"]);
    let complete = json!({"decision": "complete_no_diff", "fault": "implementer", "fault_evidence": "run fixture: the candidate failed its check", "evidence_commit": commit, "rationale": "already landed"});
    for job in ["task_pr_pipeline", "task_local_pipeline"] {
        for (decision, completion, status, event, outcome) in [
            (
                json!({"decision": "escalate", "fault": "implementer", "fault_evidence": "run fixture: the candidate failed its check", "diagnosis": "provider denied access", "human_action": "restore access"}),
                "review",
                "blocked",
                "final_recovery_escalated",
                "escalated",
            ),
            (
                json!({"decision": "reject", "fault": "implementer", "fault_evidence": "run fixture: the candidate failed its check", "reason": "invalid requirement", "evidence": "the contract excludes it"}),
                "review",
                "rejected",
                "final_recovery_rejected",
                "settled",
            ),
            (
                json!({"decision": "archive", "fault": "implementer", "fault_evidence": "run fixture: the candidate failed its check", "reason": "superseded"}),
                "review",
                "archived",
                "final_recovery_archived",
                "settled",
            ),
            (
                complete.clone(),
                "review",
                "review",
                "final_recovery_completed",
                "settled",
            ),
            (
                complete.clone(),
                "done",
                "done",
                "final_recovery_completed",
                "settled",
            ),
        ] {
            let kind = decision["decision"].as_str().unwrap().to_string();
            let task = fixture.task();
            let run = fixture.pipeline_run(&task, job);
            let (before, attempts) = fail_pipeline(
                &fixture,
                &run,
                &task,
                decision,
                completion,
                TaskStatus::InProgress,
            );
            assert_eq!(fixture.status(&task), status, "{job}: {kind}, {completion}");
            let after = orbit_core::adapter::tool_execution::run_tool(
                fixture.runtime.run(),
                "orbit.task.show",
                json!({"id": task}),
            )
            .unwrap();
            for field in ["status", "history", "comments", "updated_at"] {
                assert_eq!(
                    after[field], before[field],
                    "{kind}: cleanup changed {field}"
                );
            }
            let history = task::get_task_history(fixture.runtime.stored(), &task).unwrap();
            assert_eq!(
                history.iter().filter(|entry| entry.event == event).count(),
                1
            );
            assert!(
                history
                    .iter()
                    .all(|entry| entry.event != WORKFLOW_RUN_FAILED_EVENT)
            );
            assert_eq!(attempts, [(outcome.to_string(), Some(kind))]);
        }
    }
}

/// A completion decision against an already-done task that still carries an
/// unapplied proposal is a recorded refusal. The engine settles that run and
/// does not open the failure activity.
fn already_done_unapplied_proposal_settles_without_the_failure_handoff() {
    let fixture = fixture("[\"sol\"]");
    let task = orbit_core::app::task::add_task(
        fixture.runtime.run(),
        TaskAddParams {
            title: "Already done with an open proposal".into(),
            plan: "Propose the definition change.".into(),
            granted_tools: vec!["orbit.auto_task:update".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let task_id = task.id;
    orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.auto_task.add",
        json!({
            "name": "proposal-target",
            "description": "before",
            "schedule": {"every_minutes": 60},
            "template": {"title": "Proposal target"},
        }),
    )
    .unwrap();
    let source = fixture.repo.join(".orbit/tmp/proposal.json");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(
        &source,
        json!({
            "tool": "orbit.auto_task",
            "input": {"action": "update", "name": "proposal-target", "description": "revised"},
            "rationale": "The definition's description is stale.",
        })
        .to_string(),
    )
    .unwrap();
    orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.task.artifact.put",
        json!({
            "id": task_id,
            "model": "codex",
            "path": "mutation-proposals/describe.json",
            "source_path": source,
        }),
    )
    .unwrap();
    for status in [TaskStatus::InProgress, TaskStatus::Review] {
        orbit_core::app::task::update_task_with_identity(
            fixture.runtime.run(),
            &task_id,
            TaskUpdateParams {
                status: Some(status),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
    }
    orbit_core::app::task::force_update_task_with_identity(
        (orbit_core::runtime::with_actor(
            fixture.runtime.clone(),
            orbit_core::runtime::context::ActorIdentity::human("human:operator"),
        ))
        .run(),
        &task_id,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("a human force still completes a task that has an unapplied proposal");
    assert_eq!(fixture.status(&task_id), "done");
    let run = fixture.pipeline_run(&task_id, "task_pr_pipeline");
    let handoffs = AtomicUsize::new(0);
    let decision = json!({
        "decision": "complete_no_diff", "fault": "implementer", "fault_evidence": "run fixture: the candidate failed its check",
        "evidence_commit": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "rationale": "already landed"
    });
    let (_before, attempts) = fail_pipeline_with(
        &fixture,
        &run,
        &task_id,
        decision,
        "done",
        TaskStatus::Done,
        PipelineFailure {
            keep_status: true,
            handoffs: Some(&handoffs),
        },
    );
    assert_eq!(
        attempts,
        [("settled".to_string(), Some("complete_no_diff".to_string()))]
    );
    assert_eq!(
        handoffs.load(Ordering::SeqCst),
        0,
        "a settled terminal refusal does not run the failure activity"
    );
    assert_eq!(fixture.status(&task_id), "done");
    let shown = orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.task.show",
        json!({"id": task_id}),
    )
    .unwrap();
    let comments = shown["comments"].as_array().unwrap();
    assert!(
        comments.iter().any(|comment| {
            comment["message"].as_str().is_some_and(|message| {
                message.contains("outcome=refused")
                    && message.contains("already done")
                    && message.contains("final recovery never reopens settled work")
            })
        }),
        "the refusal comment must be recorded: {comments:?}"
    );
    let outcome = fixture.state(&run).final_recovery.unwrap().outcome.unwrap();
    assert!(
        matches!(
            &outcome,
            FinalRecoveryCheckpointOutcome::Settled { detail }
                if detail.starts_with("refused:")
        ),
        "{outcome}"
    );
    let replayed = fixture.apply(
        &run,
        &task_id,
        FinalRecoveryDecision::CompleteNoDiff {
            evidence_commit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            rationale: "already landed".to_string(),
        },
        None,
    );
    assert!(
        matches!(replayed, FinalRecoveryApplied::Settled { .. }),
        "replaying the recorded refusal stays settled: {replayed:?}"
    );
    assert_eq!(fixture.decision_comments(&task_id), 1);
    assert_eq!(handoffs.load(Ordering::SeqCst), 0);
}

fn failure_cleanup_still_blocks_backlog_without_a_current_requeue_from_that_run() {
    for case in [
        "ordinary backlog",
        "another run requeued",
        "later status transition",
    ] {
        let fixture = fixture("[\"sol\"]");
        let task = fixture.task();
        let mut run = fixture.running_run(&task);
        let couple = |run: &str, status| {
            orbit_core::test_support::EngineHost::new(fixture.runtime.run())
                .apply_task_automation_update(
                    &task,
                    TaskAutomationUpdate {
                        job_run_id: Some(run.to_string()),
                        status: Some(status),
                        ..Default::default()
                    },
                )
                .unwrap();
        };
        couple(&run, TaskStatus::InProgress);
        if case != "ordinary backlog" {
            assert_eq!(fixture.admit(&run, &task), FinalRecoveryAdmission::Admitted);
            fixture.apply(
                &run,
                &task,
                FinalRecoveryDecision::Requeue {
                    after: None,
                    reason: "retry after the environment repair".to_string(),
                },
                None,
            );
            if case == "another run requeued" {
                run = fixture.running_run(&task);
            } else {
                couple(&run, TaskStatus::InProgress);
            }
        }
        couple(&run, TaskStatus::Backlog);
        orbit_core::test_support::EngineHost::new(fixture.runtime.run())
            .finalize_job_run(&run, JobRunState::Failed, Utc::now(), Some(1))
            .unwrap();
        assert_eq!(fixture.status(&task), "blocked", "{case}");
        let history = task::get_task_history(fixture.runtime.stored(), &task).unwrap();
        assert_eq!(
            history
                .iter()
                .filter(|entry| entry.event == WORKFLOW_RUN_FAILED_EVENT)
                .count(),
            1,
            "{case}"
        );
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_later_resume_target_records_the_downgrade_on_the_task_scenarios,
    a_later_resume_target_records_the_downgrade_on_the_task,
    a_requeue_survives_failed_run_terminalization_even_if_the_outcome_write_fails,
    other_recovery_outcomes_survive_failed_run_terminalization,
    already_done_unapplied_proposal_settles_without_the_failure_handoff,
    failure_cleanup_still_blocks_backlog_without_a_current_requeue_from_that_run
);
