//! [ORB-21263] `orbit mcp serve --role`: a role serves exactly its toolsets
//! in bound, federated and remote sessions, `--toolset` adds to it, a call
//! outside it is refused naming the role and the toolset, and a role never
//! grants operator authority.

use serde_json::json;

use super::{McpWorkspace, SpawnPiped, tool_names};

/// The reader role's advertised surface: core discovery plus attention,
/// task, run, codebase and search reads.
const READER_TOOLS: [&str; 9] = [
    "orbit_attention",
    "orbit_codebase",
    "orbit_run",
    "orbit_search",
    "orbit_task_artifact",
    "orbit_task_eligible",
    "orbit_task_list",
    "orbit_task_show",
    "orbit_workspace_list",
];

/// The operator role's default advertised surface (20 tools; the opt-in tools
/// in `OPERATOR_OPT_IN_TOOLS` and the other opt-in toolsets are enabled via
/// `--toolset` / `machine.mcp.toolsets`). The notice list, show and close tools
/// are the role's per-tool grants, not the notice toolset, so post stays opt-in.
const OPERATOR_DEFAULT_TOOLS: [&str; 20] = [
    "orbit_attention",
    "orbit_command_exec",
    "orbit_decision",
    "orbit_friction",
    "orbit_notice_close",
    "orbit_notice_list",
    "orbit_notice_show",
    "orbit_resident_control",
    "orbit_routine_control",
    "orbit_run",
    "orbit_search",
    "orbit_task_add",
    "orbit_task_artifact",
    "orbit_task_eligible",
    "orbit_task_list",
    "orbit_task_recover",
    "orbit_task_show",
    "orbit_task_update",
    "orbit_workflow",
    "orbit_workspace_list",
];

/// Tools that require an explicit toolset for the operator role.
const OPERATOR_OPT_IN_TOOLS: [(&str, &str); 8] = [
    ("orbit_auto_task", "automation"),
    ("orbit_automation_explain", "automation"),
    ("orbit_codebase", "codebase"),
    ("orbit_config_set", "pipelines"),
    ("orbit_pipeline_cancel", "pipelines"),
    ("orbit_pipeline_invoke", "pipelines"),
    ("orbit_task_block_triage", "task-triage"),
    ("orbit_ui", "ui"),
];

const AGENT_TOOLS: [&str; 17] = [
    "orbit_attention",
    "orbit_codebase",
    "orbit_decision",
    "orbit_friction",
    "orbit_notice_close",
    "orbit_notice_list",
    "orbit_notice_post",
    "orbit_notice_show",
    "orbit_search",
    "orbit_task_add",
    "orbit_task_artifact",
    "orbit_task_eligible",
    "orbit_task_list",
    "orbit_task_show",
    "orbit_task_update",
    "orbit_ui",
    "orbit_workspace_list",
];

const MANAGER_TOOLS: [&str; 21] = [
    "orbit_attention",
    "orbit_decision",
    "orbit_notice_close",
    "orbit_notice_list",
    "orbit_notice_post",
    "orbit_notice_show",
    "orbit_resident_checkpoint",
    "orbit_resident_control",
    "orbit_resident_digest",
    "orbit_resident_grant",
    "orbit_resident_list",
    "orbit_resident_metrics",
    "orbit_resident_relay",
    "orbit_resident_show",
    "orbit_run",
    "orbit_search",
    "orbit_task_artifact",
    "orbit_task_eligible",
    "orbit_task_list",
    "orbit_task_show",
    "orbit_workspace_list",
];

const RESIDENT_TOOLS: [&str; 28] = [
    "orbit_attention",
    "orbit_config_set",
    "orbit_decision",
    "orbit_friction",
    "orbit_notice_close",
    "orbit_notice_list",
    "orbit_notice_post",
    "orbit_notice_show",
    "orbit_pipeline_cancel",
    "orbit_pipeline_invoke",
    "orbit_resident_checkpoint",
    "orbit_resident_control",
    "orbit_resident_digest",
    "orbit_resident_grant",
    "orbit_resident_list",
    "orbit_resident_metrics",
    "orbit_resident_relay",
    "orbit_resident_show",
    "orbit_run",
    "orbit_search",
    "orbit_task_add",
    "orbit_task_artifact",
    "orbit_task_eligible",
    "orbit_task_list",
    "orbit_task_show",
    "orbit_task_update",
    "orbit_workflow",
    "orbit_workspace_list",
];

fn sorted(mut names: Vec<&str>) -> Vec<&str> {
    names.retain(|name| *name != "orbit_ui");
    names.sort_unstable();
    names
}

