use super::*;

fn desktop_writes_reconcile_after_restart_and_reject_stale_or_implicit_destinations() {
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let mut client = workspace.serve_with_args(&["--toolset", "runs"]);
    let create = json!({"workspace":selector,"model":"codex","request_id":"desktop-create-proof","title":"Desktop capture","description":"Durable evidence","acceptance_criteria":["One effect across restart"]});
    let created = client.call_tool_ok("orbit_task_add", create.clone());
    let id = created["snapshot"]["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(id.starts_with("TST-"), "public task ID: {created}");
    assert_eq!(created["workspace"], selector);
    assert_eq!(created["snapshot"]["task"]["status"], "proposed");
    let other = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "workspace": selector,
            "model": "codex",
            "request_id": "desktop-other-task",
            "title": "Maple other",
            "description": "Search control row",
            "acceptance_criteria": ["It remains outside the matching search"]
        }),
    );
    let other_id = other["snapshot"]["task"]["id"]
        .as_str()
        .expect("other task ID");
    assert_ne!(other_id, id);
    drop(client);
    let mut client = workspace.serve_with_args(&["--toolset", "runs"]);
    let replay = client.call_tool_ok("orbit_task_add", create.clone());
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["snapshot"]["task"]["id"], id);
    let mut changed = create.clone();
    changed["title"] = json!("Changed retry");
    assert_eq!(
        client.call_tool_ok("orbit_task_add", changed)["mutation_applied"],
        false
    );
    for bad_id in ["/unsafe", &"x".repeat(129)] {
        let mut invalid = create.clone();
        invalid["request_id"] = json!(bad_id);
        let refused = client.call_tool_ok("orbit_task_add", invalid);
        assert_eq!(refused["mutation_applied"], false, "{bad_id}: {refused}");
        assert_eq!(
            refused["refusal"]["code"], "desktop_validation_refused",
            "{bad_id}: {refused}"
        );
        assert!(
            refused["refusal"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("request_id must contain 1 to 128")),
            "{bad_id}: {refused}"
        );
    }
    let comment = json!({"workspace":selector,"model":"codex","request_id":"desktop-comment-proof","id":id,"expected_revision":replay["snapshot"]["revision"],"comment":"Recorded once"});
    let first = client.call_tool_ok("orbit_task_update", comment.clone());
    drop(client);
    let mut client = workspace.serve_with_args(&["--toolset", "runs"]);
    let again = client.call_tool_ok("orbit_task_update", comment);
    assert_eq!(again["replayed"], true);
    assert_eq!(
        again["snapshot"]["comments_total"],
        first["snapshot"]["comments_total"]
    );
    // Both cached advertised names and canonical retired names are unavailable.
    for name in [
        "orbit_desktop_read",
        "orbit_desktop_task_snapshot",
        "orbit_desktop_task_write",
        "orbit_desktop_drain",
        "orbit_desktop_automation",
        "orbit.desktop.read",
        "orbit.desktop.task.snapshot",
        "orbit.desktop.task.write",
        "orbit.desktop.drain",
        "orbit.desktop.automation",
    ] {
        let error = client.call_tool_err(name, json!({"workspace":selector}));
        assert_eq!(error["code"], "tool_not_found", "{name}: {error}");
    }
    let stale = client.call_tool_ok("orbit_task_update", json!({"workspace":selector,"request_id":"desktop-stale-proof","id":id,"expected_revision":replay["snapshot"]["revision"],"title":"Stale edit"}));
    assert_eq!(stale["conflict"]["code"], "revision_conflict");
    assert_eq!(stale["snapshot"]["task"]["title"], "Desktop capture");
    let snapshot = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true}),
    );
    assert_eq!(snapshot["revision"], again["snapshot"]["revision"]);
    assert_eq!(snapshot["actions"]["complete"]["enabled"], false);
    let projected = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true,"fields":["revision"]}),
    );
    assert_eq!(projected["revision"], snapshot["revision"]);
    assert_eq!(projected.as_object().unwrap().len(), 2);
    for projection in [json!({"fields":["revison"]}), json!({"field":"revison"})] {
        let mut input = json!({"workspace":selector,"id":id,"snapshot":true});
        input
            .as_object_mut()
            .unwrap()
            .extend(projection.as_object().unwrap().clone());
        let refused = client.call_tool_err("orbit_task_show", input);
        let message = refused["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("revison") && message.contains("revision"),
            "{refused}"
        );
    }
    let single = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true,"field":"revision"}),
    );
    assert_eq!(single["value"], snapshot["revision"]);
    let limited = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true,"limit":1}),
    );
    assert_eq!(limited["revision"], snapshot["revision"]);
    assert!(limited["note"].as_str().unwrap().contains("ignored"));
    let projected_limit = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true,"field":"revision","limit":1}),
    );
    assert_eq!(
        projected_limit["value"], snapshot["revision"],
        "{projected_limit}"
    );
    assert_eq!(
        projected_limit["note"],
        "limit was ignored for snapshot: true"
    );
    let fields_limit = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true,"fields":["revision"],"limit":1}),
    );
    assert_eq!(
        fields_limit["revision"], snapshot["revision"],
        "{fields_limit}"
    );
    assert_eq!(fields_limit["note"], "limit was ignored for snapshot: true");
    assert_eq!(fields_limit.as_object().unwrap().len(), 3, "{fields_limit}");
    let review = client.call_tool_ok("orbit_task_update", json!({"workspace":selector,"id":id,"request_id":"projected-review","expected_revision":"stale","verdict":{"decision":"accept","rationale":"reviewed","criteria":[],"evidence":[]},"fields":["conflict"]}));
    assert_eq!(review["conflict"]["code"], "revision_conflict");
    assert_eq!(review["snapshot"]["revision"], snapshot["revision"]);
    for projection in [json!({"fields":["snapshot"]}), json!({"field":"snapshot"})] {
        let mut input = json!({"workspace":selector,"id":id,"request_id":"projected-stale-review","expected_revision":"stale","verdict":{"decision":"accept","rationale":"reviewed","criteria":[],"evidence":[]}});
        input
            .as_object_mut()
            .unwrap()
            .extend(projection.as_object().unwrap().clone());
        let reply = client.call_tool_ok("orbit_task_update", input);
        assert_eq!(reply["conflict"]["code"], "revision_conflict", "{reply}");
        assert_eq!(reply["snapshot"]["revision"], snapshot["revision"]);
    }
    let unchanged = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true}),
    );
    assert_eq!(unchanged["revision"], snapshot["revision"]);
    for (input, mode) in [
        (
            json!({"workspace":selector,"id":id,"snapshot":true,"bogus":true}),
            "snapshot",
        ),
        (
            json!({"workspace":selector,"id":id,"view":"bounded","fields":["title"]}),
            "view: bounded",
        ),
        (
            json!({"workspace":selector,"id":id,"request_id":"bad-review","expected_revision":"stale","verdict":{},"bogus":true}),
            "guarded update",
        ),
    ] {
        let tool = if mode == "guarded update" {
            "orbit_task_update"
        } else {
            "orbit_task_show"
        };
        let error = client.call_tool_err(tool, input);
        let text = error.to_string();
        assert!(text.contains(mode), "{error}");
        if mode == "guarded update" {
            assert!(
                text.contains("'fields'") && text.contains("'field'"),
                "guarded review unknown-key error must list both projection forms: {error}"
            );
        }
    }

    for (tool, input, mode) in [
        (
            "orbit_task_show",
            json!({"workspace":selector,"id":id,"snapshot":true,"limt":1}),
            "snapshot: true",
        ),
        (
            "orbit_task_show",
            json!({"workspace":selector,"id":id,"view":"bounded","limt":1}),
            "view: bounded",
        ),
        (
            "orbit_task_list",
            json!({"workspace":selector,"view":"bounded","limt":1}),
            "view: bounded",
        ),
    ] {
        let error = client.call_tool_err(tool, input);
        assert_eq!(error["code"], "invalid_input", "{error}");
        assert_eq!(error["did_you_mean"], json!(["limit"]), "{error}");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains("limt") && message.contains(mode),
            "{error}"
        );
        assert!(
            !message.contains("invalid input: invalid input:"),
            "mode refusal must carry one invalid input prefix: {error}"
        );
    }

    let bogus = client.call_tool_err(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"view":"bounded","bogus":true}),
    );
    assert_eq!(bogus["code"], "invalid_input", "{bogus}");
    assert!(bogus["did_you_mean"].is_null(), "{bogus}");
    let message = bogus["message"].as_str().unwrap();
    assert!(
        message.starts_with("invalid input: unknown field 'bogus'. Valid values: ")
            && message.ends_with("; not accepted with view: bounded; drop it"),
        "a refusal without a suggestion keeps one prefix and the mode clause: {bogus}"
    );

    let bounded = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"view":"bounded","limit":1}),
    );
    assert_eq!(bounded["task"]["id"], id, "{bounded}");

    let list = client.call_tool_ok("orbit_task_list", json!({"workspace":selector,"view":"bounded","search":"Desktop","status":"proposed","limit":1}));
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["id"], id);

    let key_search = client.call_tool_ok(
        "orbit_task_list",
        json!({"workspace":selector,"view":"bounded","search":id,"status":"proposed","limit":10}),
    );
    assert_eq!(key_search["total"], 1, "{key_search}");
    assert_eq!(key_search["items"][0]["id"], id, "{key_search}");

    let ordinary_search = client.call_tool_err(
        "orbit_task_list",
        json!({"workspace":selector,"search":"Desktop"}),
    );
    assert_eq!(
        ordinary_search["code"], "invalid_input",
        "{ordinary_search}"
    );
    let ordinary_message = ordinary_search["message"].as_str().unwrap_or_default();
    assert!(
        ordinary_message.contains("search")
            && ordinary_message.contains("view: bounded")
            && ordinary_message.contains("workspace"),
        "ordinary search refusal must direct callers to the bounded view and workspace: {ordinary_search}"
    );

    let default_list = stdout_json(&workspace.tool_ok("orbit.task.list", json!({})));
    assert!(
        default_list["tasks"]
            .as_array()
            .is_some_and(|tasks| tasks.iter().any(|task| task["id"] == id)),
        "the default task listing must not require workspace: {default_list}"
    );
    let cli_refusal = workspace.run(&[
        "tool",
        "run",
        "orbit.task.list",
        "--input",
        r#"{"view":"bounded"}"#,
        "--format",
        "json",
    ]);
    assert_eq!(
        cli_refusal.status.code(),
        Some(1),
        "a bounded task list without workspace must fail: {}",
        stderr(&cli_refusal)
    );
    assert!(cli_refusal.stdout.is_empty(), "{cli_refusal:?}");
    let cli_refusal: Value = serde_json::from_slice(&cli_refusal.stderr)
        .expect("CLI tool refusal is one JSON error object");
    assert_eq!(cli_refusal["code"], "invalid_input", "{cli_refusal}");
    let cli_refusal_message = cli_refusal["error"]
        .as_str()
        .expect("CLI tool refusal has a message");
    for part in [
        "`workspace`",
        "registered workspace name",
        "logical workspace ID",
        "`ws_*`",
        "absolute local checkout path",
        "omit `view`",
        "default task listing",
    ] {
        assert!(
            cli_refusal_message.contains(part),
            "missing {part:?}: {cli_refusal}"
        );
    }
    for (tool, input) in [
        ("orbit_task_list", json!({"view":"bounded"})),
        ("orbit_task_show", json!({"id":id,"snapshot":true})),
        (
            "orbit_task_update",
            json!({"id":id,"request_id":"implicit","expected_revision":"seen","comment":"proof"}),
        ),
    ] {
        assert_eq!(client.call_tool_err(tool, input)["code"], "invalid_input");
    }
    let missing_workspace =
        client.call_tool_err("orbit_task_update", json!({"id": id, "verdict": {}}));
    assert_eq!(missing_workspace["code"], "invalid_input");
    assert!(
        message_contains(&missing_workspace, "`verdict`"),
        "{missing_workspace}"
    );
    assert_eq!(
        client.call_tool_err(
            "orbit_run",
            json!({"action": "list", "workspace":selector,"view":"bounded"})
        )["code"],
        "capability_denied"
    );
    let mut federated = federated_client(&workspace);
    let discovered = federated.call_tool_ok("orbit_workspace_list", json!({}));
    let qualified = discovered["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "mcp-roundtrip")
        .unwrap()["selector"]
        .clone();
    assert!(qualified.is_string());
    let snapshot = federated.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":qualified,"id":id,"snapshot":true}),
    );
    assert_eq!(snapshot["workspace"], qualified);
    assert_eq!(snapshot["task"]["id"], id);
    federated.call_tool_err(
        "orbit_task_show",
        json!({"workspace":"ws_mcp-roundtrip","id":id,"snapshot":true}),
    );
}

