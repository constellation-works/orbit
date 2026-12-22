//! What a confined backend's process tree can and cannot do to Orbit's
//! stores now that its host runs its calls: it writes none of them, its
//! nested `orbit` reads them while the host writes and when no writer has
//! them open, joins the host's generation as a reader or is refused, and
//! reports to the host what it ran or refused itself.

use serde_json::{Value, json};
use std::os::unix::fs::OpenOptionsExt;

use super::fixture::{
    Host, McpHost, NAMESPACE, PEER, add_task, refused_unanswered, route_call, sandbox_available,
};

/// The store directories and files beneath a host's roots that a backend
/// holding `orbit_tools` is never granted, each made to exist first so the
/// write meets the grant, and neither a missing parent nor a missing file.
fn store_paths(host: &Host) -> Vec<String> {
    let global = host.home.join(".orbit");
    let workspace = host.work.join(".orbit");
    let directories = [
        global.join("tasks"),
        global.join("state/audit"),
        global.join("state/logs"),
        workspace.join("tasks"),
        workspace.join("frictions"),
        workspace.join("state/audit"),
        workspace.join("state/logs"),
        workspace.join("state/job-runs"),
    ];
    for directory in &directories {
        std::fs::create_dir_all(directory).expect("store directory");
    }
    let files = [
        global.join("orbit.db"),
        global.join("orbit.db-wal"),
        global.join("orbit.db-shm"),
        global.join("tasks/index.sqlite"),
        global.join(".generation.lock"),
        global.join(".generation-admission.lock"),
        global.join(".generation-compat.json"),
        workspace.join("state/semantic.db"),
        workspace.join("state/semantic.db-wal"),
        workspace.join("state/semantic.db-shm"),
    ];
    // Owner-only, as the host requires of a database's sidecars.
    for file in &files {
        if !file.exists() {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(file)
                .expect("store file");
        }
    }
    directories
        .into_iter()
        .chain(files)
        .map(|path| path.to_str().expect("utf8 path").to_string())
        .collect()
}

fn utf8(path: std::path::PathBuf) -> String {
    path.to_str().expect("utf8 path").to_string()
}

/// The text of an MCP tool answer and whether it is an error.
fn mcp_answer(reply: &Value) -> (bool, String) {
    let result = &reply["result"];
    (
        result["isError"] == json!(true),
        result["structuredContent"].to_string(),
    )
}

/// The sidecars of the host's task registry, which only a process that has
/// the registry open for writing keeps.
fn registry_sidecars(host: &Host) -> Vec<String> {
    ["tasks/index.sqlite-wal", "tasks/index.sqlite-shm"]
        .into_iter()
        .map(|name| utf8(host.home.join(".orbit").join(name)))
        .collect()
}

