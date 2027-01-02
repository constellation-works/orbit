//! Resident metrics at the tool boundary: a human write that undoes a
//! resident action recorded in a checkpoint is counted once as a reversal
//! of that action within the reversal window, and an interactive baseline
//! reports the measures it cannot derive as `not_derivable`, never zero.
//! A baseline whose references live in another workspace reads them through
//! their registered owner instead of failing `task_not_found` [ORB-21642].

use chrono::{DateTime, Duration, Utc};
use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::resident::{
    self, ResidentChannelCaller, ResidentControlAction, ResidentControlParams,
};
use orbit_core::app::task;
use orbit_core::app::task::AgentDecisionRaise;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_core::runtime::context::ActorIdentity;
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_store::contract::InvocationInsertParams;
use orbit_types::identity::{RecordActor, RecordActorKind};
use orbit_types::task::{
    AgentDecisionOptionInput, DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest,
    DecisionRiskTier, TaskArtifact, TaskComment, TaskDecision, TaskHistoryEntry, TaskRelation,
    TaskRelationType, TaskStatus, TaskWriteProvenance, TaskWriteSurface,
};
use orbit_types::telemetry::{InvocationTrace, TokenUsage};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::ResidentLiveCycle;
use serde_json::{Value, json};
use std::path::Path;

use crate::resident_cycle::unreadable_record::corrupt_event_log;

const CONFIG: &str = r#"[workflow]
default_crew = "sol"

[crews.sol]
provider = "codex"
model = "test"

[crews.dk]
kind = "human"
description = "Daniel's own work"
"#;

fn heartbeat_digest() -> String {
    format!("sha256:{}", "0".repeat(64))
}

fn runtime_at(root: &Path) -> Run {
    crate::scenarios::require_isolated_mutable_fixture("resident_metrics::runtime_at");
    let global = root.join("home/.orbit");
    let orbit = root.join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    orbit_core::composition::from_roots(&global, &orbit).unwrap()
}

fn open_runtime() -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    (root, runtime)
}

/// Runtime whose writes are attributed to a human, so a control write made
/// through `control_resident` carries the human writer label.
fn open_human() -> (tempfile::TempDir, Run) {
    let (root, runtime) = open_runtime();
    let runtime = orbit_core::runtime::with_actor(runtime, ActorIdentity::human("human:daniel"));
    (root, runtime)
}

fn operator() -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    }
}

fn anthropic_session(
    origin: Option<&str>,
    surface: Option<TaskWriteSurface>,
) -> ToolSessionContext {
    let mut session = operator();
    session.agent_session.provider = Some("anthropic".into());
    session.origin_session_id = origin.map(str::to_string);
    session.write_surface = surface;
    session
}

fn dispatch_tool(
    runtime: &Run,
    tool: &str,
    input: Value,
    entry: ToolEntryPoint,
    session: ToolSessionContext,
) -> Result<Value, orbit_common::OrbitError> {
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime, tool, input, None, None, entry, session,
    )
    .map(|outcome| outcome.value)
}

fn call(runtime: &Run, tool: &str, input: Value) -> Result<Value, String> {
    dispatch_tool(runtime, tool, input, ToolEntryPoint::Mcp, operator())
        .map_err(|error| error.to_string())
}

fn metrics(runtime: &Run, input: Value) -> Value {
    call(runtime, "orbit.resident.metrics", input).unwrap()
}

fn assert_invalid_since(runtime: &Run, case: &str, window: &str) {
    let error = dispatch_tool(
        runtime,
        "orbit.resident.metrics",
        json!({"since": window}),
        ToolEntryPoint::Mcp,
        operator(),
    )
    .unwrap_err();
    let orbit_common::OrbitError::InvalidInput(message) = &error else {
        panic!("{case}: expected invalid input naming {window}, got {error:?}");
    };
    assert!(
        message.contains(window),
        "{case}: expected invalid input naming {window}, got {message}",
    );
}

fn dashboard_update(
    runtime: &Run,
    task_id: &str,
    params: TaskUpdateParams,
) -> Result<orbit_types::task::Task, orbit_common::OrbitError> {
    task::with_task_write_provenance(
        human_write_provenance("human:daniel", Some(TaskWriteSurface::Web)),
        || task::update_task_as_human(runtime, task_id, params, "human:daniel".into()),
    )
}

fn human_write_provenance(by: &str, surface: Option<TaskWriteSurface>) -> TaskWriteProvenance {
    let mut provenance = TaskWriteProvenance::new(surface, None);
    provenance.actor = Some(Box::new(RecordActor::new(RecordActorKind::Human, by)));
    provenance
}

fn write_status(runtime: &Run, task_id: &str, status: TaskStatus) {
    dashboard_update(
        runtime,
        task_id,
        TaskUpdateParams {
            status: Some(status),
            ..Default::default()
        },
    )
    .unwrap();
}

fn write_comment(runtime: &Run, task_id: &str, message: &str) {
    dashboard_update(
        runtime,
        task_id,
        TaskUpdateParams {
            comment: Some(message.into()),
            ..Default::default()
        },
    )
    .unwrap();
}

fn workspace_id(runtime: &Run) -> String {
    runtime.base().workspace_id().unwrap()
}

fn task_id_of(runtime: &Run, params: TaskAddParams) -> String {
    task::add_task(runtime, params).unwrap().id.to_string()
}

fn add_plain(runtime: &Run, title: &str) -> String {
    task_id_of(
        runtime,
        TaskAddParams {
            title: title.into(),
            ..Default::default()
        },
    )
}

fn add_crew(runtime: &Run, title: &str, crew: &str) -> String {
    task_id_of(
        runtime,
        TaskAddParams {
            title: title.into(),
            crew: Some(crew.into()),
            ..Default::default()
        },
    )
}

