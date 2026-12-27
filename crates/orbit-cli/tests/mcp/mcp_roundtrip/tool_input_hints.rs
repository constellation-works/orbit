//! The same audit regression inputs over the production MCP stdio transport.

#[path = "../../support/tool_input_hints.rs"]
mod tool_input_hint_cases;

use super::*;

#[test]
fn mcp_missing_records_name_a_recovery_tool_or_field() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--toolset", "decisions"]);
    let task_id = client.add_task("Delivery lookup", "Missing-run recovery fixture");
    for (tool, input, code, hint) in [
        (
            "orbit_task_show",
            json!({"id": "TST-99999999"}),
            "not_found",
            "`orbit_task_list {}`",
        ),
        (
            "orbit_task_show",
            json!({"id": task_id, "field": "delivery", "run_id": "missing-run"}),
            "not_found",
            "ask an operator to check run history",
        ),
        (
            "orbit_decision",
            json!({"action": "show", "id": "missing-request"}),
            "request_not_found",
            "`orbit_decision` with action `list`",
        ),
    ] {
        let error = client.call_tool_err(tool, input);
        assert_eq!(error["code"], code, "{error}");
        assert!(error["message"].as_str().unwrap().contains(hint), "{error}");
    }
}

#[test]
fn mcp_domain_not_found_refusals_repeat_name_and_name_callable_list_tools() {
    let workspace = McpWorkspace::init();
    let mut operator = workspace.serve_with_args(&["--operator", "--toolset", "all"]);

    for (tool, input, code, repeated, expected_mcp, forbidden_cli) in [
        (
            "orbit_auto_task",
            json!({"action": "update", "name": "nope", "enabled": false}),
            "invalid_input",
            "nope",
            "`orbit_auto_task {\"action\":\"list\"}`",
            "orbit auto-task list",
        ),
        (
            "orbit_auto_task",
            json!({"action": "mint", "name": "nope"}),
            "invalid_input",
            "nope",
            "`orbit_auto_task {\"action\":\"list\"}`",
            "orbit auto-task list",
        ),
        (
            "orbit_notice_show",
            json!({"id": "ntc_x"}),
            "notice_not_found",
            "ntc_x",
            "`orbit_notice_list {\"status\":\"all\"}`",
            "orbit notice list",
        ),
        (
            "orbit_notice_close",
            json!({"id": "ntc_x", "reason": "done"}),
            "notice_not_found",
            "ntc_x",
            "`orbit_notice_list {}`",
            "orbit notice list",
        ),
        (
            "orbit_experiment_show",
            json!({"id": "nope"}),
            "invalid_input",
            "nope",
            "`orbit_experiment_list {}`",
            "orbit experiment list",
        ),
        (
            "orbit_experiment_readout",
            json!({"id": "nope"}),
            "invalid_input",
            "nope",
            "`orbit_experiment_list {}`",
            "orbit experiment list",
        ),
        (
            "orbit_friction",
            json!({"action": "update", "id": "F2099-01-001", "status": "triaged"}),
            "not_found",
            "F2099-01-001",
            "`orbit_search {\"kind\":\"friction\"}`",
            "orbit friction list",
        ),
        (
            "orbit_automation_explain",
            json!({"definition": "nope"}),
            "invalid_input",
            "nope",
            "`orbit_auto_task {\"action\":\"list\"}`",
            "orbit auto-task list",
        ),
        (
            "orbit_automation_explain",
            json!({"definition": "routine:nope"}),
            "invalid_input",
            "nope",
            "`orbit_routine_control {\"action\":\"list\",\"workspace\":\"<workspace>\"}`",
            "orbit routine list",
        ),
        (
            "orbit_automation_explain",
            json!({"definition": "auto-task:nope"}),
            "invalid_input",
            "nope",
            "`orbit_auto_task {\"action\":\"list\"}`",
            "orbit auto-task list",
        ),
        (
            "orbit_automation_explain",
            json!({"definition": "job:nope"}),
            "not_found",
            "nope",
            "`orbit_run {\"action\":\"list\",\"view\":\"bounded\",\"include_catalog\":true,\"workspace\":\"<workspace>\"}`",
            "orbit job list",
        ),
    ] {
        let error = operator.call_tool_err(tool, input);
        assert_eq!(error["code"], code, "{tool}: {error}");
        let message = error["message"].as_str().expect("error message");
        assert!(
            message.contains(repeated) && message.contains(expected_mcp),
            "{tool}: {message}"
        );
        assert!(
            !message.contains(forbidden_cli),
            "{tool} must not suggest CLI-only listing over MCP: {message}"
        );
    }

    // Without operator routine-control access, explain still names `orbit_auto_task`
    // and falls back to operator guidance for routines.
    let mut non_operator = workspace.serve_with_args(&["--toolset", "automation"]);
    let explain =
        non_operator.call_tool_err("orbit_automation_explain", json!({"definition": "nope"}));
    assert_eq!(explain["code"], "invalid_input", "{explain}");
    let message = explain["message"].as_str().expect("error message");
    assert!(
        message.contains("nope")
            && message.contains("`orbit_auto_task {\"action\":\"list\"}`")
            && message.contains("ask an operator to list routines")
            && !message.contains("orbit_routine_control")
            && !message.contains("orbit routine list"),
        "{message}"
    );
}