fn domain_automation_stdio_preserves_observed_routine_state_and_refuses_dispatch_without_authority()
{
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let global = workspace.home.join(".orbit");
    let jobs = global.join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::write(jobs.join("stdio-maintenance.yaml"), "schemaVersion: 2\nkind: Job\nmetadata:\n  name: stdio-maintenance\nspec:\n  state: disabled\n  kind: workflow\n  max_active_runs: 1\n  steps:\n    - id: nap\n      spec:\n        type: deterministic\n        action: sleep\n        config: {}\n").unwrap();
    let routines = workspace.work.join(".orbit/routines");
    std::fs::create_dir_all(&routines).unwrap();
    let routine_path = routines.join("stdio-routine.yaml");
    std::fs::write(&routine_path,"schemaVersion: 1\nname: stdio-routine\nenabled: true\ntrigger:\n  cron: '0 9 * * *'\ntarget: job:stdio-maintenance\n").unwrap();
    let mut client = workspace.serve_with_args(&["--operator"]);
    let listed = client.call_tool_ok(
        "orbit_routine_control",
        json!({"workspace":selector,"action":"list"}),
    );
    assert!(
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "stdio-routine" && item["enabled"] == true),
        "{listed}"
    );
    let toggle = json!({"workspace":selector,"action":"toggle","name":"stdio-routine","target":"job:stdio-maintenance","expected_enabled":true,"enabled":false});
    let toggled = client.call_tool_ok("orbit_routine_control", toggle.clone());
    assert_eq!(toggled["changed"], true, "{toggled}");
    assert!(toggled.get("task_pilot").is_none(), "{toggled}");
    let pilot = "task-pilot-mcp-roundtrip";
    let change_pilot = |client: &mut McpClient, expected, enabled| {
        client.call_tool_ok(
            "orbit_routine_control",
            json!({"workspace": selector, "action": "toggle", "name": pilot,
                "target": "job:task_pilot_pipeline", "expected_enabled": expected,
                "enabled": enabled}),
        )
    };
    let off = change_pilot(&mut client, true, false);
    assert_eq!(off["task_pilot"], "off", "{off}");
    let same = change_pilot(&mut client, false, false);
    assert!(same.get("task_pilot").is_none(), "{same}");
    let on = change_pilot(&mut client, false, true);
    assert_eq!(on["task_pilot"], "on", "{on}");
    let after_toggle = std::fs::read(&routine_path).unwrap();
    let conflict = client.call_tool_err("orbit_routine_control", toggle);
    assert_eq!(conflict["code"], "invalid_input", "{conflict}");
    assert_eq!(
        conflict["message"],
        "invalid input: stale_routine_state: routine state changed while this action was pending; refresh before retrying",
        "{conflict}"
    );
    let unchanged = client.call_tool_ok(
        "orbit_routine_control",
        json!({"workspace":selector,"action":"toggle","name":"stdio-routine","target":"job:stdio-maintenance","expected_enabled":false,"enabled":false}),
    );
    assert_eq!(unchanged["changed"], false, "{unchanged}");
    for (name, target, message) in [
        (
            "missing-routine",
            "job:stdio-maintenance",
            "invalid input: routine_not_found: routine 'missing-routine' was not found",
        ),
        (
            "stdio-routine",
            "job:elsewhere",
            "invalid input: target_mismatch: routine target changed; refresh and confirm 'job:stdio-maintenance'",
        ),
    ] {
        let refused = client.call_tool_err(
            "orbit_routine_control",
            json!({"workspace":selector,"action":"toggle","name":name,"target":target,
                "expected_enabled":false,"enabled":true}),
        );
        assert_eq!(refused["code"], "invalid_input", "{refused}");
        assert_eq!(
            refused["message"], message,
            "the shared routine-edit refusal carries its code: {refused}"
        );
    }
    assert_eq!(std::fs::read(&routine_path).unwrap(), after_toggle);
    let set_trigger = |expected: &str| {
        json!({"workspace":selector,"action":"set_trigger","name":"stdio-routine",
            "target":"job:stdio-maintenance","expected_trigger":{"cron":expected},
            "trigger":{"cron":"0 9 * * *"}})
    };
    let stale = client.call_tool_err("orbit_routine_control", set_trigger("0 8 * * *"));
    assert_eq!(
        stale["message"],
        "invalid input: stale_routine_trigger: routine trigger changed while this edit was open; refresh before retrying",
        "{stale}"
    );
    let unchanged = client.call_tool_ok("orbit_routine_control", set_trigger("0 9 * * *"));
    assert_eq!(unchanged["changed"], false, "{unchanged}");
    assert_eq!(std::fs::read(&routine_path).unwrap(), after_toggle);
    drop(client);
    let mut client = workspace.serve_with_args(&["--operator", "--toolset", "pipelines"]);
    let reopened = client.call_tool_ok(
        "orbit_routine_control",
        json!({"workspace":selector,"action":"list"}),
    );
    assert!(
        reopened["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "stdio-routine" && item["enabled"] == false),
        "{reopened}"
    );
    let readiness = client.call_tool_ok(
        "orbit_workflow",
        json!({"action": "auto", "workspace":selector,"mode":"status"}),
    );
    assert_eq!(readiness["workspace"], selector);
    let catalog = client.call_tool_ok(
        "orbit_run",
        json!({"action": "list", "workspace":selector,"view":"bounded","include_catalog":true}),
    );
    assert!(
        catalog["catalog"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "stdio-maintenance" && item["state"] == "disabled"),
        "{catalog}"
    );
    assert_eq!(catalog["runs"]["total"], 0, "observation does not dispatch");
    client.call_tool_err(
        "orbit_pipeline_invoke",
        json!({"workspace":selector,"job_name":"stdio-maintenance","default_input":true}),
    );
    let mixed = client.call_tool_err(
        "orbit_pipeline_invoke",
        json!({"workspace":selector,"job_name":"stdio-maintenance","default_input":true,"input":{}}),
    );
    assert_eq!(mixed["code"], "invalid_input", "{mixed}");
    assert_eq!(
        mixed["message"],
        "invalid input: unknown field 'input'. Valid values: workspace, job_name, default_input, model",
        "the mixed form is refused before the disabled job is consulted: {mixed}"
    );
    client.call_tool_err(
        "orbit_run",
        json!({"action": "resume", "workspace":selector,"id":"jrun-missing"}),
    );
    client.call_tool_err(
        "orbit_workflow",
        json!({"action": "auto", "workspace":selector,"mode":"resize","id":"jrun-missing","concurrency":1}),
    );
    let runs = client.call_tool_ok(
        "orbit_run",
        json!({"action": "list", "workspace":selector,"view":"bounded"}),
    );
    assert_eq!(
        runs["total"], 0,
        "disabled and mixed-input refusals do not submit runs"
    );
    drop(client);
    let mut unprivileged =
        workspace.serve_with_args(&["--toolset", "routines,pipelines,dispatch,runs"]);
    for (tool, input) in [
        (
            "orbit_routine_control",
            json!({"workspace":selector,"action":"list"}),
        ),
        (
            "orbit_workflow",
            json!({"action": "auto", "workspace":selector,"mode":"status"}),
        ),
        (
            "orbit_pipeline_invoke",
            json!({"workspace":selector,"job_name":"stdio-maintenance","input":{}}),
        ),
        (
            "orbit_run",
            json!({"action": "resume", "workspace":selector,"id":"jrun-missing"}),
        ),
        (
            "orbit_workflow",
            json!({"action": "auto", "workspace":selector,"mode":"resize","id":"jrun-missing","concurrency":1}),
        ),
    ] {
        assert_eq!(
            unprivileged.call_tool_err(tool, input)["code"],
            "capability_denied",
            "{tool}"
        );
    }
    assert_eq!(std::fs::read(&routine_path).unwrap(), after_toggle);
}