fn add_resident(runtime: &Run, title: impl Into<String>) -> String {
    task_id_of(
        runtime,
        TaskAddParams {
            title: title.into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
}

fn mandate_document(workspace: &str, goal: &str, exit_criteria: &[&str], watch: Value) -> Value {
    json!({
        "schema": "resident.mandate/v1", "goal": goal, "exit_criteria": exit_criteria,
        "workspaces": [workspace], "watch": watch, "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    })
}

fn scribe_mandate(runtime: &Run, watched: &str) -> Value {
    mandate_document(
        &workspace_id(runtime),
        "Deliver the remaining scribe v2 slices",
        &["Every scribe-v2 task is done or rejected"],
        json!({"tasks": [watched]}),
    )
}

fn install_mandate(runtime: &Run, id: &str, body: Value, tags: Option<Vec<String>>) {
    task::update_task_as_human(
        runtime,
        id,
        TaskUpdateParams {
            tags,
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
}

fn mandate_with_watched(runtime: &Run) -> (String, String) {
    let watched = add_plain(runtime, "leaf slice");
    let id = add_resident(runtime, "[orchestration]: scribe v2 - sol");
    install_mandate(runtime, &id, scribe_mandate(runtime, &watched), None);
    (id, watched)
}

fn mandate_with_human_watched(runtime: &Run, leaf_title: &str) -> (String, String) {
    let watched = add_crew(runtime, leaf_title, "dk");
    let id = add_resident(
        runtime,
        format!("[orchestration]: scribe v2 - {leaf_title}"),
    );
    install_mandate(runtime, &id, scribe_mandate(runtime, &watched), None);
    (id, watched)
}

fn decision_option(label: &str, consequence: &str, recommended: bool) -> AgentDecisionOptionInput {
    AgentDecisionOptionInput {
        label: label.into(),
        consequence: consequence.into(),
        risk_tier: None,
        recommended,
        acts: Vec::new(),
    }
}

fn slice_options() -> Vec<AgentDecisionOptionInput> {
    vec![
        decision_option("Keep the slice", "No change.", false),
        decision_option("Ship the slice", "The slice ships.", true),
    ]
}

fn short_options() -> Vec<AgentDecisionOptionInput> {
    vec![
        decision_option("Keep", "No change.", false),
        decision_option("Ship", "Ships.", true),
    ]
}

fn raise_decision(
    runtime: &Run,
    task_id: impl Into<String>,
    question: impl Into<String>,
    topic: &str,
    options: Vec<AgentDecisionOptionInput>,
) -> DecisionRequest {
    task::raise_agent_decision_request(
        runtime,
        AgentDecisionRaise {
            task_id: task_id.into(),
            question: question.into(),
            options,
            topic: Some(topic.into()),
            filer: "codex".into(),
        },
    )
    .unwrap()
    .request
}

fn decision_answer(id: &str, label: &str, consequence: &str) -> DecisionAnswer {
    DecisionAnswer {
        id: id.into(),
        label: label.into(),
        consequence: consequence.into(),
        risk_tier: DecisionRiskTier::Routine,
        option: None,
        acts: Vec::new(),
    }
}

fn checkpoint_action(key: &str, kind: &str, subject: &str, result: &str) -> Value {
    json!({"key": key, "kind": kind, "subject": subject, "result": result, "ref": null})
}

fn routine_decision(id: &str) -> Value {
    json!({
        "id": id, "summary": "Promote the leaf slice first", "class": "routine", "reversible": true,
        "p_wrong": "low", "rework_units": 1, "precedent": null
    })
}

fn cycle_checkpoint(mandate: &str, cycle: &str, run_id: &str, outcome: &str) -> Value {
    json!({
        "kind": "resident.checkpoint", "schema": 1, "mandate": mandate, "cycle": cycle,
        "run_id": run_id, "crew": "sol", "recovery_of": null,
        "wake": {"reasons": ["heartbeat"], "digest": heartbeat_digest()},
        "authority": {"rights": ["promote"], "observe_only": false, "narrowed_by": null},
        "actions": [], "decisions": [], "requests": [], "notes": "",
        "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
        "continuity": "off", "outcome": outcome, "probe": false
    })
}

fn seal_cycle(runtime: &Run, mandate: &str, cycle: &str, run_id: &str, body: Value) {
    let live = ResidentLiveCycle {
        cycle: cycle.into(),
        run_id: run_id.into(),
        expires_at: Utc::now() + Duration::hours(1),
    };
    resident::set_resident_live_cycle(runtime, mandate, None, Some(&live)).unwrap();
    resident::append_resident_checkpoint(runtime, mandate, body, Some("codex".into()), None)
        .unwrap();
    resident::set_resident_live_cycle(runtime, mandate, Some(cycle), None).unwrap();
}

fn seal_progress(
    runtime: &Run,
    mandate: &str,
    cycle: &str,
    run_id: &str,
    actions: Value,
    decisions: Value,
) {
    let mut body = cycle_checkpoint(mandate, cycle, run_id, "progress");
    body["actions"] = actions;
    body["decisions"] = decisions;
    seal_cycle(runtime, mandate, cycle, run_id, body);
}

fn record_cycle_usage(runtime: &Run, mandate: &str, job_run_id: &str) {
    runtime
        .stored()
        .insert_invocation_trace_record(&InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: job_run_id.into(),
            activity_id: "cycle".into(),
            agent: "codex".into(),
            provider: Some("codex".into()),
            account: None,
            model: Some("gpt-6.1-sol".into()),
            task_ids: vec![mandate.to_string()],
            trace: InvocationTrace {
                usage: TokenUsage {
                    input: 100,
                    cache_read: 30,
                    output: 20,
                    ..TokenUsage::default()
                },
                ..InvocationTrace::default()
            },
        })
        .unwrap();
}

fn mandate_row<'a>(report: &'a Value, task_id: &str) -> &'a Value {
    report["mandates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mandate| mandate["task_id"] == task_id)
        .unwrap_or_else(|| panic!("missing mandate {task_id}: {report}"))
}

fn report_sections(report: &Value) -> [&Value; 2] {
    [&report["mandates"][0], &report["totals"]]
}

fn automate(runtime: &Run, task_id: &str, update: TaskAutomationUpdate) {
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(task_id, update)
        .unwrap();
}

fn append_history(runtime: &Run, task_id: &str, entries: Vec<TaskHistoryEntry>) {
    automate(
        runtime,
        task_id,
        TaskAutomationUpdate {
            append_history: entries,
            ..Default::default()
        },
    );
}

fn seed_comment(runtime: &Run, task_id: &str, at: DateTime<Utc>, by: &str, message: &str) {
    automate(
        runtime,
        task_id,
        TaskAutomationUpdate {
            append_comments: vec![TaskComment {
                actor: None,
                at,
                by: by.into(),
                message: message.into(),
                operation_id: None,
            }],
            ..Default::default()
        },
    );
}

fn append_comment(runtime: &Run, task_id: &str, at: DateTime<Utc>, by: &str, message: &str) {
    task::with_task_write_provenance(
        human_write_provenance(by, Some(TaskWriteSurface::Web)),
        || {
            seed_comment(runtime, task_id, at, by, message);
        },
    );
}

fn noted(at: DateTime<Utc>, by: &str, event: &str, note: impl Into<String>) -> TaskHistoryEntry {
    TaskHistoryEntry::new(at, by, event).with_note(Some(note.into()))
}

fn seed_cycle_grant(runtime: &Run, mandate_id: &str, at: DateTime<Utc>, cycle: &str) {
    let grant = json!({
        "cycle": cycle, "run_id": format!("jrun-{cycle}"), "rights": [],
        "workspaces": [workspace_id(runtime)], "observe_only": true, "narrowed_by": null,
        "recovery_of": null, "digest": heartbeat_digest(), "reasons": ["first_cycle"]
    });
    append_history(
        runtime,
        mandate_id,
        vec![noted(
            at,
            "system",
            "resident_cycle_granted",
            grant.to_string(),
        )],
    );
}

fn seed_stop(runtime: &Run, mandate_id: &str, at: DateTime<Utc>) {
    let control = json!({
        "action": "stop", "state": "ended", "reason": "completed",
        "by": "human:daniel", "human_actor": true
    });
    let mut entry = noted(at, "human:daniel", "resident_control", control.to_string());
    entry.actor = Some(Box::new(RecordActor::new(
        RecordActorKind::Human,
        "human:daniel",
    )));
    append_history(runtime, mandate_id, vec![entry]);
}

/// The entry the clock writes when a mandate deadline passes, inside the
/// mandate's active span.
fn seed_clock_stop(runtime: &Run, mandate_id: &str, at: DateTime<Utc>) {
    let control = json!({
        "action": "stop", "state": "ended",
        "reason": "deadline: the mandate deadline has passed", "by": "system"
    });
    append_history(
        runtime,
        mandate_id,
        vec![noted(at, "system", "resident_control", control.to_string())],
    );
}

fn seed_agent_decision_request(
    runtime: &Run,
    task_id: &str,
    raised_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    question: &str,
) -> DecisionRequest {
    let task = task::get_task(runtime.stored(), task_id).unwrap();
    let mut request = DecisionRequest::new(
        task_id.to_string(),
        DecisionGate::AgentRequest,
        vec![
            decision_answer("opt-1", "Keep", "No change."),
            decision_answer("opt-2", "Ship", "Ships."),
        ],
        DecisionBinding::TaskRevision {
            revision: task.spec_digest(),
            status: task.status,
            candidate: None,
        },
        "agent_request".into(),
        raised_at,
    );
    request.recommended = Some("opt-2".into());
    request.summary = Some(question.into());
    request.expires_at = expires_at;
    let mut entry = request.history_entry("codex");
    entry.at = raised_at;
    append_history(runtime, task_id, vec![entry]);
    request
}

fn write_control(runtime: &Run, task_id: &str, action: ResidentControlAction, reason: &str) {
    resident::control_resident(
        runtime,
        &ResidentChannelCaller::default(),
        ResidentControlParams {
            task_id: task_id.into(),
            action,
            reason: reason.into(),
            status_request: false,
            by_session: None,
        },
    )
    .unwrap();
}

fn comment_and_request(
    runtime: &Run,
    task_id: &str,
    at: DateTime<Utc>,
    message: &str,
    question: &str,
    expires_at: DateTime<Utc>,
) -> DecisionRequest {
    append_comment(runtime, task_id, at, "human:daniel", message);
    seed_agent_decision_request(runtime, task_id, at, expires_at, question)
}

/// Post a human relay that names `reverses` on mandate `id`.
fn relay_reversal(runtime: &Run, id: &str, reverses: &str) {
    let answer = json!({
        "kind": "resident.answer", "schema": 1, "mandate": id, "request_id": null,
        "reverses": reverses, "quote": "undo that",
        "source": {
            "human": "daniel", "via": "cli", "session": null, "said_at": Utc::now().to_rfc3339()
        },
        "relayed_by": null
    });
    task::update_task_as_human(
        runtime,
        id,
        TaskUpdateParams {
            comment: Some(answer.to_string()),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
}

fn recovery_repeats_respect_report_window_and_ledger_evidence() {
    for (dead_has_action, result, expected) in
        [(true, "ok", 1), (false, "ok", 1), (true, "already_done", 0)]
    {
        let (_root, runtime) = open_runtime();
        let (id, watched) = mandate_with_watched(&runtime);
        let now = Utc::now();
        let dead_at = now - Duration::hours(3);
        let recovery_at = now - Duration::hours(2);
        seed_cycle_grant(&runtime, &id, now - Duration::hours(4), "rcy-dead");
        let action_key = format!("resident:{id}:rcy-dead:1");
        let record = |cycle: &str,
                      recovery_of: Option<&str>,
                      actions: Vec<Value>,
                      outcome: &str,
                      at: DateTime<Utc>| {
            let mut body = cycle_checkpoint(&id, cycle, &format!("jrun-{cycle}"), outcome);
            body["recovery_of"] = json!(recovery_of);
            body["actions"] = Value::Array(actions);
            body["error"] = json!("cycle stopped");
            seed_comment(&runtime, &id, at, "system", &body.to_string());
        };
        let dead_actions = if dead_has_action {
            vec![checkpoint_action(&action_key, "promote", &watched, "ok")]
        } else {
            vec![]
        };
        record("rcy-dead", None, dead_actions, "incomplete", dead_at);
        record(
            "rcy-recovery",
            Some("rcy-dead"),
            vec![checkpoint_action(&action_key, "promote", &watched, result)],
            "progress",
            recovery_at,
        );
        for (since, count) in [
            (now - Duration::hours(4), expected),
            (now - Duration::minutes(150), expected),
            (now - Duration::hours(1), 0),
        ] {
            let report = metrics(&runtime, json!({"since": since.to_rfc3339()}));
            let detail = format!(
                "dead_has_action={dead_has_action}, result={result}, since={since}: {report}"
            );
            for section in report_sections(&report) {
                assert_eq!(section["recovery"]["repeated_actions"], count, "{detail}");
            }
        }
    }
}

/// An action can name a task no watch or reference covers. A failed read of
/// that task's history is an error, not an action nobody reversed.
fn an_unreadable_action_subject_is_not_counted_as_unreversed() {
    let (_root, runtime) = open_runtime();
    let (id, _) = mandate_with_watched(&runtime);
    let subject = add_plain(&runtime, "subject of a notice action");
    let key = format!("resident:{id}:rcy-live:1");
    seal_progress(
        &runtime,
        &id,
        "rcy-live",
        "jrun-live",
        json!([checkpoint_action(&key, "notice.close", &subject, "ok")]),
        json!([]),
    );
    metrics(&runtime, json!({"since": "1d"}));

    corrupt_event_log(&runtime, &subject);

    call(&runtime, "orbit.resident.metrics", json!({"since": "1d"}))
        .expect_err("an unreadable subject history fails the report");
}

fn human_write_undoes_checkpoint_action_once() {
    let (_root, runtime) = open_runtime();
    let (id, watched) = mandate_with_watched(&runtime);
    // The resident promoted the watched task; the checkpoint records it.
    write_status(&runtime, &watched, TaskStatus::Backlog);
    let key = format!("resident:{id}:rcy-live:1");
    seal_progress(
        &runtime,
        &id,
        "rcy-live",
        "jrun-live",
        json!([checkpoint_action(&key, "promote", &watched, "ok")]),
        json!([routine_decision("d1")]),
    );
    record_cycle_usage(&runtime, &id, "jrun-live");

    let before = metrics(&runtime, json!({"mandate": id}));
    let usage = &before["mandates"][0]["usage"];
    assert_eq!(usage["progress"]["input_tokens"], 100, "{before}");
    assert_eq!(usage["total"]["output_tokens"], 20, "{before}");
    assert_eq!(usage["cycles"][0]["cache_read_tokens"], 30, "{before}");
    assert!(usage["progress"]["cost_usd"].as_f64().is_some(), "{before}");
    assert!(usage["idle"]["input_tokens"].is_null(), "{before}");
    assert_eq!(
        before["totals"]["usage"]["total"]["input_tokens"], 100,
        "{before}"
    );
    assert_eq!(before["mandates"][0]["reversals"]["total"], 2, "{before}");
    assert_eq!(
        before["mandates"][0]["reversals"]["reversed"], 0,
        "{before}"
    );
    assert_eq!(before["mandates"][0]["reversals"]["rate"], 0.0, "{before}");

    seal_cycle(
        &runtime,
        &id,
        "rcy-idle",
        "jrun-idle",
        cycle_checkpoint(&id, "rcy-idle", "jrun-idle", "idle"),
    );
    let mixed = metrics(&runtime, json!({"mandate": id}));
    let mixed_usage = &mixed["mandates"][0]["usage"];
    assert_eq!(mixed_usage["progress"]["input_tokens"], 100, "{mixed}");
    assert_eq!(mixed_usage["idle"]["cycles"], 1, "{mixed}");
    assert!(mixed_usage["idle"]["input_tokens"].is_null(), "{mixed}");
    assert!(mixed_usage["total"]["input_tokens"].is_null(), "{mixed}");
    assert!(mixed_usage["total"]["cost_usd"].is_null(), "{mixed}");

    // Two human writes undo the same recorded action: a status write back
    // to `proposed`, and a relay naming the action key. Counted once.
    write_status(&runtime, &watched, TaskStatus::Proposed);
    let status_reversal = metrics(&runtime, json!({"mandate": id}));
    assert_eq!(
        status_reversal["mandates"][0]["reversals"]["reversed"], 1,
        "{status_reversal}"
    );
    relay_reversal(&runtime, &id, &key);

    let after = metrics(&runtime, json!({"mandate": id}));
    let reversals = &after["mandates"][0]["reversals"];
    assert_eq!(reversals["total"], 2, "{after}");
    assert_eq!(
        reversals["reversed"], 1,
        "one reversal, counted once: {after}"
    );
    assert_eq!(reversals["rate"], 0.5, "{after}");
    assert_eq!(
        after["mandates"][0]["recovery"]["repeated_actions"], 0,
        "{after}"
    );
}

/// With no human status write on the subject, only a relay's `reverses`
/// counts a reversal: one naming the action key reverses the action, one
/// naming the decision id reverses the decision.
fn relay_reverses_an_action_and_a_decision_without_a_status_write() {
    let (_root, runtime) = open_runtime();
    let (id, watched) = mandate_with_watched(&runtime);
    let key = format!("resident:{id}:rcy-relay:1");
    seal_progress(
        &runtime,
        &id,
        "rcy-relay",
        "jrun-relay",
        json!([checkpoint_action(&key, "promote", &watched, "ok")]),
        json!([routine_decision("d1")]),
    );

    let before = metrics(&runtime, json!({"mandate": id}));
    let reversals = &before["mandates"][0]["reversals"];
    assert_eq!(reversals["total"], 2, "{before}");
    assert_eq!(reversals["reversed"], 0, "{before}");

    // A relay naming an unknown key reverses nothing.
    relay_reversal(&runtime, &id, "resident:unknown:rcy-relay:9");
    let unrelated = metrics(&runtime, json!({"mandate": id}));
    assert_eq!(
        unrelated["mandates"][0]["reversals"]["reversed"], 0,
        "{unrelated}"
    );

    relay_reversal(&runtime, &id, &key);
    let action = metrics(&runtime, json!({"mandate": id}));
    let reversals = &action["mandates"][0]["reversals"];
    assert_eq!(reversals["reversed"], 1, "{action}");
    assert_eq!(reversals["reversed_subjects"], json!([key]), "{action}");

    relay_reversal(&runtime, &id, "d1");
    let decision = metrics(&runtime, json!({"mandate": id}));
    let reversals = &decision["mandates"][0]["reversals"];
    assert_eq!(reversals["total"], 2, "{decision}");
    assert_eq!(reversals["reversed"], 2, "{decision}");
    assert_eq!(reversals["rate"], 1.0, "{decision}");
    assert_eq!(
        reversals["reversed_subjects"],
        json!(["d1", key]),
        "{decision}"
    );
}

fn baseline_marks_underivable_measures_not_derivable() {
    let (_root, runtime) = open_runtime();
    let baseline = add_plain(&runtime, "[orchestration]: interactive scribe v2");
    write_comment(
        &runtime,
        &baseline,
        "steering: hold the schema slice until Monday",
    );

    let report = metrics(&runtime, json!({"baseline": baseline}));
    let baseline_report = &report["baseline"];
    assert_eq!(baseline_report["task_id"], baseline, "{report}");
    assert_eq!(baseline_report["reversals"], "not_derivable", "{report}");
    assert_eq!(
        baseline_report["reversal_rate"], "not_derivable",
        "{report}"
    );
    assert_eq!(baseline_report["recovery"], "not_derivable", "{report}");
    assert_eq!(
        baseline_report["recovery_cost"], "not_derivable",
        "{report}"
    );
    // Interventions are derivable from the interactive task's history.
    assert!(
        baseline_report["interventions"]["count"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "{report}"
    );
    assert_eq!(baseline_report["escalations"]["count"], 0, "{report}");
}

fn closed_interactive_baseline_bounds_related_task_events_to_active_span() {
    let (_root, runtime) = open_runtime();
    let related = task::add_task(
        &runtime,
        TaskAddParams {
            title: "interactive baseline related task".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let related_id = related.id.to_string();
    let baseline = task::add_task(
        &runtime,
        TaskAddParams {
            title: "closed interactive baseline".into(),
            relations: vec![TaskRelation {
                relation_type: TaskRelationType::RelatedTo,
                target: related.id,
                regression: None,
            }],
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    let baseline_id = baseline.id.to_string();

    // The related task records events on both sides of the baseline's active
    // span, plus matching events while the baseline is active.
    let before = baseline.created_at - Duration::seconds(1);
    comment_and_request(
        &runtime,
        &related_id,
        before,
        "before baseline",
        "Before the baseline started?",
        before + Duration::days(3),
    );
    let inside = Utc::now();
    let inside_request = comment_and_request(
        &runtime,
        &related_id,
        inside,
        "inside baseline span",
        "During the baseline?",
        inside + Duration::days(3),
    );
    automate(
        &runtime,
        &baseline_id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Review),
            ..Default::default()
        },
    );
    let closed_at = task::get_task_history(runtime.stored(), &baseline_id)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| entry.to_status == Some(TaskStatus::Review))
        .unwrap()
        .at;
    let after = Utc::now();
    assert!(
        after > closed_at,
        "post-close event must follow {closed_at}"
    );
    comment_and_request(
        &runtime,
        &related_id,
        after,
        "after baseline review",
        "After the baseline closed?",
        after + Duration::days(3),
    );

    let report = metrics(&runtime, json!({"baseline": baseline_id, "since": "21d"}));
    let baseline_report = &report["baseline"];
    assert_eq!(baseline_report["active_days"], 1.0, "{report}");
    assert_eq!(baseline_report["interventions"]["count"], 1, "{report}");
    assert_eq!(
        baseline_report["interventions"]["items"][0]["task_id"], related_id,
        "{report}"
    );
    assert_eq!(
        baseline_report["interventions"]["items"][0]["at"],
        json!(inside),
        "{report}"
    );
    assert_eq!(
        baseline_report["interventions"]["per_mandate_day"], 1.0,
        "{report}"
    );
    assert_eq!(baseline_report["escalations"]["count"], 1, "{report}");
    assert_eq!(
        baseline_report["escalations"]["requests"],
        json!([inside_request.id]),
        "{report}"
    );
    assert_eq!(
        baseline_report["escalations"]["per_mandate_day"], 1.0,
        "{report}"
    );
}

fn task_creation_is_not_an_intervention_but_later_status_changes_are() {
    let (_root, runtime) = open_runtime();
    let (id, watched) = mandate_with_watched(&runtime);
    let before = metrics(&runtime, json!({"mandate": id}));
    let interventions = &before["mandates"][0]["interventions"];
    assert_eq!(interventions["count"], 0, "{before}");
    assert_eq!(
        interventions["items"].as_array().unwrap().len(),
        0,
        "{before}"
    );

    write_status(&runtime, &watched, TaskStatus::Backlog);
    let after = metrics(&runtime, json!({"mandate": id}));
    let items = after["mandates"][0]["interventions"]["items"]
        .as_array()
        .unwrap();
    assert_eq!(items.len(), 1, "{after}");
    assert_eq!(items[0]["task_id"], watched, "{after}");
    assert_eq!(items[0]["kind"], "status_change", "{after}");
}

fn totals_divide_per_mandate_day_by_summed_active_days() {
    let (_root, runtime) = open_runtime();
    let (_id_a, watched_a) = mandate_with_human_watched(&runtime, "leaf alpha");
    let (_id_b, watched_b) = mandate_with_human_watched(&runtime, "leaf beta");
    // One human intervention per mandate: a steering comment on its watched task.
    for (watched, note) in [
        (watched_a.as_str(), "steering: hold the alpha slice"),
        (watched_b.as_str(), "steering: hold the beta slice"),
    ] {
        write_comment(&runtime, watched, note);
    }
    // One resident escalation per mandate: an agent-raised decision on its
    // human-crew watched task, which the mandate's watch covers.
    for (index, watched) in [watched_a, watched_b].iter().enumerate() {
        raise_decision(
            &runtime,
            watched,
            format!("Which slice ships next for totals {index}?"),
            "totals/check",
            slice_options(),
        );
    }

    let report = metrics(&runtime, json!({}));
    let mandates = report["mandates"].as_array().unwrap();
    assert_eq!(mandates.len(), 2, "{report}");
    for mandate in mandates {
        assert_eq!(mandate["escalations"]["count"], 1, "{report}");
        assert!(
            mandate["interventions"]["count"].as_u64().unwrap_or(0) >= 1,
            "each mandate records its steering comment: {report}",
        );
    }
    let summed_active_days: f64 = mandates
        .iter()
        .map(|mandate| mandate["active_days"].as_f64().unwrap())
        .sum();
    assert!(
        summed_active_days > 0.0,
        "mandates carry active days: {report}"
    );
    let window_days = report["window"]["days"].as_f64().unwrap();
    assert!(window_days > 0.0, "{report}");
    // The calendar window spans all mandates at once, so with two active
    // mandates it exceeds the summed mandate-days and separates the two
    // denominators.
    assert!(
        (window_days - summed_active_days).abs() > 1e-9,
        "window days ({window_days}) and summed mandate-days ({summed_active_days}) must differ to separate the rates: {report}",
    );
    let totals = &report["totals"];
    let total_interventions = totals["interventions"]["count"].as_u64().unwrap();
    let total_escalations = totals["escalations"]["count"].as_u64().unwrap();
    let summed_interventions: u64 = mandates
        .iter()
        .map(|mandate| mandate["interventions"]["count"].as_u64().unwrap())
        .sum();
    assert_eq!(total_interventions, summed_interventions, "{report}");
    assert_eq!(total_escalations, 2, "{report}");
    let expected_interventions_per_mandate_day = total_interventions as f64 / summed_active_days;
    let expected_escalations_per_mandate_day = total_escalations as f64 / summed_active_days;
    let expected_per_human_day = total_escalations as f64 / window_days;
    for (pointer, value, expected) in [
        (
            "totals interventions per_mandate_day",
            &totals["interventions"]["per_mandate_day"],
            expected_interventions_per_mandate_day,
        ),
        (
            "totals escalations per_mandate_day",
            &totals["escalations"]["per_mandate_day"],
            expected_escalations_per_mandate_day,
        ),
    ] {
        let actual = value.as_f64().unwrap();
        assert!(
            (actual - expected).abs() < 1e-9,
            "{pointer} is total count over summed mandate active days ({summed_active_days}): got {actual}, want {expected}: {report}",
        );
    }
    let actual_per_human_day = totals["escalations"]["per_human_day"].as_f64().unwrap();
    assert!(
        (actual_per_human_day - expected_per_human_day).abs() < 1e-9,
        "totals escalations per_human_day stays total count over window days ({window_days}): got {actual_per_human_day}, want {expected_per_human_day}: {report}",
    );
}

fn invalid_and_day_windows_at_tool_boundary() {
    let (_root, runtime) = open_runtime();
    for window in ["999999999999d", "99999999d", "-5d"] {
        assert_invalid_since(&runtime, "invalid_and_day_windows_at_tool_boundary", window);
    }
    let report = metrics(&runtime, json!({"since": "7days"}));
    assert_eq!(report["window"]["days"], 7.0);
}

/// `since` strips one plural `s` only from a long unit name, so a non-plural
/// suffix such as `5ms` is refused rather than read as `5m`, while each long
/// plural keeps its window.
fn since_plural_suffix_accepts_long_units_and_refuses_other_s_suffixes() {
    let (_root, runtime) = open_runtime();
    for window in ["5ms", "2hs", "3dss"] {
        assert_invalid_since(
            &runtime,
            "since_plural_suffix_accepts_long_units_and_refuses_other_s_suffixes",
            window,
        );
    }
    for (window, seconds) in [
        ("7d", 7 * 86_400),
        ("24h", 86_400),
        ("30mins", 30 * 60),
        ("24hours", 24 * 3_600),
        ("7days", 7 * 86_400),
        ("2weeks", 14 * 86_400),
    ] {
        let report = metrics(&runtime, json!({"since": window}));
        let start: DateTime<Utc> =
            serde_json::from_value(report["window"]["start"].clone()).unwrap();
        let end: DateTime<Utc> = serde_json::from_value(report["window"]["end"].clone()).unwrap();
        assert_eq!((end - start).num_seconds(), seconds, "{window}: {report}");
    }
}

fn notice_checkpoint_references_are_filtered_without_hiding_bad_task_ids() {
    let (_root, runtime) = open_runtime();
    let malformed_watch = "not-a-task-in-watch";
    let missing_watch = "ORB-99999999992";
    let mandate_id = add_resident(&runtime, "[orchestration]: notice reference filtering");
    install_mandate(
        &runtime,
        &mandate_id,
        mandate_document(
            &workspace_id(&runtime),
            "Keep notice references out of task metrics",
            &["Notice actions do not create unreachable task references"],
            json!({"tasks": [malformed_watch, missing_watch]}),
        ),
        None,
    );
    let cycle = "rcy-notice-references";
    let warn_key = format!(
        "{}warn:pr-412",
        orbit_types::record::resident_notice_key_prefix(&mandate_id),
    );
    let blocked_task = add_plain(&runtime, "[orchestration]: blocked escalation target");
    // A standing warn names its notice dedupe key; a warn-escalation of a
    // blocked task names that task instead.
    let actions = [
        ("notice.close", "ntc_action_kind".to_string()),
        ("promote", "ntc_action_subject".to_string()),
        ("promote", "not-a-task-in-action".to_string()),
        ("promote", "ORB-99999999991".to_string()),
        ("warn", warn_key.clone()),
        ("warn-covered", warn_key.clone()),
        ("warn-escalation", warn_key),
        ("warn-escalation", blocked_task.clone()),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (kind, subject))| {
        checkpoint_action(
            &format!("resident:{mandate_id}:{cycle}:{}", index + 1),
            kind,
            &subject,
            "ok",
        )
    })
    .collect::<Vec<_>>();
    seal_progress(
        &runtime,
        &mandate_id,
        cycle,
        "jrun-notice-references",
        Value::Array(actions),
        json!([]),
    );
    // The blocked task resolves as a real reference: a human comment on it
    // counts as an intervention only while the escalation keeps it watched.
    append_comment(
        &runtime,
        &blocked_task,
        Utc::now(),
        "human:daniel",
        "Unblocked by hand.",
    );

    let digest = call(&runtime, "orbit.resident.digest", json!({"since": "1d"})).unwrap();
    let unreachable = digest["metrics"]["references"]["unreachable"]
        .as_array()
        .unwrap();
    assert_eq!(unreachable.len(), 4, "{digest}");
    for (task_id, reason) in [
        ("not-a-task-in-action", "invalid_id"),
        ("ORB-99999999991", "missing"),
        (malformed_watch, "invalid_id"),
        (missing_watch, "missing"),
    ] {
        assert!(
            unreachable.iter().any(|reference| {
                reference["task_id"] == task_id && reference["reason"] == reason
            }),
            "expected {task_id} to remain unreachable with reason {reason}: {digest}",
        );
    }
    assert!(
        unreachable.iter().all(|reference| {
            reference["task_id"].as_str().is_none_or(|task_id| {
                !task_id.starts_with("ntc_") && !task_id.starts_with("resident:")
            })
        }),
        "notice action kinds and standing-warn notice keys do not create task references: {digest}",
    );
    let interventions = digest["metrics"]["interventions"]["items"]
        .as_array()
        .unwrap();
    assert!(
        interventions
            .iter()
            .any(|item| item["task_id"] == blocked_task.as_str()),
        "the blocked-task escalation still resolves its real task: {digest}",
    );
}

/// [ORB-21642] An orchestration baseline lives in one workspace while its
/// work lives in owning workspaces. A related task registered in another
/// workspace on this machine used to fail the whole report with
/// `task_not_found`; it is now read through its registered owner, and its
/// human writes and agent-raised requests count.
fn baseline_reads_references_in_another_workspace() {
    let (root, runtime) = open_runtime();
    let foreign_orbit = root.path().join("foreign/.orbit");
    std::fs::create_dir_all(&foreign_orbit).unwrap();
    std::fs::write(foreign_orbit.join("config.toml"), CONFIG).unwrap();
    let foreign =
        orbit_core::composition::from_roots(&root.path().join("home/.orbit"), &foreign_orbit)
            .unwrap();
    let foreign_task = task::add_task(
        &foreign,
        TaskAddParams {
            title: "owning-workspace slice".into(),
            crew: Some("dk".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let foreign_id = foreign_task.id;
    assert!(
        task::get_task(runtime.stored(), &foreign_id.to_string()).is_err(),
        "the fixture task must live outside the baseline's workspace",
    );
    let baseline = task::add_task(
        &runtime,
        TaskAddParams {
            title: "[orchestration]: interactive cross-workspace".into(),
            relations: vec![TaskRelation {
                relation_type: TaskRelationType::RelatedTo,
                target: foreign_id.clone(),
                regression: None,
            }],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    // A human status write and an agent-raised decision request, both in
    // the owning workspace and after the baseline began.
    write_status(&foreign, &foreign_id.to_string(), TaskStatus::Backlog);
    raise_decision(
        &foreign,
        foreign_id.to_string(),
        "Which slice ships next across workspaces?",
        "baseline/cross-workspace",
        slice_options(),
    );

    let report = call(
        &runtime,
        "orbit.resident.metrics",
        json!({"baseline": baseline}),
    )
    .expect("a baseline with a cross-workspace reference reports instead of task_not_found");
    let baseline_report = &report["baseline"];
    assert_eq!(baseline_report["task_id"], baseline, "{report}");
    let foreign_refs = baseline_report["references"]["foreign"].as_array().unwrap();
    assert_eq!(foreign_refs.len(), 1, "{report}");
    assert_eq!(
        foreign_refs[0]["task_id"],
        foreign_id.to_string(),
        "{report}"
    );
    assert_eq!(
        baseline_report["references"]["unreachable"],
        json!([]),
        "{report}"
    );
    let items = baseline_report["interventions"]["items"]
        .as_array()
        .unwrap();
    let foreign_key = foreign_id.to_string();
    assert!(
        items.iter().any(|item| {
            item["task_id"] == foreign_key.as_str() && item["kind"] == "status_change"
        }),
        "the owning workspace's human status write counts: {report}",
    );
    assert_eq!(
        baseline_report["escalations"]["count"], 1,
        "the owning workspace's agent-raised request counts: {report}",
    );
}

fn tag_without_mandate_artifact_is_excluded_from_mandates_and_totals() {
    let (_root, runtime) = open_runtime();
    let (real_id, watched) = mandate_with_watched(&runtime);
    write_comment(&runtime, &watched, "steering: real mandate intervention");
    // A bug task tagged `resident` without a `resident/mandate.json` artifact,
    // plus its own human comment that must not leak into totals.
    let tag_only = add_resident(&runtime, "resident bug task without mandate artifact");
    write_comment(&runtime, &tag_only, "unrelated bug note");

    let report = metrics(&runtime, json!({}));
    let mandates = report["mandates"].as_array().unwrap();
    assert_eq!(mandates.len(), 1, "{report}");
    assert_eq!(mandates[0]["task_id"], real_id, "{report}");
    assert_eq!(report["totals"]["interventions"]["count"], 1, "{report}");
}

fn ended_mandate_bounds_active_days_by_its_end() {
    let (_root, runtime) = open_runtime();
    let now = Utc::now();
    // 2-day ended mandate inside a 21-day window: activated 10d ago, stopped 8d ago.
    let (two_day_id, _) = mandate_with_watched(&runtime);
    seed_cycle_grant(&runtime, &two_day_id, now - Duration::days(10), "rcy-2d");
    seed_stop(&runtime, &two_day_id, now - Duration::days(8));

    // 9-hour ended mandate inside a 21-day window: activated 10d ago, ended by
    // deadline 9h later.
    let short_id = add_resident(&runtime, "short 9h mandate");
    let deadline = now - Duration::days(10) + Duration::hours(9);
    let mut body = mandate_document(
        &workspace_id(&runtime),
        "Short mandate",
        &["Done"],
        json!({}),
    );
    body["deadline"] = json!(deadline);
    install_mandate(&runtime, &short_id, body, None);
    seed_cycle_grant(&runtime, &short_id, now - Duration::days(10), "rcy-9h");

    // Assignment closed via Review 6d ago (activated 8d ago -> 2 active days).
    let (closed_id, _) = mandate_with_watched(&runtime);
    seed_cycle_grant(&runtime, &closed_id, now - Duration::days(8), "rcy-rev");
    let review_at = now - Duration::days(6);
    automate(
        &runtime,
        &closed_id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Review),
            append_history: vec![
                TaskHistoryEntry::new(review_at, "system", "updated")
                    .with_status_change(Some(TaskStatus::InProgress), Some(TaskStatus::Review)),
            ],
            ..Default::default()
        },
    );

    // Mandate that ended before the 21d window started (30d ago -> 25d ago):
    // must be omitted from the unfiltered 21d report.
    let (old_id, _) = mandate_with_watched(&runtime);
    seed_cycle_grant(&runtime, &old_id, now - Duration::days(30), "rcy-old");
    seed_stop(&runtime, &old_id, now - Duration::days(25));

    let report = metrics(&runtime, json!({"since": "21d"}));
    assert_eq!(report["window"]["days"], 21.0, "{report}");
    let mandates = report["mandates"].as_array().unwrap();
    assert_eq!(mandates.len(), 3, "{report}");
    let active_for = |id: &str| mandate_row(&report, id)["active_days"].as_f64().unwrap();
    assert_eq!(active_for(&two_day_id), 2.0, "{report}");
    assert_eq!(active_for(&short_id), 1.0, "{report}");
    assert_eq!(active_for(&closed_id), 2.0, "{report}");
}

fn interventions_and_escalations_outside_active_span_are_excluded() {
    let (_root, runtime) = open_human();
    let now = Utc::now();
    let (mandate_id, watched) = mandate_with_human_watched(&runtime, "span leaf");
    let activated = now - Duration::days(10);
    let ended = now - Duration::days(8);
    seed_cycle_grant(&runtime, &mandate_id, activated, "rcy-span");
    seed_stop(&runtime, &mandate_id, ended);

    let before = activated - Duration::hours(12);
    comment_and_request(
        &runtime,
        &watched,
        before,
        "before activation",
        "Before activation?",
        before + Duration::days(3),
    );
    let inside = activated + Duration::hours(12);
    let inside_req = comment_and_request(
        &runtime,
        &watched,
        inside,
        "inside span",
        "Inside span?",
        now + Duration::days(3),
    );
    let after = ended + Duration::hours(12);
    comment_and_request(
        &runtime,
        &watched,
        after,
        "after end",
        "After end?",
        after + Duration::days(3),
    );

    // Also verify real-time stop edge via `control_resident`.
    let (live_id, live_watched) = mandate_with_human_watched(&runtime, "live stop");
    write_comment(&runtime, &live_watched, "in live span");
    write_control(&runtime, &live_id, ResidentControlAction::Stop, "done");
    write_comment(&runtime, &live_watched, "after control stop");

    let report = metrics(&runtime, json!({"since": "21d"}));
    let backdated = mandate_row(&report, &mandate_id);
    // The in-span comment, then the human stop that ends the span at its
    // boundary [ORB-26011].
    assert_eq!(backdated["interventions"]["count"], 2, "{backdated}");
    assert_eq!(
        backdated["interventions"]["items"][0]["at"],
        json!(inside),
        "{backdated}"
    );
    assert_eq!(
        backdated["interventions"]["items"][1]["at"],
        json!(ended),
        "{backdated}"
    );
    assert_eq!(backdated["escalations"]["count"], 1, "{backdated}");
    assert_eq!(
        backdated["escalations"]["requests"],
        json!([inside_req.id]),
        "{backdated}"
    );

    // The in-span human comment and the human stop: two interventions. The
    // stop itself was once dropped because it is a `resident_` event
    // [ORB-26011].
    let live = mandate_row(&report, &live_id);
    assert_eq!(live["interventions"]["count"], 2, "{live}");
}

/// [ORB-26011] A human stop or takeover written through `control_resident`
/// is one manual intervention on its mandate. A human wake is not one, and
/// neither is a stop the clock writes as `system`.
fn human_stop_and_takeover_count_once_while_wake_and_system_stop_do_not() {
    let (_root, runtime) = open_human();
    let (stopped, _) = mandate_with_human_watched(&runtime, "stop leaf");
    let (taken_over, _) = mandate_with_human_watched(&runtime, "takeover leaf");
    let (clock_ended, _) = mandate_with_human_watched(&runtime, "clock leaf");
    write_control(
        &runtime,
        &stopped,
        ResidentControlAction::Wake,
        "manual check",
    );
    write_control(
        &runtime,
        &stopped,
        ResidentControlAction::Stop,
        "manual check",
    );
    write_control(
        &runtime,
        &taken_over,
        ResidentControlAction::Takeover,
        "manual check",
    );
    seed_clock_stop(&runtime, &clock_ended, Utc::now());

    let report = metrics(&runtime, json!({"since": "7d"}));
    let interventions = |task_id: &str| mandate_row(&report, task_id)["interventions"].clone();
    let stop = interventions(&stopped);
    assert_eq!(stop["count"], 1, "{stop}");
    assert_eq!(stop["items"][0]["kind"], "stop", "{stop}");
    let takeover = interventions(&taken_over);
    assert_eq!(takeover["count"], 1, "{takeover}");
    assert_eq!(takeover["items"][0]["kind"], "takeover", "{takeover}");
    let clock = interventions(&clock_ended);
    assert_eq!(clock["count"], 0, "{clock}");
}

/// [ORB-26038] A custom human process actor label is counted from its
/// explicitly typed control record, while agent and system controls remain
/// excluded from the public metrics report.
fn custom_human_actor_control_counts_but_agent_and_system_controls_do_not() {
    let (_root, runtime) = open_runtime();
    let (custom_human, _) = mandate_with_human_watched(&runtime, "custom human actor leaf");
    let (agent, _) = mandate_with_human_watched(&runtime, "agent actor leaf");
    let (system, _) = mandate_with_human_watched(&runtime, "system actor leaf");

    let custom_human_runtime =
        orbit_core::runtime::with_actor(runtime.clone(), ActorIdentity::human("alice"));
    write_control(
        &custom_human_runtime,
        &custom_human,
        ResidentControlAction::Stop,
        "manual check",
    );
    let agent_runtime =
        orbit_core::runtime::with_actor(runtime.clone(), ActorIdentity::agent("codex"));
    call(
        &agent_runtime,
        "orbit.resident.control",
        json!({
            "task_id": agent, "action": "takeover", "reason": "agent takeover"
        }),
    )
    .unwrap();
    seed_clock_stop(&runtime, &system, Utc::now());

    let report = metrics(&runtime, json!({"since": "7d"}));
    let interventions = |task_id: &str| mandate_row(&report, task_id)["interventions"].clone();
    let custom_human_interventions = interventions(&custom_human);
    assert_eq!(custom_human_interventions["count"], 1, "{report}");
    assert_eq!(
        custom_human_interventions["items"][0]["kind"], "stop",
        "{report}"
    );
    assert_eq!(interventions(&agent)["count"], 0, "{report}");
    assert_eq!(interventions(&system)["count"], 0, "{report}");
}

fn standalone_request_holder_is_resolved_without_counting_other_requests() {
    let (_root, runtime) = open_runtime();
    let (mandate, _) = mandate_with_watched(&runtime);
    let holder = add_plain(&runtime, "unrelated request holder");
    let now = Utc::now();
    seed_cycle_grant(&runtime, &mandate, now - Duration::days(3), "rcy-request");
    let old = seed_agent_decision_request(
        &runtime,
        &holder,
        now - Duration::days(2),
        now + Duration::days(1),
        "Outside window",
    );
    let unrelated = seed_agent_decision_request(
        &runtime,
        &holder,
        now - Duration::hours(2),
        now + Duration::days(1),
        "Unrelated",
    );
    let selected =
        seed_agent_decision_request(&runtime, &holder, now, now + Duration::days(1), "Selected");
    let record = |task: &str, decision: &str| {
        json!({
            "kind": "resident.request", "schema": 1, "mandate": mandate, "cycle": "rcy-request",
            "id": "q1", "decision_request": decision, "task": task, "class": "architecture",
            "question": "Which schema?", "recommended": "a", "blocking": false, "blocks": []
        })
    };
    for (index, (task, decision)) in [
        (holder.as_str(), old.id.as_str()),
        (holder.as_str(), selected.id.as_str()),
        ("ORB-99999", "missing"),
    ]
    .into_iter()
    .enumerate()
    {
        seed_comment(
            &runtime,
            &mandate,
            now + Duration::seconds(index as i64),
            "system",
            &record(task, decision).to_string(),
        );
    }
    let assert_report = |report: &Value| {
        for section in report_sections(report) {
            let escalations = &section["escalations"];
            assert_eq!(escalations["count"], 1, "{report}");
            assert_eq!(escalations["open"], 1, "{report}");
            assert_eq!(escalations["requests"], json!([selected.id]), "{report}");
            assert!(
                !escalations["requests"].to_string().contains(&unrelated.id),
                "{report}"
            );
        }
        assert!(
            report["mandates"][0]["references"]["unreachable"]
                .to_string()
                .contains("ORB-99999"),
            "{report}",
        );
    };
    let since = (now - Duration::days(1)).to_rfc3339();
    assert_report(&metrics(&runtime, json!({"since": since})));
    let mut checkpoint = cycle_checkpoint(&mandate, "rcy-request", "jrun-request", "progress");
    checkpoint["error"] = Value::Null;
    checkpoint["requests"] = json!([{
        "id": "q1", "decision_request": selected.id, "task": holder, "blocking": false
    }]);
    seed_comment(
        &runtime,
        &mandate,
        now + Duration::seconds(4),
        "system",
        &checkpoint.to_string(),
    );
    assert_report(&metrics(&runtime, json!({"since": since})));
}

fn escalation_buckets_sum_to_count_and_per_human_day_uses_window_days() {
    let (_root, runtime) = open_runtime();
    let now = Utc::now();
    let mut leaves = Vec::new();
    for label in ["ans", "sup", "exp"] {
        leaves.push(add_crew(
            &runtime,
            &format!("escalation leaf {label}"),
            "dk",
        ));
    }
    let mandate_id = add_resident(&runtime, "[orchestration]: escalation buckets");
    install_mandate(
        &runtime,
        &mandate_id,
        mandate_document(
            &workspace_id(&runtime),
            "Check escalation buckets and divisors",
            &["All checked"],
            json!({"tasks": leaves}),
        ),
        None,
    );
    // Mandate active for ~2 days (47h59m < 48h, so ceil() is 2.0) inside 21 days.
    seed_cycle_grant(
        &runtime,
        &mandate_id,
        now - Duration::days(2) + Duration::minutes(1),
        "rcy-bkt",
    );
    // 1. Answered (raised and answered through the real decision APIs).
    let ans_req = raise_decision(
        &runtime,
        leaves[0].clone(),
        "Answered?",
        "buckets/answered",
        short_options(),
    );
    task::answer_decision_request_as_human(
        &runtime,
        &ans_req.id,
        &ans_req.answers[1].id,
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    // 2. Superseded + Open (a second request on the same task supersedes the first).
    seed_agent_decision_request(
        &runtime,
        &leaves[1],
        Utc::now(),
        now + Duration::days(3),
        "Superseded?",
    );
    seed_agent_decision_request(
        &runtime,
        &leaves[1],
        Utc::now(),
        now + Duration::days(3),
        "Open?",
    );
    // 3. Expired unanswered.
    seed_agent_decision_request(
        &runtime,
        &leaves[2],
        Utc::now(),
        now - Duration::hours(1),
        "Expired?",
    );
    write_control(&runtime, &mandate_id, ResidentControlAction::Stop, "done");

    let report = metrics(&runtime, json!({"since": "21d"}));
    let window_days = report["window"]["days"].as_f64().unwrap();
    assert_eq!(window_days, 21.0, "{report}");
    for (label, section) in [
        ("mandate", &report["mandates"][0]["escalations"]),
        ("totals", &report["totals"]["escalations"]),
    ] {
        let count = section["count"].as_u64().unwrap();
        let answered = section["answered"].as_u64().unwrap();
        let open = section["open"].as_u64().unwrap();
        let expired_unanswered = section["expired_unanswered"].as_u64().unwrap();
        let superseded = section["superseded"].as_u64().unwrap();
        assert_eq!(count, 4, "{label}: {report}");
        assert_eq!(answered, 1, "{label}: {report}");
        assert_eq!(open, 1, "{label}: {report}");
        assert_eq!(expired_unanswered, 1, "{label}: {report}");
        assert_eq!(superseded, 1, "{label}: {report}");
        assert_eq!(
            answered + open + expired_unanswered + superseded,
            count,
            "{label}: {report}"
        );
        let per_mandate_day = section["per_mandate_day"].as_f64().unwrap();
        let per_human_day = section["per_human_day"].as_f64().unwrap();
        assert!(
            (per_mandate_day - 4.0 / 2.0).abs() < 1e-9,
            "{label}: {report}"
        );
        assert!(
            (per_human_day - 4.0 / 21.0).abs() < 1e-9,
            "{label}: {report}"
        );
        assert!(
            (per_mandate_day - per_human_day).abs() > 1e-9,
            "{label}: per_human_day must use human calendar days distinct from mandate days: {report}",
        );
    }
}

/// Automated drain promotions, agent-session writes and the comment and status
/// change that answering a decision request applies are not manual
/// interventions even under the operator's `human:` label, while a real human
/// comment and status change still count.
fn automated_and_decision_answer_writes_are_not_manual_interventions() {
    let (_root, runtime) = open_runtime();
    let now = Utc::now();
    let (mandate_id, watched) = mandate_with_human_watched(&runtime, "automated writes leaf");
    seed_cycle_grant(&runtime, &mandate_id, now - Duration::days(2), "rcy-auto");
    let status_entry = |at: DateTime<Utc>, event: &str, from: TaskStatus, to: TaskStatus| {
        let mut entry = TaskHistoryEntry::new(at, "human:daniel", event)
            .with_status_change(Some(from), Some(to));
        entry.actor = human_write_provenance("human:daniel", None).actor;
        entry.surface = Some(TaskWriteSurface::Web);
        entry
    };
    // An auto drain promoting a resident-filed task under the operator label.
    let mut drain = status_entry(
        now - Duration::hours(10),
        "proposal_approved",
        TaskStatus::Proposed,
        TaskStatus::Backlog,
    );
    drain.decision = Some(TaskDecision::DrainApproved {
        drain_run_id: "jrun-drain".into(),
        operation_id: None,
    });
    // Answering a decision request: a comment, a status change and the
    // `decision_answered` record, all by the answerer.
    let answered_at = now - Duration::hours(8);
    let effect = status_entry(
        answered_at - Duration::seconds(1),
        "status_change",
        TaskStatus::Proposed,
        TaskStatus::Done,
    );
    let mut answered = TaskHistoryEntry::new(answered_at, "human:daniel", "decision_answered");
    answered.operation_id = Some("dr-answered".into());
    // The positive controls: a real status change and comment.
    let real_status = status_entry(
        now - Duration::hours(3),
        "status_change",
        TaskStatus::Backlog,
        TaskStatus::Proposed,
    );
    append_history(
        &runtime,
        &watched,
        vec![drain, effect, answered, real_status],
    );
    append_comment(
        &runtime,
        &watched,
        answered_at - Duration::seconds(1),
        "human:daniel",
        "Decision answer: Ship (`opt-2`) for decision request dr-answered via cli.\nShips.",
    );
    append_comment(
        &runtime,
        &watched,
        now - Duration::hours(2),
        "human:daniel",
        "real steering comment",
    );

    let report = metrics(&runtime, json!({"mandate": mandate_id, "since": "7d"}));
    let interventions = &report["mandates"][0]["interventions"];
    assert_eq!(interventions["count"], 2, "{report}");
    let kinds: Vec<_> = interventions["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| (item["at"].clone(), item["kind"].clone()))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (json!(now - Duration::hours(3)), json!("status_change")),
            (json!(now - Duration::hours(2)), json!("comment")),
        ],
        "{report}",
    );
}

/// A control action an agent session wrote under the operator's `human:` label
/// is not a human intervention, while the same action from a human session is.
fn agent_session_control_under_human_label_is_not_a_manual_intervention() {
    let (_root, runtime) = open_human();
    let (agent_stopped, _) = mandate_with_human_watched(&runtime, "agent session stop leaf");
    let (human_stopped, _) = mandate_with_human_watched(&runtime, "human session stop leaf");
    dispatch_tool(
        &runtime,
        "orbit.resident.control",
        json!({"task_id": agent_stopped, "action": "stop", "reason": "agent stop"}),
        ToolEntryPoint::Mcp,
        anthropic_session(None, None),
    )
    .unwrap();
    write_control(
        &runtime,
        &human_stopped,
        ResidentControlAction::Stop,
        "manual check",
    );

    let history = task::get_task_history(runtime.stored(), &agent_stopped).unwrap();
    let control = history
        .iter()
        .find(|entry| entry.event == "resident_control")
        .unwrap();
    assert_eq!(control.by, "human:daniel", "{control:?}");
    assert_eq!(
        control.actor.as_ref().map(|actor| actor.actor_kind),
        Some(RecordActorKind::AgentSession),
        "{control:?}",
    );
    let report = metrics(&runtime, json!({"since": "7d"}));
    let interventions = |task_id: &str| mandate_row(&report, task_id)["interventions"].clone();
    assert_eq!(interventions(&agent_stopped)["count"], 0, "{report}");
    assert_eq!(interventions(&human_stopped)["count"], 1, "{report}");
}

/// Agent-session relays count when unprompted, while request answers and
/// plain comments carrying a human-prefixed writer label do not.
fn agent_session_unprompted_relay_counts_but_other_agent_comments_do_not() {
    let (_root, runtime) = open_human();
    let (mandate_id, watched) = mandate_with_human_watched(&runtime, "agent relay leaf");
    install_mandate(
        &runtime,
        &watched,
        mandate_document(
            &workspace_id(&runtime),
            "Receive a relayed direction",
            &["The direction is recorded"],
            json!({"tasks": []}),
        ),
        Some(vec!["resident".into()]),
    );
    let agent_session = anthropic_session(Some("manager-session-1"), None);
    let relay = |request_id: Option<&str>, quote: &str| {
        dispatch_tool(
            &runtime,
            "orbit.resident.relay",
            json!({
                "task_id": watched, "quote": quote, "request_id": request_id,
                "source": {
                    "human": "daniel", "via": "manager-session", "session": "manager-session-1",
                    "said_at": Utc::now().to_rfc3339()
                }
            }),
            ToolEntryPoint::Mcp,
            agent_session.clone(),
        )
        .unwrap();
    };
    relay(None, "Keep the schema stable.");
    relay(Some("request-1"), "Use the requested schema.");

    let mut plain_actor = RecordActor::new(RecordActorKind::AgentSession, "human:daniel");
    plain_actor.session_id = Some("manager-session-1".into());
    plain_actor.provider = Some("anthropic".into());
    let mut plain_write = TaskWriteProvenance::new(
        Some(TaskWriteSurface::Mcp),
        Some("manager-session-1".into()),
    );
    plain_write.actor = Some(Box::new(plain_actor));
    task::with_task_write_provenance(plain_write, || {
        task::update_task_with_identity(
            &runtime,
            &watched,
            TaskUpdateParams {
                comment: Some("plain agent-session note with human writer label".into()),
                ..Default::default()
            },
            None,
            None,
        )
    })
    .unwrap();

    let comments = task::get_task_comments(runtime.stored(), &watched).unwrap();
    let answers: Vec<_> = comments
        .iter()
        .filter_map(|comment| {
            let record: Value = serde_json::from_str(&comment.message).ok()?;
            (record["kind"] == "resident.answer").then_some((comment, record))
        })
        .collect();
    assert_eq!(answers.len(), 2, "{comments:?}");
    assert_eq!(answers[0].1["request_id"], Value::Null);
    assert_eq!(answers[1].1["request_id"], "request-1");
    for (comment, _) in answers {
        assert_eq!(
            comment.actor.as_ref().map(|actor| actor.actor_kind),
            Some(RecordActorKind::AgentSession),
            "{comment:?}",
        );
    }
    let plain = comments
        .iter()
        .find(|comment| comment.message == "plain agent-session note with human writer label")
        .unwrap();
    assert_eq!(plain.by, "human:daniel", "{plain:?}");
    assert_eq!(
        plain.actor.as_ref().map(|actor| actor.actor_kind),
        Some(RecordActorKind::AgentSession),
        "{plain:?}",
    );

    let report = metrics(&runtime, json!({"since": "7d"}));
    let interventions = &mandate_row(&report, &mandate_id)["manual_interventions"];
    assert_eq!(interventions["count"], 1, "{report}");
    assert_eq!(
        interventions["items"].as_array().unwrap().len(),
        1,
        "{report}"
    );
    assert_eq!(interventions["items"][0]["task_id"], watched, "{report}");
    assert_eq!(
        interventions["items"][0]["kind"], "unprompted_relay",
        "{report}"
    );
}

fn owner_cli_claim_and_requeue_records_have_distinct_attribution() {
    let (_root, runtime) = open_human();
    let (mandate, watched) = mandate_with_watched(&runtime);
    let dashboard = orbit_core::composition::core_for_session(
        runtime.clone(),
        orbit_core::app::Session::new(true),
    );
    let web_write = |verb, action| {
        task::exec(
            &dashboard,
            task::Command::dashboard(task::DashboardWrite {
                verb,
                target_id: Some(watched.clone()),
                caller: Some("dashboard-session".into()),
                role: None,
                model: None,
                detail: json!({}),
                origin: Default::default(),
                action,
            }),
        )
        .unwrap();
    };
    let web_comment = |message: &str| {
        web_write(
            "comment",
            task::DashboardAction::Comment {
                id: watched.clone(),
                message: message.into(),
                author: "human:daniel".into(),
            },
        );
    };
    automate(
        &runtime,
        &watched,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    );
    web_comment("Retain the independent follow-up.");
    web_write(
        "requeue",
        task::DashboardAction::Requeue {
            id: watched.clone(),
            reason: "Apply the preserved change on the updated base.".into(),
            discard_candidate: true,
            actor: "human:daniel",
        },
    );
    web_comment("Check the second incident separately.");
    let write = |fields: Value, session| {
        dispatch_tool(
            &runtime,
            "orbit.task.update",
            fields,
            ToolEntryPoint::Cli,
            session,
        )
        .unwrap();
    };
    write(
        json!({"id": watched, "status": "in-progress", "plan": "Verify the repair."}),
        operator(),
    );
    write(json!({"id": watched, "comment": "CLI note."}), operator());
    write(
        json!({"id": watched, "status": "backlog", "comment": "Agent note."}),
        anthropic_session(Some("captain-session"), Some(TaskWriteSurface::Cli)),
    );
    let legacy_at = Utc::now();
    task::with_task_write_provenance(human_write_provenance("human:daniel", None), || {
        seed_comment(
            &runtime,
            &watched,
            legacy_at,
            "human:daniel",
            "operator requeue (candidate discarded): Repeat the earlier repair.",
        );
    });
    let mut legacy_requeue = TaskHistoryEntry::new(legacy_at, "human:daniel", "operator_requeued")
        .with_note(Some(
            "requeued to implement fresh: Repeat the earlier repair.".into(),
        ));
    legacy_requeue.actor = human_write_provenance("human:daniel", None).actor;
    legacy_requeue.surface = Some(TaskWriteSurface::Cli);
    append_history(&runtime, &watched, vec![legacy_requeue]);

    let report = metrics(&runtime, json!({"mandate": mandate}));
    let interventions = &report["mandates"][0]["interventions"];
    assert_eq!(interventions["count"], 3, "{report}");
    let items = interventions["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["comment", "operator_requeued", "comment"],
        "{report}",
    );
    assert!(
        items.iter().all(|event| event["attribution"] == "human"),
        "{report}"
    );
    let events = interventions["raw_events"].as_array().unwrap();
    let requeue = events
        .iter()
        .position(|event| event["kind"] == "operator_requeued" && event["surface"] == "web")
        .unwrap();
    assert_eq!(events[requeue]["attribution"], "human", "{report}");
    assert_eq!(events[requeue]["caller"], "dashboard-session", "{report}");
    assert!(events[requeue]["operation_id"].is_string(), "{report}");
    assert!(
        events.iter().any(|event| {
            event["kind"] == "comment"
                && event["related_event"] == requeue
                && event["operation_id"] == events[requeue]["operation_id"]
        }),
        "{report}"
    );
    let legacy = events
        .iter()
        .position(|event| {
            event["kind"] == "operator_requeued" && event["attribution"] == "owner_cli"
        })
        .unwrap();
    // An unlinked comment whose text starts with the rendered requeue lead
    // (`operator requeue (candidate discarded): …`) carries no shared
    // operation_id, so it is NOT collapsed onto `legacy`.
    assert!(
        events.iter().any(|event| {
            event["kind"] == "comment"
                && event.get("related_event").is_none()
                && event["attribution"] == "uncertain"
        }),
        "unlinked comment with rendered requeue lead must stay unlinked from {legacy}: {report}"
    );
    assert_eq!(interventions["raw_event_count"], events.len(), "{report}");
    for (kind, attribution) in [
        ("status_change", "owner_cli"),
        ("comment", "owner_cli"),
        ("comment", "agent"),
        ("status_change", "agent"),
        ("comment", "uncertain"),
    ] {
        assert!(
            events.iter().any(|event| {
                event["task_id"] == watched
                    && event["kind"] == kind
                    && event["attribution"] == attribution
            }),
            "missing {kind} / {attribution}: {report}",
        );
    }
    assert_eq!(report["totals"]["interventions"]["count"], 3, "{report}");
}

crate::scenario_table!(
    resident_metrics,
    invalid_and_day_windows_at_tool_boundary,
    since_plural_suffix_accepts_long_units_and_refuses_other_s_suffixes,
    notice_checkpoint_references_are_filtered_without_hiding_bad_task_ids,
    recovery_repeats_respect_report_window_and_ledger_evidence,
    human_write_undoes_checkpoint_action_once,
    an_unreadable_action_subject_is_not_counted_as_unreversed,
    relay_reverses_an_action_and_a_decision_without_a_status_write,
    baseline_marks_underivable_measures_not_derivable,
    closed_interactive_baseline_bounds_related_task_events_to_active_span,
    task_creation_is_not_an_intervention_but_later_status_changes_are,
    totals_divide_per_mandate_day_by_summed_active_days,
    baseline_reads_references_in_another_workspace,
    tag_without_mandate_artifact_is_excluded_from_mandates_and_totals,
    ended_mandate_bounds_active_days_by_its_end,
    interventions_and_escalations_outside_active_span_are_excluded,
    escalation_buckets_sum_to_count_and_per_human_day_uses_window_days,
    standalone_request_holder_is_resolved_without_counting_other_requests,
    human_stop_and_takeover_count_once_while_wake_and_system_stop_do_not,
    custom_human_actor_control_counts_but_agent_and_system_controls_do_not,
    automated_and_decision_answer_writes_are_not_manual_interventions,
    agent_session_control_under_human_label_is_not_a_manual_intervention,
    agent_session_unprompted_relay_counts_but_other_agent_comments_do_not,
    owner_cli_claim_and_requeue_records_have_distinct_attribution,
);
