//! End-to-end contracts for `orbit workspace rename <old> <new>` [ORB-33412]:
//! - operator-only governance (refused to agent sessions)
//! - zero-loss before/after comparison across tasks, comments, history, and artifacts
//! - permanent retired-name forwarding with warnings across CLI and MCP
//! - host routine state (`routine_breakers`, `routine_fires`, `routine list`, `attention`)
//! - two-host disposable replica registration/sync, publication binding continuity,
//!   workspace rename audit event, and live dashboard refresh showing the new name

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use orbit_registry::workspace_registry;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::tempdir;

use crate::child_guard::ChildGuard;
use crate::git_repo;
use crate::host_dashboard::{Dashboard, ok, refused};
use crate::host_fleet::Fleet;

pub(crate) struct McpStdioClient {
    _child: crate::child_guard::ChildGuard,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl McpStdioClient {
    pub(crate) fn start(home: &Path, cwd: &Path) -> Self {
        let bin = assert_cmd::cargo::cargo_bin!("orbit");
        let mut cmd = Command::new(bin);
        test_env::clear_inherited_authority(|name| {
            cmd.env_remove(name);
        });
        cmd.current_dir(cwd)
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("ORBIT_SKIP_HOST_PREREQUISITES", "1")
            .env_remove("RUST_LOG")
            .args(["mcp", "serve"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn orbit mcp serve");
        let stdin = child.stdin.take().expect("mcp stdin");
        let stdout = BufReader::new(child.stdout.take().expect("mcp stdout"));
        let mut client = Self {
            _child: ChildGuard::new(child),
            stdin,
            stdout,
            next_id: 1,
        };
        let init = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "workspace-rename-test", "version": "1.0" }
            }),
        );
        assert!(init.get("result").is_some(), "mcp initialize: {init}");
        client.notify("notifications/initialized", json!({}));
        client
    }

    pub(crate) fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .expect("serialize request");
        writeln!(self.stdin, "{line}").expect("write request");
        self.stdin.flush().expect("flush request");

        let mut buf = String::new();
        loop {
            buf.clear();
            let read = self.stdout.read_line(&mut buf).expect("read mcp response");
            assert!(read > 0, "unexpected EOF from MCP server");
            let msg: Value = serde_json::from_str(buf.trim()).expect("valid JSON-RPC line");
            if msg.get("id").and_then(Value::as_u64) == Some(id) {
                return msg;
            }
        }
    }

    fn notify(&mut self, method: &str, params: Value) {
        let line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .expect("serialize notification");
        writeln!(self.stdin, "{line}").expect("write notification");
        self.stdin.flush().expect("flush notification");
    }

    fn call_tool_structured(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
            }),
        );
        let result = response
            .get("result")
            .unwrap_or_else(|| panic!("MCP tool {name} failed: {response}"));
        assert_ne!(
            result.get("isError").and_then(Value::as_bool),
            Some(true),
            "MCP tool {name} returned error: {result}"
        );
        result
            .get("structuredContent")
            .cloned()
            .unwrap_or_else(|| panic!("missing structuredContent in {result}"))
    }
}

struct StandaloneDashboard {
    _child: crate::child_guard::ChildGuard,
    base_url: String,
}

impl StandaloneDashboard {
    fn get_json(&self, path: &str) -> Value {
        let client = reqwest::blocking::Client::new();
        let response = client
            .get(format!("{}{}", self.base_url, path))
            .send()
            .expect("GET dashboard endpoint");
        assert!(
            response.status().is_success(),
            "GET {path} failed with {}",
            response.status()
        );
        response.json().expect("parse dashboard JSON")
    }
}

fn run_orbit(cwd: &Path, home: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        cmd.env_remove(name);
    });
    cmd.current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("ORBIT_SKIP_HOST_PREREQUISITES", "1")
        .env("ORBIT_DISABLE_AUTO_MIGRATE", "0")
        .env_remove("RUST_LOG")
        .args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("execute orbit")
}

fn orbit_json(cwd: &Path, home: &Path, args: &[&str]) -> (Value, String) {
    orbit_json_with_env(cwd, home, args, &[])
}

fn orbit_json_with_env(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> (Value, String) {
    let output = run_orbit(cwd, home, args, extra_env);
    assert!(
        output.status.success(),
        "orbit {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid JSON for orbit {:?}: {error}\nstdout: {}",
            args,
            String::from_utf8_lossy(&output.stdout)
        )
    });
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (value, stderr)
}

fn init_host_and_workspace(home: &Path, repo: &Path, name: &str) {
    git_repo::init(repo);
    let init = run_orbit(
        home,
        home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "owner-host",
            "--task-prefix",
            "BS",
        ],
        &[],
    );
    assert!(
        init.status.success(),
        "host init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let ws = run_orbit(repo, home, &["workspace", "init", "--name", name], &[]);
    assert!(
        ws.status.success(),
        "workspace init failed: {}",
        String::from_utf8_lossy(&ws.stderr)
    );
}

