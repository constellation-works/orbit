//! A plugin backend's nested `orbit` runs no host-run tool itself: the host
//! that spawned the backend runs it over the host route, under the callback
//! session it minted, and writes the audit row. A confined backend writes no
//! Orbit store at all: what its nested `orbit` ran or refused itself, it
//! reports to that host.
//!
//! The backend is an exec plugin that follows the steps its test leaves in
//! its state directory: a nested `orbit` command, holding the route or not,
//! one raw frame written on the route the way a backend in any language can
//! write it, or a write of its own to a path the test names. A raw frame
//! reaches the host's own refusals, which a nested `orbit` never sends a call
//! into. Each test runs under the platform's real confinement, Landlock on
//! Linux and `sandbox-exec` on macOS, and is skipped where that cannot apply.
#![cfg(unix)]

mod brokered;
mod confinement;
mod fixture;
mod plugin_tool;

use serde_json::{Value, json};

use fixture::{Host, NAMESPACE, add_task, refused_unanswered, route_call, sandbox_available};

/// An ordinary mutating tool a backend calls, through a nested `orbit tool
/// run` and through a nested `orbit mcp serve`, is run by the host: the task
/// exists, and its one audit row was written by the host process under the
/// plugin's identity, as the entry point the backend used and under the key
/// the backend's `orbit` gave the call. The next call of the same live
/// session is refused once the plugin is disabled.
#[test]
fn a_backends_mutating_tool_call_is_run_and_audited_by_its_host() {
    if !sandbox_available("a_backends_mutating_tool_call_is_run_and_audited_by_its_host") {
        return;
    }
    let host = Host::new(&["orbit.task.add"]);
    let over_mcp = json!({
        "name": "orbit_task_add",
        "arguments": {
            "title": "routed over mcp",
            "description": "host route fixture",
            "complexity": "low",
            "model": "codex",
            "workspace": host.work.to_str().expect("utf8 workspace"),
        },
    });

    let call = host.start(&json!([
        add_task("routed while enabled"),
        { "mcp": over_mcp },
        { "reached": "calls-done" },
        { "wait_for": "disabled" },
        add_task("routed after disable"),
    ]));
    host.wait_for("calls-done");
    host.ok(&["plugin", "disable", NAMESPACE]);
    host.signal("disabled");
    let (host_pid, results) = host.finish(call);

    assert_eq!(results[0]["status"], 0, "{}", results[0]);
    assert_eq!(
        results[1]["reply"]["result"]["isError"], false,
        "{}",
        results[1]
    );
    assert_ne!(results[4]["status"], 0, "{}", results[4]);
    let titles = host.task_titles();
    assert!(
        titles.contains("routed while enabled") && titles.contains("routed over mcp"),
        "{titles}"
    );
    assert!(
        !titles.contains("routed after disable"),
        "a disabled plugin's live session filed a task: {titles}"
    );
    let rows = host.audit_rows("orbit.task.add");
    assert_eq!(
        rows.len(),
        3,
        "one row per call, each written once: {rows:?}"
    );
    for row in &rows {
        assert_eq!(row.pid, host_pid, "the host writes the row: {rows:?}");
        assert_eq!(row.plugin, NAMESPACE, "{rows:?}");
    }
    assert_eq!(rows[0].status, "success", "{rows:?}");
    assert_eq!(rows[1].status, "success", "{rows:?}");
    assert_ne!(rows[2].status, "success", "{rows:?}");
    assert_eq!(rows[0].subcommand, "run", "{rows:?}");
    assert_eq!(rows[1].subcommand, "run-mcp", "{rows:?}");
    assert!(
        rows.iter().all(|row| !row.call_id.is_empty())
            && rows[0].call_id != rows[1].call_id
            && rows[1].call_id != rows[2].call_id,
        "each call's row carries its own key: {rows:?}"
    );
}

/// A backend its host spawned without confinement, under the `unsandboxed`
/// grant, runs an ordinary tool itself, as it did before any call was
/// routed: the task exists and its audit row was written by the backend's
/// own nested `orbit`, under the plugin's identity, and never by the host.
#[test]
fn an_unconfined_backends_tool_call_runs_in_the_backend_itself() {
    let host = Host::with_backend(&["orbit.task.add"], true);

    let (host_pid, results) = host.run(&json!([add_task("added by an unconfined backend")]));

    assert_eq!(results[0]["status"], 0, "{}", results[0]);
    let titles = host.task_titles();
    assert!(
        titles.contains("added by an unconfined backend"),
        "{titles}"
    );
    let rows = host.audit_rows("orbit.task.add");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_ne!(
        rows[0].pid, host_pid,
        "the backend writes the row: {rows:?}"
    );
    assert_eq!(rows[0].plugin, NAMESPACE, "{rows:?}");
    assert_eq!(rows[0].status, "success", "{rows:?}");
}