#[test]
fn default_profile_refusals_use_advertised_remedies() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();
    let task_id = client.add_task("Remedies", "Exercise MCP refusal remedies");
    let listed = client.tools_list();
    let tools = listed["result"]["tools"].as_array().expect("tools array");
    let has_tool = |name: &str| tools.iter().any(|tool| tool["name"] == name);
    assert!(!has_tool("orbit_run"));
    for name in ["orbit_task_show", "orbit_workspace_list", "orbit_search"] {
        assert!(has_tool(name), "missing {name}");
    }
    let run = client.call_tool_err(
        "orbit_task_show",
        json!({"id": task_id, "field": "delivery", "run_id": "jrun-nope"}),
    );
    let message = run["message"].as_str().expect("message");
    assert!(message.contains("ask an operator"), "{message}");
    assert!(!message.contains("orbit_run"), "{message}");
    assert!(!message.contains("orbit_task_show"), "{message}");
    let task_shaped_run = client.call_tool_err(
        "orbit_task_show",
        json!({"id": task_id, "field": "delivery", "run_id": task_id}),
    );
    let task_shaped_message = task_shaped_run["message"].as_str().expect("message");
    let delivery_remedy = format!(
        "orbit_task_show {}",
        json!({"id": task_id, "field": "delivery"})
    );
    assert!(
        task_shaped_message.contains("ask an operator to check run history")
            && task_shaped_message.contains(&delivery_remedy),
        "{task_shaped_message}"
    );
    assert!(
        !task_shaped_message.contains("orbit_run"),
        "{task_shaped_message}"
    );
    let unknown = client.call_tool_err("orbit_task_list", json!({"workspace": "nope"}));
    let message = unknown["message"].as_str().expect("message");
    assert!(message.contains("orbit_workspace_list {}"), "{message}");
    assert!(!message.contains("orbit workspace list"), "{message}");
    for input in [
        json!({"action": "list", "id": task_id}),
        json!({"action": "get", "id": task_id, "path": "nope.json"}),
    ] {
        let error = client.call_tool_err("orbit_task_artifact", input);
        let message = error["message"].as_str().expect("message");
        assert!(
            message.contains("`orbit_task_show`") && message.contains("`field: \"artifacts\"`"),
            "{message}"
        );
    }
    let friction = client.call_tool_err("orbit_friction", json!({"action": "list"}));
    assert!(
        friction["message"]
            .as_str()
            .unwrap()
            .contains("`orbit_search`"),
        "{friction}"
    );
}

