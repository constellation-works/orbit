//! Acts on a decision option: an agent raises registered tool calls on an
//! option, and the operator's approval on the command line or the operator's
//! dashboard makes them, in order, after checking that nothing they read has
//! moved.

#[path = "withdraw.rs"]
mod withdraw;

use orbit_common::governance::decision::DecisionVerb;
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_core::app::task::{
    self, Command, DashboardAction, DashboardWrite, Input, TaskUpdateParams,
};
use orbit_core::app::{DashboardOrigin, Session};
use orbit_core::composition::{core_for_command, core_for_session};
use orbit_types::task::{
    DECISION_ANSWERED_EVENT, DecisionAct, DecisionActState, DecisionGate, DecisionRequest,
    DecisionRequestState, DecisionRiskTier, TaskStatus,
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

/// The operator's `orbit decision answer <id> <answer>`, as the command line sends it.
fn answer_as_operator(
    fx: &Fixture,
    request_id: &str,
    answer: &str,
) -> Result<DecisionRequest, OrbitError> {
    let fields = json!({"id": request_id, "answer": answer})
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

/// The operator's `orbit decision answer <id> 1`, as the command line sends it.
fn approve(fx: &Fixture, request_id: &str) -> Result<DecisionRequest, OrbitError> {
    answer_as_operator(fx, request_id, "1")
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
    let OrbitError::AuthorizationDenied(denial) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(denial.operation.id, "decision.act_approve");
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

/// The `consensus` envelope is refused before dispatch, in warn mode too:
/// `orbit.friction.add` records nothing for it.
fn retired_consensus_fields_are_refused_before_any_write() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    let body = "Retired envelope friction";
    let refused = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.friction.add",
        json!({"body": body, "model": "codex", "consensus": {"reason": "r", "undo": "u"}}),
    )
    .unwrap_err()
    .to_string();
    assert!(refused.contains("unknown field 'consensus'"), "{refused}");
    assert!(refused.contains("orbit.decision"), "{refused}");
    let listed = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.friction.list",
        json!({}),
    )
    .unwrap();
    assert!(!listed.to_string().contains(body), "{listed}");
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
        allowed: None,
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

fn a_no_task_single_option_raise_files_holder_adds_leave_it_deduplicates_and_completes() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    let target = fx.task("Design part to withdraw", "sol");

    // Single option carrying an `orbit` act and no `task_id`: Orbit adds
    // "Leave it" beside it and files an `act-request` human-crew holder related
    // to the target task.
    let single_option_raise = |question: &str| {
        json!({
            "question": question,
            "options": [
                {
                    "label": LABEL,
                    "consequence": "The design is withdrawn.",
                    "acts": [rejects(&target)],
                }
            ],
        })
    };
    let raised = fx
        .raise("claude", single_option_raise("Withdraw the design task?"))
        .unwrap();
    assert_eq!(raised["gate"], "act_request", "{raised}");
    assert_eq!(raised["deduplicated"], false, "{raised}");
    assert_eq!(raised["recommended"], "1", "{raised}");
    let answers = raised["answers"].as_array().unwrap();
    assert_eq!(answers.len(), 2, "{raised}");
    assert_eq!(answers[0]["label"], LABEL);
    assert_eq!(answers[1]["label"], "Leave it");
    assert_eq!(answers[1]["consequence"], "Nothing changes.");
    assert_eq!(answers[1]["risk_tier"], "routine");
    assert!(
        answers[1]["acts"]
            .as_array()
            .is_none_or(|acts| acts.is_empty()),
        "{raised}"
    );

    let holder_id = raised["task_id"].as_str().unwrap().to_string();
    let holder = task::get_task(fx.runtime.stored(), &holder_id).unwrap();
    assert_eq!(holder.crew.as_deref(), Some("dk"));
    assert_eq!(holder.status, TaskStatus::Backlog);
    assert!(holder.tags.iter().any(|tag| tag == "act-request"));
    assert!(holder.relations.iter().any(|rel| {
        rel.relation_type == orbit_types::task::TaskRelationType::RelatedTo && rel.target == target
    }));

    // Same acts from the same filer return the open request without filing a second holder.
    let task_count_before = task::list_task_metadata(fx.runtime.stored()).unwrap().len();
    let duplicate = fx
        .raise("claude", single_option_raise("Should we withdraw it now?"))
        .unwrap();
    assert_eq!(duplicate["deduplicated"], true, "{duplicate}");
    assert_eq!(duplicate["id"], raised["id"]);
    assert_eq!(duplicate["task_id"], raised["task_id"]);
    assert_eq!(
        task::list_task_metadata(fx.runtime.stored()).unwrap().len(),
        task_count_before
    );

    // A different filer raising the same acts gets its own open request and holder.
    let other_filer = fx
        .raise("codex", single_option_raise("Withdraw the design task?"))
        .unwrap();
    assert_eq!(other_filer["deduplicated"], false, "{other_filer}");
    assert_ne!(other_filer["id"], raised["id"]);
    let other_holder_id = other_filer["task_id"].as_str().unwrap().to_string();
    assert_ne!(other_holder_id, holder_id);

    // Pressing "Leave it" (answer 2) on the second filer's request runs nothing
    // and completes its holder.
    answer_as_operator(&fx, other_filer["id"].as_str().unwrap(), "2").unwrap();
    assert_eq!(status(&fx, &target), TaskStatus::Backlog);
    assert_eq!(status(&fx, &other_holder_id), TaskStatus::Done);

    // Pressing option 1 on the first request runs the act and completes the auto-filed holder.
    let answered = press(&fx, raised["id"].as_str().unwrap(), true).unwrap();
    assert_eq!(answered.state, DecisionRequestState::Answered);
    assert_eq!(status(&fx, &target), TaskStatus::Rejected);
    assert_eq!(status(&fx, &holder_id), TaskStatus::Done);
}

