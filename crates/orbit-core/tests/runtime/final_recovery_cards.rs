//! Final recovery's decision card through its public boundaries: a `decide`
//! decision opens one decision request with a summary, two or three options
//! and a recommendation, a malformed option set is refused when the decision
//! is parsed, and a human's answer applies the chosen option's rewrite and
//! action, records the choice, and closes the request in one operation.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_core::adapter::command::{
    ToolEntryPoint, execute_tool_command_dispatch_with_session_context,
};
use orbit_core::app::task;
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{
    DecisionGate, DecisionRecommendationSource, DecisionRequestState, DecisionUndoState,
    TaskDecision, TaskHistoryEntry, TaskRelationType, TaskStatus,
};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::{CANDIDATE_HELD_EVENT, FinalRecoveryDecision, HeldCandidate};
use serde_json::{Value, json};

use super::recovery_fixture::{Fixture, fixture};

/// A forge whose pull-request listing, the first step of closing a rejected
/// task's pull requests, records what the task and its decision request read
/// at that moment, then fails as an interrupted closure would. Its read
/// handle is a runtime without this forge installed, so the forge never
/// retains the runtime that holds it.
struct ObservingForge {
    runtime: orbit_core::runtime::Run,
    task: String,
    request: String,
    seen: std::sync::Mutex<Vec<(TaskStatus, DecisionRequestState)>>,
}

impl orbit_core::runtime::task_pr_forge::TaskPrForge for ObservingForge {
    fn authenticated_login(&self, _: &std::path::Path) -> Result<String, OrbitError> {
        Ok("orbit-bot".into())
    }

    fn close_pull_request(&self, _: &std::path::Path, _: u64, _: &str) -> Result<(), OrbitError> {
        Ok(())
    }

    fn open_pull_requests(
        &self,
        _: &std::path::Path,
    ) -> Result<Vec<orbit_core::runtime::task_pr_forge::ForgePullRequest>, OrbitError> {
        let status = task::get_task(self.runtime.stored(), &self.task)
            .unwrap()
            .status;
        let state = task::get_decision_request(&self.runtime, &self.request)
            .unwrap()
            .unwrap()
            .state;
        self.seen.lock().unwrap().push((status, state));
        Err(OrbitError::Execution("forge interrupted".into()))
    }
}

struct ReconsideringForge {
    runtime: orbit_core::runtime::Run,
    task: String,
    request: String,
    reconsider: bool,
    closed: std::sync::Mutex<Vec<u64>>,
}

impl orbit_core::runtime::task_pr_forge::TaskPrForge for ReconsideringForge {
    fn authenticated_login(&self, _: &std::path::Path) -> Result<String, OrbitError> {
        Ok("orbit-bot".into())
    }

    fn close_pull_request(
        &self,
        _: &std::path::Path,
        number: u64,
        _: &str,
    ) -> Result<(), OrbitError> {
        self.closed.lock().unwrap().push(number);
        Ok(())
    }

