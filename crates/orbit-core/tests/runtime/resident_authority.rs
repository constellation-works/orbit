//! Resident authority at the tool boundary: only the human widens. A
//! widening from an agent or orchestrator session changes nothing and raises
//! one `resident_authority` decision request quoting the relay verbatim; the
//! human's `grant` applies it with the request as provenance, `reject` or an
//! intervening change leaves it unapplied, and any task writer narrows.

use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::config::{self, ConfigScope, ConfigWriteInit};
use orbit_core::app::resident::{
    self, ResidentDashboardGrantOutcome, ResidentDashboardGrantParams, ResidentGrantCaller,
};
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_engine::RunLifecycle;
use orbit_types::task::TaskArtifact;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::ResidentRight;
use serde_json::{Value, json};
use std::path::Path;

const CONFIG: &str =
    "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n";

const QUOTE: &str = "you may dispatch in this workspace, not merge";

fn runtime_at(root: &Path) -> Run {
    crate::scenarios::require_isolated_mutable_fixture("resident_authority::runtime_at");
    let global = root.join("home/.orbit");
    let orbit = root.join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    orbit_core::composition::from_roots(&global, &orbit).unwrap()
}

fn operator() -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    }
}

fn orchestrator() -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [McpCapability::Agent].into(),
        origin_session_id: Some("mcp-session-1".into()),
        ..Default::default()
    }
}

fn call(
    runtime: &Run,
    tool: &str,
    input: Value,
    session: &ToolSessionContext,
) -> Result<Value, String> {
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime,
        tool,
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        session.clone(),
    )
    .map(|outcome| outcome.value)
    .map_err(|error| error.to_string())
}

/// A tagged assignment with a mandate covering this workspace.
fn mandate(runtime: &Run, deadline: &str) -> (String, String) {
    let workspace = runtime.base().workspace_id().unwrap();
    let id = task::add_task(
        runtime,
        TaskAddParams {
            title: "[orchestration]: scribe v2 - opus".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Deliver the remaining scribe v2 slices",
        "exit_criteria": ["Every scribe-v2 task is done or rejected"],
        "deadline": deadline,
        "workspaces": [workspace],
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        runtime,
        &id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    (id, workspace)
}

fn show(runtime: &Run, id: &str) -> Value {
    call(
        runtime,
        "orbit.resident.show",
        json!({"task_id": id}),
        &operator(),
    )
    .unwrap()
}

fn agent_widening_is_a_request_the_human_answers() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, workspace) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let input = json!({"task_id": id, "add": ["dispatch"], "workspaces": [workspace],
                       "quote": QUOTE, "orchestrator": "sol", "model": "claude"});

    // Without the human's words the relay is refused outright.
    let error = call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "add": ["dispatch"], "model": "claude"}),
        &orchestrator(),
    )
    .expect_err("an agent widening without a quote is refused");
    assert!(error.contains("only the operator widens"), "{error}");

    let raised = call(
        &runtime,
        "orbit.resident.grant",
        input.clone(),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(raised["outcome"], "requested");
    assert_eq!(raised["authority"]["revision"], 0);
    assert_eq!(raised["request"]["gate"], "resident_authority");
    assert_eq!(raised["request"]["resident_grant"]["quote"], QUOTE);
    assert_eq!(raised["request"]["resident_grant"]["relay"]["crew"], "sol");
    let request_id = raised["request"]["id"].as_str().unwrap().to_string();

    // The same addition reuses the open request.
    let again = call(&runtime, "orbit.resident.grant", input, &orchestrator()).unwrap();
    assert_eq!(again["deduplicated"], true);
    assert_eq!(again["request"]["id"], request_id);

    // An operator-capable MCP session is still a relay, not the human.
    let mcp_operator = ToolSessionContext {
        origin_session_id: Some("mcp-session-2".into()),
        ..operator()
    };
    let relayed = call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "add": ["promote"], "quote": "promote too"}),
        &mcp_operator,
    )
    .unwrap();
    assert_eq!(relayed["outcome"], "requested");

    let shown = show(&runtime, &id);
    assert_eq!(shown["state"], "active");
    assert_eq!(shown["effective_authority"]["rights"], json!([]));
    assert_eq!(shown["authority"]["revision"], 0);
    assert_eq!(shown["open_requests"].as_array().unwrap().len(), 2);

    let answered = task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    assert_eq!(answered.state.as_str(), "answered");
    let shown = show(&runtime, &id);
    assert_eq!(shown["effective_authority"]["rights"], json!(["dispatch"]));
    assert_eq!(
        shown["effective_authority"]["workspaces"],
        json!([workspace])
    );
    let granted = &shown["authority"]["granted"][0];
    assert_eq!(granted["via"], format!("decision:{request_id}"));
    assert_eq!(granted["by"], "human:daniel");
    assert_eq!(granted["quote"], QUOTE);
    // The grant changed the authority, so the other request lapsed.
    assert_eq!(shown["open_requests"], json!([]));
}

fn dashboard_grant_splits_a_mixed_form_and_answers_its_request() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, workspace) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let form =
        |add: &[&str], deadline: Option<&str>, quote: Option<&str>| ResidentDashboardGrantParams {
            task_id: id.clone(),
            add: add.iter().map(ToString::to_string).collect(),
            workspaces: if add.is_empty() {
                Vec::new()
            } else {
                vec![workspace.clone()]
            },
            deadline: deadline.map(ToOwned::to_owned),
            quote: quote.map(ToOwned::to_owned),
            answered_by: "human:daniel".into(),
            ..Default::default()
        };
    let keys = |value: &Value| {
        value
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };

    // The tool contract stays one change per call.
    let error = call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "add": ["dispatch"], "deadline": "2029-06-01T00:00:00Z"}),
        &operator(),
    )
    .expect_err("a tool call that widens and narrows is refused");
    assert!(error.contains("make two calls"), "{error}");

    let error = resident::grant_resident_authority_as_dashboard_operator(
        &runtime,
        form(&["dispatch"], None, Some(" ")),
    )
    .expect_err("a dashboard widening needs the operator's words");
    assert!(
        error.to_string().contains("a widening needs your words"),
        "{error}"
    );
    assert_eq!(show(&runtime, &id)["authority"]["revision"], 0);
    assert_eq!(show(&runtime, &id)["open_requests"], json!([]));

    let mixed = resident::grant_resident_authority_as_dashboard_operator(
        &runtime,
        form(&["dispatch"], Some("2029-06-01T00:00:00Z"), Some(QUOTE)),
    )
    .unwrap();
    assert_eq!(
        mixed.outcome,
        ResidentDashboardGrantOutcome::GrantedAndNarrowed
    );
    let rendered = serde_json::to_value(&mixed).unwrap();
    assert_eq!(
        keys(&rendered),
        ["outcome", "request", "authority", "effective_authority"]
    );
    assert_eq!(rendered["outcome"], "granted_and_narrowed");
    assert_eq!(rendered["request"]["state"], "answered", "{rendered}");
    let shown = show(&runtime, &id);
    assert_eq!(rendered["authority"], shown["authority"]);
    assert_eq!(
        rendered["effective_authority"],
        shown["effective_authority"]
    );
    assert_eq!(shown["effective_authority"]["rights"], json!(["dispatch"]));
    let granted = &shown["authority"]["granted"][0];
    assert_eq!(
        granted["via"],
        format!("decision:{}", rendered["request"]["id"].as_str().unwrap())
    );
    assert_eq!(granted["by"], "human:daniel");
    assert_eq!(granted["quote"], QUOTE);
    assert_eq!(
        shown["authority"]["narrowed"][0]["deadline"],
        "2029-06-01T00:00:00Z"
    );

    // An already-held widening raises nothing; its refused narrowing is
    // reported, not raised.
    let refused = resident::grant_resident_authority_as_dashboard_operator(
        &runtime,
        form(&["dispatch"], Some("2031-01-01T00:00:00Z"), Some(QUOTE)),
    )
    .unwrap();
    assert_eq!(
        refused.outcome,
        ResidentDashboardGrantOutcome::UnchangedNarrowingRefused
    );
    let rendered = serde_json::to_value(&refused).unwrap();
    assert_eq!(
        keys(&rendered),
        [
            "outcome",
            "narrowing_error",
            "request",
            "authority",
            "effective_authority"
        ]
    );
    assert!(rendered["request"].is_null(), "{rendered}");
    assert!(
        rendered["narrowing_error"]
            .as_str()
            .unwrap()
            .contains("only shortens"),
        "{rendered}"
    );
    assert_eq!(show(&runtime, &id)["authority"]["revision"], 2);

    let mut narrowing = form(&[], None, None);
    narrowing.remove = vec!["dispatch".into()];
    let narrowed =
        resident::grant_resident_authority_as_dashboard_operator(&runtime, narrowing).unwrap();
    assert_eq!(narrowed.outcome, ResidentDashboardGrantOutcome::Narrowed);
    let rendered = serde_json::to_value(&narrowed).unwrap();
    assert_eq!(keys(&rendered), ["outcome", "authority"]);
    assert_eq!(rendered["authority"]["rights"], json!([]));
}