/// Write the host's `machine.mcp.role`.
fn set_host_role(workspace: &McpWorkspace, role: &str) {
    let config_path = workspace.home.join(".orbit/config.toml");
    let mut config: toml_edit::DocumentMut = std::fs::read_to_string(&config_path)
        .unwrap_or_default()
        .parse()
        .expect("fixture config TOML");
    config["machine"]["mcp"]["role"] = toml_edit::value(role);
    std::fs::write(&config_path, config.to_string()).expect("write host role");
}

/// An `ssh` on the fixture PATH that records the remote command and runs it
/// locally, with `orbit` resolving to the built binary, so `--mode remote`
/// reaches a real destination server over stdio.
#[cfg(unix)]
fn plant_loopback_ssh(workspace: &McpWorkspace, destination: &McpWorkspace) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = McpWorkspace::stub_bin_dir(&workspace.home);
    std::fs::create_dir_all(&bin).expect("create stub directory");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_orbit"), bin.join("orbit"))
        .expect("link orbit into the stub directory");
    let log = workspace.home.join("ssh-remote-commands.log");
    let ssh = bin.join("ssh");
    std::fs::write(
        &ssh,
        format!(
            "#!/bin/sh\nfor last; do :; done\nprintf '%s\\n' \"$last\" >> '{}'\nHOME='{}'; export HOME\nexec sh -c \"$last\"\n",
            log.display(), destination.home.display()
        ),
    )
    .expect("write loopback ssh");
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755))
        .expect("mark loopback ssh executable");
    log
}

#[test]
fn a_role_serves_only_its_toolsets_in_every_mode() {
    let workspace = McpWorkspace::init();
    for (case, args) in [
        ("bound", &["--operator", "--role", "reader"][..]),
        (
            "federated",
            &["--operator", "--mode", "federated", "--role", "reader"][..],
        ),
    ] {
        let mut client = workspace.serve_with_args(args);
        let listed = client.tools_list();
        assert_eq!(
            sorted(tool_names(&listed)),
            READER_TOOLS.to_vec(),
            "{case}: the reader role must advertise exactly its toolsets"
        );

        // A tool outside the role is refused, naming the role, its toolset
        // and the roles that include it.
        let refused =
            client.assert_tool_error("orbit_task_update", json!({}), "toolset_not_enabled");
        assert_eq!(refused["toolset"], "tasks-write", "{case}: {refused}");
        assert_eq!(refused["role"], "reader", "{case}: {refused}");
        assert_eq!(
            refused["enable"]["roles"],
            json!(["operator", "resident", "agent"]),
            "{case}: {refused}"
        );
        assert!(
            refused["message"]
                .as_str()
                .is_some_and(|message| message.contains("'reader' MCP role")),
            "{case}: {refused}"
        );
        // An advertised family is scoped per action: the reader reads
        // artifacts but cannot put one.
        let refused = client.assert_tool_error(
            "orbit_task_artifact",
            json!({"action": "put"}),
            "toolset_not_enabled",
        );
        assert_eq!(refused["action"], "put", "{case}: {refused}");
        assert_eq!(refused["toolset"], "tasks-write", "{case}: {refused}");
        let message = refused["message"].as_str().unwrap_or_default();
        assert!(
            message.starts_with("action 'put' of tool 'orbit_task_artifact' is in"),
            "{case}: the subject must use the advertised name: {refused}"
        );
        assert!(
            message.contains("`orbit tool run orbit.task.artifact`"),
            "{case}: the CLI example keeps the canonical name: {refused}"
        );
    }

    // `--toolset` adds to the role rather than replacing it.
    let mut widened =
        workspace.serve_with_args(&["--operator", "--role", "reader", "--toolset", "experiments"]);
    let listed = widened.tools_list();
    let names = tool_names(&listed);
    assert!(names.contains(&"orbit_experiment_list"), "{names:?}");
    assert!(names.contains(&"orbit_task_show"), "{names:?}");
    assert!(!names.contains(&"orbit_task_update"), "{names:?}");

    // `machine.mcp.role` is the host default; `--role` replaces it.
    set_host_role(&workspace, "manager");
    let mut configured = workspace.serve_with_args(&["--operator", "--role", "manager"]);
    let listed = configured.tools_list();
    let names = tool_names(&listed);
    assert!(names.contains(&"orbit_notice_list"), "{names:?}");
    assert!(names.contains(&"orbit_decision"), "{names:?}");
    assert!(!names.contains(&"orbit_task_update"), "{names:?}");
    let mut flagged = workspace.serve_with_args(&["--operator", "--role", "reader"]);
    let listed = flagged.tools_list();
    assert_eq!(sorted(tool_names(&listed)), READER_TOOLS.to_vec());
}

