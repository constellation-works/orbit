//! Worker MCP routing to its bound remote owner.

use super::*;

fn plant_transparent_ssh_stub(bin: &Path, owner_home: &Path, owner_work: &Path) {
    plant_agent_cli_stub(bin, "ssh");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, shlex, subprocess, sys
argv = shlex.split(sys.argv[-1])
assert argv.pop(0) == 'orbit'
env = os.environ.copy()
env['HOME'] = {home}
env['USERPROFILE'] = {home}
sys.exit(subprocess.call([{binary}] + argv, cwd={work}, env=env, stderr=subprocess.DEVNULL))
"#,
        home = json!(owner_home),
        work = json!(owner_work),
        binary = json!(env!("CARGO_BIN_EXE_orbit")),
    );
    let stub = bin.join("ssh");
    std::fs::write(&stub, script).expect("write transparent ssh stub");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
        .expect("chmod transparent ssh stub");
}

#[test]
fn claimed_worker_reads_owner_records_and_preserves_workspace_routing() {
    if crate::isolated_test::run_in_child_with_env(
        "mcp_roundtrip::worker_routing::claimed_worker_reads_owner_records_and_preserves_workspace_routing",
        &[("ORBIT_AGENT_MODEL", "codex")],
    ) {
        return;
    }

    struct DummyOwner;
    impl orbit_tools::OwnerCoordinator for DummyOwner {
        fn call(
            &self,
            _name: &str,
            _input: Value,
            _session: orbit_types::tool::ToolSessionContext,
        ) -> Result<Value, orbit_common::OrbitError> {
            unreachable!()
        }
    }

    let owner = McpWorkspace::init();
    // This routing fixture claims work without a before-landing review lane.
    owner.run_ok(&["config", "set", "review.timing", "off"]);
    std::fs::write(owner.work.join("work.rs"), "fn work() {}\n").expect("task context");
    let (owner_machine_id, _) = machine_identity(&owner.home);
    let mut owner_operator = owner.serve_with_args(&["--operator"]);
    let task = owner_operator.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "Remote worker route probe",
            "description": "Probe",
            "complexity": "low",
            "model": "codex",
            "context_files": ["file:work.rs"],
        }),
    );
    let task_id = task["id"].as_str().expect("task id");
    owner_operator.call_tool_ok(
        "orbit_task_update",
        json!({"id": task_id, "plan": "Validate remote worker artifact routing"}),
    );
    owner_operator.call_tool_ok(
        "orbit_task_update",
        json!({"id": task_id, "status": "backlog"}),
    );
    let owner_discovery = owner_operator.call_tool_ok("orbit_workspace_list", json!({}));
    let owner_workspace_id = owner_discovery["workspaces"][0]["id"]
        .as_str()
        .expect("owner workspace id");
    let owner_destination = format!("{owner_machine_id}/{owner_workspace_id}");
    drop(owner_operator);

    // A second workspace on the same owner must never leak into claimed reads.
    let other_work = owner.home.join("other-work");
    std::fs::create_dir_all(&other_work).expect("other owner workspace");
    assert!(
        crate::git_repo::command()
            .args(["init", "--quiet"])
            .current_dir(&other_work)
            .status()
            .expect("initialize other workspace Git")
            .success()
    );
    orbit_ok(McpWorkspace::orbit_command(&other_work, &owner.home).args([
        "workspace",
        "init",
        "--name",
        "other-owner-workspace",
    ]));
    orbit_ok(
        McpWorkspace::orbit_command(&other_work, &owner.home).args([
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            &json!({"title": "Remote worker route probe", "description": "Other workspace record",
                "complexity": "low", "workspace": other_work, "model": "codex"})
            .to_string(),
        ]),
    );

    let worker = McpWorkspace::init_with_task_prefix("mcp-roundtrip", &[], "WRK");
    let (worker_machine_id, _) = machine_identity(&worker.home);
    std::fs::write(
        worker.home.join(".orbit").join("hosts.toml"),
        format!(
            "schema_version = 1\n\n[[hosts]]\nname = \"owner-host\"\nmachine_id = \"{owner_machine_id}\"\nssh = \"owner-ssh\"\ntask_prefix = \"TST\"\n"
        ),
    )
    .expect("write hosts.toml");

    plant_transparent_ssh_stub(
        &McpWorkspace::stub_bin_dir(&worker.home),
        &owner.home,
        &owner.work,
    );

    // Exercise prefix-routed CLI preparation before registering the worker.
    let scratch = worker.work.join(".orbit/tmp");
    std::fs::create_dir_all(&scratch).expect("worker scratch");
    for (source, sibling, artifact_path) in [
        (
            "cli-source.txt ",
            Some("cli-source.txt"),
            "evidence/cli-exact.txt",
        ),
        ("cli-lone.txt ", None, "evidence/cli-lone.txt"),
    ] {
        std::fs::write(scratch.join(source), b"exact CLI bytes\n").expect("exact source");
        if let Some(sibling) = sibling {
            std::fs::write(scratch.join(sibling), b"wrong sibling bytes\n")
                .expect("trimmed sibling");
        }
        orbit_ok(
            McpWorkspace::orbit_command(&worker.work, &worker.home).args([
                "task",
                "artifact",
                "put",
                task_id,
                &format!(".orbit/tmp/{source}"),
                "--path",
                &format!(" {artifact_path} "),
                "--model",
                "codex",
            ]),
        );
        let mut owner_client = owner.serve();
        let read = owner_client.call_tool_ok(
            "orbit_task_artifact",
            json!({"action": "get", "id": task_id, "path": artifact_path}),
        );
        assert_eq!(read["content"], "exact CLI bytes\n", "{source:?}");
    }

    // Artifact reads and writes require a live owner claim, unlike task.show.
    use orbit_mcp::federated::{Destination, FederatedMcpHost, SshDestinationProbe};
    let path = stub_first_path(&McpWorkspace::stub_bin_dir(&worker.home));
    let _path = test_env::scoped([("PATH", Some(path.to_str().expect("fixture PATH")))]);
    let follower = FederatedMcpHost::new(
        vec![Destination::ssh("owner-ssh", &owner_machine_id)],
        std::sync::Arc::new(SshDestinationProbe::new(
            &orbit_common::EnvSnapshot::capture(),
            worker_machine_id.clone(),
            RESPONSE_TIMEOUT,
            RESPONSE_TIMEOUT,
            None,
            orbit_mcp::McpSessionAuthority::Agent,
        )),
    );
    let call = |name: &str, mut input: Value| {
        input["workspace"] = json!(owner_destination);
        follower
            .call_internal_drain(name, input, Default::default())
            .expect("owner claim protocol")
    };
    let probe = call("orbit.drain.probe", json!({}));
    let admitted = call(
        "orbit.task.pull",
        json!({
            "request_id": "worker-artifact-admission", "caller_version": probe["binary_version"],
            "caller_schema": probe["protocol_schema"], "caller_before_pr": false,
            "run_context": {"run_id": "worker-drain", "job_name": "workspace_pull_pipeline"},
            "ship": probe["ship"],
        }),
    );
    assert_eq!(
        admitted["receipt"]["claim"]["task_id"], task_id,
        "{admitted}"
    );
    let claim_id = admitted["receipt"]["claim"]["claim_id"]
        .as_str()
        .expect("claim id");
    call(
        "orbit.drain.claim.bind",
        json!({
            "claim_id": claim_id, "run_id": "run-test-1", "ship": probe["ship"],
        }),
    );

    let binding = orbit_types::tool::WorkerInvocation {
        owner_machine_id: owner_machine_id.clone(),
        owner_workspace_id: owner_workspace_id.to_string(),
        owner_destination: owner_destination.clone(),
        task_id: task_id.to_string(),
        claim_id: claim_id.into(),
        execution: orbit_types::task::ExecutionLocation {
            machine_id: worker_machine_id.clone(),
            machine_name: None,
        },
        bound_run_id: "run-test-1".into(),
    };

    let runtime = orbit_core::runtime::with_worker_invocation(
        orbit_core::composition::from_roots(
            &worker.home.join(".orbit"),
            &worker.work.join(".orbit"),
        )
        .expect("open worker runtime"),
        binding,
        std::sync::Arc::new(DummyOwner),
    )
    .expect("bind worker invocation");

    orbit_core::test_support::fixture_engine::RunLifecycle::register_worker_process(
        &orbit_core::test_support::EngineHost::new(&runtime),
        std::process::id(),
    )
    .expect("register worker process");

    let mut client = worker.serve();

    // Admitted over the real drain protocol, these reads must return owner
    // records rather than the empty worker store or another owner workspace.
    let listed = client.call_tool_ok("orbit_task_list", json!({"fields": ["id", "title"]}));
    assert_eq!(
        listed["tasks"],
        json!([{"id": task_id, "title": "Remote worker route probe"}])
    );
    let found = client.call_tool_ok(
        "orbit_search",
        json!({"query": "Remote worker route probe", "kind": "task"}),
    );
    assert_eq!(found["results"][0]["id"], task_id, "{found}");
    assert_eq!(
        found["results"].as_array().expect("search results").len(),
        1,
        "only the claimed workspace: {found}"
    );
    for (tool, input, expected) in [
        (
            "orbit.task.list",
            json!({"fields": ["id", "title"]}),
            listed.clone(),
        ),
        (
            "orbit.search",
            json!({"query": "Remote worker route probe", "kind": "task"}),
            found.clone(),
        ),
    ] {
        let output = orbit_ok(
            McpWorkspace::orbit_command(&worker.work, &worker.home).args([
                "tool",
                "run",
                tool,
                "--input",
                &input.to_string(),
            ]),
        );
        let actual: Value = serde_json::from_slice(&output.stdout).expect("CLI owner response");
        assert_eq!(
            actual, expected,
            "{tool}: CLI and MCP reach the same owner records"
        );
    }
    for input in [
        json!({"all_workspaces": true}),
        json!({"allWorkspaces": "true"}),
        json!({"workspaces": ["ws_other"]}),
        json!({"workspace_scope": [owner_workspace_id]}),
    ] {
        let mut input = input;
        input["query"] = json!("Remote worker route probe");
        let refused = client.call_tool_err("orbit_search", input);
        assert_eq!(refused["code"], "policy_denied", "{refused}");
    }
    for tool in ["orbit_search", "orbit_task_list"] {
        let refused =
            client.call_tool_err(tool, json!({"workspace": "ws_other", "query": "probe"}));
        // Workspace-required tools may reject an unknown selector before the
        // claim binding is resolved; neither refusal may return foreign records.
        assert!(
            matches!(
                refused["code"].as_str(),
                Some("policy_denied" | "invalid_input")
            ),
            "{refused}"
        );
    }

    // The worker reads the source before forwarding bytes to its remote owner.
    // MCP must trim even when an exact trailing-space sibling also exists.
    for (source, sibling, artifact_path) in [
        ("source.txt", false, "evidence/trimmed-only.txt"),
        ("siblings.txt", true, "evidence/trimmed-sibling.txt"),
    ] {
        std::fs::write(scratch.join(source), b"trimmed MCP bytes\n").expect("trimmed source");
        if sibling {
            std::fs::write(scratch.join(format!("{source} ")), b"exact CLI bytes\n")
                .expect("trailing-space sibling");
        }
        client.call_tool_ok(
            "orbit_task_artifact",
            json!({"action": "put",
                "id": task_id, "source_path": format!(".orbit/tmp/{source} "),
                "path": format!(" {artifact_path} "), "model": "codex",
            }),
        );
        let read = client.call_tool_ok(
            "orbit_task_artifact",
            json!({"action": "get", "id": task_id, "path": artifact_path}),
        );
        assert_eq!(read["content"], "trimmed MCP bytes\n", "{source}");
    }

    // Preparation still refuses workspace escapes and over-limit reads before
    // forwarding an attachment, even with a live owner claim.
    let outside = worker.home.join("outside.txt");
    std::fs::write(&outside, b"outside bytes").expect("outside source");
    std::os::unix::fs::symlink(&outside, scratch.join("escape.txt")).expect("escape symlink");
    std::fs::File::create(scratch.join("oversized.txt"))
        .expect("oversized source")
        .set_len(orbit_types::task::MAX_TASK_ARTIFACT_CONTENT_BYTES + 1)
        .expect("oversized length");
    let mut owner_client = owner.serve();
    let before = owner_client.call_tool_ok(
        "orbit_task_show",
        json!({"id": task_id, "fields": ["artifacts"]}),
    );
    for source in [
        outside.to_str().expect("outside path"),
        ".orbit/tmp/escape.txt ",
        ".orbit/tmp/oversized.txt ",
    ] {
        let refused = client.call_tool_err(
            "orbit_task_artifact",
            json!({"action": "put", "id": task_id, "source_path": source, "path": "evidence/refused.txt"}),
        );
        assert_eq!(refused["code"], "invalid_input", "{source}: {refused}");
    }
    assert_eq!(
        owner_client.call_tool_ok(
            "orbit_task_show",
            json!({"id": task_id, "fields": ["artifacts"]})
        ),
        before,
        "refused source preparation must not change owner artifacts"
    );
    drop(owner_client);

    // Absent, null, and blank selectors route to the remote owner destination.
    for absent in [Value::Null, json!(""), json!("   ")] {
        let shown = client.call_tool_ok(
            "orbit_task_show",
            json!({ "id": task_id, "workspace": absent }),
        );
        assert_eq!(
            shown["id"], task_id,
            "null/blank must route to owner: {shown}"
        );
        assert_eq!(shown["title"], "Remote worker route probe");
    }

    let implicit = client.call_tool_ok("orbit_task_show", json!({ "id": task_id }));
    assert_eq!(implicit["id"], task_id);

    // Explicit valid selectors (matching destination, workspace ID) also succeed.
    for valid in [
        json!(owner_destination),
        json!(owner_workspace_id),
        json!(worker.work),
    ] {
        let shown = client.call_tool_ok(
            "orbit_task_show",
            json!({ "id": task_id, "workspace": valid }),
        );
        assert_eq!(shown["id"], task_id);
    }

    // A non-string selector is refused.
    for invalid in [json!(42), json!(true), json!(["array"])] {
        let refused = client.call_tool_err(
            "orbit_task_show",
            json!({ "id": task_id, "workspace": invalid }),
        );
        assert_eq!(refused["code"], "invalid_input", "{refused}");
        assert!(
            refused["message"]
                .as_str()
                .is_some_and(|m| m.contains("`workspace` must be a string")),
            "must describe invalid input: {refused}"
        );
    }

    // A string naming another workspace is denied as a binding mismatch.
    let denied = client.call_tool_err(
        "orbit_task_show",
        json!({ "id": task_id, "workspace": "ws_other" }),
    );
    assert_eq!(denied["code"], "policy_denied", "{denied}");
    assert!(
        denied["message"]
            .as_str()
            .is_some_and(|m| m.contains("worker workspace binding mismatch")),
        "must deny as binding mismatch: {denied}"
    );

    // Routed `orbit_task_add` through the claimed worker reaches the owner's
    // shared creation path: valid hold appends `no-drain` without dropping
    // explicit tags, RFC 3339 `not_before` persists in UTC, claim provenance
    // is recorded, and invalid inputs / unauthorized grants write nothing.
    let routed = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "Routed held and scheduled task",
            "description": "Created from a claimed worker.",
            "complexity": "low",
            "tags": ["docs"],
            "hold": { "reason": "Waiting on parent", "until": "Parent merges" },
            "not_before": "2099-01-01T11:00:00+02:00",
            "relations": [{ "type": "spawned_from", "target": task_id }],
        }),
    );
    let routed_id = routed["id"].as_str().expect("routed id").to_string();
    let shown = client.call_tool_ok("orbit_task_show", json!({ "id": routed_id }));
    let tags: Vec<&str> = shown["tags"]
        .as_array()
        .expect("tags")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(tags.contains(&"docs"), "{shown}");
    assert!(tags.contains(&"no-drain"), "{shown}");
    assert_eq!(shown["hold"]["reason"], "Waiting on parent", "{shown}");
    assert_eq!(shown["hold"]["until"], "Parent merges", "{shown}");
    assert_eq!(shown["not_before"], "2099-01-01T09:00:00Z", "{shown}");
    assert!(
        shown["comments"].as_array().is_some_and(|comments| {
            comments.iter().any(|comment| {
                comment["message"]
                    .as_str()
                    .is_some_and(|msg| msg.contains(claim_id) && msg.contains("run-test-1"))
            })
        }),
        "routed create must record claim provenance: {shown}"
    );

    let owner_count_before = client.call_tool_ok("orbit_task_list", json!({}))["total"]
        .as_u64()
        .expect("owner task count");
    for (extra, expected_code) in [
        (json!({ "hold": {} }), "invalid_input"),
        (json!({ "not_before": "tomorrow" }), "invalid_input"),
        (
            json!({ "granted_tools": ["orbit.decision:list"] }),
            "capability_denied",
        ),
    ] {
        let mut args = json!({
            "title": "Refused routed create",
            "description": "Must not persist.",
            "complexity": "low",
            "relations": [{ "type": "spawned_from", "target": task_id }],
        });
        for (key, value) in extra.as_object().expect("extra object") {
            args[key] = value.clone();
        }
        client.assert_tool_error("orbit_task_add", args, expected_code);
    }
    let owner_count_after = client.call_tool_ok("orbit_task_list", json!({}))["total"]
        .as_u64()
        .expect("owner task count");
    assert_eq!(
        owner_count_after, owner_count_before,
        "refused routed creates must not persist tasks on the owner"
    );
}