fn rejected_or_superseded_requests_change_nothing() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, _) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let raise = |right: &str| {
        call(
            &runtime,
            "orbit.resident.grant",
            json!({"task_id": id, "add": [right], "quote": QUOTE, "model": "claude"}),
            &orchestrator(),
        )
        .unwrap()["request"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let rejected = raise("merge");
    task::answer_decision_request_as_human(
        &runtime,
        &rejected,
        "reject",
        None,
        "human:daniel".into(),
        None,
    )
    .unwrap();
    assert_eq!(show(&runtime, &id)["authority"]["revision"], 0);

    let stale = raise("promote");
    let direct = call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "add": ["dispatch"]}),
        &operator(),
    )
    .unwrap();
    assert_eq!(direct["outcome"], "granted");
    assert_eq!(direct["authority"]["granted"][0]["via"], "operator");
    let error = task::answer_decision_request_as_human(
        &runtime,
        &stale,
        "grant",
        None,
        "human:daniel".into(),
        None,
    )
    .expect_err("a request the authority moved past is superseded");
    assert!(error.to_string().contains("superseded"), "{error}");
    assert_eq!(
        show(&runtime, &id)["authority"]["rights"],
        json!(["dispatch"])
    );
}

fn stopped_mandate_refuses_new_widening_and_allows_narrowing() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, _) = mandate(&runtime, "2030-01-01T00:00:00Z");
    call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "add": ["dispatch"]}),
        &operator(),
    )
    .unwrap();
    call(
        &runtime,
        "orbit.resident.control",
        json!({"task_id": id, "action": "stop", "reason": "Finished"}),
        &operator(),
    )
    .unwrap();
    let before = show(&runtime, &id)["authority"].clone();
    for session in [&operator(), &orchestrator()] {
        let error = call(
            &runtime,
            "orbit.resident.grant",
            json!({"task_id": id, "add": ["merge"], "quote": QUOTE}),
            session,
        )
        .expect_err("stopped mandates cannot be widened or request widening");
        assert!(error.contains("ended"), "{error}");
    }
    assert_eq!(show(&runtime, &id)["authority"], before);
    let narrowed = call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "remove": ["dispatch"], "model": "claude"}),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(narrowed["outcome"], "narrowed");
    assert_eq!(narrowed["authority"]["rights"], json!([]));
}

fn stopped_mandate_refuses_pending_grant_but_allows_rejection() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, _) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let raise = |right| {
        call(
            &runtime,
            "orbit.resident.grant",
            json!({"task_id": id, "add": [right], "quote": QUOTE, "model": "claude"}),
            &orchestrator(),
        )
        .unwrap()["request"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let grant = raise("dispatch");
    let reject = raise("merge");
    call(
        &runtime,
        "orbit.resident.control",
        json!({"task_id": id, "action": "stop", "reason": "Finished"}),
        &operator(),
    )
    .unwrap();
    let before = show(&runtime, &id)["authority"].clone();
    let error = task::answer_decision_request_as_human(
        &runtime,
        &grant,
        "grant",
        None,
        "human:daniel".into(),
        None,
    )
    .expect_err("a pending answer cannot widen a stopped mandate");
    assert!(error.to_string().contains("ended"), "{error}");
    assert_eq!(show(&runtime, &id)["authority"], before);
    task::answer_decision_request_as_human(
        &runtime,
        &reject,
        "reject",
        None,
        "human:daniel".into(),
        None,
    )
    .unwrap();
    assert_eq!(show(&runtime, &id)["authority"], before);
}

fn losing_the_resident_tag_clears_effective_authority_but_keeps_history() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, workspace) = mandate(&runtime, "2030-01-01T00:00:00Z");
    call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "add": ["dispatch"], "workspaces": [workspace]}),
        &operator(),
    )
    .unwrap();
    let granted = show(&runtime, &id);
    assert_eq!(granted["state"], "active");
    assert_eq!(
        granted["effective_authority"]["rights"],
        json!(["dispatch"])
    );
    assert_eq!(
        granted["effective_authority"]["workspaces"],
        json!([workspace])
    );

    // Remove only the `resident` tag; mandate and authority records stay.
    task::update_task_as_human(
        &runtime,
        &id,
        TaskUpdateParams {
            tags: Some(vec![]),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();

    let shown = show(&runtime, &id);
    assert_eq!(shown["state"], "invalid");
    assert!(
        shown["state_reason"]
            .as_str()
            .unwrap_or_default()
            .contains("not tagged"),
        "unexpected state_reason: {shown}"
    );
    assert_eq!(shown["effective_authority"]["rights"], json!([]));
    assert_eq!(shown["effective_authority"]["workspaces"], json!([]));
    assert_eq!(shown["authority"]["rights"], json!(["dispatch"]));
    assert_eq!(shown["authority"]["revision"], 1);
    assert_eq!(shown["authority"]["granted"].as_array().unwrap().len(), 1);
}

fn any_task_writer_narrows_and_is_recorded() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, workspace) = mandate(&runtime, "2030-01-01T00:00:00Z");
    call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "add": ["dispatch", "merge"], "workspaces": [workspace]}),
        &operator(),
    )
    .unwrap();

    let narrowed = call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "remove": ["merge"], "model": "claude"}),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(narrowed["outcome"], "narrowed");
    assert_eq!(narrowed["authority"]["rights"], json!(["dispatch"]));
    assert_eq!(narrowed["authority"]["narrowed"][0]["by"], "claude");
    assert_eq!(
        narrowed["authority"]["narrowed"][0]["removed"],
        json!(["merge"])
    );

    let shortened = call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "deadline": "2029-06-01T00:00:00Z", "model": "claude"}),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(shortened["outcome"], "narrowed");
    let shown = show(&runtime, &id);
    assert_eq!(shown["mandate"]["deadline"], "2029-06-01T00:00:00Z");
    assert_eq!(
        shown["authority"]["narrowed"][1]["deadline"],
        "2029-06-01T00:00:00Z"
    );
    let error = call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "deadline": "2031-01-01T00:00:00Z", "model": "claude"}),
        &orchestrator(),
    )
    .expect_err("a later deadline is not narrowing");
    assert!(error.contains("only shortens"), "{error}");

    let dropped = call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "drop_workspaces": [workspace], "model": "claude"}),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(dropped["authority"]["workspaces"], json!([]));
    assert_eq!(dropped["authority"]["revision"], 4);
    let listed = call(&runtime, "orbit.resident.list", json!({}), &operator()).unwrap();
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["mandates"][0]["authority_revision"], 4);
}

