//! Final-recovery history records, the requests they publish, and replay.

use chrono::Utc;
use orbit_core::adapter::command::{
    ToolEntryPoint, execute_tool_command_dispatch_with_session_context,
};
use orbit_core::adapter::tool_execution::run_tool;
use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest};
use orbit_engine::{
    FinalRecoveryAdmission, FinalRecoveryApplication, Recovery, RunLifecycle, TaskAutomationUpdate,
};
use orbit_types::task::{
    DecisionBinding, DecisionRequest, DecisionRequestState, RecordedFinalRecovery, TaskComment,
    TaskDecision, TaskStatus,
};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::{FinalRecoveryDecision, RecoveryFault, TransientInfrastructure};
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
        &fixture.runtime,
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
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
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
                &orbit_core::test_support::EngineHost::new(&fixture.runtime),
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
        &fixture.runtime,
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
        let host = orbit_core::test_support::EngineHost::new(&fixture.runtime);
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
        let apply = || task::apply_final_recovery(&fixture.runtime, &request, Some(&decision));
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
        assert!(committed_comments.last().unwrap().message.ends_with(
            &match decision["human_action"].as_str() {
                Some(action) => format!(" Next step: {action}"),
                None => format!(" decision: {}", decision_request.id),
            }
        ));
        assert!(matches!(
            typed_decisions(&fixture, &id).as_slice(),
            [(
                decided,
                RecordedFinalRecovery::Escalated { reason: None, .. }
            )] if *decided == run
        ));
        assert_eq!(
            task::get_task_decision_requests(&fixture.runtime, &id).unwrap()[0].state,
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
            task::get_task_decision_requests(&fixture.runtime, &id).unwrap()[0].state,
            DecisionRequestState::Superseded
        );
    }
}

/// The task's `blocked` attention item, whose reason triage supplies.
fn blocked_attention(fixture: &Fixture, task: &str) -> Value {
    let read = execute_tool_command_dispatch_with_session_context(
        &fixture.runtime,
        "orbit.attention",
        json!({"kind": ["blocked"], "task": task}),
        None,
        None,
        ToolEntryPoint::Mcp,
        ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        },
    )
    .unwrap()
    .value;
    read["items"][0].clone()
}

fn show(fixture: &Fixture, task: &str) -> Value {
    run_tool(&fixture.runtime, "orbit.task.show", json!({"id": task})).unwrap()
}

