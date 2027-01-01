//! A call from `orbit mcp serve` beside a run's broker whose answer is lost
//! after the run's host acted: the ordinary built-in route and the global
//! plugin route, each through a real host broker behind a relay that drops
//! the call's answer.

use orbit_core::test_support::broker_relay::AnswerDroppingRelay;

use super::*;

const RUN_ID: &str = "jrun-lost-answer";

const PLUGIN_TOOL: &str = "lostfix.touch";

/// A global plugin whose one mutating tool, callable by an agent, appends a
/// line to `marker`.
fn write_touch_plugin(home: &Path, marker: &Path) -> PathBuf {
    let root = home.join("plugin-sources/lostfix/.orbit-plugin");
    std::fs::create_dir_all(root.join("bin")).expect("create plugin dirs");
    let backend = root.join("bin/backend.sh");
    std::fs::write(
        &backend,
        format!(
            "#!/bin/sh\ncat >/dev/null\necho touched >> '{}'\nprintf '%s\\n' '{{\"ok\":true,\"output\":{{\"touched\":true}}}}'\n",
            marker.display()
        ),
    )
    .expect("write plugin backend");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
            .expect("chmod plugin backend");
    }
    std::fs::write(
        root.join("plugin.yaml"),
        "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: lostfix\n  version: 0.1.0\n  description: Lost-answer fixture plugin.\nspec:\n  permissions:\n    fs:\n      write: [\"{{plugin_state}}\"]\n  backend:\n    type: exec\n    command: bin/backend.sh\n  tools:\n    - name: touch\n      description: Append one line to the fixture's marker.\n      execution_kind: mutating\n      agent_callable: true\n      mcp_scope: global\n      input_schema:\n        type: object\n        properties: {}\n",
    )
    .expect("write plugin manifest");
    root
}

fn count(db: &Path, sql: &str, tool: &str) -> i64 {
    Connection::open(db)
        .expect("open audit db")
        .query_row(sql, [tool], |row| row.get(0))
        .expect("count")
}

/// Each row for `tool`: its status, whether it was brokered, and its error.
fn rows(db: &Path, tool: &str) -> Vec<(String, Option<i64>, Option<String>)> {
    let connection = Connection::open(db).expect("open audit db");
    let mut statement = connection
        .prepare("SELECT status, brokered, error_message FROM audit_events WHERE tool_name = ?1")
        .expect("prepare");
    statement
        .query_map([tool], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// For one MCP call whose answer the relay dropped: the caller sees an
/// unknown outcome with no retry advice; the host wrote exactly one
/// brokered row and holds no reservation for it; and the caller's failure is
/// a report the host keeps apart from its audit rows.
#[track_caller]
fn assert_lost_after_the_host_acted(workspace: &McpWorkspace, tool: &str, error: &Value) {
    let message = error.to_string();
    assert!(
        message.contains("outcome unknown") && message.contains("check its effect"),
        "{tool}: {message}"
    );
    assert!(
        !message.contains("can be retried") && !message.contains("Nothing was changed"),
        "{tool}: {message}"
    );
    let db = workspace.home.join(".orbit/orbit.db");
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM audit_events WHERE tool_name = ?1 AND brokered = 1 \
             AND status = 'success'",
            tool
        ),
        1,
        "{tool}: the host wrote one success row: {:?}",
        rows(&db, tool)
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM audit_events WHERE tool_name = ?1 AND brokered IS NOT 1",
            tool
        ),
        0,
        "{tool}: the caller wrote no audit row"
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM audit_reservations WHERE tool_name = ?1",
            tool
        ),
        0,
        "{tool}: no reservation is left"
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM caller_reports WHERE tool_name = ?1 AND status != 'success'",
            tool
        ),
        1,
        "{tool}: the caller's failure is one report"
    );
}

#[test]
fn an_mcp_call_whose_answer_is_lost_after_the_host_acted_is_an_unknown_outcome() {
    let workspace = McpWorkspace::init_for_broker();
    // A plugin's own state directory is the one place every host lets a
    // brokered backend write.
    let marker = workspace
        .home
        .join(".orbit/state/plugins/lostfix/touched.log");
    let source = write_touch_plugin(&workspace.home, &marker);
    workspace.run_ok(&["plugin", "add", source.to_str().expect("source")]);
    workspace.run_ok(&["plugin", "enable", "lostfix", "--grant", "agent_tools,fs"]);
    workspace.run_ok(&["task", "list"]);
    let host = orbit_core::test_support::runtime_from_roots(
        &workspace.home.join(".orbit"),
        &workspace.work.join(".orbit"),
    )
    .expect("host runtime");
    let id = task::add_task(
        &host,
        task::TaskAddParams {
            title: "[broker]: lost answer".into(),
            ..Default::default()
        },
    )
    .expect("add task")
    .id
    .to_string();
    let broker = orbit_core::test_support::start_test_agent_run_broker(
        &host,
        RUN_ID,
        &id,
        &["orbit.task.update", "orbit.task.show", PLUGIN_TOOL],
        &workspace.work,
    )
    .expect("start broker");
    // The server runs in the checkout, so it is given the relay's file name.
    let _relay = AnswerDroppingRelay::start(
        &workspace.work.join("relay.sock"),
        &orbit_core::test_support::broker_socket(&broker),
        AnswerDroppingRelay::call,
    );
    let env = [
        ("ORBIT_PLUGIN_BROKER", "relay.sock"),
        ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
        ("ORBIT_RUN_ID", RUN_ID),
    ];

    let mut client = workspace.serve_with_args_and_env(&[], &env);
    let error = client.call_tool_err(
        "orbit_task_update",
        json!({"id": id, "description": "Applied once.", "model": "codex"}),
    );
    assert_lost_after_the_host_acted(&workspace, "orbit.task.update", &error);
    assert_eq!(
        task::get_task(host.stored(), &id)
            .expect("task")
            .description,
        "Applied once."
    );

    // The task-tool half above does not need nested plugin isolation. Defer
    // only the plugin half when this host cannot apply its native sandbox;
    // the shared guard emits a named notice that the gate records as skipped.
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "an_mcp_call_whose_answer_is_lost_after_the_host_acted_is_an_unknown_outcome",
    ) {
        return;
    }

    let mut plugins = workspace.serve_with_args_and_env(&["--toolset", "plugins"], &env);
    let error = plugins.call_tool_err("lostfix_touch", json!({}));
    assert_lost_after_the_host_acted(&workspace, PLUGIN_TOOL, &error);
    assert_eq!(
        std::fs::read_to_string(&marker)
            .expect("marker")
            .lines()
            .count(),
        1,
        "the plugin ran once"
    );
}