fn resident_stale_comment_is_refused_without_writes() {
    use chrono::{Duration, Utc};
    use orbit_types::workflow::ResidentLiveCycle;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, _) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let mut record = json!({"kind": "resident.checkpoint", "schema": 1, "mandate": id,
        "cycle": "rcy-dead", "run_id": "jrun-dead", "crew": "sol", "recovery_of": null,
        "wake": {"reasons": ["heartbeat"], "digest": format!("sha256:{}", "0".repeat(64))},
        "authority": {"rights": [], "observe_only": true, "narrowed_by": null},
        "actions": [], "decisions": [], "requests": [], "notes": "",
        "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
        "continuity": "off", "outcome": "idle", "probe": false});
    // The old public comment boundary accepted this dead cycle verbatim.
    // Compare all durable task state, not just the checkpoint read model.
    let snapshot = || {
        (
            task::get_task(runtime.stored(), &id).unwrap(),
            task::get_task_comments(runtime.stored(), &id).unwrap(),
            task::get_task_history(runtime.stored(), &id).unwrap(),
        )
    };
    let refuse = |tool: &str, payload: Value, reason: &str| {
        let before = snapshot();
        let error = call(&runtime, tool, payload, &orchestrator()).expect_err(reason);
        assert!(error.contains(reason), "{error}");
        assert_eq!(snapshot(), before, "refusal must write nothing");
    };
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": record.to_string(), "model": "codex"}),
        "resident_cycle_stale",
    );
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        "resident_cycle_stale",
    );
    assert_eq!(show(&runtime, &id)["latest_checkpoint"], Value::Null);

    let dead = ResidentLiveCycle {
        cycle: "rcy-dead".into(),
        run_id: "jrun-dead".into(),
        expires_at: Utc::now() + Duration::hours(1),
    };
    resident::set_resident_live_cycle(&runtime, &id, None, Some(&dead)).unwrap();
    let live = ResidentLiveCycle {
        cycle: "rcy-live".into(),
        run_id: "jrun-live".into(),
        ..dead
    };
    resident::set_resident_live_cycle(&runtime, &id, Some("rcy-dead"), Some(&live)).unwrap();
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        "resident_cycle_stale",
    );
    let before = snapshot();
    assert!(resident::set_resident_live_cycle(&runtime, &id, Some("rcy-dead"), None).is_err());
    assert_eq!(
        snapshot(),
        before,
        "a stale finalizer cannot clear the live cycle"
    );
    record["cycle"] = json!("rcy-live");
    // Correct cycle, wrong run must also fail without writes.
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        "resident_cycle_stale",
    );
    record["run_id"] = json!("jrun-live");
    let mut malformed = record.clone();
    malformed["schema"] = json!(2);
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": malformed, "model": "codex"}),
        "resident_record_invalid",
    );
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": malformed.to_string(), "model": "codex"}),
        "resident_record_invalid",
    );
    malformed = record.clone();
    malformed["authority"]["workspaces"] = json!(["other"]);
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": malformed, "model": "codex"}),
        "resident_record_invalid",
    );

    let request = json!({"kind": "resident.request", "schema": 1, "mandate": id,
        "cycle": "rcy-live", "id": "q1", "decision_request": "DR-example", "task": id,
        "class": "architecture", "question": "Which schema?", "recommended": "a", "blocking": false, "blocks": []});
    call(
        &runtime,
        "orbit.task.update",
        json!({"id": id, "comment": request.to_string(), "model": "codex"}),
        &orchestrator(),
    )
    .unwrap();
    let mut malformed_request = request.clone();
    malformed_request["class"] = json!("unknown");
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": malformed_request.to_string(), "model": "codex"}),
        "resident_record_invalid",
    );
    malformed_request = request.clone();
    malformed_request["cycle"] = json!("rcy-dead");
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": malformed_request.to_string(), "model": "codex"}),
        "resident_cycle_stale",
    );

    let answer = json!({"kind": "resident.answer", "schema": 1, "mandate": id,
        "request_id": "q1", "reverses": null, "quote": "  Keep the schema.\nWait until Monday.  ",
        "source": {"human": "daniel", "via": "manager-session", "session": "session-1", "said_at": "2026-11-02T09:58:00Z"},
        "relayed_by": {"crew": "sol", "model": "gpt-6.1-sol"}});
    let mut malformed_answer = answer.clone();
    malformed_answer["rights"] = json!(["merge"]);
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": malformed_answer.to_string(), "model": "codex"}),
        "resident_record_invalid",
    );
    malformed_answer = answer.clone();
    malformed_answer["relayed_by"] = Value::Null;
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": malformed_answer.to_string(), "model": "codex"}),
        "requires `relayed_by`",
    );
    call(
        &runtime,
        "orbit.task.update",
        json!({"id": id, "comment": answer.to_string(), "model": "codex"}),
        &orchestrator(),
    )
    .unwrap();
    let comments = task::get_task_comments(runtime.stored(), &id).unwrap();
    let stored_answer: Value = serde_json::from_str(&comments.last().unwrap().message).unwrap();
    assert_eq!(
        stored_answer, answer,
        "relay quote and provenance stay verbatim"
    );

    record["notes"] = json!("Recheck the schema next cycle");
    record["actions"] = json!([{"key": format!("resident:{id}:rcy-live:1"), "kind": "dispatch", "subject": id, "result": "ok", "ref": "jrun-leaf"}]);
    record["decisions"] = json!([{"id": "d1", "summary": "Wait for the schema", "class": "reversible", "reversible": true, "p_wrong": "low", "rework_units": 1, "precedent": null}]);
    record["requests"] =
        json!([{"id": "q1", "decision_request": "DR-example", "task": id, "blocking": false}]);
    let written = call(
        &runtime,
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(written["checkpoint"], record);
    assert_eq!(show(&runtime, &id)["latest_checkpoint"], record);
    assert_eq!(
        show(&runtime, &id)["authority"]["revision"],
        0,
        "checkpoint authority is only a report"
    );
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        "resident_checkpoint_exists",
    );
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": record.to_string(), "model": "codex"}),
        "resident_checkpoint_exists",
    );
    resident::set_resident_live_cycle(&runtime, &id, Some("rcy-live"), None).unwrap();
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        "resident_cycle_stale",
    );
    assert_eq!(show(&runtime, &id)["latest_checkpoint"], record);
}

