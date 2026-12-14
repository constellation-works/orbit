//! [ORB-14449] Task ids route to the host their prefix names, and `--host`
//! names the host for `--workspace` and `--pull`.
//!
//! Host A is the fleet's local install (`LB`); host B is a second install
//! (`BR`) reached through the fake `ssh` (see `host_fleet`). Everything B
//! reports — its workspace, its refusals — is what B's own binary answered.

use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest};
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
use orbit_core::test_support::fixture_engine::blocked_workflow_failure_update;
use orbit_types::task::TaskArtifact;
use orbit_types::task::TaskComplexity;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use crate::git_repo;
use crate::host_fleet::{Fleet, Install};

/// A fleet whose local host has registered `bravo`, with one task on each.
struct Routed {
    fleet: Fleet,
    bravo: Install,
    remote_task: String,
    local_task: String,
    local_runtime: Run,
    remote_runtime: Run,
}

impl Routed {
    fn new() -> Self {
        let fleet = Fleet::new();
        let bravo = fleet.install("bravo", "bravo", "BR");
        fleet.route("bravo", &bravo, "plain");
        fleet.json(&["host", "add", "bravo", "--json"]);
        let remote_runtime = owner_runtime(&bravo.home, &bravo.repo());
        let local_runtime = owner_runtime(&fleet.local.home, &fleet.local_repo);
        let remote_task = add_task(&remote_runtime, "held by bravo");
        let local_task = add_task(&local_runtime, "held here");
        assert!(
            remote_task.starts_with("BR-"),
            "bravo mints BR ids: {remote_task}"
        );
        assert!(
            local_task.starts_with("LB-"),
            "this host mints LB ids: {local_task}"
        );
        Self {
            fleet,
            bravo,
            remote_task,
            local_task,
            local_runtime,
            remote_runtime,
        }
    }

    /// Run on host A from its checkout and parse the JSON answer.
    fn json(&self, args: &[&str]) -> Value {
        let output = self.fleet.orbit_ok(&self.fleet.local_repo, args);
        parse(&output.stdout, args)
    }

    /// Run on host A from its checkout, expecting a refusal; returns
    /// `(code, message)`.
    fn refused(&self, args: &[&str]) -> (String, String) {
        self.refused_with(args, &[])
    }

    fn refused_with(&self, args: &[&str], env: &[(&str, &str)]) -> (String, String) {
        let mut command = self
            .fleet
            .orbit_in(&self.fleet.local.home, &self.fleet.local_repo, args);
        for (name, value) in env {
            command.env(name, value);
        }
        let output = command.output().expect("spawn orbit");
        assert!(!output.status.success(), "{args:?} must be refused");
        let error: Value = serde_json::from_slice(&output.stderr)
            .or_else(|_| serde_json::from_slice(&output.stdout))
            .unwrap_or_else(|_| {
                panic!(
                    "{args:?} error JSON: {}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )
            });
        (
            error["code"].as_str().unwrap_or_default().to_string(),
            error["error"]
                .as_str()
                .or(error["message"].as_str())
                .unwrap_or_default()
                .to_string(),
        )
    }

    /// The comment bodies on `id` as bravo itself reads them.
    fn comments_on_bravo(&self, id: &str) -> Vec<String> {
        comments_in(&self.remote_runtime, id)
    }

    /// The comment bodies on `id` in host A's own store.
    fn comments_here(&self, id: &str) -> Vec<String> {
        comments_in(&self.local_runtime, id)
    }

    /// The remote commands dialed since the last call, then forget them.
    fn take_remote_argv(&self) -> Vec<String> {
        let log = self.fleet.routes.with_extension("argv");
        let lines = fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        fs::write(&log, "").expect("reset the argv log");
        lines
    }

    /// The raw host-qualified token for bravo's workspace, as federated
    /// discovery lists it.
    fn bravo_selector(&self) -> String {
        let shown = self.fleet.json(&["host", "show", "bravo", "--json"]);
        let workspace = shown["workspaces"]
            .as_array()
            .and_then(|workspaces| workspaces.iter().find(|ws| ws["name"] == "bravo-ws"))
            .unwrap_or_else(|| panic!("bravo lists bravo-ws: {shown}"));
        format!(
            "{}/{}",
            self.bravo.machine_id,
            workspace["id"].as_str().expect("workspace id")
        )
    }
}

/// A line-delimited MCP client over a spawned server's stdio.
struct StdioClient {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    lines: Receiver<String>,
    next_id: i64,
}

impl StdioClient {
    fn spawn(fleet: &Fleet, args: &[&str]) -> Self {
        let mut child = fleet
            .process(&fleet.local.home, &fleet.local_repo, args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn MCP server");
        let stdin = child.stdin.take().expect("server stdin");
        let stdout = child.stdout.take().expect("server stdout");
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            stdin,
            lines,
            next_id: 0,
        };
        client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "host-routing", "version": "0" },
            }),
        );
        client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        client
    }

    fn send(&mut self, message: &Value) {
        let mut line = message.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .expect("write to server");
        self.stdin.flush().expect("flush server stdin");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let line = self
                .lines
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|error| panic!("no answer to {method}: {error}"));
            let Ok(response) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if response["id"].as_i64() == Some(id) {
                return response;
            }
        }
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        response
            .get("result")
            .cloned()
            .unwrap_or_else(|| panic!("{name} returned no result: {response}"))
    }

    fn call_ok(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.call(name, arguments);
        assert_eq!(result["isError"], false, "{name} failed: {result}");
        result["structuredContent"].clone()
    }

    fn call_err(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.call(name, arguments);
        assert_eq!(result["isError"], true, "{name} succeeded: {result}");
        result["structuredContent"].clone()
    }
}

impl Drop for StdioClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse(stdout: &[u8], args: &[&str]) -> Value {
    serde_json::from_slice(stdout).unwrap_or_else(|error| {
        panic!(
            "{args:?} JSON: {error}: {}",
            String::from_utf8_lossy(stdout)
        )
    })
}

// Setup and state probes use the owning public runtime; the routed CLI/MCP
// calls below still exercise parsing, transport, output and refusals.
fn owner_runtime(home: &Path, repo: &Path) -> Run {
    orbit_cmd::test_support::open_resolved_roots(orbit_core::runtime::OrbitRuntimeRoots {
        global_root: home.join(".orbit"),
        shared_root: repo.join(".orbit"),
        local_root: repo.join(".orbit"),
    })
    .and_then(orbit_core::composition::Opening::into_run)
    .expect("registered fixture owner runtime")
}

fn add_task(runtime: &Run, title: &str) -> String {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.into(),
            complexity: TaskComplexity::Low,
            ..Default::default()
        },
    )
    .expect("fixture task")
    .id
    .to_string()
}

fn comments_in(runtime: &Run, id: &str) -> Vec<String> {
    task::get_task_comments(runtime.stored(), id)
        .expect("owning task comments")
        .into_iter()
        .map(|comment| comment.message)
        .collect()
}