#[test]
fn orbit_launched_worker_exposes_and_resolves_its_non_core_activity_grant() {
    if crate::isolated_test::run_in_child_with_env(
        "mcp_roundtrip::worker_routing::orbit_launched_worker_exposes_and_resolves_its_non_core_activity_grant",
        &[("ORBIT_AGENT_MODEL", "codex")],
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    let config_path = workspace.home.join(".orbit/config.toml");
    let mut config: toml_edit::DocumentMut = std::fs::read_to_string(&config_path)
        .unwrap()
        .parse()
        .unwrap();
    config["crews"]["sol"]["enabled"] = toml_edit::value(true);
    config["crews"]["sol"]["provider"] = toml_edit::value("codex");
    config["crews"]["sol"]["model"] = toml_edit::value("gpt-6-sol");
    config["crews"]["sol"]["backend"] = toml_edit::value("cli");
    std::fs::write(config_path, config.to_string()).unwrap();
    let evidence = workspace.home.join("worker-mcp.jsonl");
    let script = format!(
        r##"#!/usr/bin/env python3
import json, subprocess, sys
sys.stdin.read()
requests = [
 {{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-03-26","capabilities":{{}},"clientInfo":{{"name":"worker-probe","version":"1"}}}}}},
 {{"jsonrpc":"2.0","method":"notifications/initialized"}},
 {{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}},
 {{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"orbit_decision","arguments":{{"action":"list"}}}}}},
 {{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"orbit_decision","arguments":{{"action":"show","id":"never-granted"}}}}}},
]
result = subprocess.run([{binary}, "mcp", "serve"], input="".join(json.dumps(r)+"\n" for r in requests), text=True, capture_output=True, timeout=20)
open({evidence}, "w").write(result.stdout)
if result.returncode: sys.exit(result.returncode)
print(json.dumps({{"schemaVersion":1,"status":"success","result":{{}},"error":None}}))
"##,
        binary = json!(env!("CARGO_BIN_EXE_orbit")),
        evidence = json!(evidence),
    );
    let mut operator =
        workspace.serve_agent(&script, &["--operator", "--toolset", "pipelines"], &[]);
    let activity = workspace
        .home
        .join(".orbit/resources/activities/historical_invocation.yaml");
    let mut yaml = std::fs::read_to_string(&activity).unwrap();
    yaml.push_str("  tools:\n    - orbit.task.show\n    - orbit.decision:list\n");
    std::fs::write(activity, yaml).unwrap();
    let submitted = operator.call_tool_ok(
        "orbit_pipeline_invoke",
        json!({"job_name":"agent_invoke_pipeline","input":{},"model":"codex"}),
    );
    let terminal = wait_for_run(&mut operator, submitted["run_id"].as_str().unwrap());
    assert_eq!(terminal["state"], "success", "{terminal}");
    let messages: Vec<Value> = std::fs::read_to_string(evidence)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let listed = messages.iter().find(|v| v["id"] == 2).unwrap();
    let names = tool_names(listed);
    assert!(names.contains(&"orbit_task_show"), "{listed}");
    assert!(names.contains(&"orbit_decision"), "{listed}");
    let called = messages.iter().find(|v| v["id"] == 3).unwrap();
    assert_ne!(called["result"]["isError"], true, "{called}");
    // The activity allows only the `list` action of the advertised family.
    let other_action = messages.iter().find(|v| v["id"] == 4).unwrap();
    assert_eq!(other_action["result"]["isError"], true, "{other_action}");
    assert!(
        !other_action.to_string().contains("request_not_found"),
        "an action the activity does not allow is refused before any lookup: {other_action}"
    );

    // A task's exact operator grant already allowed by its implementing
    // activity must also reach that worker's MCP server.
    let resources = workspace.home.join(".orbit/resources");
    std::fs::write(
        resources.join("activities/agent_implement.yaml"),
        r#"schemaVersion: 2
kind: Activity
metadata:
  name: agent_implement
spec:
  type: agent_loop
  description: Probe an admitted task grant.
  input_schema_json:
    type: object
    properties:
      task_id: {type: string}
  instruction: Return the fixture response envelope.
  require_completion_envelope: true
  require_response_envelope: true
  wall_clock_timeout_seconds: 30
  tool_disallow_list:
    - proc.spawn
"#,
    )
    .unwrap();
    std::fs::write(
        resources.join("jobs/historical_invocation.yaml"),
        r#"schemaVersion: 2
kind: Job
metadata:
  name: agent_invoke_pipeline
spec:
  state: enabled
  kind: workflow
  steps:
    - id: invoke
      target: activity:agent_implement
      default_input:
        task_id: "{{ input.task_id }}"
"#,
    )
    .unwrap();
    let task = operator.call_tool_ok(
        "orbit_task_add",
        json!({
            "title":"Grant probe", "description":"Probe an admitted grant", "complexity":"low", "crew":"sol", "model":"codex",
            "granted_tools":["orbit.decision:list"]
        }),
    );
    assert_eq!(
        task["granted_tools"],
        json!(["orbit.decision:list"]),
        "{task}"
    );
    let submitted = operator.call_tool_ok(
        "orbit_pipeline_invoke",
        json!({
            "job_name":"agent_invoke_pipeline", "input":{"task_id":task["id"]}, "model":"codex"
        }),
    );
    let terminal = wait_for_run(&mut operator, submitted["run_id"].as_str().unwrap());
    assert_eq!(terminal["state"], "success", "{terminal}");
    let messages: Vec<Value> = std::fs::read_to_string(workspace.home.join("worker-mcp.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let listed = messages.iter().find(|v| v["id"] == 2).unwrap();
    let names = tool_names(listed);
    assert!(names.contains(&"orbit_decision"), "{names:?}");
    let called = messages.iter().find(|v| v["id"] == 3).unwrap();
    assert_ne!(called["result"]["isError"], true, "{called}");
}

#[test]
fn bound_session_unknown_workspace_explains_binding() {
    if crate::isolated_test::run_in_child_with_env(
        "mcp_roundtrip::worker_routing::bound_session_unknown_workspace_explains_binding",
        &[],
    ) {
        return;
    }
    let workspace = McpWorkspace::init_with_workspace_name("bound-example");
    let alpha_dir = workspace.home.join("alpha");
    let shadow_dir = workspace.home.join("shadow");
    let deleted_dir = workspace.home.join("deleted-ws");
    init_checkout(&workspace.home, &alpha_dir, "alpha");
    init_checkout(&workspace.home, &shadow_dir, "ws_alpha");
    init_checkout(&workspace.home, &deleted_dir, "deleted-ws");
    std::fs::remove_dir_all(&deleted_dir).expect("remove deleted checkout");

    let mut client =
        workspace.serve_with_args_and_env(&[], &[("ORBIT_WORKSPACE", "bound-example")]);
    let missing_checkout = workspace.home.join("missing-checkout");
    let missing_checkout = missing_checkout.to_string_lossy().into_owned();

    // ID-resolved reads ignore the binding when `workspace` is omitted, so the
    // refusal must name the bound workspace as the filter to keep.
    for (tool, id_read) in [
        ("orbit_task_show", json!({"id": "TST-1"})),
        (
            "orbit_task_artifact",
            json!({"action": "get", "id": "TST-1", "path": "qa/note.md"}),
        ),
    ] {
        for selector in ["unknown-example", missing_checkout.as_str()] {
            let mut arguments = id_read.clone();
            arguments["workspace"] = json!(selector);
            let refused = client.assert_tool_error(tool, arguments, "invalid_input");
            let message = refused["message"].as_str().expect("refusal message");
            assert!(
                message.contains(&format!("unknown workspace selector '{selector}'")),
                "{tool}: {message}"
            );
            assert!(
                message.contains(
                    "this session is bound to workspace 'bound-example'; pass `workspace` as 'bound-example' to keep that filter"
                ),
                "{tool}: {message}"
            );
            assert!(
                message.contains(
                    "omitting `workspace` looks the task up by its ID in whichever workspace owns it"
                ),
                "{tool}: {message}"
            );
        }
    }

    // Other workspace-scoped calls resolve an omitted selector through the
    // binding, so their remedy stays "omit".
    for selector in ["unknown-example", missing_checkout.as_str()] {
        let refused = client.assert_tool_error(
            "orbit_task_list",
            json!({"workspace": selector}),
            "invalid_input",
        );
        let message = refused["message"].as_str().expect("refusal message");
        assert!(
            message.contains(&format!("unknown workspace selector '{selector}'")),
            "{message}"
        );
        assert!(
            message
                .contains("this session is bound to workspace 'bound-example'; omit `workspace`"),
            "{message}"
        );
        assert!(!message.contains("pass `workspace` as"), "{message}");
    }

    // The id-only read follows the task into `alpha`, the workspace that owns
    // it, while the retry the refusal describes stays a fail-closed filter on
    // the bound workspace.
    let alpha_task = id_of(&stdout_json(&tool_ok_at(
        &alpha_dir,
        &workspace.home,
        "orbit.task.add",
        json!({
            "title": "Owned by alpha, read from the bound session",
            "description": "Addressed by ID alone",
            "workspace": utf8(&alpha_dir),
            "complexity": "low",
            "model": "codex",
        }),
    )));
    let shown = client.show_task(&alpha_task);
    assert_eq!(shown["id"], json!(alpha_task));
    assert_eq!(shown["workspace"]["name"], "alpha", "{shown}");
    let missed = client.call_tool_err(
        "orbit_task_show",
        json!({ "id": alpha_task, "workspace": "bound-example" }),
    );
    assert!(
        message_contains(&missed, &alpha_task),
        "the bound filter named by the refusal must not find alpha's task: {missed}"
    );

    for (argument, expected_fragment) in [
        (json!(123), "`workspace` must be a string"),
        (json!("ws_alpha"), "ambiguous workspace selector 'ws_alpha'"),
        (
            json!("deleted-ws"),
            "workspace 'deleted-ws' (ws_deleted-ws) is invalid on this machine",
        ),
    ] {
        let refused = client.assert_tool_error(
            "orbit_task_show",
            json!({"id": "TST-1", "workspace": argument}),
            "invalid_input",
        );
        let message = refused["message"].as_str().expect("refusal message");
        assert!(message.contains(expected_fragment), "{message}");
        assert!(
            !message.contains("unknown workspace selector"),
            "non-unknown refusal must not classify as unknown selector: {message}"
        );
        assert!(
            !message.contains("omit `workspace`"),
            "non-unknown refusal must not add bound-session omission guidance: {message}"
        );
    }
}