fn resident_sensitive_checkpoint_is_refused_without_writes() {
    use chrono::{Duration, Utc};
    use orbit_types::workflow::ResidentLiveCycle;

    let _env = orbit_common::test_env::scoped([(
        "RESIDENT_FIXTURE_API_TOKEN",
        Some("resident-fixture-sensitive-value"),
    )]);
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, _) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let live = ResidentLiveCycle {
        cycle: "rcy-live".into(),
        run_id: "jrun-live".into(),
        expires_at: Utc::now() + Duration::hours(1),
    };
    resident::set_resident_live_cycle(&runtime, &id, None, Some(&live)).unwrap();
    let mut record = json!({"kind": "resident.checkpoint", "schema": 1, "mandate": id,
        "cycle": live.cycle, "run_id": live.run_id, "crew": "sol", "recovery_of": null,
        "wake": {"reasons": ["heartbeat"], "digest": format!("sha256:{}", "0".repeat(64))},
        "authority": {"rights": [], "observe_only": true, "narrowed_by": null},
        "actions": [], "decisions": [], "requests": [], "notes": "",
        "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
        "continuity": "off", "outcome": "idle", "probe": false});
    let snapshot = || {
        (
            task::get_task(runtime.stored(), &id).unwrap(),
            task::get_task_comments(runtime.stored(), &id).unwrap(),
            task::get_task_history(runtime.stored(), &id).unwrap(),
        )
    };
    let home = std::env::var("HOME").unwrap();
    for notes in [
        format!("Read {home}/private/checkpoint"),
        home,
        format!("credential glpat-{}", "c".repeat(20)),
        "resident-fixture-sensitive-value".into(),
    ] {
        record["notes"] = json!(notes);
        for surface in ["checkpoint", "comment", "core-comment", "core-checkpoint"] {
            let before = snapshot();
            let result = match surface {
                "checkpoint" => call(
                    &runtime,
                    "orbit.resident.checkpoint",
                    json!({"task_id": id, "record": record, "model": "codex"}),
                    &orchestrator(),
                )
                .map(|_| ()),
                "comment" => call(
                    &runtime,
                    "orbit.task.update",
                    json!({"id": id, "comment": record.to_string(), "model": "codex"}),
                    &orchestrator(),
                )
                .map(|_| ()),
                "core-comment" => task::update_task_with_identity(
                    &runtime,
                    &id,
                    TaskUpdateParams {
                        comment: Some(record.to_string()),
                        ..Default::default()
                    },
                    None,
                    Some("codex".into()),
                )
                .map(|_| ())
                .map_err(|error| error.to_string()),
                "core-checkpoint" => resident::append_resident_checkpoint(
                    &runtime,
                    &id,
                    record.clone(),
                    None,
                    Some("codex".into()),
                )
                .map(|_| ())
                .map_err(|error| error.to_string()),
                _ => unreachable!(),
            };
            let error = result.expect_err("sensitive resident record must be refused");
            assert!(
                error.contains(
                    "resident records must be supplied without sensitive text requiring redaction"
                ),
                "{surface}: {error}"
            );
            assert_eq!(snapshot(), before, "{surface}: refusal must write nothing");
        }
    }
    record["notes"] = json!("  Recheck the schema.\nWait until Monday.  ");
    let written = call(
        &runtime,
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(written["checkpoint"], record);
    let comments = task::get_task_comments(runtime.stored(), &id).unwrap();
    let stored: Value = serde_json::from_str(&comments.last().unwrap().message).unwrap();
    assert_eq!(stored, record, "safe checkpoint text stays verbatim");
}

/// Codex exports its native conversation identifier as `CODEX_SESSION_ID`, and
/// a resumed cycle copies that same value into `conversation_ref`. Session
/// metadata is not a credential, so the checkpoint is admitted, not refused.
fn resident_checkpoint_admits_conversation_ref_exported_as_codex_session_id() {
    use chrono::{Duration, Utc};
    use orbit_types::workflow::ResidentLiveCycle;

    let conversation = "codex-conversation-7f3a9c21d4e8";
    let _env = orbit_common::test_env::scoped([("CODEX_SESSION_ID", Some(conversation))]);
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, _) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let live = ResidentLiveCycle {
        cycle: "rcy-live".into(),
        run_id: "jrun-live".into(),
        expires_at: Utc::now() + Duration::hours(1),
    };
    resident::set_resident_live_cycle(&runtime, &id, None, Some(&live)).unwrap();
    let record = json!({"kind": "resident.checkpoint", "schema": 1, "mandate": id,
        "cycle": live.cycle, "run_id": live.run_id, "crew": "sol", "recovery_of": null,
        "wake": {"reasons": ["heartbeat"], "digest": format!("sha256:{}", "0".repeat(64))},
        "authority": {"rights": [], "observe_only": true, "narrowed_by": null},
        "actions": [], "decisions": [], "requests": [], "notes": "",
        "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
        "continuity": "resumed", "outcome": "idle", "probe": false,
        "conversation_ref": conversation});
    let written = call(
        &runtime,
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        &orchestrator(),
    )
    .unwrap();
    // Core settles `continuity` on admission (no saved conversation here), so
    // assert the reference the checkpoint must carry rather than the whole record.
    assert_eq!(written["checkpoint"]["conversation_ref"], conversation);
}

fn relay_returns_comment_and_answer_matching_the_advertised_output() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, _) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let quote = "Ship CSV first.";
    let relayed = call(
        &runtime,
        "orbit.resident.relay",
        json!({"task_id": id, "quote": quote,
               "source": {"human": "daniel", "via": "chat", "said_at": "2026-11-02T10:00:00Z"},
               "orchestrator": "sol", "model": "claude"}),
        &orchestrator(),
    )
    .unwrap();

    let mut keys: Vec<&str> = relayed
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["answer", "comment", "task_id"]);
    assert_eq!(relayed["task_id"], id);
    let comments = task::get_task_comments(runtime.stored(), &id).unwrap();
    assert_eq!(relayed["comment"]["index"], comments.len());
    assert!(relayed["comment"]["at"].is_string());
    assert!(relayed["comment"]["by"].is_string());
    assert_eq!(relayed["answer"]["kind"], "resident.answer");
    assert_eq!(relayed["answer"]["mandate"], id);
    assert_eq!(relayed["answer"]["quote"], quote);
    assert_eq!(relayed["answer"]["source"]["human"], "daniel");
    assert!(relayed["answer"]["relayed_by"].is_object());
    let stored: Value = serde_json::from_str(&comments.last().unwrap().message).unwrap();
    assert_eq!(stored, relayed["answer"], "answer is the record as written");
}