/// [ORB-14173] A replica's routine projection matches what it can actually
/// change: an operator lists and toggles its worktree GC, while owner work —
/// CI-failure sweep, auto-task minting and toggles — is refused with the owner
/// named and leaves every definition byte-identical.
fn replica_routine_control_enables_only_worktree_gc_and_names_the_owner_for_the_rest() {
    let workspace = McpWorkspace::init_replica_of("hm_remote_owner");
    let selector = workspace.work.to_str().unwrap();
    let routines = workspace.work.join(".orbit/routines");
    let gc_path = routines.join("worktree_gc.yaml");
    let ci_sweep_path = routines.join("ci_failure_sweep.yaml");
    let auto_task_path = workspace.work.join(".orbit/auto_tasks/qa-sweep.yaml");
    let ci_sweep_before = std::fs::read(&ci_sweep_path).unwrap();
    let auto_task_before = std::fs::read(&auto_task_path).unwrap();
    let mut client = workspace.serve_with_args(&["--operator", "--toolset", "automation"]);

    let listed = client.call_tool_ok(
        "orbit_routine_control",
        json!({"workspace":selector,"action":"list","limit":50}),
    );
    let row = |name: &str| {
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == name)
            .unwrap_or_else(|| panic!("{name} not listed: {listed}"))
            .clone()
    };
    let gc = row("worktree-gc-mcp-roundtrip");
    assert_eq!(gc["toggle_available"], true, "{gc}");
    assert_eq!(gc["enabled"], true, "{gc}");
    let ci_sweep = row("ci-failure-sweep-mcp-roundtrip");
    assert_eq!(ci_sweep["toggle_available"], false, "{ci_sweep}");
    assert_eq!(ci_sweep["state"], "owner_only", "{ci_sweep}");
    assert!(
        ci_sweep["toggle_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("hm_remote_owner")),
        "an unavailable toggle explains owner authority: {ci_sweep}"
    );

    let disabled = client.call_tool_ok(
        "orbit_routine_control",
        json!({"workspace":selector,"action":"toggle","name":"worktree-gc-mcp-roundtrip",
            "target":"job:worktree_gc_pipeline","expected_enabled":true,"enabled":false}),
    );
    assert_eq!(disabled["enabled"], false, "{disabled}");
    assert!(
        std::fs::read_to_string(&gc_path)
            .unwrap()
            .contains("enabled: false"),
        "the replica GC definition was disabled"
    );
    let enabled = client.call_tool_ok(
        "orbit_routine_control",
        json!({"workspace":selector,"action":"toggle","name":"worktree-gc-mcp-roundtrip",
            "target":"job:worktree_gc_pipeline","expected_enabled":false,"enabled":true}),
    );
    assert_eq!(enabled["enabled"], true, "{enabled}");
    assert!(
        std::fs::read_to_string(&gc_path)
            .unwrap()
            .contains("enabled: true"),
        "the replica GC definition was enabled again"
    );

    let refused = client.call_tool_err(
        "orbit_routine_control",
        json!({"workspace":selector,"action":"toggle","name":"ci-failure-sweep-mcp-roundtrip",
            "target":"job:ci_failure_sweep_pipeline","expected_enabled":false,"enabled":true}),
    );
    assert_eq!(refused["code"], "capability_refused", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .is_some_and(|message| message.contains("hm_remote_owner")),
        "{refused}"
    );
    for (tool, input) in [
        (
            "orbit_auto_task",
            json!({"action": "mint", "workspace":selector,"name":"qa-sweep","acknowledge_unconditional":true}),
        ),
        (
            "orbit_auto_task",
            json!({"action": "update", "workspace":selector,"name":"qa-sweep","expected_enabled":false,"enabled":true}),
        ),
        (
            "orbit_task_add",
            json!({"workspace":selector,"title":"must not fork","description":"replica","complexity":"low","model":"codex"}),
        ),
        (
            "orbit_task_add",
            json!({
                "workspace": selector,
                "request_id": "replica-guarded-create",
                "title": "must not fork",
                "description": "replica",
                "acceptance_criteria": ["Refused on replica"],
                "model": "codex",
            }),
        ),
    ] {
        let refused = client.call_tool_err(tool, input);
        assert_eq!(refused["code"], "capability_refused", "{tool}: {refused}");
    }
    assert_eq!(std::fs::read(&ci_sweep_path).unwrap(), ci_sweep_before);
    assert_eq!(std::fs::read(&auto_task_path).unwrap(), auto_task_before);

    // The enabled replica GC is the host clock's to fire: the host listing
    // schedules it, and keeps the CI-failure sweep as the owner's.
    drop(client);
    let listed = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home)
            .args(["routine", "list", "--json"]),
    );
    let listed: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(
        listed["routines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "worktree-gc-mcp-roundtrip" && row["effective"] == true),
        "{listed}"
    );
    assert!(
        listed["owner_only"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "ci-failure-sweep-mcp-roundtrip"),
        "{listed}"
    );
}