/// Family dispatch trims `action` before resolving it, so the toolset
/// filter must trim too: a reader may not be bypassed into `put`/`resume`
/// with a padded action, and an enabled padded action is not refused.
#[test]
fn padded_family_actions_match_the_trimmed_toolset_filter() {
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap().to_string();
    let source = workspace.work.join(".orbit/tmp/padded-action-source.txt");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "padded action evidence\n").unwrap();
    let source_path = source.display().to_string();
    // Seed a task and artifact through a default (unrestricted) server.
    let id = {
        let mut client = workspace.serve();
        let task = client.call_tool_ok(
            "orbit_task_add",
            json!({
                "title": "Padded action proof",
                "description": "Disposable evidence",
                "complexity": "low",
                "model": "codex"
            }),
        );
        let id = task["id"].as_str().unwrap().to_string();
        client.call_tool_ok(
            "orbit_task_artifact",
            json!({
                "action": "put",
                "workspace": selector,
                "id": id,
                "source_path": source_path,
                "path": "evidence/padded.txt",
                "model": "codex"
            }),
        );
        id
    };

    let mut reader = workspace.serve_with_args(&["--operator", "--role", "reader"]);
    // An enabled padded action reaches dispatch and reads the artifact.
    let read = reader.call_tool_ok(
        "orbit_task_artifact",
        json!({"action": " get ", "workspace": selector, "id": id, "path": "evidence/padded.txt"}),
    );
    assert_eq!(read["content"], "padded action evidence\n");
    // Disabled padded actions are refused naming their own toolset.
    let refused = reader.assert_tool_error(
        "orbit_task_artifact",
        json!({
            "action": " put ",
            "workspace": selector,
            "id": id,
            "source_path": source_path,
            "path": "evidence/padded.txt",
            "model": "codex"
        }),
        "toolset_not_enabled",
    );
    assert_eq!(refused["action"], "put", "{refused}");
    assert_eq!(refused["toolset"], "tasks-write", "{refused}");
    let refused = reader.assert_tool_error(
        "orbit_run",
        json!({"action": " resume "}),
        "toolset_not_enabled",
    );
    assert_eq!(refused["action"], "resume", "{refused}");
    assert_eq!(refused["toolset"], "dispatch", "{refused}");
    drop(reader);

    // An explicit `family:action` grant admits the padded action.
    let mut granted =
        workspace.serve_with_args(&["--operator", "--toolset", "tool:orbit.task.artifact:put"]);
    granted.call_tool_ok(
        "orbit_task_artifact",
        json!({
            "action": " put ",
            "workspace": selector,
            "id": id,
            "source_path": source_path,
            "path": "evidence/padded-granted.txt",
            "model": "codex"
        }),
    );
    drop(granted);

    // A toolset enabling only the action's own toolset admits the padded
    // action (it then fails downstream for want of a run, never at the
    // toolset filter).
    let mut dispatch = workspace.serve_with_args(&["--operator", "--toolset", "dispatch"]);
    let err = dispatch.call_tool_err("orbit_run", json!({"action": " resume "}));
    assert_ne!(err["code"], "toolset_not_enabled", "{err}");
    assert_ne!(err["code"], "tool_not_found", "{err}");
}

/// `--mode remote` asks the destination for the same role and extra
/// toolsets, and the destination applies them.
#[cfg(unix)]
#[test]
fn remote_mode_forwards_the_role_to_the_destination() {
    let workspace = McpWorkspace::init();
    let log = plant_loopback_ssh(&workspace, &workspace);
    let mut client = workspace.serve_with_args(&[
        "--operator",
        "--mode",
        "remote",
        "loopback-host",
        "--role",
        "reader",
        "--toolset",
        "notice",
    ]);
    let listed = client.tools_list();
    let names = tool_names(&listed);
    for tool in READER_TOOLS {
        assert!(
            names.contains(&tool),
            "remote reader lost {tool}: {names:?}"
        );
    }
    assert!(names.contains(&"orbit_notice_list"), "{names:?}");
    assert!(!names.contains(&"orbit_task_update"), "{names:?}");
    let refused = client.assert_tool_error("orbit_task_add", json!({}), "toolset_not_enabled");
    assert_eq!(refused["role"], "reader", "{refused}");
    drop(client);

    let commands = std::fs::read_to_string(&log).expect("read the remote command log");
    assert!(
        commands.contains("--operator") && commands.contains("--role reader --toolset 'notice'"),
        "the destination must be asked for the role and the extra toolset: {commands}"
    );
}