fn resident_tagged_feature_tasks_warn_without_mandate_and_stay_out_of_resident_lists() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let workspace = runtime.base().workspace_id().unwrap();
    let repo_root = root.path().join("repo");

    // Step 1: filing a feature task tagged `resident` warns about the missing
    // mandate and leaves it out of resident membership and card lists.
    let added = call(
        &runtime,
        "orbit.task.add",
        json!({
            "title": "Resident feature task without a mandate",
            "description": "Track work about residents rather than a resident mandate.",
            "complexity": "low",
            "type": "feature",
            "tags": ["resident"],
            "workspace": workspace,
        }),
        &operator(),
    )
    .unwrap();
    let feature_id = added["id"].as_str().unwrap().to_string();
    let add_warnings = added["warnings"].as_array().expect("warnings on task.add");
    assert!(
        add_warnings.iter().any(|warning| {
            warning.as_str().is_some_and(|text| {
                text.contains("resident/mandate.json") && text.contains("not a resident")
            })
        }),
        "expected missing-mandate warning on task.add, got {added}"
    );

    // Step 2: adding the `resident` tag on an update also warns once, while an
    // unrelated update afterward does not repeat it.
    let updated_base = call(
        &runtime,
        "orbit.task.add",
        json!({
            "title": "Ordinary feature task",
            "description": "Tagged later with resident.",
            "complexity": "low",
            "type": "feature",
            "workspace": workspace,
        }),
        &operator(),
    )
    .unwrap();
    let has_mandate_warning = |response: &Value| {
        response["warnings"].as_array().is_some_and(|warnings| {
            warnings.iter().any(|warning| {
                warning.as_str().is_some_and(|text| {
                    text.contains("resident/mandate.json") && text.contains("not a resident")
                })
            })
        })
    };
    let updated_id = updated_base["id"].as_str().unwrap().to_string();
    assert!(
        !has_mandate_warning(&updated_base),
        "ordinary task.add should not emit missing-mandate warning: {updated_base}"
    );
    let tagged = call(
        &runtime,
        "orbit.task.update",
        json!({"id": updated_id, "tags": ["resident"]}),
        &operator(),
    )
    .unwrap();
    assert!(
        has_mandate_warning(&tagged),
        "expected missing-mandate warning on task.update, got {tagged}"
    );
    let unrelated = call(
        &runtime,
        "orbit.task.update",
        json!({"id": updated_id, "title": "Ordinary feature task (edited)"}),
        &operator(),
    )
    .unwrap();
    assert!(
        !has_mandate_warning(&unrelated),
        "unrelated edit after tag is already present should not repeat warning: {unrelated}"
    );

    // A task tagged `resident` with an invalid mandate artifact is also excluded.
    let invalid_artifact_id = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Broken mandate task".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    task::update_task_as_human(
        &runtime,
        &invalid_artifact_id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                "{\"schema\": \"resident.mandate/v1\"}",
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();

    // Neither feature task nor the invalid-mandate task appears in resident
    // membership (`orbit.resident.list`), card reads, or the digest.
    for include_ended in [false, true] {
        let listed = call(
            &runtime,
            "orbit.resident.list",
            json!({"include_ended": include_ended}),
            &operator(),
        )
        .unwrap();
        assert_eq!(
            listed["count"], 0,
            "include_ended={include_ended}: {listed}"
        );
        assert_eq!(listed["mandates"], json!([]));
    }
    assert!(
        resident::list_resident_mandate_cards(&runtime, true)
            .unwrap()
            .is_empty(),
        "resident cards must exclude tagged tasks without a valid mandate"
    );
    let digested = call(&runtime, "orbit.resident.digest", json!({}), &operator()).unwrap();
    assert_eq!(digested["residents"], json!([]));

    // Completing the two-write creation route (task.add, then artifact put of
    // `resident/mandate.json`) turns `feature_id` into an active resident.
    let mandate_path = repo_root.join(".orbit/tmp/mandate.json");
    std::fs::create_dir_all(mandate_path.parent().unwrap()).unwrap();
    std::fs::write(
        &mandate_path,
        json!({
            "schema": "resident.mandate/v1",
            "goal": "Deliver the two-write creation route",
            "exit_criteria": ["Everything is green"],
            "workspaces": [workspace],
            "crew": "sol",
            "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
        })
        .to_string(),
    )
    .unwrap();
    call(
        &runtime,
        "orbit.task.artifact",
        json!({
            "action": "put",
            "id": feature_id,
            "path": "resident/mandate.json",
            "source_path": mandate_path,
        }),
        &operator(),
    )
    .unwrap();

    let listed = call(&runtime, "orbit.resident.list", json!({}), &operator()).unwrap();
    assert_eq!(listed["count"], 1, "{listed}");
    assert_eq!(listed["mandates"][0]["task_id"], feature_id);
    assert_eq!(listed["mandates"][0]["state"], "active");

    let cards = resident::list_resident_mandate_cards(&runtime, true).unwrap();
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["task_id"], feature_id);
    assert_eq!(cards[0]["state"], "active");
}