fn auto_task_mint_parity_across_cli_plain_mcp_and_acknowledged_mcp() {
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let mut client = workspace.serve_with_args(&["--operator", "--toolset", "automation"]);
    client.call_tool_ok(
        "orbit_auto_task",
        json!({
            "action": "add",
            "workspace": selector,
            "name": "mint-parity",
            "description": "Shared manual mint parity fixture",
            "schedule": {"every_minutes": 60},
            "template": {
                "title": "Mint parity task",
                "description": "Manual mint test",
                "acceptance_criteria": ["Minted"],
                "complexity": "low",
                "status": "proposed",
            },
        }),
    );

    // Acknowledged MCP with false refuses via the shared check with the exact message.
    let refused = client.call_tool_err(
        "orbit_auto_task",
        json!({
            "action": "mint",
            "workspace": selector,
            "name": "mint-parity",
            "acknowledge_unconditional": false,
        }),
    );
    assert_eq!(refused["code"], "invalid_input", "{refused}");
    assert!(
        message_contains(
            &refused,
            "mint requires acknowledgement that schedule, enabled and dedupe are ignored"
        ),
        "{refused}"
    );

    // Acknowledged MCP keeps its unknown-field screen in orbit-tools.
    let unknown = client.call_tool_err(
        "orbit_auto_task",
        json!({
            "action": "mint",
            "workspace": selector,
            "name": "mint-parity",
            "acknowledge_unconditional": true,
            "bogus": true,
        }),
    );
    assert_eq!(unknown["code"], "invalid_input", "{unknown}");

    // Acknowledged MCP with true succeeds through auto_task::exec with its exact receipt shape.
    let acked = client.call_tool_ok(
        "orbit_auto_task",
        json!({
            "action": "mint",
            "workspace": selector,
            "name": "mint-parity",
            "acknowledge_unconditional": true,
        }),
    );
    let acked_id = acked["task_id"].as_str().expect("acked task_id").to_owned();
    assert_eq!(
        acked,
        json!({
            "task_id": acked_id,
            "schema_version": 1,
            "workspace": selector,
            "action": "mint",
            "kind": "auto_task",
            "name": "mint-parity",
        })
    );

    // Plain MCP mint (no acknowledge_unconditional) succeeds unconditionally with full task JSON.
    let plain = client.call_tool_ok(
        "orbit_auto_task",
        json!({
            "action": "mint",
            "workspace": selector,
            "name": "mint-parity",
        }),
    );
    let plain_id = plain["id"].as_str().expect("plain task id").to_owned();
    assert_ne!(plain_id, acked_id);
    assert_eq!(plain["title"], "[auto-task] Mint parity task");
    assert_eq!(plain["status"], "proposed");
    assert!(plain.get("schema_version").is_none(), "{plain}");
    drop(client);

    // Unprivileged MCP caller cannot invoke acknowledged mint.
    let mut unprivileged = workspace.serve_with_args(&["--toolset", "automation"]);
    let denied = unprivileged.call_tool_err(
        "orbit_auto_task",
        json!({
            "action": "mint",
            "workspace": selector,
            "name": "mint-parity",
            "acknowledge_unconditional": true,
        }),
    );
    assert_eq!(denied["code"], "capability_denied", "{denied}");
    drop(unprivileged);

    // CLI mint succeeds unconditionally with full task JSON.
    let cli = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "auto-task",
            "mint",
            "mint-parity",
            "--json",
        ]),
    );
    let cli_json: Value = serde_json::from_slice(&cli.stdout).expect("CLI mint JSON");
    let cli_id = cli_json["id"].as_str().expect("CLI task id").to_owned();
    assert_ne!(cli_id, acked_id);
    assert_ne!(cli_id, plain_id);
    assert_eq!(cli_json["title"], "[auto-task] Mint parity task");
    assert_eq!(cli_json["status"], "proposed");
    assert!(cli_json.get("schema_version").is_none(), "{cli_json}");
}