/// The destination must not fill either omitted component from its own defaults.
#[cfg(unix)]
#[test]
fn remote_mode_preserves_selection_across_different_host_defaults() {
    let caller = McpWorkspace::init();
    let destination = McpWorkspace::init();
    plant_loopback_ssh(&caller, &destination);
    set_host_role(&destination, "manager");
    super::set_host_toolsets(&destination, &["notice"]);

    for args in [&["--role", "reader"][..], &["--toolset", "experiments"][..]] {
        let mut local = caller.serve_with_args(args);
        let expected = local.tools_list();
        let mut remote_args = vec!["--mode", "remote", "loopback-host"];
        remote_args.extend_from_slice(args);
        let mut remote = caller.serve_with_args(&remote_args);
        let actual = remote.tools_list();
        let mut actual = tool_names(&actual);
        let mut expected = tool_names(&expected);
        actual.sort_unstable();
        expected.sort_unstable();
        assert_eq!(actual, expected, "{args:?}");
    }
}

/// A role limits the surface; it never grants authority. The operator role
/// still hides and refuses operator-only tools for an agent session.
#[test]
fn a_role_never_grants_operator_capability() {
    let workspace = McpWorkspace::init();
    for role in ["operator", "reader"] {
        let mut agent = workspace.serve_with_args(&["--role", role]);
        let listed = agent.tools_list();
        assert!(
            !tool_names(&listed).contains(&"orbit_run"),
            "{role}: an agent session must not be shown an operator-only tool"
        );
        agent.assert_tool_error("orbit_run", json!({"action": "list"}), "capability_denied");

        let mut operator = workspace.serve_with_args(&["--operator", "--role", role]);
        operator.call_tool_ok("orbit_run", json!({"action": "list"}));
    }

    // Attention belongs to tasks-read, shared by every role, and accepts
    // both capabilities. Its scope guard must still apply to each session.
    for role in ["operator", "manager", "resident", "agent", "reader"] {
        for operator in [false, true] {
            let mut args = vec!["--role", role];
            if operator {
                args.push("--operator");
            }
            let mut client = workspace.serve_with_args(&args);
            let definition = client.listed_tool("orbit_attention");
            assert_eq!(definition["annotations"]["readOnlyHint"], true);
            let attention =
                client.call_tool_ok("orbit_attention", json!({"kind": "pilot_warning"}));
            assert_eq!(attention["items"], json!([]), "{role}: {attention}");
            assert_eq!(attention["degraded"], json!([]), "{role}: {attention}");
            for widening in [
                json!({"all": true}),
                json!({"workspace": "another-workspace"}),
                json!({"host": "another-host"}),
            ] {
                client.assert_tool_error("orbit_attention", widening, "scope_not_permitted");
            }
        }
    }
}

#[test]
fn an_unknown_role_is_refused_before_serving() {
    let workspace = McpWorkspace::init();
    let output = workspace.run(&["mcp", "serve", "--role", "admin"]);
    assert!(!output.status.success(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("unknown MCP role 'admin'"), "{error}");
}

#[test]
fn unbound_attention_notice_actions_target_each_home_workspace() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::roles::unbound_attention_notice_actions_target_each_home_workspace",
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    let second = workspace.home.join("second-checkout");
    super::init_checkout(&workspace.home, &second, "second-checkout");
    let scratch = workspace.scratch("unbound-notice-session");
    let child = McpWorkspace::orbit_command(&scratch, &workspace.home)
        .args(["mcp", "serve", "--operator", "--toolset", "notice"])
        .spawn_piped();
    let (mut client, _) = super::McpClient::initialized(
        child,
        super::McpClient::initialize_params("unbound-notices", None),
    );
    let listing = client.call_tool_ok("orbit_workspace_list", json!({}));
    let workspaces = listing["workspaces"].as_array().unwrap();
    assert_eq!(workspaces.len(), 2, "{listing}");
    let mut expected = std::collections::BTreeMap::new();
    for workspace in workspaces {
        let id = workspace["id"].as_str().unwrap();
        let posted = client.call_tool_ok(
            "orbit_notice_post",
            json!({"workspace": id, "kind": "info", "title": format!("Notice for {id}")}),
        );
        expected.insert(id.to_string(), posted["notice"]["id"].clone());
    }
    let attention = client.call_tool_ok(
        "orbit_attention",
        json!({"all": true, "kind": "notice_open"}),
    );
    assert_eq!(attention["degraded"], json!([]), "{attention}");
    let items = attention["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{attention}");
    for item in items {
        let home = item["workspace"]["id"].as_str().unwrap();
        let id = &expected[home];
        let show = &item["next"];
        assert_eq!(show["tool"], "orbit.notice.show");
        assert_eq!(show["input"], json!({"id": id, "workspace": home}));
        let shown = client.call_tool_ok("orbit_notice_show", show["input"].clone());
        assert_eq!(shown["notice"]["id"], *id);
        assert_eq!(shown["notice"]["workspace"]["id"], home);
        let close = &show["also"][0];
        assert_eq!(close["tool"], "orbit.notice.close");
        assert_eq!(close["input"], json!({"id": id, "workspace": home}));
        let mut input = close["input"].clone();
        input["reason"] = json!("Resolved in fixture");
        let closed = client.call_tool_ok("orbit_notice_close", input);
        assert_eq!(closed["notice"]["id"], *id);
        assert_eq!(closed["notice"]["workspace"]["id"], home);
        assert_eq!(closed["notice"]["status"], "closed");
    }
}