    fn open_pull_requests(
        &self,
        _: &std::path::Path,
    ) -> Result<Vec<orbit_core::runtime::task_pr_forge::ForgePullRequest>, OrbitError> {
        assert_eq!(
            task::get_task(self.runtime.stored(), &self.task)
                .unwrap()
                .status,
            TaskStatus::Rejected
        );
        assert_eq!(
            task::get_decision_request(&self.runtime, &self.request)
                .unwrap()
                .unwrap()
                .state,
            DecisionRequestState::Answered
        );
        if self.reconsider {
            orbit_core::adapter::tool_execution::run_tool(
                &self.runtime,
                "orbit.task.update",
                json!({"id": self.task, "status": "backlog", "model": "codex"}),
            )
            .unwrap();
            orbit_core::test_support::EngineHost::new(&self.runtime)
                .apply_task_automation_update(
                    &self.task,
                    orbit_engine::TaskAutomationUpdate {
                        external_refs: vec![
                            orbit_types::task::ExternalRef::github_pr("43").unwrap(),
                        ],
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let number = if self.reconsider { 43 } else { 42 };
        Ok(vec![orbit_core::runtime::task_pr_forge::ForgePullRequest {
            number,
            head_branch: format!("orbit/{}-aaaa1111", self.task),
            body: format!("Task: {}", self.task),
            author: "orbit-bot".into(),
        }])
    }
}

fn deferred_rejection_respects_reconsideration() {
    for reconsider in [false, true] {
        let fx = fixture();
        let mut decision = data_semantics_decision();
        decision["options"][0]
            .as_object_mut()
            .unwrap()
            .remove("rewrite");
        decision["options"][0]["action"] = json!({"kind": "reject"});
        let (task, request) = blocked_on_decision(&fx, decision);
        fx.record_pull_request(&task, 42);
        let forge = std::sync::Arc::new(ReconsideringForge {
            runtime: fx.runtime.clone(),
            task: task.clone(),
            request: request.clone(),
            reconsider,
            closed: std::sync::Mutex::new(Vec::new()),
        });
        task::answer_decision_request_as_human(
            &orbit_core::runtime::with_task_pr_forge(fx.human(), forge.clone()),
            &request,
            "1",
            None,
            "human:operator".into(),
            None,
        )
        .unwrap();
        assert_eq!(
            *forge.closed.lock().unwrap(),
            if reconsider { vec![] } else { vec![42] }
        );
        let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
        assert_eq!(
            history
                .iter()
                .filter(|entry| entry.event == orbit_types::task::DECISION_ANSWERED_EVENT)
                .count(),
            1
        );
    }
}

/// The ORB-20598 shape: the real question is a data-semantics choice, so each
/// option rewrites an acceptance criterion and one also names an action.
fn data_semantics_decision() -> Value {
    json!({
        "decision": "decide",
        "summary": "Criterion 2 counts every task, but the dashboard total only counts active ones; the two cannot both hold.",
        "options": [
            {
                "summary": "Count only active tasks",
                "consequence": "The criterion matches the dashboard and the task returns to backlog.",
                "rewrite": {"acceptance_criteria": ["Recovered.", "The total counts active tasks only."]},
                "action": {"kind": "requeue"}
            },
            {
                "summary": "Count every task",
                "consequence": "The dashboard total changes, so the task is re-piloted first.",
                "rewrite": {"acceptance_criteria": ["Recovered.", "The total counts every task."]},
                "action": {"kind": "re_pilot"}
            },
            {
                "summary": "Reword the criterion only",
                "consequence": "The criterion is clarified and the task returns to backlog.",
                "rewrite": {"description": "Clarified: the total counts active tasks."}
            }
        ],
        "recommended": 1
    })
}

fn blocked_on_decision(fx: &Fixture, decision: Value) -> (String, String) {
    let task = fx.task(&[]);
    fx.update(json!({"id": task, "status": "in_progress"}));
    fx.final_recovery(&task, decision);
    assert_eq!(fx.status(&task), "blocked");
    let request = task::list_decision_requests(&fx.runtime, None, Some(&task), false)
        .unwrap()
        .pop()
        .expect("final recovery opened a decision request");
    (task, request.id)
}

fn answer(fx: &Fixture, request: &str, option: &str, note: &str) {
    task::answer_decision_request_as_human(
        &fx.human(),
        request,
        option,
        Some(note.to_string()),
        "human:operator".to_string(),
        Some("cli".to_string()),
    )
    .unwrap();
}

fn a_decide_decision_opens_one_request_with_summary_options_and_recommendation() {
    let fx = fixture();
    let (task, request_id) = blocked_on_decision(&fx, data_semantics_decision());
    let request = task::get_decision_request(&fx.runtime, &request_id)
        .unwrap()
        .unwrap();
    assert_eq!(request.gate, DecisionGate::BlockTriage);
    assert_eq!(
        request.risk_tier,
        orbit_types::task::DecisionRiskTier::Reversible
    );
    assert_eq!(
        request.category.as_deref(),
        Some(format!("{}/block_triage", fx.runtime.base().workspace_id().unwrap()).as_str())
    );
    assert!(
        request
            .answers
            .iter()
            .all(|answer| answer.risk_tier == orbit_types::task::DecisionRiskTier::Reversible)
    );
    assert_eq!(request.state, DecisionRequestState::Open);
    assert!(
        request
            .summary
            .as_deref()
            .unwrap()
            .starts_with("Criterion 2 counts every task"),
        "{request:?}"
    );
    assert_eq!(request.recommended.as_deref(), Some("1"));
    assert_eq!(
        request
            .answers
            .iter()
            .map(|answer| answer.label.as_str())
            .collect::<Vec<_>>(),
        [
            "Count only active tasks",
            "Count every task",
            "Reword the criterion only"
        ]
    );
    // The task read carries the whole card, so a surface needs no second read.
    let shown = fx.show(&task);
    let open = &shown["open_decisions"][0];
    assert_eq!(open["id"], request_id.as_str());
    assert_eq!(open["options"].as_array().unwrap().len(), 3, "{open}");
    assert_eq!(open["options"][0]["recommended"], true);
    assert_eq!(open["options"][1]["recommended"], false);
    // The options are the recovery agent's, so its pick is an opinion.
    assert_eq!(open["recommendation"]["answer"], "1", "{open}");
    assert_eq!(open["recommendation"]["source"], "agent_opinion", "{open}");
    assert!(open["recommendation"].get("checked_at").is_none(), "{open}");
    for option in open["options"].as_array().unwrap() {
        assert_eq!(option["undo"]["state"], "yes", "{option}");
    }
    // The request carries the options, so the comment only points at it.
    let comment = task::get_task_comments(fx.runtime.stored(), &task)
        .unwrap()
        .into_iter()
        .find(|comment| comment.message.starts_with("final_recovery run_id="))
        .expect("final recovery commented");
    let lines = comment.message.lines().collect::<Vec<_>>();
    assert!(lines[0].ends_with("outcome=escalated"), "{lines:?}");
    assert!(lines[1].starts_with("diagnosis: "), "{lines:?}");
    assert_eq!(lines[2], format!("decision: {request_id}"), "{lines:?}");
    assert_eq!(lines.len(), 3, "{lines:?}");
}

/// A stopped run can hold a finished change with no pull request, kept by its
/// `candidate_held` record alone.
fn an_answer_that_gives_up_a_held_candidate_is_not_called_undoable() {
    let fx = fixture();
    let mut decision = data_semantics_decision();
    decision["options"][0] = json!({
        "summary": "Reject it",
        "consequence": "The task is rejected.",
        "action": {"kind": "reject"}
    });
    let (task, request) = blocked_on_decision(&fx, decision);
    let marks = || {
        task::get_decision_request(&fx.runtime, &request)
            .unwrap()
            .unwrap()
            .marks
            .undo
    };
    let states = || {
        marks()
            .into_values()
            .map(|undo| undo.state)
            .collect::<Vec<_>>()
    };
    let write = |update| {
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(&task, update)
            .unwrap();
    };
    write(TaskAutomationUpdate {
        job_run_id: Some("jrun-stopped".into()),
        ..Default::default()
    });
    assert_eq!(states(), [DecisionUndoState::Yes; 3], "{:?}", marks());

    let blocked = task::get_task(fx.runtime.stored(), &task).unwrap();
    assert_eq!(blocked.github_pr_number(), None);
    let held = HeldCandidate {
        run_id: blocked
            .job_run_id
            .clone()
            .expect("the stopped run is linked"),
        machine_id: blocked
            .job_run_machine
            .as_ref()
            .map(|at| at.machine_id.clone()),
        branch: "orbit/candidate".into(),
        head_sha: "a".repeat(40),
        failed_step_id: "review".into(),
        durable_ref: None,
        carry_failure: None,
        task_spec_digest: blocked.spec_digest(),
    };
    let mut entry = TaskHistoryEntry::new(chrono::Utc::now(), "system", CANDIDATE_HELD_EVENT)
        .with_note(Some(held.text()));
    entry.decision = Some(TaskDecision::CandidateHeld(held));
    write(TaskAutomationUpdate {
        append_history: vec![entry],
        ..Default::default()
    });
    let undo = marks();
    assert_eq!(undo["1"].state, DecisionUndoState::No, "{undo:?}");
    // The rewrites outgrow the candidate without discarding it themselves.
    assert_eq!(undo["2"].state, DecisionUndoState::NotStated, "{undo:?}");
    assert_eq!(undo["3"].state, DecisionUndoState::NotStated, "{undo:?}");
}

fn a_terminal_recovery_option_makes_the_request_irreversible() {
    let fx = fixture();
    let mut decision = data_semantics_decision();
    decision["options"][0]
        .as_object_mut()
        .unwrap()
        .remove("rewrite");
    decision["options"][0]["action"] = json!({"kind": "reject"});
    let (_, request_id) = blocked_on_decision(&fx, decision);
    let request = task::get_decision_request(&fx.runtime, &request_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        request.answers[0].risk_tier,
        orbit_types::task::DecisionRiskTier::Irreversible
    );
    assert_eq!(
        request.answers[1].risk_tier,
        orbit_types::task::DecisionRiskTier::Reversible
    );
    assert_eq!(
        request.risk_tier,
        orbit_types::task::DecisionRiskTier::Irreversible
    );
}

#[test]
fn a_malformed_option_set_is_refused_when_the_decision_is_parsed() {
    let ok = data_semantics_decision();
    assert!(FinalRecoveryDecision::parse(&ok).is_ok());

    let mut neither = ok.clone();
    neither["options"][2] = json!({"summary": "Do nothing", "consequence": "Nothing changes."});
    let error = FinalRecoveryDecision::parse(&neither)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("rewrite") && error.contains("action"),
        "{error}"
    );

    let mut unknown = ok.clone();
    unknown["options"][0]["action"] = json!({"kind": "delete_everything"});
    assert!(FinalRecoveryDecision::parse(&unknown).is_err());

    let mut one = ok.clone();
    one["options"].as_array_mut().unwrap().truncate(1);
    assert!(
        FinalRecoveryDecision::parse(&one).is_err(),
        "one option is no choice"
    );

    let mut out_of_range = ok;
    out_of_range["recommended"] = json!(4);
    assert!(FinalRecoveryDecision::parse(&out_of_range).is_err());
}

fn a_requeue_option_rewrites_comments_the_choice_and_closes_the_request() {
    let fx = fixture();
    let (task, request_id) = blocked_on_decision(&fx, data_semantics_decision());
    answer(&fx, &request_id, "1", "Dashboard is the source of truth.");

    let after = task::get_task(fx.runtime.stored(), &task).unwrap();
    assert_eq!(after.status, TaskStatus::Backlog);
    assert_eq!(
        after.acceptance_criteria,
        ["Recovered.", "The total counts active tasks only."]
    );
    let comments = task::get_task_comments(fx.runtime.stored(), &task).unwrap();
    let comment = comments
        .iter()
        .find(|comment| comment.message.starts_with("Decision answer:"))
        .expect("the answer is recorded as a comment");
    assert_eq!(comment.by, "human:operator");
    assert!(
        comment.message.contains("Count only active tasks")
            && comment
                .message
                .contains("Dashboard is the source of truth."),
        "the comment names the option and the note: {}",
        comment.message
    );
    assert_eq!(
        task::get_decision_request(&fx.runtime, &request_id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Answered
    );
    assert!(
        task::list_decision_requests(&fx.runtime, None, Some(&task), false)
            .unwrap()
            .is_empty()
    );
}

/// Orbit's own answers read as checked only when Orbit could check them, and
/// a request of the old format never does.
fn only_orbits_own_checked_answer_reads_as_checked() {
    let fx = fixture();
    let task = fx.task(&[]);
    fx.escalate(&task);
    let read = || {
        task::get_task_decision_requests(&fx.runtime, &task)
            .unwrap()
            .into_iter()
            .find(|request| request.state == DecisionRequestState::Open)
            .unwrap()
    };
    let raise = |request: &orbit_types::task::DecisionRequest| {
        RunLifecycle::apply_task_automation_update(
            &orbit_core::test_support::EngineHost::new(&fx.runtime),
            &task,
            orbit_engine::TaskAutomationUpdate {
                append_history: vec![request.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    };
    // The answer follows an action only a person can take.
    let escalated = read();
    assert_eq!(escalated.recommended.as_deref(), Some("done"));
    let source = |request: &orbit_types::task::DecisionRequest| {
        request.marks.recommendation.as_ref().unwrap().source
    };
    assert_eq!(source(&escalated), DecisionRecommendationSource::NotChecked);

    let mut plain = escalated.clone();
    plain.id = "dr-plain".into();
    plain.human_action = None;
    raise(&plain);
    let checked = read();
    assert_eq!(checked.id, "dr-plain");
    assert_eq!(source(&checked), DecisionRecommendationSource::OrbitChecked);

    let mut old = plain.clone();
    old.id = "dr-old".into();
    old.category = None;
    raise(&old);
    assert_eq!(source(&read()), DecisionRecommendationSource::NotChecked);

    // The same answer under an agent's raise is that agent's opinion.
    let mut foreign = plain;
    foreign.id = "dr-foreign".into();
    foreign.raised_by = "agent_request".into();
    raise(&foreign);
    assert_eq!(source(&read()), DecisionRecommendationSource::AgentOpinion);
}

fn a_rewrite_only_option_edits_the_task_and_unblocks_it() {
    let fx = fixture();
    let (task, request_id) = blocked_on_decision(&fx, data_semantics_decision());
    answer(&fx, &request_id, "3", "Wording fix is enough.");
    let after = task::get_task(fx.runtime.stored(), &task).unwrap();
    assert_eq!(after.status, TaskStatus::Backlog);
    assert_eq!(
        after.description,
        "Clarified: the total counts active tasks."
    );
    assert_eq!(
        after.acceptance_criteria,
        ["Recovered."],
        "a field the option does not rewrite is left alone"
    );
}

fn a_split_option_files_a_linked_follow_up_and_narrows_the_task() {
    let fx = fixture();
    let (task, request_id) = blocked_on_decision(
        &fx,
        json!({
            "decision": "decide",
            "summary": "The task bundles the API change with a migration that cannot ship together.",
            "options": [
                {
                    "summary": "Split the migration out",
                    "consequence": "A follow-up task owns the migration; this task keeps the API change.",
                    "rewrite": {"acceptance_criteria": ["The API change stays in this task."]},
                    "action": {
                        "kind": "split",
                        "title": "Migrate the stored totals",
                        "description": "Move the stored totals to the new shape.",
                        "acceptance_criteria": ["Stored totals use the new shape."]
                    }
                },
                {
                    "summary": "Archive the task",
                    "consequence": "The work is dropped.",
                    "action": {"kind": "archive"}
                }
            ],
            "recommended": 1
        }),
    );
    answer(&fx, &request_id, "1", "Ship them separately.");

    let after = task::get_task(fx.runtime.stored(), &task).unwrap();
    assert_eq!(after.status, TaskStatus::Backlog);
    assert_eq!(
        after.acceptance_criteria,
        ["The API change stays in this task."],
        "the split option's rewrite narrows the original task"
    );
    let tasks = task::list_tasks(fx.runtime.stored()).unwrap();
    let follow_up = tasks
        .iter()
        .find(|candidate| candidate.title == "Migrate the stored totals")
        .expect("the follow-up task was filed");
    assert_eq!(
        follow_up.acceptance_criteria,
        ["Stored totals use the new shape."]
    );
    assert!(
        follow_up.relations.iter().any(|relation| {
            relation.relation_type == TaskRelationType::SpawnedFrom
                && relation.target.as_str() == task
        }),
        "the follow-up is linked spawned_from: {:?}",
        follow_up.relations
    );
}

fn an_agent_attributed_answer_is_refused_and_changes_nothing() {
    let fx = fixture();
    let (task, request_id) = blocked_on_decision(&fx, data_semantics_decision());
    for label in ["claude", "system", "task-pilot"] {
        let error = task::answer_decision_request_as_human(
            &fx.human(),
            &request_id,
            "1",
            None,
            label.to_string(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("automation"), "{label}: {error}");
    }
    assert_eq!(fx.status(&task), "blocked");
    assert_eq!(
        task::get_decision_request(&fx.runtime, &request_id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );
}

/// A human escalation's block request offers only the requeue it asks for. It
/// has no failure-handoff receipt, so handoff landing derives no `land` answer
/// and leaves the request's risk tier reversible, with no pre-landing review.
fn an_escalation_without_a_handoff_receipt_offers_no_land_answer() {
    let fx = fixture();
    let task = fx.task(&[]);
    fx.escalate(&task);
    let listed = task::list_decision_requests(&fx.runtime, None, Some(&task), false)
        .unwrap()
        .pop()
        .expect("escalation opened a decision request");
    let fetched = task::get_decision_request(&fx.runtime, &listed.id)
        .unwrap()
        .unwrap();
    for request in [listed, fetched] {
        assert!(
            request.answers.iter().all(|answer| answer.id != "land"),
            "no receipt binds a candidate to land: {:?}",
            request.answers
        );
        assert_eq!(
            request.risk_tier,
            orbit_types::task::DecisionRiskTier::Reversible,
            "{request:?}"
        );
        assert_eq!(request.state, DecisionRequestState::Open);
    }
}

/// A reject option on a block-triage request is bound to the blocked task, so
/// answering it must reject that blocked task once: a terminal status, an
/// auditable history entry, the request answered, and no second answer.
fn a_reject_option_settles_the_blocked_task_once() {
    let fx = fixture();
    let mut decision = data_semantics_decision();
    decision["options"][0]
        .as_object_mut()
        .unwrap()
        .remove("rewrite");
    decision["options"][0]["action"] = json!({"kind": "reject"});
    let (task, request_id) = blocked_on_decision(&fx, decision);

    answer(&fx, &request_id, "1", "Superseded by another task.");

    let after = task::get_task(fx.runtime.stored(), &task).unwrap();
    assert_eq!(after.status, TaskStatus::Rejected);
    let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    let rejections = history
        .iter()
        .filter(|entry| entry.event == "blocked_rejected")
        .count();
    assert_eq!(rejections, 1, "{history:?}");
    assert_eq!(
        history
            .iter()
            .filter(|entry| entry.event == orbit_types::task::DECISION_ANSWERED_EVENT)
            .count(),
        1,
        "{history:?}"
    );
    assert_eq!(
        task::get_decision_request(&fx.runtime, &request_id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Answered
    );
    let again = task::answer_decision_request_as_human(
        &fx.human(),
        &request_id,
        "1",
        None,
        "human:operator".to_string(),
        None,
    )
    .unwrap_err();
    assert!(
        matches!(
            again,
            OrbitError::DecisionRefused {
                code: DecisionRefusalCode::RequestSuperseded,
                ..
            }
        ),
        "a second answer is refused as superseded: {again}"
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &task).unwrap().status,
        TaskStatus::Rejected
    );
}

/// The blocked reject commits its status and the answered request in one
/// store update, before the forge lookup that closes the task's pull
/// requests. An interruption in that lookup must leave the rejected task with
/// its request already answered, never a rejection that supersedes the request.
fn a_reject_option_records_its_resolution_before_pull_request_closure() {
    let fx = fixture();
    let mut decision = data_semantics_decision();
    decision["options"][0]
        .as_object_mut()
        .unwrap()
        .remove("rewrite");
    decision["options"][0]["action"] = json!({"kind": "reject"});
    let (task, request_id) = blocked_on_decision(&fx, decision);
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            orbit_engine::TaskAutomationUpdate {
                external_refs: vec![orbit_types::task::ExternalRef::github_pr("42").unwrap()],
                ..Default::default()
            },
        )
        .expect("record the delivery PR");
    let forge = std::sync::Arc::new(ObservingForge {
        runtime: fx.runtime.clone(),
        task: task.clone(),
        request: request_id.clone(),
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let human = orbit_core::runtime::with_task_pr_forge(fx.human(), forge.clone());

    task::answer_decision_request_as_human(
        &human,
        &request_id,
        "1",
        Some("Superseded by another task.".to_string()),
        "human:operator".to_string(),
        None,
    )
    .expect("a failed pull-request closure does not fail the answer");

    assert_eq!(
        *forge.seen.lock().unwrap(),
        vec![(TaskStatus::Rejected, DecisionRequestState::Answered)],
        "the closure ran once, after the rejection and its resolution were both durable"
    );
    let history = task::get_task_history(human.stored(), &task).unwrap();
    for event in [
        "blocked_rejected",
        orbit_types::task::DECISION_ANSWERED_EVENT,
    ] {
        assert_eq!(
            history.iter().filter(|entry| entry.event == event).count(),
            1,
            "{event}: {history:?}"
        );
    }
    // Only the equipped runtime holds the forge, so dropping it releases the
    // forge and, with it, the read handle's runtime and store.
    drop(human);
    assert_eq!(
        std::sync::Arc::strong_count(&forge),
        1,
        "no reference cycle keeps the forge alive past the case"
    );
}

/// The dashboard turns the page of a stopped task's pull request into a link. A
/// task record takes any URL, so one that a browser would run is not named.
fn an_attention_item_names_only_a_web_page_of_its_pull_request() {
    for (url, named) in [
        ("javascript:alert(1)", Value::Null),
        ("data:text/html,x", Value::Null),
        (
            "https://forge.example/pull/42",
            json!("https://forge.example/pull/42"),
        ),
    ] {
        // A recorded address is not replaced, so each one needs its own task.
        let fx = fixture();
        let (task, _) = blocked_on_decision(&fx, data_semantics_decision());
        let host = orbit_core::test_support::EngineHost::new(&fx.runtime);
        let page = orbit_types::task::ExternalRef::try_new(
            "github-pr".into(),
            "42".into(),
            Some(url.into()),
        )
        .unwrap();
        host.apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                external_refs: vec![page],
                ..Default::default()
            },
        )
        .unwrap();
        let read = execute_tool_command_dispatch_with_session_context(
            &fx.runtime,
            "orbit.attention",
            json!({"task": task}),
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
        let item = read["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["refs"]["decision_id"].is_string())
            .unwrap_or_else(|| panic!("no request in {read}"));
        assert_eq!(item["refs"]["pr_number"], "42", "{item}");
        assert_eq!(item["refs"]["pr_url"], named, "{url}: {item}");
    }
}

/// A non-PR external ref sharing the pull request's numeric ID must never
/// supply `refs.pr_url`, whether the PR ref lacks a URL or already has one.
fn a_non_pr_external_ref_does_not_supply_a_pull_request_url() {
    for (pr_url, expected) in [
        (None, Value::Null),
        (
            Some("https://forge.example/pull/42"),
            json!("https://forge.example/pull/42"),
        ),
    ] {
        let fx = fixture();
        let (task, _) = blocked_on_decision(&fx, data_semantics_decision());
        let host = orbit_core::test_support::EngineHost::new(&fx.runtime);
        let pr_ref = orbit_types::task::ExternalRef::try_new(
            "github-pr".into(),
            "42".into(),
            pr_url.map(str::to_string),
        )
        .unwrap();
        let issue_ref = orbit_types::task::ExternalRef::try_new(
            "github-issue".into(),
            "42".into(),
            Some("https://forge.example/issues/42".into()),
        )
        .unwrap();
        host.apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                external_refs: vec![pr_ref, issue_ref],
                ..Default::default()
            },
        )
        .unwrap();
        let read = execute_tool_command_dispatch_with_session_context(
            &fx.runtime,
            "orbit.attention",
            json!({"task": task}),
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
        let item = read["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["refs"]["decision_id"].is_string())
            .unwrap_or_else(|| panic!("no request in {read}"));
        assert_eq!(item["refs"]["pr_number"], "42", "{item}");
        assert_eq!(item["refs"]["pr_url"], expected, "{pr_url:?}: {item}");
    }
}

/// A block-triage reject is refused while a live local run still owns the
/// blocked task, as the archive and requeue answers on the same request are:
/// the request stays open and the task stays blocked.
fn a_reject_option_is_refused_while_a_live_run_owns_the_blocked_task() {
    let fx = fixture();
    let mut decision = data_semantics_decision();
    decision["options"][0]
        .as_object_mut()
        .unwrap()
        .remove("rewrite");
    decision["options"][0]["action"] = json!({"kind": "reject"});
    let (task, request_id) = blocked_on_decision(&fx, decision);
    let jobs = fx.runtime.stored().stores().jobs();
    let now = chrono::Utc::now();
    let run = jobs
        .insert_job_run(
            "task_pr_pipeline",
            1,
            now,
            Some(json!({"task_ids": [task]})),
            None,
        )
        .unwrap();
    jobs.mark_job_run_running(&run.run_id, now, std::process::id())
        .unwrap();

    let refused = task::answer_decision_request_as_human(
        &fx.human(),
        &request_id,
        "1",
        Some("Superseded by another task.".to_string()),
        "human:operator".to_string(),
        Some("cli".to_string()),
    )
    .unwrap_err();
    let refusal = refused
        .force_overridable()
        .expect("a live run refuses the reject with a typed refusal");
    assert_eq!(
        refusal.kind,
        orbit_common::ForceOverridableKind::RunStillOwnsTask
    );
    assert!(
        refused.to_string().contains("--force"),
        "the human decision refusal keeps --force guidance: {refused}"
    );
    assert_eq!(fx.status(&task), "blocked");
    assert_eq!(
        task::get_decision_request(&fx.runtime, &request_id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );
    let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    assert!(
        history
            .iter()
            .all(|entry| entry.event != "blocked_rejected"),
        "{history:?}"
    );
}

crate::scenario_table!(
    final_recovery_cards,
    a_decide_decision_opens_one_request_with_summary_options_and_recommendation,
    an_answer_that_gives_up_a_held_candidate_is_not_called_undoable,
    a_terminal_recovery_option_makes_the_request_irreversible,
    a_reject_option_settles_the_blocked_task_once,
    a_reject_option_records_its_resolution_before_pull_request_closure,
    an_attention_item_names_only_a_web_page_of_its_pull_request,
    a_non_pr_external_ref_does_not_supply_a_pull_request_url,
    deferred_rejection_respects_reconsideration,
    a_reject_option_is_refused_while_a_live_run_owns_the_blocked_task,
    a_requeue_option_rewrites_comments_the_choice_and_closes_the_request,
    only_orbits_own_checked_answer_reads_as_checked,
    a_rewrite_only_option_edits_the_task_and_unblocks_it,
    a_split_option_files_a_linked_follow_up_and_narrows_the_task,
    an_agent_attributed_answer_is_refused_and_changes_nothing,
    an_escalation_without_a_handoff_receipt_offers_no_land_answer,
);
