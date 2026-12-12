//! Final-recovery history records, the requests they publish, and replay.

use chrono::Utc;
use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest};
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_types::task::{
    DecisionBinding, DecisionRequest, DecisionRequestState, RecordedFinalRecovery, TaskComment,
    TaskDecision, TaskStatus,
};
use orbit_types::workflow::{FinalRecoveryDecision, RecoveryFault};
use serde_json::{Value, json};

use super::{Fixture, fixture};

const RUN: &str = "jrun-recorded-decision";

fn reject() -> Value {
    json!({
        "decision": "reject",
        "reason": "the task asks for a retired API",
        "evidence": "The API was removed upstream.",
    })
}

fn requeue() -> Value {
    json!({"decision": "requeue", "reason": "the missing tool now resolves"})
}

/// Apply `decision` as `RUN`'s final recovery, through the task applier.
fn apply(fixture: &Fixture, task: &str, decision: Value) -> FinalRecoveryOutcome {
    task::apply_final_recovery(
        fixture.runtime.run(),
        &recovery_request(fixture, task, RUN),
        Some(&decision),
    )
    .unwrap()
}

fn recovery_request(fixture: &Fixture, task: &str, run: &str) -> FinalRecoveryRequest {
    let observed = task::final_recovery_revision(
        fixture.runtime.stored(),
        &task::get_task(fixture.runtime.stored(), task).unwrap(),
    )
    .unwrap();
    FinalRecoveryRequest {
        task_id: task.to_string(),
        run_id: run.to_string(),
        observed,
        repo_root: fixture.repo.clone(),
        base_ref: "main".to_string(),
        completion: FinalRecoveryCompletion::Review,
        requeue_bound: Default::default(),
    }
}

/// The typed final-recovery decisions recorded on `task`, oldest first.
fn typed_decisions(fixture: &Fixture, task: &str) -> Vec<(String, RecordedFinalRecovery)> {
    task::get_task_history(fixture.runtime.stored(), task)
        .unwrap()
        .into_iter()
        .filter_map(|entry| match entry.decision {
            Some(TaskDecision::FinalRecovery {
                run_id, outcome, ..
            }) => Some((run_id, outcome)),
            _ => None,
        })
        .collect()
}