fn unidentified_mcp_session_is_refused_and_session_cap_bounds_open_raises() {
    use orbit_core::adapter::command::{
        ToolEntryPoint, execute_tool_command_dispatch_with_session_context,
    };
    use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
    use orbit_engine::RunLifecycle;
    use orbit_types::task::{DECISION_SUPERSEDED_EVENT, TaskHistoryEntry};
    use orbit_types::tool::{McpCapability, ToolSessionContext};

    let _clean_env = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied()
            .chain(["CLAUDECODE", "CODEX_CI", "ANTIGRAVITY_CLI"]),
    );
    let fx = Fixture::new();
    let targets: Vec<String> = (0..7)
        .map(|index| fx.task(&format!("Target {index}"), "sol"))
        .collect();

    let call_with_session = |session_id: &str, model: Option<&str>, target_id: &str| {
        let mut session_context = ToolSessionContext {
            origin_session_id: Some(session_id.to_string()),
            ..ToolSessionContext::default()
        };
        session_context
            .effective_capabilities
            .insert(McpCapability::Agent);
        let mut input = json!({
            "action": "raise",
            "question": format!("Reject {target_id}?"),
            "options": [
                {
                    "label": LABEL,
                    "consequence": "Task is rejected.",
                    "acts": [rejects(target_id)],
                }
            ],
        });
        if let Some(model) = model {
            input["model"] = json!(model);
        }
        execute_tool_command_dispatch_with_session_context(
            &fx.runtime,
            "orbit.decision",
            input,
            None,
            model.map(str::to_string),
            ToolEntryPoint::Mcp,
            session_context,
        )
        .map(|outcome| outcome.value)
    };

    // An unidentified MCP session (no client family, no model) resolves to
    // `unknown` and is refused.
    let anon_err = call_with_session("mcp-anon", None, &targets[0]).unwrap_err();
    assert!(
        anon_err.to_string().contains("identified filer"),
        "{anon_err}"
    );

    // One MCP session cannot exceed 5 open requests even across distinct `model`
    // claims, nor when some records hold its ID in clear and some its digest.
    let session = "0a7a2f0e-3c56-4a0e-9d43-6f1f6f0b7c11";
    let digest = orbit_types::identity::session_id_digest(session).unwrap();
    let models = ["claude", "codex", "gemini", "grok", "muse"];
    let mut first_holder_id = String::new();
    let mut first_request_id = String::new();
    for (index, model) in models.iter().enumerate() {
        let form = if index % 2 == 0 { session } else { &digest };
        let raised = call_with_session(form, Some(model), &targets[index]).unwrap();
        if index == 0 {
            first_holder_id = raised["task_id"].as_str().unwrap().to_string();
            first_request_id = raised["id"].as_str().unwrap().to_string();
        }
    }
    let task_count_at_cap = task::list_task_metadata(fx.runtime.stored()).unwrap().len();
    let session_capped = call_with_session(session, Some("muse"), &targets[5]).unwrap_err();
    assert!(
        session_capped.to_string().contains("MCP session"),
        "{session_capped}"
    );
    assert_eq!(
        task::list_task_metadata(fx.runtime.stored()).unwrap().len(),
        task_count_at_cap,
        "a session-capped raise must not leave an orphan holder task"
    );

    // Another MCP session has its own session cap.
    let other_session = call_with_session("mcp-session-b", Some("muse"), &targets[5]).unwrap();
    assert_eq!(other_session["deduplicated"], false);

    // Superseding an auto-filed holder's request causes the next raise to archive that holder
    // and free the session slot.
    let supersede = TaskHistoryEntry::new(chrono::Utc::now(), "system", DECISION_SUPERSEDED_EVENT)
        .with_note(Some(first_request_id));
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &first_holder_id,
            TaskAutomationUpdate {
                append_history: vec![supersede],
                ..Default::default()
            },
        )
        .unwrap();
    let reopened = call_with_session(&digest, Some("claude"), &targets[6]).unwrap();
    assert_eq!(reopened["deduplicated"], false);
    assert_eq!(status(&fx, &first_holder_id), TaskStatus::Archived);
}

