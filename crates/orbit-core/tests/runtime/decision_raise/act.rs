//! Acts on a decision option: an agent raises registered tool calls on an
//! option, and the operator's approval on the command line or the operator's
//! dashboard makes them, in order, after checking that nothing they read has
//! moved.

use orbit_common::governance::decision::DecisionVerb;
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_core::app::task::{
    self, Command, DashboardAction, DashboardWrite, Input, TaskUpdateParams,
};
use orbit_core::app::{DashboardOrigin, Session};
use orbit_core::composition::{core_for_command, core_for_session};
use orbit_types::task::{
    DECISION_ANSWERED_EVENT, DecisionActState, DecisionGate, DecisionRequest, DecisionRequestState,
    DecisionRiskTier, TaskStatus,
};
use serde_json::{Value, json};

use super::Fixture;

const LABEL: &str = "Reject the tasks";

/// One `orbit` act as a raiser writes it.
fn act(tool: &str, input: Value) -> Value {
    json!({"kind": "orbit", "tool": tool, "input": input, "reason": "Withdrawn after review."})
}

fn rejects(task: &str) -> Value {
    act(
        "orbit.task.update",
        json!({"id": task, "status": "rejected"}),
    )
}

/// Raise a request on `holder` whose recommended option carries `acts`.
fn raise_acts(fx: &Fixture, holder: &str, acts: Value) -> Result<Value, OrbitError> {
    fx.raise(
        "codex",
        json!({
            "task_id": holder,
            "question": "Withdraw the tasks?",
            "options": [
                {
                    "label": LABEL,
                    "consequence": "The design is withdrawn.",
                    "recommended": true,
                    "risk_tier": "routine",
                    "acts": acts,
                },
                {"label": "Leave them", "consequence": "Nothing changes."},
            ],
        }),
    )
}

/// The operator's `orbit decision answer <id> 1`, as the command line sends it.
fn approve(fx: &Fixture, request_id: &str) -> Result<DecisionRequest, OrbitError> {
    let fields = json!({"id": request_id, "answer": "1"})
        .as_object()
        .unwrap()
        .clone();
    task::exec(
        &core_for_command(fx.operator()),
        Command::Decision(DecisionVerb::Answer, Input::new(fields)),
    )
    .and_then(|outcome| outcome.into_decision_request())
    .map(|request| *request)
}

/// A dashboard press on option 1, from a session that holds the operator
/// capability when `operator` is set.
fn press(fx: &Fixture, request_id: &str, operator: bool) -> Result<DecisionRequest, OrbitError> {
    task::exec(
        &core_for_session(fx.operator(), Session::new(operator)),
        Command::dashboard(DashboardWrite {
            verb: "decision_answer",
            target_id: None,
            caller: None,
            role: Some("human:operator".into()),
            model: None,
            detail: json!({ "decision_id": request_id, "answer": "1" }),
            origin: DashboardOrigin::default(),
            action: DashboardAction::AnswerDecision {
                id: request_id.to_string(),
                answer: "1".into(),
                note: None,
                author: "human:operator".into(),
            },
        }),
    )
    .and_then(|outcome| outcome.into_decision_request())
    .map(|request| *request)
}

fn status(fx: &Fixture, task_id: &str) -> TaskStatus {
    task::get_task(fx.runtime.stored(), task_id).unwrap().status
}

fn holder_request(fx: &Fixture, holder: &str) -> DecisionRequest {
    task::get_task_decision_requests(&fx.runtime, holder)
        .unwrap()
        .remove(0)
}