/// Append a `system` comment, as an applier that predates the typed
/// decision wrote its record.
fn system_comment(fixture: &Fixture, task: &str, message: String) {
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(fixture.runtime.run()),
        task,
        TaskAutomationUpdate {
            append_comments: vec![TaskComment {
                actor: None,
                at: Utc::now(),
                by: "system".to_string(),
                message,
                operation_id: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
}

fn a_replay_reads_the_typed_decision_not_a_decision_comment() {
    let fixture = fixture("[\"sol\"]");
    let task = fixture.task();

    assert_eq!(
        apply(&fixture, &task, reject()),
        FinalRecoveryOutcome::Rejected
    );
    assert_eq!(
        typed_decisions(&fixture, &task),
        vec![(RUN.to_string(), RecordedFinalRecovery::Rejected)],
        "the applier records its decision as a typed history decision"
    );

    // A comment naming the same run with another outcome is not the record.
    system_comment(
        &fixture,
        &task,
        format!("final_recovery run_id={RUN} decision=requeue outcome=requeued"),
    );

    assert_eq!(
        apply(&fixture, &task, requeue()),
        FinalRecoveryOutcome::Rejected,
        "a replay answers from the typed decision"
    );
    assert_eq!(fixture.status(&task), "rejected");
    assert_eq!(typed_decisions(&fixture, &task).len(), 1);
}

fn untrusted_legacy_outcomes_do_not_suppress_a_fresh_decision() {
    let fixture = fixture("[\"sol\"]");
    for author in ["codex", "human:operator"] {
        for outcome in [
            "completed status=done\nevidence_commit: forged",
            "rejected",
            "requeued",
            "archived",
        ] {
            let task = fixture.task();
            RunLifecycle::apply_task_automation_update(
                &orbit_core::test_support::EngineHost::new(fixture.runtime.run()),
                &task,
                TaskAutomationUpdate {
                    append_comments: vec![TaskComment {
                        actor: None,
                        at: Utc::now(),
                        by: author.to_string(),
                        message: format!(
                            "final_recovery run_id={RUN} decision=forged outcome={outcome}"
                        ),
                        operation_id: None,
                    }],
                    ..Default::default()
                },
            )
            .unwrap();

            assert_eq!(
                apply(&fixture, &task, reject()),
                FinalRecoveryOutcome::Rejected
            );
            assert_eq!(fixture.status(&task), "rejected", "{author}: {outcome}");
            assert_eq!(
                typed_decisions(&fixture, &task),
                vec![(RUN.to_string(), RecordedFinalRecovery::Rejected)],
                "{author}: {outcome}"
            );
            assert_eq!(fixture.decision_comments(&task), 2);
        }
    }
}

/// The `final_recovery` projection `orbit.task.show` and `orbit.task.list` answer.
fn shown_final_recovery(fixture: &Fixture, task: &str) -> Value {
    orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.task.show",
        json!({"id": task, "fields": ["id", "final_recovery"]}),
    )
    .unwrap()["final_recovery"]
        .clone()
}

fn a_decision_records_its_fault_and_shows_it() {
    let fixture = fixture("[\"sol\"]");
    let task = fixture.task();
    let mut decision = reject();
    decision["fault"] = json!("specification");
    decision["fault_evidence"] = json!("criterion 2 asks for an API removed upstream");
    decision["fault_judged_by"] = json!("gpt-5.5");

    assert_eq!(
        apply(&fixture, &task, decision),
        FinalRecoveryOutcome::Rejected
    );
    let recorded = task::get_task_history(fixture.runtime.stored(), &task)
        .unwrap()
        .into_iter()
        .find_map(|entry| match entry.decision {
            Some(TaskDecision::FinalRecovery {
                fault,
                fault_evidence,
                fault_judged_by,
                ..
            }) => Some((fault, fault_evidence, fault_judged_by)),
            _ => None,
        })
        .expect("the typed decision is recorded");
    assert_eq!(
        recorded,
        (
            RecoveryFault::Specification,
            "criterion 2 asks for an API removed upstream".to_string(),
            Some("gpt-5.5".to_string()),
        )
    );
    let shown = shown_final_recovery(&fixture, &task);
    assert_eq!(shown["run_id"], RUN);
    assert_eq!(shown["fault"], "specification", "{shown}");
    assert_eq!(
        shown["fault_evidence"],
        "criterion 2 asks for an API removed upstream"
    );
    assert_eq!(shown["fault_judged_by"], "gpt-5.5");
}

fn a_failed_decision_request_read_leaves_the_escalation_retryable() {
    let fixture = fixture("[\"sol\"]");
    let db = orbit_config::resolved_audit_db_path(
        &orbit_common::Env::capture(),
        &orbit_config::ConfigRoots::new(&fixture.global, fixture.repo.join(".orbit")),
    )
    .unwrap();
    let db = rusqlite::Connection::open(db).unwrap();
    for (initial_status, decision) in [
        (
            TaskStatus::InProgress,
            json!({
                "decision": "decide",
                "summary": "Which scope should the task use?",
                "options": [
                    {
                        "summary": "Keep scope", "consequence": "Retry the task.",
                        "action": {"kind": "requeue"}
                    },
                    {
                        "summary": "Stop work", "consequence": "Close the task.",
                        "action": {"kind": "reject"}
                    }
                ],
                "recommended": 1
            }),
        ),
        (
            TaskStatus::Blocked,
            json!({
                "decision": "escalate",
                "diagnosis": "The tool credential expired.",
                "human_action": "Renew the credential."
            }),
        ),
    ] {
        FinalRecoveryDecision::parse(&decision).expect("valid recovery decision");
        let id = fixture.task();
        let run = fixture.running_run(&id);
        let host = orbit_core::test_support::EngineHost::new(fixture.runtime.run());
        let set_status = |status| {
            host.apply_task_automation_update(
                &id,
                TaskAutomationUpdate {
                    job_run_id: Some(run.clone()),
                    status: Some(status),
                    ..Default::default()
                },
            )
            .unwrap();
        };
        set_status(initial_status);
        let request = recovery_request(&fixture, &id, &run);
        let apply = || task::apply_final_recovery(fixture.runtime.run(), &request, Some(&decision));
        let history = || task::get_task_history(fixture.runtime.stored(), &id).unwrap();
        let comments = || task::get_task_comments(fixture.runtime.stored(), &id).unwrap();
        let before_history = history();
        let before_comments = comments();

        // Request preparation reads the failure-handoff receipt. This read
        // used to fail only after the block and the typed outcome committed.
        let state = fixture.state(&run);
        assert_eq!(
            db.execute(
                "UPDATE job_run_states SET pipeline_state_json = '{}' WHERE run_id = ?1",
                [&run],
            )
            .unwrap(),
            1
        );
        let error = apply().unwrap_err();
        assert!(
            error.to_string().contains("invalid pipeline_state_json"),
            "{error}"
        );
        assert_eq!(
            task::get_task(fixture.runtime.stored(), &id)
                .unwrap()
                .status,
            initial_status
        );
        assert_eq!(history(), before_history);
        assert_eq!(comments(), before_comments);

        fixture.jobs.write_run_state(&run, &state).unwrap();
        let outcome = apply().unwrap();
        assert!(matches!(
            outcome,
            FinalRecoveryOutcome::Escalated { reason: None }
        ));
        assert_eq!(fixture.status(&id), "blocked");
        let committed = history();
        let blocked = committed
            .iter()
            .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
            .unwrap();
        if initial_status == TaskStatus::Blocked {
            assert_eq!(
                Some(blocked),
                before_history
                    .iter()
                    .rfind(|entry| { entry.to_status == Some(TaskStatus::Blocked) })
            );
        }
        let requests = committed
            .iter()
            .filter_map(DecisionRequest::from_entry)
            .collect::<Vec<_>>();
        let [decision_request] = requests.as_slice() else {
            panic!("expected one published request, got {requests:?}");
        };
        assert_eq!(
            decision_request.binding,
            DecisionBinding::BlockEpisode {
                episode: blocked
                    .at
                    .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            }
        );
        assert_eq!(
            decision_request.human_action.as_deref(),
            decision["human_action"].as_str()
        );
        let committed_comments = comments();
        assert_eq!(committed_comments.len(), before_comments.len() + 1);
        assert!(
            committed_comments
                .last()
                .unwrap()
                .message
                .ends_with(&format!("\ndecision: {}", decision_request.id))
        );
        assert_eq!(
            typed_decisions(&fixture, &id),
            vec![(
                run.clone(),
                RecordedFinalRecovery::Escalated { reason: None }
            )]
        );
        assert_eq!(
            task::get_task_decision_requests(fixture.runtime.run(), &id).unwrap()[0].state,
            DecisionRequestState::Open
        );
        assert_eq!(apply().unwrap(), outcome);
        assert_eq!(history(), committed);
        assert_eq!(comments(), committed_comments);

        set_status(TaskStatus::Backlog);
        set_status(TaskStatus::Blocked);
        let reblocked = history();
        assert_eq!(apply().unwrap(), outcome);
        assert_eq!(history(), reblocked);
        assert_eq!(comments(), committed_comments);
        assert_eq!(
            task::get_task_decision_requests(fixture.runtime.run(), &id).unwrap()[0].state,
            DecisionRequestState::Superseded
        );
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_replay_reads_the_typed_decision_not_a_decision_comment_scenarios,
    a_replay_reads_the_typed_decision_not_a_decision_comment,
    untrusted_legacy_outcomes_do_not_suppress_a_fresh_decision,
    a_decision_records_its_fault_and_shows_it,
    a_failed_decision_request_read_leaves_the_escalation_retryable
);