/// A confined backend's own writes to every store path fail, while the call
/// it makes through its host succeeds. What its nested `orbit` refused
/// itself is kept by the host as a report under the session's own scope and
/// the plugin's name, apart from the audit rows the host records: a plain
/// command, a tool outside the ceiling and the caller-side wait loop. A
/// server-global tool its nested MCP server answers leaves no row: the
/// server writes none, and the host stores no success it cannot back.
#[test]
fn a_confined_backend_writes_no_store_and_reports_what_it_ran_itself() {
    if !sandbox_available("a_confined_backend_writes_no_store_and_reports_what_it_ran_itself") {
        return;
    }
    let host = Host::new(&[
        "orbit.task.add",
        "orbit.pipeline.wait",
        "orbit.workspace.list",
    ]);
    let paths = store_paths(&host);

    let (host_pid, results) = host.run(&json!([
        { "write": paths },
        add_task("added through the host"),
        { "orbit": ["task", "list"] },
        { "orbit": ["tool", "run", "orbit.task.update", "--input",
                    r#"{"id":"TST-00000","title":"renamed by a plugin"}"#] },
        { "orbit": ["tool", "run", "orbit.pipeline.wait", "--input", r#"{"run_id":"jrun-none"}"#] },
        { "mcp": { "name": "orbit_workspace_list", "arguments": {} } },
    ]));

    let writes = results[0]["writes"].as_object().expect("write results");
    assert_eq!(writes.len(), paths.len(), "{writes:?}");
    for (path, outcome) in writes {
        assert!(
            outcome
                .as_str()
                .is_some_and(|outcome| outcome.starts_with("denied")),
            "the backend wrote {path}: {outcome}"
        );
    }
    assert_eq!(results[1]["status"], 0, "{}", results[1]);
    for refused in &results[2..5] {
        assert_ne!(refused["status"], 0, "{refused}");
    }
    let (listing_failed, listing) = mcp_answer(&results[5]["reply"]);
    assert!(!listing_failed, "{listing}");

    let titles = host.task_titles();
    assert!(
        titles.contains("added through the host") && !titles.contains("renamed by a plugin"),
        "{titles}"
    );
    for tool in [
        "orbit.task.update",
        "orbit.pipeline.wait",
        "orbit.workspace.list",
    ] {
        let rows = host.audit_rows(tool);
        assert!(rows.is_empty(), "'{tool}' has an audit row: {rows:?}");
    }
    let reports = host.caller_reports();
    let said: Vec<(&str, &str, &str, &str)> = reports
        .iter()
        .map(|report| {
            (
                report.command.as_str(),
                report.subcommand.as_str(),
                report.tool.as_str(),
                report.status.as_str(),
            )
        })
        .collect();
    assert_eq!(
        said,
        [
            ("task", "list", "", "denied"),
            ("tool", "run", "orbit.task.update", "denied"),
            ("tool", "run", "orbit.pipeline.wait", "denied"),
        ],
        "{reports:?}"
    );
    let scope = &reports[0].scope;
    assert!(scope.starts_with("plugin-session-"), "{reports:?}");
    for report in &reports {
        assert_eq!(&report.scope, scope, "one session, one scope: {reports:?}");
        assert_eq!(report.role, format!("plugin:{NAMESPACE}"), "{reports:?}");
        assert_eq!(report.pid, host_pid, "the host stores it: {reports:?}");
        assert_eq!(report.peer_pid, None, "{reports:?}");
        assert!(report.workspace.is_some(), "{reports:?}");
    }
    assert!(
        reports[1].error.contains("orbit_tools allowlist"),
        "{reports:?}"
    );
}

/// A confined backend's nested `orbit` reads the stores while its host and
/// an operator write them: every call it makes during those writes succeeds.
#[test]
fn a_confined_childs_reads_hold_while_its_host_and_an_operator_write() {
    if !sandbox_available("a_confined_childs_reads_hold_while_its_host_and_an_operator_write") {
        return;
    }
    let host = Host::new(&["orbit.task.add"]);
    let over_mcp = json!({ "name": "orbit_task_add", "arguments": {
        "title": "read beside a writer over mcp",
        "description": "host route fixture",
        "complexity": "low",
        "model": "codex",
        "workspace": host.work.to_str().expect("utf8 workspace"),
    } });

    let call = host.start(&json!([
        { "reached": "started" },
        add_task("read beside a writer 1"),
        { "mcp": over_mcp },
        add_task("read beside a writer 2"),
        add_task("read beside a writer 3"),
        { "reached": "finished" },
    ]));
    host.wait_for("started");
    let mut written = 0;
    while !host.state().join("finished").exists() {
        written += 1;
        let input = json!({
            "title": format!("written by an operator {written}"),
            "description": "host route fixture",
            "complexity": "low",
            "model": "codex",
        });
        host.ok(&[
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            &input.to_string(),
        ]);
    }
    let (_, results) = host.finish(call);

    for index in [1, 3, 4] {
        assert_eq!(results[index]["status"], 0, "step {index} of {results:?}");
    }
    let (failed, answer) = mcp_answer(&results[2]["reply"]);
    assert!(!failed, "{answer}");
    let titles = host.task_titles();
    for title in [
        "read beside a writer 1",
        "read beside a writer over mcp",
        "read beside a writer 2",
        "read beside a writer 3",
        "written by an operator 1",
    ] {
        assert!(titles.contains(title), "missing '{title}': {titles}");
    }
}

/// A confined backend's nested `orbit` joins its host's generation as a
/// reader, without rewriting a record. Beside a record it is incompatible
/// with, and where the record is missing, it is refused: it is never the
/// process that writes one, and it runs nothing.
#[test]
fn a_confined_child_joins_its_hosts_generation_as_a_reader_or_is_refused() {
    if !sandbox_available("a_confined_child_joins_its_hosts_generation_as_a_reader_or_is_refused") {
        return;
    }
    let host = Host::new(&["orbit.task.add"]);
    let global = host.home.join(".orbit");
    let generation = global.join(".generation.lock");
    let compat = global.join(".generation-compat.json");

    let call = host.start(&json!([
        add_task("joined as a reader"),
        { "reached": "joined" },
        { "wait_for": "incompatible" },
        add_task("refused as incompatible"),
        { "reached": "refused" },
        { "wait_for": "missing" },
        add_task("refused without a record"),
        { "exists": [utf8(generation.clone()), utf8(compat.clone())] },
    ]));
    host.wait_for("joined");
    // The live participants now claim a schema no reader of this build opens.
    let recorded = std::fs::read_to_string(&compat).expect("the host's compatibility record");
    let mut record: Value = serde_json::from_str(&recorded).expect("compatibility record JSON");
    record["envelope"]["store_schema"]["max_reader_floor"] = json!(u32::MAX);
    std::fs::write(&compat, record.to_string()).expect("stage an incompatible record");
    host.signal("incompatible");
    host.wait_for("refused");
    std::fs::remove_file(&compat).expect("remove the compatibility record");
    std::fs::remove_file(&generation).expect("remove the generation record");
    host.signal("missing");
    let (_, results) = host.finish(call);

    assert_eq!(results[0]["status"], 0, "{}", results[0]);
    let stderr = |index: usize| results[index]["stderr"].as_str().unwrap_or_default();
    assert_ne!(results[3]["status"], 0, "{}", results[3]);
    assert!(
        stderr(3).contains("is incompatible with the live Orbit processes"),
        "{}",
        results[3]
    );
    assert_ne!(results[6]["status"], 0, "{}", results[6]);
    assert!(
        stderr(6).contains("the generation record cannot be opened"),
        "{}",
        results[6]
    );
    for (path, exists) in results[7]["exists"].as_object().expect("exists results") {
        assert_eq!(exists, false, "the backend's `orbit` created {path}");
    }
    let titles = host.task_titles();
    assert!(titles.contains("joined as a reader"), "{titles}");
    assert!(
        !titles.contains("refused as incompatible") && !titles.contains("refused without a record"),
        "a refused join ran its call: {titles}"
    );
}

/// An MCP server is a backend's host like any other: the call its backend
/// makes is run and audited by the server process.
#[test]
fn an_mcp_servers_backend_has_its_call_run_by_the_server() {
    if !sandbox_available("an_mcp_servers_backend_has_its_call_run_by_the_server") {
        return;
    }
    let host = Host::new(&["orbit.task.add"]);
    host.stage(&json!([add_task("added for a server's backend")]));
    let mut server = host.serve();

    let answer = server.call(
        &format!("{NAMESPACE}_call"),
        json!({ "workspace": host.work.to_str().expect("utf8 workspace") }),
    );

    let server_pid = finished(server, &answer);
    let results = host.results();
    assert_eq!(results[0]["status"], 0, "{}", results[0]);
    assert!(
        host.task_titles().contains("added for a server's backend"),
        "the task was not filed"
    );
    let rows = host.audit_rows("orbit.task.add");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0].pid, server_pid,
        "the server writes the row: {rows:?}"
    );
    assert_eq!(rows[0].plugin, NAMESPACE, "{rows:?}");
    assert_eq!(rows[0].status, "success", "{rows:?}");
}

/// A server that started a backend for a host-global plugin tool has no
/// workspace to run a call in. A host-global tool of the backend's own
/// plugin reaches the server's own dispatch, which decides it as the
/// backend's call and records it: a read-only tool runs, and a mutation the
/// operator kept is refused although an operator's server answers. Another
/// plugin's host-global tool is refused before dispatch, and a workspace
/// tool is refused by name and kept as the backend's report. The backend's
/// `orbit` reads the task registry while no process has it open for
/// writing, and creates no sidecar to do so.
#[test]
fn a_server_with_no_workspace_runs_only_host_global_plugin_tools_for_its_backend() {
    if !sandbox_available(
        "a_server_with_no_workspace_runs_only_host_global_plugin_tools_for_its_backend",
    ) {
        return;
    }
    let host = Host::new(&[
        "orbit.task.list",
        "hostroute.echo",
        "hostroute.gkeptecho",
        "peer.gchange",
    ]);
    host.add_peer();
    let sidecars = registry_sidecars(&host);
    host.stage(&json!([
        { "exists": sidecars },
        { "mcp": { "name": format!("{NAMESPACE}_echo"), "arguments": {} } },
        { "mcp": { "name": "orbit_task_list", "arguments": {
            "workspace": host.work.to_str().expect("utf8 workspace"),
        } } },
        { "exists": sidecars },
        { "mcp": { "name": format!("{NAMESPACE}_gkeptecho"), "arguments": {} } },
        route_call(&format!("{PEER}.gchange"), Value::Null),
    ]));
    let mut server = host.serve();

    let answer = server.call(&format!("{NAMESPACE}_gcall"), json!({}));

    let server_pid = finished(server, &answer);
    assert_eq!(
        host.plugin_call_steps("hostroute.gcall"),
        ["committed: the backend exited with code 0"],
        "a host-global change records its call to the backend"
    );
    let results = host.results();
    for index in [0, 3] {
        for (path, exists) in results[index]["exists"]
            .as_object()
            .expect("exists results")
        {
            assert_eq!(exists, false, "{path} exists at step {index}");
        }
    }
    // The routed call is an agent's at a plugin tool: the server runs the
    // read-only one it was handed, and the row is the server's.
    let (echo_refused, echo) = mcp_answer(&results[1]["reply"]);
    assert!(!echo_refused && echo.contains("echoed"), "{echo}");
    let rows = host.audit_rows("hostroute.echo");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].pid, server_pid, "{rows:?}");
    assert_eq!(rows[0].plugin, NAMESPACE, "{rows:?}");
    assert_eq!(rows[0].subcommand, "run-mcp", "{rows:?}");
    assert!(!rows[0].call_id.is_empty(), "{rows:?}");
    assert_eq!(rows[0].status, "success", "{rows:?}");
    // The server is an operator's, and the plugin's own mutation is not
    // opened to agents: the backend's call is refused as the backend's.
    let (mutation_refused, mutation) = mcp_answer(&results[4]["reply"]);
    assert!(
        mutation_refused && mutation.contains("`local-cli`"),
        "{mutation}"
    );
    let rows = host.audit_rows("hostroute.gkeptecho");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].pid, server_pid, "{rows:?}");
    assert_eq!(rows[0].status, "denied", "{rows:?}");
    // Another plugin's tool is never the server's to run for this backend.
    let other = refused_unanswered(&results[5], "policy_denied");
    assert!(other.contains("only its own tools"), "{other}");
    assert!(
        host.audit_rows("peer.gchange").is_empty(),
        "the server dispatched another plugin's tool"
    );
    assert!(host.peer_ran().is_empty(), "the peer's backend ran");

    let (list_refused, list) = mcp_answer(&results[2]["reply"]);
    assert!(
        list_refused && list.contains("serves no workspace"),
        "{list}"
    );
    assert!(
        host.audit_rows("orbit.task.list").is_empty(),
        "the server dispatched a workspace tool"
    );
    let reports = host.caller_reports();
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].tool, "orbit.task.list", "{reports:?}");
    assert_eq!(reports[0].status, "denied", "{reports:?}");
    assert_eq!(
        reports[0].role,
        format!("plugin:{NAMESPACE}"),
        "{reports:?}"
    );
    assert_eq!(reports[0].pid, server_pid, "{reports:?}");
    assert_eq!(reports[0].workspace, None, "{reports:?}");
}

/// Stop `server` once `answer` shows its plugin tool succeeded, and return
/// the server's pid.
#[track_caller]
fn finished(server: McpHost, answer: &Value) -> u32 {
    let (failed, text) = mcp_answer(answer);
    assert!(!failed, "the plugin tool failed: {text}");
    server.pid()
}