#[test]
fn run_history_remedy_respects_advertised_actions_and_capability() {
    let workspace = McpWorkspace::init();
    // A dispatch-only session advertises `orbit_run` (for `resume`) without serving `list`.
    let mut dispatch_only =
        workspace.serve_with_args(&["--operator", "--role", "agent", "--toolset", "dispatch"]);
    let task_id = dispatch_only.add_task("Dispatch-only remedy", "Withheld run list");
    let listed = dispatch_only.tools_list();
    let tools = listed["result"]["tools"].as_array().expect("tools array");
    assert!(tools.iter().any(|tool| tool["name"] == "orbit_run"));
    assert!(tools.iter().any(|tool| tool["name"] == "orbit_task_show"));
    let denied_list = dispatch_only.call_tool_err("orbit_run", json!({"action": "list"}));
    assert_eq!(denied_list["code"], "toolset_not_enabled", "{denied_list}");

    let run_shaped = dispatch_only.call_tool_err(
        "orbit_task_show",
        json!({"id": task_id, "field": "delivery", "run_id": "jrun-nope"}),
    );
    let message = run_shaped["message"].as_str().expect("message");
    assert!(
        message.contains("ask an operator to check run history"),
        "{message}"
    );
    assert!(!message.contains("orbit_run"), "{message}");
    assert!(!message.contains("orbit_task_show"), "{message}");

    let task_shaped = dispatch_only.call_tool_err(
        "orbit_task_show",
        json!({"id": task_id, "field": "delivery", "run_id": task_id}),
    );
    let task_message = task_shaped["message"].as_str().expect("message");
    let delivery_remedy = format!(
        "orbit_task_show {}",
        json!({"id": task_id, "field": "delivery"})
    );
    assert!(
        task_message.contains("ask an operator to check run history")
            && task_message.contains(&delivery_remedy),
        "{task_message}"
    );
    assert!(!task_message.contains("orbit_run"), "{task_message}");

    // Enabling `runs` without `--operator` hides `orbit_run` and denies `list`,
    // so missing-run errors must still refer to an operator.
    let mut unprivileged_runs = workspace.serve_with_args(&["--toolset", "runs"]);
    let listed = unprivileged_runs.tools_list();
    let tools = listed["result"]["tools"].as_array().expect("tools array");
    assert!(!tools.iter().any(|tool| tool["name"] == "orbit_run"));
    let denied = unprivileged_runs.call_tool_err("orbit_run", json!({"action": "list"}));
    assert_eq!(denied["code"], "capability_denied", "{denied}");
    let run_err = unprivileged_runs.call_tool_err(
        "orbit_task_show",
        json!({"id": task_id, "field": "delivery", "run_id": "jrun-nope"}),
    );
    let message = run_err["message"].as_str().expect("message");
    assert!(
        message.contains("ask an operator to check run history"),
        "{message}"
    );
    assert!(!message.contains("orbit_run"), "{message}");
    assert!(!message.contains("orbit_task_show"), "{message}");
}

#[test]
fn mcp_input_misses_return_actionable_suggestions() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();
    // GitHub builtins have no MCP scope; the CLI matrix exercises both run tools.
    for case in tool_input_hint_cases::cases()
        .into_iter()
        .filter(|case| case.tool.starts_with("orbit."))
    {
        let name = orbit_types::tool::mcp_advertised_tool_name(case.tool);
        let error = client.call_tool_err(&name, case.input.clone());
        tool_input_hint_cases::assert_hint(&case, &error, "message");
        if case.tool == "orbit.search" {
            for suggestion in case.suggestions {
                let mut corrected = case.input.clone();
                corrected["status"] = suggestion.into();
                client.call_tool_ok(&name, corrected);
            }
        }
    }
    // `all` is refused by name with the routes that list every status; the
    // refusal has no `did_you_mean`, so it sits outside the shared table. MCP
    // names tools by their advertised form, so the search route reads `orbit_search`.
    let refusal = client.call_tool_err("orbit_task_list", json!({"all": true}));
    let message = refusal["message"].as_str().expect("message");
    assert!(message.contains("unknown field 'all'"), "{message}");
    assert!(
        message.contains("omit `status` to list every status"),
        "{message}"
    );
    assert!(
        message.contains("`orbit_search` with `all: true`"),
        "{message}"
    );
}

#[test]
fn mcp_unknown_task_tools_suggest_visible_registered_tools_without_aliasing() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();
    for (name, hint) in [
        ("orbit.task.get", Some("orbit_task_show")),
        (
            "orbit.task.artifact.list",
            Some("orbit_task_show with field: \"artifacts\""),
        ),
        ("orbit_task_get", Some("orbit_task_show")),
        (
            "orbit_task_artifact_list",
            Some("orbit_task_show with field: \"artifacts\""),
        ),
        ("orbit.workflow.run.get", None),
        ("orbit.auto_task.get", None),
        ("orbit.definitely.missing", None),
        ("orbit_task_delete", None),
    ] {
        let error = client.call_tool_err(name, json!({}));
        assert_eq!(error["code"], "tool_not_found", "{error}");
        let expected = match hint {
            Some(hint) => format!("tool not found: {name} (did you mean {hint}?)"),
            None => format!(
                "tool not found: {name}; see `orbit tool list` or MCP `tools/list` for valid tool names"
            ),
        };
        assert_eq!(error["message"], expected);
    }
}