fn desktop_governed_status_approval_and_crew_preserve_receipts_and_review_gates() -> bool {
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let mut client = workspace.serve();
    let created = client.call_tool_ok(
        "orbit_task_add",
        json!({"workspace":selector,"model":"codex",
        "request_id":"status-create","title":"Row controls","description":"Governed writes",
        "acceptance_criteria":["No duplicate approval"]}),
    );
    let id = created["snapshot"]["task"]["id"].as_str().unwrap();
    let revision = &created["snapshot"]["revision"];
    let approval = json!({"workspace":selector,"model":"codex","id":id,
        "request_id":"approve","expected_revision":revision,"status":"backlog"});
    for patch in [
        json!({"status":"done"}),
        json!({"status":"review"}),
        json!({"title":"Combined approval"}),
        json!({"crew":""}),
    ] {
        let mut refused = approval.clone();
        refused
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let result = client.call_tool_ok("orbit_task_update", refused);
        assert_eq!(result["mutation_applied"], false, "{result}");
    }
    let mut implicit = approval.clone();
    implicit.as_object_mut().unwrap().remove("workspace");
    assert_eq!(
        client.call_tool_err("orbit_task_update", implicit)["code"],
        "invalid_input"
    );
    let mut wrong = approval.clone();
    wrong["workspace"] = json!("unknown-destination");
    client.call_tool_err("orbit_task_update", wrong);
    let first = client.call_tool_ok("orbit_task_update", approval.clone());
    assert_eq!(first["snapshot"]["task"]["status"], "backlog");
    assert_eq!(
        first["snapshot"]["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|h| h["event"] == "proposal_approved")
            .count(),
        1
    );
    // Throw away the receipt and restart the transport; resubmission still has
    // the old observed revision and must recover the durable accepted write.
    drop(client);
    let mut client = workspace.serve();
    let replay = client.call_tool_ok("orbit_task_update", approval.clone());
    assert_eq!(replay["replayed"], true);
    assert_eq!(
        replay["snapshot"]["revision"],
        first["snapshot"]["revision"]
    );
    let mut changed = approval.clone();
    changed["status"] = json!("blocked");
    assert_eq!(
        client.call_tool_ok("orbit_task_update", changed)["mutation_applied"],
        false
    );
    let mut stale = approval;
    stale["request_id"] = json!("stale");
    stale["status"] = json!("blocked");
    assert_eq!(
        client.call_tool_ok("orbit_task_update", stale)["conflict"]["code"],
        "revision_conflict"
    );
    // A long-lived client mixes ordinary and guarded calls on the same session.
    client.call_tool_ok(
        "orbit_task_update",
        json!({"workspace":selector,"id":id,"model":"codex","title":"Ordinary caller"}),
    );
    let snap = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true}),
    );
    let crew = snap["task"]["crew"].as_str().unwrap().to_string();
    let edited = client.call_tool_ok(
        "orbit_task_update",
        json!({"workspace":selector,"id":id,"model":"codex",
        "request_id":"crew","expected_revision":snap["revision"],"crew":crew,"status":"blocked"}),
    );
    assert_eq!(edited["snapshot"]["task"]["status"], "blocked");
    assert_eq!(edited["snapshot"]["task"]["title"], "Ordinary caller");
    // The crew the task was created with, without an explicit crew, is the default.
    let default_crew = created["snapshot"]["task"]["crew"]
        .as_str()
        .unwrap()
        .to_string();
    let other = if default_crew == "astra" {
        "luna"
    } else {
        "astra"
    };
    // Move off the default first, so a reset that leaves the crew in place cannot pass.
    let explicit = client.call_tool_ok(
        "orbit_task_update",
        json!({"workspace":selector,"id":id,"model":"codex",
        "request_id":"explicit-crew","expected_revision":edited["snapshot"]["revision"],"crew":other}),
    );
    assert_eq!(explicit["snapshot"]["task"]["crew"], other, "{explicit}");
    let defaulted = client.call_tool_ok(
        "orbit_task_update",
        json!({"workspace":selector,"id":id,"model":"codex",
        "request_id":"default-crew","expected_revision":explicit["snapshot"]["revision"],"crew":""}),
    );
    assert!(
        defaulted.get("conflict").is_none(),
        "clearing the crew must not conflict: {defaulted}"
    );
    assert_eq!(
        defaulted["snapshot"]["task"]["crew"], default_crew,
        "clearing the crew reverts the task to its default: {defaulted}"
    );
    if crate::confined_answer::defer_confined_answer(
        "mcp_roundtrip::desktop::desktop_governance_and_bounded_reads",
    ) {
        return false;
    }

    orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home)
            .env("ORBIT_OPERATOR", "1")
            .args(["task", "update", id, "--status", "review", "--force"]),
    );
    let snap = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true}),
    );
    assert!(
        snap["actions"]["status"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["status"] == "done" && a["enabled"] == false)
    );
    assert_eq!(
        snap["actions"]["complete"]["enabled"], false,
        "an ordinary client has no completion authority"
    );
    let done = json!({"workspace":selector,"id":id,"model":"codex","request_id":"bypass",
        "expected_revision":snap["revision"],"status":"done"});
    assert_eq!(
        client.call_tool_ok("orbit_task_update", done.clone())["mutation_applied"],
        false
    );
    let mut operator = workspace.serve_with_args(&["--operator"]);
    assert_eq!(
        operator.call_tool_ok("orbit_task_update", done)["mutation_applied"],
        false,
        "operator authority also cannot bypass the evidence-bound review operation"
    );
    let mut forced = json!({"workspace":selector,"id":id,"model":"codex","request_id":"force",
        "expected_revision":snap["revision"],"status":"proposed","force":true});
    client.call_tool_err("orbit_task_update", forced.clone());
    forced.as_object_mut().unwrap().remove("force");
    assert_eq!(
        client.call_tool_ok("orbit_task_update", forced)["mutation_applied"],
        false
    );
    assert_eq!(
        client.call_tool_ok(
            "orbit_task_show",
            json!({"workspace":selector,"id":id,"snapshot":true})
        )["revision"],
        snap["revision"]
    );
    client.call_tool_ok(
        "orbit_task_update",
        json!({"id":id,"execution_summary":"Review evidence"}),
    );
    let fresh = operator.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true}),
    );
    let mut review_input = json!({"workspace":selector,"id":id,"request_id":"project-review-success","expected_revision":fresh["revision"],"verdict":{"decision":"changes_requested","rationale":"Needs work","criteria":[{"criterion":"No duplicate approval","met":false,"evidence":["execution_summary"]}],"evidence":["execution_summary"]},"fields":["replayd"]});
    let refused_name = operator.call_tool_err("orbit_task_update", review_input.clone());
    assert!(
        refused_name["message"]
            .as_str()
            .unwrap_or_default()
            .contains("replayd"),
        "{refused_name}"
    );
    let after_refusal = operator.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true}),
    );
    assert_eq!(
        after_refusal["revision"], fresh["revision"],
        "a refused review must not mutate"
    );
    assert_eq!(after_refusal["history_total"], fresh["history_total"]);
    // A known selector absent from the applied outcome (`conflict`) stays valid.
    review_input["fields"] = json!(["snapshot", "replayed", "conflict"]);
    let reviewed = operator.call_tool_ok("orbit_task_update", review_input.clone());
    assert_eq!(reviewed["replayed"], false, "{reviewed}");
    assert_ne!(reviewed["snapshot"]["revision"], fresh["revision"]);
    let replayed = operator.call_tool_ok("orbit_task_update", review_input.clone());
    assert_eq!(replayed["replayed"], true);
    assert_eq!(
        replayed["snapshot"]["revision"],
        reviewed["snapshot"]["revision"]
    );
    let mut reused = review_input;
    reused["verdict"]["rationale"] = json!("Changed payload");
    reused["fields"] = json!(["replayed"]);
    let refused = operator.call_tool_ok("orbit_task_update", reused);
    assert_eq!(refused["mutation_applied"], false, "{refused}");
    assert_eq!(refused["refusal"]["code"], "desktop_validation_refused");
    true
}

