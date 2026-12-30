//! The six-term duplicate-check regression through CLI, tool dispatch and MCP.

use super::*;

#[test]
fn multi_word_search_ranks_partial_hits_and_preserves_cli_tool_mcp_parity() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();
    let query = "generation participant mcp serve pinned deploy";
    // No task contains all six terms. Two chunks in the same task must not
    // yield two results, and title order must not override coverage or BM25.
    for (title, description, tags) in [
        (
            "generation participant mcp padding padding padding",
            "Unrelated fixture",
            vec![],
        ),
        (
            "generation participant mcp",
            "participant",
            vec!["relevant"],
        ),
        (
            "generation participant mcp serve pinned",
            "Unrelated fixture",
            vec!["relevant"],
        ),
        ("deploy", "Unrelated fixture", vec!["relevant"]),
        (
            "generationless participantish",
            "Unrelated fixture",
            vec!["relevant"],
        ),
    ] {
        client.call_tool_ok("orbit_task_add", json!({
            "title": title, "description": description, "tags": tags, "complexity": "low", "model": "codex"
        }));
    }
    let cli = |kind: &str, query: &str, limit: usize, tag: Option<&str>| {
        let limit = limit.to_string();
        let mut args = vec!["search", query, "--kind", kind, "--limit", &limit, "--json"];
        if let Some(tag) = tag {
            args.extend(["--tag", tag]);
        }
        let output =
            orbit_ok(McpWorkspace::orbit_command(&workspace.work, &workspace.home).args(args));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let response = cli("task", query, 10, None);
    let results = response["results"].as_array().unwrap();
    assert_eq!(
        results
            .iter()
            .map(|hit| hit["title"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![
            "generation participant mcp serve pinned",
            "generation participant mcp",
            "generation participant mcp padding padding padding",
            "deploy"
        ]
    );
    assert_eq!(
        results
            .iter()
            .map(|hit| hit["matched_by"].clone())
            .collect::<Vec<_>>(),
        vec![
            json!(["partial", "terms:5/6"]),
            json!(["partial", "terms:3/6"]),
            json!(["partial", "terms:3/6"]),
            json!(["partial", "terms:1/6"])
        ]
    );
    assert!(!response["notes"].as_array().unwrap().is_empty());
    let input = json!({"query":query, "kind":"task", "limit":10, "model":"codex"});
    assert_eq!(client.call_tool_ok("orbit_search", input.clone()), response);
    let output = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "tool",
            "run",
            "orbit.search",
            "--input",
            &input.to_string(),
        ]),
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        response
    );
    let plain = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home)
            .args(["search", query, "--kind", "task"]),
    );
    let plain = String::from_utf8_lossy(&plain.stdout);
    assert!(
        plain.contains("partial") && plain.contains("terms:5/6"),
        "partial labels reach the CLI MATCH column: {plain}"
    );

    let full = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title":query, "description":"Unrelated fixture", "complexity":"low", "model":"codex"
        }),
    );
    let response = cli("task", query, 3, None);
    assert_eq!(response["results"][0]["id"], full["id"]);
    assert!(response["results"][0].get("matched_by").is_none());
    assert_eq!(
        response["results"][1]["matched_by"],
        json!(["partial", "terms:5/6"])
    );
    let limited = cli("task", query, 1, None);
    assert_eq!(limited["results"].as_array().unwrap().len(), 1);
    assert!(limited["notes"].as_array().unwrap().is_empty());
    let filtered = cli("task", query, 2, Some("relevant"));
    assert_eq!(filtered["results"].as_array().unwrap().len(), 2);
    assert_eq!(
        filtered["results"][0]["matched_by"],
        json!(["partial", "terms:5/6"])
    );

    client.call_tool_ok(
        "orbit_friction",
        json!({"action": "add",
            "title": "generation caution participant", "body": "Substring fixture", "model": "codex"
        }),
    );
    assert!(
        cli("friction", "generation participant", 10, None)["results"]
            .as_array()
            .unwrap()
            .is_empty(),
        "friction matching does not use the task any-term fallback"
    );

    assert_eq!(
        cli("friction", "generation", 10, None)["results"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // A zero-hit multi-word search gets one short next-step note for every
    // kind, identical over MCP. The length bound is the regression: the note
    // used to be a ~400-character matching-rules paragraph (ORB-26665).
    for kind in ["task", "friction", "all"] {
        let empty = cli(kind, "absentword absentphrase", 10, None);
        assert!(empty["results"].as_array().unwrap().is_empty());
        let notes = empty["notes"].as_array().unwrap();
        assert_eq!(notes.len(), 1, "one next-step note for `{kind}`: {empty}");
        let note = notes[0].as_str().unwrap();
        assert!(
            note.chars().count() <= 200 && !note.contains('\n'),
            "the note stays one short line for `{kind}`: {note:?}"
        );
        assert_eq!(
            client.call_tool_ok(
                "orbit_search",
                json!({"query":"absentword absentphrase", "kind":kind, "limit":10, "model":"codex"})
            ),
            empty
        );
    }
    let single = cli("task", "absentword", 10, None);
    assert!(
        single["notes"].as_array().unwrap().is_empty(),
        "a single-word search carries no note: {single}"
    );
}

#[test]
fn multi_word_search_note_reaches_terminal_stderr_but_not_json_stderr() {
    let workspace = McpWorkspace::init();
    let search = |json_output: bool| {
        let mut args = vec!["search", "absentword absentphrase", "--kind", "task"];
        if json_output {
            args.push("--json");
        }
        orbit_ok(McpWorkspace::orbit_command(&workspace.work, &workspace.home).args(args))
    };

    let terminal = search(false);
    let terminal_stderr = String::from_utf8_lossy(&terminal.stderr);
    assert!(
        terminal_stderr.contains("note:"),
        "a terminal still reads the next-step note on stderr: {terminal_stderr}"
    );

    let machine = search(true);
    let machine_stderr = String::from_utf8_lossy(&machine.stderr);
    assert!(
        !machine_stderr.contains("note:"),
        "`--json` carries the note only in the document, not on stderr: {machine_stderr}"
    );
    let document: Value = serde_json::from_slice(&machine.stdout).unwrap();
    assert_eq!(document["notes"].as_array().unwrap().len(), 1);
}

#[test]
fn task_search_summaries_are_bounded_while_task_show_preserves_descriptions() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();
    let long_details = "界🙂 detailed context ".repeat(40);
    let long_description = format!("summaryprobe {}", long_details.trim_end());
    let mut tasks = Vec::new();
    for (title, description) in [
        ("summaryprobe title match", "Short description".to_string()),
        ("Long description match", long_description.clone()),
    ] {
        let task = client.call_tool_ok(
            "orbit_task_add",
            json!({
                "title": title,
                "description": description,
                "complexity": "low",
                "model": "codex"
            }),
        );
        tasks.push(task);
    }

    let cli = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "search",
            "summaryprobe",
            "--kind",
            "task",
            "--json",
        ]),
    );
    let cli: Value = serde_json::from_slice(&cli.stdout).unwrap();
    let results = cli["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["id"], tasks[0]["id"]);
    assert_eq!(results[0]["title"], "summaryprobe title match");
    assert_eq!(results[0]["status"], tasks[0]["status"]);
    assert_eq!(results[0]["summary"], "Short description");
    assert_eq!(results[1]["id"], tasks[1]["id"]);
    assert_eq!(results[1]["title"], "Long description match");
    assert_eq!(results[1]["kind"], "task");
    assert_eq!(results[1]["status"], tasks[1]["status"]);

    let summary = results[1]["summary"].as_str().unwrap();
    assert!(summary.chars().count() <= 240);
    assert!(summary.ends_with('…'));
    assert_ne!(summary, long_description);
    assert!(summary.starts_with("summaryprobe "));

    let input = json!({"query":"summaryprobe", "kind":"task", "model":"codex"});
    let mcp = client.call_tool_ok("orbit_search", input);
    assert_eq!(mcp, cli);

    let shown = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "task",
            "show",
            tasks[1]["id"].as_str().unwrap(),
            "--json",
        ]),
    );
    let shown: Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(shown["description"], long_description);
}