#[test]
fn mcp_task_tools_accept_task_id_alias_without_advertising_it() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--operator", "--role", "agent"]);
    let task_id = client.add_task("Task id alias", "Exercise task_id alias");

    // 1. tools/list never advertises `task_id` on any task tool.
    let listed = client.tools_list();
    for tool in listed["result"]["tools"].as_array().expect("tools array") {
        let name = tool["name"].as_str().unwrap_or_default();
        if name.starts_with("orbit_task_") {
            assert!(
                tool["inputSchema"]["properties"].get("task_id").is_none(),
                "{name} must not advertise `task_id` in tools/list: {tool}"
            );
        }
    }

    // 2. orbit_task_show with `task_id` behaves identically to `id`.
    let by_id = client.call_tool_ok("orbit_task_show", json!({"id": task_id}));
    let by_task_id = client.call_tool_ok("orbit_task_show", json!({"task_id": task_id}));
    assert_eq!(by_task_id, by_id);

    // 3. orbit_task_update with `task_id` updates identically to `id` (both
    //    ordinary and guarded modes).
    let updated_by_task_id = client.call_tool_ok(
        "orbit_task_update",
        json!({"task_id": task_id, "priority": "high"}),
    );
    assert_eq!(updated_by_task_id["id"], task_id);
    assert_eq!(updated_by_task_id["priority"], "high");

    let snapshot = client.call_tool_ok(
        "orbit_task_show",
        json!({"task_id": task_id, "snapshot": true, "workspace": workspace.work}),
    );
    let revision = snapshot["revision"].as_str().expect("snapshot revision");
    let guarded = client.call_tool_ok(
        "orbit_task_update",
        json!({
            "workspace": workspace.work,
            "request_id": "req-alias-guarded-comment",
            "expected_revision": revision,
            "task_id": task_id,
            "comment": "Guarded comment via task_id",
        }),
    );
    assert_eq!(
        guarded["snapshot"]["comments"][0]["message"], "Guarded comment via task_id",
        "{guarded}"
    );

    // 4. orbit_task_artifact (put and get) with `task_id` behaves identically
    //    to `id`.
    let source = workspace.work.join(".orbit/tmp/task-id-alias.txt");
    std::fs::create_dir_all(source.parent().expect("tmp parent")).expect("create tmp dir");
    std::fs::write(&source, "alias artifact bytes\n").expect("write source");
    client.call_tool_ok(
        "orbit_task_artifact",
        json!({
            "action": "put",
            "task_id": task_id,
            "source_path": source,
            "path": "alias.txt",
        }),
    );
    let by_id_art = client.call_tool_ok(
        "orbit_task_artifact",
        json!({"action": "get", "id": task_id, "path": "alias.txt"}),
    );
    let by_task_id_art = client.call_tool_ok(
        "orbit_task_artifact",
        json!({"action": "get", "task_id": task_id, "path": "alias.txt"}),
    );
    assert_eq!(by_task_id_art, by_id_art);
    assert_eq!(by_task_id_art["content"], "alias artifact bytes\n");

    // 5. Differing `id` and `task_id` are refused, naming both.
    let other_id = "ORB-99999999";
    for (tool, input) in [
        (
            "orbit_task_show",
            json!({"id": task_id, "task_id": other_id}),
        ),
        (
            "orbit_task_update",
            json!({"id": task_id, "task_id": other_id, "priority": "low"}),
        ),
        (
            "orbit_task_update",
            json!({
                "workspace": workspace.work,
                "request_id": "req-alias-conflict",
                "expected_revision": revision,
                "id": task_id,
                "task_id": other_id,
                "comment": "conflict",
            }),
        ),
        (
            "orbit_task_artifact",
            json!({"action": "get", "id": task_id, "task_id": other_id, "path": "alias.txt"}),
        ),
        (
            "orbit_task_artifact",
            json!({"action": "put", "id": task_id, "task_id": other_id, "source_path": source, "path": "alias.txt"}),
        ),
    ] {
        let error = client.call_tool_err(tool, input);
        assert_eq!(error["code"], "invalid_input", "{tool}: {error}");
        let message = error["message"].as_str().expect("error message");
        assert!(
            message.contains("id") && message.contains("task_id"),
            "{tool}: conflict refusal must name both `id` and `task_id`: {message}"
        );
    }

    // 6. orbit_task_eligible declares no `id`, so `task_id` remains refused.
    let eligible_err = client.call_tool_err("orbit_task_eligible", json!({"task_id": task_id}));
    assert_eq!(eligible_err["code"], "invalid_input", "{eligible_err}");
}

