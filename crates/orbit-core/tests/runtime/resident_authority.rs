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
use orbit_core::runtime::OrbitRuntime;
use orbit_types::task::TaskArtifact;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::ResidentRight;
use serde_json::{Value, json};
use std::path::Path;

const CONFIG: &str =
    "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n";

const QUOTE: &str = "you may dispatch in this workspace, not merge";

fn runtime_at(root: &Path) -> OrbitRuntime {
    crate::scenarios::require_isolated_mutable_fixture("resident_authority::runtime_at");
    let global = root.join("home/.orbit");
    let orbit = root.join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    OrbitRuntime::from_roots(&global, &orbit).unwrap()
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
    runtime: &OrbitRuntime,
    tool: &str,
    input: Value,
    session: &ToolSessionContext,
) -> Result<Value, String> {
    runtime
        .execute_tool_command_dispatch_with_session_context(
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
fn mandate(runtime: &OrbitRuntime, deadline: &str) -> (String, String) {
    let workspace = runtime.workspace_id().unwrap();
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

fn show(runtime: &OrbitRuntime, id: &str) -> Value {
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
        "actions": [], "decisions": [], "requests": [], "costs": [], "notes": "",
        "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
        "continuity": "off", "outcome": "idle", "probe": false});
    // The old public comment boundary accepted this dead cycle verbatim.
    // Compare all durable task state, not just the checkpoint read model.
    let snapshot = || {
        (
            task::get_task(&runtime, &id).unwrap(),
            task::get_task_comments(&runtime, &id).unwrap(),
            task::get_task_history(&runtime, &id).unwrap(),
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
    let comments = task::get_task_comments(&runtime, &id).unwrap();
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
    record["costs"] = json!([{"kind": "manual_step", "what": "Checked the schema", "minutes": 1, "retries": 0, "slot_minutes": 0, "wished": "Automatic schema check", "signature": "manual-schema-check"}]);
    record["costs"].as_array_mut().unwrap().push(
        json!({"kind":"wait", "what":"Waited on CI", "minutes":2, "retries":0, "slot_minutes":0, "wished":null, "signature":null}),
    );
    let written = call(
        &runtime,
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(written["checkpoint"], record);
    let ledger = call(&runtime, "orbit.evolution.list", json!({}), &operator()).unwrap();
    assert_eq!(
        ledger["count"], 1,
        "checkpoint costs must reach the capability-gap ledger"
    );
    assert_eq!(ledger["records"][0]["minutes"], 1);
    assert_eq!(
        runtime
            .sqlite_store()
            .unwrap()
            .read()
            .unwrap()
            .evolution()
            .list_costs(&runtime.workspace_id().unwrap())
            .unwrap()
            .len(),
        2,
        "every checkpoint cost, including unsigned costs, is retained"
    );
    orbit_core::app::evolution::reconcile_evolution_checkpoint(&runtime, &id).unwrap();
    let ledger_again = call(&runtime, "orbit.evolution.list", json!({}), &operator()).unwrap();
    assert_eq!(
        ledger_again, ledger,
        "checkpoint projection replay must not duplicate costs"
    );
    evolution_corroboration_and_suppression(&runtime, &id, &ledger["records"][0]);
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
        "actions": [], "decisions": [], "requests": [], "costs": [], "notes": "",
        "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
        "continuity": "off", "outcome": "idle", "probe": false});
    let snapshot = || {
        (
            task::get_task(&runtime, &id).unwrap(),
            task::get_task_comments(&runtime, &id).unwrap(),
            task::get_task_history(&runtime, &id).unwrap(),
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
    let comments = task::get_task_comments(&runtime, &id).unwrap();
    let stored: Value = serde_json::from_str(&comments.last().unwrap().message).unwrap();
    assert_eq!(stored, record, "safe checkpoint text stays verbatim");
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
    let comments = task::get_task_comments(&runtime, &id).unwrap();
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
    let workspace = runtime.workspace_id().unwrap();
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
        OrbitRuntime::from_roots(&global, &orbit).unwrap()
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

crate::scenario_table!(
    resident_authority,
    relay_returns_comment_and_answer_matching_the_advertised_output,
    stopped_mandate_refuses_pending_grant_but_allows_rejection,
    stopped_mandate_refuses_new_widening_and_allows_narrowing,
    resident_sensitive_checkpoint_is_refused_without_writes,
    resident_stale_comment_is_refused_without_writes,
    agent_widening_is_a_request_the_human_answers,
    dashboard_grant_splits_a_mixed_form_and_answers_its_request,
    rejected_or_superseded_requests_change_nothing,
    any_task_writer_narrows_and_is_recorded,
    losing_the_resident_tag_clears_effective_authority_but_keeps_history,
    resident_tagged_feature_tasks_warn_without_mandate_and_stay_out_of_resident_lists,
    default_rights_enforces_widening_rule_and_grants_mandates,
);

fn evolution_corroboration_and_suppression(
    runtime: &OrbitRuntime,
    mandate_id: &str,
    original: &Value,
) {
    let id = original["id"].as_str().unwrap();
    let proposal = task::add_task(
        runtime,
        TaskAddParams {
            title: "Automatic schema checking".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let add = |minutes: u64, slot: u64, mandate: &str| {
        call(runtime, "orbit.evolution.add", json!({"event": {"kind":"manual_step", "what":"Checked the schema", "minutes":minutes, "slot_minutes":slot, "retries":1, "wished":"Automatic schema check", "signature":"manual-schema-check"}, "mandate":mandate}), &orchestrator()).unwrap()
    };
    let second = add(9, 0, &proposal.id);
    assert_eq!(second["record"]["id"], id);
    assert_eq!(second["record"]["occurrence_count"], 2);
    assert_eq!(second["record"]["mandate_count"], 2);
    assert_eq!(second["record"]["minutes"], 10);
    let frictions = runtime.run_tool("orbit.friction.list", json!({})).unwrap();
    assert!(frictions.as_array().is_some_and(|rows| rows.is_empty()));
    let resolved = runtime
        .run_tool("orbit.friction.resolve", json!({"id":id}))
        .unwrap_err()
        .to_string();
    assert!(
        resolved.contains("friction id must match FYYYY-MM-NNN"),
        "evolution cannot be resolved as friction: {resolved}"
    );
    let relation = call(
        runtime,
        "orbit.task.update",
        json!({"id":proposal.id,"relations":[{"type":"resolves","target":id}]}),
        &orchestrator(),
    )
    .unwrap_err();
    assert!(
        relation.contains("must be an ORB-/F-/ADR- id"),
        "friction resolves relations cannot target evolution: {relation}"
    );
    let denied = call(
        runtime,
        "orbit.evolution.decline",
        json!({"id":id}),
        &orchestrator(),
    )
    .unwrap_err();
    assert!(
        denied.contains("is inactive on the agent tool surface"),
        "only the operator may suppress proposals: {denied}"
    );
    orbit_core::app::evolution::decline_evolution_record(runtime, id, 30).unwrap();
    let in_state = |state: &str| {
        call(
            runtime,
            "orbit.evolution.list",
            json!({ "state": state }),
            &operator(),
        )
        .unwrap()["count"]
            .clone()
    };
    assert_eq!(in_state("declined"), 1);
    add(9, 0, mandate_id);
    assert_eq!(
        in_state("declined"),
        1,
        "19 minutes must not double a 10 minute baseline"
    );
    add(0, 1, mandate_id);
    assert_eq!(
        in_state("open"),
        1,
        "minutes plus slot minutes reaching twice the decline baseline reopens the record"
    );
    let all = call(
        runtime,
        "orbit.evolution.list",
        json!({"state":"open"}),
        &operator(),
    )
    .unwrap();
    assert_eq!(all["count"], 1);
    assert_eq!(all["records"][0]["occurrence_count"], 4);
    assert_eq!(all["records"][0]["minutes"], 19);
    assert_eq!(all["records"][0]["slot_minutes"], 1);
    assert_eq!(
        call(
            runtime,
            "orbit.evolution.list",
            json!({"since":"2099-01-01T00:00:00Z"}),
            &operator()
        )
        .unwrap()["count"],
        0
    );
    let unsigned = call(runtime, "orbit.evolution.add", json!({"event":{"kind":"wait", "what":"Waited on CI", "minutes":3, "retries":0, "slot_minutes":0}}), &orchestrator()).unwrap();
    assert!(unsigned["record"].is_null());
    assert_eq!(
        call(runtime, "orbit.evolution.list", json!({}), &operator()).unwrap()["count"],
        1
    );
    let invalid = call(
        runtime,
        "orbit.evolution.add",
        json!({"event":{"kind":"manual_step", "what":"Bad event", "minutes":1, "retries":0, "slot_minutes":0, "wished":"Bad event", "signature":"Wrong_Key"}}),
        &orchestrator(),
    )
    .unwrap_err();
    assert!(
        invalid.contains("`costs.signature` must be a kebab-case key"),
        "a malformed signature is refused by name: {invalid}"
    );
}