#[test]
fn search_queryless_refusal_names_supported_fields_and_lists_reachable_alternatives() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();

    for input in [
        json!({ "model": "codex" }),
        json!({ "kind": "task", "model": "codex" }),
        json!({ "kind": "all", "model": "codex" }),
    ] {
        let refused = client.call_tool_err("orbit_search", input.clone());
        assert_eq!(
            refused["code"], "invalid_input",
            "wrong error category for {input}: {refused}"
        );
        let message = refused["message"].as_str().unwrap_or_default();
        for field in ["query", "tag"] {
            assert!(
                message.contains(field),
                "the refusal should name a supported search field (`{field}`): {refused}"
            );
        }
        assert!(
            !message.contains("friction"),
            "the missing-query refusal without kind: friction must not mention friction: {refused}"
        );
        assert!(
            !message.contains("path") && !message.contains("--"),
            "the refusal must not steer toward the retired path option or CLI-only flags: {refused}"
        );
    }

    let seeded = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "refusal alternative reachability probe",
            "description": "Seeded task for the queryless refusal alternatives",
            "tags": ["refusal-probe"],
            "complexity": "low",
            "model": "codex"
        }),
    );
    let seeded_id = seeded["id"].clone();

    let by_tag = client.call_tool_ok(
        "orbit_search",
        json!({ "tag": "refusal-probe", "model": "codex" }),
    );
    assert!(
        by_tag["results"]
            .as_array()
            .is_some_and(|hits| hits.iter().any(|hit| hit["id"] == seeded_id)),
        "the refused `tag` alternative must reach the seeded task: {by_tag}"
    );

    let listing = client.call_tool_ok(
        "orbit_search",
        json!({ "kind": "friction", "model": "codex" }),
    );
    assert!(
        listing["results"].is_array(),
        "the refused `kind: friction` alternative must reach the friction listing: {listing}"
    );

    let by_query = client.call_tool_ok(
        "orbit_search",
        json!({ "query": "refusal alternative reachability", "model": "codex" }),
    );
    assert!(
        by_query["results"]
            .as_array()
            .is_some_and(|hits| hits.iter().any(|hit| hit["id"] == seeded_id)),
        "the refused `query` alternative must reach the seeded task: {by_query}"
    );
}

#[test]
fn search_refuses_unknown_keys_with_did_you_mean_and_closes_schema() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();

    let listed = client.tools_list();
    let search_schema = find_tool(tools_array(&listed), "orbit_search");
    assert_eq!(
        search_schema["inputSchema"]["additionalProperties"],
        json!(false),
        "orbit_search schema must forbid undeclared keys: {search_schema}"
    );

    for input in [
        json!({ "q": "x" }),
        json!({ "q": "x", "model": "codex" }),
        json!({ "q": "x", "kind": "task" }),
    ] {
        let refused = client.call_tool_err("orbit_search", input.clone());
        assert_eq!(refused["code"], "invalid_input", "{input}: {refused}");
        assert_eq!(
            refused["did_you_mean"],
            json!(["query"]),
            "{input}: {refused}"
        );
        let message = refused["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("'q'") && message.contains("did you mean 'query'"),
            "unknown key `q` must be named with a `query` suggestion for {input}: {refused}"
        );
        assert!(
            !message.contains("friction"),
            "unknown-key refusal for {input} must not mention friction: {refused}"
        );
    }

    let unhinted = client.call_tool_err("orbit_search", json!({ "bogus": "x" }));
    assert_eq!(unhinted["code"], "invalid_input", "{unhinted}");
    let unhinted_message = unhinted["message"].as_str().unwrap_or_default();
    assert!(
        unhinted_message.contains("'bogus'"),
        "unknown key without synonym must still be named: {unhinted}"
    );
}