/// What a backend may not have its host run, each refused without changing
/// the store: a call with no route to send it on, a tool outside the session
/// ceiling, the caller-side wait loop, a call the host's own envelope would
/// have allowed, and on the route itself a caller-side tool, an unregistered
/// name, another workspace, no workspace and the frame that names none.
#[test]
fn a_backends_refused_calls_are_never_run_by_its_host_or_itself() {
    if !sandbox_available("a_backends_refused_calls_are_never_run_by_its_host_or_itself") {
        return;
    }
    let host = Host::new(&[
        "orbit.task.add",
        "orbit.run:list",
        "orbit.pipeline.wait",
        "proc.spawn",
        "fixture.unregistered",
    ]);
    let kept = host.ok(&[
        "tool",
        "run",
        "orbit.task.add",
        "--input",
        r#"{"title":"kept by the operator","description":"fixture","complexity":"low","model":"codex"}"#,
    ]);
    let kept: Value = serde_json::from_slice(&kept.stdout).expect("task JSON");
    let kept_id = kept["id"]
        .as_str()
        .or_else(|| kept["task"]["id"].as_str())
        .unwrap_or_else(|| panic!("no task id: {kept}"))
        .to_string();
    let workspace = json!("ws-not-this-one");

    let mut without_route = add_task("added without a route");
    without_route["without_route"] = json!(true);
    let (host_pid, results) = host.run(&json!([
        without_route,
        { "orbit": ["tool", "run", "orbit.task.update", "--input",
                    json!({ "id": kept_id, "title": "renamed by a plugin" }).to_string()] },
        { "orbit": ["tool", "run", "orbit.pipeline.wait", "--input", r#"{"run_id":"jrun-none"}"#] },
        { "orbit": ["tool", "run", "orbit.run", "--input", r#"{"action":"list"}"#] },
        route_call("orbit.task.update", workspace.clone()),
        route_call("proc.spawn", workspace.clone()),
        route_call("orbit.pipeline.wait", workspace.clone()),
        route_call("fixture.unregistered", workspace.clone()),
        route_call("orbit.task.add", workspace),
        route_call("orbit.task.add", Value::Null),
        { "route": { "schema_version": 1, "tool": "orbit.task.add", "input": {} } },
    ]));

    let stderr = |index: usize| results[index]["stderr"].as_str().unwrap_or_default();
    for result in &results[..4] {
        assert_ne!(result["status"], 0, "{result}");
    }
    assert!(stderr(0).contains("holds no route"), "{}", results[0]);
    assert!(
        stderr(1).contains("orbit_tools allowlist"),
        "{}",
        results[1]
    );
    assert!(
        stderr(2).contains("not available to a plugin backend"),
        "{}",
        results[2]
    );
    // The host that started the backend is an operator's and the tool is
    // operator-only; the call is the backend's, which holds no capability.
    assert!(
        stderr(3).to_ascii_lowercase().contains("capabilit"),
        "{}",
        results[3]
    );
    let message = refused_unanswered(&results[4], "policy_denied");
    assert!(
        message.contains("callback session ceiling"),
        "{}",
        results[4]
    );
    for result in &results[5..8] {
        let message = refused_unanswered(result, "policy_denied");
        assert!(
            message.contains("not a registered tool a host runs"),
            "{result}"
        );
    }
    for result in &results[8..10] {
        let message = refused_unanswered(result, "policy_denied");
        assert!(message.contains("workspace"), "{result}");
    }
    refused_unanswered(&results[10], "invalid_input");

    let titles = host.task_titles();
    assert!(titles.contains("kept by the operator"), "{titles}");
    assert!(
        !titles.contains("added without a route") && !titles.contains("renamed by a plugin"),
        "a refused call changed the task store: {titles}"
    );
    let added = host.audit_rows("orbit.task.add");
    assert!(
        added
            .iter()
            .all(|row| row.pid != host_pid && (row.plugin != NAMESPACE || row.status != "success")),
        "a refused add was dispatched by the host or ran for the backend: {added:?}"
    );
    for tool in ["proc.spawn", "orbit.pipeline.wait", "fixture.unregistered"] {
        let rows = host.audit_rows(tool);
        assert!(
            rows.iter().all(|row| row.pid != host_pid),
            "the host dispatched '{tool}': {rows:?}"
        );
    }
    let listed = host.audit_rows("orbit.workflow.run.list");
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(
        listed[0].pid, host_pid,
        "the host refuses and records: {listed:?}"
    );
    assert_ne!(listed[0].status, "success", "{listed:?}");
}