fn four_approved_acts_run_in_order_and_complete_the_holder() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    let holder = fx.task("Withdraw the design", "dk");
    let targets: Vec<String> = (1..=4)
        .map(|n| fx.task(&format!("Design part {n}"), "sol"))
        .collect();
    let acts: Vec<Value> = targets.iter().map(|id| rejects(id)).collect();

    let raised = raise_acts(&fx, &holder, json!(acts)).unwrap();
    assert_eq!(raised["gate"], "act_request", "{raised}");
    // The raiser declared `routine`; an option with acts is `authority`.
    assert_eq!(raised["answers"][0]["risk_tier"], "authority", "{raised}");
    assert_eq!(raised["risk_tier"], "authority", "{raised}");
    let request_id = raised["id"].as_str().unwrap();

    let answered = approve(&fx, request_id).unwrap();
    assert_eq!(answered.gate, DecisionGate::ActRequest);
    assert_eq!(answered.risk_tier, DecisionRiskTier::Authority);
    assert_eq!(answered.state, DecisionRequestState::Answered);
    let rows = &answered
        .resolution
        .as_ref()
        .unwrap()
        .act_apply
        .as_ref()
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 4);
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(row.state, DecisionActState::Applied, "{row:?}");
        assert_eq!(row.tool, "orbit.task.update");
        assert_eq!(
            Some(row.digest.as_str()),
            raised["answers"][0]["acts"][index]["digest"].as_str()
        );
        assert!(row.digest.starts_with("sha256:v2:"), "{row:?}");
        assert_eq!(status(&fx, &targets[index]), TaskStatus::Rejected);
    }
    let finished: Vec<_> = rows.iter().map(|row| row.finished_at.unwrap()).collect();
    assert!(finished.is_sorted(), "{finished:?}");
    let rejected_at: Vec<_> = targets
        .iter()
        .map(|id| task::get_task(fx.runtime.stored(), id).unwrap().updated_at)
        .collect();
    assert!(rejected_at.is_sorted(), "{rejected_at:?}");
    assert_eq!(status(&fx, &holder), TaskStatus::Done);
    // A core tool's write is the approver's own.
    let approver = &answered.resolution.as_ref().unwrap().answered_by;
    let rejection = task::get_task_history(fx.runtime.stored(), &targets[0])
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(rejection.to_status, Some(TaskStatus::Rejected));
    assert_eq!(&rejection.by, approver);
    // The record a later read folds says the same.
    let stored = holder_request(&fx, &holder);
    assert!(stored.resolution.unwrap().act_apply.unwrap().all_applied());
}

fn a_target_edited_after_the_raise_supersedes_the_approval() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    let holder = fx.task("Withdraw the design", "dk");
    let kept = fx.task("Design part 1", "sol");
    let edited = fx.task("Design part 2", "sol");
    let raised = raise_acts(&fx, &holder, json!([rejects(&kept), rejects(&edited)])).unwrap();
    let request_id = raised["id"].as_str().unwrap();

    task::update_task_as_human(
        &fx.runtime,
        &edited,
        TaskUpdateParams {
            description: Some("Reworked after the raise".into()),
            ..Default::default()
        },
        "human:operator".into(),
    )
    .unwrap();

    let error = approve(&fx, request_id).unwrap_err();
    let OrbitError::DecisionRefused { code, message } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(*code, DecisionRefusalCode::RequestSuperseded, "{message}");
    assert!(
        message.contains(&format!(
            "task {edited}'s description or acceptance criteria were edited"
        )),
        "{message}"
    );
    assert!(!message.contains(&kept), "{message}");
    // Nothing was applied: neither target moved and no answer was recorded.
    assert_eq!(status(&fx, &kept), TaskStatus::Backlog);
    assert_eq!(status(&fx, &edited), TaskStatus::Backlog);
    assert_eq!(status(&fx, &holder), TaskStatus::Backlog);
    let request = holder_request(&fx, &holder);
    assert_eq!(request.state, DecisionRequestState::Open);
    assert!(request.resolution.is_none());
    assert!(
        task::get_task_history(fx.runtime.stored(), &holder)
            .unwrap()
            .iter()
            .all(|entry| entry.event != DECISION_ANSWERED_EVENT)
    );
}

fn a_refused_call_fails_its_row_and_stops_the_acts_after_it() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    let holder = fx.task("Withdraw the design", "dk");
    let first = fx.task("Design part 1", "sol");
    let refused = fx.task("Design part 2", "sol");
    let last = fx.task("Design part 3", "sol");
    // A backlog task cannot be completed without a review, so the task tool
    // refuses this call whoever makes it.
    let off_table = json!({"id": refused, "status": "done"});
    let expected = orbit_core::adapter::tool_execution::run_tool(
        &fx.operator(),
        "orbit.task.update",
        off_table.clone(),
    )
    .unwrap_err();
    let raised = raise_acts(
        &fx,
        &holder,
        json!([
            rejects(&first),
            act("orbit.task.update", off_table),
            rejects(&last)
        ]),
    )
    .unwrap();

    let answered = approve(&fx, raised["id"].as_str().unwrap()).unwrap();
    // The decision is final even though its acts did not all apply.
    assert_eq!(answered.state, DecisionRequestState::Answered);
    let rows = &answered
        .resolution
        .as_ref()
        .unwrap()
        .act_apply
        .as_ref()
        .unwrap()
        .rows;
    assert_eq!(
        rows.iter().map(|row| row.state).collect::<Vec<_>>(),
        [
            DecisionActState::Applied,
            DecisionActState::Failed,
            DecisionActState::NotRun
        ]
    );
    assert_eq!(rows[1].code.as_deref(), Some(expected.wire_code()));
    assert_eq!(
        rows[1].message.as_deref(),
        Some(expected.to_string().as_str())
    );
    assert_eq!(rows[2].code, None);
    assert_eq!(status(&fx, &first), TaskStatus::Rejected);
    assert_eq!(status(&fx, &refused), TaskStatus::Backlog);
    assert_eq!(status(&fx, &last), TaskStatus::Backlog);
    assert_eq!(status(&fx, &holder), TaskStatus::Backlog);
}