/// Who releases each act of an open request, as its card reads now.
fn approvals(fx: &Fixture, request_id: &str) -> Vec<(String, String)> {
    task::decision_request_shown(&fx.runtime, request_id, None).unwrap()["answers"][0]["acts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|act| {
            let approval = &act["card"]["approval"];
            (
                approval["approval"].as_str().unwrap().to_string(),
                approval["reason"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn the_table_decides_who_approves_and_the_floor_stays_the_operators() {
    let fx = Fixture::new();
    let holder = fx.task("File work and stand down", "dk");
    let raised = raise_acts(
        &fx,
        &holder,
        json!([
            act(
                "orbit.auto_task",
                json!({
                    "action": "add",
                    "name": "weekly-chore",
                    "schedule": {"every_minutes": 60},
                    "template": {"title": "Recurring work"},
                }),
            ),
            act(
                "orbit.config.set",
                json!({
                    "key": "acts.machine_approval",
                    "value": "\"on\"",
                    "old_value": "\"off\"",
                }),
            ),
        ]),
    )
    .unwrap();
    let request_id = raised["id"].as_str().unwrap();

    // Off by default: every act waits for the operator.
    for (approval, reason) in approvals(&fx, request_id) {
        assert_eq!(approval, "operator");
        assert_eq!(reason, "acts.machine_approval is off");
    }

    let table = |mode: &str| {
        std::fs::write(
            fx.global.join("config.toml"),
            format!(
                "[workflow]\ndefault_crew = \"sol\"\n\n\
                 [crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n\
                 [acts]\nmachine_approval = \"{mode}\"\norbit = \"quorum\"\ncouncil = [\"sol\"]\n"
            ),
        )
        .unwrap();
    };
    table("on");
    let on = approvals(&fx, request_id);
    assert_eq!(on[0], ("quorum".into(), "acts.orbit = \"quorum\"".into()));
    // A call that changes the act configuration is on the floor.
    assert_eq!(on[1].0, "operator", "{on:?}");
    assert!(
        on[1].1.contains("changing the operator act configuration"),
        "{on:?}"
    );

    table("shadow");
    let shadow = approvals(&fx, request_id);
    assert_eq!(shadow[0].0, "operator", "{shadow:?}");
    assert!(shadow[0].1.contains("shadow"), "{shadow:?}");
    assert_eq!(shadow[1].0, "operator", "{shadow:?}");

    // A table that cannot be read leaves every act to the operator.
    std::fs::write(
        fx.global.join("config.toml"),
        "[acts]\nmachine_approval = \"on\"\n",
    )
    .unwrap();
    for (approval, reason) in approvals(&fx, request_id) {
        assert_eq!(approval, "operator");
        assert!(reason.contains("could not be read"), "{reason}");
    }
}

/// [ORB-43189] An act request never marks an option as recommended once
/// Orbit's own check refuses its act (for example, a target task moved after
/// the raise so `moved_bindings` refuses the approval).
fn refused_act_is_never_marked_recommended() {
    let fx = Fixture::new();
    let target = fx.task("Target task", "sol");
    let holder = fx.task("Approve act", "dk");
    let raised = raise_acts(&fx, &holder, json!([rejects(&target)])).unwrap();
    let request_id = raised["id"].as_str().unwrap();

    // While valid, option 1 is recommended and admitted.
    let before = task::decision_request_shown(&fx.runtime, request_id, Some(&holder)).unwrap();
    assert_eq!(before["recommended"], "1", "{before}");
    assert_eq!(
        before["answers"][0]["acts"][0]["card"]["admission"]["allowed"], true,
        "{before}"
    );

    // Move the target task so the act's binding no longer holds.
    task::update_task_as_human(
        &fx.runtime,
        &target,
        TaskUpdateParams {
            description: Some("Edited target description after raise".into()),
            ..Default::default()
        },
        "dk".into(),
    )
    .unwrap();

    let after = task::decision_request_shown(&fx.runtime, request_id, Some(&holder)).unwrap();
    assert!(
        after["recommended"].is_null(),
        "refused act option must not be marked recommended: {after}"
    );
    assert_eq!(
        after["answers"][0]["acts"][0]["card"]["admission"]["allowed"], false,
        "act card dry run must report refused when binding moved: {after}"
    );
    assert!(
        after["answers"][0]["acts"][0]["card"]["admission"]["denial"]
            .as_str()
            .is_some_and(|denial| denial.contains(&target)),
        "denial must explain what moved: {after}"
    );
    let listed = task::get_task_decision_requests(&fx.runtime, &holder).unwrap();
    let request = listed.iter().find(|r| r.id == request_id).unwrap();
    assert_eq!(
        request.recommended, None,
        "decision read clears recommended on refused act"
    );
}

fn raising_same_acts_after_bindings_move_yields_an_approvable_request() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();

    // 1. Explicit holder task: target task revision moved after the raise.
    let holder = fx.task("Withdraw design", "dk");
    let target = fx.task("Design target", "sol");
    let first = raise_acts(&fx, &holder, json!([rejects(&target)])).unwrap();
    let first_id = first["id"].as_str().unwrap().to_string();

    // Unchanged bindings still deduplicate to the open request.
    let unchanged = raise_acts(&fx, &holder, json!([rejects(&target)])).unwrap();
    assert_eq!(unchanged["deduplicated"], true, "{unchanged}");
    assert_eq!(unchanged["id"], first_id, "{unchanged}");

    // Move the target's description so the first request can no longer be approved.
    task::update_task_as_human(
        &fx.runtime,
        &target,
        TaskUpdateParams {
            description: Some("Updated after initial act raise".into()),
            ..Default::default()
        },
        "human:operator".into(),
    )
    .unwrap();
    assert!(matches!(
        approve(&fx, &first_id),
        Err(OrbitError::DecisionRefused {
            code: DecisionRefusalCode::RequestSuperseded,
            ..
        })
    ));

    // Raising the same acts again yields a fresh request the operator can approve.
    let second = raise_acts(&fx, &holder, json!([rejects(&target)])).unwrap();
    let second_id = second["id"].as_str().unwrap().to_string();
    assert_eq!(second["deduplicated"], false, "{second}");
    assert_ne!(second_id, first_id, "{second}");
    assert_eq!(
        task::get_decision_request(&fx.runtime, &first_id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Superseded,
        "re-raising after bindings move supersedes the stale open request"
    );

    // Raising unchanged acts against the new binding deduplicates to the fresh request.
    let second_dup = raise_acts(&fx, &holder, json!([rejects(&target)])).unwrap();
    assert_eq!(second_dup["deduplicated"], true, "{second_dup}");
    assert_eq!(second_dup["id"], second_id, "{second_dup}");

    let answered = approve(&fx, &second_id).unwrap();
    assert_eq!(answered.state, DecisionRequestState::Answered);
    assert_eq!(status(&fx, &target), TaskStatus::Rejected);
    assert_eq!(status(&fx, &holder), TaskStatus::Done);

    // 2. Task-less act raise: target moved after raise -> re-raising yields a new approvable
    // request and retires the stale auto-filed holder.
    let target2 = fx.task("Second design target", "sol");
    let no_task_raise = || {
        fx.raise(
            "claude",
            json!({
                "question": "Withdraw second target?",
                "options": [{
                    "label": LABEL,
                    "consequence": "Withdrawn.",
                    "acts": [rejects(&target2)],
                }],
            }),
        )
        .unwrap()
    };
    let auto_first = no_task_raise();
    let auto_first_id = auto_first["id"].as_str().unwrap().to_string();
    let auto_first_holder = auto_first["task_id"].as_str().unwrap().to_string();

    task::update_task_as_human(
        &fx.runtime,
        &target2,
        TaskUpdateParams {
            description: Some("Moved target2".into()),
            ..Default::default()
        },
        "human:operator".into(),
    )
    .unwrap();
    assert!(matches!(
        approve(&fx, &auto_first_id),
        Err(OrbitError::DecisionRefused {
            code: DecisionRefusalCode::RequestSuperseded,
            ..
        })
    ));

    let auto_second = no_task_raise();
    let auto_second_id = auto_second["id"].as_str().unwrap().to_string();
    assert_eq!(auto_second["deduplicated"], false, "{auto_second}");
    assert_ne!(auto_second_id, auto_first_id, "{auto_second}");
    assert_eq!(status(&fx, &auto_first_holder), TaskStatus::Archived);

    let auto_dup = no_task_raise();
    assert_eq!(auto_dup["deduplicated"], true, "{auto_dup}");
    assert_eq!(auto_dup["id"], auto_second_id, "{auto_dup}");

    let answered2 = approve(&fx, &auto_second_id).unwrap();
    assert_eq!(answered2.state, DecisionRequestState::Answered);
    assert_eq!(status(&fx, &target2), TaskStatus::Rejected);

    // 3. Setting binding moved (`orbit.config.set`): re-raising yields a fresh approvable request.
    let config_holder = fx.task("Update setting", "dk");
    let config_act = act(
        "orbit.config.set",
        json!({
            "key": "pr.labels",
            "value": "[\"auto\"]",
            "old_value": "[\"manual\"]",
        }),
    );
    let cfg_first = raise_acts(&fx, &config_holder, json!([config_act.clone()])).unwrap();
    let cfg_first_id = cfg_first["id"].as_str().unwrap().to_string();
    let shown = task::decision_request_shown(&fx.runtime, &cfg_first_id, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"];
    assert_eq!(card["previewed"], false, "{card}");

    // Change the setting on disk so the recorded `old_value` binding moves
    // from `[]` to `["manual"]`.
    let cfg_path = fx.repo.join(".orbit/config.toml");
    let mut cfg_text = std::fs::read_to_string(&cfg_path).unwrap();
    cfg_text.push_str("\n[pr]\nlabels = [\"manual\"]\n");
    std::fs::write(&cfg_path, cfg_text).unwrap();
    assert!(matches!(
        approve(&fx, &cfg_first_id),
        Err(OrbitError::DecisionRefused {
            code: DecisionRefusalCode::RequestSuperseded,
            ..
        })
    ));

    let cfg_second = raise_acts(&fx, &config_holder, json!([config_act])).unwrap();
    let cfg_second_id = cfg_second["id"].as_str().unwrap().to_string();
    assert_eq!(cfg_second["deduplicated"], false, "{cfg_second}");
    assert_ne!(cfg_second_id, cfg_first_id, "{cfg_second}");
    let shown = task::decision_request_shown(&fx.runtime, &cfg_second_id, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"];
    assert_eq!(card["previewed"], false, "{card}");
    assert_eq!(card["targets"], json!([]), "{card}");
    let cfg_answered = approve(&fx, &cfg_second_id).unwrap();
    assert_eq!(cfg_answered.state, DecisionRequestState::Answered);
}

fn a_card_shows_only_effects_supported_by_current_records() {
    use orbit_core::test_support::EngineHost;
    use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::task::{DecisionAct, DecisionAnswer, DecisionBinding, OrbitAct};

    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    let target = fx.task("Target without a recorded delivery", "sol");
    let claimed = fx.task("Target with a failed claim", "sol");
    EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &claimed,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
    crate::attention_observation::seed_bound_claim(
        &fx.runtime,
        &claimed,
        "preview-run",
        orbit_store::contract::ExecutionClaimPhase::Failed,
        "fixture-executor",
    );
    let claim_preview = format!(
        "Ends the failed claim claim-preview-run for {claimed} and moves the task to backlog."
    );
    let reject_preview = format!("Rejects {target}");
    // Verify the raised-act card path itself strips null optional fields
    // admitted by `checked_write_call` rather than reporting clears/comment/note.
    // Run before the stored-act table below seeds >20 open requests in `fx`.
    // (`orbit.task.reject` is inactive on the agent registry, so its preview is
    // covered through the stored-act table below.)
    let raise_holder = fx.task("Raised null optional fields", "dk");
    let raised = raise_acts(
        &fx,
        &raise_holder,
        json!([act(
            "orbit.task.update",
            json!({
                "id": target,
                "status": "rejected",
                "description": null,
                "relations": null,
                "comment": null,
                "note": null,
            }),
        )]),
    )
    .unwrap();
    let raised_id = raised["id"].as_str().unwrap();
    let shown = task::decision_request_shown(&fx.runtime, raised_id, Some(&raise_holder)).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"];
    assert_eq!(card["previewed"], true, "{card}");
    assert_eq!(card["complete"], false, "{card}");
    assert_eq!(card["preview"], reject_preview, "{card}");

    for (name, tool, input, expected, complete) in [
        (
            "missing claim",
            "orbit.task.recover",
            json!({
                "action": "recover_claim",
                "claim_id": "claim-missing",
                "expected_phase": "running",
                "status": "backlog",
                "reason": "Paused",
                "request_key": "recover",
            }),
            None,
            false,
        ),
        (
            "recover a recorded claim",
            "orbit.task.recover",
            json!({
                "action": "recover_claim",
                "claim_id": "claim-preview-run",
                "expected_phase": "failed",
                "status": "backlog",
                "reason": "Paused",
                "request_key": "recover",
            }),
            Some(claim_preview.as_str()),
            false,
        ),
        (
            "claim completion",
            "orbit.task.recover",
            json!({
                "action": "recover_claim",
                "claim_id": "claim-preview-run",
                "expected_phase": "failed",
                "status": "done",
                "reason": "Paused",
                "request_key": "complete",
            }),
            None,
            false,
        ),
        (
            "crew change",
            "orbit.task.update",
            json!({"id": target, "status": "rejected", "crew": "dk"}),
            None,
            false,
        ),
        (
            "resume without a bound publication",
            "orbit.task.recover",
            json!({
                "action": "resume_delivery",
                "id": target,
                "run_id": "run-missing",
                "diagnosis": "Recheck the changes.",
            }),
            None,
            false,
        ),
        (
            "land without a verified open delivery",
            "orbit.workflow",
            json!({"action": "land", "task_id": target}),
            None,
            false,
        ),
        (
            "credential-like key",
            "orbit.config.set",
            json!({"key": "x.webhook", "value": "true", "old_value": "null"}),
            None,
            false,
        ),
        (
            "valid boolean",
            "orbit.config.set",
            json!({
                "key": "decision_channel.enabled",
                "value": "  true  ",
                "old_value": " false ",
            }),
            Some("Changes decision_channel.enabled from false to true."),
            true,
        ),
        (
            "status value",
            "orbit.task.update",
            json!({"id": target, "status": "rejected"}),
            Some(format!("Rejects {target}")).as_deref(),
            true,
        ),
        (
            "status with a note",
            "orbit.task.update",
            json!({"id": target, "status": "rejected", "note": "Keep these details visible"}),
            Some(format!("Rejects {target} with a note")).as_deref(),
            false,
        ),
        (
            "context files",
            "orbit.task.update",
            json!({"id": target, "context_files": ["file:src/lib.rs"]}),
            Some(format!("Updates {target}'s context files")).as_deref(),
            false,
        ),
        (
            "priority category without the value",
            "orbit.task.update",
            json!({"id": target, "priority": "high"}),
            Some(format!("Updates {target}'s priority")).as_deref(),
            false,
        ),
        (
            "reject with a comment",
            "orbit.task.reject",
            json!({"id": target, "note": "Replaced", "comment": "See the new task"}),
            Some(format!("Rejects {target} with a comment")).as_deref(),
            false,
        ),
        (
            "requeue with a reason",
            "orbit.task.recover",
            json!({"action": "requeue", "id": target, "reason": "The fix is ready"}),
            Some(format!(
                "Returns {target} to the backlog, keeping any saved work."
            ))
            .as_deref(),
            false,
        ),
        (
            "repilot",
            "orbit.task.recover",
            json!({"action": "repilot", "id": target}),
            Some(format!("Requests a new assessment of {target}.")).as_deref(),
            true,
        ),
        (
            "cancel",
            "orbit.pipeline.cancel",
            json!({"run_id": "run-1", "confirm": true}),
            Some("Cancels pipeline run run-1."),
            true,
        ),
        (
            "resume a run",
            "orbit.run",
            json!({"action": "resume", "id": "run-1"}),
            Some("Starts a new run linked to run-1."),
            true,
        ),
        (
            "cancel with an explicit workspace",
            "orbit.pipeline.cancel",
            json!({"run_id": "run-1", "confirm": true, "workspace": "another-workspace"}),
            Some("Cancels pipeline run run-1."),
            false,
        ),
        (
            "null description only",
            "orbit.task.update",
            json!({"id": target, "description": null}),
            None,
            false,
        ),
        (
            "null relations and optional fields",
            "orbit.task.update",
            json!({
                "id": target,
                "status": "rejected",
                "description": null,
                "relations": null,
                "comment": null,
                "note": null,
            }),
            Some(reject_preview.as_str()),
            false,
        ),
        (
            "non-clearable empty title",
            "orbit.task.update",
            json!({"id": target, "title": ""}),
            None,
            false,
        ),
        (
            "non-clearable empty relations string",
            "orbit.task.update",
            json!({"id": target, "relations": ""}),
            None,
            false,
        ),
        (
            "reject null comment",
            "orbit.task.reject",
            json!({"id": target, "note": "Superseded.", "comment": null}),
            Some(reject_preview.as_str()),
            false,
        ),
        (
            "reject blank comment",
            "orbit.task.reject",
            json!({"id": target, "note": "Superseded.", "comment": "   "}),
            None,
            false,
        ),
    ] {
        // Older requests can survive a preview change. Read the stored call
        // through the same public decision view as a freshly raised one.
        let holder = fx.task(name, "dk");
        let task = task::get_task(fx.runtime.stored(), &holder).unwrap();
        let mut approve = DecisionAnswer::plain("1", "Approve", "Apply the call.");
        approve.acts.push(DecisionAct::Orbit(OrbitAct {
            digest: format!("sha256:v2:preview-{name}"),
            tool: tool.to_string(),
            input,
            reason: "Requested for the fixture".into(),
            bindings: Vec::new(),
        }));
        let request = DecisionRequest::new(
            holder.clone(),
            DecisionGate::ActRequest,
            vec![approve, DecisionAnswer::plain("2", "Decline", "Leave it.")],
            DecisionBinding::for_task(&task, None),
            "agent_request".into(),
            chrono::Utc::now(),
        )
        .with_topic_and_filer(None, "codex\u{202e}".into());
        EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &holder,
                TaskAutomationUpdate {
                    append_history: vec![request.history_entry("codex")],
                    ..Default::default()
                },
            )
            .unwrap();
        let shown = task::decision_request_shown(&fx.runtime, &request.id, None).unwrap();
        let card = &shown["answers"][0]["acts"][0]["card"];
        assert_eq!(shown["act_asker"], "“codex\u{fffd}”", "{name}");
        assert_eq!(card["previewed"], expected.is_some(), "{name}: {card}");
        assert_eq!(card["complete"], complete, "{name}: {card}");
        if let Some(effect) = expected {
            assert_eq!(card["preview"], effect, "{name}: {card}");
        }
        if name == "credential-like key" {
            assert_eq!(card["targets"], json!([]), "{name}: {card}");
        }
    }

    let holder = fx.task("A new request needs a readable filer", "dk");
    let refused = task::raise_agent_decision_request(
        &fx.runtime,
        task::AgentDecisionRaise {
            task_id: holder,
            question: "Which price do we ship?".into(),
            options: serde_json::from_value(super::options()).unwrap(),
            topic: None,
            filer: "codex\u{202e}".into(),
        },
    )
    .unwrap_err();
    assert!(refused.to_string().contains("filer"), "{refused}");
}

fn stored_orbit_act(request: &DecisionRequest) -> &orbit_types::task::OrbitAct {
    let DecisionAct::Orbit(act) = &request.answers[0].acts[0] else {
        panic!("the first act is an orbit call: {request:?}");
    };
    act
}

fn tasks_titled(fx: &Fixture, title: &str) -> Vec<String> {
    task::list_task_metadata(fx.runtime.stored())
        .unwrap()
        .into_iter()
        .filter(|task| task.title == title)
        .map(|task| task.id.to_string())
        .collect()
}

/// Approving `orbit.task.add` with no `workspace` in its input creates the
/// task in the workspace that holds the request. The row reads applied, and
/// the stored input and digest stay the bytes the raise bound.
fn an_approved_task_add_without_workspace_applies_in_the_holding_workspace() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    let holder = fx.task("File the follow-up", "dk");
    let title = "Follow-up filed by the act";
    let input = json!({
        "title": title,
        "description": "Created where the request was raised.",
        "complexity": "low",
    });
    let raised = raise_acts(&fx, &holder, json!([act("orbit.task.add", input.clone())])).unwrap();
    let before = holder_request(&fx, &holder);
    let bound = stored_orbit_act(&before);
    assert!(bound.input.get("workspace").is_none(), "{bound:?}");
    assert_eq!(bound.input, input);
    let digest = bound.digest.clone();
    assert_eq!(raised["answers"][0]["acts"][0]["digest"], digest);

    let answered = approve(&fx, raised["id"].as_str().unwrap()).unwrap();
    let rows = &answered
        .resolution
        .as_ref()
        .unwrap()
        .act_apply
        .as_ref()
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, DecisionActState::Applied, "{:?}", rows[0]);
    assert_eq!(rows[0].tool, "orbit.task.add");
    assert_eq!(rows[0].digest, digest);

    let after = holder_request(&fx, &holder);
    let stored = stored_orbit_act(&after);
    assert_eq!(stored.input, input);
    assert_eq!(stored.digest, digest);
    assert!(stored.input.get("workspace").is_none(), "{stored:?}");

    let created = tasks_titled(&fx, title);
    assert_eq!(created.len(), 1, "{created:?}");
    assert_ne!(created[0], holder);
    assert_eq!(
        task::get_task(fx.runtime.stored(), &created[0])
            .unwrap()
            .title,
        title
    );
    assert_eq!(status(&fx, &holder), TaskStatus::Done);
}

/// An explicit `workspace` that names this checkout is stored unchanged and
/// still applied. It differs from the session selector, so the approved bytes
/// are not rewritten to the session's id.
fn an_explicit_workspace_on_an_act_stays_in_the_stored_input() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    let holder = fx.task("File it here", "dk");
    let checkout = fx
        .runtime
        .base()
        .paths()
        .repo_root
        .to_str()
        .expect("the fixture checkout is utf-8")
        .to_string();
    let partition = fx.runtime.base().logical_workspace_id().unwrap();
    assert_ne!(checkout, partition);
    let title = "Filed with an explicit workspace";
    let input = json!({
        "title": title,
        "description": "The call names this checkout.",
        "complexity": "low",
        "workspace": checkout,
    });
    let raised = raise_acts(&fx, &holder, json!([act("orbit.task.add", input.clone())])).unwrap();
    let before = holder_request(&fx, &holder);
    let digest = stored_orbit_act(&before).digest.clone();

    let answered = approve(&fx, raised["id"].as_str().unwrap()).unwrap();
    let row = &answered
        .resolution
        .as_ref()
        .unwrap()
        .act_apply
        .as_ref()
        .unwrap()
        .rows[0];
    assert_eq!(row.state, DecisionActState::Applied, "{row:?}");
    assert_eq!(row.digest, digest);

    let after = holder_request(&fx, &holder);
    let stored = stored_orbit_act(&after);
    assert_eq!(stored.input, input);
    assert_eq!(stored.input["workspace"], checkout);
    assert_eq!(stored.digest, digest);
    assert_eq!(tasks_titled(&fx, title).len(), 1);
}

/// A call with no workspace on its input and none on its session is refused,
/// and a raise aimed at another workspace or a task this host does not hold
/// is refused before anything is stored.
fn a_task_add_without_any_workspace_and_a_foreign_target_stay_refused() {
    let fx = Fixture::new();
    let holder = fx.task("Withdraw the design", "dk");
    let missing = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.task.add",
        json!({
            "title": "No home",
            "description": "No workspace on the call or the session.",
            "complexity": "low",
        }),
    )
    .unwrap_err();
    assert!(
        missing.to_string().contains("missing `workspace`"),
        "{missing}"
    );
    assert!(tasks_titled(&fx, "No home").is_empty());

    let elsewhere = raise_acts(
        &fx,
        &holder,
        json!([act(
            "orbit.task.add",
            json!({
                "title": "Elsewhere",
                "description": "Not this workspace.",
                "complexity": "low",
                "workspace": "another-workspace",
            }),
        )]),
    )
    .unwrap_err();
    assert!(
        elsewhere
            .to_string()
            .contains("not the one that holds this request"),
        "{elsewhere}"
    );
    assert!(
        task::get_task_decision_requests(&fx.runtime, &holder)
            .unwrap()
            .is_empty()
    );

    let absent = raise_acts(
        &fx,
        &holder,
        json!([act(
            "orbit.task.update",
            json!({"id": "ORB-999999", "status": "rejected"}),
        )]),
    )
    .unwrap_err();
    assert!(
        absent.to_string().contains("is not on this host"),
        "{absent}"
    );
    assert!(tasks_titled(&fx, "Elsewhere").is_empty());
}

crate::scenario_table!(
    mutable_scenarios,
    four_approved_acts_run_in_order_and_complete_the_holder,
    an_approved_task_add_without_workspace_applies_in_the_holding_workspace,
    an_explicit_workspace_on_an_act_stays_in_the_stored_input,
    a_task_add_without_any_workspace_and_a_foreign_target_stay_refused,
    a_target_edited_after_the_raise_supersedes_the_approval,
    a_refused_call_fails_its_row_and_stops_the_acts_after_it,
    a_dashboard_press_approves_only_with_the_operator_session,
    a_raise_refuses_an_act_that_cannot_run_as_written,
    a_raise_rejects_hidden_transport_and_invalid_task_inputs,
    retired_consensus_fields_are_refused_before_any_write,
    a_no_task_single_option_raise_files_holder_adds_leave_it_deduplicates_and_completes,
    unidentified_mcp_session_is_refused_and_session_cap_bounds_open_raises,
    the_table_decides_who_approves_and_the_floor_stays_the_operators,
    refused_act_is_never_marked_recommended,
    raising_same_acts_after_bindings_move_yields_an_approvable_request,
    a_card_shows_only_effects_supported_by_current_records,
);

#[cfg(unix)]
crate::scenario_table!(
    unix_scenarios,
    a_cached_pending_act_reads_unknown_once_its_writer_is_gone,
);