/// [ORB-27340] The advertised `limit` default must match the runtime for both
/// friction forms: a friction query keeps the default of 10, a queryless
/// friction listing defaults to 1000, and an explicit zero means the same
/// default for each form. The defaults are advertised on the raw tool list;
/// MCP `tools/list` slims property prose, so it is not asserted here.
#[test]
fn friction_query_and_listing_limit_defaults_match_the_advertised_text() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();

    let tools: Vec<Value> = serde_json::from_slice(
        &orbit_ok(
            McpWorkspace::orbit_command(&workspace.work, &workspace.home)
                .args(["tool", "list", "--json"]),
        )
        .stdout,
    )
    .unwrap();
    let search = tools
        .iter()
        .find(|tool| tool["name"] == "orbit.search")
        .expect("the raw tool list carries orbit.search");
    let limit = search["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|parameter| parameter["name"] == "limit")
        .expect("orbit.search advertises limit");
    let text = limit["description"].as_str().unwrap();
    for phrase in ["Omitted or 0", "default: 10", "1000 for a friction listing"] {
        assert!(
            text.contains(phrase),
            "the advertised limit must state `{phrase}`: {text}"
        );
    }

    for index in 1..=12 {
        client.call_tool_ok(
            "orbit_friction",
            json!({
                "action": "add",
                "title": format!("limit probe {index}"),
                "body": "Default-limit fixture",
                "model": "codex"
            }),
        );
    }
    let hits = |response: &Value| response["results"].as_array().unwrap().len();

    // A friction query keeps the default of 10, omitted or zero, over MCP and CLI.
    let query = json!({"query": "limit probe", "kind": "friction", "model": "codex"});
    assert_eq!(hits(&client.call_tool_ok("orbit_search", query)), 10);
    let zero_query =
        json!({"query": "limit probe", "kind": "friction", "limit": 0, "model": "codex"});
    assert_eq!(hits(&client.call_tool_ok("orbit_search", zero_query)), 10);
    let cli = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "search",
            "limit probe",
            "--kind",
            "friction",
            "--json",
        ]),
    );
    let cli: Value = serde_json::from_slice(&cli.stdout).unwrap();
    assert_eq!(hits(&cli), 10);

    // A queryless friction listing defaults to 1000, so all twelve records return.
    let listing = json!({"kind": "friction", "model": "codex"});
    assert_eq!(hits(&client.call_tool_ok("orbit_search", listing)), 12);
    let zero_listing = json!({"kind": "friction", "limit": 0, "model": "codex"});
    assert_eq!(hits(&client.call_tool_ok("orbit_search", zero_listing)), 12);
}

/// A managed run cannot widen search: both federated parameters are refused as
/// invalid input, and the message names them and the own-workspace recovery.
#[test]
fn managed_run_refuses_federated_search_scope_and_names_the_recovery() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args_and_env(
        &[],
        &[
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_RUN_ID", "jrun-search-scope-test"),
            ("ORBIT_AGENT_NAME", "codex"),
            ("ORBIT_AGENT_MODEL", "gpt-6-sol"),
            ("ORBIT_TASK_ACTOR_KIND", "agent"),
            ("ORBIT_ACTIVITY_TOOLS", "orbit.search"),
        ],
    );
    for arguments in [
        json!({"query": "scope probe", "kind": "task", "all_workspaces": true, "model": "codex"}),
        json!({
            "query": "scope probe", "kind": "task", "workspaces": ["ws_other"],
            "model": "codex"
        }),
    ] {
        let error = client.assert_tool_error("orbit_search", arguments, "invalid_input");
        assert_message_parts(
            &error,
            &[
                "multi-workspace search is not available inside an Orbit-managed run",
                "drop `workspaces` and `all_workspaces`",
                "search only this run's own workspace index",
            ],
        );
    }
}

#[test]
fn shared_friction_search_respects_the_served_operator_grant() {
    let workspace = McpWorkspace::init();
    let other = workspace.scratch("friction-search-peer");
    crate::git_repo::run(&other, &["init", "--quiet"]);
    cli_ok(
        &other,
        &workspace.home,
        &["workspace", "init", "--name", "friction-peer"],
    );
    let file = |repo: &std::path::Path| {
        let output = cli_ok(
            repo,
            &workspace.home,
            &[
                "friction",
                "add",
                "--body",
                "shared audit trail",
                "--model",
                "codex",
                "--json",
            ],
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let first = file(&workspace.work);
    let second = file(&other);
    let query = json!({
        "kind": "friction", "query": "shared audit trail", "scope": "shared",
        "limit": 1, "offset": 1
    });

    // An agent session cannot inherit the server process's operator override.
    let mut agent = workspace.serve_with_args_and_env(&[], &[("ORBIT_OPERATOR", "1")]);
    let restricted = agent.call_tool_ok("orbit_search", query.clone());
    assert_eq!(restricted["results"], json!([]));
    let legacy = agent.call_tool_ok(
        "orbit_search",
        json!({
            "kind": "friction", "query": "shared audit trail", "all_workspaces": true
        }),
    );
    assert_eq!(legacy["results"].as_array().unwrap().len(), 1);
    assert_eq!(legacy["results"][0]["canonical_id"], first["canonical_id"]);
    assert_eq!(
        agent.call_tool_ok(
            "orbit_friction",
            json!({
                "action": "stats", "scope": "shared",
            })
        )["total"],
        1
    );

    let mut operator = workspace.serve_with_args(&["--operator"]);
    let found = operator.call_tool_ok("orbit_search", query);
    assert_eq!(found["results"][0]["canonical_id"], second["canonical_id"]);
    let legacy = operator.call_tool_ok(
        "orbit_search",
        json!({
            "kind": "friction", "query": "shared audit trail",
        }),
    );
    assert_eq!(legacy["results"].as_array().unwrap().len(), 1);

    let output = orbit_ok(workspace.cmd().env("ORBIT_OPERATOR", "1").args([
        "friction", "list", "--scope", "shared", "--order", "oldest", "--limit", "1", "--offset",
        "1", "--json",
    ]));
    let listed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        listed[0]["canonical_id"],
        found["results"][0]["canonical_id"]
    );
    let output = orbit_ok(
        workspace
            .cmd()
            .env("ORBIT_OPERATOR", "1")
            .args(["friction", "stats", "--scope", "shared", "--json"]),
    );
    let rates: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rates["total"], 2);
    assert_eq!(
        rates,
        operator.call_tool_ok(
            "orbit_friction",
            json!({
                "action": "stats", "scope": "shared",
            })
        )
    );
}