#[test]
fn all_workspace_attention_lists_a_global_notice_once() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::roles::all_workspace_attention_lists_a_global_notice_once",
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    let second = workspace.home.join("second-checkout");
    super::init_checkout(&workspace.home, &second, "second-checkout");
    let scratch = workspace.scratch("global-notice-session");
    let child = McpWorkspace::orbit_command(&scratch, &workspace.home)
        .args(["mcp", "serve", "--operator", "--toolset", "notice"])
        .spawn_piped();
    let (mut client, _) = super::McpClient::initialized(
        child,
        super::McpClient::initialize_params("global-notices", None),
    );
    let listing = client.call_tool_ok("orbit_workspace_list", json!({}));
    let workspaces = listing["workspaces"].as_array().unwrap();
    assert_eq!(workspaces.len(), 2, "{listing}");
    let home = workspaces[0]["id"].as_str().unwrap();
    let global = client.call_tool_ok(
        "orbit_notice_post",
        json!({"workspace": home, "kind": "maintenance", "scope": "global",
               "title": "Binary update on all hosts"}),
    );
    let global_id = global["notice"]["id"].clone();
    for workspace in workspaces {
        let id = workspace["id"].as_str().unwrap();
        client.call_tool_ok(
            "orbit_notice_post",
            json!({"workspace": id, "kind": "info", "title": format!("Notice for {id}")}),
        );
    }
    let attention = client.call_tool_ok(
        "orbit_attention",
        json!({"all": true, "kind": "notice_open", "severity": "low"}),
    );
    assert_eq!(attention["degraded"], json!([]), "{attention}");
    let items = attention["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{attention}");
    let global_items = items
        .iter()
        .filter(|item| item["refs"]["notice_id"] == global_id)
        .collect::<Vec<_>>();
    assert_eq!(global_items.len(), 1, "{attention}");
    assert_eq!(global_items[0]["severity"], "medium", "{attention}");
}

/// An operator-served session clears an outdated notice from its default
/// surface with a reason, and the notice records the operator as its closer.
#[test]
fn an_operator_session_closes_a_notice_and_the_notice_records_the_closer() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::roles::an_operator_session_closes_a_notice_and_the_notice_records_the_closer",
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    let mut poster = workspace.serve_with_args(&["--operator", "--toolset", "notice"]);
    let posted = poster.call_tool_ok(
        "orbit_notice_post",
        json!({"kind": "info", "title": "Outdated fixture notice"}),
    );
    let id = posted["notice"]["id"].clone();
    drop(poster);

    let mut operator = workspace.serve_with_args(&["--operator"]);
    let listed = operator.tools_list();
    let names = tool_names(&listed);
    for tool in [
        "orbit_notice_close",
        "orbit_notice_list",
        "orbit_notice_show",
    ] {
        assert!(names.contains(&tool), "{tool} missing from {names:?}");
    }
    assert!(!names.contains(&"orbit_notice_post"), "{names:?}");

    let listed = operator.call_tool_ok("orbit_notice_list", json!({}));
    assert!(
        listed["notices"]
            .as_array()
            .expect("notices")
            .iter()
            .any(|notice| notice["id"] == id),
        "{listed}"
    );

    let reason = "Outdated fixture notice; the work it named is done";
    let closed = operator.call_tool_ok("orbit_notice_close", json!({"id": id, "reason": reason}));
    assert_eq!(closed["notice"]["status"], "closed", "{closed}");
    assert_eq!(
        closed["notice"]["closed"]["by"]["class"], "operator",
        "{closed}"
    );
    assert_eq!(closed["notice"]["closed"]["reason"], reason, "{closed}");

    let shown = operator.call_tool_ok("orbit_notice_show", json!({"id": id}));
    let history = shown["history"].as_array().expect("operator history");
    assert!(
        history.iter().any(|entry| {
            entry["action"] == "closed"
                && entry["poster_class"] == "operator"
                && entry["detail"]["reason"] == reason
        }),
        "{shown}"
    );
}