#[test]
fn workspace_rename_is_operator_only_preserves_every_task_record_and_records_event() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("boson-repo");
    fs::create_dir_all(&home).expect("home");
    init_host_and_workspace(&home, &repo, "boson");

    // Seed tasks with descriptions, acceptance criteria, comments, history events, and artifacts.
    let (added, _) = orbit_json(
        &repo,
        &home,
        &[
            "task",
            "add",
            "--title",
            "Preserve full task record across rename",
            "--description",
            "Detailed specification that must stay byte-identical.",
            "--acceptance-criteria",
            "Zero loss across rename",
            "--complexity",
            "medium",
            "--json",
        ],
    );
    let task_id = added["id"].as_str().expect("task id").to_string();

    let (second, _) = orbit_json(
        &repo,
        &home,
        &[
            "task",
            "add",
            "--title",
            "Second task",
            "--description",
            "Second task body",
            "--complexity",
            "low",
            "--json",
        ],
    );
    let second_id = second["id"].as_str().expect("second task id").to_string();

    // Add comment and lifecycle transition (creates comment + history events).
    let _ = orbit_json(
        &repo,
        &home,
        &[
            "task",
            "update",
            &task_id,
            "--status",
            "backlog",
            "--comment",
            "First preserved comment before rename",
            "--json",
        ],
    );

    // Attach an artifact under .orbit/tmp/.
    let scratch_dir = repo.join(".orbit/tmp");
    fs::create_dir_all(&scratch_dir).expect("scratch dir");
    let local_artifact = scratch_dir.join("evidence.txt");
    fs::write(&local_artifact, b"artifact payload before rename\n").expect("write artifact");
    let put_input = json!({
        "action": "put",
        "id": task_id,
        "source_path": ".orbit/tmp/evidence.txt",
        "path": "notes/evidence.txt",
    })
    .to_string();
    let _ = orbit_json(
        &repo,
        &home,
        &["tool", "run", "orbit.task.artifact", "--input", &put_input],
    );

    // Snapshot task records, comments, history, and artifact payload BEFORE rename.
    let (mut before_task1, _) = orbit_json(&repo, &home, &["task", "show", &task_id, "--json"]);
    let (mut before_task2, _) = orbit_json(&repo, &home, &["task", "show", &second_id, "--json"]);
    let (before_comments, _) = orbit_json(
        &repo,
        &home,
        &["task", "show", &task_id, "--field", "comments", "--json"],
    );
    let (before_history, _) = orbit_json(
        &repo,
        &home,
        &["task", "show", &task_id, "--field", "history", "--json"],
    );
    let (before_artifacts, _) = orbit_json(
        &repo,
        &home,
        &["task", "show", &task_id, "--field", "artifacts", "--json"],
    );
    let get_input = json!({
        "action": "get",
        "id": task_id,
        "path": "notes/evidence.txt",
    })
    .to_string();
    let (before_artifact_content, _) = orbit_json(
        &repo,
        &home,
        &["tool", "run", "orbit.task.artifact", "--input", &get_input],
    );
    assert_eq!(before_task1["workspace"]["id"], "ws_boson");
    assert_eq!(before_task1["workspace"]["name"], "boson");

    // Agent sessions are refused as operator-only and leave the registry unchanged.
    let registry_before =
        fs::read(home.join(".orbit/workspaces.json")).expect("read registry before");
    let denied = run_orbit(
        &home,
        &home,
        &["workspace", "rename", "boson", "limbus", "--json"],
        &[
            ("ORBIT_AGENT_NAME", "worker"),
            ("ORBIT_AGENT_MODEL", "test"),
        ],
    );
    assert!(
        !denied.status.success(),
        "agent session must be refused workspace rename:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&denied.stdout),
        String::from_utf8_lossy(&denied.stderr)
    );
    let denied_stderr = String::from_utf8_lossy(&denied.stderr);
    assert!(
        denied_stderr.contains("workspace rename") || denied_stderr.contains("operator"),
        "expected operator-only denial message: {denied_stderr}"
    );
    assert_eq!(
        fs::read(home.join(".orbit/workspaces.json")).expect("registry after denial"),
        registry_before,
        "refused rename must not mutate workspaces.json"
    );

    // Operator renames boson -> limbus from outside the checkout.
    let (renamed, _) = orbit_json_with_env(
        &home,
        &home,
        &["workspace", "rename", "boson", "limbus", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert_eq!(renamed["id"], "ws_boson");
    assert_eq!(renamed["old_name"], "boson");
    assert_eq!(renamed["name"], "limbus");
    assert_eq!(renamed["retired_names"], json!(["boson"]));
    assert_eq!(renamed["changed"], true);

    // `workspace show` displays the new name, fixed id, and retired forward.
    let (shown, _) = orbit_json(&repo, &home, &["workspace", "show", "--json"]);
    assert_eq!(shown["workspace"]["id"], "ws_boson");
    assert_eq!(shown["workspace"]["name"], "limbus");
    assert_eq!(shown["workspace"]["retired_names"], json!(["boson"]));

    // Re-running `workspace init --force` keeps ws_boson and limbus intact.
    let reinit = run_orbit(&repo, &home, &["workspace", "init", "--force"], &[]);
    assert!(
        reinit.status.success(),
        "re-init after rename failed: {}",
        String::from_utf8_lossy(&reinit.stderr)
    );
    let (shown_after_init, _) = orbit_json(&repo, &home, &["workspace", "show", "--json"]);
    assert_eq!(shown_after_init["workspace"]["id"], "ws_boson");
    assert_eq!(shown_after_init["workspace"]["name"], "limbus");

    // Before/after comparison: zero task fields, comments, history events,
    // or artifacts lost or changed.
    let (mut after_task1, _) = orbit_json(&repo, &home, &["task", "show", &task_id, "--json"]);
    let (mut after_task2, _) = orbit_json(&repo, &home, &["task", "show", &second_id, "--json"]);
    let (after_comments, _) = orbit_json(
        &repo,
        &home,
        &["task", "show", &task_id, "--field", "comments", "--json"],
    );
    let (after_history, _) = orbit_json(
        &repo,
        &home,
        &["task", "show", &task_id, "--field", "history", "--json"],
    );
    let (after_artifacts, _) = orbit_json(
        &repo,
        &home,
        &["task", "show", &task_id, "--field", "artifacts", "--json"],
    );
    let (after_artifact_content, _) = orbit_json(
        &repo,
        &home,
        &["tool", "run", "orbit.task.artifact", "--input", &get_input],
    );

    // Projected workspace label updated to `limbus` while id stays `ws_boson`.
    assert_eq!(after_task1["workspace"]["id"], "ws_boson");
    assert_eq!(after_task1["workspace"]["name"], "limbus");
    assert_eq!(after_task2["workspace"]["id"], "ws_boson");
    assert_eq!(after_task2["workspace"]["name"], "limbus");

    // Strip only the projected `workspace` label to prove every stored task
    // field is byte-identical.
    before_task1.as_object_mut().unwrap().remove("workspace");
    after_task1.as_object_mut().unwrap().remove("workspace");
    before_task2.as_object_mut().unwrap().remove("workspace");
    after_task2.as_object_mut().unwrap().remove("workspace");
    assert_eq!(after_task1, before_task1, "task 1 record must not change");
    assert_eq!(after_task2, before_task2, "task 2 record must not change");
    assert_eq!(after_comments, before_comments, "comments must not change");
    assert_eq!(after_history, before_history, "history must not change");
    assert_eq!(
        after_artifacts, before_artifacts,
        "artifact manifest must not change"
    );
    assert_eq!(
        after_artifact_content, before_artifact_content,
        "artifact bytes must not change"
    );

    // Verify durable workspace rename event in audit_events.
    let (audit_listed, _) = orbit_json(
        &repo,
        &home,
        &[
            "audit",
            "list",
            "--kind",
            "workspace",
            "--limit",
            "50",
            "--json",
        ],
    );
    let events = audit_listed.as_array().cloned().unwrap_or_else(|| {
        audit_listed["events"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    });
    let rename_event = events
        .iter()
        .find(|row| {
            row["target_id"].as_str() == Some("ws_boson")
                && row["arguments_json"]
                    .as_str()
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    .is_some_and(|args| args["event"] == "workspace.renamed")
        })
        .unwrap_or_else(|| panic!("missing workspace.renamed audit event in {events:#?}"));
    let event_args: Value = serde_json::from_str(
        rename_event["arguments_json"]
            .as_str()
            .expect("arguments_json"),
    )
    .expect("parse event arguments");
    assert_eq!(event_args["workspace_id"], "ws_boson");
    assert_eq!(event_args["old_name"], "boson");
    assert_eq!(event_args["new_name"], "limbus");
    assert_eq!(event_args["retired_names"], json!(["boson"]));
}

#[test]
fn a_failed_machine_mode_command_with_a_retired_name_writes_one_json_object() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("boson-repo");
    fs::create_dir_all(&home).expect("home");
    init_host_and_workspace(&home, &repo, "boson");
    let _ = orbit_json_with_env(
        &home,
        &home,
        &["workspace", "rename", "boson", "limbus", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    let warning = "warning: workspace 'boson' was renamed to 'limbus'";
    let tool_input = json!({ "id": "BS-99999", "workspace": "boson" }).to_string();
    // A command that opens a runtime, one that does not, the `--host` route,
    // and a tool call whose input names the workspace.
    let failing: [&[&str]; 4] = [
        &["--workspace", "boson", "task", "show", "BS-99999"],
        &["--workspace", "boson", "routine", "pause", "absent"],
        &[
            "--workspace",
            "boson",
            "task",
            "show",
            "BS-99999",
            "--host",
            "owner-host",
        ],
        &["tool", "run", "orbit.task.show", "--input", &tool_input],
    ];

    for command in failing {
        for format in ["json", "ndjson"] {
            let args = [command, &["--format", format]].concat();
            let output = run_orbit(&home, &home, &args, &[]);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{args:?} must fail: {stderr}");
            assert!(output.stdout.is_empty(), "{args:?} must leave stdout empty");
            let error: Value = serde_json::from_str(&stderr).unwrap_or_else(|parse| {
                panic!("{args:?} stderr is not one JSON object: {parse}\n{stderr}")
            });
            assert!(error["code"].is_string(), "{args:?}: {error}");
        }
        for format in ["table", "plain"] {
            let args = [command, &["--format", format]].concat();
            let output = run_orbit(&home, &home, &args, &[]);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{args:?} must fail: {stderr}");
            assert_eq!(stderr.matches(warning).count(), 1, "{args:?}: {stderr}");
        }
    }

    // The held warning still reaches stderr when a machine-mode command
    // succeeds without a runtime; the runtime path is covered by the
    // forwarding test above.
    let (_, stderr) = orbit_json(
        &home,
        &home,
        &[
            "--workspace",
            "boson",
            "routine",
            "list",
            "--format",
            "json",
        ],
    );
    assert!(stderr.contains(warning), "{stderr}");
}

#[test]
fn workspace_init_refuses_a_different_name_instead_of_renaming_silently() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("boson-repo");
    fs::create_dir_all(&home).expect("home");
    init_host_and_workspace(&home, &repo, "boson");
    let registry_before =
        fs::read(home.join(".orbit/workspaces.json")).expect("read registry before");

    // `init --name` must not rename a registered workspace: that is governed
    // `workspace rename`, which keeps the old name forwarding.
    let refused = run_orbit(
        &repo,
        &home,
        &["workspace", "init", "--name", "limbus", "--force"],
        &[],
    );
    assert!(
        !refused.status.success(),
        "init with a different name must be refused"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("registered as 'boson', not 'limbus'"),
        "refusal must name both the registered and the requested name: {stderr}"
    );
    assert_eq!(
        fs::read(home.join(".orbit/workspaces.json")).expect("read registry after"),
        registry_before,
        "refused init must not mutate workspaces.json"
    );
    let (shown, _) = orbit_json(&repo, &home, &["workspace", "show", "--json"]);
    assert_eq!(shown["workspace"]["id"], "ws_boson");
    assert_eq!(shown["workspace"]["name"], "boson");
    assert_eq!(shown["workspace"]["retired_names"], json!([]));
}

#[test]
fn retired_name_forwards_across_cli_mcp_and_routines_with_warnings() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("boson-repo");
    fs::create_dir_all(&home).expect("home");
    init_host_and_workspace(&home, &repo, "boson");

    let (added, _) = orbit_json(
        &repo,
        &home,
        &[
            "task",
            "add",
            "--title",
            "Forwarded lookup task",
            "--complexity",
            "low",
            "--json",
        ],
    );
    let task_id = added["id"].as_str().expect("task id").to_string();

    // Seed a routine and host-local routine_breakers / routine_fires rows keyed by "boson".
    let routines_dir = repo.join(".orbit/routines");
    fs::create_dir_all(&routines_dir).expect("routines dir");
    fs::write(
        routines_dir.join("custom-boson-check.yaml"),
        "schemaVersion: 1\nname: custom-boson-check\nenabled: true\ntarget: job:worktree_gc_pipeline\ntrigger:\n  cron: \"0 0 * * *\"\n",
    )
    .expect("write routine");

    // Ensure host orbit.db exists, then seed breaker and fire rows with source_workspace='boson'.
    let _ = orbit_json(&repo, &home, &["routine", "list", "--json"]);
    let audit_db = home.join(".orbit/orbit.db");
    let conn = Connection::open(&audit_db).expect("open audit.db");
    conn.execute(
        "INSERT OR REPLACE INTO routine_breakers \
         (routine_name, source_workspace, state, error_class, last_run_id, tripped_at, trips, updated_at) \
         VALUES ('custom-boson-check', 'boson', 'open', 'failed', 'jrun-1', '2026-12-06T00:00:00Z', 3, '2026-12-06T00:00:00Z')",
        [],
    )
    .expect("seed routine breaker");
    conn.execute(
        "INSERT OR REPLACE INTO routine_fires \
         (routine_name, slot, attempt, state, run_id, source_workspace, created_at, updated_at) \
         VALUES ('custom-boson-check', '2026-12-06T00:00:00Z', 1, 'failed', 'jrun-1', 'boson', '2026-12-06T00:00:00Z', '2026-12-06T00:00:00Z')",
        [],
    )
    .expect("seed routine fire");
    drop(conn);

    // Fail the second SQL update after publication; the transaction must roll
    // back the breaker update as well, leaving both sources at the old name.
    let conn = Connection::open(&audit_db).expect("open audit.db");
    conn.execute_batch(
        "CREATE TRIGGER fail_routine_fire_rename BEFORE UPDATE OF source_workspace ON routine_fires
         BEGIN SELECT RAISE(ABORT, 'injected migration failure'); END;",
    )
    .expect("install failure trigger");
    drop(conn);

    // Rename boson -> limbus.
    let _ = orbit_json_with_env(
        &home,
        &home,
        &["workspace", "rename", "boson", "limbus", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );

    let conn = Connection::open(&audit_db).expect("open audit.db");
    for table in ["routine_breakers", "routine_fires"] {
        let source: String = conn
            .query_row(
                &format!(
                    "SELECT source_workspace FROM {table} WHERE routine_name = 'custom-boson-check'"
                ),
                [],
                |row| row.get(0),
            )
            .expect("read rolled-back source");
        assert_eq!(source, "boson", "{table} must roll back");
    }
    conn.execute_batch("DROP TRIGGER fail_routine_fire_rename")
        .expect("remove failure trigger");
    drop(conn);

    // The published name is already limbus. Repeating the original command
    // must repair the old rows even though the registry rename is a no-op.
    let (retry, _) = orbit_json_with_env(
        &home,
        &home,
        &["workspace", "rename", "boson", "limbus", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert_eq!(retry["id"], "ws_boson");
    assert_eq!(retry["changed"], false);

    // `orbit tool run` warns for retired names whether it keeps the current
    // runtime or opens the selected workspace from another checkout.
    let same_checkout_input = json!({ "id": task_id, "workspace": "boson" }).to_string();
    let same_checkout = run_orbit(
        &repo,
        &home,
        &[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &same_checkout_input,
        ],
        &[],
    );
    assert!(
        same_checkout.status.success(),
        "same-checkout tool run failed: {}",
        String::from_utf8_lossy(&same_checkout.stderr)
    );
    let same_checkout_json: Value = serde_json::from_slice(&same_checkout.stdout)
        .expect("same-checkout tool run should keep stdout as JSON");
    assert_eq!(same_checkout_json["id"], task_id);
    assert_eq!(same_checkout_json["workspace"]["name"], "limbus");
    let same_checkout_stderr = String::from_utf8_lossy(&same_checkout.stderr);
    assert!(
        same_checkout_stderr.contains("boson")
            && same_checkout_stderr.contains("limbus")
            && same_checkout_stderr.contains("ws_boson"),
        "same-checkout tool run should warn on stderr: {same_checkout_stderr}"
    );

    let other_repo = temp.path().join("other-repo");
    git_repo::init(&other_repo);
    let other_workspace_init = run_orbit(
        &other_repo,
        &home,
        &["workspace", "init", "--name", "other"],
        &[],
    );
    assert!(
        other_workspace_init.status.success(),
        "other workspace init failed: {}",
        String::from_utf8_lossy(&other_workspace_init.stderr)
    );
    let other_checkout_input = json!({ "id": task_id, "workspace": "boson" }).to_string();
    let other_checkout = run_orbit(
        &other_repo,
        &home,
        &[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &other_checkout_input,
        ],
        &[],
    );
    assert!(
        other_checkout.status.success(),
        "other-checkout tool run failed: {}",
        String::from_utf8_lossy(&other_checkout.stderr)
    );
    let other_checkout_json: Value = serde_json::from_slice(&other_checkout.stdout)
        .expect("other-checkout tool run should keep stdout as JSON");
    assert_eq!(other_checkout_json["id"], task_id);
    assert_eq!(other_checkout_json["workspace"]["name"], "limbus");
    let other_checkout_stderr = String::from_utf8_lossy(&other_checkout.stderr);
    assert!(
        other_checkout_stderr.contains("boson")
            && other_checkout_stderr.contains("limbus")
            && other_checkout_stderr.contains("ws_boson"),
        "other-checkout tool run should warn on stderr: {other_checkout_stderr}"
    );

    // 1. CLI forwarding: `--workspace boson` resolves cleanly, names `limbus`, and warns on stderr.
    let (shown_old, stderr_old) = orbit_json(
        &home,
        &home,
        &["--workspace", "boson", "workspace", "show", "--json"],
    );
    assert_eq!(shown_old["workspace"]["id"], "ws_boson");
    assert_eq!(shown_old["workspace"]["name"], "limbus");
    assert!(
        stderr_old.contains("boson")
            && stderr_old.contains("limbus")
            && stderr_old.contains("ws_boson"),
        "CLI forwarding warning expected on stderr: {stderr_old}"
    );

    let (listed_old, stderr_list) = orbit_json(
        &home,
        &home,
        &["--workspace", "boson", "task", "list", "--json"],
    );
    assert!(
        listed_old.to_string().contains(&task_id),
        "task list via retired name must return task: {listed_old}"
    );
    assert!(
        stderr_list.contains("boson") && stderr_list.contains("limbus"),
        "task list via retired name must warn on stderr: {stderr_list}"
    );

    // New name resolves with no forwarding warning.
    let (_, stderr_new) = orbit_json(
        &home,
        &home,
        &["--workspace", "limbus", "workspace", "show", "--json"],
    );
    assert!(
        !stderr_new.contains("was renamed to"),
        "new live name should not emit forwarding warning: {stderr_new}"
    );

    // `--host` naming this machine forwards the retired name the same way and
    // prints the same warning to stderr; the live name prints none.
    let (host_old, host_stderr_old) = orbit_json(
        &home,
        &home,
        &[
            "task",
            "show",
            &task_id,
            "--host",
            "owner-host",
            "--workspace",
            "boson",
            "--json",
        ],
    );
    assert_eq!(host_old["id"], task_id);
    assert_eq!(host_old["workspace"]["id"], "ws_boson");
    assert!(
        host_stderr_old.contains(
            "warning: workspace 'boson' was renamed to 'limbus' (ws_boson); forwarding to \
             'limbus' — update references to use 'limbus'"
        ),
        "local `--host` forwarding warning expected on stderr: {host_stderr_old}"
    );
    let (_, host_stderr_new) = orbit_json(
        &home,
        &home,
        &[
            "task",
            "show",
            &task_id,
            "--host",
            "owner-host",
            "--workspace",
            "limbus",
            "--json",
        ],
    );
    assert!(
        !host_stderr_new.contains("was renamed to"),
        "local `--host` with the live name should not warn: {host_stderr_new}"
    );

    // 2. MCP forwarding: calling tools with retired name resolves, returns
    // data, and includes the forwarding warning.
    let mut mcp = McpStdioClient::start(&home, &home);
    let mcp_show = mcp.call_tool_structured(
        "orbit_task_show",
        json!({ "id": task_id, "workspace": "boson" }),
    );
    assert_eq!(mcp_show["id"], task_id);
    assert_eq!(mcp_show["workspace"]["id"], "ws_boson");
    assert_eq!(mcp_show["workspace"]["name"], "limbus");
    let warnings = mcp_show["warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("expected warnings array in MCP response: {mcp_show}"));
    assert!(
        warnings.iter().any(|w| {
            let text = w.as_str().unwrap_or("");
            text.contains("boson") && text.contains("limbus") && text.contains("ws_boson")
        }),
        "expected forwarding warning in MCP warnings: {warnings:?}"
    );

    let mcp_show_new = mcp.call_tool_structured(
        "orbit_task_show",
        json!({ "id": task_id, "workspace": "limbus" }),
    );
    assert_eq!(mcp_show_new["workspace"]["name"], "limbus");
    assert!(
        mcp_show_new.get("warnings").is_none(),
        "live workspace name should not attach forwarding warning: {mcp_show_new}"
    );

    let mcp_list = mcp.call_tool_structured("orbit_task_list", json!({ "workspace": "boson" }));
    assert!(
        mcp_list.to_string().contains(&task_id),
        "MCP task list via retired name must return tasks: {mcp_list}"
    );
    assert!(
        mcp_list["warnings"].as_array().is_some_and(|ws| ws
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("limbus"))),
        "MCP task list via retired name must carry forwarding warning: {mcp_list}"
    );
    drop(mcp);

    // 3. Routine continuity: routine_breakers and routine_fires updated,
    // routine list and attention keep working under the new name.
    let conn = Connection::open(&audit_db).expect("reopen audit.db");
    let breaker_source: String = conn
        .query_row(
            "SELECT source_workspace FROM routine_breakers WHERE routine_name = 'custom-boson-check'",
            [],
            |row| row.get(0),
        )
        .expect("read breaker source_workspace");
    let fire_source: String = conn
        .query_row(
            "SELECT source_workspace FROM routine_fires WHERE routine_name = 'custom-boson-check'",
            [],
            |row| row.get(0),
        )
        .expect("read fire source_workspace");
    assert_eq!(breaker_source, "limbus");
    assert_eq!(fire_source, "limbus");
    drop(conn);

    let (routines_old, routines_stderr) = orbit_json(
        &home,
        &home,
        &["--workspace", "boson", "routine", "list", "--json"],
    );
    assert!(
        routines_stderr.contains("boson") && routines_stderr.contains("limbus"),
        "routine list via retired name must warn on stderr: {routines_stderr}"
    );
    let routines_arr = routines_old["routines"].as_array().expect("routines array");
    let custom = routines_arr
        .iter()
        .find(|r| r["name"] == "custom-boson-check")
        .unwrap_or_else(|| panic!("missing custom routine in {routines_old}"));
    assert_eq!(custom["source"], "limbus");

    // Attention still surfaces the tripped breaker under the new workspace name.
    let (attention, _) = orbit_json_with_env(
        &home,
        &home,
        &["--workspace", "limbus", "attention", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    let items = attention["items"].as_array().expect("attention items");
    assert!(
        items.iter().any(|item| {
            item["kind"] == "routine_tripped"
                && item["workspace"]["id"] == "ws_boson"
                && item["workspace"]["name"] == "limbus"
        }),
        "expected routine_tripped attention item under limbus: {attention}"
    );

    // A second rename carries both sources and the original breaker history.
    let _ = orbit_json_with_env(
        &home,
        &home,
        &["workspace", "rename", "limbus", "third", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    let conn = Connection::open(&audit_db).expect("reopen audit db");
    let breaker: (String, String, i64, String) = conn.query_row(
        "SELECT source_workspace, state, trips, last_run_id FROM routine_breakers WHERE routine_name = 'custom-boson-check'",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).expect("read breaker history");
    assert_eq!(breaker, ("third".into(), "open".into(), 3, "jrun-1".into()));
    let fire: (String, String) = conn.query_row(
        "SELECT source_workspace, run_id FROM routine_fires WHERE routine_name = 'custom-boson-check'",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).expect("read fire history");
    assert_eq!(fire, ("third".into(), "jrun-1".into()));
    drop(conn);
    let (attention, _) = orbit_json_with_env(
        &home,
        &home,
        &["--workspace", "third", "attention", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert!(
        attention["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| {
                item["kind"] == "routine_tripped"
                    && item["workspace"]["id"] == "ws_boson"
                    && item["workspace"]["name"] == "third"
            })),
        "breaker must remain visible after both renames: {attention}"
    );

    // A later rename also repairs a failed migration without an intervening retry.
    let conn = Connection::open(&audit_db).expect("open audit.db");
    conn.execute_batch(
        "CREATE TRIGGER fail_routine_fire_rename BEFORE UPDATE OF source_workspace ON routine_fires
         BEGIN SELECT RAISE(ABORT, 'injected migration failure'); END;",
    )
    .expect("install failure trigger");
    drop(conn);
    let _ = orbit_json_with_env(
        &home,
        &home,
        &["workspace", "rename", "third", "fourth", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    let conn = Connection::open(&audit_db).expect("open audit.db");
    conn.execute_batch("DROP TRIGGER fail_routine_fire_rename")
        .expect("remove failure trigger");
    drop(conn);
    let _ = orbit_json_with_env(
        &home,
        &home,
        &["workspace", "rename", "fourth", "fifth", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    let conn = Connection::open(&audit_db).expect("open audit.db");
    let breaker: (String, String, i64, String) = conn.query_row(
        "SELECT source_workspace, state, trips, last_run_id FROM routine_breakers WHERE routine_name = 'custom-boson-check'",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).expect("read recovered breaker");
    assert_eq!(breaker, ("fifth".into(), "open".into(), 3, "jrun-1".into()));
    let fire: (String, String) = conn.query_row(
        "SELECT source_workspace, run_id FROM routine_fires WHERE routine_name = 'custom-boson-check'",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).expect("read recovered fire");
    assert_eq!(fire, ("fifth".into(), "jrun-1".into()));
    drop(conn);
    let (attention, _) = orbit_json_with_env(
        &home,
        &home,
        &["--workspace", "fifth", "attention", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert!(
        attention["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| {
                item["kind"] == "routine_tripped"
                    && item["workspace"]["id"] == "ws_boson"
                    && item["workspace"]["name"] == "fifth"
            })),
        "breaker must remain visible after onward recovery: {attention}"
    );
}

#[test]
fn two_host_replica_publication_binding_and_dashboard_survive_rename() {
    // Disposable two-host fleet (`local` acts as replica host, `owner` acts as owner host)
    // plus a live dashboard server and a bare Git publication repo.
    let fleet = Fleet::new();
    let owner = fleet.install("owner", "owner", "OW");
    fleet.route("owner", &owner, "plain");

    // Create a portable Git remote URL and a bare publication repository reachable via fake SSH.
    let source_remote = "https://github.com/example/boson.git";
    let pub_repo = owner.home.join("pub-bare.git");
    let init_bare = Command::new("git")
        .args(["init", "--bare", "-b", "main"])
        .arg(&pub_repo)
        .output()
        .expect("git init --bare");
    assert!(init_bare.status.success(), "bare pub repo");
    let fake_ssh = owner.home.join("publication-test-ssh");
    fs::write(
        &fake_ssh,
        "#!/bin/sh\ncase \"$*\" in\n  *git-upload-pack*) exec git-upload-pack \"$PUBLICATION_TEST_REPO\" ;;\n  *git-receive-pack*) exec git-receive-pack \"$PUBLICATION_TEST_REPO\" ;;\nesac\nexit 2\n",
    )
    .expect("write fake ssh");
    fs::set_permissions(&fake_ssh, fs::Permissions::from_mode(0o700)).expect("chmod fake ssh");
    let pub_url = "ssh://publication.test/boson-tasks.git";
    let fake_ssh_str = fake_ssh.to_string_lossy().into_owned();
    let pub_repo_str = pub_repo.to_string_lossy().into_owned();
    let pub_env = [
        ("ORBIT_OPERATOR", "1"),
        ("GIT_SSH", fake_ssh_str.as_str()),
        ("GIT_SSH_VARIANT", "ssh"),
        ("PUBLICATION_TEST_REPO", pub_repo_str.as_str()),
    ];

    // Register workspace `boson` on the owner host with a portable source remote.
    let owner_repo = owner.home.join("boson");
    git_repo::init(&owner_repo);
    git_repo::run(&owner_repo, &["remote", "add", "origin", source_remote]);
    let owner_init = run_orbit(
        &owner_repo,
        &owner.home,
        &["workspace", "init", "--name", "boson"],
        &[],
    );
    assert!(
        owner_init.status.success(),
        "owner workspace init: {}",
        String::from_utf8_lossy(&owner_init.stderr)
    );

    // Seed a task and bind task publication on the owner host.
    let (task1, _) = orbit_json(
        &owner_repo,
        &owner.home,
        &[
            "task",
            "add",
            "--title",
            "Task before rename",
            "--complexity",
            "low",
            "--json",
        ],
    );
    let task1_id = task1["id"].as_str().expect("task1 id").to_string();

    let bind = run_orbit(
        &owner_repo,
        &owner.home,
        &[
            "workspace",
            "publication",
            "bind",
            "--remote",
            pub_url,
            "--publication-id",
            "pub_boson_1",
            "--branch",
            "orbit-tasks",
        ],
        &pub_env,
    );
    assert!(
        bind.status.success(),
        "publication bind failed: {}",
        String::from_utf8_lossy(&bind.stderr)
    );
    let pub1 = run_orbit(
        &owner_repo,
        &owner.home,
        &["task", "publication", "publish", "--json"],
        &pub_env,
    );
    assert!(
        pub1.status.success(),
        "initial publication publish failed: {}",
        String::from_utf8_lossy(&pub1.stderr)
    );

    // Start the dashboard on the replica host (`fleet.local`) and register a replica checkout
    // of `boson` BEFORE the rename.
    let replica_repo: PathBuf = {
        let p = fleet.local.home.join("boson-replica");
        git_repo::init(&p);
        git_repo::run(&p, &["remote", "add", "origin", source_remote]);
        p.canonicalize().expect("canonical replica")
    };
    let replica_dashboard = Dashboard::start(&fleet, true);
    let reg_before = ok(replica_dashboard.send(
        "POST",
        "/api/workspaces",
        Some(json!({
            "root": replica_repo,
            "owner": owner.machine_id,
            "owner_ssh": "owner",
            "workspace": {
                "id": "ws_boson",
                "name": "boson",
                "base_branch": "main",
                "ship_mode": "pr",
                "git_remote": source_remote,
            }
        })),
    ));
    assert_eq!(reg_before["outcome"], "registered");
    assert_eq!(reg_before["workspace_id"], "ws_boson");
    assert_eq!(reg_before["name"], "boson");

    // Start a live dashboard on the owner host BEFORE rename and verify it shows `boson`.
    let owner_dashboard = start_standalone_dashboard(&owner.home, &owner_repo);
    let ws_before = owner_dashboard.get_json("/api/workspaces");
    assert!(
        ws_before
            .as_array()
            .expect("workspaces array")
            .iter()
            .any(|w| w["id"] == "ws_boson" && w["name"] == "boson"),
        "dashboard should show boson before rename: {ws_before}"
    );

    // Rename `boson` -> `limbus` on the owner host.
    let (renamed, _) = orbit_json_with_env(
        &owner.home,
        &owner.home,
        &["workspace", "rename", "boson", "limbus", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert_eq!(renamed["id"], "ws_boson");
    assert_eq!(renamed["name"], "limbus");
    assert_eq!(renamed["retired_names"], json!(["boson"]));

    // Dashboard refreshes automatically without restart and shows the new name `limbus`.
    let ws_after = owner_dashboard.get_json("/api/workspaces");
    assert!(
        ws_after
            .as_array()
            .expect("workspaces array")
            .iter()
            .any(|w| w["id"] == "ws_boson" && w["name"] == "limbus"),
        "dashboard should show limbus after rename: {ws_after}"
    );
    let tasks_after = owner_dashboard.get_json("/api/tasks?workspace=ws_boson");
    assert!(
        tasks_after.to_string().contains(&task1_id),
        "dashboard tasks under ws_boson remain accessible after rename: {tasks_after}"
    );

    // Publication binding on owner keeps working under both new and retired names.
    let (pub_show_old, pub_stderr) = orbit_json(
        &owner.home,
        &owner.home,
        &[
            "--workspace",
            "boson",
            "workspace",
            "publication",
            "show",
            "--json",
        ],
    );
    assert_eq!(pub_show_old["publication_id"], "pub_boson_1");
    assert!(
        pub_stderr.contains("boson") && pub_stderr.contains("limbus"),
        "publication show via retired name must warn: {pub_stderr}"
    );
    let _ = orbit_json(
        &owner_repo,
        &owner.home,
        &[
            "task",
            "add",
            "--title",
            "Task after rename",
            "--complexity",
            "low",
            "--json",
        ],
    );
    let pub2 = run_orbit(
        &owner.home,
        &owner.home,
        &[
            "--workspace",
            "limbus",
            "task",
            "publication",
            "publish",
            "--json",
        ],
        &pub_env,
    );
    assert!(
        pub2.status.success(),
        "publication publish after rename failed: {}",
        String::from_utf8_lossy(&pub2.stderr)
    );

    // Seed host-local routine state on the replica host under the pre-rename name, as a tripped
    // breaker and its fire history would sit there.
    let replica_db = fleet.local.home.join(".orbit/orbit.db");
    if !replica_db.exists() {
        let _ = orbit_json(
            &fleet.local.home,
            &fleet.local.home,
            &["routine", "list", "--json"],
        );
    }
    let conn = Connection::open(&replica_db).expect("open replica orbit.db");
    conn.execute(
        "INSERT OR REPLACE INTO routine_breakers \
         (routine_name, source_workspace, state, error_class, last_run_id, tripped_at, trips, updated_at) \
         VALUES ('boson-check', 'boson', 'open', 'failed', 'jrun-1', '2026-12-06T00:00:00Z', 3, '2026-12-06T00:00:00Z')",
        [],
    )
    .expect("seed replica routine breaker");
    conn.execute(
        "INSERT OR REPLACE INTO routine_fires \
         (routine_name, slot, attempt, state, run_id, source_workspace, created_at, updated_at) \
         VALUES ('boson-check', '2026-12-06T00:00:00Z', 1, 'failed', 'jrun-1', 'boson', '2026-12-06T00:00:00Z', '2026-12-06T00:00:00Z')",
        [],
    )
    .expect("seed replica routine fire");
    drop(conn);

    let registry_path = workspace_registry::registry_path_for(&fleet.local.home.join(".orbit"));
    let mut registry = workspace_registry::load_registry_from(&registry_path)
        .expect("load registry before collision");
    let mut other = workspace_registry::find_workspace_by_id(&registry, "ws_boson")
        .expect("registered replica")
        .clone();
    other.id = "ws_other".into();
    other.name = "other".into();
    other.retired_names = vec!["reserved-on-replica".into()];
    workspace_registry::register_workspace(&mut registry, other).expect("register retired forward");
    workspace_registry::save_registry_to(&registry, &registry_path)
        .expect("save collision fixture");
    let original_registry = fs::read(&registry_path).expect("read registry before sync");
    let routine_sources = || {
        let conn = Connection::open(&replica_db).expect("reopen replica orbit.db");
        ["routine_breakers", "routine_fires"].map(|table| {
            conn.query_row(
                &format!(
                    "SELECT source_workspace, updated_at FROM {table} \
                     WHERE routine_name = 'boson-check'"
                ),
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .expect("read replica routine row")
        })
    };
    let sync = |name, dry_run| {
        replica_dashboard.send(
            "POST",
            "/api/workspaces",
            Some(json!({
                "root": replica_repo,
                "owner": owner.machine_id,
                "dry_run": dry_run,
                "workspace": {
                    "id": "ws_boson",
                    "name": name,
                    "retired_names": ["boson"],
                    "base_branch": "main",
                    "ship_mode": "pr",
                    "git_remote": source_remote,
                }
            })),
        )
    };
    let original_sources = routine_sources();
    let preview = sync("reserved-on-replica", true);
    let applied = sync("reserved-on-replica", false);
    assert_eq!(
        fs::read(&registry_path).expect("read registry after refusal"),
        original_registry
    );
    assert_eq!(
        routine_sources(),
        original_sources,
        "refusal must preserve breaker and fire rows (preview {preview:?}, apply {applied:?})"
    );
    for reply in [preview, applied] {
        let body = refused(reply, 400, "invalid_input");
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|message| message.contains("retired forward")
                    && message.contains("reserved-on-replica")
                    && message.contains("ws_other")),
            "{body}"
        );
    }

    // Reconcile the existing replica on the second host with the owner's renamed workspace record
    // (proving `id != canonical_workspace_id(name)` is accepted and updates name + retired_names).
    let reg_synced = ok(sync("limbus", false));
    assert_eq!(reg_synced["workspace_id"], "ws_boson");
    assert_eq!(reg_synced["name"], "limbus");

    // Verify replica registry and retired-name forwarding on the second host.
    let replica_reg = workspace_registry::load_registry_from(
        &workspace_registry::registry_path_for(&fleet.local.home.join(".orbit")),
    )
    .expect("load replica registry");
    let replica_ws = workspace_registry::find_workspace_by_id(&replica_reg, "ws_boson")
        .expect("ws_boson on replica");
    assert_eq!(replica_ws.name, "limbus");
    assert_eq!(replica_ws.retired_names, vec!["boson"]);

    let (replica_show, replica_stderr) = orbit_json(
        &fleet.local.home,
        &fleet.local.home,
        &["--workspace", "boson", "workspace", "show", "--json"],
    );
    assert_eq!(replica_show["workspace"]["id"], "ws_boson");
    assert_eq!(replica_show["workspace"]["name"], "limbus");
    assert!(
        replica_stderr.contains("boson") && replica_stderr.contains("limbus"),
        "replica CLI forwarding warning expected: {replica_stderr}"
    );

    // `--host owner --workspace boson` from the replica host reads the owner's
    // live list, forwards the retired name there, and prints the standard
    // warning naming that host to stderr; the live name prints none.
    let host_show = |workspace: &str| {
        let args = [
            "task",
            "show",
            task1_id.as_str(),
            "--host",
            "owner",
            "--workspace",
            workspace,
            "--json",
        ];
        let output = fleet.orbit(&fleet.local.home, &args);
        assert!(
            output.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let shown: Value = serde_json::from_slice(&output.stdout).expect("task show JSON");
        (shown, String::from_utf8_lossy(&output.stderr).into_owned())
    };
    let (remote_old, remote_stderr_old) = host_show("boson");
    assert_eq!(remote_old["id"], task1_id.as_str());
    assert_eq!(remote_old["workspace"]["name"], "limbus");
    assert!(
        remote_stderr_old.contains(
            "warning: host 'owner': workspace 'boson' was renamed to 'limbus' (ws_boson); \
             forwarding to 'limbus' — update references to use 'limbus'"
        ),
        "remote `--host` forwarding warning expected on stderr: {remote_stderr_old}"
    );
    let (_, remote_stderr_new) = host_show("limbus");
    assert!(
        !remote_stderr_new.contains("was renamed to"),
        "remote `--host` with the live name should not warn: {remote_stderr_new}"
    );

    // Host-local routine state followed the rename, so the open breaker stays in attention.
    assert!(
        routine_sources()
            .iter()
            .all(|(source, _)| source == "limbus")
    );
    let (attention, _) = orbit_json_with_env(
        &fleet.local.home,
        &fleet.local.home,
        &["--workspace", "limbus", "attention", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert!(
        attention["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| {
                item["kind"] == "routine_tripped"
                    && item["workspace"]["id"] == "ws_boson"
                    && item["workspace"]["name"] == "limbus"
            })),
        "open breaker must stay visible in replica attention after rename: {attention}"
    );

    // Also verify the replica dashboard reflects `limbus`.
    let (_, replica_ws_list) = replica_dashboard.send("GET", "/api/workspaces", None);
    assert!(
        replica_ws_list
            .as_array()
            .expect("replica workspaces")
            .iter()
            .any(|w| w["id"] == "ws_boson" && w["name"] == "limbus"),
        "replica dashboard should show limbus: {replica_ws_list}"
    );
}

fn start_standalone_dashboard(home: &Path, cwd: &Path) -> StandaloneDashboard {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    let base_url = format!("http://127.0.0.1:{port}");
    let bin = assert_cmd::cargo::cargo_bin!("orbit");
    let mut cmd = Command::new(bin);
    test_env::clear_inherited_authority(|name| {
        cmd.env_remove(name);
    });
    cmd.current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("ORBIT_SKIP_HOST_PREREQUISITES", "1")
        .env_remove("RUST_LOG")
        .args([
            "web",
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--no-open",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = ChildGuard::new(cmd.spawn().expect("spawn orbit web serve"));
    let client = reqwest::blocking::Client::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        if let Ok(resp) = client.get(format!("{base_url}/api/workspaces")).send()
            && resp.status().is_success()
        {
            return StandaloneDashboard {
                _child: child,
                base_url,
            };
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("standalone dashboard at {base_url} did not become ready in time");
}