#[test]
fn exclude_tag_filters_cli_tool_and_shared_friction_listings() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--operator"]);
    for (title, tags) in [
        ("exclude probe plain", vec![]),
        ("exclude probe curated", vec!["auto-task:curation"]),
        ("exclude probe design", vec!["design"]),
    ] {
        client.call_tool_ok(
            "orbit_task_add",
            json!({
                "title": title, "description": "Unrelated fixture", "tags": tags,
                "complexity": "low", "model": "codex"
            }),
        );
    }
    let titles = |value: &Value| {
        let mut titles: Vec<String> = value["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| {
                hit["title"]
                    .as_str()
                    .unwrap()
                    .trim_start_matches("[auto-task] ")
                    .to_string()
            })
            .collect();
        titles.sort();
        titles
    };

    let output = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "search",
            "exclude probe",
            "--kind",
            "task",
            "--exclude-tag",
            "auto-task:*",
            "--exclude-tag",
            "DESIGN",
            "--json",
        ]),
    );
    assert_eq!(
        titles(&serde_json::from_slice(&output.stdout).unwrap()),
        ["exclude probe plain"]
    );
    let found = client.call_tool_ok(
        "orbit_search",
        json!({
            "query": "exclude probe", "kind": "task", "exclude_tag": ["auto-task:*"]
        }),
    );
    assert_eq!(
        titles(&found),
        ["exclude probe design", "exclude probe plain"]
    );
    let error = client.assert_tool_error(
        "orbit_search",
        json!({"query": "exclude probe", "exclude_tag": ["*"]}),
        "invalid_input",
    );
    assert_message_parts(&error, &["namespace such as `auto-task:*`"]);
    // Blank list entries and blank scalars reach the same refusal.
    for blank in [
        json!([""]),
        json!(["  "]),
        json!(["design", ""]),
        json!(""),
        json!("  "),
    ] {
        let error = client.assert_tool_error(
            "orbit_search",
            json!({"query": "exclude probe", "exclude_tag": blank}),
            "invalid_input",
        );
        assert_message_parts(
            &error,
            &[
                "exact tag such as `design`",
                "namespace such as `auto-task:*`",
            ],
        );
    }
    // The scalar and alias spellings still reach the filter.
    for exclude in [
        json!({"exclude_tag": "auto-task:*"}),
        json!({"exclude_tags": ["auto-task:*"]}),
    ] {
        let mut input = json!({"query": "exclude probe", "kind": "task"});
        input
            .as_object_mut()
            .unwrap()
            .extend(exclude.as_object().unwrap().clone());
        let found = client.call_tool_ok("orbit_search", input);
        assert_eq!(
            titles(&found),
            ["exclude probe design", "exclude probe plain"]
        );
    }

    // The shared friction branch pages in SQLite, so it filters there too.
    for tags in ["tooling", "docs"] {
        cli_ok(
            &workspace.work,
            &workspace.home,
            &[
                "friction",
                "add",
                "--body",
                "exclude shared probe",
                "--model",
                "codex",
                "--tag",
                tags,
            ],
        );
    }
    let mut shared = |exclude: Value| {
        client.call_tool_ok(
            "orbit_search",
            json!({
                "kind": "friction", "scope": "shared", "exclude_tag": exclude
            }),
        )
    };
    assert_eq!(shared(json!([]))["results"].as_array().unwrap().len(), 2);
    let kept = shared(json!(["Tooling"]));
    let kept = kept["results"].as_array().unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["record"]["tags"], json!(["docs"]));
    assert_eq!(
        shared(json!(["auto-task:*"]))["results"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn default_status_filter_note_reports_hidden_matches_with_surface_hint() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();

    let done_task = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "HiddenDoneNeedle",
            "description": "Closed task fixture",
            "tags": ["closed-probe"],
            "complexity": "low",
            "model": "codex"
        }),
    );
    let done_id = done_task["id"].as_str().unwrap();
    // Move the task through the normal lifecycle to `done` (no `--force` needed).
    for update in [
        json!({ "id": done_id, "status": "backlog", "model": "codex" }),
        json!({ "id": done_id, "status": "in-progress", "plan": "Fixture plan", "model": "codex" }),
        json!({
            "id": done_id,
            "status": "review",
            "execution_summary": "Fixture summary",
            "model": "codex"
        }),
        json!({
            "id": done_id,
            "status": "done",
            "lands_nothing": "Search fixture only; it creates no landed change",
            "model": "codex"
        }),
    ] {
        client.call_tool_ok("orbit_task_update", update);
    }

    let archived_task = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "HiddenArchivedNeedle",
            "description": "Archived task fixture",
            "complexity": "low",
            "model": "codex"
        }),
    );
    let archived_id = archived_task["id"].as_str().unwrap();
    orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "task",
            "update",
            archived_id,
            "--status",
            "archived",
        ]),
    );

    for (needle, expected_id) in [
        ("HiddenDoneNeedle", done_id),
        ("HiddenArchivedNeedle", archived_id),
    ] {
        // Plain/piped CLI: empty stdout, stderr names default filter and `--all`.
        let plain = orbit_ok(
            McpWorkspace::orbit_command(&workspace.work, &workspace.home).args(["search", needle]),
        );
        assert!(plain.stdout.is_empty(), "plain stdout should be empty");
        let plain_stderr = String::from_utf8_lossy(&plain.stderr);
        assert!(
            plain_stderr.contains("note:")
                && plain_stderr.contains("default status filter (open tasks only)")
                && plain_stderr.contains("`--all`")
                && !plain_stderr.contains("`all: true`"),
            "unexpected plain stderr for {needle}: {plain_stderr}"
        );

        // CLI `--json`: note in JSON document uses `--all`, nothing on stderr.
        let cli_json_out = orbit_ok(
            McpWorkspace::orbit_command(&workspace.work, &workspace.home)
                .args(["search", needle, "--json"]),
        );
        assert!(
            !String::from_utf8_lossy(&cli_json_out.stderr).contains("note:"),
            "CLI --json should not repeat note on stderr"
        );
        let cli_json: Value = serde_json::from_slice(&cli_json_out.stdout).unwrap();
        assert_eq!(cli_json["results"], json!([]));
        let cli_notes = cli_json["notes"].as_array().unwrap();
        assert_eq!(cli_notes.len(), 1, "{cli_json}");
        let cli_note = cli_notes[0].as_str().unwrap();
        assert!(
            cli_note.contains("default status filter (open tasks only)")
                && cli_note.contains("`--all`")
                && !cli_note.contains("`all: true`"),
            "unexpected CLI JSON note for {needle}: {cli_note}"
        );

        // CLI `--format ndjson`: empty stdout, stderr note names `--all`.
        let ndjson = orbit_ok(
            McpWorkspace::orbit_command(&workspace.work, &workspace.home)
                .args(["search", needle, "--format", "ndjson"]),
        );
        assert!(ndjson.stdout.is_empty(), "ndjson stdout should be empty");
        let ndjson_stderr = String::from_utf8_lossy(&ndjson.stderr);
        assert!(
            ndjson_stderr.contains("note:")
                && ndjson_stderr.contains("`--all`")
                && !ndjson_stderr.contains("`all: true`"),
            "unexpected ndjson stderr for {needle}: {ndjson_stderr}"
        );

        // MCP `orbit_search` and `orbit tool run orbit.search`: note names `all: true`.
        let mcp = client.call_tool_ok("orbit_search", json!({ "query": needle, "model": "codex" }));
        assert_eq!(mcp["results"], json!([]));
        let mcp_notes = mcp["notes"].as_array().unwrap();
        assert_eq!(mcp_notes.len(), 1, "{mcp}");
        let mcp_note = mcp_notes[0].as_str().unwrap();
        assert!(
            mcp_note.contains("default status filter (open tasks only)")
                && mcp_note.contains("`all: true`")
                && !mcp_note.contains("`--all`"),
            "unexpected MCP note for {needle}: {mcp_note}"
        );

        let tool_out = orbit_ok(
            McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
                "tool",
                "run",
                "orbit.search",
                "--input",
                &json!({ "query": needle, "model": "codex" }).to_string(),
            ]),
        );
        let tool_json: Value = serde_json::from_slice(&tool_out.stdout).unwrap();
        assert_eq!(tool_json, mcp);

        // `--all` / `all: true` returns the record with no default-filter hint.
        let all_cli = orbit_ok(
            McpWorkspace::orbit_command(&workspace.work, &workspace.home)
                .args(["search", needle, "--all", "--json"]),
        );
        let all_cli: Value = serde_json::from_slice(&all_cli.stdout).unwrap();
        assert_eq!(all_cli["results"][0]["id"], expected_id);
        assert!(all_cli["notes"].as_array().unwrap().is_empty());

        let all_mcp = client.call_tool_ok(
            "orbit_search",
            json!({ "query": needle, "all": true, "model": "codex" }),
        );
        assert_eq!(all_mcp["results"][0]["id"], expected_id);
        assert!(all_mcp["notes"].as_array().unwrap().is_empty());
    }

    // Explicit statuses suppress the default-filter hint even when empty.
    for args in [
        vec![
            "search",
            "HiddenDoneNeedle",
            "--status",
            "task:open",
            "--json",
        ],
        vec![
            "search",
            "HiddenDoneNeedle",
            "--status",
            "task:done",
            "--json",
        ],
        vec![
            "search",
            "HiddenDoneNeedle",
            "--status",
            "friction:open",
            "--json",
        ],
    ] {
        let out =
            orbit_ok(McpWorkspace::orbit_command(&workspace.work, &workspace.home).args(args));
        let json: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            json["notes"].as_array().unwrap().is_empty(),
            "explicit status must suppress default-filter note: {json}"
        );
    }
    let mcp_explicit = client.call_tool_ok(
        "orbit_search",
        json!({ "query": "HiddenDoneNeedle", "status": ["task:open"], "model": "codex" }),
    );
    assert!(mcp_explicit["notes"].as_array().unwrap().is_empty());

    // A tag filter that excludes the done task must not emit a misleading hint.
    let tag_miss = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "search",
            "HiddenDoneNeedle",
            "--kind",
            "task",
            "--tag",
            "unrelated",
            "--json",
        ]),
    );
    let tag_miss: Value = serde_json::from_slice(&tag_miss.stdout).unwrap();
    assert_eq!(tag_miss["results"], json!([]));
    assert!(
        tag_miss["notes"].as_array().unwrap().is_empty(),
        "{tag_miss}"
    );

    // When an open match exists alongside a done match, no default-filter hint appears.
    client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "HiddenDoneNeedle open twin",
            "description": "Open task sharing the needle",
            "complexity": "low",
            "model": "codex"
        }),
    );
    let mixed = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "search",
            "HiddenDoneNeedle",
            "--json",
        ]),
    );
    let mixed: Value = serde_json::from_slice(&mixed.stdout).unwrap();
    assert_eq!(mixed["results"].as_array().unwrap().len(), 1);
    assert!(mixed["notes"].as_array().unwrap().is_empty());

    // Closed friction records report the friction default filter on both surfaces.
    let friction = client.call_tool_ok(
        "orbit_friction",
        json!({
            "action": "add",
            "title": "HiddenFrictionNeedle",
            "body": "Resolved friction fixture",
            "model": "codex"
        }),
    );
    let friction_id = friction["id"].as_str().unwrap();
    orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "friction",
            "resolve",
            friction_id,
        ]),
    );
    let friction_cli = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "search",
            "HiddenFrictionNeedle",
            "--kind",
            "friction",
            "--json",
        ]),
    );
    let friction_cli: Value = serde_json::from_slice(&friction_cli.stdout).unwrap();
    assert_eq!(friction_cli["results"], json!([]));
    let friction_cli_note = friction_cli["notes"][0].as_str().unwrap();
    assert!(
        friction_cli_note.contains("default status filter (open frictions only)")
            && friction_cli_note.contains("`--all`")
            && !friction_cli_note.contains("`all: true`"),
        "unexpected friction CLI note: {friction_cli_note}"
    );
    let friction_mcp = client.call_tool_ok(
        "orbit_search",
        json!({ "query": "HiddenFrictionNeedle", "kind": "friction", "model": "codex" }),
    );
    assert_eq!(friction_mcp["results"], json!([]));
    let friction_mcp_note = friction_mcp["notes"][0].as_str().unwrap();
    assert!(
        friction_mcp_note.contains("default status filter (open frictions only)")
            && friction_mcp_note.contains("`all: true`")
            && !friction_mcp_note.contains("`--all`"),
        "unexpected friction MCP note: {friction_mcp_note}"
    );
    let friction_explicit = client.call_tool_ok(
        "orbit_search",
        json!({
            "query": "HiddenFrictionNeedle",
            "kind": "friction",
            "status": ["friction:open"],
            "model": "codex"
        }),
    );
    assert!(friction_explicit["notes"].as_array().unwrap().is_empty());

    // Open decision requests report the decision default filter on both surfaces.
    let config = workspace.work.join(".orbit/config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap_or_default();
    text.push_str("\n[crews.decision-human]\nkind = \"human\"\n");
    std::fs::write(config, text).expect("configure human crew for decision fixture");
    let holder = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "Decision holder",
            "description": "Task hosting a hidden decision fixture",
            "crew": "decision-human",
            "complexity": "low",
            "model": "codex"
        }),
    );
    orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "tool",
            "run",
            "orbit.decision",
            "--input",
            &json!({
                "action": "raise",
                "task_id": holder["id"],
                "model": "codex",
                "question": "Should HiddenDecisionNeedle proceed?",
                "options": [
                    { "label": "Yes", "consequence": "Proceed.", "recommended": true },
                    { "label": "No", "consequence": "Hold." }
                ]
            })
            .to_string(),
        ]),
    );
    let decision_cli = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "search",
            "HiddenDecisionNeedle",
            "--kind",
            "decision",
            "--json",
        ]),
    );
    let decision_cli: Value = serde_json::from_slice(&decision_cli.stdout).unwrap();
    assert_eq!(decision_cli["results"], json!([]));
    let decision_cli_note = decision_cli["notes"][0].as_str().unwrap();
    assert!(
        decision_cli_note.contains("default status filter (answered decisions only)")
            && decision_cli_note.contains("`--all`")
            && !decision_cli_note.contains("`all: true`"),
        "unexpected decision CLI note: {decision_cli_note}"
    );
    let decision_mcp = client.call_tool_ok(
        "orbit_search",
        json!({ "query": "HiddenDecisionNeedle", "kind": "decision", "model": "codex" }),
    );
    assert_eq!(decision_mcp["results"], json!([]));
    let decision_mcp_note = decision_mcp["notes"][0].as_str().unwrap();
    assert!(
        decision_mcp_note.contains("default status filter (answered decisions only)")
            && decision_mcp_note.contains("`all: true`")
            && !decision_mcp_note.contains("`--all`"),
        "unexpected decision MCP note: {decision_mcp_note}"
    );
    let decision_all = client.call_tool_ok(
        "orbit_search",
        json!({
            "query": "HiddenDecisionNeedle",
            "kind": "decision",
            "all": true,
            "model": "codex"
        }),
    );
    assert_eq!(decision_all["results"].as_array().unwrap().len(), 1);
    assert!(decision_all["notes"].as_array().unwrap().is_empty());
    let decision_explicit = client.call_tool_ok(
        "orbit_search",
        json!({
            "query": "HiddenDecisionNeedle",
            "kind": "decision",
            "status": ["decision:answered"],
            "model": "codex"
        }),
    );
    assert!(decision_explicit["notes"].as_array().unwrap().is_empty());

    // CLI rewriting must leave a quoted query inside `whitespace_query_note` untouched.
    let quoted_query = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "search",
            "`all: true` absenttoken",
            "--kind",
            "task",
            "--json",
        ]),
    );
    let quoted_query: Value = serde_json::from_slice(&quoted_query.stdout).unwrap();
    let quoted_note = quoted_query["notes"][0].as_str().unwrap();
    assert!(
        quoted_note.contains("`all: true` absenttoken") && !quoted_note.contains("`--all`"),
        "CLI note rewrite must not alter quoted query text: {quoted_note}"
    );
}