/// A role grants the tool, never the authority: a session without operator
/// capability is refused as an unidentified poster, and the notice stays open.
#[test]
fn a_session_without_operator_authority_cannot_close_an_operator_notice() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::roles::a_session_without_operator_authority_cannot_close_an_operator_notice",
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    let mut poster = workspace.serve_with_args(&["--operator", "--toolset", "notice"]);
    let posted = poster.call_tool_ok(
        "orbit_notice_post",
        json!({"kind": "info", "title": "Operator-only fixture notice"}),
    );
    let id = posted["notice"]["id"].clone();
    drop(poster);

    let mut agent = workspace.serve_with_args(&["--role", "operator"]);
    agent.assert_tool_error(
        "orbit_notice_close",
        json!({"id": id, "reason": "No operator authority"}),
        "notice_poster_unidentified",
    );

    let mut operator = workspace.serve_with_args(&["--operator"]);
    let shown = operator.call_tool_ok("orbit_notice_show", json!({"id": id}));
    assert_eq!(shown["notice"]["status"], "open", "{shown}");
}

#[test]
fn default_and_operator_profiles_advertise_their_expected_surfaces() {
    let workspace = McpWorkspace::init();
    let mut core = workspace.serve();
    let listed = core.tools_list();
    assert_eq!(
        tool_names(&listed),
        vec![
            "orbit_attention",
            "orbit_friction",
            "orbit_search",
            "orbit_task_add",
            "orbit_task_artifact",
            "orbit_task_eligible",
            "orbit_task_list",
            "orbit_task_show",
            "orbit_task_update",
            "orbit_workspace_list",
        ]
    );
    for (case, args) in [
        ("bound", &["--operator"][..]),
        ("federated", &["--mode", "federated", "--operator"][..]),
    ] {
        let mut operator = workspace.serve_with_args(args);
        let listed = operator.tools_list();
        let names = tool_names(&listed);
        assert_eq!(
            names,
            OPERATOR_DEFAULT_TOOLS.to_vec(),
            "{case}: operator default surface must keep orbit_workflow and drop the opt-in tools"
        );
        assert!(
            !names.contains(&"orbit_experiment_list"),
            "{case}: {names:?}"
        );

        // Every one of the six opted-out tools is refused with
        // `toolset_not_enabled` naming its toolset, flag and config key.
        for (tool, toolset) in OPERATOR_OPT_IN_TOOLS {
            assert!(!names.contains(&tool), "{case}: {tool} should be opt-in");
            let refused = operator.assert_tool_error(tool, json!({}), "toolset_not_enabled");
            assert_eq!(refused["toolset"], toolset, "{case} {tool}: {refused}");
            assert_eq!(refused["role"], "operator", "{case} {tool}: {refused}");
            assert_eq!(
                refused["enable"]["flag"],
                format!("--toolset {toolset}"),
                "{case} {tool}: {refused}"
            );
            assert_eq!(
                refused["enable"]["config_key"], "machine.mcp.toolsets",
                "{case} {tool}: {refused}"
            );
        }

        // `orbit_workflow` stays in operator default and its auto, ship and
        // land actions accept calls (reaching domain handling, never toolset refusal).
        let selector = if case == "federated" {
            let discovered = operator.call_tool_ok("orbit_workspace_list", json!({}));
            discovered["workspaces"][0]["selector"]
                .as_str()
                .expect("federated selector")
                .to_string()
        } else {
            workspace.work.to_str().expect("workspace path").to_string()
        };
        let status = operator.call_tool_ok(
            "orbit_workflow",
            json!({"action": "auto", "mode": "status", "workspace": selector}),
        );
        assert!(status.is_object(), "{case} auto status: {status}");
        for (action, input) in [
            (
                "ship",
                json!({"action": "ship", "workspace": selector, "task_ids": ["TST-999999"]}),
            ),
            (
                "land",
                json!({"action": "land", "workspace": selector, "task_id": "TST-999999"}),
            ),
        ] {
            let err = operator.call_tool_err("orbit_workflow", input);
            assert_ne!(
                err["code"], "toolset_not_enabled",
                "{case} orbit_workflow:{action} must remain enabled in operator default: {err}"
            );
            assert_ne!(
                err["code"], "tool_not_found",
                "{case} orbit_workflow:{action} must remain advertised: {err}"
            );
        }
    }

    // Opting in via `--toolset` restores all eight opt-in tools and each accepts calls.
    let mut opted_in = workspace.serve_with_args(&[
        "--mode",
        "federated",
        "--operator",
        "--toolset",
        "automation,codebase,pipelines,task-triage,ui",
    ]);
    let listed = opted_in.tools_list();
    let names = tool_names(&listed);
    for (tool, _) in OPERATOR_OPT_IN_TOOLS {
        assert!(
            names.contains(&tool),
            "--toolset opt-in did not restore {tool}: {names:?}"
        );
    }
    let discovered = opted_in.call_tool_ok("orbit_workspace_list", json!({}));
    let selector = discovered["workspaces"][0]["selector"]
        .as_str()
        .expect("federated selector")
        .to_string();
    opted_in.call_tool_ok(
        "orbit_auto_task",
        json!({"action": "list", "workspace": selector}),
    );
    opted_in.call_tool_ok(
        "orbit_codebase",
        json!({"action": "analytics", "workspace": selector}),
    );
    opted_in.call_tool_ok(
        "orbit_task_block_triage",
        json!({"action": "candidates", "workspace": selector}),
    );
    opted_in.call_tool_ok("orbit_ui", json!({"action": "open"}));
    for (tool, input) in [
        (
            "orbit_pipeline_invoke",
            json!({"job_name": "nonexistent_job", "input": {}, "workspace": selector}),
        ),
        (
            "orbit_automation_explain",
            json!({"definition": "nonexistent", "workspace": selector}),
        ),
    ] {
        let err = opted_in.call_tool_err(tool, input);
        assert_ne!(
            err["code"], "toolset_not_enabled",
            "{tool} must be callable when opted in: {err}"
        );
        assert_ne!(
            err["code"], "tool_not_found",
            "{tool} must be callable when opted in: {err}"
        );
    }
    drop(opted_in);

    // Opting in via `machine.mcp.toolsets` host config restores all eight too.
    super::set_host_toolsets(
        &workspace,
        &["automation", "codebase", "pipelines", "task-triage", "ui"],
    );
    let mut configured = workspace.serve_with_args(&["--mode", "federated", "--operator"]);
    let listed = configured.tools_list();
    let names = tool_names(&listed);
    for (tool, _) in OPERATOR_OPT_IN_TOOLS {
        assert!(
            names.contains(&tool),
            "machine.mcp.toolsets did not restore {tool}: {names:?}"
        );
    }
}