/// The dashboard approves an act only for a session the server started with
/// the operator capability; core checks it whatever the route checked.
fn a_dashboard_press_approves_only_with_the_operator_session() {
    let fx = Fixture::new();
    let holder = fx.task("Withdraw the design", "dk");
    let target = fx.task("Design part 1", "sol");
    let raised = raise_acts(&fx, &holder, json!([rejects(&target)])).unwrap();
    let request_id = raised["id"].as_str().unwrap();

    let error = press(&fx, request_id, false).unwrap_err();
    let OrbitError::DecisionRefused { code, message } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(*code, DecisionRefusalCode::CallerNotAllowed, "{message}");
    assert!(message.contains("operator session"), "{message}");
    assert_eq!(status(&fx, &target), TaskStatus::Backlog);
    let request = holder_request(&fx, &holder);
    assert_eq!(request.state, DecisionRequestState::Open);
    assert!(request.resolution.is_none());

    let answered = press(&fx, request_id, true).unwrap();
    assert_eq!(answered.state, DecisionRequestState::Answered);
    let resolution = answered.resolution.as_ref().unwrap();
    assert_eq!(resolution.provenance.as_deref(), Some("dashboard"));
    let rows = &resolution.act_apply.as_ref().unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, DecisionActState::Applied, "{:?}", rows[0]);
    assert_eq!(status(&fx, &target), TaskStatus::Rejected);
    assert_eq!(status(&fx, &holder), TaskStatus::Done);
    // The press is final: a second one is refused and calls nothing again.
    assert!(press(&fx, request_id, true).is_err());
}

fn a_raise_refuses_an_act_that_cannot_run_as_written() {
    let fx = Fixture::new();
    let holder = fx.task("Withdraw the design", "dk");
    let target = fx.task("Design part 1", "sol");
    let named = format!("act 2 of option \"{LABEL}\"");
    for (case, bad, why) in [
        (
            "an unknown tool",
            act("orbit.task.vanish", json!({"id": target})),
            "orbit.task.vanish",
        ),
        (
            "a read",
            act("orbit.task.show", json!({"id": target})),
            "is a read",
        ),
        (
            "the answer tool",
            act("orbit.decision.answer", json!({"id": "D-1", "answer": "1"})),
            "`orbit.decision.answer` cannot be an act",
        ),
        (
            "an unknown input field",
            act(
                "orbit.task.update",
                json!({"id": target, "status": "rejected", "stauts": "done"}),
            ),
            "unknown field 'stauts'",
        ),
    ] {
        let error = raise_acts(&fx, &holder, json!([rejects(&target), bad])).unwrap_err();
        let message = error.to_string();
        assert!(message.contains(&named), "{case}: {message}");
        assert!(message.contains(why), "{case}: {message}");
        assert!(
            task::get_task_decision_requests(&fx.runtime, &holder)
                .unwrap()
                .is_empty(),
            "{case} raised a request"
        );
    }
}

