//! Core resident authority widening, narrowing, relay and membership scenarios.

use orbit_core::app::resident;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_types::task::TaskArtifact;
use orbit_types::tool::ToolSessionContext;
use serde_json::{Value, json};

use super::support::{QUOTE, call, mandate, operator, orchestrator, runtime_at, show};

pub(super) fn agent_widening_is_a_request_the_human_answers() {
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

pub(super) fn stopped_mandate_refuses_new_widening_and_allows_narrowing() {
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

pub(super) fn losing_the_resident_tag_clears_effective_authority_but_keeps_history() {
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

pub(super) fn any_task_writer_narrows_and_is_recorded() {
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

pub(super) fn relay_returns_comment_and_answer_matching_the_advertised_output() {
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

pub(super) fn resident_tagged_feature_tasks_warn_without_mandate_and_stay_out_of_resident_lists() {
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