fn task_show_projections_match_the_owning_host() {
    let routed = Routed::new();

    let remote = routed.remote_task.as_str();
    let selector = routed.bravo_selector();
    task::update_task_with_identity(
        &routed.remote_runtime,
        remote,
        TaskUpdateParams {
            comment: Some("a comment for the array projection".into()),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("owning runtime fixture comment");

    let local_json = |fields: &str| {
        let args = ["task", "show", remote, "--fields", fields, "--json"];
        let output = routed
            .fleet
            .orbit_in(&routed.bravo.home, &routed.bravo.repo(), &args)
            .output()
            .expect("spawn local task show on bravo");
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        parse(&output.stdout, &args)
    };
    let routes: &[&[&str]] = &[
        &[],
        &["--workspace", &selector],
        &["--host", "bravo", "--workspace", "bravo-ws"],
    ];
    let mut local_projections: std::collections::BTreeMap<&str, Value> =
        std::collections::BTreeMap::new();
    for fields in [
        "title",
        "comments",
        "readiness",
        "terminal",
        "title,comments,readiness,terminal",
    ] {
        let local = local_json(fields);
        match fields {
            "title" => assert_eq!(local, "held by bravo"),
            "comments" => assert!(!local.as_array().expect("comments array").is_empty()),
            "readiness" => {
                assert!(local["ready"].is_boolean(), "readiness: {local}");
                assert!(local["gaps"].is_array(), "readiness: {local}");
            }
            "terminal" => assert_eq!(local, json!({ "terminal": false })),
            _ => {
                let object = local.as_object().expect("multiple fields stay keyed");
                assert_eq!(object.len(), 4);
                for field in fields.split(',') {
                    let single = &local_projections[field];
                    let expected = if field == "terminal" {
                        &single[field]
                    } else {
                        single
                    };
                    assert_eq!(&object[field], expected);
                }
            }
        }
        // The task stays unchanged after its initial comment. Keep the actual
        // local CLI results for multi-field and human projection comparisons.
        local_projections.insert(fields, local.clone());
        let args = ["task", "show", remote, "--fields", fields, "--json"];
        assert_eq!(routed.json(&args), local, "{args:?}");
    }

    // All projection shapes cross the prefix route above. The other actual
    // selector spellings converge before the same renderer; compare every
    // field in one real payload on each, preserving destination/forwarding.
    for route in &routes[1..] {
        let args: Vec<_> = [
            "task",
            "show",
            remote,
            "--fields",
            "title,comments,readiness,terminal",
            "--json",
        ]
        .into_iter()
        .chain(route.iter().copied())
        .collect();
        assert_eq!(
            routed.json(&args),
            local_projections["title,comments,readiness,terminal"],
            "{args:?}"
        );
    }

    let readiness = &local_projections["readiness"];
    let args = ["task", "show", remote, "--fields", "readiness"];
    let output = routed.fleet.orbit_ok(&routed.fleet.local_repo, &args);
    let text = String::from_utf8(output.stdout).expect("human task show is UTF-8");
    let value = text
        .trim()
        .strip_prefix("readiness: ")
        .unwrap_or_else(|| panic!("readiness field line: {text}"));
    let shown: Value = serde_json::from_str(value).expect("full readiness object");
    assert_eq!(&shown, readiness, "{args:?}");
}

/// A run-blocked task with a recorded final-recovery decision. The decision
/// does not replace the workflow-failure block `next_step` reads.
fn block_with_final_recovery(runtime: &Run, repo: &Path, id: &str, run_id: &str) {
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            id,
            TaskAutomationUpdate {
                job_run_id: Some(run_id.into()),
                ..blocked_workflow_failure_update(
                    "task_pr_pipeline",
                    run_id,
                    Some("STEP_FAILED"),
                    Some("step `implement` completed with success=false"),
                )
            },
        )
        .unwrap();
    let task = task::get_task(runtime.stored(), id).unwrap();
    let observed = task::final_recovery_revision(runtime.stored(), &task).unwrap();
    let outcome = task::apply_final_recovery(
        runtime,
        &FinalRecoveryRequest {
            task_id: id.to_string(),
            run_id: run_id.to_string(),
            observed,
            repo_root: repo.to_path_buf(),
            base_ref: "main".into(),
            completion: FinalRecoveryCompletion::Review,
            requeue_bound: Default::default(),
        },
        Some(&json!({
            "decision": "escalate",
            "diagnosis": "the failure needs an operator",
            "human_action": "move the task back to backlog after fixing the cause",
        })),
    )
    .unwrap();
    assert_eq!(outcome, FinalRecoveryOutcome::Escalated { reason: None });
}

fn guidance_lines(id: &str, run_id: &str, at: &str) -> (String, String) {
    let formatted = crate::short_time::short_utc_str(at);
    (
        format!(
            "Next: move the task back to backlog with `orbit task update {id} --status backlog` to run it again"
        ),
        format!("Final Recovery: escalate (escalated) by run {run_id} at {formatted}"),
    )
}

/// Routed `orbit task show` text prints the same `Next:` and `Final Recovery:`
/// words as the local CLI, and its JSON carries both objects.
fn routed_task_show_prints_the_same_blocked_guidance() {
    let routed = Routed::new();
    let id = add_task(&routed.remote_runtime, "blocked on bravo");
    let run_id = "jrun-routed-guidance";
    block_with_final_recovery(&routed.remote_runtime, &routed.bravo.repo(), &id, run_id);
    let shown = routed.json(&["task", "show", &id, "--json"]);
    assert_eq!(shown["host"]["name"], "bravo");
    assert_eq!(
        shown["next_step"],
        json!({
            "run_id": run_id,
            "resume_command": null,
            "requeue_command": format!("orbit task update {id} --status backlog"),
            "requeue": {
                "tool": "orbit.task.update",
                "input": {"id": id, "status": "backlog"},
            },
        })
    );
    assert_eq!(shown["final_recovery"]["decision"], "escalate");
    assert_eq!(shown["final_recovery"]["outcome"], "escalated");
    assert_eq!(shown["final_recovery"]["run_id"], run_id);
    let output = routed
        .fleet
        .orbit_ok(&routed.fleet.local_repo, &["task", "show", &id]);
    let text = String::from_utf8(output.stdout).expect("routed task show is UTF-8");
    let (next_line, recovery_line) =
        guidance_lines(&id, run_id, shown["final_recovery"]["at"].as_str().unwrap());
    assert!(
        text.lines().any(|line| line == next_line),
        "routed show Next: line:\n{text}"
    );
    assert!(
        text.lines().any(|line| line == recovery_line),
        "routed show Final Recovery: line:\n{text}"
    );
}

/// A routed `task show` argv: `base` with the route's selector flags after it.
fn with_route<'a>(base: &[&'a str], route: &[&'a str]) -> Vec<&'a str> {
    base.iter().chain(route.iter()).copied().collect()
}

/// A terminal's output with the PTY's CRLF line endings folded to LF.
fn terminal_text(output: std::process::Output) -> String {
    String::from_utf8(output.stdout)
        .expect("terminal output is UTF-8")
        .replace("\r\n", "\n")
}

fn assert_fits(text: &str, columns: u16) {
    for line in text.lines() {
        assert!(
            line.chars().count() <= usize::from(columns),
            "{columns}-column terminal overflows: {line:?}\n{text}"
        );
    }
}

/// Routed `orbit task show` wraps its record and `--fields` prose to the
/// terminal width through each route spelling, keeping the criterion's
/// indent. Pipe, `--format plain` and `--json` output stay whole.
fn routed_task_show_prose_wraps_on_terminals_and_preserves_pipe_plain_and_json() {
    const FIRST_PARAGRAPH: &str = "The routed description is long enough to wrap on every checked terminal width, so each field has prose to fold.";
    const CRITERION: &str = "The routed criterion is one long sentence naming several observable outcomes, so it must wrap onto continuation lines at every width the command supports.";
    let routed = Routed::new();
    let id = task::add_task(
        &routed.remote_runtime,
        TaskAddParams {
            title: "Wrapped routed task show".into(),
            description: format!(
                "{FIRST_PARAGRAPH}\nA second paragraph keeps its own explicit line break."
            ),
            acceptance_criteria: vec![CRITERION.into()],
            complexity: TaskComplexity::Low,
            ..Default::default()
        },
    )
    .expect("fixture task")
    .id
    .to_string();
    let id = id.as_str();
    let selector = routed.bravo_selector();
    // The id's prefix alone, a host-qualified `--workspace`, and `--host`.
    let routes: [Vec<&str>; 3] = [
        Vec::new(),
        vec!["--workspace", selector.as_str()],
        vec!["--host", "bravo", "--workspace", "bravo-ws"],
    ];
    let fleet = &routed.fleet;
    let home = fleet.local.home.as_path();
    let cwd = fleet.local_repo.as_path();

    for route in &routes {
        let show = with_route(&["task", "show", id], route);
        let piped =
            String::from_utf8(fleet.orbit_ok(cwd, &show).stdout).expect("piped task show is UTF-8");
        assert!(
            piped
                .lines()
                .any(|line| line == format!("Description: {FIRST_PARAGRAPH}")),
            "{show:?} keeps the description whole in a pipe:\n{piped}"
        );
        assert!(
            piped.lines().any(|line| line == format!("  - {CRITERION}")),
            "{show:?} keeps the criterion whole in a pipe:\n{piped}"
        );
        let piped_words = piped.split_whitespace().collect::<Vec<_>>();
        for columns in [60, 80, 120] {
            let shown = terminal_text(fleet.orbit_on_terminal(home, cwd, &show, columns));
            assert_fits(&shown, columns);
            assert_eq!(
                shown.split_whitespace().collect::<Vec<_>>(),
                piped_words,
                "{show:?} at {columns} columns must keep every word, in order:\n{shown}"
            );
            assert!(
                shown.lines().count() > piped.lines().count(),
                "{show:?} at {columns} columns must wrap its prose:\n{shown}"
            );
            let lines = shown.lines().collect::<Vec<_>>();
            let item = lines
                .iter()
                .position(|line| line.starts_with("  - The routed criterion"))
                .unwrap_or_else(|| panic!("criterion item at {columns} columns:\n{shown}"));
            let wrapped = lines[item + 1..]
                .iter()
                .take_while(|line| line.starts_with(' '))
                .collect::<Vec<_>>();
            assert!(
                !wrapped.is_empty() && wrapped.iter().all(|line| line.starts_with("  ")),
                "the wrapped criterion keeps its two-space indent at {columns} columns:\n{shown}"
            );
        }
    }

    // The routes converge on one renderer, so the field, plain and JSON
    // shapes run once, on the prefix route.
    let route = &routes[0];
    let record = with_route(&["task", "show", id], route);
    let record_piped =
        String::from_utf8(fleet.orbit_ok(cwd, &record).stdout).expect("piped task show is UTF-8");
    let fields = with_route(
        &["task", "show", id, "--fields", "title,description"],
        route,
    );
    let fields_piped =
        String::from_utf8(fleet.orbit_ok(cwd, &fields).stdout).expect("piped --fields is UTF-8");
    let plain = with_route(&["task", "show", id, "--format", "plain"], route);
    let json = with_route(&["task", "show", id, "--json"], route);
    let expected_json = parse(&fleet.orbit_ok(cwd, &json).stdout, &json);
    for columns in [60, 80, 120] {
        let shown = terminal_text(fleet.orbit_on_terminal(home, cwd, &fields, columns));
        assert_fits(&shown, columns);
        assert_eq!(
            shown.split_whitespace().collect::<Vec<_>>(),
            fields_piped.split_whitespace().collect::<Vec<_>>(),
            "--fields at {columns} columns must keep every word, in order:\n{shown}"
        );
        assert!(
            shown.lines().count() > fields_piped.lines().count(),
            "--fields at {columns} columns must wrap its prose:\n{shown}"
        );

        let plain_shown = terminal_text(fleet.orbit_on_terminal(home, cwd, &plain, columns));
        assert_eq!(
            plain_shown, record_piped,
            "--format plain at {columns} columns must match the pipe"
        );

        let json_shown = fleet.orbit_on_terminal(home, cwd, &json, columns);
        assert_eq!(
            parse(&json_shown.stdout, &json),
            expected_json,
            "--json at {columns} columns"
        );
    }
}

fn cli_task_ids_route_to_the_host_their_prefix_names() {
    let routed = Routed::new();
    let remote = routed.remote_task.as_str();
    routed.take_remote_argv();

    let shown = routed.json(&["task", "show", remote, "--json"]);
    assert_eq!(shown["id"], remote);
    assert_eq!(shown["host"]["name"], "bravo", "B answered: {shown}");
    assert_eq!(shown["host"]["machine_id"], routed.bravo.machine_id);
    assert_eq!(
        shown["workspace"]["name"], "bravo-ws",
        "the answer reports B's workspace: {shown}"
    );

    let updated = routed.json(&[
        "task",
        "update",
        remote,
        "--comment",
        "routed from A",
        "--json",
    ]);
    assert_eq!(updated["host"]["name"], "bravo");
    assert!(
        routed
            .comments_on_bravo(remote)
            .contains(&"routed from A".to_string()),
        "the comment landed in B's store"
    );

    let tool = routed.json(&[
        "tool",
        "run",
        "orbit.task.show",
        "--input",
        &json!({ "id": remote }).to_string(),
    ]);
    assert_eq!(tool["id"], remote, "`tool run` routes the same way: {tool}");
    assert!(
        !routed.take_remote_argv().is_empty(),
        "the remote calls went over SSH"
    );

    let local = routed.json(&["task", "show", &routed.local_task, "--json"]);
    assert_eq!(local["id"], routed.local_task);
    assert!(local.get("host").is_none(), "a local id runs in-process");
    assert!(
        routed.take_remote_argv().is_empty(),
        "a local-prefix id opens no remote session"
    );

    let (code, message) = routed.refused(&["task", "show", "ZZ-1", "--json"]);
    assert_eq!(code, "unknown_task_prefix", "{message}");
    assert!(
        message.contains("ZZ"),
        "the refusal names the prefix: {message}"
    );
    assert!(
        routed.take_remote_argv().is_empty(),
        "an unregistered prefix dials no host"
    );

    routed.fleet.unroute("bravo");
    let (code, message) = routed.refused(&["task", "show", remote, "--json"]);
    assert_eq!(
        code, "owner_unreachable",
        "an unreachable owner is not a missing task: {message}"
    );
    assert!(
        message.contains("bravo"),
        "the refusal names the host: {message}"
    );
}

fn federated_mcp_routes_an_id_only_call_by_prefix() {
    let routed = Routed::new();
    let remote = routed.remote_task.as_str();
    let mut client = StdioClient::spawn(&routed.fleet, &["mcp", "serve", "--mode", "federated"]);

    let shown = client.call_ok("orbit_task_show", json!({ "id": remote }));
    assert_eq!(shown["id"], remote);
    assert_eq!(
        shown["workspace"]["name"], "bravo-ws",
        "an id-only federated read reaches B: {shown}"
    );
    client.call_ok(
        "orbit_task_update",
        json!({ "id": remote, "comment": "routed over federated MCP" }),
    );
    assert!(
        routed
            .comments_on_bravo(remote)
            .contains(&"routed over federated MCP".to_string()),
        "the federated write landed in B's store"
    );

    routed.take_remote_argv();
    let local = client.call_ok("orbit_task_show", json!({ "id": routed.local_task }));
    assert_eq!(local["id"], routed.local_task);
    assert!(
        routed.take_remote_argv().is_empty(),
        "a local-prefix id is served in-process"
    );

    let unknown = client.call_err("orbit_task_show", json!({ "id": "ZZ-1" }));
    assert_eq!(unknown["code"], "unknown_task_prefix", "{unknown}");
    drop(client);

    // A v1 server does not relay: it names the holder instead of reporting
    // the task missing.
    let mut v1 = StdioClient::spawn(&routed.fleet, &["mcp", "serve"]);
    routed.take_remote_argv();
    let refused = v1.call_err("orbit_task_show", json!({ "id": remote }));
    assert_eq!(refused["code"], "task_prefix_remote", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .is_some_and(|message| message.contains("bravo")),
        "the refusal names the holder: {refused}"
    );
    assert!(
        routed.take_remote_argv().is_empty(),
        "a v1 server dials nothing"
    );
}

fn a_routed_call_carries_the_callers_authority_and_no_more() {
    let routed = Routed::new();
    let remote = routed.remote_task.as_str();
    let reset = [
        "task",
        "review-reset",
        remote,
        "--lineage",
        "review:none",
        "--reason",
        "routed",
        "--json",
    ];
    routed.take_remote_argv();

    // An agent that also sets the operator override is still an agent: the
    // destination is asked for no operator session and refuses an
    // operator-only call as it refuses any agent's.
    let (code, message) = routed.refused_with(
        &reset,
        &[
            ("ORBIT_OPERATOR", "1"),
            // A canonical family: a non-canonical name logs an attribution
            // warning on stderr, which is not the refusal JSON this parses.
            ("ORBIT_AGENT_NAME", "codex"),
        ],
    );
    let dialed = routed.take_remote_argv();
    assert!(
        !dialed.is_empty() && dialed.iter().all(|line| !line.contains("--operator")),
        "an agent session never asks for operator authority: {dialed:?}"
    );
    assert!(
        ["capability_denied", "capability_refused"].contains(&code.as_str()),
        "B refuses the agent: {code}: {message}"
    );

    // The same call as an operator gets past authorization on B and fails
    // on the missing lineage instead.
    let (operator_code, operator_message) = routed.refused_with(&reset, &[("ORBIT_OPERATOR", "1")]);
    let dialed = routed.take_remote_argv();
    assert!(
        dialed.iter().any(|line| line.contains("--operator")),
        "an operator CLI is an operator on B: {dialed:?}"
    );
    assert!(
        !["capability_denied", "capability_refused"].contains(&operator_code.as_str()),
        "the operator gets past authorization on B: {operator_code}: {operator_message}"
    );
    assert_eq!(
        operator_code, "invalid_input",
        "the operator fails on lineage resolution on B: {operator_message}"
    );
    assert!(
        operator_message.contains("lineage"),
        "the operator refusal names the missing lineage (backend.rs review_reset no-ledger): {operator_message}"
    );
}

/// A shell holding no capability is refused `orbit attention` whatever scope it
/// names: a workspace, host or `--all` selector must not route around the
/// grant-only rule through the federated read.
fn a_shell_without_a_capability_reads_no_attention_through_a_selector() {
    let routed = Routed::new();
    let bravo = routed.bravo_selector();
    let cases: [&[&str]; 6] = [
        &["attention", "--json"],
        &["attention", "--workspace", "local-ws", "--json"],
        &["attention", "--workspace", &bravo, "--json"],
        &[
            "attention",
            "--host",
            "bravo",
            "--workspace",
            "bravo-ws",
            "--json",
        ],
        &["attention", "--all", "--json"],
        &["attention", "--host", "bravo", "--json"],
    ];
    for args in cases {
        let (code, message) = routed.refused(args);
        assert_eq!(code, "capability_denied", "{args:?}: {message}");
    }
    // An operator still reads across hosts.
    let output = routed
        .fleet
        .orbit_in(
            &routed.fleet.local.home,
            &routed.fleet.local_repo,
            &["attention", "--all", "--json"],
        )
        .env("ORBIT_OPERATOR", "1")
        .output()
        .expect("spawn orbit");
    assert!(
        output.status.success(),
        "an operator reads federated attention: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// All three attention surfaces retain rows and coverage across live and failed peers.
#[test]
fn attention_clients_cover_live_and_unavailable_hosts() {
    if crate::isolated_test::run_in_child(
        "host_routing::attention_clients_cover_live_and_unavailable_hosts",
    ) {
        return;
    }
    let routed = Routed::new();
    for (home, repo, title) in [
        (
            &routed.fleet.local.home,
            &routed.fleet.local_repo,
            "local attention fixture",
        ),
        (
            &routed.bravo.home,
            &routed.bravo.repo(),
            "remote attention fixture",
        ),
    ] {
        let output = routed
            .fleet
            .orbit_in(
                home,
                repo,
                &[
                    "notice", "post", "--kind", "warn", "--title", title, "--json",
                ],
            )
            .env("ORBIT_OPERATOR", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let (code, message) = routed.refused_with(
        &["attention", "--workspace", "ws_missing_candidate", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert!(
        message.contains("ws_missing_candidate"),
        "{code}: {message}"
    );
    let mut initial = StdioClient::spawn(
        &routed.fleet,
        &["mcp", "serve", "--mode", "federated", "--operator"],
    );
    initial.call_err(
        "orbit_attention",
        json!({"workspace": "ws_missing_candidate"}),
    );
    drop(initial);
    let hosts_path = routed.fleet.local.home.join(".orbit/hosts.toml");
    let mut hosts = fs::OpenOptions::new()
        .append(true)
        .open(hosts_path)
        .unwrap();
    writeln!(hosts, "\n[[hosts]]\nname = \"down\"").unwrap();
    writeln!(hosts, "machine_id = \"hm_downhost000001\"").unwrap();
    writeln!(hosts, "ssh = \"missing-host\"\ntask_prefix = \"DN\"").unwrap();
    let output = routed
        .fleet
        .orbit_in(
            &routed.fleet.local.home,
            &routed.fleet.local_repo,
            &["attention", "--all", "--json"],
        )
        .env("ORBIT_OPERATOR", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cli = parse(&output.stdout, &["attention", "--all", "--json"]);
    let mut mcp = StdioClient::spawn(
        &routed.fleet,
        &["mcp", "serve", "--mode", "federated", "--operator"],
    );
    let server = mcp.call_ok("orbit_attention", json!({"all": true}));
    let dashboard = crate::host_dashboard::Dashboard::start(&routed.fleet, true);
    let http = crate::host_dashboard::ok(dashboard.get("/api/attention?workspace=all"));
    for result in [&cli, &server, &http] {
        let hosts = result["hosts"].as_array().unwrap();
        for id in [&routed.fleet.local.machine_id, &routed.bravo.machine_id] {
            assert!(
                hosts
                    .iter()
                    .any(|host| host["machine_id"] == *id && host["reachability"] == "reachable"),
                "{result}"
            );
        }
        assert!(
            hosts
                .iter()
                .any(|host| host["machine_id"] == "hm_downhost000001"
                    && host["reachability"] != "reachable"),
            "{result}"
        );
        assert!(
            !result["degraded"].as_array().unwrap().is_empty(),
            "{result}"
        );
        assert!(result["cursor"]["next"].as_str().is_some(), "{result}");
        for title in ["local attention fixture", "remote attention fixture"] {
            assert!(
                result["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| { item["reason"] == title }),
                "{result}"
            );
        }
    }
    for item in http["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "notice_open")
    {
        assert_eq!(item["next"]["writes"], false, "{item}");
        assert_eq!(item["next"]["also"][0]["writes"], true, "{item}");
    }
    let cursor = cli["cursor"]["next"].as_str().unwrap();
    let delta = routed
        .fleet
        .orbit_in(
            &routed.fleet.local.home,
            &routed.fleet.local_repo,
            &["attention", "--all", "--since", cursor, "--json"],
        )
        .env("ORBIT_OPERATOR", "1")
        .output()
        .unwrap();
    assert!(
        delta.status.success(),
        "{}",
        String::from_utf8_lossy(&delta.stderr)
    );
    let delta = parse(&delta.stdout, &["attention", "--all", "--since"]);
    assert!(delta["items"].as_array().unwrap().is_empty(), "{delta}");
    let delta = mcp.call_ok(
        "orbit_attention",
        json!({"all": true, "since": server["cursor"]["next"]}),
    );
    assert!(delta["items"].as_array().unwrap().is_empty(), "{delta}");
}

fn a_write_through_a_mirror_selector_is_refused_by_that_hosts_sole_writer_rule() {
    let routed = Routed::new();
    // B keeps a replica checkout of A's workspace: a mirror of A's tasks.
    let mirror = routed.bravo.home.join("mirror-of-a");
    git_repo::init(&mirror);
    let init = routed
        .fleet
        .orbit_in(
            &routed.bravo.home,
            &mirror,
            &[
                "workspace",
                "init",
                "--name",
                "a-mirror",
                "--role",
                "replica",
                "--owner",
                &routed.fleet.local.machine_id,
            ],
        )
        .output()
        .expect("spawn orbit");
    assert!(
        init.status.success(),
        "replica init on B: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let local = routed.local_task.as_str();
    let (code, message) = routed.refused(&[
        "task",
        "update",
        local,
        "--host",
        "bravo",
        "--workspace",
        "a-mirror",
        "--comment",
        "written on a mirror",
        "--json",
    ]);
    // The route refuses on the capability classes B advertises for its
    // replica checkout, before any write is delivered.
    assert_eq!(code, "capability_refused", "B's replica refuses: {message}");
    assert!(
        message.contains("control_plane"),
        "the refusal is the replica's write class: {message}"
    );
    // And B's own store refuses the same write when it is handed one.
    let direct = routed
        .fleet
        .orbit_in(
            &routed.bravo.home,
            &mirror,
            &[
                "task",
                "update",
                local,
                "--workspace",
                "a-mirror",
                "--comment",
                "x",
                "--json",
            ],
        )
        .output()
        .expect("spawn orbit");
    assert!(!direct.status.success(), "B refuses a write on its mirror");
    let refusal: Value = serde_json::from_slice(&direct.stderr)
        .or_else(|_| serde_json::from_slice(&direct.stdout))
        .expect("refusal JSON");
    assert_eq!(refusal["code"], "capability_refused", "{refusal}");
    assert!(
        refusal["error"]
            .as_str()
            .is_some_and(|error| error.contains(&routed.fleet.local.machine_id)),
        "B names the task's writer, this host: {refusal}"
    );
    assert!(
        !routed
            .comments_here(local)
            .contains(&"written on a mirror".to_string()),
        "nothing reached the owner's copy"
    );
}

fn local_task_commands_refuse_remote_selection_without_delivering_or_mutating() {
    let routed = Routed::new();
    let selector = routed.bravo_selector();
    let local_before = task::list_tasks(routed.local_runtime.stored()).expect("local tasks");
    let remote_before = task::list_tasks(routed.remote_runtime.stored()).expect("remote tasks");
    assert!(local_before.iter().any(|task| task.id == routed.local_task));
    assert!(
        remote_before
            .iter()
            .any(|task| task.id == routed.remote_task)
    );
    routed.take_remote_argv();

    for command in [
        vec!["task", "list"],
        vec![
            "task",
            "add",
            "--title",
            "must not be created",
            "--complexity",
            "low",
        ],
    ] {
        for host_flag in [vec!["--host", "bravo"], vec!["--host=bravo"]] {
            let mut args = command.clone();
            args.extend(host_flag);
            args.extend(["--workspace", "bravo-ws", "--json"]);
            let (code, message) = routed.refused(&args);
            assert_eq!(code, "usage_error", "{args:?}: {message}");
            assert!(message.contains("--host"), "the refusal names the flag");
            let mut expected = vec!["orbit"];
            expected.extend(command.iter().copied());
            expected.extend(["--workspace", "bravo-ws", "--json"]);
            assert_eq!(
                ssh_hint_remote_argv(&message),
                expected,
                "the refusal gives the original command on the registered host: {message}"
            );
        }

        let mut args = command;
        args.extend(["--workspace", &selector, "--json"]);
        let (code, message) = routed.refused(&args);
        assert_eq!(code, "invalid_input", "{args:?}: {message}");
        assert!(
            message.contains("--workspace"),
            "the refusal names the selector flag"
        );
        assert!(
            message.contains("--host"),
            "the refusal explains the host restriction"
        );
        assert!(
            message.contains("orbit tool run"),
            "the refusal names the supported remote surface: {message}"
        );
    }

    assert!(
        routed.take_remote_argv().is_empty(),
        "refused local commands never contact the remote host"
    );
    assert_eq!(
        task::list_tasks(routed.local_runtime.stored()).expect("local tasks"),
        local_before,
        "refused commands leave the local tasks unchanged"
    );
    assert_eq!(
        task::list_tasks(routed.remote_runtime.stored()).expect("remote tasks"),
        remote_before,
        "refused commands leave the remote tasks unchanged"
    );
}

/// The backtick-quoted commands a refusal message offers, in order.
fn hinted_commands(message: &str) -> Vec<String> {
    message
        .split('`')
        .skip(1)
        .step_by(2)
        .map(ToOwned::to_owned)
        .collect()
}

fn routed_task_update_refusals_offer_a_command_that_works() {
    let routed = Routed::new();
    let id = routed.remote_task.as_str();
    let selector = routed.bravo_selector();
    let before = task::get_task(routed.remote_runtime.stored(), id).unwrap();
    for route in [
        vec!["--workspace", selector.as_str()],
        vec!["--host", "bravo", "--workspace", "bravo-ws"],
    ] {
        routed.take_remote_argv();
        let mut args = vec!["task", "update", id, "--pr-status", "aproved", "--json"];
        args.extend(route);
        let (code, message) = routed.refused(&args);
        assert_eq!(code, "invalid_input", "{message}");
        assert!(message.contains("unknown PR status 'aproved'"), "{message}");
        assert_eq!(
            task::get_task(routed.remote_runtime.stored(), id).unwrap(),
            before
        );
        // The qualified selector needs no discovery call. Starting an MCP
        // session here proves the CLI did not refuse the typo before routing.
        assert!(
            routed
                .take_remote_argv()
                .iter()
                .any(|arg| arg.contains("mcp")),
            "unknown statuses must reach the destination's core validation"
        );
    }
    for value in [
        "approve",
        "approved",
        "request-changes",
        "request_changes",
        "changes-requested",
        "changes_requested",
        " APPROVED ",
        " ApPrOvEd ",
        " ReQuEsT-ChAnGeS ",
        "",
        "   ",
    ] {
        if value.trim().is_empty() {
            routed.json(&[
                "task",
                "update",
                id,
                "--host",
                "bravo",
                "--workspace",
                "bravo-ws",
                "--pr-status",
                "approve",
                "--json",
            ]);
        }
        routed.json(&[
            "task",
            "update",
            id,
            "--host",
            "bravo",
            "--workspace",
            "bravo-ws",
            "--pr-status",
            value,
            "--json",
        ]);
        let expected = (!value.trim().is_empty()).then(|| value.trim().to_string());
        assert_eq!(
            task::get_task(routed.remote_runtime.stored(), id)
                .unwrap()
                .pr_status,
            expected,
            "{value:?}"
        );
    }
    let bravo_before = routed.comments_on_bravo(id);
    routed.take_remote_argv();
    let ssh_argv = |hint: &str| {
        let words = posix_shell_split(hint);
        assert_eq!(&words[..2], &["ssh", "bravo"], "{hint}");
        posix_shell_split(&words[2..].join(" "))
    };

    // `--artifact` is not an `orbit.task.update` field; the routed command is
    // `orbit task artifact put`, one per artifact path.
    let (code, message) = routed.refused(&[
        "task",
        "update",
        id,
        "--artifact",
        "notes.md=a=b",
        "--artifact",
        "dir/two words.md=x",
        "--json",
    ]);
    assert_eq!(code, "invalid_input", "{message}");
    let puts = hinted_commands(&message)
        .iter()
        // The placeholder is for the caller to fill in; make it one shell word.
        .map(|hint| posix_shell_split(&hint.replace("<source-file>", "SRC")))
        .collect::<Vec<_>>();
    assert_eq!(
        puts,
        vec![
            vec![
                "orbit", "task", "artifact", "put", id, "SRC", "--path", "notes.md"
            ],
            vec![
                "orbit",
                "task",
                "artifact",
                "put",
                id,
                "SRC",
                "--path",
                "dir/two words.md"
            ],
        ],
        "each artifact gets its routed put: {message}"
    );

    // `--approve` is a human lifecycle action on the owning host.
    let (code, message) = routed.refused(&["task", "update", id, "--approve", "--json"]);
    assert_eq!(code, "invalid_input", "{message}");
    let hints = hinted_commands(&message);
    assert_eq!(hints.len(), 1, "{message}");
    assert_eq!(
        ssh_argv(&hints[0]),
        ["orbit", "task", "update", id, "--approve"],
        "{message}"
    );
    let (_, message) = routed.refused(&[
        "task",
        "update",
        id,
        "--approve",
        "--note",
        "ok by me",
        "--json",
    ]);
    assert_eq!(
        ssh_argv(&hinted_commands(&message)[0]),
        [
            "orbit",
            "task",
            "update",
            id,
            "--approve",
            "--note",
            "ok by me"
        ],
        "the note survives both shells: {message}"
    );

    // `--force` and `--discard-candidate` keep the ssh remedy.
    for flag in [
        vec!["--status", "backlog", "--force"],
        vec!["--discard-candidate"],
    ] {
        let mut args = vec!["task", "update", id];
        args.extend(&flag);
        args.push("--json");
        let (code, message) = routed.refused(&args);
        assert_eq!(code, "invalid_input", "{args:?}: {message}");
        let hints = hinted_commands(&message);
        assert_eq!(hints.len(), 1, "{message}");
        assert_eq!(
            ssh_argv(&hints[0]),
            ["orbit", "task", "update", id, "…"],
            "{message}"
        );
    }

    assert!(
        routed.take_remote_argv().is_empty(),
        "refused updates never contact the owning host"
    );
    assert_eq!(
        routed.comments_on_bravo(id),
        bravo_before,
        "refused updates write nothing on the owning host"
    );
}

fn host_flag_resolves_to_the_selector_that_host_lists() {
    let routed = Routed::new();
    let remote = routed.remote_task.as_str();
    let selector = routed.bravo_selector();

    let by_host = routed.json(&[
        "task",
        "show",
        remote,
        "--host",
        "bravo",
        "--workspace",
        "bravo-ws",
        "--json",
    ]);
    let by_selector = routed.json(&["task", "show", remote, "--workspace", &selector, "--json"]);
    assert_eq!(by_host, by_selector, "`--host` is the raw selector");
    assert_eq!(by_host["workspace"]["name"], "bravo-ws");

    let list_input = |workspace: &str| json!({ "workspace": workspace }).to_string();
    let by_host = routed.json(&[
        "tool",
        "run",
        "orbit.task.list",
        "--host",
        &routed.bravo.machine_id,
        "--input",
        &list_input("bravo-ws"),
    ]);
    let by_selector = routed.json(&[
        "tool",
        "run",
        "orbit.task.list",
        "--input",
        &list_input(&selector),
    ]);
    assert_eq!(
        by_host, by_selector,
        "a host's machine id resolves the same way"
    );

    // `--pull` resolves to the same selector, so both forms meet the same
    // pull admission on this (non-replica) checkout.
    let pull = |args: &[&str]| {
        let output = routed.fleet.orbit(&routed.fleet.local_repo, args);
        assert!(
            !output.status.success(),
            "{args:?}: this checkout is no replica"
        );
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    assert_eq!(
        pull(&["run", "auto", "--pull", "bravo-ws", "--host", "bravo"]),
        pull(&["run", "auto", "--pull", &selector]),
        "`--pull <ws> --host` meets the raw selector's admission"
    );

    routed.take_remote_argv();
    let (code, _) = routed.refused(&[
        "task",
        "update",
        remote,
        "--host",
        "nowhere",
        "--workspace",
        "bravo-ws",
        "--comment",
        "never",
        "--json",
    ]);
    assert_eq!(code, "unknown_host");
    assert!(
        routed.take_remote_argv().is_empty(),
        "an unknown host dials nothing"
    );

    let (code, message) = routed.refused(&[
        "task",
        "update",
        remote,
        "--host",
        "bravo",
        "--workspace",
        "no-such-ws",
        "--comment",
        "never",
        "--json",
    ]);
    assert_eq!(code, "stale_route", "{message}");
    assert!(
        message.contains("bravo-ws"),
        "the refusal lists what the host does list: {message}"
    );
    assert!(
        !routed
            .comments_on_bravo(remote)
            .contains(&"never".to_string()),
        "a refused resolution delivers nothing"
    );

    let (code, message) = routed.refused(&["run", "auto", "--pull", "bravo-ws", "--json"]);
    assert!(
        message.contains("--host"),
        "a bare `--pull` workspace asks for its host: {code}: {message}"
    );

    let output = routed.fleet.orbit(
        &routed.fleet.local_repo,
        &["workspace", "list", "--host", "bravo"],
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "a host-local command takes no --host"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ssh bravo orbit workspace list"),
        "the usage error says where to run it: {stderr}"
    );

    routed.fleet.unroute("bravo");
    let (code, message) = routed.refused(&[
        "task",
        "show",
        remote,
        "--host",
        "bravo",
        "--workspace",
        "bravo-ws",
        "--json",
    ]);
    assert_eq!(code, "unreachable_destination", "{message}");
}

/// Parse a command string using POSIX shell word splitting and quote removal.
fn posix_shell_split(command: &str) -> Vec<String> {
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg("eval \"set -- $1\"; for arg in \"$@\"; do printf '%s\\0' \"$arg\"; done")
        .arg("sh")
        .arg(command)
        .output()
        .expect("run sh to split words");
    assert!(output.status.success(), "sh split failed: {output:?}");
    let slice = output
        .stdout
        .strip_suffix(&[0])
        .expect("shell emits NUL-terminated words");
    slice
        .split(|&b| b == 0)
        .map(|chunk| String::from_utf8(chunk.to_vec()).expect("argv is UTF-8"))
        .collect()
}

fn ssh_hint_remote_argv(message: &str) -> Vec<String> {
    let hint_prefix = "run it on that host: `";
    let start = message
        .find(hint_prefix)
        .expect("error contains host suggestion")
        + hint_prefix.len();
    let end = message[start..]
        .rfind('`')
        .expect("closing backtick for suggestion")
        + start;
    let local_words = posix_shell_split(&message[start..end]);
    assert_eq!(&local_words[..2], &["ssh", "bravo"]);
    // SSH joins the local command arguments with spaces before the remote
    // login shell parses them. Both shell boundaries must preserve the argv.
    posix_shell_split(&local_words[2..].join(" "))
}

/// [ORB-17784] A routed `task artifact get --out` writes the bytes the holder
/// stores, text or binary, and reports the same document as the holder's own
/// export, stamped with the answering host. Without `--out` the routed view
/// still prints only text and sends any other payload to the holding host.
fn routed_artifact_export_writes_the_same_bytes_as_the_holders_export() {
    let routed = Routed::new();
    let remote = routed.remote_task.as_str();
    let png: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0";
    let cases: [(&str, &str, &[u8]); 3] = [
        ("notes/readme.txt", "text/plain", "h\u{e9}llo\n".as_bytes()),
        ("shots/pixel.png", "image/png", png),
        (
            "blobs/data.bin",
            "application/octet-stream",
            &[0x00, 0x9f, 0x92, 0x96, 0xff],
        ),
    ];
    task::update_task_with_identity(
        &routed.remote_runtime,
        remote,
        TaskUpdateParams {
            upsert_artifacts: cases
                .iter()
                .map(|(path, media_type, content)| TaskArtifact {
                    path: (*path).into(),
                    media_type: (*media_type).into(),
                    content: content.to_vec(),
                    created_by: None,
                })
                .collect(),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("owning runtime fixture artifacts");
    let exports = routed.fleet.temp.path().join("exports");
    fs::create_dir_all(&exports).expect("export directory");
    let without = |mut doc: Value, keys: &[&str]| {
        for key in keys {
            doc.as_object_mut().expect("artifact document").remove(*key);
        }
        doc
    };

    for (index, (path, _, content)) in cases.iter().enumerate() {
        let held = exports.join(format!("held-{index}"));
        let args = [
            "task",
            "artifact",
            "get",
            remote,
            path,
            "--out",
            held.to_str().expect("export path"),
            "--json",
        ];
        let output = routed
            .fleet
            .orbit_in(&routed.bravo.home, &routed.bravo.repo(), &args)
            .output()
            .expect("spawn the holder's own artifact export");
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let local = parse(&output.stdout, &args);

        let out = exports.join(format!("routed-{index}"));
        let out_path = out.to_str().expect("export path");
        let args = [
            "task", "artifact", "get", remote, path, "--out", out_path, "--json",
        ];
        let doc = routed.json(&args);
        assert_eq!(
            fs::read(&out).expect("routed export"),
            *content,
            "{path}: a routed --out writes the stored bytes"
        );
        assert_eq!(fs::read(&held).expect("holder export"), *content, "{path}");
        assert_eq!(doc["size"], content.len(), "{path}: the stored size: {doc}");
        assert_eq!(doc["written_to"], out_path, "{path}");
        assert_eq!(doc["host"]["name"], "bravo", "{path}: {doc}");
        assert_eq!(doc["host"]["machine_id"], routed.bravo.machine_id);
        assert_eq!(
            without(doc, &["host", "written_to"]),
            without(local, &["written_to"]),
            "{path}: the routed export reports the holder's document"
        );

        let human = routed.fleet.orbit_ok(
            &routed.fleet.local_repo,
            &["task", "artifact", "get", remote, path, "--out", out_path],
        );
        assert_eq!(
            String::from_utf8_lossy(&human.stdout).trim(),
            format!(
                "Wrote {} bytes of '{path}' from host 'bravo' to {out_path}",
                content.len()
            ),
            "{path}"
        );
    }

    let text = ["task", "artifact", "get", remote, "notes/readme.txt"];
    let printed = routed.fleet.orbit_ok(&routed.fleet.local_repo, &text);
    assert_eq!(printed.stdout, cases[0].2, "routed text prints as stored");
    let doc = routed.json(&[&text[..], &["--json"]].concat());
    assert_eq!(
        doc["size"],
        cases[0].2.len(),
        "text size is the stored size"
    );
    assert_eq!(doc["presentation"], "text");
    assert_eq!(doc["written_to"], Value::Null);

    for (path, _, _) in &cases[1..] {
        let (code, message) = routed.refused(&["task", "artifact", "get", remote, path, "--json"]);
        assert_eq!(code, "invalid_input", "{path}: {message}");
        assert!(
            message.contains("is not text; read it on host 'bravo'")
                && message.contains("--out <FILE>"),
            "{path}: without --out a binary read names the holding host: {message}"
        );
        let local = routed
            .fleet
            .orbit_in(
                &routed.bravo.home,
                &routed.bravo.repo(),
                &["task", "artifact", "get", remote, path],
            )
            .output()
            .expect("spawn the holder's own artifact read");
        let stderr = String::from_utf8_lossy(&local.stderr);
        assert!(
            !local.status.success() && stderr.contains("re-run with --out <FILE>"),
            "{path}: the holder's own read names --out: {stderr}"
        );
    }
}

fn host_ssh_command_hint_quotes_metacharacters_and_roundtrips_posix_argv() {
    let routed = Routed::new();
    let marker = routed.fleet.temp.path().join("injected_marker");
    let titles = [
        format!("fix Daniel's build; touch {}", marker.display()),
        format!("fix the build; touch {}", marker.display()),
        format!(
            "literal $HOME $(touch {}) `touch {}` * \"quoted\"",
            marker.display(),
            marker.display()
        ),
        "".to_string(),
        "~/build # comment".to_string(),
        "修复 build".to_string(),
    ];

    for title in titles {
        let output = routed.fleet.orbit(
            &routed.fleet.local_repo,
            &[
                "task",
                "add",
                "--title",
                &title,
                "--complexity",
                "low",
                "--host",
                "bravo",
            ],
        );
        assert_eq!(
            output.status.code(),
            Some(2),
            "a host-local command takes no --host"
        );
        assert!(
            !marker.exists(),
            "shell metacharacters must not execute when constructing the command"
        );

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            ssh_hint_remote_argv(&stderr),
            &[
                "orbit",
                "task",
                "add",
                "--title",
                &title,
                "--complexity",
                "low"
            ],
            "hint round-trips through POSIX shell word splitting to the original argv"
        );
        assert!(
            !marker.exists(),
            "evaluating the hint through a POSIX shell must not execute embedded metacharacters"
        );
    }
}

fn routed_tool_run_carries_the_declared_model_to_the_owner() {
    let routed = Routed::new();
    let selector = routed.bravo_selector();
    // Run a routed `orbit.task.add` on host A addressed to bravo and return
    // `(answer, remote argv)`. `parse` needs the argv slice, so keep it owned.
    let run_add = |title: &str, extra: &[&str], env: &[(&str, &str)]| -> (Value, Vec<String>) {
        let input =
            json!({ "workspace": selector, "title": title, "description": "routed model regression", "complexity": "low" }).to_string();
        let mut args: Vec<String> = vec![
            "tool".into(),
            "run".into(),
            "orbit.task.add".into(),
            "--input".into(),
            input,
        ];
        args.extend(extra.iter().map(|arg| arg.to_string()));
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        routed.take_remote_argv();
        let mut command = routed.fleet.orbit_in(
            &routed.fleet.local.home,
            &routed.fleet.local_repo,
            &arg_refs,
        );
        for (name, value) in env {
            command.env(name, value);
        }
        let output = command.output().expect("spawn routed tool run");
        assert!(
            output.status.success(),
            "{arg_refs:?} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        (parse(&output.stdout, &arg_refs), routed.take_remote_argv())
    };
    let owner_task = |added: &Value| {
        let id = added["id"].as_str().expect("routed task id");
        task::get_task(routed.remote_runtime.stored(), id).expect("task on the owning host")
    };

    // Flag: the same attribution the owner records for a local `--model`.
    let (added, dialed) = run_add(
        "routed model flag",
        &["--model", "claude-fable-5-2"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert!(
        dialed.iter().all(|line| !line.contains("--operator")),
        "a call declaring a model never asks for operator authority: {dialed:?}"
    );
    let task = owner_task(&added);
    assert_eq!(task.created_by.as_deref(), Some("claude"), "{added}");
    assert_eq!(
        task.created_by_model.as_deref(),
        Some("claude-fable-5-2"),
        "{added}"
    );

    // The owner receives the launcher's native session metadata over SSH.
    // New records carry no automatic room or seat: only provider, session,
    // and model attribution crosses the route.
    let session_id = "native-session-on-launching-host";
    let (added, _) = run_add(
        "routed model env",
        &[],
        &[
            ("ORBIT_AGENT_MODEL", "claude-fable-5-2"),
            ("CLAUDE_CODE_SESSION_ID", session_id),
        ],
    );
    let task = owner_task(&added);
    assert_eq!(task.created_by.as_deref(), Some("claude"), "{added}");
    assert_eq!(
        task.created_by_model.as_deref(),
        Some("claude-fable-5-2"),
        "{added}"
    );
    let shown = routed.json(&["task", "show", &task.id, "--json"]);
    assert_eq!(shown["actor"]["session_id"], session_id);
    assert!(shown["actor"].get("formation_room").is_none());
    assert!(shown["actor"].get("seat").is_none());
    assert_eq!(shown["actor"]["provider"], "anthropic");

    // An input `model` keeps its precedence over the flag: only it is sent.
    let input_model = json!({
        "workspace": selector,
        "title": "routed input model",
        "description": "routed model regression",
        "complexity": "low",
        "model": "claude-opus-5-5",
    })
    .to_string();
    let (added, _) = {
        let args = [
            "tool",
            "run",
            "orbit.task.add",
            "--model",
            "gpt-5.6-terra",
            "--input",
            &input_model,
        ];
        let output = routed
            .fleet
            .orbit_in(&routed.fleet.local.home, &routed.fleet.local_repo, &args)
            .output()
            .expect("spawn routed tool run");
        assert!(
            output.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        (parse(&output.stdout, &args), routed.take_remote_argv())
    };
    let task = owner_task(&added);
    assert_eq!(task.created_by.as_deref(), Some("claude"), "{added}");
    assert_eq!(
        task.created_by_model.as_deref(),
        Some("claude-opus-5-5"),
        "{added}"
    );

    // No declared model: today's operator routing is unchanged.
    let (added, dialed) = run_add("routed no model", &[], &[("ORBIT_OPERATOR", "1")]);
    assert!(
        dialed.iter().any(|line| line.contains("--operator")),
        "a call declaring no model keeps operator authority: {dialed:?}"
    );
    let task = owner_task(&added);
    assert_eq!(task.created_by_model, None, "{added}");
    assert_ne!(task.created_by.as_deref(), Some("claude"), "{added}");
}

fn routed_status_notes_use_owner_validation() {
    let routed = Routed::new();
    let id = &routed.remote_task;
    let token = format!("ghp_{}", "a".repeat(36));
    let note = format!("GITHUB_TOKEN={token}");
    routed.json(&[
        "task",
        "update",
        id,
        "--host",
        "bravo",
        "--workspace",
        "bravo-ws",
        "--status",
        "blocked",
        "--note",
        &note,
        "--json",
    ]);
    let history = task::get_task_history(routed.remote_runtime.stored(), id).unwrap();
    assert!(
        history
            .iter()
            .any(|event| event.note.as_deref() == Some("GITHUB_TOKEN=[REDACTED_SECRET]"))
    );
    for args in [
        vec![
            "task",
            "update",
            id,
            "--host",
            "bravo",
            "--workspace",
            "bravo-ws",
            "--note",
            "orphan",
            "--json",
        ],
        vec![
            "task",
            "update",
            id,
            "--host",
            "bravo",
            "--workspace",
            "bravo-ws",
            "--status",
            "blocked",
            "--note",
            "orphan",
            "--json",
        ],
    ] {
        let (_, message) = routed.refused(&args);
        assert!(
            message.contains(
                "`note` requires a status change; use `comment` for free-form discussion"
            ),
            "{message}"
        );
    }
}

#[test]
fn host_routing_contracts_0() {
    if crate::isolated_test::run_in_child("host_routing::host_routing_contracts_0") {
        return;
    }
    for (name, check) in [
        (
            "task_show_projections_match_the_owning_host",
            task_show_projections_match_the_owning_host as fn(),
        ),
        (
            "cli_task_ids_route_to_the_host_their_prefix_names",
            cli_task_ids_route_to_the_host_their_prefix_names as fn(),
        ),
        (
            "federated_mcp_routes_an_id_only_call_by_prefix",
            federated_mcp_routes_an_id_only_call_by_prefix as fn(),
        ),
        (
            "a_routed_call_carries_the_callers_authority_and_no_more",
            a_routed_call_carries_the_callers_authority_and_no_more as fn(),
        ),
        (
            "routed_task_show_prints_the_same_blocked_guidance",
            routed_task_show_prints_the_same_blocked_guidance as fn(),
        ),
        (
            "routed_task_show_prose_wraps_on_terminals_and_preserves_pipe_plain_and_json",
            routed_task_show_prose_wraps_on_terminals_and_preserves_pipe_plain_and_json as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}

#[test]
fn host_routing_contracts_1() {
    if crate::isolated_test::run_in_child("host_routing::host_routing_contracts_1") {
        return;
    }
    for (name, check) in [
        (
            "a_write_through_a_mirror_selector_is_refused_by_that_hosts_sole_writer_rule",
            a_write_through_a_mirror_selector_is_refused_by_that_hosts_sole_writer_rule as fn(),
        ),
        (
            "local_task_commands_refuse_remote_selection_without_delivering_or_mutating",
            local_task_commands_refuse_remote_selection_without_delivering_or_mutating as fn(),
        ),
        (
            "routed_status_notes_use_owner_validation",
            routed_status_notes_use_owner_validation as fn(),
        ),
        (
            "routed_task_update_refusals_offer_a_command_that_works",
            routed_task_update_refusals_offer_a_command_that_works as fn(),
        ),
        (
            "host_flag_resolves_to_the_selector_that_host_lists",
            host_flag_resolves_to_the_selector_that_host_lists as fn(),
        ),
        (
            "a_shell_without_a_capability_reads_no_attention_through_a_selector",
            a_shell_without_a_capability_reads_no_attention_through_a_selector as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}

#[test]
fn host_routing_contracts_2() {
    if crate::isolated_test::run_in_child("host_routing::host_routing_contracts_2") {
        return;
    }
    for (name, check) in [
        (
            "host_ssh_command_hint_quotes_metacharacters_and_roundtrips_posix_argv",
            host_ssh_command_hint_quotes_metacharacters_and_roundtrips_posix_argv as fn(),
        ),
        (
            "routed_artifact_export_writes_the_same_bytes_as_the_holders_export",
            routed_artifact_export_writes_the_same_bytes_as_the_holders_export as fn(),
        ),
        (
            "routed_tool_run_carries_the_declared_model_to_the_owner",
            routed_tool_run_carries_the_declared_model_to_the_owner as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}

#[test]
fn routed_artifact_put_preserves_disabled_cycle_write_sidecars() {
    if crate::isolated_test::run_in_child(
        "host_routing::routed_artifact_put_preserves_disabled_cycle_write_sidecars",
    ) {
        return;
    }
    let routed = Routed::new();
    let routine_path = routed
        .bravo
        .repo()
        .join(".orbit/routines/resident_cycle.yaml");
    fs::create_dir_all(routine_path.parent().unwrap()).unwrap();
    fs::write(routine_path,
        "schemaVersion: 1\nname: artifact-cycle\nenabled: false\ntrigger:\n  cron: '0 * * * *'\ntarget: job:resident_cycle_pipeline\n",
    ).unwrap();
    task::update_task_as_human(
        &routed.remote_runtime,
        &routed.remote_task,
        TaskUpdateParams {
            tags: Some(vec!["resident".into()]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let source = routed.bravo.repo().join(".orbit/tmp/mandate.json");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(
        &source,
        json!({
            "schema": "resident.mandate/v1",
            "goal": "Keep remote attachment warnings visible",
            "exit_criteria": ["The warning reaches the caller"],
            "workspaces": ["bravo-ws"],
            "crew": "sol",
            "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
        })
        .to_string(),
    )
    .unwrap();
    let database = orbit_config::resolved_audit_db_path(
        &orbit_common::Env::capture(),
        &orbit_config::ConfigRoots::new(
            routed.bravo.home.join(".orbit"),
            routed.bravo.repo().join(".orbit"),
        ),
    )
    .unwrap();
    rusqlite::Connection::open(database)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER injected_tool_audit_failure BEFORE INSERT ON audit_events
         WHEN NEW.command = 'tool' AND NEW.tool_name = 'orbit.task.artifact.put'
         BEGIN SELECT RAISE(ABORT, 'injected audit write failure'); END;",
        )
        .unwrap();
    let input = json!({
        "action": "put",
        "id": routed.remote_task,
        "workspace": "bravo-ws",
        "path": "resident/mandate.json",
        "source_path": source,
        "model": "codex",
    })
    .to_string();
    for flags in [vec!["--full"], vec![], vec!["--fields", "id"]] {
        let mut args = vec![
            "tool",
            "run",
            "orbit.task.artifact",
            "--host",
            "bravo",
            "--input",
            &input,
        ];
        args.extend(&flags);
        let result = routed.json(&args);
        assert_eq!(result["id"], routed.remote_task, "{result}");
        assert_eq!(
            result["audit_warning"]["code"], "audit_row_unpersisted",
            "{result}"
        );
        if flags.first() == Some(&"--fields") {
            assert_eq!(
                result.as_object().unwrap().len(),
                2,
                "explicit fields stay filtered: {result}"
            );
        } else {
            assert_eq!(result["status"], "in-progress", "{result}");
            assert_eq!(result["cycle_routine_disabled"], true, "{result}");
            assert!(result["cycle_routine_name"].as_str().is_some(), "{result}");
            assert!(result["warning"].as_str().is_some(), "{result}");
            assert!(
                !result["warnings"].as_array().unwrap().is_empty(),
                "{result}"
            );
            assert_eq!(result["redactions_applied"], false, "{result}");
            assert_eq!(result["redactions"], json!([]), "{result}");
            assert_eq!(
                result.get("description").is_some(),
                flags.first() == Some(&"--full"),
                "{result}"
            );
        }
    }

    let mut client = StdioClient::spawn(&routed.fleet, &["mcp", "serve", "--mode", "federated"]);
    let mut mcp_input: Value = serde_json::from_str(&input).unwrap();
    mcp_input["workspace"] = json!(routed.bravo_selector());
    let mcp = client.call_ok("orbit_task_artifact", mcp_input);
    assert_eq!(mcp["status"], "in-progress", "{mcp}");
    assert_eq!(mcp["cycle_routine_disabled"], true, "{mcp}");
    assert!(mcp["cycle_routine_name"].as_str().is_some(), "{mcp}");
    assert!(
        mcp.get("description").is_some(),
        "MCP keeps the complete response: {mcp}"
    );
    assert!(mcp["warning"].as_str().is_some(), "{mcp}");
    assert!(!mcp["warnings"].as_array().unwrap().is_empty(), "{mcp}");
    assert_eq!(
        mcp["audit_warning"]["code"], "audit_row_unpersisted",
        "{mcp}"
    );
    assert_eq!(mcp["redactions_applied"], false, "{mcp}");
    assert_eq!(mcp["redactions"], json!([]), "{mcp}");
}

#[cfg(unix)]
#[test]
fn routed_operator_requeue_shares_discard_admission() {
    use chrono::Utc;
    use orbit_core::app::run as core_run;
    use orbit_types::task::{ExternalRef, TaskStatus};
    use orbit_types::workflow::{JobRunState, PipelineState};
    use std::os::unix::fs::PermissionsExt;

    let routed = Routed::new();
    let remote_rt = &routed.remote_runtime;

    let add_remote_with_status = |title: &str, status: TaskStatus| -> String {
        let initial = if status == TaskStatus::Archived {
            TaskStatus::Backlog
        } else {
            status
        };
        let id = task::add_task(
            remote_rt,
            TaskAddParams {
                title: title.into(),
                description: "Routed requeue parity fixture".into(),
                complexity: TaskComplexity::Low,
                status: Some(initial),
                ..Default::default()
            },
        )
        .expect("seed remote task")
        .id;
        if status == TaskStatus::Archived {
            task::archive_task_as_operator(remote_rt, &id, false).expect("archive remote task");
        }
        id
    };
    let seed_remote_candidate = |id: &str, state: JobRunState, pr_number: Option<&str>| {
        let run = remote_rt
            .stored()
            .stores()
            .jobs()
            .insert_job_run(
                "task_pr_pipeline",
                1,
                Utc::now(),
                Some(json!({"task_id": id, "task_ids": [id]})),
                None,
            )
            .expect("insert remote run");
        if state == JobRunState::Running {
            remote_rt
                .stored()
                .stores()
                .jobs()
                .mark_job_run_running(
                    &run.run_id,
                    Utc::now() - chrono::Duration::seconds(60),
                    std::process::id(),
                )
                .expect("mark live remote run");
        } else {
            remote_rt
                .stored()
                .stores()
                .jobs()
                .finalize_job_run(&run.run_id, state, Utc::now(), Some(1))
                .expect("finalize remote run");
        }
        let mut pipeline = PipelineState::new(
            run.run_id.clone(),
            run.job_id.clone(),
            json!({"task_id": id, "task_ids": [id]}),
        );
        pipeline.pipeline["push"] =
            json!({"branch": format!("orbit/{id}-aaaa1111"), "head_sha": "abc"});
        core_run::write_run_state(remote_rt.stored(), &run.run_id, &pipeline)
            .expect("write remote pipeline state");
        if let Some(pr) = pr_number {
            orbit_core::test_support::EngineHost::new(remote_rt)
                .apply_task_automation_update(
                    id,
                    TaskAutomationUpdate {
                        job_run_id: Some(run.run_id),
                        external_refs: vec![ExternalRef::github_pr(pr.to_string()).unwrap()],
                        ..Default::default()
                    },
                )
                .expect("record remote PR ref");
        }
    };

    let review_id = add_remote_with_status("Routed stopped review candidate", TaskStatus::Review);
    seed_remote_candidate(&review_id, JobRunState::Interrupted, Some("17"));

    let live_owner_id = add_remote_with_status("Routed live owner review", TaskStatus::Review);
    seed_remote_candidate(&live_owner_id, JobRunState::Running, None);

    let live_parent_id = add_remote_with_status("Routed live parent review", TaskStatus::Review);
    seed_remote_candidate(&live_parent_id, JobRunState::Interrupted, None);
    let parent = remote_rt
        .stored()
        .stores()
        .jobs()
        .insert_job_run(
            "task_auto_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids": [live_parent_id]})),
            None,
        )
        .expect("insert remote parent");
    remote_rt
        .stored()
        .stores()
        .jobs()
        .mark_job_run_running(
            &parent.run_id,
            Utc::now() - chrono::Duration::seconds(60),
            std::process::id(),
        )
        .expect("mark live remote parent");

    let done_id = add_remote_with_status("Routed done candidate", TaskStatus::Done);
    seed_remote_candidate(&done_id, JobRunState::Interrupted, None);
    let archived_id = add_remote_with_status("Routed archived candidate", TaskStatus::Archived);
    seed_remote_candidate(&archived_id, JobRunState::Interrupted, None);
    let empty_review_id =
        add_remote_with_status("Routed review without candidate", TaskStatus::Review);
    let blocked_id = add_remote_with_status("Routed blocked plain requeue", TaskStatus::Blocked);

    // Plant stub `gh` in the fleet's shared bin directory (first on PATH for bravo too).
    let closed_pr = routed.fleet.temp.path().join("routed-closed-pr");
    let script = format!(
        r##"#!/bin/sh
case "$1 $2" in
 'pr list') printf '%s\n' '[{{"number":17,"headRefName":"orbit/{review_id}-aaaa1111","body":"Delivers {review_id}.","author":{{"login":"orbit-bot"}}}}]' ;;
 'api user') echo orbit-bot ;;
 'pr close') printf '%s\n' "$3" > '{closed}' ;;
 'pr view') echo '{{"number":17,"state":"OPEN"}}' ;;
 *) exit 1 ;;
esac
"##,
        closed = closed_pr.display()
    );
    fs::write(routed.fleet.bin.join("gh"), script).expect("write routed gh stub");
    fs::set_permissions(
        routed.fleet.bin.join("gh"),
        fs::Permissions::from_mode(0o755),
    )
    .expect("chmod routed gh");

    let operator_json = |args: &[&str]| -> Value {
        let output = routed
            .fleet
            .orbit_in(&routed.fleet.local.home, &routed.fleet.local_repo, args)
            .env("ORBIT_OPERATOR", "1")
            .output()
            .expect("spawn routed operator command");
        assert!(
            output.status.success(),
            "{args:?} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        parse(&output.stdout, args)
    };

    // An agent session stays refused on bravo even with ORBIT_OPERATOR set.
    let review_history_before = task::get_task_history(remote_rt.stored(), &review_id).unwrap();
    let (agent_code, agent_msg) = routed.refused_with(
        &[
            "task",
            "requeue",
            &review_id,
            "--discard-candidate",
            "--reason",
            "agent attempt",
            "--json",
        ],
        &[("ORBIT_OPERATOR", "1"), ("ORBIT_AGENT_NAME", "codex")],
    );
    assert!(
        ["capability_denied", "capability_refused"].contains(&agent_code.as_str()),
        "agent must be refused: {agent_code}: {agent_msg}"
    );
    assert_eq!(
        task::get_task_history(remote_rt.stored(), &review_id)
            .unwrap()
            .len(),
        review_history_before.len()
    );

    // Blank reason hits the shared core reason invariant without changing history.
    let (blank_code, blank_msg) = routed.refused_with(
        &[
            "task",
            "requeue",
            &review_id,
            "--discard-candidate",
            "--reason",
            "   ",
            "--json",
        ],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert_eq!(blank_code, "invalid_input", "{blank_msg}");
    assert!(
        blank_msg.contains(orbit_common::REQUEUE_REASON_REQUIRED_MESSAGE),
        "{blank_msg}"
    );
    assert_eq!(
        task::get_task_history(remote_rt.stored(), &review_id)
            .unwrap()
            .len(),
        review_history_before.len()
    );

    // Non-discard requeue stays blocked-only.
    let (no_discard_code, no_discard_msg) = routed.refused_with(
        &[
            "task",
            "requeue",
            &review_id,
            "--reason",
            "resume review",
            "--json",
        ],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert_eq!(no_discard_code, "invalid_input", "{no_discard_msg}");
    assert!(
        no_discard_msg.contains("only a blocked task can be requeued"),
        "{no_discard_msg}"
    );
    assert_eq!(
        task::get_task(remote_rt.stored(), &review_id)
            .unwrap()
            .status,
        TaskStatus::Review
    );
    assert_eq!(
        task::get_task_history(remote_rt.stored(), &review_id)
            .unwrap()
            .len(),
        review_history_before.len()
    );

    // Routed operator discard on the stopped review candidate succeeds on bravo and closes PR #17.
    let discarded = operator_json(&[
        "task",
        "requeue",
        &review_id,
        "--discard-candidate",
        "--reason",
        "discard stale review remotely",
        "--json",
    ]);
    assert_eq!(discarded["id"], json!(review_id));
    assert_eq!(discarded["status"], json!("backlog"));
    assert_eq!(discarded["candidate_discarded"], json!(true));
    assert_eq!(discarded["discard_closure"], json!("settled"));
    assert!(discarded["resumes"].is_null(), "{discarded}");
    assert!(
        discarded["next_step"]
            .as_str()
            .unwrap_or_default()
            .contains("implements fresh"),
        "{discarded}"
    );
    assert_eq!(fs::read_to_string(&closed_pr).unwrap().trim(), "17");
    let task_after = task::get_task(remote_rt.stored(), &review_id).unwrap();
    assert_eq!(task_after.status, TaskStatus::Backlog);
    assert!(!task::task_has_discardable_candidate(remote_rt, &task_after).unwrap());
    let history_after = task::get_task_history(remote_rt.stored(), &review_id).unwrap();
    assert!(
        history_after
            .iter()
            .any(|e| e.event == "candidate_discarded")
    );
    assert!(history_after.iter().any(|e| {
        e.event == "operator_requeued"
            && e.note
                .as_deref()
                .unwrap_or_default()
                .contains("discard stale review remotely")
    }));
    assert!(
        history_after
            .iter()
            .any(|e| e.event == "pull_request_closed")
    );
    assert!(
        routed
            .comments_on_bravo(&review_id)
            .iter()
            .any(|c| c.contains("discard stale review remotely"))
    );

    // Live owners, terminal tasks, and non-blocked tasks with no candidate are
    // refused on bravo without changing history.
    for (id, expected_status, expected_phrase) in [
        (&live_owner_id, TaskStatus::Review, "cannot be requeued yet"),
        (
            &live_parent_id,
            TaskStatus::Review,
            "cannot be requeued yet",
        ),
        (&done_id, TaskStatus::Done, "only a blocked task"),
        (&archived_id, TaskStatus::Archived, "only a blocked task"),
        (
            &empty_review_id,
            TaskStatus::Review,
            "no candidate to discard",
        ),
        (&review_id, TaskStatus::Backlog, "no candidate to discard"),
    ] {
        let before_history = task::get_task_history(remote_rt.stored(), id).unwrap();
        let (code, message) = routed.refused_with(
            &[
                "task",
                "requeue",
                id,
                "--discard-candidate",
                "--reason",
                "should refuse",
                "--json",
            ],
            &[("ORBIT_OPERATOR", "1")],
        );
        assert_eq!(code, "invalid_input", "{id}: {message}");
        assert!(message.contains(expected_phrase), "{id}: {message}");
        assert_eq!(
            task::get_task(remote_rt.stored(), id).unwrap().status,
            expected_status
        );
        assert_eq!(
            task::get_task_history(remote_rt.stored(), id)
                .unwrap()
                .len(),
            before_history.len()
        );
    }

    // Routed blocked requeue without discard keeps its existing behavior.
    let blocked = operator_json(&[
        "task",
        "requeue",
        &blocked_id,
        "--reason",
        "retry blocked remotely",
        "--json",
    ]);
    assert_eq!(blocked["status"], json!("backlog"));
    assert_eq!(blocked["candidate_discarded"], json!(false));
    assert!(blocked["discard_closure"].is_null());
}

#[test]
fn federated_decision_raise_rewrites_caller_local_host_alias_end_to_end() {
    let fleet = Fleet::new();
    // Destination's local [machine] name ("bravo-actual") and SSH target
    // ("bravo-ssh") both differ from the caller's hosts.toml alias
    // ("peer-alias"), and bravo's own hosts.toml registers a third machine
    // ("charlie") under that same name ("peer-alias").
    let bravo = fleet.install("bravo", "bravo-actual", "BR");
    let charlie = fleet.install("charlie", "charlie-box", "CH");
    fleet.route("bravo-ssh", &bravo, "plain");
    fleet.json(&["host", "add", "bravo-ssh", "--name", "peer-alias", "--json"]);

    let bravo_global = bravo.home.join(".orbit");
    orbit_registry::hosts::load_host_registry(&bravo_global)
        .expect("bravo host registry")
        .commit(vec![orbit_registry::hosts::HostEntry {
            name: "peer-alias".to_string(),
            ssh: "charlie-ssh".to_string(),
            machine_id: charlie.machine_id.clone(),
            task_prefix: "CH".to_string(),
            host_os: None,
            offline: None,
        }])
        .expect("register colliding peer alias on bravo");

    let bravo_config_path = bravo_global.join("config.toml");
    let mut bravo_config: toml_edit::DocumentMut = fs::read_to_string(&bravo_config_path)
        .expect("read bravo config")
        .parse()
        .expect("parse bravo config");
    bravo_config["crews"]["dk"]["kind"] = toml_edit::value("human");
    fs::write(&bravo_config_path, bravo_config.to_string()).expect("write bravo human crew");

    let bravo_ws_output = fleet
        .orbit_in(
            &bravo.home,
            &bravo.repo(),
            &["workspace", "show", "--format", "json"],
        )
        .output()
        .expect("spawn bravo workspace show");
    assert!(
        bravo_ws_output.status.success(),
        "{}",
        String::from_utf8_lossy(&bravo_ws_output.stderr)
    );
    let bravo_ws_shown: Value = parse(
        &bravo_ws_output.stdout,
        &["workspace", "show", "--format", "json"],
    );
    let bravo_ws_id = bravo_ws_shown["workspace"]["id"]
        .as_str()
        .expect("bravo workspace id")
        .to_string();
    let set_acts = fleet
        .orbit_in(
            &bravo.home,
            &bravo.repo(),
            &[
                "config",
                "set",
                "--global",
                "acts.host_workspace",
                &bravo_ws_id,
            ],
        )
        .output()
        .expect("set acts.host_workspace on bravo");
    assert!(
        set_acts.status.success(),
        "{}",
        String::from_utf8_lossy(&set_acts.stderr)
    );

    let remote_runtime = owner_runtime(&bravo.home, &bravo.repo());
    let add_human_task = |title: &str| {
        task::add_task(
            &remote_runtime,
            TaskAddParams {
                title: title.into(),
                complexity: TaskComplexity::Low,
                crew: Some("dk".into()),
                status: Some(orbit_types::task::TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .expect("bravo human task")
        .id
        .to_string()
    };
    let task_for_prefix_route = add_human_task("task-targeted raise target");
    let task_for_workspace_route = add_human_task("workspace-qualified raise target");

    let mut client = StdioClient::spawn(
        &fleet,
        &[
            "mcp",
            "serve",
            "--mode",
            "federated",
            "--toolset",
            "decisions",
        ],
    );
    let bravo_selector = format!("{}/{}", bravo.machine_id, bravo_ws_id);

    // 1. Host-only raise over federated MCP resolves acts.host_workspace on bravo.
    let host_only = client.call_ok(
        "orbit_decision",
        json!({
            "action": "raise",
            "host": "peer-alias",
            "model": "codex",
            "question": "Post a maintenance notice on bravo via MCP?",
            "options": [{
                "label": "Post notice",
                "consequence": "Posts an info notice on bravo.",
                "acts": [{
                    "kind": "orbit",
                    "tool": "orbit.notice.post",
                    "input": {
                        "kind": "info",
                        "title": "MCP host-only maintenance",
                        "expires_in_hours": 1
                    },
                    "reason": "Scheduled maintenance."
                }]
            }]
        }),
    );
    assert_eq!(host_only["gate"], "act_request", "{host_only}");
    let host_only_holder = host_only["task_id"]
        .as_str()
        .expect("auto-filed act-request holder task");
    assert!(
        host_only_holder.starts_with("BR-"),
        "holder filed on bravo: {host_only}"
    );
    assert!(
        task::get_task(remote_runtime.stored(), host_only_holder)
            .expect("holder task in bravo acts.host_workspace")
            .tags
            .iter()
            .any(|tag| tag == "act-request"),
        "holder lives in bravo acts.host_workspace: {host_only}"
    );

    // 2. Task-targeted raise carrying a colliding caller-local host alias succeeds.
    let task_routed = client.call_ok(
        "orbit_decision",
        json!({
            "action": "raise",
            "host": "peer-alias",
            "task_id": task_for_prefix_route,
            "model": "codex",
            "question": "Choose a path for the task-targeted raise?",
            "options": [
                { "label": "Option A", "consequence": "Path A.", "recommended": true },
                { "label": "Option B", "consequence": "Path B.", "recommended": false }
            ]
        }),
    );
    assert_eq!(
        task_routed["task_id"], task_for_prefix_route,
        "{task_routed}"
    );

    // 3. Workspace-qualified raise carrying a colliding caller-local host alias succeeds.
    let workspace_routed = client.call_ok(
        "orbit_decision",
        json!({
            "action": "raise",
            "host": "peer-alias",
            "workspace": bravo_selector,
            "task_id": task_for_workspace_route,
            "model": "codex",
            "question": "Choose a path for the workspace-qualified raise?",
            "options": [
                { "label": "Option A", "consequence": "Path A.", "recommended": true },
                { "label": "Option B", "consequence": "Path B.", "recommended": false }
            ]
        }),
    );
    assert_eq!(
        workspace_routed["task_id"], task_for_workspace_route,
        "{workspace_routed}"
    );
    // Both surfaces deliver a same-owner multi-target request exactly once.
    let mcp_primary = add_human_task("MCP multi-target primary");
    let cli_primary = add_human_task("CLI multi-target primary");
    let secondary = add_human_task("multi-target secondary");
    let before = task::list_decision_requests(&remote_runtime, None, None, true)
        .expect("list remote decisions")
        .len();
    let payload = |primary: &str| {
        json!({
            "action": "raise", "host": bravo.machine_id, "task_id": primary,
            "model": "claude", "question": "Update the related task?",
            "options": [{"label": "Update", "consequence": "Add a comment.", "acts": [{
                "kind": "orbit", "tool": "orbit.task.update",
                "input": {"id": secondary, "comment": "example"}, "reason": "Record it."
            }]}]
        })
    };
    client.call_ok("orbit_decision", payload(&mcp_primary));
    assert_eq!(
        task::list_decision_requests(&remote_runtime, None, None, true)
            .expect("list remote decisions")
            .len(),
        before + 1
    );
    let cli_payload = payload(&cli_primary).to_string();
    fleet.orbit_ok(
        &fleet.local_repo,
        &[
            "tool",
            "run",
            "orbit.decision",
            "--input",
            &cli_payload,
            "--json",
        ],
    );
    assert_eq!(
        task::list_decision_requests(&remote_runtime, None, None, true)
            .expect("list remote decisions")
            .len(),
        before + 2
    );
    drop(client);

    // 4. CLI `orbit tool run orbit.decision --host <alias>` forwards machine_id
    // and resolves acts.host_workspace on bravo.
    let cli_tool_payload = json!({
        "action": "raise",
        "model": "codex",
        "question": "Post a notice via tool run --host?",
        "options": [{
            "label": "Post notice",
            "consequence": "Posts an info notice on bravo.",
            "acts": [{
                "kind": "orbit",
                "tool": "orbit.notice.post",
                "input": {
                    "kind": "info",
                    "title": "CLI tool run maintenance",
                    "expires_in_hours": 1
                },
                "reason": "Scheduled maintenance."
            }]
        }]
    })
    .to_string();
    let tool_out = fleet.orbit_ok(
        &fleet.local_repo,
        &[
            "tool",
            "run",
            "orbit.decision",
            "--host",
            "peer-alias",
            "--input",
            &cli_tool_payload,
            "--json",
        ],
    );
    let tool_json: Value = parse(&tool_out.stdout, &["tool", "run", "orbit.decision"]);
    let tool_result = tool_json.get("result").unwrap_or(&tool_json);
    assert_eq!(tool_result["gate"], "act_request", "{tool_json}");
    let cli_tool_holder = tool_result["task_id"].as_str().expect("cli tool holder");
    assert!(
        cli_tool_holder.starts_with("BR-"),
        "cli tool holder filed on bravo: {tool_json}"
    );

    // 5. CLI `orbit decision raise --host <alias>` forwards machine_id and
    // resolves acts.host_workspace on bravo.
    let cli_options = json!([{
        "label": "Post notice",
        "consequence": "Posts an info notice on bravo.",
        "acts": [{
            "kind": "orbit",
            "tool": "orbit.notice.post",
            "input": {
                "kind": "info",
                "title": "CLI decision raise maintenance",
                "expires_in_hours": 1
            },
            "reason": "Scheduled maintenance."
        }]
    }])
    .to_string();
    let raise_out = fleet
        .orbit_in(
            &fleet.local.home,
            &fleet.local_repo,
            &[
                "decision",
                "raise",
                "--host",
                "peer-alias",
                "--question",
                "Post a notice via decision raise --host?",
                "--options",
                &cli_options,
                "--json",
            ],
        )
        .env("ORBIT_AGENT_MODEL", "codex")
        .output()
        .expect("spawn decision raise --host");
    assert!(
        raise_out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&raise_out.stdout),
        String::from_utf8_lossy(&raise_out.stderr)
    );
    let raise_json: Value = parse(&raise_out.stdout, &["decision", "raise", "--host"]);
    assert_eq!(raise_json["gate"], "act_request", "{raise_json}");
    let cli_raise_holder = raise_json["task_id"].as_str().expect("cli raise holder");
    assert!(
        cli_raise_holder.starts_with("BR-"),
        "cli raise holder filed on bravo: {raise_json}"
    );
}

#[test]
fn decision_raise_rejects_mixed_owners_before_delivery() {
    let routed = Routed::new();
    // Valid human holders on both hosts, so a refusal that is not the
    // pre-delivery owner check cannot come from holder validation.
    for home in [&routed.fleet.local.home, &routed.bravo.home] {
        let path = home.join(".orbit/config.toml");
        let mut config: toml_edit::DocumentMut = fs::read_to_string(&path)
            .expect("read config")
            .parse()
            .expect("parse config");
        config["crews"]["dk"]["kind"] = toml_edit::value("human");
        fs::write(&path, config.to_string()).expect("write human crew");
    }
    let human_task = |runtime: &Run, title: &str| {
        task::add_task(
            runtime,
            TaskAddParams {
                title: title.into(),
                complexity: TaskComplexity::Low,
                crew: Some("dk".into()),
                status: Some(orbit_types::task::TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .expect("human task")
        .id
        .to_string()
    };
    let local_owner = owner_runtime(&routed.fleet.local.home, &routed.fleet.local_repo);
    let remote_owner = owner_runtime(&routed.bravo.home, &routed.bravo.repo());
    let local_task = human_task(&local_owner, "local holder");
    let local_other = human_task(&local_owner, "local secondary");
    let remote_task = human_task(&remote_owner, "remote holder");
    let remote_other = human_task(&remote_owner, "remote secondary");
    let raise = |first: &str, second: &str| {
        json!({
            "action": "raise", "model": "codex", "task_id": first,
            "question": "Update the other task?",
            "options": [{"label": "Update", "consequence": "Add a comment.", "acts": [{
                "kind": "orbit", "tool": "orbit.task.update",
                "input": {"id": second, "comment": "example"}, "reason": "Record it."
            }]}]
        })
    };
    let count = |runtime: &Run| {
        task::list_decision_requests(runtime, None, None, true)
            .expect("list decisions")
            .len()
    };
    // Decision raises that reached a runtime, as that host's own audit log
    // records them; a pre-delivery refusal never opens one.
    let dispatched = |home: &Path, repo: &Path| {
        let args = ["audit", "list", "--limit", "1000", "--json"];
        let output = routed
            .fleet
            .orbit_in(home, repo, &args)
            .output()
            .expect("audit");
        assert!(output.status.success(), "{args:?}");
        parse(&output.stdout, &args)
            .as_array()
            .expect("audit rows")
            .iter()
            .filter(|row| {
                row["tool_name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("orbit.decision"))
            })
            .count()
    };
    let mut client = StdioClient::spawn(
        &routed.fleet,
        &[
            "mcp",
            "serve",
            "--mode",
            "federated",
            "--toolset",
            "decisions",
        ],
    );
    // Same-owner raises over the same holders are delivered, so the mixed
    // refusals below cannot come from holder or act validation.
    client.call_ok("orbit_decision", raise(&remote_task, &remote_other));
    let encoded = raise(&local_task, &local_other).to_string();
    routed.json(&[
        "tool",
        "run",
        "orbit.decision",
        "--input",
        &encoded,
        "--json",
    ]);

    let local_before = count(&routed.local_runtime);
    let remote_before = count(&routed.remote_runtime);
    let local_dispatched = dispatched(&routed.fleet.local.home, &routed.fleet.local_repo);
    let remote_dispatched = dispatched(&routed.bravo.home, &routed.bravo.repo());
    routed.take_remote_argv();
    let cases = [
        // Mixed owners, in both orders, then a requested host that is not the owner.
        raise(&local_task, &remote_other),
        raise(&remote_task, &local_other),
        {
            let mut mismatch = raise(&local_task, &local_other);
            mismatch["host"] = json!("bravo");
            mismatch
        },
    ];
    for payload in cases {
        let refusal = client.call_err("orbit_decision", payload.clone());
        assert_eq!(refusal["code"], "invalid_input", "{refusal}");
        let encoded = payload.to_string();
        let (code, _) = routed.refused(&[
            "tool",
            "run",
            "orbit.decision",
            "--input",
            &encoded,
            "--json",
        ]);
        assert_eq!(code, "invalid_input", "{payload}");
        // Refused before any host ran it: nothing dialed, no runtime saw the
        // raise, nothing persisted.
        assert_eq!(routed.take_remote_argv(), Vec::<String>::new(), "{payload}");
        assert_eq!(
            dispatched(&routed.fleet.local.home, &routed.fleet.local_repo),
            local_dispatched,
            "{payload}"
        );
        assert_eq!(
            dispatched(&routed.bravo.home, &routed.bravo.repo()),
            remote_dispatched,
            "{payload}"
        );
        assert_eq!(count(&routed.local_runtime), local_before);
        assert_eq!(count(&routed.remote_runtime), remote_before);
    }
}