/// Names of tools written in canonical dotted form (`orbit.task.update`) in `message`.
/// `_meta.orbit.workspace`-style paths and `orbit tool run` examples are not tool names.
fn dotted_tool_names(message: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut start = 0;
    while let Some(offset) = message[start..].find("orbit.") {
        let at = start + offset;
        start = at + "orbit.".len();
        let boundary = message[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '.'));
        if boundary {
            let name: String = message[at..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '.'))
                .collect();
            found.push(name.trim_end_matches('.').to_owned());
        }
    }
    found
}

#[test]
fn mcp_refusals_name_advertised_tools_and_the_cli_keeps_dotted_names() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();
    let task_id = client.add_task("Refusal names", "Refusals name advertised tools");
    let default_cases = [
        (
            "orbit_task_add",
            json!({"title": "t", "description": "d", "complexity": "low", "plan": "p"}),
            "set it with orbit_task_update",
        ),
        (
            "orbit_task_update",
            json!({"id": task_id, "artifacts": {"a.txt": "x"}}),
            "use orbit_task_artifact with action put",
        ),
        (
            "orbit_task_update",
            json!({
                "workspace": workspace.work, "id": task_id,
                "request_id": "u1", "priority": "low",
            }),
            "orbit_task_show",
        ),
    ];
    for (tool, input, expected) in default_cases {
        let error = client.call_tool_err(tool, input);
        let message = error["message"].as_str().expect("message");
        assert!(message.contains(expected), "{message}");
        assert_eq!(
            dotted_tool_names(message),
            Vec::<String>::new(),
            "{message}"
        );
    }
    drop(client);

    let mut all = workspace.serve_with_args(&["--toolset", "all"]);
    for (tool, input, expected) in [
        (
            "orbit_auto_task",
            json!({"action": "show", "name": "x"}),
            "`orbit_auto_task` action",
        ),
        (
            "orbit_decision",
            json!({"action": "bogus"}),
            "`orbit_decision` action",
        ),
    ] {
        let error = all.call_tool_err(tool, input);
        let message = error["message"].as_str().expect("message");
        assert!(message.contains(expected), "{message}");
        assert_eq!(
            dotted_tool_names(message),
            Vec::<String>::new(),
            "{message}"
        );
    }
    drop(all);

    let mut operator = workspace.serve_with_args(&["--operator"]);
    let error = operator.call_tool_err("orbit_run", json!({"action": "show"}));
    let message = error["message"].as_str().expect("message");
    assert!(message.contains("`orbit_run` action `show`"), "{message}");
    assert_eq!(
        dotted_tool_names(message),
        Vec::<String>::new(),
        "{message}"
    );
    drop(operator);

    // `orbit tool run` has no advertised aliases, so it keeps the canonical names.
    let refused = workspace.run(&argv(&format!(
        "tool run orbit.task.add --input {}",
        json!({"title": "t", "description": "d", "complexity": "low", "plan": "p"})
    )));
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("set it with orbit.task.update"),
        "{}",
        stderr(&refused)
    );
}

#[test]
fn mcp_refusals_echo_caller_values_that_match_a_tool_name() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();
    let task_id = client.add_task("Echo names", "Refusals echo what the caller sent");

    // A valid relative path that spells a tool name is reported as sent, while
    // the listing remedy still names the advertised tool.
    let error = client.call_tool_err(
        "orbit_task_artifact",
        json!({"action": "get", "id": task_id, "path": "orbit.task.show"}),
    );
    let message = error["message"].as_str().expect("message");
    assert!(
        message.contains(&format!("{task_id}/orbit.task.show; ")),
        "{message}"
    );
    assert!(message.contains("`orbit_task_show`"), "{message}");
    drop(client);

    // A rejected family action that spells a tool name, or the family itself,
    // is reported as sent; the family being called keeps its advertised name.
    let mut all = workspace.serve_with_args(&["--toolset", "all"]);
    for action in ["orbit.task.show", "orbit.decision"] {
        let error = all.call_tool_err("orbit_decision", json!({"action": action}));
        let message = error["message"].as_str().expect("message");
        assert!(
            message.contains(&format!("`orbit_decision` action `{action}`")),
            "{message}"
        );
    }
    drop(all);

    // `orbit tool run` keeps dotted names throughout.
    let refused = workspace.run(&argv(&format!(
        "tool run orbit.task.artifact --input {}",
        json!({"action": "orbit.task.show"})
    )));
    assert!(!refused.status.success());
    let text = stderr(&refused);
    assert!(text.contains("action `orbit.task.show`"), "{text}");
}