fn a_raise_rejects_hidden_transport_and_invalid_task_inputs() {
    let fx = Fixture::new();
    let holder = fx.task("Withdraw the design", "dk");
    let target = fx.task("Design part 1", "sol");
    let cases = [
        (
            "update force",
            "orbit.task.update",
            json!({"id": target, "cli_options": {"force": true}}),
        ),
        (
            "update artifacts",
            "orbit.task.update",
            json!({"id": target, "cli_options": {"artifacts": []}}),
        ),
        (
            "add malformed transport",
            "orbit.task.add",
            json!({"title": "T", "description": "D", "complexity": "low",
                "cli_options": {"bogus": 1}}),
        ),
        (
            "add missing description",
            "orbit.task.add",
            json!({"title": "T", "complexity": "low"}),
        ),
        (
            "add missing complexity",
            "orbit.task.add",
            json!({"title": "T", "description": "D"}),
        ),
        (
            "null crew",
            "orbit.task.update",
            json!({"id": target, "crew": null}),
        ),
        (
            "guarded missing revision",
            "orbit.task.update",
            json!({"id": target, "workspace": "orbit", "request_id": "r"}),
        ),
        (
            "guarded repilot",
            "orbit.task.update",
            json!({"id": target, "workspace": "orbit", "request_id": "r",
                "expected_revision": "rev", "repilot": true}),
        ),
        (
            "guarded create missing fields",
            "orbit.task.add",
            json!({"workspace": "orbit", "request_id": "r", "title": "T"}),
        ),
    ];
    for (case, tool, input) in cases {
        let error = raise_acts(&fx, &holder, json!([act(tool, input)])).unwrap_err();
        assert!(error.to_string().contains("act 1"), "{case}: {error}");
        assert!(
            task::get_task_decision_requests(&fx.runtime, &holder)
                .unwrap()
                .is_empty(),
            "{case}"
        );
    }
}

/// Record `request`'s first answer as approved, its acts `pending` and
/// written by `writer_pid`: the state a phase-1 writer leaves behind.
#[cfg(unix)]
fn seed_pending_acts(fx: &Fixture, request: &DecisionRequest, writer_pid: u32) {
    use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
    use orbit_engine::RunLifecycle;
    use orbit_types::task::{
        DecisionActApply, DecisionActRow, DecisionResolution, TaskHistoryEntry,
    };

    let answer = &request.answers[0];
    let resolution = DecisionResolution {
        actor: None,
        request_id: request.id.clone(),
        answer_id: answer.id.clone(),
        answered_by: "human:operator".into(),
        provenance: None,
        consensus_source: None,
        note: None,
        answered_at: chrono::Utc::now(),
        precedent: None,
        model: None,
        confirmation: None,
        apply: None,
        act_apply: Some(DecisionActApply {
            writer_pid: Some(writer_pid),
            rows: answer.acts.iter().map(DecisionActRow::pending).collect(),
        }),
    };
    let entry = TaskHistoryEntry::new(
        resolution.answered_at,
        "human:operator",
        DECISION_ANSWERED_EVENT,
    )
    .with_note(serde_json::to_string(&resolution).ok())
    .with_operation_id(Some(request.id.clone()));
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &request.task_id,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..Default::default()
            },
        )
        .unwrap();
}

/// A workspace scan caches an answered act request while its writer is
/// alive. When the writer dies without an outcome, the bundle stamp does not
/// move, so the next scan must read the row `unknown`, not the cached `pending`.
/// Unix only: the PID-presence probe is a stub that reports every writer gone
/// on other platforms.
#[cfg(unix)]
fn a_cached_pending_act_reads_unknown_once_its_writer_is_gone() {
    let fx = Fixture::new();
    let holder = fx.task("Withdraw the design", "dk");
    let target = fx.task("Design part 1", "sol");
    let raised = raise_acts(&fx, &holder, json!([rejects(&target)])).unwrap();
    let request_id = raised["id"].as_str().unwrap().to_string();
    let request = holder_request(&fx, &holder);
    // A live writer: `git hash-object --stdin` blocks until its stdin closes.
    let mut writer = crate::git_test_support::command()
        .args(["hash-object", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    seed_pending_acts(&fx, &request, writer.id());

    let row_state = || {
        let listed = task::list_decision_requests(&fx.runtime, None, None, true).unwrap();
        listed
            .into_iter()
            .find(|listed| listed.id == request_id)
            .and_then(|listed| listed.resolution)
            .and_then(|resolution| resolution.act_apply)
            .unwrap()
            .rows[0]
            .state
    };
    assert_eq!(row_state(), DecisionActState::Pending);
    writer.kill().unwrap();
    writer.wait().unwrap();
    assert_eq!(row_state(), DecisionActState::Unknown);
}

crate::scenario_table!(
    mutable_scenarios,
    four_approved_acts_run_in_order_and_complete_the_holder,
    a_target_edited_after_the_raise_supersedes_the_approval,
    a_refused_call_fails_its_row_and_stops_the_acts_after_it,
    a_dashboard_press_approves_only_with_the_operator_session,
    a_raise_refuses_an_act_that_cannot_run_as_written,
    a_raise_rejects_hidden_transport_and_invalid_task_inputs,
);

#[cfg(unix)]
crate::scenario_table!(
    unix_scenarios,
    a_cached_pending_act_reads_unknown_once_its_writer_is_gone,
);