/// [ORB-27767] A guarded task comment takes the same resident-record admission
/// as an ordinary comment: a structured resident record that the mandate rules
/// refuse leaves the task's comments and history unchanged, while a plain
/// guarded comment persists once and replays after a restart.
fn guarded_comments_apply_resident_admission_and_replay_plain_comments() {
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let mut client = workspace.serve_with_args(&["--toolset", "runs"]);
    let created = client.call_tool_ok(
        "orbit_task_add",
        json!({"workspace":selector,"model":"codex","request_id":"guarded-admission-create",
            "title":"Plain guarded target","description":"Not a resident mandate",
            "acceptance_criteria":["Refuses resident records"]}),
    );
    let id = created["snapshot"]["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let before = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true}),
    );
    assert!(before["comments_total"].is_u64(), "{before}");
    // A schema-valid resident request is admitted only on a resident mandate's
    // assignment task, so this plain task refuses it under the task lock.
    let record = json!({"kind":"resident.request","schema":1,"mandate":id,
        "cycle":"rcy-guarded-proof","id":"rq-guarded-proof",
        "decision_request":"DR-guarded-proof","task":id,"class":"product_scope",
        "question":"Proceed?","recommended":"yes","blocking":false,"blocks":[]})
    .to_string();
    let refused = client.call_tool_ok(
        "orbit_task_update",
        json!({"workspace":selector,"model":"codex","request_id":"guarded-resident-refused",
            "id":id,"expected_revision":before["revision"],"comment":record}),
    );
    assert_eq!(refused["mutation_applied"], false, "{refused}");
    assert_eq!(
        refused["refusal"]["code"], "desktop_validation_refused",
        "{refused}"
    );
    assert!(
        refused["refusal"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("assignment task")),
        "{refused}"
    );
    let after_refusal = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":id,"snapshot":true}),
    );
    assert_eq!(
        after_refusal["revision"], before["revision"],
        "{after_refusal}"
    );
    assert_eq!(
        after_refusal["history_total"], before["history_total"],
        "{after_refusal}"
    );
    assert_eq!(
        after_refusal["comments_total"], before["comments_total"],
        "{after_refusal}"
    );
    let plain = json!({"workspace":selector,"model":"codex","request_id":"guarded-plain-comment",
        "id":id,"expected_revision":after_refusal["revision"],"comment":"Plain guarded note"});
    let first = client.call_tool_ok("orbit_task_update", plain.clone());
    assert!(first.get("refusal").is_none(), "{first}");
    assert_eq!(first["replayed"], false, "{first}");
    assert_ne!(
        first["snapshot"]["comments_total"], after_refusal["comments_total"],
        "the plain guarded comment persisted: {first}"
    );
    drop(client);
    let mut client = workspace.serve_with_args(&["--toolset", "runs"]);
    let again = client.call_tool_ok("orbit_task_update", plain);
    assert_eq!(again["replayed"], true, "{again}");
    assert_eq!(
        again["snapshot"]["comments_total"], first["snapshot"]["comments_total"],
        "{again}"
    );
    assert_eq!(
        again["snapshot"]["revision"], first["snapshot"]["revision"],
        "{again}"
    );
}

/// The bounded run detail reads a fixed metadata budget however long the
/// run's audit trail is, yet still counts every log, places early logs in
/// their step, reports the newest provider child and redacts previews. Its
/// bounded-excerpt log records and `orbit run logs`' raw records of the same
/// run keep their own profiles of the shared projection.
fn bounded_run_detail_reads_a_fixed_audit_budget_beyond_a_long_history() {
    const RUN_ID: &str = "jrun-20261011-0000-bd";
    const INVOCATIONS: usize = 600;
    let secret = format!("ghp_{}", "E".repeat(36));
    let workspace = McpWorkspace::init();
    let runtime = orbit_core::composition::from_roots(
        &workspace.home.join(".orbit"),
        &workspace.work.join(".orbit"),
    )
    .expect("fixture runtime");
    let workspace_id = runtime.base().workspace_id().expect("workspace identity");
    let blobs = orbit_common::storage::blob_store::BlobStore::new(
        orbit_core::runtime::data_root(runtime.base()).join("state/audit/blobs"),
    );
    let long_stdout = blobs
        .write(format!("token {secret}\n{}\n", "x".repeat(8192)).as_bytes())
        .expect("long stdout blob");
    let short_stdout = blobs.write(b"done\n").expect("short stdout blob");

    // Each invocation is an activity under the `implement` step whose
    // provider child spawns, samples once and finishes; the newest child is
    // still open. Only the activity names the step, through its parent.
    let mut rows = vec![
        json!({"event_id":"start-prepare","body_kind":"step_started","step_id":"prepare"}),
        json!({"event_id":"finish-prepare","body_kind":"step_finished","step_id":"prepare","outcome":"success"}),
        json!({"event_id":"start-implement","body_kind":"step_started","step_id":"implement"}),
    ];
    for index in 0..INVOCATIONS {
        let activity = format!("act-{index}");
        rows.push(json!({"event_id":activity,"body_kind":"activity_started","parent_event_id":"start-implement"}));
        rows.push(json!({"event_id":format!("proc-{index}"),"body_kind":"cli_invocation_process","parent_event_id":activity,"provider":"codex","pid":4_000_000 + index}));
        rows.push(json!({"event_id":format!("sample-{index}"),"body_kind":"cli_invocation_activity","parent_event_id":activity,"provider":"codex","observed_bytes":5,"latest_message":format!("message {index}")}));
        if index + 1 < INVOCATIONS {
            let stdout = if index == 0 {
                &long_stdout
            } else {
                &short_stdout
            };
            rows.push(json!({"event_id":format!("fin-{index}"),"body_kind":"cli_invocation_finished","parent_event_id":activity,"provider":"codex","exit_code":0,"duration_ms":10,"timed_out":false,"stdout_blob_ref":stdout}));
        }
    }
    let mut connection =
        Connection::open(workspace.home.join(".orbit/orbit.db")).expect("open fixture store");
    let transaction = connection.transaction().expect("seed transaction");
    transaction
        .execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, input_json,
                 scheduled_at, started_at, finished_at, duration_ms, created_at)
             VALUES (?1, ?2, 'task_pr_pipeline', 1, 'failed', '{}',
                 '2026-10-11T00:00:00+00:00', '2026-10-11T00:00:00+00:00',
                 '2026-10-11T02:00:00+00:00', 7200000, '2026-10-11T00:00:00+00:00')",
            rusqlite::params![RUN_ID, workspace_id],
        )
        .expect("seed run");
    for (second, row) in rows.iter_mut().enumerate() {
        let ts = format!(
            "2026-10-11T{:02}:{:02}:{:02}+00:00",
            second / 3600,
            second / 60 % 60,
            second % 60
        );
        row["ts"] = json!(ts);
        row["run_id"] = json!(RUN_ID);
        transaction
            .execute(
                "INSERT INTO v2_audit_events (workspace_id, event_id, source, schema_version,
                     event_type, ts, run_id, agent_identity, parent_event_id, payload_json)
                 VALUES (?1, ?2, 'v2_envelope', 1, ?3, ?4, ?5, 'codex', ?6, ?7)",
                rusqlite::params![
                    workspace_id,
                    row["event_id"].as_str(),
                    row["body_kind"].as_str(),
                    ts,
                    RUN_ID,
                    row["parent_event_id"].as_str(),
                    row.to_string(),
                ],
            )
            .expect("seed audit row");
    }
    transaction.commit().expect("commit seed");

    let mut client = workspace.serve_with_args(&["--operator"]);
    let mut input = json!({"action": "show", "workspace":"ws_mcp-roundtrip","view":"bounded","id":RUN_ID,"limit":2});
    let first = client.call_tool_ok("orbit_run", input.clone());

    let metadata = &first["audit_metadata"];
    let rows_read = metadata["rows_read"].as_u64().expect("rows read");
    let row_budget = metadata["row_budget"].as_u64().expect("row budget");
    assert!(
        rows_read <= row_budget && (row_budget as usize) < rows.len(),
        "the read stays inside a budget smaller than the history: {metadata}"
    );
    assert_eq!(
        metadata["complete"], false,
        "a history past the budget is not presented as complete: {metadata}"
    );

    let logs = &first["logs"];
    assert_eq!(logs["state"], "observed");
    assert_eq!(
        logs["total"],
        INVOCATIONS - 1,
        "every finished invocation is counted"
    );
    assert_eq!(logs["pagination"]["next_offset"], 2);
    let items = logs["items"].as_array().expect("log items");
    assert_eq!(
        items
            .iter()
            .map(|item| (
                item["event_id"].as_str(),
                item["step_id"].as_str(),
                item["step_index"].as_u64()
            ))
            .collect::<Vec<_>>(),
        [
            (Some("fin-0"), Some("implement"), Some(1)),
            (Some("fin-1"), Some("implement"), Some(1)),
        ],
        "the oldest logs keep their step through ancestry outside the provider window"
    );
    let preview = items[0]["stdout"].as_str().expect("stdout preview");
    assert!(
        !preview.contains(&secret) && preview.len() <= 4096,
        "previews are redacted and bounded: {preview}"
    );
    assert_eq!(items[0]["stdout_truncated"], true);
    assert_eq!(logs["excerpt_max_bytes"], 4096);
    assert_eq!(
        items[1]
            .as_object()
            .expect("log item")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "event_id",
            "ts",
            "step_id",
            "step_index",
            "provider",
            "stdout",
            "stderr",
            "stdout_truncated",
            "stderr_truncated",
            "exit_code",
            "timed_out",
            "duration_ms",
        ],
        "the bounded excerpt carries no run id or blob refs"
    );
    assert_eq!(
        (&items[1]["stdout"], &items[1]["stdout_truncated"]),
        (&json!("done\n"), &json!(false)),
        "a short capture is complete in the excerpt"
    );

    // The same run through `orbit run logs` keeps its raw profile: the six
    // record fields and every captured byte, with no truncation flags.
    let cli = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "run",
            "logs",
            RUN_ID,
            "--step",
            "implement",
            "--no-reconcile",
            "--json",
        ]),
    );
    let cli: Value = serde_json::from_slice(&cli.stdout).expect("run logs JSON");
    assert_eq!(
        (&cli["run_id"], &cli["job_id"]),
        (&json!(RUN_ID), &json!("task_pr_pipeline"))
    );
    let records = cli["records"].as_array().expect("CLI records");
    assert_eq!(records.len(), INVOCATIONS - 1);
    assert_eq!(
        records[0],
        json!({
            "step_id": "implement",
            "provider": "codex",
            "stdout_blob_ref": long_stdout,
            "stderr_blob_ref": null,
            "stdout": String::from_utf8(blobs.read(&long_stdout).expect("stored capture")).unwrap(),
            "stderr": "",
        }),
        "the raw profile returns the stored capture whole"
    );

    input["log_offset"] = json!(150);
    input["limit"] = json!(1);
    let later = client.call_tool_ok("orbit_run", input);
    assert_eq!(later["logs"]["items"][0]["event_id"], "fin-150");
    assert_eq!(later["logs"]["total"], INVOCATIONS - 1);

    let progress = &first["execution_progress"];
    assert_eq!(progress["state"], "observed");
    assert_eq!(progress["active_step"]["step_id"], "implement");
    assert_eq!(progress["active_step"]["step_index"], 1);
    assert_eq!(
        progress["provider_processes"]["truncated"], true,
        "older children may exist outside the window: {progress}"
    );
    let children = progress["provider_processes"]["items"]
        .as_array()
        .expect("provider children");
    assert_eq!(children.len(), 8);
    let newest = children.last().expect("newest child");
    assert_eq!(newest["event_id"], format!("proc-{}", INVOCATIONS - 1));
    assert_eq!(newest["finished"], false);
    assert_eq!(newest["step_index"], 1);
    assert_eq!(
        newest["latest_message"],
        format!("message {}", INVOCATIONS - 1)
    );

    // The full-history view still answers from its own complete replay.
    let full = client.call_tool_ok("orbit_run", json!({"action": "show", "id":RUN_ID}));
    assert_eq!(
        full["execution_progress"]["provider_processes"]["items"],
        progress["provider_processes"]["items"],
        "both views report the same newest children: {full}"
    );
}