#[test]
fn mcp_artifact_listing_remedy_is_advertised_beside_a_same_named_path() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();
    let task_id = client.add_task("Listing remedy", "Remedy shares a name with a path");
    // `list` is refused before the path is read, so the path is never echoed:
    // the remedy's own `orbit.task.show` is the only such name in the message.
    let error = client.call_tool_err(
        "orbit_task_artifact",
        json!({"action": "list", "id": task_id, "path": "orbit.task.show"}),
    );
    let message = error["message"].as_str().expect("message");
    assert!(
        message.contains("`orbit_task_show` with `field: \"artifacts\"`"),
        "{message}"
    );
    assert!(!message.contains("fields"), "{message}");
    assert_eq!(
        dotted_tool_names(message),
        Vec::<String>::new(),
        "{message}"
    );
}

#[test]
fn mcp_rejected_action_quoting_the_listing_remedy_is_echoed_verbatim() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();
    let task_id = client.add_task("Quoted remedy", "Action quotes the listing remedy");
    // The remedy is only a hint for `list`/`read`; inside a rejected action it
    // is the caller's own text and is reported as sent.
    let action = "x; to list task artifacts, use `orbit.task.show` with `fields: [\"artifacts\"]`";
    let error = client.call_tool_err(
        "orbit_task_artifact",
        json!({"action": action, "id": task_id, "path": "orbit.task.show"}),
    );
    let message = error["message"].as_str().expect("message");
    assert!(message.contains(&format!("action `{action}`")), "{message}");
}