fn default_rights_enforces_widening_rule_and_grants_mandates() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let orbit = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();

    // Native operator runtime (human at a terminal, no agent context).
    let operator_runtime = {
        let _guard = orbit_common::test_env::scoped([
            ("ORBIT_OPERATOR", Some("1")),
            ("ORBIT_ACTOR", Some("human:alice")),
            ("ORBIT_AGENT_NAME", None::<&str>),
            ("ORBIT_AGENT_CREW", None::<&str>),
            ("ORBIT_AGENT_MODEL", None::<&str>),
            ("ORBIT_RUN_ID", None::<&str>),
            ("ORBIT_JOB_ID", None::<&str>),
            ("ORBIT_IS_AGENT", None::<&str>),
            ("CLAUDECODE", None::<&str>),
            ("CODEX_THREAD_ID", None::<&str>),
            ("GEMINI_CLI", None::<&str>),
        ]);
        orbit_core::composition::from_roots(&global, &orbit).unwrap()
    };
    let operator_core = orbit_core::composition::core_for_command(operator_runtime.clone());

    // 1. Refuse unknown enum values and wrong value shapes.
    let invalid_right = config::set_key(
        &operator_runtime,
        "resident.default_rights",
        &json!(["invented_right"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .expect_err("unknown right must be refused");
    assert!(
        invalid_right
            .to_string()
            .contains("resident.default_rights"),
        "{invalid_right}"
    );
    let wrong_shape = config::set_key(
        &operator_runtime,
        "resident.default_rights",
        &json!("dispatch"),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .expect_err("scalar string must be refused");
    assert!(
        wrong_shape.to_string().contains("resident.default_rights"),
        "{wrong_shape}"
    );

    // 2. Empty key leaves a mandate granted from it observe-only.
    let (empty_mandate_id, _) = mandate(&operator_runtime, "2030-01-01T00:00:00Z");
    let empty_grant =
        resident::grant_resident_authority_from_default_rights(&operator_core, &empty_mandate_id)
            .unwrap();
    assert_eq!(empty_grant.outcome, "unchanged");
    assert!(empty_grant.authority.rights.is_empty());
    assert_eq!(
        show(&operator_runtime, &empty_mandate_id)["effective_authority"]["rights"],
        json!([])
    );

    // 3. Non-terminal caller adding a right raises a request and changes nothing.
    let mut non_terminal = ResidentGrantCaller {
        model: Some("claude".into()),
        orchestrator: Some("sol".into()),
        ..Default::default()
    };
    non_terminal.session = orchestrator();
    let requested = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &json!(["dispatch", "promote"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let first_req = requested
        .request
        .as_deref()
        .cloned()
        .expect("widening from non-terminal caller raises a request");
    assert_eq!(first_req.gate.as_str(), "resident_authority");
    assert_eq!(requested.new_value, json!([]));
    assert!(!requested.deduplicated);

    // Identical ask deduplicates to the open request.
    let again = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &json!(["dispatch", "promote"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    assert!(again.deduplicated);
    assert_eq!(again.request.as_ref().unwrap().id, first_req.id);

    // Rejecting leaves the key unchanged.
    task::answer_decision_request_as_human(
        &operator_runtime,
        &first_req.id,
        "reject",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let after_reject = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &json!(["dispatch"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let second_req = after_reject.request.expect("new ask opens fresh request");
    assert_eq!(after_reject.new_value, json!([]));

    // Human answering grant applies the widened key and records the human setter.
    task::answer_decision_request_as_human(
        &operator_runtime,
        &second_req.id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();

    let (granted_after_decision_id, _) = mandate(&operator_runtime, "2030-01-01T00:00:00Z");
    let granted_outcome = resident::grant_resident_authority_from_default_rights(
        &operator_core,
        &granted_after_decision_id,
    )
    .unwrap();
    assert_eq!(granted_outcome.outcome, "granted");
    assert_eq!(
        granted_outcome.authority.rights,
        vec![ResidentRight::Dispatch]
    );
    let decision_entry = &granted_outcome.authority.granted[0];
    assert_eq!(decision_entry.via, "default_rights");
    assert_eq!(decision_entry.config_revision, Some(1));
    assert_eq!(decision_entry.by, "human:daniel");

    // 4. Human at terminal widens immediately without a request.
    let operator_caller = ResidentGrantCaller::default();
    let widened = config::set_key_for_caller(
        &operator_core,
        &operator_caller,
        "resident.default_rights",
        &json!(["dispatch", "promote"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    assert!(widened.request.is_none());
    assert_eq!(widened.new_value, json!(["dispatch", "promote"]));

    let (operator_mandate_id, _) = mandate(&operator_runtime, "2030-01-01T00:00:00Z");
    let op_grant = resident::grant_resident_authority_from_default_rights(
        &operator_core,
        &operator_mandate_id,
    )
    .unwrap();
    assert_eq!(op_grant.outcome, "granted");
    assert_eq!(
        op_grant.authority.rights,
        vec![ResidentRight::Dispatch, ResidentRight::Promote]
    );
    let op_entry = &op_grant.authority.granted[0];
    assert_eq!(op_entry.via, "default_rights");
    assert_eq!(op_entry.config_revision, Some(2));
    assert_eq!(op_entry.by, "human:alice");
    let shown = show(&operator_runtime, &operator_mandate_id);
    assert_eq!(
        shown["authority"]["granted"][0]["via"],
        json!("default_rights")
    );
    assert_eq!(
        shown["authority"]["granted"][0]["config_revision"],
        json!(2)
    );
    assert_eq!(shown["authority"]["granted"][0]["by"], json!("human:alice"));

    // 5. Removing a right narrows immediately even for a non-terminal caller.
    let narrowed = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &json!(["promote"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    assert!(narrowed.request.is_none());
    assert_eq!(narrowed.new_value, json!(["promote"]));

    // Clearing the key is also narrowing when effective becomes empty.
    let cleared = config::unset_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        ConfigScope::Workspace,
    )
    .unwrap();
    assert!(cleared.request.is_none());
    assert_eq!(cleared.new_value, json!([]));

    let (post_clear_id, _) = mandate(&operator_runtime, "2030-01-01T00:00:00Z");
    let post_clear =
        resident::grant_resident_authority_from_default_rights(&operator_core, &post_clear_id)
            .unwrap();
    assert_eq!(post_clear.outcome, "unchanged");
    assert!(post_clear.authority.rights.is_empty());

    // 6. Rights already effective from the global file cannot be pinned into
    // the workspace file by a non-terminal caller, even though the effective
    // value does not change.
    let both = json!(["dispatch", "merge"]);
    config::set_key_for_caller(
        &operator_core,
        &operator_caller,
        "resident.default_rights",
        &both,
        ConfigScope::Global,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let workspace_config = orbit.join("config.toml");
    let workspace_witness = orbit.join("resident-default-rights.json");
    let config_before = std::fs::read(&workspace_config).unwrap();
    let witness_before = std::fs::read(&workspace_witness).ok();
    let pinned = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &both,
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let pin_req = pinned
        .request
        .as_deref()
        .cloned()
        .expect("pinning inherited rights raises a request");
    assert_eq!(pin_req.gate.as_str(), "resident_authority");
    assert!(!pinned.deduplicated);
    assert_eq!(std::fs::read(&workspace_config).unwrap(), config_before);
    assert_eq!(std::fs::read(&workspace_witness).ok(), witness_before);
    let pinned_again = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &both,
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    assert!(pinned_again.deduplicated);
    assert_eq!(pinned_again.request.as_ref().unwrap().id, pin_req.id);
    assert_eq!(std::fs::read(&workspace_config).unwrap(), config_before);
    assert_eq!(std::fs::read(&workspace_witness).ok(), witness_before);

    // A non-terminal caller still removes rights from a workspace value that
    // is already set, and a later grant from the key receives the narrower one.
    config::set_key_for_caller(
        &operator_core,
        &operator_caller,
        "resident.default_rights",
        &both,
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let trimmed = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &json!(["dispatch"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    assert!(trimmed.request.is_none());
    assert_eq!(trimmed.new_value, json!(["dispatch"]));
    let (trimmed_id, _) = mandate(&operator_runtime, "2030-01-01T00:00:00Z");
    let trimmed_grant =
        resident::grant_resident_authority_from_default_rights(&operator_core, &trimmed_id)
            .unwrap();
    assert_eq!(trimmed_grant.outcome, "granted");
    assert_eq!(
        trimmed_grant.authority.rights,
        vec![ResidentRight::Dispatch]
    );
}

fn widening_request_shows_all_newly_effective_combinations() {
    use orbit_common::OrbitError;
    use orbit_core::runtime::workspace::catalog::{
        FederatedWorkspaceTarget, WorkspaceCatalog, WorkspaceScope,
    };
    use std::sync::Arc;

    struct TwoWorkspaces {
        targets: Vec<FederatedWorkspaceTarget>,
        runtimes: Vec<Run>,
    }

    impl WorkspaceCatalog for TwoWorkspaces {
        fn resolve_scope(
            &self,
            scope: &WorkspaceScope,
        ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError> {
            Ok(match scope {
                WorkspaceScope::Selectors(selectors) => self
                    .targets
                    .iter()
                    .filter(|target| {
                        selectors.iter().any(|selector| {
                            selector == &target.workspace_id || selector == &target.name
                        })
                    })
                    .cloned()
                    .collect(),
                _ => self.targets.clone(),
            })
        }

        fn open(
            &self,
            target: &FederatedWorkspaceTarget,
        ) -> Result<orbit_runtime::Stored, OrbitError> {
            let index = self
                .targets
                .iter()
                .position(|known| known.workspace_id == target.workspace_id)
                .unwrap();
            Ok(self.runtimes[index].stored().clone())
        }
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime_a = runtime_at(root.path());
    let global_b = root.path().join("home-b/.orbit");
    let orbit_b = root.path().join("repo-b/.orbit");
    std::fs::create_dir_all(&global_b).unwrap();
    std::fs::create_dir_all(&orbit_b).unwrap();
    std::fs::write(orbit_b.join("config.toml"), CONFIG).unwrap();
    let runtime_b = orbit_core::composition::from_roots(&global_b, &orbit_b).unwrap();
    let ws_a = runtime_a.base().workspace_id().unwrap();
    let ws_b = runtime_b.base().workspace_id().unwrap();
    assert_ne!(ws_a, ws_b);

    let catalog = Arc::new(TwoWorkspaces {
        targets: vec![
            FederatedWorkspaceTarget {
                workspace_id: ws_a.clone(),
                name: runtime_a.base().workspace_label(),
                repo_root: root.path().join("repo"),
            },
            FederatedWorkspaceTarget {
                workspace_id: ws_b.clone(),
                name: "repo-b".into(),
                repo_root: root.path().join("repo-b"),
            },
        ],
        runtimes: vec![runtime_a.clone(), runtime_b],
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(runtime_a, catalog);

    let new_two_ws_mandate = |title: &str| {
        let id = task::add_task(
            &runtime,
            TaskAddParams {
                title: title.into(),
                tags: vec!["resident".into()],
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string();
        let body = json!({
            "schema": "resident.mandate/v1",
            "goal": "Cover both workspaces",
            "exit_criteria": ["Done"],
            "deadline": "2030-01-01T00:00:00Z",
            "workspaces": [ws_a, ws_b],
            "crew": "sol",
            "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
        });
        task::update_task_as_human(
            &runtime,
            &id,
            TaskUpdateParams {
                upsert_artifacts: vec![TaskArtifact::from_text(
                    "resident/mandate.json",
                    body.to_string(),
                )],
                ..Default::default()
            },
            "human:daniel".into(),
        )
        .unwrap();
        id
    };

    // 1. Mixed widening of nonempty authority: holds `dispatch` in `ws_a`,
    //    requests `promote` and `ws_b`. Approval grants `promote` in both
    //    `ws_a` and `ws_b` AND existing `dispatch` in `ws_b`.
    let mixed_id = new_two_ws_mandate("Mixed widening scope");
    call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": mixed_id, "add": ["dispatch"], "workspaces": [ws_a]}),
        &operator(),
    )
    .unwrap();
    let raised = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": mixed_id,
            "add": ["promote"],
            "workspaces": [ws_b],
            "quote": "allow promote and workspace B",
            "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(raised["outcome"], "requested");
    let question = raised["request"]["summary"].as_str().unwrap();
    assert_eq!(
        question,
        format!(
            "Grant promote in {ws_a}, {ws_b} and existing dispatch in {ws_b} to the resident for {mixed_id}?"
        )
    );
    let request_id = raised["request"]["id"].as_str().unwrap().to_string();
    task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &mixed_id)["effective_authority"];
    assert_eq!(effective["rights"], json!(["dispatch", "promote"]));
    assert_eq!(effective["workspaces"], json!([ws_a, ws_b]));

    // A stored workspace may be dormant when a right is requested, then
    // restored without changing the authority revision.
    let dormant_id = new_two_ws_mandate("Dormant workspace scope");
    call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": dormant_id, "add": ["dispatch"], "workspaces": [ws_a, ws_b]}),
        &operator(),
    )
    .unwrap();
    let edit_mandate = |workspaces: Value| {
        let body = json!({
            "schema": "resident.mandate/v1", "goal": "Cover workspaces",
            "exit_criteria": ["Done"], "deadline": "2030-01-01T00:00:00Z",
            "workspaces": workspaces, "crew": "sol",
            "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
        });
        task::update_task_as_human(
            &runtime,
            &dormant_id,
            TaskUpdateParams {
                upsert_artifacts: vec![TaskArtifact::from_text(
                    "resident/mandate.json",
                    body.to_string(),
                )],
                ..Default::default()
            },
            "human:daniel".into(),
        )
        .unwrap();
    };
    edit_mandate(json!([ws_a]));
    let ask = json!({
        "task_id": dormant_id, "add": ["promote"],
        "quote": "allow promotion", "model": "claude"
    });
    let first = call(
        &runtime,
        "orbit.resident.grant",
        ask.clone(),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(
        first["request"]["summary"],
        format!("Grant promote in {ws_a}, {ws_b} to the resident for {dormant_id}?")
    );
    let first_id = first["request"]["id"].as_str().unwrap();

    // Seed the question persisted by the old implementation and verify it
    // cannot be approved or reused even after the mandate is restored.
    let mut legacy = task::get_task_decision_requests(&runtime, &dormant_id)
        .unwrap()
        .into_iter()
        .find(|request| request.id == first_id)
        .unwrap();
    task::answer_decision_request_as_human(
        &runtime,
        first_id,
        "reject",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    legacy.id = format!("{first_id}-legacy");
    legacy.summary = Some(format!(
        "Grant promote in {ws_a} to the resident for {dormant_id}?"
    ));
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &dormant_id,
            orbit_engine::TaskAutomationUpdate {
                append_history: vec![legacy.history_entry("codex")],
                ..Default::default()
            },
        )
        .unwrap();
    let renewed = call(
        &runtime,
        "orbit.resident.grant",
        ask.clone(),
        &orchestrator(),
    )
    .unwrap();
    assert_ne!(renewed["request"]["id"], legacy.id);
    assert_eq!(renewed["request"]["summary"], first["request"]["summary"]);
    edit_mandate(json!([ws_a, ws_b]));
    let reused = call(&runtime, "orbit.resident.grant", ask, &orchestrator()).unwrap();
    assert_eq!(reused["deduplicated"], true);
    assert_eq!(reused["request"]["id"], renewed["request"]["id"]);
    let error = task::answer_decision_request_as_human(
        &runtime,
        &legacy.id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap_err();
    assert!(error.to_string().contains("does not disclose"), "{error}");
    assert_eq!(
        show(&runtime, &dormant_id)["effective_authority"]["rights"],
        json!(["dispatch"])
    );
    task::answer_decision_request_as_human(
        &runtime,
        renewed["request"]["id"].as_str().unwrap(),
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &dormant_id)["effective_authority"];
    assert_eq!(effective["rights"], json!(["dispatch", "promote"]));
    assert_eq!(effective["workspaces"], json!([ws_a, ws_b]));

    // 2. Rights-only widening: holds `dispatch`, `promote` in `ws_a`, `ws_b`,
    //    requests `recover`. Approval grants `recover` across both workspaces.
    let raised = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": mixed_id,
            "add": ["recover"],
            "quote": "allow recovery in covered workspaces",
            "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(
        raised["request"]["summary"].as_str().unwrap(),
        format!("Grant recover in {ws_a}, {ws_b} to the resident for {mixed_id}?")
    );
    let request_id = raised["request"]["id"].as_str().unwrap().to_string();
    task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &mixed_id)["effective_authority"];
    assert_eq!(
        effective["rights"],
        json!(["dispatch", "promote", "recover"])
    );
    assert_eq!(effective["workspaces"], json!([ws_a, ws_b]));

    // 3. Workspace-only widening of nonempty authority: holds `dispatch` in `ws_a`,
    //    requests `ws_b` only. Approval gives existing `dispatch` in `ws_b`.
    let ws_only_id = new_two_ws_mandate("Workspace-only widening scope");
    call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": ws_only_id, "add": ["dispatch"], "workspaces": [ws_a]}),
        &operator(),
    )
    .unwrap();
    let raised = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": ws_only_id,
            "workspaces": [ws_b],
            "quote": "cover workspace B too",
            "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(
        raised["request"]["summary"].as_str().unwrap(),
        format!("Grant existing dispatch in {ws_b} to the resident for {ws_only_id}?")
    );
    let request_id = raised["request"]["id"].as_str().unwrap().to_string();
    task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &ws_only_id)["effective_authority"];
    assert_eq!(effective["rights"], json!(["dispatch"]));
    assert_eq!(effective["workspaces"], json!([ws_a, ws_b]));

    // 4. Workspace-only widening with no rights yet, followed by mixed widening
    //    adding a right and second workspace.
    let empty_id = new_two_ws_mandate("Empty then mixed widening scope");
    let raised = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": empty_id,
            "workspaces": [ws_a],
            "quote": "add workspace A first",
            "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(
        raised["request"]["summary"].as_str().unwrap(),
        format!("Grant no rights in {ws_a} to the resident for {empty_id}?")
    );
    let request_id = raised["request"]["id"].as_str().unwrap().to_string();
    task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &empty_id)["effective_authority"];
    assert_eq!(effective["rights"], json!([]));
    assert_eq!(effective["workspaces"], json!([ws_a]));

    let raised = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": empty_id,
            "add": ["dispatch"],
            "workspaces": [ws_b],
            "quote": "grant dispatch and workspace B",
            "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(
        raised["request"]["summary"].as_str().unwrap(),
        format!("Grant dispatch in {ws_a}, {ws_b} to the resident for {empty_id}?")
    );
    let request_id = raised["request"]["id"].as_str().unwrap().to_string();
    task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &empty_id)["effective_authority"];
    assert_eq!(effective["rights"], json!(["dispatch"]));
    assert_eq!(effective["workspaces"], json!([ws_a, ws_b]));
}

fn grant_request_reuse_ignores_workspace_order() {
    use orbit_common::OrbitError;
    use orbit_core::runtime::workspace::catalog::{
        FederatedWorkspaceTarget, WorkspaceCatalog, WorkspaceScope,
    };
    use std::sync::Arc;

    struct TwoWorkspaces {
        targets: Vec<FederatedWorkspaceTarget>,
        runtimes: Vec<Run>,
    }

    impl WorkspaceCatalog for TwoWorkspaces {
        fn resolve_scope(
            &self,
            scope: &WorkspaceScope,
        ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError> {
            Ok(match scope {
                WorkspaceScope::Selectors(selectors) => self
                    .targets
                    .iter()
                    .filter(|target| {
                        selectors.iter().any(|selector| {
                            selector == &target.workspace_id || selector == &target.name
                        })
                    })
                    .cloned()
                    .collect(),
                _ => self.targets.clone(),
            })
        }

        fn open(
            &self,
            target: &FederatedWorkspaceTarget,
        ) -> Result<orbit_runtime::Stored, OrbitError> {
            let index = self
                .targets
                .iter()
                .position(|known| known.workspace_id == target.workspace_id)
                .unwrap();
            Ok(self.runtimes[index].stored().clone())
        }
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime_a = runtime_at(root.path());
    let global_b = root.path().join("home-b/.orbit");
    let orbit_b = root.path().join("repo-b/.orbit");
    std::fs::create_dir_all(&global_b).unwrap();
    std::fs::create_dir_all(&orbit_b).unwrap();
    std::fs::write(orbit_b.join("config.toml"), CONFIG).unwrap();
    let runtime_b = orbit_core::composition::from_roots(&global_b, &orbit_b).unwrap();
    let ws_a = runtime_a.base().workspace_id().unwrap();
    let ws_b = runtime_b.base().workspace_id().unwrap();
    assert_ne!(ws_a, ws_b);

    let catalog = Arc::new(TwoWorkspaces {
        targets: vec![
            FederatedWorkspaceTarget {
                workspace_id: ws_a.clone(),
                name: runtime_a.base().workspace_label(),
                repo_root: root.path().join("repo"),
            },
            FederatedWorkspaceTarget {
                workspace_id: ws_b.clone(),
                name: "repo-b".into(),
                repo_root: root.path().join("repo-b"),
            },
        ],
        runtimes: vec![runtime_a.clone(), runtime_b],
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(runtime_a, catalog);

    let id = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Order-insensitive grant reuse".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Cover both workspaces",
        "exit_criteria": ["Done"],
        "deadline": "2030-01-01T00:00:00Z",
        "workspaces": [ws_a, ws_b],
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        &runtime,
        &id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();

    let first = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": id, "add": ["dispatch"],
            "workspaces": [ws_a, ws_b],
            "quote": QUOTE, "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(first["outcome"], "requested");
    assert!(first.get("deduplicated").is_none());
    let request_id = first["request"]["id"].as_str().unwrap().to_string();

    let second = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": id, "add": ["dispatch"],
            "workspaces": [ws_b, ws_a],
            "quote": QUOTE, "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(second["outcome"], "requested");
    assert_eq!(second["deduplicated"], true);
    assert_eq!(second["request"]["id"].as_str().unwrap(), request_id);
    assert_eq!(
        show(&runtime, &id)["open_requests"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &id)["effective_authority"];
    assert_eq!(effective["rights"], json!(["dispatch"]));
    assert_eq!(effective["workspaces"], json!([ws_a, ws_b]));
}

crate::scenario_table!(
    resident_authority,
    relay_returns_comment_and_answer_matching_the_advertised_output,
    stopped_mandate_refuses_pending_grant_but_allows_rejection,
    stopped_mandate_refuses_new_widening_and_allows_narrowing,
    resident_sensitive_checkpoint_is_refused_without_writes,
    resident_checkpoint_admits_conversation_ref_exported_as_codex_session_id,
    resident_stale_comment_is_refused_without_writes,
    agent_widening_is_a_request_the_human_answers,
    dashboard_grant_splits_a_mixed_form_and_answers_its_request,
    rejected_or_superseded_requests_change_nothing,
    any_task_writer_narrows_and_is_recorded,
    losing_the_resident_tag_clears_effective_authority_but_keeps_history,
    resident_tagged_feature_tasks_warn_without_mandate_and_stay_out_of_resident_lists,
    default_rights_enforces_widening_rule_and_grants_mandates,
    widening_request_shows_all_newly_effective_combinations,
    grant_request_reuse_ignores_workspace_order,
);