#[test]
fn non_operator_roles_and_run_bound_surfaces_are_unchanged() {
    let workspace = McpWorkspace::init();
    for (role, args, expected) in [
        ("agent", &["--role", "agent"][..], &AGENT_TOOLS[..]),
        (
            "reader",
            &["--operator", "--role", "reader"][..],
            &READER_TOOLS[..],
        ),
        (
            "manager",
            &["--operator", "--role", "manager"][..],
            &MANAGER_TOOLS[..],
        ),
        (
            "resident",
            &["--operator", "--role", "resident"][..],
            &RESIDENT_TOOLS[..],
        ),
    ] {
        let mut client = workspace.serve_with_args(args);
        let listed = client.tools_list();
        assert_eq!(
            tool_names(&listed),
            expected.to_vec(),
            "role '{role}' tools/list must remain unchanged"
        );
    }

    // The retired memory tools remain absent under `--toolset all`.
    let mut all = workspace.serve_with_args(&["--operator", "--toolset", "all"]);
    let listed = all.tools_list();
    let names = tool_names(&listed);
    // The operator's standing acts and the council switch are command-line
    // only: no role and no toolset has a tool for them.
    let decisions: Vec<_> = names
        .iter()
        .copied()
        .filter(|name| name.contains("decision"))
        .collect();
    assert_eq!(
        decisions,
        [
            "orbit_decision",
            "orbit_decision_digest",
            "orbit_decision_submit"
        ],
        "{names:?}"
    );
    let decision = listed["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .find(|tool| tool["name"] == "orbit_decision")
        .expect("the decision tool")
        .to_string();
    for action in ["act_add", "act_list", "act_check", "council"] {
        assert!(!decision.contains(action), "{action}: {decision}");
    }
    for retired in [
        "orbit_memory_show",
        "orbit_memory_write",
        "orbit_memory_propose",
    ] {
        assert!(
            !names.contains(&retired),
            "retired tool {retired} must never appear under --toolset all"
        );
    }
}

#[test]
fn attention_wait_format_ndjson_preserves_wait_metadata_in_summary() {
    use serde_json::Value;

    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--role", "agent"]);
    let minted = client.call_tool_ok("orbit_attention", json!({"wait_grant": true}));
    let token = minted["wait_grant"]["token"].as_str().expect("wait token");
    let cursor = minted["cursor"]["next"].as_str().expect("cursor.next");

    let run_wait = |extra: &[&str]| {
        let mut cmd = McpWorkspace::orbit_command(&workspace.work, &workspace.home);
        cmd.env("ORBIT_ATTENTION_WAIT_TOKEN", token);
        cmd.args(["attention", "wait", "--since", cursor]);
        cmd.args(extra);
        cmd.output().expect("run orbit attention wait")
    };

    // 1. Degraded timeout (operator kinds unavailable to agent grant): exit 3,
    //    `all_sources_readable == false` in `summary.wait`, matching `--json`.
    let degraded_ndjson = run_wait(&["--timeout", "1s", "--format", "ndjson"]);
    assert_eq!(
        degraded_ndjson.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&degraded_ndjson.stderr)
    );
    let degraded_lines: Vec<Value> = String::from_utf8_lossy(&degraded_ndjson.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).expect("valid ndjson line"))
        .collect();
    let summary = degraded_lines
        .last()
        .and_then(|line| line.get("summary"))
        .unwrap_or_else(|| panic!("missing summary record: {degraded_lines:?}"));
    assert_eq!(summary["wait"]["status"], "timeout", "{summary}");
    assert_eq!(summary["wait"]["exit_code"], 3, "{summary}");
    assert_eq!(summary["wait"]["all_sources_readable"], false, "{summary}");
    assert!(summary["wait"]["waited_seconds"].is_number(), "{summary}");

    // 2. All-sources-readable timeout when scoped to `notice_open`: exit 3,
    //    `all_sources_readable == true`, matching `--json`.
    let readable_ndjson = run_wait(&[
        "--kind",
        "notice_open",
        "--timeout",
        "1s",
        "--format",
        "ndjson",
    ]);
    assert_eq!(readable_ndjson.status.code(), Some(3));
    let readable_lines: Vec<Value> = String::from_utf8_lossy(&readable_ndjson.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).expect("valid ndjson line"))
        .collect();
    let readable_summary = readable_lines
        .last()
        .and_then(|line| line.get("summary"))
        .unwrap_or_else(|| panic!("missing summary record: {readable_lines:?}"));
    assert_eq!(readable_summary["wait"]["status"], "timeout");
    assert_eq!(readable_summary["wait"]["exit_code"], 3);
    assert_eq!(readable_summary["wait"]["all_sources_readable"], true);

    let readable_json = run_wait(&["--kind", "notice_open", "--timeout", "1s", "--json"]);
    assert_eq!(readable_json.status.code(), Some(3));
    let json_doc: Value = serde_json::from_slice(&readable_json.stdout).expect("wait json");
    assert_eq!(
        json_doc["wait"]["status"],
        readable_summary["wait"]["status"]
    );
    assert_eq!(
        json_doc["wait"]["exit_code"],
        readable_summary["wait"]["exit_code"]
    );
    assert_eq!(
        json_doc["wait"]["all_sources_readable"],
        readable_summary["wait"]["all_sources_readable"]
    );

    // 3. Changed outcome (post a notice): exit 0, emits item + summary.wait.
    let notice = McpWorkspace::orbit_command(&workspace.work, &workspace.home)
        .env("ORBIT_OPERATOR", "1")
        .args([
            "notice",
            "post",
            "--kind",
            "info",
            "--scope",
            "workspace",
            "--title",
            "Wait ndjson delta",
            "--json",
        ])
        .output()
        .expect("post notice");
    assert!(notice.status.success());

    let changed_ndjson = run_wait(&[
        "--kind",
        "notice_open",
        "--timeout",
        "5s",
        "--format",
        "ndjson",
    ]);
    assert_eq!(
        changed_ndjson.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&changed_ndjson.stderr)
    );
    let changed_lines: Vec<Value> = String::from_utf8_lossy(&changed_ndjson.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).expect("valid ndjson line"))
        .collect();
    assert_eq!(
        changed_lines.len(),
        2,
        "1 item + 1 summary: {changed_lines:?}"
    );
    assert_eq!(changed_lines[0]["kind"], "notice_open");
    assert_eq!(changed_lines[1]["summary"]["wait"]["status"], "changed");
    assert_eq!(changed_lines[1]["summary"]["wait"]["exit_code"], 0);
    assert_eq!(
        changed_lines[1]["summary"]["wait"]["all_sources_readable"],
        true
    );
}

#[test]
fn mcp_serve_fails_closed_on_retired_agent_invoke_with_reader_role() {
    let workspace = McpWorkspace::init();
    set_host_role(&workspace, "reader");
    super::set_host_toolsets(&workspace, &["agent-invoke"]);
    for args in [
        &["mcp", "serve", "--operator"][..],
        &["mcp", "serve", "--mode", "federated", "--operator"][..],
    ] {
        let output = workspace.cmd().args(args).output().expect("run mcp serve");
        assert!(
            !output.status.success(),
            "mcp serve must fail closed for {args:?}: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("agent-invoke") && stderr.contains("machine.mcp.toolsets"),
            "expected retired agent-invoke error for {args:?}: {stderr}"
        );
        assert!(
            output.stdout.is_empty(),
            "must not emit MCP output or widen to default_only for {args:?}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}