#[test]
fn mcp_action_checks_precede_id_routing_and_other_required_fields() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--operator", "--toolset", "all"]);
    let task_id = client.add_task("Action precedence", "Check action before other fields");

    let action_tools: [(&str, &[&str]); 4] = [
        (
            "orbit_task_recover",
            &[
                "recover_claim",
                "requeue",
                "resume_delivery",
                "repilot",
                "retry_handoff",
                "revoke_handoff",
                "review_reset",
                "reconcile_review",
            ],
        ),
        ("orbit_task_artifact", &["get", "put"]),
        (
            "orbit_task_block_triage",
            &["candidates", "propose", "report"],
        ),
        (
            "orbit_resident_control",
            &["pause", "resume", "stop", "wake", "takeover", "release"],
        ),
    ];

    for (tool, expected_actions) in action_tools {
        for (label, input, expected_fragment) in [
            ("empty", json!({}), "requires `action`"),
            ("null", json!({"action": null}), "requires `action`"),
            (
                "non_string",
                json!({"action": 42}),
                "`action` must be a string",
            ),
            ("unknown", json!({"action": "bogus"}), "unknown"),
        ] {
            let error = client.call_tool_err(tool, input);
            assert_eq!(error["code"], "invalid_input", "{tool} {label}: {error}");
            let message = error["message"].as_str().expect("error message");
            assert!(
                message.contains(expected_fragment),
                "{tool} {label} refusal must contain `{expected_fragment}`: {message}"
            );
            for action in expected_actions {
                assert!(
                    message.contains(action),
                    "{tool} {label} refusal must list `{action}`: {message}"
                );
            }
        }
    }

    // Even when an id/task_id is supplied, a bogus action is still refused as
    // an unknown action rather than missing another field or missing task.
    for (tool, input) in [
        (
            "orbit_task_recover",
            json!({"action": "bogus", "id": "ORB-99999999"}),
        ),
        (
            "orbit_task_artifact",
            json!({"action": "bogus", "id": "ORB-99999999"}),
        ),
        (
            "orbit_task_block_triage",
            json!({"action": "bogus", "id": task_id}),
        ),
        (
            "orbit_resident_control",
            json!({"action": "bogus", "task_id": task_id}),
        ),
    ] {
        let error = client.call_tool_err(tool, input);
        assert_eq!(error["code"], "invalid_input", "{tool}: {error}");
        let message = error["message"].as_str().expect("error message");
        assert!(
            message.contains("unknown") && message.contains("bogus"),
            "{tool} bogus action with id must name unknown action: {message}"
        );
    }

    // Valid id-less orbit_task_recover actions never fail with missing `id`.
    for (action, required_field) in [
        ("recover_claim", "claim_id"),
        ("retry_handoff", "handoff_id"),
        ("revoke_handoff", "handoff_id"),
    ] {
        let error = client.call_tool_err("orbit_task_recover", json!({"action": action}));
        assert_eq!(error["code"], "invalid_input", "{action}: {error}");
        let message = error["message"].as_str().expect("error message");
        assert!(
            message.contains(required_field) && !message.contains("missing `id`"),
            "{action} must require `{required_field}` and never `id`: {message}"
        );
    }

    // Valid actions preserve id routing and required-field refusals.
    let repilot_missing = client.call_tool_err("orbit_task_recover", json!({"action": "repilot"}));
    assert_eq!(repilot_missing["message"], "invalid input: missing `id`");
    client.assert_tool_error(
        "orbit_task_recover",
        json!({"action": "repilot", "id": "ORB-99999999"}),
        "not_found",
    );

    let artifact_missing = client.call_tool_err("orbit_task_artifact", json!({"action": "get"}));
    assert_eq!(artifact_missing["message"], "invalid input: missing `id`");
    let artifact_path_missing = client.call_tool_err(
        "orbit_task_artifact",
        json!({"action": "get", "id": task_id}),
    );
    assert!(
        artifact_path_missing["message"]
            .as_str()
            .is_some_and(|message| message.contains("missing `path`")),
        "{artifact_path_missing}"
    );

    let triage_missing =
        client.call_tool_err("orbit_task_block_triage", json!({"action": "propose"}));
    assert_eq!(triage_missing["message"], "invalid input: missing `id`");
    let candidates =
        client.call_tool_ok("orbit_task_block_triage", json!({"action": "candidates"}));
    assert!(candidates.is_object(), "{candidates}");

    let control_missing_task =
        client.call_tool_err("orbit_resident_control", json!({"action": "pause"}));
    assert_eq!(
        control_missing_task["message"],
        "invalid input: missing `task_id`"
    );
    let control_missing_reason = client.call_tool_err(
        "orbit_resident_control",
        json!({"action": "pause", "task_id": task_id}),
    );
    assert_eq!(
        control_missing_reason["message"],
        "invalid input: missing `reason`"
    );
    drop(client);

    // Unbound MCP sessions also validate id-routed family actions before routing.
    let scratch = workspace.scratch("unbound-action-check");
    let child = McpWorkspace::orbit_command(&scratch, &workspace.home)
        .args(["mcp", "serve", "--operator", "--toolset", "all"])
        .spawn_piped();
    let (mut unbound, _) = McpClient::initialized(
        child,
        McpClient::initialize_params("unbound-action-check", None),
    );
    for (tool, expected_actions) in &action_tools[..2] {
        for input in [json!({}), json!({"action": "bogus"})] {
            let error = unbound.call_tool_err(tool, input);
            assert_eq!(error["code"], "invalid_input", "{tool}: {error}");
            let message = error["message"].as_str().expect("error message");
            for action in *expected_actions {
                assert!(
                    message.contains(action),
                    "unbound {tool} refusal must list `{action}`: {message}"
                );
            }
        }
    }
    let unbound_idless =
        unbound.call_tool_err("orbit_task_recover", json!({"action": "recover_claim"}));
    assert!(
        unbound_idless["message"]
            .as_str()
            .is_some_and(|message| message.contains("requires an explicit workspace selector")),
        "{unbound_idless}"
    );
    drop(unbound);

    // `orbit tool run` keeps the same action-first refusals for standalone tools.
    for (tool, input, expected) in [
        ("orbit.task.block_triage", json!({}), "candidates"),
        (
            "orbit.task.block_triage",
            json!({"action": "bogus"}),
            "candidates",
        ),
        ("orbit.resident.control", json!({}), "pause"),
        (
            "orbit.resident.control",
            json!({"action": "bogus"}),
            "pause",
        ),
    ] {
        let refused = McpWorkspace::orbit_command(&workspace.work, &workspace.home)
            .env("ORBIT_OPERATOR", "1")
            .args(argv(&format!("tool run {tool} --input {input}")))
            .output()
            .expect("run orbit tool run");
        assert!(!refused.status.success(), "{tool} {input}");
        let text = stderr(&refused);
        assert!(text.contains(expected), "{tool} {input}: {text}");
    }
}

