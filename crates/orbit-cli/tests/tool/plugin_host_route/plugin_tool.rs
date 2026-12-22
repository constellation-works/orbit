//! A confined backend's calls to plugin tools. Its host runs only the
//! backend's own plugin's tools for it, and decides each as the unmanaged
//! local CLI call a backend makes: an agent's at a plugin tool and nobody's
//! anywhere else, whatever the host process itself holds.
//!
//! A confined backend's nested `orbit` reads no other plugin's
//! authorization record, so it knows no other plugin's tools. The fixture
//! backend asks its host for the peer plugin's tools with the raw frames a
//! backend in any language writes, and the host refuses each before it
//! accepts the call.

use serde_json::{Value, json};

use super::fixture::{Host, NAMESPACE, PEER, refused_unanswered, route_call, sandbox_available};

/// A nested `orbit tool run` of one of the backend's own plugin's tools.
fn own(tool: &str) -> Value {
    json!({ "orbit": ["tool", "run", format!("{NAMESPACE}.{tool}"), "--input", "{}"] })
}

/// One raw frame that asks the host for the peer's `tool` in `workspace`.
fn peer(workspace: &str, tool: &str) -> Value {
    route_call(&format!("{PEER}.{tool}"), json!(workspace))
}

/// The capability decisions the process `pid` recorded for a plugin tool
/// row, as `(what the caller was resolved as, row, outcome)`.
fn decisions(host: &Host, pid: u32) -> Vec<(String, String, String)> {
    host.plugin_tool_decisions()
        .into_iter()
        .filter(|decision| decision.pid == pid)
        .map(|decision| (decision.provenance, decision.operation, decision.status))
        .collect()
}

fn decision(provenance: &str, row: &str, status: &str) -> (String, String, String) {
    (provenance.to_string(), row.to_string(), status.to_string())
}

/// The peer's tools are in the ceiling and its host is asked for each: every
/// one is refused before the call is accepted, none is recorded by the host
/// and the peer's backend never runs.
#[track_caller]
fn assert_the_peer_was_never_called(host: &Host, refused: &[Value]) {
    for result in refused {
        let refusal = refused_unanswered(result, "policy_denied");
        assert!(refusal.contains("only its own tools"), "{refusal}");
    }
    for tool in ["look", "file", "change"] {
        let rows = host.audit_rows(&format!("{PEER}.{tool}"));
        assert!(rows.is_empty(), "a peer tool was dispatched: {rows:?}");
    }
    assert!(host.peer_ran().is_empty(), "the peer's backend ran");
}

/// One audit row of `tool`, written by `pid` with `status`.
#[track_caller]
fn assert_one_row(host: &Host, tool: &str, pid: u32, status: &str) {
    let rows = host.audit_rows(tool);
    assert_eq!(rows.len(), 1, "one row per call of '{tool}': {rows:?}");
    assert_eq!(rows[0].pid, pid, "the host writes the row: {rows:?}");
    assert_eq!(rows[0].status, status, "{rows:?}");
}