fn an_escalation_says_one_line_and_stores_its_diagnosis_whole() {
    let fixture = fixture("[\"sol\"]");
    let id = fixture.task();
    let run = fixture.running_run(&id);
    let diagnosis = format!(
        "  step `ci` failed:\n{}",
        "    raw log line of the failed check\n".repeat(130)
    ) + "    end of log\n";
    assert!(diagnosis.len() > 4_000);
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &id,
        TaskAutomationUpdate {
            job_run_id: Some(run.clone()),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    task::apply_final_recovery(
        &fixture.runtime,
        &recovery_request(&fixture, &id, &run),
        Some(&json!({
            "decision": "escalate",
            "diagnosis": diagnosis,
            "summary": "The required check failed on\nevery attempt.",
            "human_action": "Fix the check,\nthen requeue.",
        })),
    )
    .unwrap();

    let line = format!(
        "final recovery (run_id={run}) escalated: The required check failed on every attempt."
    );
    let comments = task::get_task_comments(fixture.runtime.stored(), &id).unwrap();
    let comment = &comments.last().unwrap().message;
    assert_eq!(
        comment.lines().collect::<Vec<_>>(),
        [
            format!("final_recovery run_id={run} decision=escalate outcome=escalated").as_str(),
            "The required check failed on every attempt. Next step: Fix the check, then requeue.",
        ]
    );
    let history = task::get_task_history(fixture.runtime.stored(), &id).unwrap();
    let escalated = history
        .iter()
        .find(|entry| entry.event == "final_recovery_escalated")
        .unwrap();
    assert_eq!(escalated.note.as_deref(), Some(line.as_str()));
    let [(_, RecordedFinalRecovery::Escalated { escalation, .. })] =
        &typed_decisions(&fixture, &id)[..]
    else {
        panic!("expected one typed escalation");
    };
    assert_eq!(escalation.as_ref().unwrap().diagnosis, diagnosis);
    let shown = show(&fixture, &id);
    let api_decision = shown["history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["decision"]["kind"] == "final_recovery")
        .expect("task API shows the typed final-recovery decision");
    assert_eq!(
        api_decision["decision"]["outcome"]["escalation"]["diagnosis"], diagnosis,
        "task API preserves diagnosis bytes in typed history"
    );
    let requests = task::get_task_decision_requests(&fixture.runtime, &id).unwrap();
    assert_eq!(
        requests[0].operator_detail.as_deref(),
        Some(diagnosis.trim()),
        "decision request keeps its existing trimmed operator detail"
    );

    let block = show(&fixture, &id)["block"].clone();
    assert_eq!(block["reason"], line.as_str(), "{block}");
    assert_eq!(block["run_id"], run.as_str(), "{block}");
    assert_eq!(block["next_action"], "Fix the check,\nthen requeue.");
}

/// An infrastructure escalation opens no request, so its typed record holds
/// the next step, and triage reads the block from that record.
fn an_infrastructure_escalation_keeps_its_next_step_without_a_request() {
    let fixture = fixture("[\"sol\"]");
    let id = fixture.task();
    let run = fixture.running_run(&id);
    assert_eq!(fixture.admit(&run, &id), FinalRecoveryAdmission::Admitted);
    let diagnosis = "  step `implement` failed on transient infrastructure:\n    raw error\n";
    Recovery::apply_final_recovery(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &run,
        &FinalRecoveryApplication {
            fault: Default::default(),
            task_id: id.clone(),
            failed_step_id: "implement".into(),
            decision: FinalRecoveryDecision::Escalate {
                act: None,
                diagnosis: diagnosis.into(),
                human_action: "wait for the condition to clear".into(),
                summary: None,
            },
            resume_step_index: None,
            preserved_steps: Vec::new(),
            repair_commit: None,
            resume_context: None,
            workspace_path: fixture.repo.clone(),
            completion_done: false,
            infrastructure: Some(TransientInfrastructure::LockBusy),
            completion_observation: false,
        },
    )
    .unwrap();

    let line = format!(
        "final recovery (run_id={run}) escalated: blocked on transient infrastructure ({})",
        TransientInfrastructure::LockBusy.as_str()
    );
    let comments = task::get_task_comments(fixture.runtime.stored(), &id).unwrap();
    assert_eq!(
        comments.last().unwrap().message.lines().collect::<Vec<_>>(),
        [
            format!("final_recovery run_id={run} decision=escalate outcome=escalated").as_str(),
            "blocked on transient infrastructure (lock_busy). Next step: wait for the condition to clear",
        ]
    );
    let block = show(&fixture, &id)["block"].clone();
    assert_eq!(block["reason"], line.as_str(), "{block}");
    assert_eq!(block["next_action"], "wait for the condition to clear");
    let shown = show(&fixture, &id);
    let api_decision = shown["history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["decision"]["kind"] == "final_recovery")
        .expect("task API shows the typed final-recovery decision");
    assert_eq!(
        api_decision["decision"]["outcome"]["escalation"]["diagnosis"], diagnosis,
        "task API preserves diagnosis bytes in typed history"
    );
    let item = blocked_attention(&fixture, &id);
    assert_eq!(item["reason"], line.as_str(), "{item}");
}

/// An escalation recorded before escalations were typed keeps the reason its
/// comment and note say.
fn an_escalation_in_the_old_comment_format_keeps_its_reason() {
    let fixture = fixture("[\"sol\"]");
    let id = fixture.task();
    let host = orbit_core::test_support::EngineHost::new(&fixture.runtime);
    let update = |update| RunLifecycle::apply_task_automation_update(&host, &id, update).unwrap();
    update(TaskAutomationUpdate {
        status: Some(TaskStatus::InProgress),
        ..Default::default()
    });
    let comment = format!(
        "final_recovery run_id={RUN} decision=escalate outcome=escalated\n\
         diagnosis: the old diagnosis\nhuman_action: renew the credential"
    );
    update(TaskAutomationUpdate {
        status: Some(TaskStatus::Blocked),
        status_event: Some("final_recovery_escalated".into()),
        status_note: Some(format!(
            "final recovery (run_id={RUN}) escalated: the old diagnosis"
        )),
        ..Default::default()
    });
    let blocked_at = task::get_task_history(fixture.runtime.stored(), &id)
        .unwrap()
        .iter()
        .rfind(|entry| entry.event == "final_recovery_escalated")
        .unwrap()
        .at;
    update(TaskAutomationUpdate {
        append_comments: vec![TaskComment {
            actor: None,
            at: blocked_at,
            by: "system".to_string(),
            message: comment,
            operation_id: None,
        }],
        ..Default::default()
    });

    let block = show(&fixture, &id)["block"].clone();
    assert_eq!(block["reason"], "the old diagnosis", "{block}");
    assert_eq!(block["run_id"], RUN, "{block}");
    assert_eq!(block["next_action"], "renew the credential", "{block}");
    let item = blocked_attention(&fixture, &id);
    let reason = item["reason"].as_str().unwrap();
    assert!(reason.contains("diagnosis: the old diagnosis"), "{item}");
}

fn an_escalation_with_infra_diagnosis_classifies_as_infra() {
    let fixture = fixture("[\"sol\"]");
    let host = orbit_core::test_support::EngineHost::new(&fixture.runtime);
    let escalate = |status: TaskStatus, summary: &str, diagnosis: &str, fault: &str| {
        let id = fixture.task();
        let run = fixture.running_run(&id);
        RunLifecycle::apply_task_automation_update(
            &host,
            &id,
            TaskAutomationUpdate {
                job_run_id: Some(run.clone()),
                status: Some(status),
                ..Default::default()
            },
        )
        .unwrap();
        let decision = json!({
            "decision": "escalate",
            "summary": summary,
            "diagnosis": diagnosis,
            "human_action": "Check the host and retry.",
            "fault": fault,
            "fault_evidence": "see diagnosis",
        });
        task::apply_final_recovery(
            &fixture.runtime,
            &recovery_request(&fixture, &id, &run),
            Some(&decision),
        )
        .unwrap();
        id
    };
    let plain_summary = "The run failed, and Orbit's own look at it ended without an answer.";

    let disk = escalate(
        TaskStatus::InProgress,
        plain_summary,
        "step `implement` failed: no space left on device while writing artifact",
        "unknown",
    );
    let sandbox = escalate(
        TaskStatus::InProgress,
        plain_summary,
        "step `implement` failed: bwrap: Creating new namespace failed: EPERM",
        "unknown",
    );
    let auth = escalate(
        TaskStatus::InProgress,
        plain_summary,
        "step `implement` failed: oauth session expired during dispatch",
        "unknown",
    );
    let already_blocked_disk = escalate(
        TaskStatus::Blocked,
        plain_summary,
        "step `implement` failed: no space left on device",
        "unknown",
    );
    let typed_infra = escalate(
        TaskStatus::InProgress,
        plain_summary,
        "the runner lost connectivity mid-step",
        "infrastructure",
    );
    let non_infra = escalate(
        TaskStatus::InProgress,
        "The unit test failed on the candidate.",
        "assertion failed: left == right in widget::tests",
        "unknown",
    );
    // Legacy escalation written before typed RecordedEscalation existed.
    let legacy = fixture.task();
    RunLifecycle::apply_task_automation_update(
        &host,
        &legacy,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            status_event: Some("final_recovery_escalated".into()),
            status_note: Some(format!(
                "final recovery (run_id={RUN}) escalated: no space left on device"
            )),
            ..Default::default()
        },
    )
    .unwrap();

    for (label, id) in [
        ("disk", &disk),
        ("sandbox", &sandbox),
        ("auth", &auth),
        ("already_blocked_disk", &already_blocked_disk),
        ("typed_infra", &typed_infra),
        ("legacy_disk", &legacy),
    ] {
        let block = show(&fixture, id)["block"].clone();
        assert_eq!(block["cause"], "infra", "{label}: {block}");
    }
    let non_infra_block = show(&fixture, &non_infra)["block"].clone();
    assert_eq!(non_infra_block["cause"], "escalation", "{non_infra_block}");

    // Verify codebase analytics counts all escalated infra blocks as
    // infrastructure rather than footprint run failures.
    let query = orbit_core::app::codebase::CodebaseQuery::parse(Some("all"), Some(1), Some("file"))
        .unwrap();
    let analytics = orbit_core::app::codebase::scan_analytics(&fixture.runtime, &query).unwrap();
    let blocked = &analytics["blocked"];
    let cause_tasks = |name: &str| {
        blocked["causes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["cause"] == name)
            .and_then(|row| row["tasks"].as_u64())
            .unwrap_or(0)
    };
    assert_eq!(cause_tasks("disk"), 2, "{blocked}");
    assert_eq!(cause_tasks("sandbox"), 1, "{blocked}");
    assert_eq!(cause_tasks("auth"), 1, "{blocked}");
    assert_eq!(cause_tasks("environment"), 1, "{blocked}");
    assert_eq!(cause_tasks("run_failure"), 1, "{blocked}");
    assert_eq!(blocked["infrastructure_tasks"], 5, "{blocked}");
}

fn a_recorded_non_unknown_fault_overrides_infra_text_in_diagnosis() {
    let fixture = fixture("[\"sol\"]");
    let host = orbit_core::test_support::EngineHost::new(&fixture.runtime);
    let escalate = |summary: &str, diagnosis: &str, fault: &str| {
        let id = fixture.task();
        let run = fixture.running_run(&id);
        RunLifecycle::apply_task_automation_update(
            &host,
            &id,
            TaskAutomationUpdate {
                job_run_id: Some(run.clone()),
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
        let decision = json!({
            "decision": "escalate",
            "summary": summary,
            "diagnosis": diagnosis,
            "human_action": "Check the failure and retry.",
            "fault": fault,
            "fault_evidence": "see diagnosis",
        });
        task::apply_final_recovery(
            &fixture.runtime,
            &recovery_request(&fixture, &id, &run),
            Some(&decision),
        )
        .unwrap();
        id
    };
    let plain_summary = "The candidate's parser test failed on valid input.";
    let quoting_diagnosis =
        "The candidate's parser rejects valid input with `invalid token`; its unit test fails.";

    for fault in ["implementer", "review", "orbit", "external"] {
        let id = escalate(plain_summary, quoting_diagnosis, fault);
        let block = show(&fixture, &id)["block"].clone();
        assert_eq!(block["cause"], "escalation", "{fault}: {block}");
    }
    let quoting_summary = escalate(
        "The candidate's parser rejects valid input with `invalid token`.",
        "assertion failed: left == right in parser::tests",
        "implementer",
    );
    let quoting_summary_block = show(&fixture, &quoting_summary)["block"].clone();
    assert_eq!(
        quoting_summary_block["cause"], "escalation",
        "{quoting_summary_block}"
    );
    let infra_disk = escalate(
        "The run failed, and Orbit's own look at it ended without an answer.",
        "step `implement` failed: no space left on device while writing artifact",
        "infrastructure",
    );
    let infra_disk_block = show(&fixture, &infra_disk)["block"].clone();
    assert_eq!(infra_disk_block["cause"], "infra", "{infra_disk_block}");

    let query = orbit_core::app::codebase::CodebaseQuery::parse(Some("all"), Some(1), Some("file"))
        .unwrap();
    let analytics = orbit_core::app::codebase::scan_analytics(&fixture.runtime, &query).unwrap();
    let blocked = &analytics["blocked"];
    let cause_tasks = |name: &str| {
        blocked["causes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["cause"] == name)
            .and_then(|row| row["tasks"].as_u64())
            .unwrap_or(0)
    };
    assert_eq!(cause_tasks("run_failure"), 5, "{blocked}");
    assert_eq!(cause_tasks("auth"), 0, "{blocked}");
    assert_eq!(cause_tasks("disk"), 1, "{blocked}");
    assert_eq!(blocked["infrastructure_tasks"], 1, "{blocked}");
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_replay_reads_the_typed_decision_not_a_decision_comment_scenarios,
    a_replay_reads_the_typed_decision_not_a_decision_comment,
    untrusted_legacy_outcomes_do_not_suppress_a_fresh_decision,
    a_decision_records_its_fault_and_shows_it,
    a_failed_decision_request_read_leaves_the_escalation_retryable,
    an_escalation_says_one_line_and_stores_its_diagnosis_whole,
    an_infrastructure_escalation_keeps_its_next_step_without_a_request,
    an_escalation_in_the_old_comment_format_keeps_its_reason,
    an_escalation_with_infra_diagnosis_classifies_as_infra,
    a_recorded_non_unknown_fault_overrides_infra_text_in_diagnosis
);