/// The hint must cover what `all: true` would return for the same request: a
/// partial task hit ranked past a one-result scan, and a later friction page.
#[test]
fn default_status_filter_note_probes_the_requested_page() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--operator"]);

    // Twenty untagged tasks outrank the tagged one, so it sits 21st among the
    // partial chunks: inside a ten-result scan, outside a one-result scan.
    for _ in 0..20 {
        client.call_tool_ok(
            "orbit_task_add",
            json!({
                "title": "rankalpha rankbeta", "description": "Unrelated fixture",
                "complexity": "low", "model": "codex"
            }),
        );
    }
    let archived = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "rankalpha padding padding padding", "description": "Unrelated fixture",
            "tags": ["ranked-probe"], "complexity": "low", "model": "codex"
        }),
    );
    let archived_id = archived["id"].as_str().unwrap();
    orbit_ok(
        workspace
            .cmd()
            .args(["task", "update", archived_id, "--status", "archived"]),
    );

    let query = json!({
        "kind": "task", "query": "rankalpha rankbeta rankgamma", "tag": ["ranked-probe"]
    });
    let mut widened = query.clone();
    widened["all"] = json!(true);
    let widened = client.call_tool_ok("orbit_search", widened);
    assert_eq!(widened["results"][0]["id"], archived_id, "{widened}");
    let found = client.call_tool_ok("orbit_search", query.clone());
    assert_eq!(found["results"], json!([]));
    assert!(
        has_status_note(&found, "open tasks only"),
        "task hint missing: {found}"
    );
    let mut explicit = query;
    explicit["status"] = json!(["task:open"]);
    let explicit = client.call_tool_ok("orbit_search", explicit);
    assert!(!has_status_note(&explicit, "open tasks only"), "{explicit}");

    // One open and one resolved record: the second page exists only when
    // widened, while neither status subset alone reaches it.
    let add = |client: &mut McpClient| {
        client.call_tool_ok(
            "orbit_friction",
            json!({"action": "add", "body": "paged friction needle", "model": "codex"}),
        )
    };
    add(&mut client);
    let resolved = add(&mut client);
    orbit_ok(
        workspace
            .cmd()
            .args(["friction", "resolve", resolved["id"].as_str().unwrap()]),
    );

    let query = json!({
        "kind": "friction", "query": "paged friction needle", "scope": "shared",
        "limit": 1, "offset": 1
    });
    let mut widened = query.clone();
    widened["all"] = json!(true);
    let widened = client.call_tool_ok("orbit_search", widened);
    assert_eq!(widened["results"].as_array().unwrap().len(), 1, "{widened}");
    let found = client.call_tool_ok("orbit_search", query.clone());
    assert_eq!(found["results"], json!([]));
    assert!(
        has_status_note(&found, "open frictions only"),
        "friction hint missing: {found}"
    );
    let mut explicit = query.clone();
    explicit["status"] = json!(["friction:open"]);
    let explicit = client.call_tool_ok("orbit_search", explicit);
    assert!(
        !has_status_note(&explicit, "open frictions only"),
        "{explicit}"
    );
    // Past the last widened page, widening would reveal nothing.
    let mut past_end = query;
    past_end["offset"] = json!(2);
    let past_end = client.call_tool_ok("orbit_search", past_end);
    assert!(
        !has_status_note(&past_end, "open frictions only"),
        "{past_end}"
    );
}