/// An operator's host runs its backend's own read-only tool and the
/// mutation its operator opened to agents, and audits each once. The
/// plugin's other mutation is the operator's: the host that holds the
/// operator override refuses it for the backend. Another plugin's tools are
/// never the host's to run for this backend, read-only or not, although the
/// session ceiling names them; one outside the ceiling is refused there
/// first. The identity a plugin tool gives the call does not raise a
/// resident-grant request.
#[test]
fn a_backend_calls_only_its_own_plugins_tools_and_as_an_agent() {
    if !sandbox_available("a_backend_calls_only_its_own_plugins_tools_and_as_an_agent") {
        return;
    }
    let host = Host::new(&[
        "hostroute.echo",
        "hostroute.openecho",
        "hostroute.keptecho",
        "peer.look",
        "peer.file",
        "peer.change",
        "orbit.resident.grant",
    ]);
    host.add_peer();
    let workspace = host.workspace_id();
    let grant = json!({ "task_id": "TST-1", "add": ["recover"], "quote": "fixture" });

    let (host_pid, results) = host.run(&json!([
        own("echo"),
        own("openecho"),
        own("keptecho"),
        peer(&workspace, "look"),
        peer(&workspace, "file"),
        peer(&workspace, "change"),
        peer(&workspace, "unlisted"),
        { "orbit": ["tool", "run", "orbit.resident.grant", "--input", grant.to_string()] },
    ]));

    for result in &results[..2] {
        assert_eq!(result["status"], 0, "{result}");
    }
    assert_ne!(results[2]["status"], 0, "{}", results[2]);
    let kept = results[2]["stderr"].as_str().unwrap_or_default();
    assert!(
        kept.contains("plugin.tool.mutating") && kept.contains("`local-cli`"),
        "{kept}"
    );
    assert_the_peer_was_never_called(&host, &results[3..6]);
    let outside = refused_unanswered(&results[6], "policy_denied");
    assert!(outside.contains("callback session ceiling"), "{outside}");
    assert_ne!(results[7]["status"], 0, "{}", results[7]);
    let grant_refusal = results[7]["stderr"].as_str().unwrap_or_default();
    assert!(
        grant_refusal.contains("orbit.resident.grant") && grant_refusal.contains("`local-cli`"),
        "{grant_refusal}"
    );

    assert_one_row(&host, "hostroute.echo", host_pid, "success");
    assert_one_row(&host, "hostroute.openecho", host_pid, "success");
    assert_one_row(&host, "hostroute.keptecho", host_pid, "denied");
    assert_one_row(&host, "orbit.resident.grant", host_pid, "denied");
    assert!(
        host.audit_rows("peer.unlisted").is_empty(),
        "a tool outside the ceiling was dispatched"
    );
    // The override admitted the host's own caller and no call it answered.
    assert_eq!(
        decisions(&host, host_pid),
        [
            decision("operator-override", "plugin.tool.mutating", "success"),
            decision("local-cli", "plugin.tool.mutating", "denied"),
        ]
    );
}

/// A host that declares an agent, and sets the operator override besides,
/// lends its backend neither: the plugin's kept mutation and an operator's
/// own tool are refused as the backend's local call, never as the host's
/// agent, what an agent may call still runs, and another plugin's tools
/// stay refused.
#[test]
fn a_host_that_declares_an_agent_lends_its_backend_nothing() {
    if !sandbox_available("a_host_that_declares_an_agent_lends_its_backend_nothing") {
        return;
    }
    let host = Host::new(&[
        "hostroute.echo",
        "hostroute.openecho",
        "hostroute.keptecho",
        "peer.look",
        "peer.file",
        "peer.change",
        "orbit.run:list",
    ]);
    host.add_peer();
    let workspace = host.workspace_id();

    let (host_pid, results) = host.run_as_agent(&json!([
        own("echo"),
        own("openecho"),
        own("keptecho"),
        { "orbit": ["tool", "run", "orbit.run", "--input", r#"{"action":"list"}"#] },
        peer(&workspace, "look"),
        peer(&workspace, "file"),
        peer(&workspace, "change"),
    ]));

    for result in &results[..2] {
        assert_eq!(result["status"], 0, "{result}");
    }
    for result in &results[2..4] {
        let refusal = result["stderr"].as_str().unwrap_or_default();
        assert_ne!(result["status"], 0, "{result}");
        assert!(
            refusal.contains("`local-cli`") && !refusal.contains("agent-envelope"),
            "{refusal}"
        );
    }
    assert_the_peer_was_never_called(&host, &results[4..]);

    assert_one_row(&host, "hostroute.echo", host_pid, "success");
    assert_one_row(&host, "hostroute.openecho", host_pid, "success");
    assert_one_row(&host, "hostroute.keptecho", host_pid, "denied");
    assert_one_row(&host, "orbit.workflow.run.list", host_pid, "denied");
    // An agent's admitted call records no decision; the refused one is the
    // backend's.
    assert_eq!(
        decisions(&host, host_pid),
        [decision("local-cli", "plugin.tool.mutating", "denied")]
    );
}