#[test]
fn mcp_unknown_fields_are_refused_with_suggestions_across_nouns() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--operator", "--toolset", "all"]);

    // `orbit_run` action `list` with undeclared `task` refuses and suggests `task_id`.
    let run_list =
        client.call_tool_err("orbit_run", json!({"action": "list", "task": "UXS-99999"}));
    assert_eq!(run_list["code"], "invalid_input", "{run_list}");
    assert_eq!(run_list["did_you_mean"], json!(["task_id"]), "{run_list}");
    let run_list_message = run_list["message"].as_str().expect("error message");
    assert!(
        run_list_message.contains("'task'") && run_list_message.contains("did you mean 'task_id'"),
        "{run_list_message}"
    );

    // `orbit_run` action `show` with `run_id` refuses before required-field checks and names `id`.
    let run_show = client.call_tool_err(
        "orbit_run",
        json!({"action": "show", "run_id": "jrun-missing"}),
    );
    assert_eq!(run_show["code"], "invalid_input", "{run_show}");
    assert_eq!(run_show["did_you_mean"], json!(["id"]), "{run_show}");
    let run_show_message = run_show["message"].as_str().expect("error message");
    assert!(
        run_show_message.contains("'run_id'") && run_show_message.contains("did you mean 'id'"),
        "{run_show_message}"
    );

    // Every past-window noun refuses undeclared `bogus_field`.
    for (tool, input) in [
        ("orbit_run", json!({"action": "list", "bogus_field": 1})),
        (
            "orbit_decision",
            json!({"action": "list", "bogus_field": 1}),
        ),
        (
            "orbit_auto_task",
            json!({"action": "list", "bogus_field": 1}),
        ),
        ("orbit_notice_list", json!({"bogus_field": 1})),
        ("orbit_agents_ci_failures", json!({"bogus_field": 1})),
        ("orbit_experiment_list", json!({"bogus_field": 1})),
        ("orbit_resident_list", json!({"bogus_field": 1})),
        ("orbit_workspace_list", json!({"bogus_field": 1})),
        (
            "orbit_friction",
            json!({"action": "stats", "bogus_field": 1}),
        ),
        (
            "orbit_codebase",
            json!({"action": "analytics", "bogus_field": 1}),
        ),
        (
            "orbit_automation_explain",
            json!({"definition": "x", "bogus_field": 1}),
        ),
    ] {
        let error = client.call_tool_err(tool, input);
        assert_eq!(error["code"], "invalid_input", "{tool}: {error}");
        let message = error["message"].as_str().expect("error message");
        assert!(
            message.contains("unknown field 'bogus_field'"),
            "{tool} must refuse unknown field `bogus_field`: {message}"
        );
        if tool == "orbit_workspace_list" {
            assert!(message.contains("Valid values: include"), "{message}");
            assert!(
                !message.contains("Valid values: include, model"),
                "wire-only model attribution must not appear in schema guidance: {message}"
            );
        }
    }

    // `orbit_workspace_list` suggests `include` for close misspellings.
    let ws_typo = client.call_tool_err("orbit_workspace_list", json!({"includes": ["crews"]}));
    assert_eq!(ws_typo["code"], "invalid_input", "{ws_typo}");
    assert_eq!(ws_typo["did_you_mean"], json!(["include"]), "{ws_typo}");

    // `orbit_codebase` action `related` stays in warn mode, and surfaces a
    // warning naming the public MCP tool and ignored field in the response.
    let related = client.call_tool_ok(
        "orbit_codebase",
        json!({"action": "related", "path": "src/lib.rs", "bogus_field": 1}),
    );
    let warnings = related["warnings"]
        .as_array()
        .expect("warn-mode result must carry warnings");
    assert!(
        warnings.iter().any(|warning| {
            warning.as_str().is_some_and(|text| {
                text.contains("`orbit_codebase` action `related`")
                    && text.contains("`bogus_field`")
                    && dotted_tool_names(text).is_empty()
            })
        }),
        "warn-mode result must name public MCP tool and ignored field: {related}"
    );
}