/// Past the 512-row lifecycle window the full `orbit_run` show must not
/// present a null `active_step` as "no open step", and a still-open child
/// spawned before the 256-row structural window must not vanish silently:
/// `execution_progress` carries `steps_complete`/`complete` instead.
fn full_run_show_signals_incomplete_progress_past_the_lifecycle_window() {
    const RUN_ID: &str = "jrun-20261011-0000-lc";
    let workspace = McpWorkspace::init();
    let runtime = orbit_core::composition::from_roots(
        &workspace.home.join(".orbit"),
        &workspace.work.join(".orbit"),
    )
    .expect("fixture runtime");
    let workspace_id = runtime.base().workspace_id().expect("workspace identity");

    let mut rows = vec![
        json!({"event_id":"start-prepare","body_kind":"step_started","step_id":"prepare"}),
        json!({"event_id":"finish-prepare","body_kind":"step_finished","step_id":"prepare","outcome":"success"}),
        json!({"event_id":"start-implement","body_kind":"step_started","step_id":"implement"}),
        json!({"event_id":"act-open","body_kind":"activity_started","parent_event_id":"start-implement"}),
        json!({"event_id":"proc-open","body_kind":"cli_invocation_process","parent_event_id":"act-open","provider":"codex","pid":4_100_000}),
    ];
    // 260 finished steps push the lifecycle history past the 512-row window.
    for index in 0..260 {
        rows.push(json!({"event_id":format!("start-s{index}"),"body_kind":"step_started","step_id":format!("s{index}")}));
        rows.push(json!({"event_id":format!("finish-s{index}"),"body_kind":"step_finished","step_id":format!("s{index}"),"outcome":"success"}));
    }
    // 150 finished invocations push `proc-open` out of the newest-256
    // structural window while it is still open.
    for index in 0..150 {
        let activity = format!("act-{index}");
        rows.push(json!({"event_id":activity,"body_kind":"activity_started","parent_event_id":"start-implement"}));
        rows.push(json!({"event_id":format!("proc-{index}"),"body_kind":"cli_invocation_process","parent_event_id":activity,"provider":"codex","pid":4_200_000 + index}));
        rows.push(json!({"event_id":format!("fin-{index}"),"body_kind":"cli_invocation_finished","parent_event_id":activity,"provider":"codex","exit_code":0,"duration_ms":10,"timed_out":false}));
    }
    rows.push(json!({"event_id":"start-final","body_kind":"step_started","step_id":"final-open"}));

    let mut connection =
        Connection::open(workspace.home.join(".orbit/orbit.db")).expect("open fixture store");
    let transaction = connection.transaction().expect("seed transaction");
    transaction
        .execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, input_json,
                 scheduled_at, started_at, finished_at, duration_ms, created_at)
             VALUES (?1, ?2, 'task_pr_pipeline', 1, 'running', '{}',
                 '2026-10-11T00:00:00+00:00', '2026-10-11T00:00:00+00:00',
                 NULL, NULL, '2026-10-11T00:00:00+00:00')",
            rusqlite::params![RUN_ID, workspace_id],
        )
        .expect("seed run");
    for (second, row) in rows.iter_mut().enumerate() {
        let ts = format!(
            "2026-10-11T{:02}:{:02}:{:02}+00:00",
            second / 3600,
            second / 60 % 60,
            second % 60
        );
        row["ts"] = json!(ts);
        row["run_id"] = json!(RUN_ID);
        transaction
            .execute(
                "INSERT INTO v2_audit_events (workspace_id, event_id, source, schema_version,
                     event_type, ts, run_id, agent_identity, parent_event_id, payload_json)
                 VALUES (?1, ?2, 'v2_envelope', 1, ?3, ?4, ?5, 'codex', ?6, ?7)",
                rusqlite::params![
                    workspace_id,
                    row["event_id"].as_str(),
                    row["body_kind"].as_str(),
                    ts,
                    RUN_ID,
                    row["parent_event_id"].as_str(),
                    row.to_string(),
                ],
            )
            .expect("seed audit row");
    }
    transaction.commit().expect("commit seed");

    let mut client = workspace.serve_with_args(&["--operator"]);
    let full = client.call_tool_ok("orbit_run", json!({"action": "show", "id":RUN_ID}));
    let progress = &full["execution_progress"];
    assert_eq!(progress["state"], "observed", "{full}");
    assert!(
        progress["active_step"].is_null(),
        "the open step past the lifecycle window is not named: {progress}"
    );
    assert_eq!(
        progress["steps_complete"], false,
        "a null active_step past the lifecycle window is signalled incomplete, not silent: {progress}"
    );
    assert_eq!(
        progress["complete"], false,
        "overflowed windows are signalled incomplete on the full show: {progress}"
    );
    assert_eq!(
        progress["provider_processes"]["truncated"], true,
        "the pre-window open child may be missing and says so: {progress}"
    );
    let items = progress["provider_processes"]["items"]
        .as_array()
        .expect("provider children");
    assert!(
        items.iter().all(|item| item["event_id"] != "proc-open"),
        "the pre-window open child is outside the structural window: {progress}"
    );
}

