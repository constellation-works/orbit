//! `orbit_resident_control` on the operator MCP surface: an operator-authorized
//! session pauses, resumes, stops and wakes a mandate, the history records the
//! reason and `by_session`, and a role that does not serve the tool refuses it.

use super::*;

/// A tagged mandate task carrying a valid `resident/mandate.json`.
fn add_mandate(workspace: &McpWorkspace, client: &mut McpClient) -> String {
    let workspace_id = orbit_workspace_id(workspace);
    let task = client.add_task_with(
        "[orchestration]: control fixture - sol",
        json!({"tags": ["resident"]}),
    );
    let id = id_of(&task);
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Hold the line",
        "exit_criteria": ["Stopped by an operator session"],
        "workspaces": [workspace_id],
        "watch": {"tasks": [], "tags": ["control-fixture"]},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    let source = workspace.work.join(".orbit/tmp/mandate.json");
    std::fs::create_dir_all(source.parent().expect("tmp dir")).expect("create tmp dir");
    std::fs::write(&source, body.to_string()).expect("write mandate");
    client.call_tool_ok(
        "orbit_task_artifact",
        json!({
            "action": "put",
            "id": id,
            "path": "resident/mandate.json",
            "source_path": ".orbit/tmp/mandate.json",
        }),
    );
    id
}

/// The workspace id a mandate names, from the CLI's own listing.
fn orbit_workspace_id(workspace: &McpWorkspace) -> String {
    let shown = workspace.run_ok(&["workspace", "show", "--json"]);
    let value: Value = serde_json::from_str(&stdout(&shown)).expect("workspace show JSON");
    value["id"]
        .as_str()
        .or_else(|| value["workspace"]["id"].as_str())
        .unwrap_or_else(|| panic!("workspace id in {value}"))
        .to_string()
}

#[test]
fn an_operator_session_controls_a_mandate_and_the_history_records_who() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--operator"]);
    assert!(
        client.advertised().contains("orbit_resident_control"),
        "the operator surface must advertise the resident control tool"
    );
    let listed = client.advertised();
    for sibling in [
        "orbit_resident_grant",
        "orbit_resident_relay",
        "orbit_resident_show",
        "orbit_resident_list",
        "orbit_resident_checkpoint",
    ] {
        assert!(
            !listed.contains(sibling),
            "{sibling} must stay out of the operator surface"
        );
    }
    let mandate = add_mandate(&workspace, &mut client);

    for (action, extra) in [
        ("pause", json!({})),
        ("resume", json!({})),
        ("wake", json!({"status_request": true})),
        ("stop", json!({})),
    ] {
        let reason = format!("operator {action} for the control test");
        let session = format!("capt-{action}");
        let mut input = json!({
            "action": action,
            "task_id": mandate,
            "reason": reason,
            "by_session": session,
        });
        for (key, value) in extra.as_object().into_iter().flatten() {
            input[key] = value.clone();
        }
        let outcome = client.call_tool_ok("orbit_resident_control", input);
        assert_eq!(outcome["action"], action, "{outcome}");
        let history = tool_ok_at(
            &workspace.work,
            &workspace.home,
            "orbit.resident.show",
            json!({"task_id": mandate}),
        );
        let shown: Value = serde_json::from_str(&stdout(&history)).expect("resident show JSON");
        let last = &shown["control"]["last"];
        assert_eq!(last["action"], action, "{shown}");
        assert_eq!(last["reason"], reason, "{shown}");
        assert_eq!(last["by_session"], session, "{shown}");
    }

    // `reason` is required.
    client.call_tool_err(
        "orbit_resident_control",
        json!({"action": "wake", "task_id": mandate, "reason": " "}),
    );
}

#[test]
fn a_role_that_does_not_serve_the_tool_refuses_it_by_name() {
    let workspace = McpWorkspace::init();
    for (case, args) in [
        ("default agent", &[][..]),
        ("agent role", &["--role", "agent"][..]),
        ("operator reader", &["--operator", "--role", "reader"][..]),
    ] {
        let mut client = workspace.serve_with_args(args);
        assert!(
            !client.advertised().contains("orbit_resident_control"),
            "{case}: the tool must not be advertised"
        );
        let refused = client.assert_tool_error(
            "orbit_resident_control",
            json!({"action": "stop", "task_id": "ORB-1", "reason": "no"}),
            "toolset_not_enabled",
        );
        assert_eq!(refused["toolset"], "resident", "{case}: {refused}");
    }
}

/// The capability check is the CLI's own: a caller that is neither a session
/// nor an agent, an operator or a person at a terminal resolves as `unknown`
/// and is refused, which is the refusal the operator MCP tool exists to avoid.
#[test]
fn an_unidentified_shell_is_refused_capability_denied() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--operator"]);
    let mandate = add_mandate(&workspace, &mut client);
    let refused = workspace.run(&[
        "resident",
        "control",
        &mandate,
        "stop",
        "--reason",
        "no identity",
    ]);
    assert!(!refused.status.success(), "{}", stdout(&refused));
    let text = stderr(&refused);
    assert!(text.contains("capability denied"), "{text}");
    assert!(text.contains("resolved as `unknown`"), "{text}");
}