fn has_status_note(response: &Value, hidden: &str) -> bool {
    let expected = format!("default status filter ({hidden})");
    response["notes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|note| note.as_str().unwrap().contains(&expected))
}

/// The friction-curation inventory walks `scope: "workspace"` open records in
/// pages without a tag filter, so untagged records past page one are reached,
/// resolved controls stay excluded, equal-`created_at` pairs keep one stable
/// order across page boundaries, and a peer workspace's record stays hidden.
#[test]
fn friction_curation_paging_walks_untagged_open_records_in_workspace_scope() {
    let workspace = McpWorkspace::init();
    let other = workspace.scratch("friction-paging-peer");
    crate::git_repo::run(&other, &["init", "--quiet"]);
    cli_ok(
        &other,
        &workspace.home,
        &["workspace", "init", "--name", "friction-paging-peer"],
    );
    cli_ok(
        &other,
        &workspace.home,
        &[
            "friction",
            "add",
            "--body",
            "peer workspace open friction",
            "--model",
            "codex",
            "--json",
        ],
    );

    let add_friction = |body: &str, tag: Option<&str>| -> Value {
        let mut args = vec!["friction", "add", "--body", body, "--model", "codex"];
        if let Some(tag) = tag {
            args.extend(["--tag", tag]);
        }
        args.push("--json");
        let output = cli_ok(&workspace.work, &workspace.home, &args);
        serde_json::from_slice(&output.stdout).unwrap()
    };

    let tagged_open = add_friction("tagged open page one", Some("tooling"));
    let resolved_control = add_friction("resolved control record", None);
    let untagged_a = add_friction("untagged open boundary first", None);
    let untagged_b = add_friction("untagged open boundary second", None);

    orbit_ok(workspace.cmd().args([
        "friction",
        "resolve",
        resolved_control["id"].as_str().unwrap(),
    ]));

    // Fix deterministic timestamps with an exact created_at tie across the page
    // boundary and the resolved control sitting chronologically in the middle.
    // `orbit friction add` assigns default tag `other`; clear tags on the two
    // boundary rows so they are truly untagged and unreachable by any tag filter.
    let db = rusqlite::Connection::open(workspace.home.join(".orbit/orbit.db")).unwrap();
    for (record, timestamp) in [
        (&tagged_open, "2026-12-01T11:00:00.000000000Z"),
        (&resolved_control, "2026-12-01T11:30:00.000000000Z"),
        (&untagged_a, "2026-12-01T12:00:00.000000000Z"),
        (&untagged_b, "2026-12-01T12:00:00.000000000Z"),
    ] {
        db.execute(
            "UPDATE friction_records SET created_at = ?1 WHERE friction_id = ?2",
            rusqlite::params![timestamp, record["id"].as_str().unwrap()],
        )
        .unwrap();
    }
    for record in [&untagged_a, &untagged_b] {
        let friction_id = record["id"].as_str().unwrap();
        let workspace_id = record["workspace_id"].as_str().unwrap();
        db.execute(
            "UPDATE friction_records SET tags_json = '[]' WHERE workspace_id = ?1 AND friction_id = ?2",
            rusqlite::params![workspace_id, friction_id],
        )
        .unwrap();
        db.execute(
            "DELETE FROM friction_record_tags WHERE workspace_id = ?1 AND friction_id = ?2",
            rusqlite::params![workspace_id, friction_id],
        )
        .unwrap();
    }
    drop(db);

    let expected_ids = vec![
        tagged_open["canonical_id"].as_str().unwrap().to_string(),
        untagged_a["canonical_id"].as_str().unwrap().to_string(),
        untagged_b["canonical_id"].as_str().unwrap().to_string(),
    ];
    let own_workspace_id = tagged_open["workspace_id"].as_str().unwrap();
    let resolved_id = resolved_control["id"].as_str().unwrap();

    // Verify both an operator-granted server (which could widen `scope: "shared"`)
    // and a managed-run session (which runs curation with only `orbit.search`).
    let mut operator = workspace.serve_with_args(&["--operator"]);
    let mut managed = workspace.serve_with_args_and_env(
        &[],
        &[
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_RUN_ID", "jrun-friction-paging-test"),
            ("ORBIT_AGENT_NAME", "codex"),
            ("ORBIT_AGENT_MODEL", "gpt-6-sol"),
            ("ORBIT_TASK_ACTOR_KIND", "agent"),
            ("ORBIT_ACTIVITY_TOOLS", "orbit.search"),
        ],
    );

    for (label, client) in [("operator", &mut operator), ("managed", &mut managed)] {
        // Tag narrowing drops every untagged record.
        let tagged_only = client.call_tool_ok(
            "orbit_search",
            json!({
                "kind": "friction",
                "status": "friction:open",
                "scope": "workspace",
                "tag": ["tooling"],
                "limit": 2,
                "offset": 0,
                "model": "codex"
            }),
        );
        assert_eq!(
            tagged_only["results"].as_array().unwrap().len(),
            1,
            "{label}: tag filter should drop untagged rows: {tagged_only}"
        );

        let page1 = client.call_tool_ok(
            "orbit_search",
            json!({
                "kind": "friction",
                "status": "friction:open",
                "scope": "workspace",
                "limit": 2,
                "offset": 0,
                "model": "codex"
            }),
        );
        let page1_hits = page1["results"].as_array().unwrap();
        assert_eq!(page1_hits.len(), 2, "{label}: page 1: {page1}");
        assert!(
            page1["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|note| note.as_str().unwrap().contains("truncated at 2 records")),
            "{label}: page 1 must report truncation: {page1}"
        );

        let page2 = client.call_tool_ok(
            "orbit_search",
            json!({
                "kind": "friction",
                "status": "friction:open",
                "scope": "workspace",
                "limit": 2,
                "offset": 2,
                "model": "codex"
            }),
        );
        let page2_hits = page2["results"].as_array().unwrap();
        assert_eq!(page2_hits.len(), 1, "{label}: page 2: {page2}");
        assert!(
            page2["notes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|note| !note.as_str().unwrap().contains("truncated")),
            "{label}: final page must omit truncation note: {page2}"
        );
        assert_eq!(
            page2_hits[0]["record"]["tags"],
            json!([]),
            "{label}: later page must return the untagged open record: {page2}"
        );

        let mut collected = Vec::new();
        for hit in page1_hits.iter().chain(page2_hits.iter()) {
            assert_eq!(
                hit["workspace"]["workspace_id"], own_workspace_id,
                "{label}: scope=workspace must not widen: {hit}"
            );
            assert_ne!(
                hit["id"], resolved_id,
                "{label}: resolved control record must stay excluded: {hit}"
            );
            let canonical_id = hit["canonical_id"].as_str().unwrap();
            assert_eq!(hit["record"]["canonical_id"], canonical_id);
            collected.push(canonical_id.to_string());
        }
        assert_eq!(
            collected, expected_ids,
            "{label}: paged walk must match canonical order with no gaps or duplicates"
        );

        // Single-row paging across the exact created_at tie matches the two-row walk.
        let mut single_page_ids = Vec::new();
        for offset in 0..3 {
            let page = client.call_tool_ok(
                "orbit_search",
                json!({
                    "kind": "friction",
                    "status": "friction:open",
                    "scope": "workspace",
                    "limit": 1,
                    "offset": offset,
                    "model": "codex"
                }),
            );
            let hits = page["results"].as_array().unwrap();
            assert_eq!(hits.len(), 1, "{label}: offset {offset}: {page}");
            single_page_ids.push(hits[0]["canonical_id"].as_str().unwrap().to_string());
        }
        assert_eq!(single_page_ids, expected_ids, "{label}: 1-row paging order");
    }

    // Confirm the resolved control record still exists outside the open inventory.
    let resolved_view = operator.call_tool_ok(
        "orbit_search",
        json!({
            "kind": "friction",
            "status": "friction:resolved",
            "scope": "workspace",
            "limit": 10,
            "offset": 0,
            "model": "codex"
        }),
    );
    assert_eq!(resolved_view["results"].as_array().unwrap().len(), 1);
    assert_eq!(resolved_view["results"][0]["id"], resolved_id);
}