#[test]
fn desktop_destination_and_routine_contracts() {
    for (name, check) in [
        ("desktop_writes_reconcile_after_restart_and_reject_stale_or_implicit_destinations", desktop_writes_reconcile_after_restart_and_reject_stale_or_implicit_destinations as fn()),
        ("domain_automation_stdio_preserves_observed_routine_state_and_refuses_dispatch_without_authority", domain_automation_stdio_preserves_observed_routine_state_and_refuses_dispatch_without_authority as fn()),
        ("replica_routine_control_enables_only_worktree_gc_and_names_the_owner_for_the_rest", replica_routine_control_enables_only_worktree_gc_and_names_the_owner_for_the_rest as fn()),
        (
            "auto_task_mint_parity_across_cli_plain_mcp_and_acknowledged_mcp",
            auto_task_mint_parity_across_cli_plain_mcp_and_acknowledged_mcp as fn(),
        ),
    ] {
        tracing::info!(case = name, "MCP contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}

#[test]
fn desktop_governance_and_bounded_reads() {
    for (name, check) in [
        (
            "desktop_governed_status_approval_and_crew_preserve_receipts_and_review_gates",
            desktop_governed_status_approval_and_crew_preserve_receipts_and_review_gates
                as fn() -> bool,
        ),
        (
            "bounded_run_detail_reads_a_fixed_audit_budget_beyond_a_long_history",
            (|| {
                bounded_run_detail_reads_a_fixed_audit_budget_beyond_a_long_history();
                true
            }) as fn() -> bool,
        ),
        (
            "full_run_show_signals_incomplete_progress_past_the_lifecycle_window",
            (|| {
                full_run_show_signals_incomplete_progress_past_the_lifecycle_window();
                true
            }) as fn() -> bool,
        ),
        (
            "guarded_comments_apply_resident_admission_and_replay_plain_comments",
            (|| {
                guarded_comments_apply_resident_admission_and_replay_plain_comments();
                true
            }) as fn() -> bool,
        ),
    ] {
        tracing::info!(case = name, "MCP contract row");
        if check() {
            orbit_common::test_env::record_scenario_pass(name);
        }
    }
}

#[test]
fn drain_status_preserves_readiness_selection_and_shared_metadata() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::desktop::drain_status_preserves_readiness_selection_and_shared_metadata",
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let mut client = workspace.serve_with_args(&["--operator"]);
    let mut ids = Vec::new();
    for title in ["First readiness selection", "Second readiness selection"] {
        let task = client.call_tool_ok(
            "orbit_task_add",
            json!({"workspace":selector,"title":title,"description":"Observe only the named readiness selection","complexity":"low","model":"codex"}),
        );
        ids.push(task["id"].as_str().unwrap().to_string());
    }
    for (task, crews) in [
        (json!(ids[1]), json!("sol")),
        (json!([ids[1]]), json!(["sol"])),
    ] {
        let status = client.call_tool_ok("orbit_workflow", json!({"action": "auto", "workspace":selector,"mode":"status","task":task,"concurrency":7,"limit":500,"allow_crew":crews}));
        assert_eq!(status["tasks"].as_array().unwrap().len(), 1, "{status}");
        assert_eq!(status["tasks"][0]["task_id"], ids[1]);
        assert_eq!(status["capacity"]["max_active_leaf_runs"], 7);
        assert_eq!(status["capacity"]["allowed_crews"], json!(["sol"]));
        assert_eq!(status["replica"], false);
        assert!(
            status
                .get("validation_env_warning")
                .is_some_and(Value::is_null),
            "{status}"
        );
        assert_eq!(
            status["controls_authorized"], true,
            "task-panel drain controls remain available"
        );
    }
    assert_eq!(
        client.call_tool_err(
            "orbit_workflow",
            json!({"action": "auto", "workspace":selector,"mode":"status","task":ids,"limit":1})
        )["code"],
        "invalid_input",
        "explicit selections larger than the limit are refused"
    );
    for limit in [0, 501] {
        assert_eq!(
            client.call_tool_err(
                "orbit_workflow",
                json!({"action": "auto", "workspace":selector,"mode":"status","limit":limit})
            )["code"],
            "invalid_input"
        );
    }
    for (field, value) in [
        ("task", json!(ids[0])),
        ("limit", json!(50)),
        ("allow_crew", json!(["sol"])),
    ] {
        let mut input =
            json!({"action": "auto", "workspace":selector,"mode":"start","for_seconds":60});
        input[field] = value;
        assert_eq!(
            client.call_tool_err("orbit_workflow", input)["code"],
            "invalid_input",
            "readiness selectors must not enable control settings"
        );
    }
    let runs = client.call_tool_ok(
        "orbit_run",
        json!({"action": "list", "workspace":selector,"view":"bounded"}),
    );
    assert_eq!(
        runs["total"], 0,
        "readiness and refused controls submit no runs"
    );
    let replica = McpWorkspace::init_replica_of("hm_remote_owner");
    let mut replica_client = replica.serve_with_args(&["--operator"]);
    let status = replica_client.call_tool_ok(
        "orbit_workflow",
        json!({"action": "auto", "workspace":replica.work.to_str().unwrap(),"mode":"status"}),
    );
    assert_eq!(status["replica"], true);
    let cli = orbit_ok(
        McpWorkspace::orbit_command(&replica.work, &replica.home).args([
            "run",
            "readiness",
            "--json",
        ]),
    );
    let cli: Value = serde_json::from_slice(&cli.stdout).unwrap();
    assert_eq!(cli["replica"], true);
    assert!(
        cli.get("validation_env_warning")
            .is_some_and(Value::is_null)
    );
}
