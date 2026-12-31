//! Production MCP round trips over real stdio and TCP transports, through
//! workspace resolution, Run and persistent stores in private roots.
//! The tools/list snapshot guards the breaking agent schema (RELEASING.md).
#![allow(missing_docs)]
// tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

mod act_show;
mod desktop;
mod internal_drain;
#[cfg(unix)]
mod lost_reply;
mod permalink_url;
mod plugins;
mod provenance;
mod repilot;
mod resident_control;
mod review_stop;
mod roles;
mod root_selection;
#[cfg(unix)]
mod routine_outputs;
mod search;
mod serving_hosts;
mod task_show_write_lock;
mod tool_input_hints;
mod transport_operations;
mod upgrade;
#[cfg(unix)]
mod worker_routing;
mod workflow_ship_mode;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod workspace_authority;
mod workspace_listing;

use orbit_common::test_env;
use orbit_core::app::task;
use orbit_types::workflow::ResidentRight;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use tempfile::{TempDir, tempdir};

use crate::bound_server::{Announcement, BoundServer};
use crate::child_guard::ChildGuard;

/// Scenario-row table: each entry is a scenario function whose own name is its recorded row label.
macro_rules! rows {
    ($($func:ident),+ $(,)?) => { run_rows(&[$((stringify!($func), $func as fn())),+]) };
}

#[cfg(unix)]
macro_rules! bool_rows {
    ($($func:ident),+ $(,)?) => {
        run_bool_rows(&[$((stringify!($func), $func as fn() -> bool)),+])
    };
}

/// Assert JSON pointer values on `val` without multi-line slice/tuple boilerplate.
macro_rules! check_ptrs {
    ($val:expr, $($ptr:expr => $want:expr),+ $(,)?) => {
        assert_pointers(&$val, &[$(($ptr, json!($want))),+])
    };
}

const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);

/// Synthetic Claude worker credential for stub providers on macOS [ORB-15154] (not a real token).
const FIXTURE_CLAUDE_WORKER_TOKEN: &str = "fixture-claude-worker-token";

const FIXTURE_CLAUDE_WORKER_TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// Path of the checked-in `tools/list` snapshot, relative to the crate root.
const SNAPSHOT_RELATIVE_PATH: &str = "tests/snapshots/mcp_tools_list.json";

/// The SSH session marker every remote-originated scenario presents.
const SSH_ENV: (&str, &str) = ("SSH_CONNECTION", "192.0.2.8 43100 198.51.100.2 22");

/// The one `workspace` description every advertised selector uses.
const SHARED_WORKSPACE_DESCRIPTION: &str = "Workspace selector from orbit_workspace_list.";

/// Child `RUST_LOG` for the task-show stderr check: silence lock-wait warnings whose path can name
/// the workspace directory (ORB-29891) while keeping all other warnings enabled.
const TASK_SHOW_STDERR_LOG_FILTER: &str = "warn,orbit.common.fs.file_lock=off";

struct McpWorkspace {
    _temp: TempDir,
    home: PathBuf,
    work: PathBuf,
}

impl McpWorkspace {
    fn init() -> Self {
        Self::init_with_workspace_name("mcp-roundtrip")
    }

    fn init_replica_of(owner_id: &str) -> Self {
        let args = &["--role", "replica", "--owner", owner_id];
        Self::init_with_task_prefix("mcp-roundtrip", args, "TST")
    }

    fn init_with_workspace_name(workspace_name: &str) -> Self {
        Self::init_with_task_prefix(workspace_name, &[], "TST")
    }

    fn init_with_task_prefix(name: &str, extra_args: &[&str], prefix: &str) -> Self {
        Self::init_in(tempdir().expect("tempdir"), name, extra_args, prefix)
    }

    #[cfg(unix)]
    fn init_for_broker() -> Self {
        let root = test_env::short_socket_temp_dir(
            "home/.orbit/state/plugin-broker/0000000000000000/broker.sock",
        );
        let temp = tempfile::tempdir_in(root).expect("short tempdir");
        test_env::harden_dir_chain(temp.path(), "home/.orbit/state");
        Self::init_in(temp, "mcp-roundtrip", &[], "TST")
    }

    fn init_in(temp: TempDir, name: &str, extra_args: &[&str], prefix: &str) -> Self {
        let (home, work) = (temp.path().join("home"), temp.path().join("work"));
        fs::create_dir_all(&home).expect("create home");
        fs::create_dir_all(&work).expect("create work");
        // Resolve symlinks (macOS `/var`) so `work` matches Orbit's registered checkout path.
        let work = work.canonicalize().expect("resolve work");

        plant_agent_cli_stub(&Self::stub_bin_dir(&home), "codex");
        crate::git_repo::run(&work, &["init", "--quiet"]);
        assert!(work.join(".git").is_dir(), "fixture needs its own git repo");

        let mut init = argv("init --non-interactive --skip-host-prerequisites");
        init.extend([
            "--machine-name",
            "mcp-roundtrip-host",
            "--task-prefix",
            prefix,
        ]);
        orbit_ok(Self::orbit_command(&work, &home).args(init));
        let mut ws_args = vec!["workspace", "init", "--name", name];
        ws_args.extend_from_slice(extra_args);
        orbit_ok(Self::orbit_command(&work, &home).args(ws_args));
        Self {
            _temp: temp,
            home,
            work,
        }
    }

    fn served() -> (Self, McpClient) {
        Self::served_with(&[])
    }

    fn served_with(args: &[&str]) -> (Self, McpClient) {
        let workspace = Self::init();
        let client = workspace.serve_with_args(args);
        (workspace, client)
    }

    fn federated() -> (Self, McpClient) {
        let workspace = Self::init();
        let client = federated_client(&workspace);
        (workspace, client)
    }

    fn stub_bin_dir(home: &Path) -> PathBuf {
        home.join("stub-bin")
    }

    fn orbit_command(work: &Path, home: &Path) -> Command {
        Self::orbit_program_command(Path::new(env!("CARGO_BIN_EXE_orbit")), work, home)
    }

    fn orbit_program_command(program: &Path, work: &Path, home: &Path) -> Command {
        let mut command = Command::new(program);
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(work)
            .env("PATH", stub_first_path(&Self::stub_bin_dir(home)))
            .env("HOME", home)
            .env("USERPROFILE", home);
        command
    }

    fn with_task(title: &str) -> (Self, McpClient, String) {
        let workspace = Self::init();
        let task_id = author_task(&workspace, title);
        let client = workspace.serve();
        (workspace, client, task_id)
    }

    fn cmd(&self) -> Command {
        Self::orbit_command(&self.work, &self.home)
    }

    fn run_ok(&self, args: &[&str]) -> Output {
        cli_ok(&self.work, &self.home, args)
    }

    fn run(&self, args: &[&str]) -> Output {
        cli(&self.work, &self.home, args)
    }

    fn run_json(&self, args: &[&str]) -> Value {
        stdout_json(&self.run_ok(args))
    }

    fn tool_ok(&self, tool: &str, input: Value) -> Output {
        tool_ok_at(&self.work, &self.home, tool, input)
    }

    fn tool_json(&self, tool: &str, input: Value) -> Value {
        stdout_json(&self.tool_ok(tool, input))
    }

    fn store(&self) -> Connection {
        Connection::open(self.home.join(".orbit/orbit.db")).expect("open fixture store")
    }

    fn scratch(&self, name: &str) -> PathBuf {
        let path = self.home.join(name);
        fs::create_dir_all(&path).expect("create fixture launch dir");
        path
    }

    fn ssh_log(&self) -> PathBuf {
        let log = self.home.join("ssh-invocations.log");
        plant_ssh_stub(&Self::stub_bin_dir(&self.home), &log);
        log
    }

    fn append_config(&self, workspace_layer: bool, extra: &str) {
        let path = (if workspace_layer {
            &self.work
        } else {
            &self.home
        })
        .join(".orbit/config.toml");
        let mut raw = fs::read_to_string(&path).unwrap_or_default();
        raw.push_str(extra);
        fs::write(path, raw).expect("write fixture config");
    }

    fn add_crew(&self, name: &str, model: &str) {
        let block = format!("\n[crews.{name}]\nprovider = \"codex\"\nmodel = \"{model}\"\n");
        self.append_config(false, &block);
    }

    fn remote_from_scratch(&self, name: &str) -> (McpClient, Value) {
        let child = Self::orbit_command(&self.scratch("server-scratch"), &self.home)
            .args(argv("mcp serve --remote-caller-machine-id hm_caller"))
            .env(SSH_ENV.0, SSH_ENV.1)
            .spawn_piped();
        let params = McpClient::initialize_params(name, Some("ws_mcp-roundtrip"));
        McpClient::initialized(child, params)
    }

    fn serve_agent(&self, script: &str, args: &[&str], env: &[(&str, &str)]) -> McpClient {
        plant_both_providers(self, script);
        let resources = self.home.join(".orbit/resources");
        for provider in ["codex", "claude"] {
            let path = resources.join(format!("executors/{provider}.yaml"));
            let mut exec: serde_yaml::Value =
                serde_yaml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            exec["spec"]["sandbox"] = serde_yaml::Value::String("off".to_string());
            fs::write(path, serde_yaml::to_string(&exec).unwrap()).unwrap();
        }
        fs::write(
            resources.join("activities/historical_invocation.yaml"),
            "schemaVersion: 2\nkind: Activity\nmetadata:\n  name: historical_invocation\nspec:\n\
             \x20 type: agent_loop\n  description: Exercise ordinary invocation observation.\n\
             \x20 instruction: Return the fixture response envelope.\n\
             \x20 require_completion_envelope: true\n  require_response_envelope: true\n\
             \x20 wall_clock_timeout_seconds: 30\n",
        )
        .unwrap();
        fs::write(
            resources.join("jobs/historical_invocation.yaml"),
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: agent_invoke_pipeline\nspec:\n\
             \x20 state: enabled\n  kind: workflow\n  steps:\n\
             \x20   - id: invoke\n      target: activity:historical_invocation\n",
        )
        .unwrap();
        admit_fixture_claude_worker_token(self);
        let mut env = env.to_vec();
        env.push((FIXTURE_CLAUDE_WORKER_TOKEN_ENV, FIXTURE_CLAUDE_WORKER_TOKEN));
        self.serve_with_args_and_env(args, &env)
    }

    fn serve_managed(&self, run_id: &str, activity_tools: &str) -> McpClient {
        self.serve_with_args_and_env(
            &[],
            &[
                ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
                ("ORBIT_RUN_ID", run_id),
                ("ORBIT_AGENT_NAME", "codex"),
                ("ORBIT_AGENT_MODEL", "gpt-6-sol"),
                ("ORBIT_TASK_ACTOR_KIND", "agent"),
                ("ORBIT_ACTIVITY_TOOLS", activity_tools),
            ],
        )
    }

    fn serve_from(&self, cwd: &Path, name: &str, bound: Option<&str>) -> McpClient {
        handshake(
            Self::orbit_command(cwd, &self.home).args(["mcp", "serve"]),
            name,
            bound,
        )
    }

    fn serve(&self) -> McpClient {
        self.serve_with_args(&[])
    }

    fn serve_with_args(&self, extra_args: &[&str]) -> McpClient {
        self.serve_with_args_and_env(extra_args, &[])
    }

    fn serve_with_args_and_env(&self, extra_args: &[&str], env: &[(&str, &str)]) -> McpClient {
        let mut args = vec!["mcp", "serve"];
        args.extend_from_slice(extra_args);
        let mut cmd = Self::orbit_command(&self.work, &self.home);
        cmd.env_remove("CLAUDE_CODE_OAUTH_TOKEN");
        cmd.env_remove("ANTHROPIC_API_KEY");
        for (key, value) in env {
            cmd.env(key, value);
        }
        let mut client = McpClient::new(cmd.args(args).spawn_piped());
        self.initialize(&mut client);
        client
    }

    fn serve_logging_runtime_opens(&self, log_path: &Path) -> McpClient {
        let log = fs::File::create(log_path).expect("create server log");
        let child = Self::orbit_command(&self.work, &self.home)
            .args(["mcp", "serve"])
            .env("RUST_LOG", "orbit.mcp.runtime=debug")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log))
            .spawn()
            .map(ChildGuard::new)
            .expect("spawn orbit mcp serve");
        let mut client = McpClient::new(child);
        self.initialize(&mut client);
        client
    }

    fn listen(&self) -> (McpClient<BoundServer>, SocketAddr) {
        let (mut client, addr) = self.listen_client(&[]);
        self.initialize(&mut client);
        (client, addr)
    }

    fn listen_client(&self, extra_args: &[&str]) -> (McpClient<BoundServer>, SocketAddr) {
        let mut cmd = Self::orbit_command(&self.work, &self.home);
        cmd.args(["mcp", "listen"])
            .args(extra_args)
            .arg("127.0.0.1:0")
            .env("RUST_LOG", "info");
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = BoundServer::spawn(&mut cmd, Announcement::Mcp).expect("spawn listen");
        let addr = child.wait_for_address(RESPONSE_TIMEOUT).expect("MCP bind");
        (
            McpClient::over_tcp(child, TcpStream::connect(addr).expect("connect")),
            addr,
        )
    }

    fn initialize<C>(&self, client: &mut McpClient<C>) {
        let params =
            McpClient::initialize_params("orbit-mcp-roundtrip-test", Some(utf8(&self.work)));
        let res = &client.initialize(params)["result"];
        check_ptrs!(res, "/protocolVersion" => "2025-06-18", "/serverInfo/name" => "orbit-mcp");
        assert!(res["capabilities"]["tools"].is_object(), "{res}");
    }
}

trait SpawnPiped {
    fn spawn_piped(&mut self) -> ChildGuard;
}

impl SpawnPiped for Command {
    fn spawn_piped(&mut self) -> ChildGuard {
        self.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map(ChildGuard::new)
            .expect("spawn orbit mcp serve")
    }
}

type Row = (&'static str, fn());

#[cfg(unix)]
type BoolRow = (&'static str, fn() -> bool);

struct McpClient<C = ChildGuard> {
    child: C,
    writer: Box<dyn Write + Send>,
    lines: Receiver<String>,
    next_id: i64,
}

impl McpClient {
    fn initialized(child: ChildGuard, params: Value) -> (Self, Value) {
        let mut client = Self::new(child);
        let response = client.initialize(params);
        (client, response)
    }

    fn new(mut child: ChildGuard) -> Self {
        let stdin = child.stdin.take().expect("child stdin");
        let stdout = child.stdout.take().expect("child stdout");
        Self::over_streams(child, Box::new(stdin), Box::new(stdout))
    }

    fn initialize_params(name: &str, workspace: Option<&str>) -> Value {
        let mut params = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": name, "version": "0" },
        });
        if let Some(ws) = workspace {
            params["_meta"] = json!({ "orbit": { "workspace": ws } });
        }
        params
    }
}

impl<C> McpClient<C> {
    fn over_tcp(child: C, stream: TcpStream) -> Self {
        let reader = stream.try_clone().expect("clone MCP socket");
        Self::over_streams(child, Box::new(stream), Box::new(reader))
    }

    fn over_streams(child: C, writer: Box<dyn Write + Send>, reader: Box<dyn Read + Send>) -> Self {
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(reader).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            writer,
            lines,
            next_id: 0,
        }
    }

    fn initialize(&mut self, params: Value) -> Value {
        let response = self.request("initialize", params);
        self.notify("notifications/initialized");
        response
    }

    fn send(&mut self, message: &Value) {
        let mut line = serde_json::to_string(message).expect("serialize message");
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .expect("write server");
        self.writer.flush().expect("flush server");
    }

    fn notify(&mut self, method: &str) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method }));
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let mut msg = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if !params.is_null() {
            msg["params"] = params;
        }
        self.send(&msg);
        loop {
            let line = self
                .lines
                .recv_timeout(RESPONSE_TIMEOUT)
                .unwrap_or_else(|err| {
                    panic!("no response to `{method}` (id {id}) within timeout: {err}")
                });
            if line.trim().is_empty() {
                continue;
            }
            let res: Value = serde_json::from_str(line.trim())
                .unwrap_or_else(|err| panic!("invalid JSON ({err}): {line}"));
            if res.get("id").and_then(Value::as_i64) == Some(id) {
                return res;
            }
        }
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let res = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        res.get("result")
            .cloned()
            .unwrap_or_else(|| panic!("tools/call `{name}` returned no result: {res}"))
    }

    fn checked_tool_result(&mut self, name: &str, arguments: Value, is_error: bool) -> Value {
        let res = self.call_tool(name, arguments);
        assert_eq!(res["isError"], is_error, "`{name}`: {res}");
        res.get("structuredContent")
            .cloned()
            .unwrap_or_else(|| panic!("`{name}` missing structuredContent: {res}"))
    }

    fn call_tool_ok(&mut self, name: &str, arguments: Value) -> Value {
        self.checked_tool_result(name, arguments, false)
    }

    fn call_tool_err(&mut self, name: &str, arguments: Value) -> Value {
        self.checked_tool_result(name, arguments, true)
    }

    #[track_caller]
    fn assert_tool_error(&mut self, name: &str, arguments: Value, code: &str) -> Value {
        let error = self.call_tool_err(name, arguments.clone());
        assert_eq!(error["code"], code, "{name} {arguments}: {error}");
        error
    }

    fn ok(&mut self, name: &str, args: Value) -> Value {
        self.call_tool_ok(name, args)
    }

    fn err(&mut self, name: &str, args: Value) -> Value {
        self.call_tool_err(name, args)
    }

    #[track_caller]
    fn err_code(&mut self, name: &str, args: Value, code: &str) -> Value {
        self.assert_tool_error(name, args, code)
    }

    #[track_caller]
    fn err_parts(&mut self, name: &str, args: Value, code: &str, parts: &[&str]) -> Value {
        let error = self.assert_tool_error(name, args, code);
        assert_message_parts(&error, parts);
        error
    }

    #[track_caller]
    fn err_msg(&mut self, name: &str, args: Value, parts: &[&str]) -> Value {
        let error = self.call_tool_err(name, args);
        assert_message_parts(&error, parts);
        error
    }

    fn tools_list(&mut self) -> Value {
        self.request("tools/list", Value::Null)
    }

    fn listed_tools(&mut self) -> Vec<Value> {
        self.tools_list()["result"]["tools"]
            .as_array()
            .expect("tools")
            .clone()
    }

    fn listed_tool(&mut self, name: &str) -> Value {
        find_tool(&self.listed_tools(), name).clone()
    }

    fn advertised(&mut self) -> BTreeSet<String> {
        tool_names(&self.tools_list())
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    fn first_selector(&mut self) -> String {
        let listed = self.ok("orbit_workspace_list", json!({}));
        array_of(&listed, "workspaces")[0]["selector"]
            .as_str()
            .expect("selector")
            .to_string()
    }

    fn task_list(&mut self, args: Value) -> Value {
        self.ok("orbit_task_list", args)
    }

    fn update_task(&mut self, id: &str, fields: Value) -> Value {
        self.ok("orbit_task_update", merged(json!({ "id": id }), fields))
    }

    fn add_task_with(&mut self, title: &str, fields: Value) -> Value {
        let base = json!({ "title": title, "description": title, "complexity": "low" });
        self.ok("orbit_task_add", merged(base, fields))
    }

    fn add_task_err(&mut self, title: &str, fields: Value) -> Value {
        let base = json!({ "title": title, "description": title, "complexity": "low" });
        self.err("orbit_task_add", merged(base, fields))
    }

    fn show_task(&mut self, id: &str) -> Value {
        self.ok("orbit_task_show", json!({ "id": id }))
    }

    fn add_task(&mut self, title: &str, description: &str) -> String {
        id_of(&self.add_task_full(title, description))
    }

    fn add_task_full(&mut self, title: &str, desc: &str) -> Value {
        self.ok(
            "orbit_task_add",
            json!({ "title": title, "description": desc, "complexity": "low", "model": "codex" }),
        )
    }
}

fn handshake(command: &mut Command, name: &str, workspace: Option<&str>) -> McpClient {
    let params = McpClient::initialize_params(name, workspace);
    let (client, init) = McpClient::initialized(command.spawn_piped(), params);
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    client
}

fn plant_agent_cli_stub(bin: &Path, name: &str) {
    fs::create_dir_all(bin).expect("create stub dir");
    write_exec(&bin.join(name), "#!/bin/sh\nexit 0\n");
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).expect("write script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod script");
    }
}

fn admit_fixture_claude_worker_token(workspace: &McpWorkspace) {
    let ws_cfg = workspace.work.join(".orbit/config.toml");
    let path = if ws_cfg.is_file() {
        ws_cfg
    } else {
        workspace.home.join(".orbit/config.toml")
    };
    let raw = fs::read_to_string(&path).unwrap_or_default();
    let updated = ensure_pass_contains(&raw, FIXTURE_CLAUDE_WORKER_TOKEN_ENV);
    if updated != raw {
        fs::write(&path, updated).expect("write pass list");
    }
}

fn ensure_pass_contains(config: &str, name: &str) -> String {
    let mut doc: toml_edit::DocumentMut = config.parse().expect("config TOML");
    let mut pass = doc
        .get("execution")
        .and_then(|ex| ex.get("env"))
        .and_then(|env| env.get("pass"))
        .and_then(toml_edit::Item::as_array)
        .cloned()
        .unwrap_or_else(|| {
            argv("HOME PATH CODEX_HOME TMPDIR USER __CF_USER_TEXT_ENCODING")
                .into_iter()
                .collect()
        });
    if pass.iter().any(|entry| entry.as_str() == Some(name)) {
        return config.to_string();
    }
    pass.push(name);
    doc["execution"]["env"]["pass"] = toml_edit::value(pass);
    doc.to_string()
}

fn stub_first_path(bin: &Path) -> std::ffi::OsString {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let mut entries = vec![bin.to_path_buf()];
    entries.extend(std::env::split_paths(&inherited));
    std::env::join_paths(entries).expect("join PATH")
}

fn orbit_ok(command: &mut Command) -> Output {
    let output = command.output().expect("run orbit CLI");
    assert_command_succeeded("orbit CLI", &output);
    output
}

fn cli_ok(work: &Path, home: &Path, args: &[&str]) -> Output {
    orbit_ok(McpWorkspace::orbit_command(work, home).args(args))
}

fn cli(work: &Path, home: &Path, args: &[&str]) -> Output {
    McpWorkspace::orbit_command(work, home)
        .args(args)
        .output()
        .expect("run orbit CLI")
}

fn tool_ok_at(work: &Path, home: &Path, tool: &str, input: Value) -> Output {
    let raw = input.to_string();
    cli_ok(work, home, &["tool", "run", tool, "--input", &raw])
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn tools_array(listed: &Value) -> &Vec<Value> {
    listed["result"]["tools"].as_array().expect("tools array")
}

fn find_tool<'a>(tools: &'a [Value], name: &str) -> &'a Value {
    tools
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap_or_else(|| panic!("{name} advertised"))
}

fn tool_names(listed: &Value) -> Vec<&str> {
    tools_array(listed)
        .iter()
        .map(|tool| tool["name"].as_str().expect("name"))
        .collect()
}

fn audit_rows(workspace: &McpWorkspace, args: &[&str]) -> Value {
    let mut full = vec!["audit", "list"];
    full.extend_from_slice(args);
    full.push("--json");
    workspace.run_json(&full)
}

fn audit_tuple(conn: &Connection, sql: &str, cols: usize) -> (i64, Vec<Option<String>>) {
    conn.query_row(sql, [], |row| {
        let mut vals = Vec::with_capacity(cols);
        for index in 1..=cols {
            vals.push(row.get::<_, Option<String>>(index)?);
        }
        Ok((row.get::<_, i64>(0)?, vals))
    })
    .expect("audit aggregate row")
}

fn add_task_cli(workspace: &McpWorkspace, title: &str, description: &str) -> String {
    id_of(&workspace.tool_json(
        "orbit.task.add",
        json!({
            "title": title, "description": description, "workspace": workspace.work,
            "complexity": "low", "model": "codex",
        }),
    ))
}

fn plant_both_providers(workspace: &McpWorkspace, script: &str) {
    let bin = McpWorkspace::stub_bin_dir(&workspace.home);
    fs::create_dir_all(&bin).expect("create stub dir");
    for provider in ["codex", "claude"] {
        write_exec(&bin.join(provider), script);
    }
}

fn assert_selector_optional<C>(client: &mut McpClient<C>, tool: &str) {
    let listed = client.tools_list();
    let desc = tool_workspace_description(&listed, tool);
    assert_eq!(desc, SHARED_WORKSPACE_DESCRIPTION);
    assert!(
        !requires_selector(find_tool(tools_array(&listed), tool)),
        "{tool}"
    );
}

fn merged(mut base: Value, extra: Value) -> Value {
    if let Value::Object(fields) = extra {
        for (key, value) in fields {
            base[key] = value;
        }
    }
    base
}

fn requires_selector(tool: &Value) -> bool {
    tool["inputSchema"]["required"]
        .as_array()
        .is_some_and(|req| req.iter().any(|field| field == "workspace"))
}

fn argv(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

#[track_caller]
fn assert_prefixed(value: &Option<String>, prefix: &str) {
    assert!(
        value.as_deref().is_some_and(|id| id.starts_with(prefix)),
        "{prefix}*: {value:?}"
    );
}

#[track_caller]
fn assert_pointers(value: &Value, expected: &[(&str, Value)]) {
    for (pointer, want) in expected {
        assert_eq!(value.pointer(pointer), Some(want), "{pointer}: {value}");
    }
}

fn stdout_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("parse CLI JSON")
}

fn id_of(value: &Value) -> String {
    value["id"].as_str().expect("id").to_string()
}

fn text_of(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn has_text(value: &Value, needle: &str) -> bool {
    text_of(value).contains(needle)
}

fn message_contains(value: &Value, needle: &str) -> bool {
    has_text(&value["message"], needle)
}

#[track_caller]
fn assert_message_parts(error: &Value, parts: &[&str]) {
    for part in parts {
        assert!(message_contains(error, part), "missing {part:?}: {error}");
    }
}

#[track_caller]
fn assert_message_lacks(error: &Value, parts: &[&str]) {
    for part in parts {
        assert!(
            !message_contains(error, part),
            "unexpected {part:?}: {error}"
        );
    }
}

#[track_caller]
fn assert_cli_failed(output: &Output, parts: &[&str], lacks: &[&str], label: &str) -> String {
    assert!(!output.status.success(), "{label}");
    let text = stderr(output);
    for part in parts {
        assert!(text.contains(part), "{label}: missing {part:?}: {text}");
    }
    for part in lacks {
        assert!(!text.contains(part), "{label}: unexpected {part:?}: {text}");
    }
    text
}

#[track_caller]
fn assert_record_field(value: &Value, collection: &str, field: &str, expected: Value) {
    assert!(
        array_of(value, collection)
            .iter()
            .any(|row| row[field] == expected),
        "{collection} missing {field}={expected}: {value}"
    );
}

fn array_of<'a>(value: &'a Value, key: &str) -> &'a Vec<Value> {
    value[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key} array: {value}"))
}

fn assert_no_ssh(ssh_log: &Path, why: &str) {
    assert!(
        !ssh_log.exists() || fs::read_to_string(ssh_log).unwrap().is_empty(),
        "{why}"
    );
}

fn utf8(path: &Path) -> &str {
    path.to_str().expect("utf8 path")
}

fn run_rows(rows: &[Row]) {
    for (name, check) in rows {
        run_case(name, check);
    }
}

fn run_case(name: &str, check: impl FnOnce()) {
    let _ = writeln!(std::io::stderr(), "scenario: {name}");
    check();
    test_env::record_scenario_pass(name);
}

#[cfg(unix)]
fn run_bool_rows(rows: &[BoolRow]) {
    for (name, check) in rows {
        tracing::info!(case = name, "MCP contract row");
        if check() {
            test_env::record_scenario_pass(name);
        } else {
            let _ = writeln!(
                std::io::stderr(),
                "SKIP: {name}: host permits writes to the read-only fixture"
            );
        }
    }
}

fn init_checkout(home: &Path, dir: &Path, name: &str) {
    fs::create_dir_all(dir).expect("create checkout");
    crate::git_repo::run(dir, &["init", "--quiet"]);
    cli_ok(dir, home, &["workspace", "init", "--name", name]);
}

fn diverge_registry_id(workspace: &McpWorkspace, from: &str) {
    let path = workspace.home.join(".orbit/workspaces.json");
    let raw = fs::read_to_string(&path).expect("read registry");
    fs::write(&path, raw.replace(from, "ws_legacy-logical")).expect("write registry");
}

fn assert_run_list_empty(client: &mut McpClient) {
    let items = client.ok("orbit_run", json!({"action": "list"}))["items"].clone();
    assert_eq!(items, json!([]));
}

fn wait_for_run(client: &mut McpClient, run_id: &str) -> Value {
    let deadline = Instant::now() + RESPONSE_TIMEOUT;
    loop {
        let shown = client.ok("orbit_run", json!({"action": "show", "id": run_id}));
        if matches!(
            shown["state"].as_str(),
            Some("success" | "failed" | "timeout" | "cancelled" | "interrupted")
        ) {
            return shown;
        }
        assert!(Instant::now() < deadline, "run did not finish: {shown}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn set_host_toolsets(workspace: &McpWorkspace, toolsets: &[&str]) {
    let path = workspace.home.join(".orbit/config.toml");
    let mut cfg: toml_edit::DocumentMut = fs::read_to_string(&path)
        .unwrap_or_default()
        .parse()
        .expect("config TOML");
    cfg["machine"]["mcp"]["toolsets"] =
        toml_edit::value(toml_edit::Array::from_iter(toolsets.iter().copied()));
    fs::write(&path, cfg.to_string()).expect("write host toolsets");
}

fn run_bound_tool_names() -> BTreeSet<String> {
    let mut reg = orbit_tools::ToolRegistry::new();
    reg.register_builtins();
    reg.all_schemas()
        .into_iter()
        .map(|sc| sc.name)
        .filter(|nm| reg.is_run_bound(nm))
        .collect()
}

fn shipped_step_index(job_id: &str, step_id: &str) -> u32 {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../orbit-core/assets/jobs")
        .join(format!("{job_id}.yaml"));
    let job: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&path).expect("read job")).expect("parse job");
    job["spec"]["steps"]
        .as_sequence()
        .expect("steps")
        .iter()
        .position(|step| step["id"].as_str() == Some(step_id))
        .and_then(|idx| u32::try_from(idx).ok())
        .unwrap_or_else(|| panic!("{job_id} missing step {step_id}"))
}

fn federated_client(workspace: &McpWorkspace) -> McpClient {
    let mut cmd = workspace.cmd();
    cmd.args(argv("mcp serve --mode federated"));
    handshake(&mut cmd, "federated-roundtrip", None)
}

fn machine_identity(home: &Path) -> (String, String) {
    let parsed: toml::Value =
        toml::from_str(&fs::read_to_string(home.join(".orbit/config.toml")).unwrap()).unwrap();
    let machine = &parsed["machine"];
    (
        machine["id"].as_str().unwrap().into(),
        machine["name"].as_str().unwrap().into(),
    )
}

fn register_unreachable_remote_host(workspace: &McpWorkspace) -> PathBuf {
    fs::write(
        workspace.home.join(".orbit/hosts.toml"),
        "schema_version = 1\n\n[[hosts]]\nname = \"remote\"\nmachine_id = \"hm_remote\"\n\
         ssh = \"orbit-missing-host\"\ntask_prefix = \"RM\"\n",
    )
    .expect("write hosts.toml");
    workspace.ssh_log()
}

fn plant_ssh_stub(bin: &Path, log: &Path) {
    fs::create_dir_all(bin).expect("create stub dir");
    let body = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 1\n",
        log.display()
    );
    write_exec(&bin.join("ssh"), &body);
}

fn author_task(workspace: &McpWorkspace, title: &str) -> String {
    add_task_cli(workspace, title, "Authored via the CLI fallback")
}

fn read_generated_claude_args(workspace: &McpWorkspace) -> Vec<String> {
    let raw = fs::read_to_string(workspace.work.join(".mcp.json")).unwrap();
    let mcp: Value = serde_json::from_str(&raw).unwrap();
    let args = mcp["mcpServers"]["orbit"]["args"].as_array().unwrap();
    args.iter()
        .map(|val| val.as_str().unwrap().to_string())
        .collect()
}

#[track_caller]
fn assert_summary_update(client: &mut McpClient, task_id: &str, summary: &str, extra: Value) {
    let input = merged(
        json!({ "execution_summary": summary, "model": "codex" }),
        extra,
    );
    assert_eq!(
        client.update_task(task_id, input)["execution_summary"],
        summary
    );
}

fn cli_task_execution_summary(workspace: &McpWorkspace, cwd: &Path, task_id: &str) -> String {
    let req = json!({"id": task_id});
    let line = format!("tool run orbit.task.show --input {req} --fields id,execution_summary");
    let shown = stdout_json(&cli_ok(cwd, &workspace.home, &argv(&line)));
    assert_eq!(shown["id"], json!(task_id));
    shown["execution_summary"]
        .as_str()
        .expect("summary")
        .to_string()
}

fn spawn_unbound_worktree_server(ws: &McpWorkspace, cwd: &Path, sel: Option<&str>) -> McpClient {
    let mut cmd = McpWorkspace::orbit_command(cwd, &ws.home);
    if let Some(sel) = sel {
        cmd.env("ORBIT_MANAGED_RUN_CONTEXT", "1")
            .env("ORBIT_RUN_ID", "jrun-managed-mcp")
            .env("ORBIT_WORKSPACE", sel);
    }
    handshake(cmd.args(["mcp", "serve"]), "managed-executor", None)
}

fn latest_tool_audit_workspace(workspace: &McpWorkspace, tool_name: &str) -> Option<String> {
    workspace
        .store()
        .query_row(
            "SELECT workspace_id FROM audit_events \
             WHERE tool_name = ?1 AND workspace_id IS NOT NULL ORDER BY rowid DESC LIMIT 1",
            [tool_name],
            |row| row.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
}

fn tool_workspace_description(listed: &Value, tool_name: &str) -> String {
    find_tool(tools_array(listed), tool_name)["inputSchema"]["properties"]["workspace"]
        ["description"]
        .as_str()
        .expect("workspace description")
        .to_string()
}

fn assert_command_succeeded(label: &str, output: &Output) {
    assert!(
        output.status.success(),
        "{label} failed\nstdout:\n{}\nstderr:\n{}",
        stdout(output),
        stderr(output)
    );
}

fn add_linked_worktree(work: &Path) -> PathBuf {
    let mut commit = argv("-c user.email=mcp-roundtrip@orbit.test -c user.name=mcp-roundtrip");
    commit.extend([
        "commit",
        "--quiet",
        "--allow-empty",
        "-m",
        "worktree fixture base",
    ]);
    crate::git_repo::run(work, &commit);
    let wt = work.parent().expect("parent").join("linked-worktree");
    let mut add = argv("worktree add --quiet -b orbit/worktree-fixture");
    add.push(utf8(&wt));
    crate::git_repo::run(work, &add);
    assert!(wt.join(".git").is_file(), "fixture needs linked worktree");
    wt
}

fn runtime_opens(log_path: &Path) -> usize {
    fs::read_to_string(log_path)
        .expect("read server log")
        .lines()
        .filter(|line| line.contains("opened a workspace runtime"))
        .count()
}

fn python_json_dumps(value: &Value) -> String {
    let mut out = String::new();
    write_python_json(value, &mut out);
    out
}

fn write_python_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(num) => out.push_str(&num.to_string()),
        Value::String(text) => write_python_json_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_python_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (idx, (key, item)) in map.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_python_json_string(key, out);
                out.push_str(": ");
                write_python_json(item, out);
            }
            out.push('}');
        }
    }
}

fn write_python_json_string(text: &str, out: &mut String) {
    let encoded = serde_json::to_string(text).expect("encode JSON string");
    for ch in encoded.chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
}

fn schema_advertises_model(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(schema_advertises_model),
        Value::Object(map) => {
            map.get("properties")
                .and_then(Value::as_object)
                .is_some_and(|pr| pr.contains_key("model"))
                || map
                    .get("propertyNames")
                    .and_then(|nm| nm.get("enum"))
                    .and_then(Value::as_array)
                    .is_some_and(|items| items.iter().any(|item| item.as_str() == Some("model")))
                || map.values().any(schema_advertises_model)
        }
        _ => false,
    }
}

#[cfg(unix)]
fn rooted_tool_run(tool: &str, root: &Path, input: Value) -> Vec<String> {
    let (root, input) = (utf8(root).to_string(), input.to_string());
    ["tool", "run", tool, "--root", &root, "--input", &input]
        .map(str::to_string)
        .to_vec()
}

#[cfg(unix)]
fn task_in_registry_wal(workspace: &McpWorkspace, registry: &Path) -> String {
    let id = add_task_cli(
        workspace,
        "Committed into the registry WAL",
        "WAL-only task",
    );
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI;
    let uri = format!("file:{}?immutable=1", registry.display());
    let main_only = Connection::open_with_flags(uri, flags).expect("open main registry");
    let sql = "SELECT count(*) FROM task_bundle_bindings WHERE task_id = ?1";
    let count: i64 = main_only.query_row(sql, [&id], |row| row.get(0)).unwrap();
    assert_eq!(count, 0, "fixture must keep {id} out of main registry file");
    id
}

#[cfg(unix)]
fn hold_uncheckpointed_registry_snapshot(registry: &Path) -> Connection {
    assert!(
        registry.exists(),
        "missing registry: {}",
        registry.display()
    );
    let holder = Connection::open(registry).expect("open registry holder");
    let mode: String = holder
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");
    holder.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    holder.execute_batch("BEGIN").unwrap();
    let sql = "SELECT count(*) FROM task_bundle_bindings";
    holder
        .query_row(sql, [], |row| row.get::<_, i64>(0))
        .unwrap();
    holder
}

#[cfg(target_os = "linux")]
fn bubblewrap_mount_namespaces_unavailable() -> Option<String> {
    let args = argv("--die-with-parent --ro-bind / / -- /bin/true");
    match Command::new("bwrap")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(out) if out.status.success() => None,
        Ok(out) => Some(format!(
            "bwrap exited {}: {}",
            out.status,
            stderr(&out).trim()
        )),
        Err(err) => Some(format!("bwrap could not start: {err}")),
    }
}

#[cfg(target_os = "linux")]
fn readonly_orbit_command(
    worktree: &Path,
    home: &Path,
    canonical: &Path,
    ws_root: &Path,
) -> Command {
    let mut cmd = Command::new("bwrap");
    test_env::clear_inherited_authority(|name| {
        cmd.env_remove(name);
    });
    cmd.args(["--die-with-parent", "--bind", "/", "/"]);
    for root in [canonical, ws_root] {
        cmd.arg("--ro-bind").arg(root).arg(root);
    }
    cmd.arg("--chdir").arg(worktree);
    let path = stub_first_path(&McpWorkspace::stub_bin_dir(home));
    for (name, val) in [
        ("HOME", home.as_os_str()),
        ("USERPROFILE", home.as_os_str()),
        ("PATH", path.as_os_str()),
        ("ORBIT_ROOT", canonical.as_os_str()),
    ] {
        cmd.arg("--setenv").arg(name).arg(val);
    }
    cmd.arg("--").arg(env!("CARGO_BIN_EXE_orbit"));
    cmd
}

#[cfg(unix)]
fn snapshot_fixture_state(roots: &[&Path]) -> BTreeSet<(PathBuf, Option<Vec<u8>>)> {
    fn walk(root: &Path, state: &mut BTreeSet<(PathBuf, Option<Vec<u8>>)>) {
        for entry in fs::read_dir(root).expect("read dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            let kind = entry.file_type().expect("file type");
            if kind.is_dir() {
                state.insert((path.clone(), None));
                walk(&path, state);
            } else if kind.is_file() {
                state.insert((path.clone(), Some(fs::read(&path).expect("read file"))));
            }
        }
    }
    let mut state = BTreeSet::new();
    for root in roots {
        walk(root, &mut state);
    }
    state
}

#[cfg(target_os = "linux")]
fn assert_audit_database_not_writable(label: &str, canonical: &Path, diag: &str) {
    let db = canonical.join("orbit.db");
    assert!(db.is_file(), "{label}: {} missing", db.display());
    assert!(
        diag.contains(utf8(&db))
            && diag.contains("is not writable")
            && diag.contains("Nothing was changed")
            && !diag.contains("can be retried"),
        "{label} diagnostic mismatch: {diag}"
    );
}

#[cfg(unix)]
fn deny_dir_writes(
    dir: &Path,
    probe: impl FnOnce() -> std::io::Result<()>,
) -> Option<fs::Permissions> {
    use std::os::unix::fs::PermissionsExt;
    let orig = fs::metadata(dir).expect("metadata").permissions();
    fs::set_permissions(
        dir,
        fs::Permissions::from_mode(read_only_fixture_mode(0o500)),
    )
    .unwrap();
    match probe() {
        Ok(()) => {
            fs::set_permissions(dir, orig).unwrap();
            None
        }
        Err(err) => {
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
            Some(orig)
        }
    }
}

#[cfg(unix)]
fn read_only_fixture_mode(mode: u32) -> u32 {
    if std::env::var("ORBIT_TEST_WRITABLE_READ_ONLY_FIXTURE").as_deref() == Ok("1") {
        mode | 0o200
    } else {
        mode
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

fn task_update_refusal_names_a_reachable_status() {
    let (_ws, mut cl, id) = McpWorkspace::with_task("Fallback lifecycle guidance");
    let args = json!({ "id": id, "status": "review", "model": "codex" });
    cl.err_parts("orbit_task_update", args, "invalid_input", &["backlog"]);
    assert_eq!(cl.show_task(&id)["status"], "proposed");
}

fn agents_show_missing_row_names_scorecard_and_window_recovery() {
    let (_ws, mut cl) = McpWorkspace::served_with(&["--toolset", "analytics"]);
    let args = json!({ "role": "implementers", "window": "last1000" });
    let card = cl.ok("orbit_agents_scorecard", args);
    check_ptrs!(card, "/requested_window" => "last1000", "/window_attempts" => 1000);
    let show = json!({ "role": "implementers", "crew": "missing-crew", "model": "codex" });
    let parts: Vec<&str> = "missing-crew|implementers|30d|orbit_agents_scorecard|\
         window|no work in the window has no row"
        .split('|')
        .collect();
    let refused = cl.err_parts("orbit_agents_show", show, "invalid_input", &parts);
    let lacks: Vec<&str> =
        "unconfigured|not configured|unknown crew|--window|orbit agent |orbit.agents.|dashboard"
            .split('|')
            .collect();
    assert_message_lacks(&refused, &lacks);
}

#[test]
fn opt_in_toolsets_are_withheld_by_default_and_restored_by_flag_or_config() {
    // `orbit_notice_list` is not here: the operator role grants it by default
    // (`McpRole::tools`), so only the rest of the notice toolset stays opt-in.
    const OPT_IN: [(&str, &str); 5] = [
        ("orbit_experiment_list", "experiments"),
        ("orbit_agents_scorecard", "analytics"),
        ("orbit_agents_show", "analytics"),
        ("orbit_decision_digest", "decision-channel"),
        ("orbit_notice_post", "notice"),
    ];
    let ws = McpWorkspace::init();
    for (case, args) in [
        ("bound", &["--operator"][..]),
        ("federated", &["--operator", "--mode", "federated"][..]),
    ] {
        let mut cl = ws.serve_with_args(args);
        let names = cl.advertised();
        for kept in ["orbit_decision", "orbit_task_show"] {
            assert!(names.contains(kept), "{case}: missing {kept}");
        }
        for (tool, ts) in OPT_IN {
            assert!(!names.contains(tool), "{case}: {tool} listed by default");
            let err = cl.err_code(tool, json!({}), "toolset_not_enabled");
            check_ptrs!(err, "/toolset" => ts, "/enable/flag" => format!("--toolset {ts}"));
        }
    }
    assert!(ws.tool_json("orbit.notice.list", json!({}))["notices"].is_array());

    let all = argv("experiments analytics decision-channel notice");
    let flag = argv("--operator --toolset experiments,analytics,decision-channel,notice");
    let stamp = [("ORBIT_ACTIVITY_MCP_TOOLSETS", "notice")];
    let (op, op_all) = (["--operator"], ["--operator", "--toolset", "all"]);
    let check = |case, cfg: Option<&str>, args: &[&str], env: &[(&str, &str)], want: &[&str]| {
        if let Some(ts) = cfg {
            set_host_toolsets(&ws, &[ts]);
        }
        let names = ws.serve_with_args_and_env(args, env).advertised();
        for (tool, ts) in OPT_IN {
            assert_eq!(names.contains(tool), want.contains(&ts), "{case}: {tool}");
        }
    };
    check("--toolset list", None, &flag, &[], &all);
    check("--toolset all", None, &op_all, &[], &all);
    check("config notice", Some("notice"), &op, &[], &["notice"]);
    check(
        "config experiments",
        Some("experiments"),
        &op,
        &[],
        &["experiments"],
    );
    check("stamp over config", None, &op, &stamp, &["notice"]);
}

#[test]
fn agent_task_deletion_is_denied_through_every_dispatch_path() {
    if crate::isolated_test::run_in_child_with_env(
        "mcp_roundtrip::agent_task_deletion_is_denied_through_every_dispatch_path",
        &[("ORBIT_AGENT_MODEL", "codex")],
    ) {
        return;
    }
    use orbit_core::adapter::command::{
        ToolEntryPoint, execute_tool_command_dispatch_with_session_context,
    };
    use orbit_core::adapter::tool_execution::{run_tool, run_tool_as_human};
    use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};

    let rt = orbit_core::composition::in_memory().expect("isolated runtime");
    let add = json!({
        "workspace": "fixture", "title": "Deletion guard", "description": "Keep history",
        "complexity": "low", "model": "codex",
    });
    let created = run_tool(&rt, "orbit.task.add", add).expect("seed task");
    let id = created["id"].as_str().expect("id");
    let input = json!({"id": id, "force": true});
    let del = "orbit.task.delete";

    let stored = rt.stored();
    for (path, res) in [
        ("runtime", run_tool(&rt, del, input.clone())),
        ("human", run_tool_as_human(&rt, del, input.clone())),
    ] {
        assert!(
            matches!(res, Err(orbit_common::OrbitError::CapabilityDenied(_))),
            "{path}: {res:?}"
        );
        assert!(task::get_task(stored, id).is_ok(), "{path} deleted task");
    }
    for entry in [ToolEntryPoint::Cli, ToolEntryPoint::Mcp] {
        for transport in [McpTransport::Local, McpTransport::SshMcp] {
            let ctx = ToolSessionContext {
                effective_capabilities: BTreeSet::from([McpCapability::Agent]),
                transport: Some(transport),
                caller_machine_id: Some("agent-origin".into()),
                ..ToolSessionContext::default()
            };
            let res = execute_tool_command_dispatch_with_session_context(
                &rt,
                del,
                input.clone(),
                None,
                Some("codex".into()),
                entry,
                ctx,
            );
            assert!(
                res.is_err() && task::get_task(stored, id).is_ok(),
                "{entry:?}/{transport:?}"
            );
        }
    }
    {
        let _op = test_env::scoped([("ORBIT_OPERATOR", Some("1")), ("ORBIT_AGENT_MODEL", None)]);
        let env = orbit_common::Env::capture();
        let env_rt = orbit_core::test_support::with_runtime_env(rt.clone(), env);
        run_tool(&env_rt, del, input).expect("operator deletes task");
        assert!(task::get_task(stored, id).is_err());
    }
    let ws = McpWorkspace::init();
    let real_id = author_task(&ws, "MCP deletion guard");
    let force_del = json!({"id": real_id, "force": true});
    for args in [&[][..], &["--remote-caller-machine-id", "hm_agent"][..]] {
        let mut cl = ws.serve_with_args(args);
        for name in ["orbit_task_delete", del] {
            cl.err_code(name, force_del.clone(), "tool_not_found");
            assert_eq!(cl.show_task(&real_id)["id"], real_id);
        }
    }
}

fn attention_reserved_input_is_hidden_on_default_and_all_toolsets() {
    let ws = McpWorkspace::init();
    for args in [&[][..], &["--toolset", "all"][..]] {
        let mut cl = ws.serve_with_args(args);
        let tool = cl.listed_tool("orbit_attention");
        let props = &tool["inputSchema"]["properties"];
        assert!(props.get("candidate_read").is_none() && props.get("wait_grant").is_some());
        let code = "candidate_read_not_permitted";
        cl.err_parts(
            "orbit_attention",
            json!({"candidate_read": true}),
            code,
            &["Omit candidate_read"],
        );
    }
}

#[test]
fn mcp_serve_tools_list_matches_production_snapshot() {
    let (_ws, mut cl) = McpWorkspace::served();
    let response = cl.tools_list();
    let tools = response["result"]["tools"].clone();

    let names = tool_names(&response);
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "tools/list must be name-sorted");
    for expected in ["orbit_friction", "orbit_task_show"] {
        assert!(names.contains(&expected), "missing {expected}: {names:?}");
    }

    let snap_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SNAPSHOT_RELATIVE_PATH);
    let pretty = format!("{}\n", serde_json::to_string_pretty(&tools).unwrap());
    if std::env::var("ORBIT_MCP_UPDATE_SNAPSHOT").as_deref() == Ok("1") {
        fs::create_dir_all(snap_path.parent().unwrap()).unwrap();
        fs::write(&snap_path, pretty).unwrap();
        return;
    }
    let raw = fs::read_to_string(&snap_path).unwrap_or_else(|err| {
        panic!(
            "cannot read {} ({err}); set ORBIT_MCP_UPDATE_SNAPSHOT=1",
            snap_path.display()
        )
    });
    let expected: Value = serde_json::from_str(&raw).expect("parse snapshot JSON");
    assert_eq!(
        tools, expected,
        "tools/list drifted from {SNAPSHOT_RELATIVE_PATH}"
    );
    let desc = text_of(&find_tool(tools_array(&response), "orbit_task_artifact")["description"]);
    assert!(
        desc.contains("`get` returns bytes inline")
            && desc.contains("orbit task artifact get")
            && desc.contains("--out"),
        "artifact guidance drifted: {desc}"
    );
}

fn control_center_withholds_the_jobs_catalog_read_without_the_runs_toolset() {
    let ws = McpWorkspace::init();
    let session_tools = |cl: &mut McpClient| -> Value {
        let uri = json!({"uri": "ui://orbit/control-center/v1/index.html"});
        let res = cl.request("resources/read", uri);
        let html = res["result"]["contents"][0]["text"].as_str().expect("html");
        let open = "<script type=\"application/json\" id=\"orbit-session-tools\">";
        let start = html.find(open).expect("block") + open.len();
        let end = html[start..].find("</script>").expect("end") + start;
        serde_json::from_str(&html[start..end]).expect("session tools JSON")
    };
    for (args, list_ok) in [
        ("--operator --role agent --toolset dispatch,ui", false),
        ("--operator --role agent --toolset dispatch,runs,ui", true),
    ] {
        let mut cl = ws.serve_with_args(&argv(args));
        assert!(cl.advertised().contains("orbit_run"));
        let tools = session_tools(&mut cl);
        check_ptrs!(tools, "/orbit_run:list" => list_ok, "/orbit_pipeline_invoke" => false);
    }
}

fn ambient_activity_mcp_toolset_does_not_change_default_tools_list() {
    let snap = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SNAPSHOT_RELATIVE_PATH);
    let original = fs::read(&snap).expect("read snapshot");
    let _stamp = test_env::scoped([(
        orbit_common::security::child_env::ACTIVITY_MCP_TOOLSETS_ENV,
        Some("notice"),
    )]);

    let (_ws, mut cl) = McpWorkspace::served();
    let res = cl.tools_list();
    assert!(!tool_names(&res).contains(&"orbit_notice_post"));
    let tools = &res["result"]["tools"];
    assert_eq!(tools, &serde_json::from_slice::<Value>(&original).unwrap());
    let serialized = format!("{}\n", serde_json::to_string_pretty(tools).unwrap());
    assert_eq!(serialized.as_bytes(), original.as_slice());
}

fn mcp_repeated_field_metadata_stays_within_context_budget() {
    let (_ws, mut cl) = McpWorkspace::served();
    let (mut ws_bytes, mut model_bytes) = (0, 0);
    for tool in cl.listed_tools() {
        let props = &tool["inputSchema"]["properties"];
        let bytes = text_of(&props["workspace"]["description"]).len();
        assert!(
            bytes <= 120,
            "workspace > 120 ({bytes}) for {}",
            tool["name"]
        );
        ws_bytes += bytes;
        if matches!(
            tool["name"].as_str(),
            Some("orbit_attention" | "orbit_decision")
        ) {
            let len = tool["description"].as_str().unwrap().len();
            assert!(len <= 300, "{} description > 300 ({len})", tool["name"]);
        }
        for kw in ["description", "pattern"] {
            model_bytes += text_of(&props["model"][kw]).len();
        }
    }
    assert!(ws_bytes <= 4_434, "workspace bytes {ws_bytes} > 4434");
    assert_eq!(model_bytes, 0);
}

fn operator_tools_list_stays_within_byte_budget() {
    let (_ws, mut cl) = McpWorkspace::served_with(&["--operator", "--mode", "federated"]);
    let mut sizes: Vec<(String, usize)> = cl
        .listed_tools()
        .iter()
        .map(|tl| {
            (
                text_of(&tl["name"]).to_string(),
                python_json_dumps(tl).len(),
            )
        })
        .collect();
    sizes.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    let total: usize = sizes.iter().map(|(_, sz)| sz).sum();
    for (name, budget) in [
        ("orbit_task_update", 5_100),
        ("orbit_task_add", 3_500),
        ("orbit_task_list", 2_500),
    ] {
        let sz = sizes.iter().find(|(nm, _)| nm == name).unwrap().1;
        assert!(sz <= budget, "{name} is {sz} chars; budget {budget}");
    }
    assert!(total <= 50_000, "operator list {total} chars: {sizes:?}");
}

#[test]
fn role_tools_list_descriptions_and_byte_budgets() {
    let ws = McpWorkspace::init();
    let roles: [(&str, &[&str], Option<usize>); 6] = [
        ("default", &[], None),
        ("agent", &["--role", "agent"], Some(32_000)),
        ("manager", &["--role", "manager"], Some(29_000)),
        ("resident", &["--role", "resident"], None),
        ("operator", &["--operator"], None),
        (
            "all operator",
            &["--toolset", "all", "--operator"],
            Some(80_000),
        ),
    ];
    for (name, args, budget) in roles {
        let mut cl = ws.serve_with_args(args);
        let res = cl.tools_list();
        if let Some(limit) = budget {
            let size = serde_json::to_vec(&res).unwrap().len();
            assert!(size <= limit, "{name}: {size} > {limit}");
        }
        let tools = tools_array(&res);
        for tool in tools {
            let Some(props) = tool["inputSchema"]["properties"].as_object() else {
                continue;
            };
            for (field, prop) in props {
                let Some(desc) = prop["description"].as_str() else {
                    continue;
                };
                assert!(
                    !desc.starts_with("See "),
                    "{name}: {}.{field}",
                    tool["name"]
                );
                if field != "workspace" {
                    let cnt = desc.chars().count();
                    assert!(cnt <= 200, "{name}: {}.{field} {cnt} > 200", tool["name"]);
                }
            }
        }
        if name != "all operator" {
            continue;
        }
        let step_local: BTreeSet<&str> =
            orbit_core::app::experiment::step_local_metric_names().collect();
        let metrics: Vec<Value> = orbit_core::app::experiment::experiment_metric_names()
            .filter(|metric| !step_local.contains(metric))
            .map(|metric| json!(metric))
            .collect();
        for tool_name in ["orbit_experiment_create", "orbit_experiment_update"] {
            let pm = &find_tool(tools, tool_name)["inputSchema"]["properties"]["primary_metric"];
            assert_eq!(pm["enum"], Value::Array(metrics.clone()), "{tool_name}");
        }
        let unk = "unknown metric `not_a_metric`";
        let bad = json!({ "name": "bad-metric", "primary_metric": "not_a_metric" });
        cl.err_parts("orbit_experiment_create", bad, "invalid_input", &[unk]);
        cl.ok(
            "orbit_experiment_create",
            json!({ "name": "enum-check", "primary_metric": "total_tokens" }),
        );
        for (metric, phrase) in [("not_a_metric", unk), ("implement_duration", "step-local")] {
            let upd = json!({ "id": "enum-check", "primary_metric": metric });
            cl.err_parts("orbit_experiment_update", upd, "invalid_input", &[phrase]);
        }
    }
}

fn task_add_accepts_dependencies_in_the_creation_write() {
    let (ws, mut cl) = McpWorkspace::served();
    let first_id = cl.add_task("Prerequisite", "Disposable prerequisite");
    let codex = |deps: Value| json!({ "model": "codex", "dependencies": deps });

    let added = cl.add_task_with("Dependent", codex(json!([first_id])));
    assert_eq!(
        cl.show_task(&id_of(&added))["dependencies"],
        json!([first_id])
    );

    let blank = cl.add_task_err("Blank", codex(json!([" "])));
    assert!(
        blank.to_string().contains("entries must not be empty"),
        "{blank}"
    );

    let unknown = cl.add_task_with("Unknown", codex(json!(["ORB-99999"])));
    let updated = cl.update_task(&id_of(&added), codex(json!(["ORB-99999"])));
    for warned in [unknown, updated] {
        assert!(
            warned
                .to_string()
                .contains("dependency task 'ORB-99999' was not found"),
            "{warned}"
        );
    }
    let extra = json!({ "request_id": "deps-guarded-1", "workspace": utf8(&ws.work) });
    let guarded = cl.add_task_err("Guarded", merged(codex(json!([first_id])), extra));
    assert!(guarded.to_string().contains("dependencies"), "{guarded}");
}

fn advertised_descriptions_are_complete_and_value_lists_move_to_enums() {
    const DANGLING: &[&str] = &[
        "a", "an", "the", "and", "or", "but", "nor", "by", "with", "without", "for", "to", "of",
        "in", "on", "at", "from", "as", "per", "via", "over", "under", "into", "between",
        "through", "before", "after", "about",
    ];
    let mut violations = Vec::new();
    let mut check_end = |owner: &str, desc: &str| {
        let last = desc
            .trim()
            .rsplit(char::is_whitespace)
            .next()
            .unwrap_or("")
            .trim_matches(|ch: char| "`\"'().,;:".contains(ch))
            .to_ascii_lowercase();
        if DANGLING.contains(&last.as_str()) {
            violations.push(format!("{owner} ends in {last:?}: {desc}"));
        }
    };
    let (_ws, mut cl) = McpWorkspace::served_with(&["--toolset", "all"]);
    let tools = cl.listed_tools();
    for tool in &tools {
        let name = tool["name"].as_str().unwrap_or("");
        if let Some(desc) = tool["description"].as_str() {
            check_end(name, desc);
        }
        if let Some(props) = tool["inputSchema"]["properties"].as_object() {
            for (field, prop) in props {
                if let Some(desc) = prop["description"].as_str() {
                    check_end(&format!("{name}.{field}"), desc);
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "mid-clause descriptions:\n{}",
        violations.join("\n")
    );

    let rights = ResidentRight::ALL.map(ResidentRight::as_str);
    let check_enum = |tool_name: &str, field: &str, expected: &[&str]| {
        let prop = &find_tool(&tools, tool_name)["inputSchema"]["properties"][field];
        let raw = prop["enum"]
            .as_array()
            .or_else(|| prop["items"]["enum"].as_array())
            .unwrap_or_else(|| panic!("{tool_name}.{field} missing enum: {prop}"));
        let adv: Vec<&str> = raw.iter().filter_map(Value::as_str).collect();
        assert_eq!(adv, expected, "{tool_name}.{field}");
    };
    let prio = "low medium high critical";
    let comp = "low medium hard xhard";
    let kind = "feature bug refactor chore";
    let orig = "operator_request orchestrator_initiative automation";
    let upd_st = "proposed backlog someday in-progress review done blocked archived rejected";
    let list_st = "proposed backlog in-progress review done blocked archived rejected someday";
    let win = "1h 24h 7d 30d 90d all last50 last200 last500 last1000";
    let roles = "implementers reviewers pilots";
    let ci_cls = "code flaky infrastructure unknown";
    for tool in ["orbit_task_add", "orbit_task_update"] {
        for (field, words) in [
            ("priority", prio),
            ("complexity", comp),
            ("type", kind),
            ("origin", orig),
        ] {
            check_enum(tool, field, &argv(words));
        }
    }
    for (tool, field, words) in [
        ("orbit_task_update", "status", upd_st),
        ("orbit_task_list", "status", list_st),
        ("orbit_task_list", "type", kind),
        ("orbit_task_list", "origin", orig),
        ("orbit_task_list", "runs_on", "linux macos windows"),
        ("orbit_task_list", "priority", prio),
        ("orbit_agents_scorecard", "role", roles),
        ("orbit_agents_scorecard", "window", win),
        ("orbit_agents_ci_failures", "class", ci_cls),
        ("orbit_task_eligible", "status", "backlog proposed"),
    ] {
        check_enum(tool, field, &argv(words));
    }
    for field in ["add", "remove"] {
        check_enum("orbit_resident_grant", field, &rights);
    }
    assert!(has_text(
        &find_tool(&tools, "orbit_attention")["description"],
        "references/attention-reading.md"
    ));
}

fn mcp_schemas_omit_model_and_session_records_provenance() {
    let (ws, mut cl) = McpWorkspace::served();
    let tools = cl.listed_tools();
    for tool in &tools {
        assert!(
            !schema_advertises_model(&tool["inputSchema"]),
            "{}",
            tool["name"]
        );
    }
    for (name, field) in [
        ("orbit_task_list", "agent"),
        ("orbit_task_add", "context"),
        ("orbit_task_update", "context"),
    ] {
        assert!(
            find_tool(&tools, name)["inputSchema"]["properties"]
                .get(field)
                .is_none()
        );
    }

    let ag_parts = [
        "orbit_task_list no longer accepts `agent`",
        "attribution comes from the session",
    ];
    cl.err_msg("orbit_task_list", json!({ "agent": "codex" }), &ag_parts);
    let liar = json!({ "model": "gpt-liar" });
    let added = cl.add_task_err("Alias refused", json!({ "context": "file:README.md" }));
    assert_message_parts(&added, &["unknown field 'context'", "context_files"]);
    let created = cl.add_task_with("Unattributed MCP create", liar.clone());
    assert_ne!(
        created["created_by"].as_str(),
        Some("orbit-mcp-roundtrip-test")
    );
    let ctx_args = json!({ "id": id_of(&created), "context": "file:README.md" });
    cl.err_msg(
        "orbit_task_update",
        ctx_args,
        &["unknown field 'context'", "context_files"],
    );
    drop(cl);

    let add_row = |model: &str| {
        let rows = audit_rows(&ws, &["--tool", "orbit.task.add"]);
        rows.as_array()
            .and_then(|all| {
                all.iter()
                    .find(|row| row["session_model"] == model)
                    .cloned()
            })
            .unwrap_or_else(|| panic!("no audit row for {model}: {rows}"))
    };
    let rows = audit_rows(&ws, &["--tool", "orbit.task.add"]);
    let adds = rows.as_array().expect("audit rows");
    assert!(!adds.is_empty());
    for row in adds {
        check_ptrs!(
            row,
            "/self_reported_actor" => "orbit-mcp-roundtrip-test",
            "/role" => "unverified",
            "/session_model" => "orbit-mcp-roundtrip-test",
        );
    }

    let mut managed = ws.serve_managed("jrun-session-provenance", "orbit.task.add");
    let attr = managed.add_task_with("Session crew provenance", liar.clone());
    check_ptrs!(attr, "/created_by" => "codex", "/created_by_model" => "gpt-6-sol");
    drop(managed);
    assert_ne!(add_row("gpt-6-sol")["role"], "unverified");

    ws.add_crew("session-orch", "gpt-orch-session");
    ws.serve_with_args(&["--orchestrator", "session-orch"])
        .add_task_with("Orchestrator model", liar);
    let orch = add_row("gpt-orch-session");
    check_ptrs!(
        orch,
        "/role" => "unverified",
        "/self_reported_actor" => "orbit-mcp-roundtrip-test",
    );
}

fn mcp_task_list_fields_cli_example_runs_with_canonical_tool_name() {
    let (ws, mut cl, id) = McpWorkspace::with_task("CLI example probe");
    let tool = cl.listed_tool("orbit_task_list");
    let desc = tool["inputSchema"]["properties"]["fields"]["description"]
        .as_str()
        .unwrap();
    assert!(
        desc.contains("fetch one task with `orbit_task_show`"),
        "{desc}"
    );
    let cli_tool = desc
        .split("orbit tool run ")
        .nth(1)
        .and_then(|ex| ex.split('`').next())
        .unwrap();
    assert_eq!(cli_tool, "orbit.task.list");
    let listed = ws.tool_json(cli_tool, json!({ "limit": 1, "model": "codex" }));
    assert_record_field(&listed, "tasks", "id", json!(id));
}

#[test]
fn tools_list_and_schema_contracts() {
    rows!(
        attention_reserved_input_is_hidden_on_default_and_all_toolsets,
        control_center_withholds_the_jobs_catalog_read_without_the_runs_toolset,
        ambient_activity_mcp_toolset_does_not_change_default_tools_list,
        mcp_repeated_field_metadata_stays_within_context_budget,
        operator_tools_list_stays_within_byte_budget,
        advertised_descriptions_are_complete_and_value_lists_move_to_enums,
        mcp_schemas_omit_model_and_session_records_provenance
    );
}

fn mcp_server_hides_uncallable_governed_tools_but_preserves_direct_call_denials() {
    use orbit_common::governance::authorization::governed_tool;
    use orbit_types::tool::{McpCapability, mcp_advertised_tool_name, tool_family};

    let ws = McpWorkspace::init();
    set_host_toolsets(&ws, &["all"]);
    let mut cl = ws.serve();
    let op_names = ws.serve_with_args(&["--operator"]).advertised();
    let res = cl.tools_list();
    let names = tool_names(&res);
    let run_bound = run_bound_tool_names();

    for def in orbit_mcp::canonical_mcp_tool_definitions().expect("canonical defs") {
        let canonical = def.schema.name.as_str();
        let name = mcp_advertised_tool_name(canonical);
        if run_bound.contains(canonical) {
            assert!(
                !op_names.contains(&name) && !names.contains(&name.as_str()),
                "{name}"
            );
            continue;
        }
        assert!(op_names.contains(&name), "operator missing {name}");
        let denied = |op: &str| {
            governed_tool(op).is_some_and(|op| !op.allowed.contains(&McpCapability::Agent))
        };
        let family = tool_family(canonical);
        let uncallable = family.map_or_else(
            || denied(canonical),
            |fam| fam.actions.iter().all(|en| denied(en.operation)),
        );
        assert_eq!(names.contains(&name.as_str()), !uncallable, "{name}");
        if uncallable {
            let mut input = json!({"workspace": "ws_mcp-roundtrip"});
            if let Some(fam) = family {
                input["action"] = json!(fam.actions[0].action);
            }
            cl.err_code(&name, input, "capability_denied");
        }
    }
    assert_eq!(cl.tools_list()["result"], res["result"]);
    let mut unbound = ws.serve_from(&ws.home, "unbound", None);
    assert_eq!(tool_names(&unbound.tools_list()), names);

    let marker = ws.work.join("command-exec-must-not-run");
    let exec = json!({ "argv": ["touch", utf8(&marker)], "working_directory": ws.work });
    cl.err_code("orbit_command_exec", exec, "capability_denied");
    assert!(!marker.exists(), "denied command ran");
}

#[test]
fn an_unprivileged_session_reads_bounded_delivery_evidence_but_not_the_run() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::an_unprivileged_session_reads_bounded_delivery_evidence_but_not_the_run",
    ) {
        return;
    }
    const SECRET: &str = "sk-live-delivery-roundtrip-must-not-echo";
    const BASE: &str = "1111111111111111111111111111111111111111";
    const HEAD: &str = "2222222222222222222222222222222222222222";
    const LANDED: &str = "3333333333333333333333333333333333333333";
    const RUN_ID: &str = "jrun-20261003-0000-dl";
    use orbit_core::app::run as core_run;
    use orbit_types::workflow::{JobRunState, JobRunStep, JobTargetType, PipelineState};

    let (ws, mut cl) = McpWorkspace::served_with(&["--toolset", "runs"]);
    let task_id = cl.add_task("Deliver over MCP", "Observed through delivery read.");
    let foreign_id = cl.add_task("Task outside delivery run", "Not submitted with it.");
    assert_ne!(foreign_id, task_id);

    let rt = orbit_core::composition::from_roots(&ws.home.join(".orbit"), &ws.work.join(".orbit"))
        .unwrap();
    let stored = rt.stored();
    let ws_id = rt.base().workspace_id().expect("workspace id");
    let sql = "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, input_json, \
        scheduled_at, started_at, finished_at, duration_ms, created_at) \
        VALUES (?1, ?2, 'task_pr_pipeline', 1, 'success', ?3, \
        '2026-10-03T01:00:00+00:00', '2026-10-03T01:00:01+00:00', \
        '2026-10-03T01:30:00+00:00', 1799000, '2026-10-03T01:00:00+00:00')";
    let run_input = json!({ "task_ids": [task_id], "prompt": SECRET }).to_string();
    ws.store()
        .execute(sql, rusqlite::params![RUN_ID, ws_id, run_input])
        .expect("seed run");

    let mut state = PipelineState::new(RUN_ID.into(), "task_pr_pipeline".into(), json!({}));
    let rec_pipe = |ps: &mut PipelineState, step: &str, out: Value| {
        let idx = shipped_step_index("task_pr_pipeline", step);
        ps.record_step(idx, JobRunState::Success, Some(out.clone()), None);
        ps.record_pipeline_output(step, out);
    };
    let commit_out = json!({
        "phase": "commit", "decision": "performed", "committed": true,
        "commit_sha": HEAD, "base_sha": BASE, "job_run_id": RUN_ID, "task_id": task_id,
    });
    rec_pipe(&mut state, "commit", commit_out);
    let merge = json!({
        "merged": true, "pr_number": "4242", "landed_commit": LANDED,
        "delivery_evidence": {"token": SECRET},
    });
    rec_pipe(
        &mut state,
        "complete_pr",
        json!({ "phase": "complete", "merge": merge }),
    );
    core_run::write_run_state(stored, RUN_ID, &state).expect("write checkpoints");

    let delivery = |mcp: &mut McpClient, run_id: Option<&str>| {
        let mut req = json!({ "id": task_id, "field": "delivery" });
        if let Some(rid) = run_id {
            req["run_id"] = json!(rid);
        }
        mcp.ok("orbit_task_show", req)
    };
    let obs = delivery(&mut cl, Some(RUN_ID));
    assert_eq!(delivery(&mut cl, None), obs);
    check_ptrs!(
        obs,
        "/delivery_status" => "landed", "/workspace_id" => ws_id,
        "/commit/status" => "committed", "/commit/base_sha" => BASE,
        "/commit/head_sha" => HEAD, "/commit/provenance/activity" => "git_commit",
        "/landing/status" => "merged", "/landing/method" => "pull_request",
        "/landing/landed_commit" => LANDED, "/landing/pr_number" => 4242,
    );
    let fields = argv(
        "schema_version workspace_id repository task_id run_id job_id run_state \
         run_finished_at delivery_status commit landing",
    );
    let obs_keys: BTreeSet<&str> = obs
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(obs_keys, fields.iter().copied().collect::<BTreeSet<_>>());
    assert!(!obs.to_string().contains(SECRET), "leaked secret: {obs}");

    let foreign_req = json!({ "id": foreign_id, "field": "delivery", "run_id": RUN_ID });
    let foreign = cl.err_code("orbit_task_show", foreign_req, "invalid_input");
    for field in &fields {
        assert!(
            foreign.get(field).is_none(),
            "refused delivery leaked {field}"
        );
    }
    let show_run = json!({"action": "show", "id": RUN_ID});
    cl.err_code("orbit_run", show_run, "capability_denied");
    drop(cl);

    let rows = audit_rows(&ws, &["--tool", "orbit.task.show"]);
    let rows_arr = rows.as_array().unwrap();
    let ok_count = rows_arr
        .iter()
        .filter(|row| row["status"] == "success")
        .count();
    assert!(ok_count == 2 && rows_arr.len() == 3, "{rows}");
    assert!(!rows.to_string().contains(SECRET), "audit leaked secret");

    let req_str = json!({ "id": task_id, "field": "delivery" }).to_string();
    let flt = [
        "tool",
        "run",
        "orbit.task.show",
        "--input",
        &req_str,
        "--fields",
        "run_id,delivery_status",
    ];
    assert_eq!(
        ws.run_json(&flt),
        json!({ "run_id": RUN_ID, "delivery_status": "landed" })
    );

    let mut cl = ws.serve();
    cl.update_task(
        &task_id,
        json!({ "plan": "Read delivery checkpoints.", "model": "codex" }),
    );
    cl.update_task(&task_id, json!({ "status": "backlog", "model": "codex" }));
    drop(cl);

    let store = stored.sqlite_store().unwrap();
    let mut source = core_run::show_job_run_observed(stored, RUN_ID).unwrap();
    source.state = JobRunState::Failed;
    store
        .write(|tx| tx.job_run().put(&ws_id, &source, None))
        .unwrap();
    let land_idx = shipped_step_index("task_pr_pipeline", "complete_pr");
    state.step_states.remove(&land_idx);
    state.step_outputs.remove(&land_idx);
    state
        .pipeline
        .as_object_mut()
        .unwrap()
        .remove("complete_pr");
    core_run::write_run_state(stored, RUN_ID, &state).unwrap();

    let put_step = |run_id: &str, index: u32, id: &str, at| {
        let step = JobRunStep {
            held_cause: None,
            lock_wait_ms: None,
            step_index: index,
            target_type: JobTargetType::Activity,
            target_id: id.into(),
            started_at: Some(at),
            finished_at: Some(at),
            duration_ms: Some(0),
            exit_code: Some(0),
            agent_response_json: None,
            state: JobRunState::Success,
            error_code: None,
            failure_code: None,
            error_message: None,
        };
        store
            .write(|tx| tx.job_run().put_step(&ws_id, run_id, &step))
            .unwrap();
    };
    let commit_idx = shipped_step_index("task_pr_pipeline", "commit");
    put_step(RUN_ID, commit_idx, "commit", source.created_at);
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let sub = core_run::submit_resume_run(&rt, RUN_ID, Some("fixture"), None).unwrap();
    let rids = std::slice::from_ref(&sub.run_id);
    core_run::wait_pipeline_runs(&rt, rids, 10, 1, Some("fixture")).unwrap();

    let mut resumed = core_run::show_job_run_observed(stored, &sub.run_id).unwrap();
    let mut inh = core_run::read_run_state(stored, &resumed.run_id)
        .unwrap()
        .unwrap();
    let merge_done = json!({"merged": true, "pr_number": "4242", "landed_commit": LANDED});
    rec_pipe(
        &mut inh,
        "complete_pr",
        json!({"phase": "complete", "merge": merge_done}),
    );
    let sync = json!({"head_before": HEAD, "head_after": "4".repeat(40)});
    inh.record_pipeline_output("sync_base", sync);
    inh.compact_for_terminal(JobRunState::Success);
    core_run::write_run_state(stored, &resumed.run_id, &inh).unwrap();
    put_step(&resumed.run_id, 0, "complete_pr", resumed.created_at);
    resumed.state = JobRunState::Success;
    store
        .write(|tx| tx.job_run().put(&ws_id, &resumed, None))
        .unwrap();

    let mut cl = ws.serve();
    let orig = delivery(&mut cl, Some(RUN_ID));
    check_ptrs!(orig, "/delivery_status" => "committed", "/landing/status" => "not_reached");
    let obs = delivery(&mut cl, Some(&resumed.run_id));
    assert_eq!(delivery(&mut cl, None), obs);
    check_ptrs!(
        obs,
        "/delivery_status" => "landed", "/commit/head_sha" => HEAD,
        "/commit/observed_at" => source.created_at, "/commit/provenance/source_run_id" => RUN_ID,
        "/landing/provenance/source_run_id" => resumed.run_id,
        "/landing/provenance/step_index" => land_idx, "/landing/landed_commit" => LANDED,
    );
    assert_eq!(
        core_run::read_run_state(stored, RUN_ID).unwrap().unwrap(),
        state
    );
    assert!(!obs.to_string().contains(SECRET));
    drop(cl);

    let cli_req = json!({"id": task_id, "field": "delivery", "run_id": resumed.run_id});
    assert_eq!(ws.tool_json("orbit.task.show", cli_req), obs);
}

fn a_replica_mcp_session_enforces_checkout_capability_classes() {
    let ws = McpWorkspace::init_replica_of("hm_remote_owner");
    let mut cl = ws.serve_with_args(&["--toolset", "automation,runs,exec"]);
    for (name, args) in [
        (
            "orbit_friction",
            json!({"action": "add", "body": "no fork", "model": "codex"}),
        ),
        (
            "orbit_search",
            json!({ "query": "no search", "model": "codex" }),
        ),
        ("orbit_auto_task", json!({"action": "list"})),
        (
            "orbit_friction",
            json!({"action": "update", "id": "F2099-01-001", "status": "triaged"}),
        ),
    ] {
        cl.err_parts(name, args, "capability_refused", &["control_plane"]);
    }

    let listed = ws.run_json(&["friction", "list", "--status", "all", "--json"]);
    let items = listed.as_array().or_else(|| {
        listed
            .get("items")
            .and_then(Value::as_array)
            .or_else(|| listed.get("frictions").and_then(Value::as_array))
    });
    assert!(items.is_some_and(Vec::is_empty), "{listed}");

    let ws_list = cl.ok("orbit_workspace_list", json!({ "include": ["crews"] }));
    let rows = array_of(&ws_list, "workspaces");
    let crew_ok = |row: &Value| row["crews"]["crews"].is_array() || row["crews_error"].is_string();
    assert!(!rows.is_empty() && rows.iter().all(crew_ok));

    let marker = ws.work.join("replica-command-exec-must-not-run");
    cl.err_code("orbit_run", json!({"action": "list"}), "capability_denied");
    let exec = json!({ "argv": ["touch", utf8(&marker)], "working_directory": ws.work });
    cl.err_code("orbit_command_exec", exec, "capability_denied");
    assert!(!marker.exists());
}

fn an_operator_served_mcp_session_reaches_a_governed_tool() {
    let ws = McpWorkspace::init();
    let mut agent = ws.serve_with_args_and_env(&["--toolset", "runs"], &[("ORBIT_OPERATOR", "1")]);
    let req = json!({"action": "list"});
    let denied = agent.err_parts(
        "orbit_run",
        req,
        "capability_denied",
        &["orbit mcp serve --operator"],
    );
    assert_message_lacks(&denied, &["re-run it with ORBIT_OPERATOR=1"]);
    drop(agent);
    assert_run_list_empty(&mut ws.serve_with_args(&["--operator"]));
}

fn compact_agent_answers_have_a_serialized_budget() {
    let ws = McpWorkspace::init();
    let resp_file = ws.home.join("oversized-answer.json");
    let quoted = orbit_common::process::shell::quote_posix_arg(utf8(&resp_file));
    let mut cl = ws.serve_agent(
        &format!("#!/bin/sh\ncat > /dev/null\ncat {quoted}\n"),
        &["--operator", "--toolset", "pipelines"],
        &[("ORBIT_CLI_RUNNER_OUTPUT_CAPTURE_LIMIT_BYTES", "2097152")],
    );
    let large = "界🙂\n\"\\".repeat(24_000);
    for result in [
        json!({"summary": "large report", "report_markdown": large}),
        json!({"summary": "nested values", "nested": {"reports": [{"text": large}]}}),
        json!({
            "summary": "large collections",
            "findings": vec![json!({"detail": "界🙂\n\"\\".repeat(20)}); 600],
            "next_steps": vec![json!({"action": "界🙂\n\"\\".repeat(20)}); 600],
        }),
        json!({"summary": "界🙂\n\"\\\u{0001}".repeat(2000)}),
    ] {
        let env = json!({"schemaVersion": 1, "status": "success", "result": result, "error": null});
        fs::write(&resp_file, serde_json::to_vec(&env).unwrap()).unwrap();
        let inv_req = json!({"job_name": "agent_invoke_pipeline", "input": {}, "model": "codex"});
        let sub = cl.ok("orbit_pipeline_invoke", inv_req);
        let run_id = sub["run_id"].as_str().unwrap();
        assert_eq!(wait_for_run(&mut cl, run_id)["state"], "success");

        let mut prev = None;
        for limit in [1, 50] {
            let b_req = json!({
                "action": "show", "workspace": "ws_mcp-roundtrip",
                "view": "bounded", "id": run_id, "limit": limit,
            });
            let bounded = cl.ok("orbit_run", b_req);
            let inv = &bounded["run"]["agent_invocation"];
            let ans = &inv["answer"];
            let bytes = serde_json::to_vec(ans).unwrap();
            assert!(bytes.len() <= 4096, "compact answer {} bytes", bytes.len());
            check_ptrs!(inv, "/answer_max_bytes" => 4096, "/answer_truncated" => true);
            assert!(inv.get("preview").is_none() && ans.get("final_message").is_none());
            assert_eq!(inv["summary"], ans["summary"]);

            let omitted = array_of(inv, "answer_omitted_fields");
            if result.get("report_markdown").is_some() || result.get("nested").is_some() {
                assert!(omitted.contains(&json!("extra")) && ans.get("extra").is_none());
            } else if result.get("findings").is_some() {
                for field in ["findings", "next_steps"] {
                    assert!(omitted.contains(&json!(field)) && ans.get(field).is_none());
                }
            } else {
                assert_ne!(ans["summary"], result["summary"]);
            }
            let text = std::str::from_utf8(&bytes).expect("UTF-8");
            assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *ans);
            if let Some(summary) = ans["summary"].as_str() {
                assert!(
                    result["summary"].as_str().unwrap().starts_with(summary) && !summary.is_empty()
                );
            }
            if let Some(prev_ans) = &prev {
                assert_eq!(ans, prev_ans);
            }
            prev = Some(ans.clone());

            let ret = &inv["answer_retrieval"];
            check_ptrs!(ret, "/tool" => "orbit.run", "/arguments/action" => "show");
            assert!(ret["arguments"].get("view").is_none());
            let full = cl.ok("orbit_run", ret["arguments"].clone());
            let full_ans = &full["agent_invocation"]["answer"];
            assert_eq!(full_ans["summary"], result["summary"]);
            for field in ["findings", "next_steps"] {
                assert_eq!(
                    full_ans[field],
                    result.get(field).cloned().unwrap_or(json!([]))
                );
            }
            let mut extra = result.as_object().unwrap().clone();
            for field in ["summary", "findings", "next_steps"] {
                extra.remove(field);
            }
            assert_eq!(full_ans["extra"], Value::Object(extra));
        }
    }
}

fn an_invocation_without_a_response_envelope_fails_with_its_reason() {
    let ws = McpWorkspace::init();
    let script =
        "#!/bin/sh\ncat > /dev/null\nprintf '%s\\n' 'I looked around and everything seems fine.'\n";
    let mut cl = ws.serve_agent(script, &["--operator", "--toolset", "pipelines"], &[]);
    let inv_req = json!({"job_name": "agent_invoke_pipeline", "input": {}, "model": "codex"});
    let run_id = cl.ok("orbit_pipeline_invoke", inv_req)["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let term = wait_for_run(&mut cl, &run_id);
    let inv = &term["agent_invocation"];
    assert_eq!(term["state"], "failed", "{term}");
    assert!(has_text(&inv["failure_reason"], "response envelope"));
    assert!(inv["stdout_blob_ref"].as_str().is_some() && inv["answer"].is_null());

    let b_req =
        json!({"action": "show", "workspace": "ws_mcp-roundtrip", "view": "bounded", "id": run_id});
    let b_inv = &cl.ok("orbit_run", b_req)["run"]["agent_invocation"];
    assert_eq!(b_inv["outcome"], "failed");
    assert!(has_text(&b_inv["failure_reason"], "response envelope"));
    assert!(b_inv["stdout_blob_ref"].as_str().is_some());
    assert!(stdout(&ws.run_ok(&["run", "logs", &run_id])).contains("everything seems fine"));
}

#[test]
fn agent_invocation_answers_and_envelopes() {
    rows!(
        compact_agent_answers_have_a_serialized_budget,
        an_invocation_without_a_response_envelope_fails_with_its_reason
    );
}

#[test]
fn fresh_workspace_init_mcp_explains_local_ship_and_allows_pr_worktree_setup() {
    for mode in ["local", "pr"] {
        let temp = tempdir().expect("tempdir");
        let (home, work, remote) = (
            temp.path().join("home"),
            temp.path().join("work"),
            temp.path().join("remote.git"),
        );
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&work).unwrap();
        plant_agent_cli_stub(&McpWorkspace::stub_bin_dir(&home), "codex");

        let git = |dir: &Path, line: &str| crate::git_repo::run(dir, &argv(line));
        git(&work, "init --quiet -b main");
        crate::git_repo::run(&work, &["config", "user.name", "Orbit Test"]);
        git(&work, "config user.email orbit-test@example.invalid");
        fs::write(work.join("README.md"), "first commit\n").unwrap();
        fs::write(work.join(".gitignore"), "").unwrap();
        git(&work, "add README.md .gitignore");
        crate::git_repo::run(&work, &["commit", "--quiet", "-m", "first commit"]);
        crate::git_repo::run(temp.path(), &["init", "--quiet", "--bare", utf8(&remote)]);
        crate::git_repo::run(&work, &["remote", "add", "origin", utf8(&remote)]);
        git(&work, "push --quiet -u origin main");
        if mode == "pr" {
            git(
                &work,
                "remote add upstream https://github.com/orbit-test/fresh-host.git",
            );
        }

        let init = argv("init --non-interactive --machine-name fresh-host --task-prefix FRH");
        cli_ok(&work, &home, &init);
        fs::create_dir_all(work.join(".claude")).unwrap();
        let ws_init = format!("workspace init --mcp --ship-mode {mode}");
        let report = stdout(&cli_ok(&work, &home, &argv(&ws_init)));
        for path in [".claude/settings.json", ".gitignore", ".mcp.json"] {
            assert!(
                report.contains(path) && work.join(path).is_file(),
                "missing {path}"
            );
        }
        assert!(report.contains("commit"), "{report}");

        let st_out = crate::git_repo::command()
            .args(["status", "--porcelain", "--untracked-files=all"])
            .current_dir(&work)
            .output()
            .unwrap();
        assert_command_succeeded("git status", &st_out);
        for entry in stdout(&st_out).lines() {
            assert!(report.contains(&entry[3..]), "init omitted {}", &entry[3..]);
        }

        let mut add = argv("task add --complexity low --context file:README.md --crew sol");
        add.extend(["--status", "backlog", "--json", "--title", "First task"]);
        let task = stdout_json(&cli_ok(&work, &home, &add));
        let ship = format!("run ship {} --json", id_of(&task));
        let parent_id = stdout_json(&cli_ok(&work, &home, &argv(&ship)))["run_id"]
            .as_str()
            .unwrap()
            .to_string();

        let deadline = Instant::now() + RESPONSE_TIMEOUT;
        let hist_cmd = format!("run history -j task_{mode}_pipeline --no-reconcile --json");
        let leaf = loop {
            let hist = stdout_json(&cli_ok(&work, &home, &argv(&hist_cmd)));
            let Some(run_id) = hist["runs"][0]["run_id"].as_str() else {
                assert!(
                    Instant::now() < deadline,
                    "ship {parent_id} did not dispatch"
                );
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            let show = format!("run show {run_id} --no-reconcile --json");
            let run = stdout_json(&cli_ok(&work, &home, &argv(&show)));
            if matches!(
                run["run"]["state"].as_str(),
                Some("success" | "failed" | "timeout")
            ) {
                break run;
            }
            assert!(Instant::now() < deadline, "worktree setup timed out");
            std::thread::sleep(Duration::from_millis(100));
        };
        if mode == "local" {
            assert_eq!(leaf["run"]["state"], "failed");
            let err = leaf["run"]["error_message"].as_str().unwrap();
            assert!(
                err.contains("worktree_setup")
                    && err.contains(".gitignore")
                    && err.contains("Commit or stash")
                    && !err.contains(".claude/settings.json")
                    && !err.contains(".mcp.json"),
                "{err}"
            );
        } else {
            assert_eq!(leaf["pipeline_state"]["step_states"]["0"], "success");
        }
    }
}

fn mcp_serve_lists_the_canonical_surface_outside_any_checkout() {
    let ws = McpWorkspace::init();
    let mut cl = ws.serve_from(&ws.scratch("scratch"), "outside-checkout", None);
    let listed = cl.tools_list();
    assert!(tool_names(&listed).contains(&"orbit_task_show"));

    cl.err_msg(
        "orbit_task_show",
        json!({ "id": "ORB-00001" }),
        &["ORB-00001"],
    );
    let parts: Vec<&str> = "requires an explicit workspace selector|orbit_workspace_list|\
         returned `ws_*` ID|orbit workspace init|never infers one from the server process cwd"
        .split('|')
        .collect();
    cl.err_msg("orbit_task_list", json!({}), &parts);
    let ws_desc = tool_workspace_description(&listed, "orbit_task_list");
    assert_eq!(ws_desc, SHARED_WORKSPACE_DESCRIPTION);
    assert!(requires_selector(find_tool(
        tools_array(&listed),
        "orbit_task_list"
    )));

    let scoped = cl.task_list(json!({ "workspace": "ws_mcp-roundtrip", "limit": 1 }));
    assert!(scoped.get("tasks").is_some());
    drop(cl);

    let (count, aud) = audit_tuple(
        &ws.store(),
        "SELECT COUNT(*), status, trace_id, caller_machine_id, process_machine_id \
         FROM audit_events WHERE tool_name = 'orbit.task.show'",
        4,
    );
    assert_eq!(count, 1);
    assert_eq!(aud[0].as_deref(), Some("failure"));
    assert_prefixed(&aud[1], "trace-");
    assert_eq!(aud[2], aud[3]);
}

fn task_artifact_get_is_global_by_default_across_tool_run_task_cli_and_mcp() {
    let ws = McpWorkspace::init();
    let co_b = ws.home.join("checkout-b");
    init_checkout(&ws.home, &co_b, "checkout-b");
    let sel_b = utf8(&co_b);
    let in_b = |tool: &str, input: Value| {
        let req = merged(input, json!({ "workspace": sel_b, "model": "codex" }));
        stdout_json(&tool_ok_at(&co_b, &ws.home, tool, req))
    };
    let title = "Owned by checkout B, read from checkout A";
    let id = id_of(&in_b(
        "orbit.task.add",
        json!({ "title": title, "description": title, "complexity": "low" }),
    ));
    let payload = "globally addressable payload";
    fs::write(co_b.join("qa-note.md"), payload).unwrap();
    let put =
        json!({ "action": "put", "id": id, "source_path": "qa-note.md", "path": "qa/note.md" });
    in_b("orbit.task.artifact", put);

    let get = json!({ "action": "get", "id": id, "path": "qa/note.md" });
    assert_eq!(
        ws.tool_json("orbit.task.artifact", get.clone())["content"],
        payload
    );
    assert!(stdout(&ws.run_ok(&["task", "artifact", "get", &id, "qa/note.md"])).contains(payload));
    assert_eq!(
        ws.serve().ok("orbit_task_artifact", get.clone())["content"],
        payload
    );

    let sel_a = utf8(&ws.work);
    let foreign = merged(get, json!({ "workspace": sel_a })).to_string();
    let t_out = ws.run(&["tool", "run", "orbit.task.artifact", "--input", &foreign]);
    assert_cli_failed(&t_out, &[&id], &[], "tool filter");
    let c_args = [
        "--workspace",
        sel_a,
        "task",
        "artifact",
        "get",
        &id,
        "qa/note.md",
    ];
    assert_cli_failed(&ws.run(&c_args), &[&id], &[], "cli filter");
}

fn task_and_delivery_refusals_use_the_calling_surface_syntax() {
    let ws = McpWorkspace::init();
    let id = author_task(&ws, "Surface-specific task recovery");
    for (line, code, remedy) in [
        (
            format!("run show {id}"),
            "job_run_not_found",
            format!("orbit task show {id} --fields delivery"),
        ),
        (
            format!("task show {id} --fields delivery"),
            "invalid_input",
            format!("orbit task show {id}"),
        ),
        (
            "task show TST-99999".into(),
            "task_not_found",
            "orbit task list".into(),
        ),
    ] {
        let mut args = argv(&line);
        let out = ws.run(&args);
        assert_eq!(out.status.code(), Some(1));
        assert_cli_failed(&out, &[&remedy], &["orbit.task.", "orbit_task_"], "CLI");
        args.push("--json");
        let out = ws.run(&args);
        assert_eq!(out.status.code(), Some(1));
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(err["code"], code, "{err}");
        assert!(err["error"].as_str().unwrap().contains(&remedy));
    }
    ws.run_ok(&["task", "show", &id]);
    ws.run_ok(&["task", "list"]);

    let del_rem = format!("orbit_task_show {}", json!({"id": id, "field": "delivery"}));
    let show_rem = format!("orbit_task_show {}", json!({"id": id}));
    let list_rem = "orbit_run {\"action\":\"list\"}";
    let run_list = json!({"action": "list"});
    let no_cli = ["orbit task ", "orbit.task."];

    let mut cl = ws.serve_with_args(&argv("--operator --role operator"));
    let names = cl.advertised();
    for tool in ["orbit_task_list", "orbit_task_show", "orbit_run"] {
        assert!(names.contains(tool), "{tool}");
    }
    let check_ref = |mcp: &mut McpClient, tool, req, code, parts: &[&str], lacks: &[&str]| {
        assert_message_lacks(&mcp.err_parts(tool, req, code, parts), lacks);
    };
    let show_id = json!({"action": "show", "id": id});
    let show_bogus = json!({"action": "show", "id": "jrun-bogus"});
    let no_run = ["ask an operator", "orbit run ", "orbit.task."];
    let no_task = ["ask an operator", "orbit_task_show", "task show"];
    for (tool, req, code, parts, lacks, ok_tool, ok_req) in [
        (
            "orbit_run",
            show_id,
            "not_found",
            &[list_rem, &del_rem][..],
            &no_run[..],
            "orbit_run",
            run_list.clone(),
        ),
        (
            "orbit_run",
            show_bogus.clone(),
            "not_found",
            &[list_rem][..],
            &no_task[..],
            "orbit_run",
            run_list.clone(),
        ),
        (
            "orbit_task_show",
            json!({"id": "TST-99999"}),
            "not_found",
            &["orbit_task_list"][..],
            &no_cli[..],
            "orbit_task_list",
            json!({}),
        ),
        (
            "orbit_task_show",
            json!({"id": id, "field": "delivery"}),
            "invalid_input",
            &[show_rem.as_str()][..],
            &no_cli[..],
            "orbit_task_show",
            json!({"id": id}),
        ),
    ] {
        check_ref(&mut cl, tool, req, code, parts, lacks);
        cl.ok(ok_tool, ok_req);
    }

    let bogus = ws.run(&["run", "show", "jrun-bogus"]);
    assert_eq!(bogus.status.code(), Some(1));
    assert_cli_failed(
        &bogus,
        &["orbit run history"],
        &["task show"],
        "run-shaped ID",
    );

    let mut reader = ws.serve_with_args(&argv("--operator --role reader"));
    let r_names = reader.advertised();
    assert!(r_names.contains("orbit_run") && r_names.contains("orbit_task_show"));
    check_ref(
        &mut reader,
        "orbit_run",
        show_bogus,
        "not_found",
        &[list_rem],
        &no_task[..2],
    );
    reader.ok("orbit_run", run_list);
}

fn missing_artifact_names_the_listing_in_each_surface_syntax() {
    let (ws, mut cl, id) = McpWorkspace::with_task("Surface-specific artifact hint");
    let out = ws.run(&["task", "artifact", "get", &id, "nope.txt"]);
    assert_cli_failed(
        &out,
        &["orbit task show", "--fields artifacts"],
        &["orbit.task.show"],
        "CLI",
    );
    let get = json!({"action": "get", "id": id, "path": "nope.txt"});
    let refused = cl.err_parts(
        "orbit_task_artifact",
        get,
        "not_found",
        &["orbit_task_show", "field: \"artifacts\""],
    );
    let pfx_msg = format!("task artifact not found: {id}/nope.txt");
    assert!(
        refused["message"]
            .as_str()
            .unwrap_or_default()
            .starts_with(&pfx_msg)
    );

    let prefix = id.split_once('-').map_or("ORB", |(pfx, _)| pfx);
    let unknown = format!("{prefix}-99999");
    let miss = cl.err(
        "orbit_task_artifact",
        json!({"action": "get", "id": unknown, "path": "nope.txt"}),
    );
    let want_msg =
        format!("task not found: {unknown}; see `orbit_task_list {{}}` for valid task IDs");
    assert_eq!(miss, json!({ "code": "not_found", "message": want_msg }));
}

#[test]
fn surface_refusal_syntax_contracts() {
    rows!(
        agents_show_missing_row_names_scorecard_and_window_recovery,
        task_and_delivery_refusals_use_the_calling_surface_syntax,
        missing_artifact_names_the_listing_in_each_surface_syntax
    );
}

fn every_workspace_scoped_tool_behavior_matches_its_advertised_selector_requirement() {
    let ws = McpWorkspace::init();
    let mut cmd = McpWorkspace::orbit_command(&ws.scratch("scratch"), &ws.home);
    cmd.args(argv("mcp serve --operator --toolset all"));
    let mut cl = handshake(&mut cmd, "selector-wording-audit", None);
    let listed = cl.tools_list();
    let advertised = tools_array(&listed);
    let run_bound = run_bound_tool_names();

    for def in orbit_mcp::canonical_mcp_tool_definitions()
        .unwrap()
        .iter()
        .filter(|def| {
            def.scope == orbit_types::tool::McpToolScope::WorkspaceRequired
                && !run_bound.contains(def.schema.name.as_str())
        })
    {
        let name = def.schema.name.as_str();
        let adv_name = orbit_types::tool::mcp_advertised_tool_name(name);
        let req_sel = requires_selector(find_tool(advertised, &adv_name));
        let res = cl.call_tool(&adv_name, json!({}));
        let sc = res.get("structuredContent");
        assert_ne!(
            sc.and_then(|val| val["code"].as_str()).unwrap_or_default(),
            "toolset_not_enabled",
            "{name}"
        );
        let msg = sc
            .and_then(|val| val["message"].as_str())
            .unwrap_or_default();
        let refused =
            res["isError"] == true && msg.contains("requires an explicit workspace selector");
        assert_eq!(refused, req_sel, "{name}: {msg}");
    }
}

fn uninitialized_unbound_mcp_launch_gives_setup_guidance_without_operator_authority() {
    let raw = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server.json"))
        .unwrap();
    let reg: Value = serde_json::from_str(&raw).unwrap();
    let pkg_args = json!([
        { "type": "positional", "value": "mcp" },
        { "type": "positional", "value": "serve" }
    ]);
    check_ptrs!(
        reg,
        "/name" => "io.github.constellation-works/orbit",
        "/packages/0/identifier" => "@orbit-tools/cli",
        "/packages/0/packageArguments" => pkg_args,
    );
    assert!(!raw.contains("--operator"));

    let temp = tempdir().unwrap();
    let (home, scratch) = (temp.path().join("home"), temp.path().join("scratch"));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&scratch).unwrap();
    let child = McpWorkspace::orbit_command(&scratch, &home)
        .args(["mcp", "serve"])
        .spawn_piped();
    let (mut cl, init) = McpClient::initialized(
        child,
        McpClient::initialize_params("registry-clean-launch", None),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "orbit-mcp");

    let listed = cl.tools_list();
    assert!(tool_names(&listed).contains(&"orbit_workspace_list"));
    let tools = tools_array(&listed);
    assert!(requires_selector(find_tool(tools, "orbit_task_list")));
    assert!(!requires_selector(find_tool(tools, "orbit_task_show")));
    let parts: Vec<&str> = "orbit_workspace_list|returned `ws_*` ID|orbit init|\
         orbit workspace init|never infers one from the server process cwd"
        .split('|')
        .collect();
    cl.err_msg("orbit_task_list", json!({}), &parts);
    assert_eq!(
        cl.ok("orbit_workspace_list", json!({}))["workspaces"],
        json!([])
    );
}

fn ssh_marked_mcp_server_audits_caller_and_server_identity_separately() {
    let ws = McpWorkspace::init();
    let (mut cl, init) = ws.remote_from_scratch("remote-roundtrip");
    assert_eq!(init["result"]["serverInfo"]["name"], "orbit-mcp");
    let listed = cl.tools_list();
    let names = tool_names(&listed);
    assert!(names.contains(&"orbit_task_add") && names.contains(&"orbit_friction"));

    let workspaces = cl.ok("orbit_workspace_list", json!({}));
    assert!(
        workspaces["machine_id"].as_str().is_some()
            && !array_of(&workspaces, "workspaces").is_empty()
    );

    let sel = json!({ "workspace": "ws_mcp-roundtrip", "model": "codex" });
    let created = cl.add_task_with("Remote server round trip", sel);
    assert_eq!(created["title"], "Remote server round trip");
    let wire = serde_json::to_string(&(listed, created)).unwrap();
    assert!(
        !wire.contains(ws.work.to_string_lossy().as_ref())
            && !wire.contains(ws.home.to_string_lossy().as_ref())
    );
    drop(cl);

    let conn = ws.store();
    let (cnt, aud) = audit_tuple(
        &conn,
        "SELECT COUNT(*), workspace_id, caller_machine_id, process_machine_id, \
         transport, trace_id, caller_ip FROM audit_events WHERE tool_name = 'orbit.task.add'",
        6,
    );
    assert_eq!(cnt, 1);
    assert_eq!(aud[0].as_deref(), Some("ws_mcp-roundtrip"));
    assert_eq!(aud[1].as_deref(), Some("hm_caller"));
    assert_prefixed(&aud[2], "hm_");
    assert_ne!(aud[1], aud[2]);
    assert_eq!(aud[3].as_deref(), Some("ssh-mcp"));
    assert_prefixed(&aud[4], "trace-");
    assert_eq!(aud[5].as_deref(), Some("192.0.2.8"));

    let (ws_cnt, ws_aud) = audit_tuple(
        &conn,
        "SELECT COUNT(*), workspace_id, caller_machine_id, process_machine_id, \
         process_machine_name, transport, trace_id, caller_ip \
         FROM audit_events WHERE tool_name = 'orbit.workspace.list'",
        7,
    );
    assert_eq!(ws_cnt, 1);
    assert!(ws_aud[0].is_none() && ws_aud[3].is_some());
    assert_eq!(ws_aud[1].as_deref(), Some("hm_caller"));
    assert_prefixed(&ws_aud[2], "hm_");
    assert_eq!(ws_aud[4].as_deref(), Some("ssh-mcp"));
    assert_prefixed(&ws_aud[5], "trace-");
    assert_eq!(ws_aud[6].as_deref(), Some("192.0.2.8"));
}

fn mcp_listen_round_trips_over_a_loopback_socket_and_audits_the_peer_ip() {
    let ws = McpWorkspace::init();
    let (mut cl, addr) = ws.listen();
    assert!(cl.advertised().contains("orbit_task_add"));

    let created = cl.add_task_full("Listener round trip", "Created over TCP");
    assert_eq!(created["title"], "Listener round trip");
    assert_eq!(
        cl.show_task(&id_of(&created))["title"],
        "Listener round trip"
    );
    drop(cl);
    assert!(TcpStream::connect(addr).is_err());

    let (cnt, aud) = audit_tuple(
        &ws.store(),
        "SELECT COUNT(*), status, transport, caller_ip, trace_id \
         FROM audit_events WHERE tool_name = 'orbit.task.add'",
        4,
    );
    assert_eq!(cnt, 1);
    assert_eq!(aud[0].as_deref(), Some("success"));
    assert_eq!(aud[1].as_deref(), Some("local"));
    assert_eq!(aud[2].as_deref(), Some("127.0.0.1"));
    assert_prefixed(&aud[3], "trace-");
}

fn mcp_listen_workspace_flag_binds_the_sessions_it_accepts() {
    let ws = McpWorkspace::init();
    let (mut cl, _) = ws.listen_client(&["--workspace", "ws_mcp-roundtrip"]);
    let res = cl.initialize(McpClient::initialize_params("listen-bound", None));
    assert_eq!(res["result"]["serverInfo"]["name"], "orbit-mcp");
    assert_selector_optional(&mut cl, "orbit_task_list");
    let created = cl.add_task_full("Bound listener task", "No per-call workspace");
    assert_eq!(created["title"], "Bound listener task");
    let list = cl.task_list(json!({ "limit": 5 }));
    assert_record_field(&list, "tasks", "title", json!("Bound listener task"));
}

fn mcp_serve_round_trips_records_against_a_temp_workspace() {
    let (ws, mut cl) = McpWorkspace::served();
    let rel = json!({ "type": "related_to", "target": "DK-00042" });
    let desc = "Created over the MCP stdio transport";
    let fields = json!({
        "description": desc, "complexity": "medium", "type": "chore",
        "tags": ["mcp-roundtrip"], "crew": "sol", "orchestrator": "sol", "relations": [rel],
    });
    let created = cl.add_task_with("MCP round-trip task", fields);
    let id = id_of(&created);
    check_ptrs!(created, "/title" => "MCP round-trip task", "/status" => "proposed");
    cl.update_task(&id, json!({ "job_run_id": "jrun-mcp-projection" }));

    let shown = cl.show_task(&id);
    check_ptrs!(
        shown,
        "/id" => id, "/title" => "MCP round-trip task", "/description" => desc,
        "/tags" => ["mcp-roundtrip"], "/crew" => "sol", "/orchestrator" => "sol",
        "/job_run_id" => "jrun-mcp-projection",
    );
    let identity = shown["workspace"].clone();
    assert!(identity["id"].is_string() && identity["name"].is_string());
    let ws_f = json!({ "fields": ["workspace"] });
    let show_ws = cl.ok("orbit_task_show", merged(json!({ "id": id }), ws_f.clone()));
    assert_eq!(show_ws, json!({ "workspace": identity }));
    let upd_ws = cl.update_task(&id, merged(json!({ "priority": "medium" }), ws_f.clone()));
    assert_eq!(upd_ws["workspace"], identity);
    assert_eq!(
        cl.add_task_with("Workspace projection", ws_f)["workspace"],
        identity
    );

    let verified = merged(rel, json!({ "verification": "not verifiable here" }));
    let mixed = ["status", "relations", "external_refs", "job_run_id"];
    let exp_proj = json!({
        "status": "proposed", "relations": [verified],
        "external_refs": [], "job_run_id": "jrun-mcp-projection",
    });
    let show_cases = [
        (
            json!({ "fields": ["crew", "orchestrator"] }),
            json!({ "crew": "sol", "orchestrator": "sol" }),
        ),
        (
            json!({ "fields": ["status"] }),
            json!({ "status": "proposed" }),
        ),
        (
            json!({ "fields": ["artifacts"] }),
            json!({ "artifacts": [] }),
        ),
        (json!({ "fields": mixed }), exp_proj.clone()),
        (
            json!({ "field": "relations" }),
            json!({ "items": [verified] }),
        ),
        (json!({ "field": "status" }), json!({ "value": "proposed" })),
        (json!({ "field": "terminal" }), json!({ "terminal": false })),
    ];
    for (input, want) in show_cases {
        let req = merged(json!({ "id": id }), input);
        assert_eq!(cl.ok("orbit_task_show", req.clone()), want, "{req}");
    }

    let st_upd = cl.update_task(&id, json!({ "priority": "medium", "fields": ["status"] }));
    let want_st = json!({"status": "proposed", "redactions_applied": false, "redactions": []});
    assert_eq!(st_upd, want_st);
    let added = cl.add_task_with("MCP projection write", json!({ "fields": ["status"] }));
    assert!(added["status"] == "proposed" && added["warnings"].is_array());
    assert_eq!(
        cl.add_task_with("MCP bare-alias write", json!({ "field": "status" })),
        json!({ "value": "proposed" })
    );
    let def_upd = cl.update_task(&id, json!({ "priority": "medium" }));
    assert!(def_upd.get("comments").is_none() && def_upd.get("history").is_none());
    assert!(cl.update_task(&id, json!({ "fields": ["comments"] }))["comments"].is_array());

    let shown_cli = stdout(&ws.run_ok(&["task", "show", &id]));
    assert!(shown_cli.contains("Execution Crew: sol") && shown_cli.contains("Orchestrator: sol"));

    let show = |fields: &str| format!("task show {id} --json --fields {fields}");
    let tool_show = |fields: Value| {
        format!(
            "tool run orbit.task.show --input {}",
            json!({ "id": id, "fields": fields })
        )
    };
    for (line, want) in [
        (show("orchestrator"), json!("sol")),
        (show("status"), json!("proposed")),
        (
            tool_show(json!(["status"])),
            json!({ "status": "proposed" }),
        ),
        (show(&mixed.join(",")), exp_proj.clone()),
        (tool_show(json!(mixed)), exp_proj),
    ] {
        assert_eq!(ws.run_json(&argv(&line)), want, "{line}");
    }

    assert_record_field(&cl.task_list(json!({})), "tasks", "id", json!(id));
    assert!(cl.task_list(json!({ "workspace": "ws_mcp-roundtrip" }))["tasks"].is_array());

    let add_fr = json!({"action": "add", "body": "MCP D2 exposure regression", "model": "codex"});
    let fr_id = id_of(&cl.ok("orbit_friction", add_fr));
    let upd_fr = json!({"action": "update", "id": fr_id, "status": "triaged", "model": "codex"});
    assert_eq!(cl.ok("orbit_friction", upd_fr)["status"], "triaged");
}

fn mcp_serve_error_paths_return_tool_errors_and_keep_serving() {
    let ws = McpWorkspace::init();
    ws.append_config(true, "\n[decision_channel]\nenabled = true\n");
    let mut cl = ws.serve_with_args(&["--toolset", "decisions"]);

    cl.err_parts("orbit_task_add", json!({}), "invalid_input", &["title"]);
    let miss_dec = json!({"action": "show", "id": "missing-request"});
    cl.err_code("orbit_decision", miss_dec, "request_not_found");
    let mut op = ws.serve_with_args(&["--operator", "--toolset", "decision-channel"]);
    let sub = json!({
        "channel": "missing-channel", "id": "missing-request",
        "answer": "approve", "token": "invalid-token",
    });
    op.err_code("orbit_decision_submit", sub, "channel_not_registered");
    cl.err_code(
        "orbit_task_delete",
        json!({ "id": "ORB-00000" }),
        "tool_not_found",
    );
    cl.err_code("orbit_definitely_not_a_tool", json!({}), "tool_not_found");
    let bad_rpc = cl.request("orbit/no_such_method", Value::Null);
    assert_eq!(bad_rpc["error"]["code"], -32601);
    assert!(cl.task_list(json!({}))["tasks"].is_array());
}

fn mcp_workspace_argument_must_be_a_string_and_a_blank_one_defers_to_the_session() {
    let (_ws, mut cl, id) = McpWorkspace::with_task("selector probe");
    for wrong in [json!(5), json!(["other"]), json!({ "name": "other" })] {
        let req = json!({ "workspace": wrong });
        cl.err_parts(
            "orbit_task_list",
            req,
            "invalid_input",
            &["`workspace` must be a string"],
        );
    }
    for blank in ["", "   "] {
        let list = cl.task_list(json!({ "workspace": blank }));
        assert_record_field(&list, "tasks", "id", json!(id));
        let req = json!({ "id": id, "workspace": blank, "fields": ["title", "status"] });
        assert_eq!(cl.ok("orbit_task_show", req)["title"], "selector probe");
    }
}

fn mcp_task_list_fields_projects_each_task_to_an_object_of_just_those_fields() {
    let (ws, mut cl, id) = McpWorkspace::with_task("projection probe");
    let compact = cl.task_list(json!({}));
    for field in argv("description plan execution_summary acceptance_criteria") {
        assert!(compact["tasks"][0].get(field).is_none());
    }
    let cli_res = ws.tool_json("orbit.task.list", json!({}));
    let want: BTreeSet<String> = argv(
        "id title status priority type dependencies resolved_dependencies \
         implemented_by not_before created_at updated_at",
    )
    .into_iter()
    .map(str::to_string)
    .collect();
    let declared: BTreeSet<String> = orbit_common::governance::task::MINIMAL_TASK_FIELDS
        .iter()
        .map(|fl| (*fl).to_string())
        .collect();
    assert_eq!(declared, want);
    let keys = |val: &Value| {
        val["tasks"][0]
            .as_object()
            .map(|row| row.keys().cloned().collect::<BTreeSet<_>>())
    };
    assert_eq!(keys(&compact), Some(want.clone()));
    assert_eq!(keys(&cli_res), Some(want));

    let req = json!({ "fields": ["id", "description", "acceptance_criteria"] });
    assert!(cl.task_list(req)["tasks"][0]["description"].is_string());
    cl.err_msg(
        "orbit_task_list",
        json!({ "view": "bounded", "limit": 1 }),
        &["`workspace`", "orbit_workspace_list"],
    );
    for fields in [json!(["id"]), json!("id"), json!(" id ")] {
        let listed = cl.task_list(json!({ "fields": fields }));
        check_ptrs!(
            listed,
            "/tasks" => json!([{ "id": id }]), "/total" => 1, "/truncated" => false,
        );
    }
    let listed = cl.task_list(json!({ "fields": "id, title,status", "status": ["proposed"] }));
    assert_eq!(
        listed["tasks"],
        json!([{ "id": id, "title": "projection probe", "status": "proposed" }])
    );
    let bad = json!({ "fields": ["id", "titel"], "status": ["done"] });
    cl.err_parts("orbit_task_list", bad, "invalid_input", &["titel"]);
}

fn cli_tool_run_task_list_honors_json_input_fields() {
    let (ws, mut cl) = McpWorkspace::served();
    let criteria = json!(["First criterion", "Second criterion"]);
    let add = json!({
        "title": "CLI projection probe", "description": "Keep this description",
        "acceptance_criteria": criteria, "complexity": "low", "model": "codex",
    });
    let id = id_of(&ws.tool_json("orbit.task.add", add));
    let probe = |listed: &Value| {
        array_of(listed, "tasks")
            .iter()
            .find(|row| row["id"] == json!(id))
            .unwrap()
            .clone()
    };
    let cli_list = |input: Value| ws.tool_json("orbit.task.list", input);

    let fields = json!({ "fields": ["id", "description", "acceptance_criteria"] });
    let row = probe(&cli_list(fields.clone()));
    check_ptrs!(row, "/description" => "Keep this description", "/acceptance_criteria" => criteria);
    assert_eq!(row, probe(&cl.task_list(fields)));

    let flags = |flag: &str| {
        let line = format!("tool run orbit.task.list --input {{}} {flag}");
        ws.run_json(&argv(&line))
    };
    let has = |row: &Value, field: &str| row.get(field).is_some();
    let check_all = |case: &str, listed: Value, pred: &dyn Fn(&Value) -> bool| {
        assert!(
            array_of(&listed, "tasks").iter().all(pred),
            "{case}: {listed}"
        );
    };
    check_all(
        "string fields",
        cli_list(json!({ "fields": "id, description" })),
        &|row| has(row, "description"),
    );
    check_all("default", cli_list(json!({})), &|row| {
        !has(row, "description") && !has(row, "acceptance_criteria")
    });
    check_all("--fields", flags("--fields id,description"), &|row| {
        has(row, "id") && !has(row, "acceptance_criteria")
    });
    assert_eq!(
        probe(&flags("--full"))["description"],
        "Keep this description"
    );
}

fn task_mutations_are_immediately_searchable_from_the_cli_and_mcp() {
    let (ws, mut cl) = McpWorkspace::served();
    let id = cl.add_task(
        "Cobalt routing observatory regression",
        "Synchronous lexical indexing",
    );
    let search = |query: &str| ws.run_json(&["search", query, "--kind", "task", "--json"]);
    assert_eq!(search("Cobalt observatory")["results"][0]["id"], id);

    cl.update_task(
        &id,
        json!({"title": "Quartz routing telescope regression", "model": "codex"}),
    );
    assert_eq!(search("Quartz telescope")["results"][0]["id"], id);
    assert!(array_of(&search("Cobalt observatory"), "results").is_empty());
    assert!(
        ws.run_json(&["search", "reindex", "--json"])["chunks"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(search("Quartz telescope")["results"][0]["id"], id);
}

fn mcp_calls_are_audited_once_including_unknown_raw_names() {
    let (ws, mut cl) = McpWorkspace::served_with(&["--toolset", "dispatch"]);
    let codex = |input: Value| merged(input, json!({ "model": "codex" }));
    cl.ok(
        "orbit_search",
        codex(json!({ "query": "mcp-audit-marker" })),
    );
    let bad_add = json!({ "description": "missing title" });
    let ship = json!({"action": "ship", "task_ids": ["ORB-00001"]});
    for (tool, input, code) in [
        ("orbit_task_add", bad_add, "invalid_input"),
        ("orbit_removed_tool", json!({}), "tool_not_found"),
        ("orbit_workflow", ship, "capability_denied"),
    ] {
        cl.err_code(tool, codex(input), code);
    }
    drop(cl);

    let only_row = |tool_name: &str| {
        let rows = audit_rows(&ws, &["--tool", tool_name]);
        let arr = rows.as_array().unwrap();
        assert_eq!(arr.len(), 1, "one row for {tool_name}");
        arr[0].clone()
    };
    let assert_common = |row: &Value, tool: &str, status: &str| {
        check_ptrs!(
            row,
            "/tool_name" => tool, "/subcommand" => "run-mcp", "/status" => status,
            "/role" => "unverified", "/transport" => "local",
            "/effective_capabilities" => ["agent"],
        );
        assert!(row["caller_machine_id"].as_str().is_some());
        assert_eq!(row["caller_machine_id"], row["process_machine_id"]);
        assert!(row["trace_id"].as_str().is_some() && row["origin_session_id"].as_str().is_some());
    };
    for (tool, status) in [
        ("orbit.search", "success"),
        ("orbit.task.add", "failure"),
        ("orbit.workflow.ship", "denied"),
    ] {
        let row = only_row(tool);
        assert_common(&row, tool, status);
        assert!(row["workspace_id"].as_str().is_some() && row["mcp_call_id"].is_null());
        assert!(row["duration_ms"].as_i64().is_some_and(|ms| ms >= 1));
    }
    let row = only_row("orbit_removed_tool");
    assert_common(&row, "orbit_removed_tool", "denied");
    assert!(row["workspace_id"].is_null() && row["process_machine_name"].as_str().is_some());

    let all = audit_rows(&ws, &["--limit", "500"]);
    let arr = all.as_array().unwrap();
    for (tool, attr) in [("orbit_removed_tool", false), ("orbit.search", true)] {
        assert!(
            arr.iter()
                .any(|item| item["tool_name"] == tool && item["workspace_id"].is_string() == attr)
        );
    }
}

fn worktree_backed_activity_routes_task_and_search_by_advertised_workspace_argument() {
    let ws = McpWorkspace::init();
    diverge_registry_id(&ws, "ws_mcp-roundtrip");
    assert!(
        fs::read_to_string(ws.work.join(".orbit/config.yaml"))
            .unwrap()
            .contains("ws_mcp-roundtrip")
    );

    let id = author_task(&ws, "Worktree routing regression");
    let wt = add_linked_worktree(&ws.work);
    let mut cl = spawn_unbound_worktree_server(&ws, &wt, None);
    assert!(cl.listed_tools().iter().all(|tool| {
        tool["name"] == "orbit_workspace_list"
            || !tool["inputSchema"]["properties"]["workspace"].is_null()
    }));

    let sel = utf8(&wt);
    for ws_sel in [sel, "ws_legacy-logical"] {
        let shown = cl.ok("orbit_task_show", json!({ "id": id, "workspace": ws_sel }));
        check_ptrs!(shown, "/id" => id, "/title" => "Worktree routing regression");
    }
    let bad = json!({ "id": id, "workspace": "ws_not_registered" });
    cl.err_msg("orbit_task_show", bad, &["ws_not_registered"]);

    let summary = "Routed from a linked worktree";
    assert_summary_update(&mut cl, &id, summary, json!({ "workspace": sel }));
    let q_req = json!({ "query": "Worktree routing regression", "workspace": sel });
    assert_record_field(&cl.ok("orbit_search", q_req), "results", "id", json!(id));
    drop(cl);
    assert_eq!(cli_task_execution_summary(&ws, &wt, &id), summary);
}

fn managed_mcp_config_updates_a_task_without_a_workspace_argument() {
    let ws = McpWorkspace::init();
    let id = author_task(&ws, "Managed executor routing");
    fs::create_dir_all(ws.work.join(".claude")).unwrap();
    let generate = || {
        ws.run_ok(&argv("workspace init --name mcp-roundtrip --force --mcp"));
        read_generated_claude_args(&ws)
    };
    let args = generate();
    let expected = argv("mcp serve --operator --workspace ws_mcp-roundtrip");
    assert_eq!(args, expected);
    assert_eq!(generate(), expected);

    let mut cmd = McpWorkspace::orbit_command(&ws.home, &ws.home);
    let mut cl = handshake(cmd.args(&args), "managed-executor", None);
    assert_run_list_empty(&mut cl);
    assert_selector_optional(&mut cl, "orbit_task_update");
    assert_summary_update(
        &mut cl,
        &id,
        "Routed by the session's launch binding",
        json!({}),
    );
    let explicit = json!({ "workspace": utf8(&ws.work) });
    assert_summary_update(&mut cl, &id, "Routed by an explicit selector", explicit);
    let bad = json!({ "id": id, "workspace": "ws_not_registered", "model": "codex" });
    cl.err_msg("orbit_task_update", bad, &["ws_not_registered"]);
    drop(cl);
    let want = "Routed by an explicit selector";
    assert_eq!(cli_task_execution_summary(&ws, &ws.work, &id), want);
}

fn federated_mcp_serve_requires_the_machine_qualified_list_selector() {
    let (ws, mut cl) = McpWorkspace::federated();
    let listed = cl.ok("orbit_workspace_list", json!({}));
    let (mid, _) = machine_identity(&ws.home);
    let local = array_of(&listed, "workspaces")
        .iter()
        .find(|row| row["machine_id"] == mid)
        .unwrap();
    let sel = local["selector"].as_str().unwrap();
    let local_id = local["id"].as_str().unwrap();
    assert_eq!(sel, format!("{mid}/{local_id}"));
    assert!(cl.task_list(json!({ "workspace": sel }))["tasks"].is_array());

    cl.err_code(
        "orbit_task_show",
        json!({ "id": "ORB-00001" }),
        "unknown_task_prefix",
    );
    let unq = json!({ "id": "ORB-00001", "workspace": local_id });
    cl.err_code("orbit_task_show", unq, "unknown_selector");
    cl.err_code(
        "orbit_task_list",
        json!({ "workspace": local_id }),
        "unknown_selector",
    );
}

fn federated_taskless_act_uses_host_workspace_from_replica_and_owner_binding() {
    let ws = McpWorkspace::init_replica_of("hm_remote_owner");
    init_checkout(&ws.home, &ws.scratch("owned-checkout"), "act-owner");
    init_checkout(&ws.home, &ws.scratch("other-checkout"), "other-owner");

    let mut disc = federated_client(&ws);
    let listing = disc.ok("orbit_workspace_list", json!({}));
    let rows = array_of(&listing, "workspaces");
    let sel_of = |name: &str| {
        rows.iter().find(|row| row["name"] == name).unwrap()["selector"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (replica, owner, other) = (
        sel_of("mcp-roundtrip"),
        sel_of("act-owner"),
        sel_of("other-owner"),
    );
    let owner_id = owner.split('/').next_back().unwrap();
    drop(disc);

    let input = json!({
        "action": "raise", "model": "codex", "question": "Post maintenance notice?",
        "options": [{
            "label": "Post notice", "consequence": "Notice is posted.",
            "acts": [{
                "kind": "orbit", "tool": "orbit.notice.post",
                "input": {"kind": "info", "title": "Maintenance", "expires_in_hours": 1},
                "reason": "Inform agents."
            }]
        }]
    });
    let connect = |sel: &str| {
        let mut cmd = ws.cmd();
        cmd.args(argv("mcp serve --mode federated --operator"));
        handshake(&mut cmd, "federated-act-test", Some(sel))
    };
    let miss_err = connect(&replica)
        .err("orbit_decision", input.clone())
        .to_string();
    assert!(miss_err.contains("acts.host_workspace"), "{miss_err}");

    ws.run_ok(&["config", "set", "--global", "acts.host_workspace", owner_id]);
    for (bind_sel, holder_ws, question) in [
        (&replica, &owner, "Post maintenance notice?"),
        (&other, &other, "Post an owner notice?"),
    ] {
        let mut cl = connect(bind_sel);
        let mut req = input.clone();
        req["question"] = json!(question);
        let raised = cl.ok("orbit_decision", req);
        assert_eq!(raised["gate"], "act_request");
        let show = json!({"id": raised["task_id"], "workspace": holder_ws});
        let shown = cl.ok("orbit_task_show", show);
        assert!(
            array_of(&shown, "tags")
                .iter()
                .any(|tag| tag == "act-request")
        );
    }
}

fn federated_friction_add_and_update_use_session_provenance() {
    let (ws, mut cl) = McpWorkspace::federated();
    let sel = cl.first_selector();
    let task_req = json!({
        "workspace": sel, "title": "Friction route comparison", "complexity": "low",
        "description": "Compare attribution over the same model-free federated session",
    });
    let task = cl.ok("orbit_task_add", task_req);
    let fr_req = json!({
        "workspace": sel, "action": "add",
        "body": "Federated friction reproduction", "during_task": task["id"],
    });
    let rec = cl.ok("orbit_friction", fr_req);
    assert_eq!(rec["model"], task["created_by"]);
    assert!(rec["model"].as_str().is_some_and(|md| !md.is_empty()));

    let upd_req = json!({
        "workspace": sel, "action": "update", "id": rec["id"],
        "status": "triaged", "body": "Federated update succeeded",
    });
    let upd = cl.ok("orbit_friction", upd_req);
    check_ptrs!(
        upd,
        "/model" => rec["model"], "/status" => "triaged",
        "/body" => "Federated update succeeded",
    );
    drop(cl);

    let stored = ws.run_json(&argv(&format!("friction show {} --json", id_of(&upd))));
    check_ptrs!(stored, "/body" => upd["body"], "/model" => task["created_by"]);
}

#[test]
fn federated_attention_reads_a_replica_only_host_without_a_workspace() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::federated_attention_reads_a_replica_only_host_without_a_workspace",
    ) {
        return;
    }
    let ws = McpWorkspace::init_replica_of("hm_remote_owner");
    let (mid, _) = machine_identity(&ws.home);
    let mut cl = federated_client(&ws);
    let sel = cl.first_selector();

    let scoped_req = json!({"workspace": sel, "kind": "notice_open"});
    let scoped = cl.ok("orbit_attention", scoped_req);
    let unbound = cl.ok("orbit_attention", json!({"kind": "notice_open"}));
    for res in [&scoped, &unbound] {
        assert_eq!(array_of(res, "hosts").len(), 1);
        check_ptrs!(
            res,
            "/hosts/0/machine_id" => mid, "/hosts/0/reachability" => "reachable",
            "/items" => json!([]),
        );
        assert!(array_of(res, "degraded").iter().all(|en| {
            en["code"] == "source_unavailable" && en["scope"] == "host:hm_remote_owner"
        }));
    }
    let want_ws = &scoped["filters"]["workspace"];
    assert_eq!(&unbound["filters"]["workspace"], want_ws);
    let bare = cl.ok("orbit_attention", json!({}));
    check_ptrs!(bare, "/hosts/0/reachability" => "reachable", "/filters/workspace" => want_ws);

    let mut bound = ws.serve();
    let b_res = bound.ok("orbit_attention", json!({"kind": "notice_open"}));
    assert_eq!(b_res["items"], json!([]));
    bound.err_code(
        "orbit_attention",
        json!({"all": true}),
        "scope_not_permitted",
    );
}

fn local_federation_row() {
    let ws = McpWorkspace::init();
    let (mid, mname) = machine_identity(&ws.home);
    let ssh_log = ws.ssh_log();
    let mut cl = federated_client(&ws);
    let listed = cl.ok("orbit_workspace_list", json!({}));
    let rows = array_of(&listed, "workspaces");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    check_ptrs!(
        row,
        "/machine_id" => mid, "/machine_name" => mname,
        "/reachability" => "reachable", "/checkout_health" => "active",
    );
    assert!(
        array_of(row, "capabilities")
            .iter()
            .any(|cap| cap == "control_plane")
    );
    let sel = row["selector"].as_str().unwrap();
    assert_eq!(sel, format!("{mid}/{}", row["id"].as_str().unwrap()));
    cl.task_list(json!({ "workspace": sel }));

    let with_crews = cl.ok("orbit_workspace_list", json!({ "include": ["crews"] }));
    let crews = &with_crews["workspaces"][0]["crews"];
    assert!(crews["workspace_id"] == row["id"] && crews["crews"].is_array());
    assert_no_ssh(&ssh_log, "local federated routing must not spawn SSH");
}

fn read_audit_warning_reaches_the_client_once() {
    let ws = McpWorkspace::init();
    let mut direct = ws.serve();
    let mut fed = federated_client(&ws);
    let sel = fed.first_selector();
    let db = ws.store();
    let pairs = [
        (&mut direct, json!({})),
        (&mut fed, json!({"workspace": sel})),
    ];
    for (cl, input) in pairs {
        let expected = cl.task_list(input.clone());
        db.execute_batch(
            "CREATE TRIGGER refuse_read_audit BEFORE INSERT ON audit_events \
             WHEN NEW.tool_name = 'orbit.task.list' \
             BEGIN SELECT RAISE(ABORT, 'fixture audit refusal'); END;",
        )
        .unwrap();
        let res = cl.call_tool("orbit_task_list", input.clone());
        db.execute_batch("DROP TRIGGER refuse_read_audit").unwrap();
        check_ptrs!(res, "/isError" => false, "/structuredContent" => expected);
        assert!(has_text(&res["_meta"]["orbit"]["audit_warning"], "audit"));
        assert!(!res.to_string().contains("fixture audit refusal"));
        let next = cl.call_tool("orbit_task_list", input);
        assert!(next["isError"] == false && next["_meta"]["orbit"]["audit_warning"].is_null());
    }
}

fn direct_and_federated_local_calls_record_equivalent_audit_contexts() {
    let ws = McpWorkspace::init();
    let (mid, mname) = machine_identity(&ws.home);
    ws.serve().task_list(json!({}));

    let mut fed = federated_client(&ws);
    let sel = fed.first_selector();
    fed.task_list(json!({ "workspace": sel }));
    drop(fed);

    let rows = audit_rows(&ws, &["--tool", "orbit.task.list"]);
    let arr = rows.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    let find_actor = |act: &str| {
        arr.iter()
            .find(|row| row["self_reported_actor"] == act)
            .unwrap()
    };
    let (d_row, f_row) = (
        find_actor("orbit-mcp-roundtrip-test"),
        find_actor("federated-roundtrip"),
    );
    assert_ne!(d_row["trace_id"], f_row["trace_id"]);
    for row in [d_row, f_row] {
        check_ptrs!(
            row,
            "/caller_machine_id" => mid, "/caller_machine_name" => mname,
            "/process_machine_id" => mid, "/process_machine_name" => mname,
            "/transport" => "local", "/effective_capabilities" => ["agent"],
        );
    }
}

fn federated_mcp_serve_reads_the_host_file_and_refuses_both_host_files() {
    let ws = McpWorkspace::init();
    let ssh_log = register_unreachable_remote_host(&ws);
    let mut cl = federated_client(&ws);
    let listed = cl.ok("orbit_workspace_list", json!({}));
    let remote = array_of(&listed, "workspaces")
        .iter()
        .find(|row| row["machine_id"] == "hm_remote")
        .unwrap();
    assert_eq!(remote["reachability"], "unreachable");
    assert!(fs::read_to_string(&ssh_log).is_ok_and(|log| log.contains("orbit-missing-host")));
    drop(cl);

    let legacy = "[[destinations]]\nssh = \"orbit-missing-host\"\nmachine_id = \"hm_remote\"\n";
    fs::write(ws.home.join(".orbit/mcp-destinations.toml"), legacy).unwrap();
    let out = ws.run(&["mcp", "serve", "--mode", "federated"]);
    let parts = ["host_file_conflict", "hosts.toml", "mcp-destinations.toml"];
    assert_cli_failed(&out, &parts, &[], "host conflict");
}

fn routed_remote_attention_reports_the_unreachable_holder_not_the_reader() {
    let ws = McpWorkspace::init();
    let ssh_log = register_unreachable_remote_host(&ws);
    let cmd = "--workspace hm_remote/ws_remote tool run orbit.attention --input {}";
    let out = ws.run(&argv(cmd));
    assert!(fs::read_to_string(&ssh_log).is_ok_and(|log| log.contains("orbit-missing-host")));
    let res = stdout_json(&out);
    let unreach = "unreachable_destination";
    assert_eq!(array_of(&res, "hosts").len(), 1);
    check_ptrs!(res, "/hosts/0/machine_id" => "hm_remote", "/hosts/0/reachability" => unreach);
    assert_record_field(&res, "degraded", "code", json!(unreach));
    let unhealthy =
        |it: &Value| it["host"]["machine_id"] == "hm_remote" && it["kind"] == "host_unhealthy";
    assert!(array_of(&res, "items").iter().any(unhealthy));
}

fn managed_mcp_config_routes_a_linked_worktree_by_its_logical_workspace_id() {
    let ws = McpWorkspace::init_with_workspace_name("orbit-5c61b3");
    diverge_registry_id(&ws, "ws_orbit-5c61b3");
    let cfg = fs::read_to_string(ws.work.join(".orbit/config.yaml")).unwrap();
    assert!(cfg.contains("ws_orbit-5c61b3"));

    let id = author_task(&ws, "Linked worktree routing");
    ws.run_ok(&["mcp", "init", "--claude"]);
    let args = read_generated_claude_args(&ws);
    assert_eq!(args, argv("mcp serve --workspace ws_legacy-logical"));

    let wt = add_linked_worktree(&ws.work);
    let mut cmd = McpWorkspace::orbit_command(&wt, &ws.home);
    let mut cl = handshake(cmd.args(&args), "managed-executor", None);
    let summary = "Routed from a linked worktree";
    assert_summary_update(&mut cl, &id, summary, json!({}));
    drop(cl);
    assert_eq!(cli_task_execution_summary(&ws, &wt, &id), summary);
}

fn managed_mcp_env_binding_updates_without_a_workspace_argument() {
    let ws = McpWorkspace::init();
    let id = author_task(&ws, "Managed envelope MCP routing");
    let wt = add_linked_worktree(&ws.work);
    fs::create_dir_all(wt.join(".orbit")).unwrap();
    let shadow = "schema_version: 1\nworkspace_id: daniel-e9c542\n";
    fs::write(wt.join(".orbit/config.yaml"), shadow).unwrap();

    let mut cl = spawn_unbound_worktree_server(&ws, &wt, Some("ws_mcp-roundtrip"));
    assert_selector_optional(&mut cl, "orbit_task_update");
    let summary = "Routed by the managed envelope";
    assert_summary_update(&mut cl, &id, summary, json!({}));

    let fr_req = json!({"action": "add", "body": "Envelope routed friction.", "model": "codex"});
    assert!(cl.ok("orbit_friction", fr_req)["id"].as_str().is_some());
    let list = cl.task_list(json!({ "limit": 10 }));
    assert_record_field(&list, "tasks", "id", json!(id));
    for tool in ["orbit.task.update", "orbit.friction.add", "orbit.task.list"] {
        let audited = latest_tool_audit_workspace(&ws, tool);
        assert_eq!(audited.as_deref(), Some("ws_mcp-roundtrip"), "{tool}");
    }
    let bad = json!({ "id": id, "workspace": "ws_not_registered", "model": "codex" });
    cl.err_msg("orbit_task_update", bad, &["ws_not_registered"]);
    drop(cl);

    assert_eq!(cli_task_execution_summary(&ws, &ws.work, &id), summary);
    assert!(!wt.join(".orbit/tasks").exists());
}

fn managed_codex_mcp_env_enforces_activity_tools_and_agent_actor_kind() {
    let ws = McpWorkspace::init();
    let id = author_task(&ws, "Managed Codex activity policy");
    let mut cl = ws.serve_managed(
        "jrun-codex-policy-test",
        "orbit.task.show,orbit.task.update,orbit.task.add",
    );
    let opus = json!({ "model": "claude-opus-5-5" });
    let mcp_added = cl.add_task_with("Managed MCP creator", opus.clone());
    let base = json!({
        "title": "Managed tool creator", "complexity": "low", "description": "Managed attribution",
    });
    let input = merged(base, opus).to_string();
    let cli_added = stdout_json(&orbit_ok(
        ws.cmd()
            .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
            .env("ORBIT_AGENT_NAME", "codex")
            .env("ORBIT_AGENT_MODEL", "gpt-6-sol")
            .args(["tool", "run", "orbit.task.add", "--input", &input]),
    ));
    for added in [mcp_added, cli_added] {
        check_ptrs!(added, "/created_by" => "codex", "/created_by_model" => "gpt-6-sol");
    }
    assert_eq!(cl.show_task(&id)["id"], id);
    let cmt = json!({ "comment": "Allowed Codex write", "model": "codex" });
    assert_eq!(cl.update_task(&id, cmt)["id"], id);
    let req = json!({ "query": "policy test", "model": "codex" });
    cl.err_parts(
        "orbit_search",
        req,
        "policy_denied",
        &["not in the activity allowlist"],
    );
    drop(cl);

    let sql = "SELECT actor_kind FROM audit_events \
        WHERE tool_name = 'orbit.task.update' ORDER BY rowid DESC LIMIT 1";
    let actor_kind: String = ws.store().query_row(sql, [], |row| row.get(0)).unwrap();
    assert_eq!(actor_kind, "agent");
}

fn unmanaged_orbit_workspace_env_does_not_bind_mcp() {
    let ws = McpWorkspace::init();
    let mut cmd = ws.cmd();
    cmd.env("ORBIT_WORKSPACE", "ws_mcp-roundtrip")
        .env("ORBIT_SESSION_ID", "inherited-inspection-id")
        .args(["mcp", "serve"]);
    let mut cl = handshake(&mut cmd, "unmanaged-env", None);
    let sel_msg = "requires an explicit workspace selector";
    cl.err_msg("orbit_task_list", json!({}), &[sel_msg]);
}

fn managed_source_inspection_mcp_search_uses_the_dispatching_workspace() {
    let ws = McpWorkspace::init();
    let id = author_task(&ws, "Inspection binding search fixture");
    let mut cmd = ws.cmd();
    cmd.env("ORBIT_MANAGED_RUN_CONTEXT", "1")
        .env_remove("ORBIT_RUN_ID")
        .env("ORBIT_SESSION_ID", "inspection-invocation")
        .env("ORBIT_WORKSPACE", "ws_mcp-roundtrip")
        .env("PATH", McpWorkspace::stub_bin_dir(&ws.home))
        .args(["mcp", "serve"]);
    let mut cl = handshake(&mut cmd, "inspection-provider", None);
    assert_selector_optional(&mut cl, "orbit_search");
    let query = json!({ "query": "Inspection binding search fixture", "model": "codex" });
    assert!(
        cl.ok("orbit_search", query.clone())
            .to_string()
            .contains(&id)
    );
    let audited = latest_tool_audit_workspace(&ws, "orbit.search");
    assert_eq!(audited.as_deref(), Some("ws_mcp-roundtrip"));
    let bad = merged(query, json!({ "workspace": "ws_not_registered" }));
    cl.err_msg("orbit_search", bad, &["ws_not_registered"]);
}

fn task_show_is_global_by_default_across_tool_run_and_mcp() {
    let ws = McpWorkspace::init_with_workspace_name("orbit-5c61b3");
    diverge_registry_id(&ws, "ws_orbit-5c61b3");
    let elsewhere = ws.home.join("elsewhere");
    init_checkout(&ws.home, &elsewhere, "mcp-elsewhere");

    let id = add_task_cli(
        &ws,
        "Owned despite runtime identity ws_orbit-5c61b3",
        "Addressed by ID",
    );
    let show_in = json!({ "id": id, "model": "codex" }).to_string();
    let wt = add_linked_worktree(&ws.work);
    let scratch = ws.scratch("scratch");

    let assert_legacy = |shown: &Value| {
        check_ptrs!(
            shown,
            "/id" => id, "/workspace/id" => "ws_legacy-logical",
            "/workspace/name" => "orbit-5c61b3",
        );
    };
    for cwd in [&wt, &elsewhere, &scratch] {
        let mut cmd = McpWorkspace::orbit_command(cwd, &ws.home);
        cmd.env("RUST_LOG", TASK_SHOW_STDERR_LOG_FILTER)
            .args(argv("tool run orbit.task.show --input"))
            .arg(&show_in);
        let out = orbit_ok(&mut cmd);
        assert!(
            !stderr(&out).contains("ws_orbit-5c61b3"),
            "{}: {}",
            cwd.display(),
            stderr(&out)
        );
        assert_legacy(&stdout_json(&out));
    }
    for (sel, why) in [
        ("no-such-workspace", "invalid explicit selector"),
        ("ws_orbit-5c61b3", "explicit runtime identity fail-closed"),
    ] {
        let input = json!({ "id": id, "workspace": sel, "model": "codex" });
        let out = cli(
            &scratch,
            &ws.home,
            &argv(&format!("tool run orbit.task.show --input {input}")),
        );
        assert_cli_failed(&out, &[sel], &[], why);
    }

    let mut cl = ws.serve_from(&wt, "managed-executor", Some("ws_orbit-5c61b3"));
    let task_show = cl.listed_tool("orbit_task_show");
    assert!(has_text(&task_show["description"], "globally unique"));
    let ws_help = text_of(&task_show["inputSchema"]["properties"]["workspace"]["description"]);
    assert!(ws_help == SHARED_WORKSPACE_DESCRIPTION && !ws_help.contains("_meta.orbit.workspace"));
    assert_legacy(&cl.show_task(&id));
    cl.err_msg("orbit_task_list", json!({}), &["ws_orbit-5c61b3"]);
    drop(cl);

    let mut cl = ws.serve_from(&scratch, "no-initialize-workspace", None);
    assert_eq!(cl.show_task(&id)["id"], json!(id));
    let parts = [
        "requires an explicit workspace selector",
        "orbit_workspace_list",
        "orbit workspace init",
    ];
    cl.err_msg("orbit_task_list", json!({}), &parts);
    drop(cl);

    let mut cl = ws.serve_from(&scratch, "other-session", Some(utf8(&elsewhere)));
    assert_eq!(cl.show_task(&id)["id"], json!(id));
    let foreign = json!({ "id": id, "workspace": utf8(&elsewhere) });
    cl.err_msg("orbit_task_show", foreign, &[&id]);
}

fn task_read_surfaces_tolerate_a_crew_this_host_does_not_define() {
    let ws = McpWorkspace::init();
    let cfg_path = ws.home.join(".orbit/config.toml");
    let baseline = fs::read_to_string(&cfg_path).unwrap();
    ws.add_crew("remote-only", "gpt-6-sol");

    let title = "Authored against a crew only the other host defines";
    let add = json!({
        "title": title, "description": title, "workspace": utf8(&ws.work),
        "complexity": "low", "crew": "remote-only", "model": "codex",
    });
    let id = id_of(&ws.tool_json("orbit.task.add", add));
    fs::write(&cfg_path, &baseline).unwrap();

    let assert_unresolved = |shown: &Value| {
        assert_eq!(shown["crew"], json!("remote-only"));
        assert!(shown.get("resolved_crew").is_none() && shown.get("crew_model").is_none());
        assert!(has_text(&shown["crew_unresolved"], "remote-only"));
    };
    let show_in = json!({ "id": id, "model": "codex" }).to_string();
    let scratch = ws.scratch("scratch");
    let mut show_args = argv("tool run orbit.task.show --full --input");
    show_args.push(&show_in);
    assert_unresolved(&stdout_json(&cli_ok(&scratch, &ws.home, &show_args)));

    let mut cl = ws.serve();
    assert_unresolved(&cl.show_task(&id));
    let list = cl.task_list(json!({ "workspace": utf8(&ws.work) }));
    assert_record_field(&list, "tasks", "id", json!(id));
    drop(cl);

    let (mut remote, _) = ws.remote_from_scratch("remote-crew-roundtrip");
    assert_unresolved(&remote.show_task(&id));
    drop(remote);

    let start = json!({ "id": id, "status": "in_progress" });
    let out = ws.run(&argv(&format!(
        "tool run orbit.task.update --input {start}"
    )));
    assert_cli_failed(
        &out,
        &["remote-only", "not defined"],
        &[],
        "start must fail",
    );
}

#[cfg(target_os = "linux")]
#[test]
fn readonly_state_mount_keeps_cli_and_mcp_reads_observational() {
    if let Some(detail) = bubblewrap_mount_namespaces_unavailable() {
        orbit_exec::report_bwrap_deferral(
            "readonly_state_mount_keeps_cli_and_mcp_reads_observational",
            &detail,
        );
        return;
    }
    let ws = McpWorkspace::init();
    let id = add_task_cli(
        &ws,
        "Read-only managed fixture",
        "State warmed before ro mount",
    );
    let search = json!({ "query": "read-only managed fixture", "model": "codex" });
    let scoped = merged(search.clone(), json!({ "workspace": ws.work }));
    ws.tool_ok("orbit.search", scoped.clone());

    let canonical = ws.home.join(".orbit");
    let registry = canonical.join("tasks/index.sqlite");
    let holder = hold_uncheckpointed_registry_snapshot(&registry);
    let wal_id = task_in_registry_wal(&ws, &registry);
    let wt = add_linked_worktree(&ws.work);
    let ws_root = ws.work.join(".orbit");
    let protected = snapshot_fixture_state(&[&canonical, &ws_root]);

    let ro = || readonly_orbit_command(&wt, &ws.home, &canonical, &ws_root);
    orbit_ok(ro().args(["tool", "list", "--json"]));
    let list_in = json!({ "workspace": ws.work, "model": "codex" });
    for (name, input) in [
        ("orbit.task.show", json!({ "id": id, "model": "codex" })),
        ("orbit.task.show", json!({ "id": wal_id, "model": "codex" })),
        ("orbit.task.list", list_in),
        ("orbit.search", scoped),
    ] {
        orbit_ok(ro().args(rooted_tool_run(name, &canonical, input)));
    }

    let unpersisted =
        json!({ "id": id, "execution_summary": "must not persist", "model": "codex" });
    let upd_args = rooted_tool_run("orbit.task.update", &canonical, unpersisted.clone());
    let cli_mut = ro().args(upd_args).output().unwrap();
    assert!(!cli_mut.status.success());
    assert_audit_database_not_writable("CLI", &canonical, &stderr(&cli_mut));

    let mut child = ro();
    child.args(["mcp", "serve"]);
    let mut cl = handshake(
        &mut child,
        "readonly-managed-executor",
        Some(utf8(&ws.work)),
    );
    assert!(cl.tools_list()["result"]["tools"].is_array());
    assert_eq!(cl.show_task(&id)["id"], id);
    assert_eq!(cl.show_task(&wal_id)["id"], wal_id);
    assert_record_field(&cl.task_list(json!({})), "tasks", "id", json!(wal_id));
    assert_eq!(cl.ok("orbit_search", search)["mode"], "lexical");
    let mcp_mut = cl.err("orbit_task_update", unpersisted);
    assert_audit_database_not_writable("MCP", &canonical, text_of(&mcp_mut["message"]));
    drop(cl);

    assert_eq!(snapshot_fixture_state(&[&canonical, &ws_root]), protected);
    drop(holder);
}

#[cfg(unix)]
fn absent_unwritable_partition_keeps_cli_tool_reads_observational() -> bool {
    let ws = McpWorkspace::init();
    let canonical = ws.home.join(".orbit");
    let parts = canonical.join("tasks/workspaces");
    assert!(!parts.join("ws_unbound-data-dir").exists());

    let ws_cfg = fs::read_to_string(ws.work.join(".orbit/config.yaml")).unwrap();
    let part_id = ws_cfg
        .lines()
        .find_map(|line| line.strip_prefix("workspace_id:").map(str::trim))
        .filter(|val| !val.is_empty())
        .unwrap()
        .to_string();
    let reg_part = parts.join(&part_id);
    if reg_part.exists() {
        fs::remove_dir_all(&reg_part).unwrap();
    }
    let Some(orig) = deny_dir_writes(&parts, || fs::create_dir(parts.join("probe"))) else {
        return false;
    };
    let before = snapshot_fixture_state(&[&parts]);
    let rooted = |tool: &str, sel: Option<&str>, input: Value| {
        let mut args = rooted_tool_run(tool, &canonical, input);
        if let Some(sel) = sel {
            args.extend(["--workspace".into(), sel.into()]);
        }
        ws.cmd().args(args).output().unwrap()
    };
    let unbound = rooted("orbit.task.list", None, json!({ "model": "codex" }));
    let registered = rooted(
        "orbit.task.list",
        Some("mcp-roundtrip"),
        json!({ "model": "codex" }),
    );
    let add = json!({
        "title": "Must not persist", "description": "Must not persist",
        "complexity": "low", "model": "codex",
    });
    let mutation = rooted("orbit.task.add", Some("mcp-roundtrip"), add);
    let after = snapshot_fixture_state(&[&parts]);
    fs::set_permissions(&parts, orig).unwrap();

    for (label, out) in [
        ("unbound denied", &unbound),
        ("registered denied", &registered),
    ] {
        assert_command_succeeded(label, out);
        assert_eq!(stdout_json(out)["tasks"], json!([]));
    }
    assert!(!mutation.status.success());
    let parsed: Value = serde_json::from_str(stderr(&mutation).trim()).expect("JSON refusal");
    let diag = parsed["error"].as_str().unwrap();
    let lower = diag.to_ascii_lowercase();
    assert!(
        diag.contains(utf8(&reg_part))
            && (lower.contains("read-only file system")
                || lower.contains("permission denied")
                || lower.contains("not writable")),
        "{diag}"
    );
    assert_eq!(after, before);
    true
}

#[cfg(target_os = "linux")]
#[test]
fn readonly_orbit_command_scrubs_inherited_managed_run_authority() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::readonly_orbit_command_scrubs_inherited_managed_run_authority",
    ) {
        return;
    }
    if let Some(detail) = bubblewrap_mount_namespaces_unavailable() {
        orbit_exec::report_bwrap_deferral(
            "readonly_orbit_command_scrubs_inherited_managed_run_authority",
            &detail,
        );
        return;
    }
    let sentinel = McpWorkspace::init_with_workspace_name("orb-12097-sentinel");
    let sent_root = sentinel.home.join(".orbit");
    let sent_before = snapshot_fixture_state(&[&sent_root]);

    let ws = McpWorkspace::init();
    let id = add_task_cli(&ws, "Scrub regression fixture", "Guards ORB-12097");
    let wt = add_linked_worktree(&ws.work);
    let canonical = ws.home.join(".orbit");
    let ws_root = ws.work.join(".orbit");

    let _ambient = test_env::scoped([
        ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
        ("ORBIT_RUN_ID", Some("jrun-orb-12097-regression")),
        ("ORBIT_REGISTRY_ROOT", Some(utf8(&sent_root))),
    ]);
    let upd = json!({ "id": id, "execution_summary": "must not persist", "model": "codex" });
    let mut_out = readonly_orbit_command(&wt, &ws.home, &canonical, &ws_root)
        .args(rooted_tool_run("orbit.task.update", &canonical, upd))
        .output()
        .unwrap();
    assert!(!mut_out.status.success());
    assert_audit_database_not_writable("CLI", &canonical, &stderr(&mut_out));
    assert_eq!(snapshot_fixture_state(&[&sent_root]), sent_before);
}

#[cfg(unix)]
fn read_only_registry_files_keep_uncheckpointed_wal_reads_observational() -> bool {
    use std::os::unix::fs::PermissionsExt;

    let ws = McpWorkspace::init();
    let registry = ws.home.join(".orbit/tasks/index.sqlite");
    add_task_cli(&ws, "Warmed before ro", "Committed to main db");
    let holder = hold_uncheckpointed_registry_snapshot(&registry);
    let wal_id = task_in_registry_wal(&ws, &registry);
    let files: Vec<PathBuf> = ["", "-wal", "-shm"]
        .iter()
        .map(|sfx| PathBuf::from(format!("{}{sfx}", registry.display())))
        .collect();
    for file in &files {
        fs::set_permissions(
            file,
            fs::Permissions::from_mode(read_only_fixture_mode(0o400)),
        )
        .unwrap();
        match fs::OpenOptions::new().write(true).open(file) {
            Ok(_) => return false,
            Err(err) => assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied),
        }
    }
    let snap = || {
        files
            .iter()
            .map(|file| fs::read(file).unwrap())
            .collect::<Vec<_>>()
    };
    let before = snap();
    assert_eq!(
        ws.tool_json("orbit.task.show", json!({ "id": wal_id, "model": "codex" }))["id"],
        json!(wal_id)
    );
    assert_eq!(snap(), before);
    drop(holder);
    true
}

#[cfg(unix)]
fn absent_global_semantic_index_keeps_read_only_cli_reads_observational() -> bool {
    let ws = McpWorkspace::init();
    let id = add_task_cli(&ws, "Readable without semantic index", "Unbuilt index");
    let canonical = ws.home.join(".orbit");
    let state_dir = canonical.join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let sem_db = state_dir.join("semantic.db");
    for sfx in ["", "-wal", "-shm"] {
        let path = PathBuf::from(format!("{}{sfx}", sem_db.display()));
        if path.exists() {
            fs::remove_file(&path).unwrap();
        }
    }
    let wt = add_linked_worktree(&ws.work);
    let Some(orig) = deny_dir_writes(&state_dir, || {
        fs::File::create(state_dir.join("probe")).map(|_| ())
    }) else {
        return false;
    };
    let from_wt = |args: Vec<String>| {
        let mut cmd = McpWorkspace::orbit_command(&wt, &ws.home);
        stdout_json(&orbit_ok(cmd.env("ORBIT_ROOT", &canonical).args(args)))
    };
    let listed = from_wt(vec!["tool".into(), "list".into(), "--json".into()]);
    let shown = from_wt(rooted_tool_run(
        "orbit.task.show",
        &canonical,
        json!({ "id": id, "model": "codex" }),
    ));
    fs::set_permissions(&state_dir, orig).unwrap();

    assert!(
        listed
            .as_array()
            .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "orbit.task.show"))
    );
    assert!(shown["id"] == json!(id) && !sem_db.exists());
    true
}

fn workspace_tool_calls_reuse_one_runtime_until_the_registry_changes() {
    let ws = McpWorkspace::init();
    let log = ws._temp.path().join("serve-runtime-opens.log");
    let mut cl = ws.serve_logging_runtime_opens(&log);

    assert_eq!(cl.task_list(json!({}))["tasks"], json!([]));
    let id = cl.add_task("runtime reuse", "a write and its reads share one runtime");
    cl.show_task(&id);
    assert_eq!(runtime_opens(&log), 1);

    init_checkout(&ws.home, &ws._temp.path().join("second"), "second");
    cl.show_task(&id);
    assert_eq!(runtime_opens(&log), 2);
    assert_eq!(cl.task_list(json!({}))["tasks"][0]["id"], json!(id));
    assert_eq!(runtime_opens(&log), 2);
}

fn workspace_tool_calls_observe_a_config_toml_edit_made_during_the_session() {
    let ws = McpWorkspace::init();
    let log = ws._temp.path().join("serve-runtime-opens.log");
    let mut cl = ws.serve_logging_runtime_opens(&log);

    let id = id_of(&cl.add_task_with(
        "config.toml edits reach a live session",
        json!({ "crew": "sol" }),
    ));
    let shown = cl.show_task(&id);
    assert_eq!(shown["resolved_crew"], json!("sol"));
    assert_ne!(
        shown["crew_model"].as_str().unwrap(),
        "gpt-session-override"
    );
    assert_eq!(runtime_opens(&log), 1);

    ws.append_config(true, "[crews.sol]\nmodel = \"gpt-session-override\"\n");
    let shown = cl.show_task(&id);
    check_ptrs!(shown, "/crew_model" => "gpt-session-override", "/resolved_crew" => "sol");
    assert_eq!(runtime_opens(&log), 2);

    ws.add_crew("late-arrival", "gpt-late-arrival");
    cl.update_task(&id, json!({ "crew": "late-arrival" }));
    let shown = cl.show_task(&id);
    check_ptrs!(shown, "/resolved_crew" => "late-arrival", "/crew_model" => "gpt-late-arrival");
    assert_eq!(runtime_opens(&log), 3);

    cl.show_task(&id);
    assert_eq!(runtime_opens(&log), 3);
}

fn mcp_apps_presentation_reads_explicit_tasks_without_authority_or_workspace_fallback() {
    let ws = McpWorkspace::init();
    let id = author_task(&ws, "<script>unsafe task title</script>");
    let sel = utf8(&ws.work);
    let mut cl = ws.serve_with_args(&["--toolset", "ui,dispatch"]);

    let tools = cl.listed_tools();
    check_ptrs!(
        find_tool(&tools, "orbit_ui"),
        "/annotations/readOnlyHint" => true,
        "/_meta/ui/resourceUri" => "ui://orbit/control-center/v1/index.html",
        "/_meta/openai~1ui/entrypoints" => json!([{"type": "global"}, {"type": "thread"}]),
    );
    assert!(find_tool(&tools, "orbit_task_show").get("_meta").is_none());
    assert!(cl.ok("orbit_ui", json!({"action": "open"}))["task"].is_null());

    let inspect = |fields: Value| merged(json!({ "action": "inspect" }), fields);
    let panel = cl.ok("orbit_ui", inspect(json!({"workspace": sel, "id": id})));
    check_ptrs!(
        panel,
        "/schema_version" => 1, "/workspace" => sel,
        "/task/id" => id, "/task/title" => "<script>unsafe task title</script>",
    );
    assert!(panel["task"]["updated_at"].is_string());
    let ord = cl.show_task(&id);
    assert_eq!(ord["title"], panel["task"]["title"]);

    for args in [
        json!({"id": id}),
        json!({"workspace": sel}),
        json!({"workspace": "", "id": id}),
        json!({"workspace": sel, "id": id, "actor": "human"}),
        json!({"workspace": sel, "id": id, "status": "done"}),
    ] {
        cl.err_code("orbit_ui", inspect(args), "invalid_input");
    }
    let elsewhere = ws.home.join("another-workspace");
    init_checkout(&ws.home, &elsewhere, "another-workspace");
    for args in [
        json!({"workspace": "missing-workspace", "id": id}),
        json!({"workspace": elsewhere, "id": id}),
        json!({"workspace": sel, "id": "TST-999999"}),
    ] {
        assert!(cl.err("orbit_ui", inspect(args))["code"].is_string());
    }

    let ship = json!({"action": "ship", "task_ids": [id]});
    cl.err_code("orbit_workflow", ship.clone(), "capability_denied");
    let open = json!({"action": "open", "workspace": sel, "id": id});
    cl.ok("orbit_ui", open);
    cl.err_code("orbit_workflow", ship, "capability_denied");
    let after = cl.show_task(&id);
    check_ptrs!(after, "/updated_at" => ord["updated_at"], "/status" => ord["status"]);

    let mut fed = ws.serve_with_args(&["--mode", "federated", "--toolset", "ui"]);
    let disc = fed.ok("orbit_workspace_list", json!({}));
    let is_local = |row: &&Value| row["repo_root"] == sel || row["name"] == "mcp-roundtrip";
    let qual = array_of(&disc, "workspaces").iter().find(is_local).unwrap()["selector"].clone();
    assert!(qual.is_string());
    let fed_panel = fed.ok("orbit_ui", inspect(json!({"workspace": qual, "id": id})));
    check_ptrs!(fed_panel, "/workspace" => qual, "/task/id" => id);
    let bare = inspect(json!({"workspace": sel, "id": id}));
    fed.err_code("orbit_ui", bare, "unknown_selector");
    let uri = json!({"uri": "ui://orbit/control-center/v1/index.html"});
    let res = fed.request("resources/read", uri);
    assert_eq!(
        res["result"]["contents"][0]["mimeType"],
        "text/html;profile=mcp-app"
    );
}

fn mcp_regression_from_classification_round_trips_and_refuses_unknown_values() {
    let (ws, mut cl) = McpWorkspace::served();
    let culprit = author_task(&ws, "culprit delivery");
    let rels = |id: &str, mcp: &mut McpClient| {
        let req = json!({ "id": id, "fields": ["relations"] });
        mcp.ok("orbit_task_show", req)["relations"].clone()
    };
    let link = |kind: &str, reg: Value| {
        let mut entry = json!({ "type": kind, "target": culprit });
        if !reg.is_null() {
            entry["regression"] = reg;
        }
        json!({ "relations": [entry] })
    };
    let rated =
        json!({"nature": "defect_in_new", "escape": "test_not_selected", "severity": "high"});
    let unrated = json!({"nature": "defect_in_new", "escape": "no_test"});

    let id = id_of(&cl.add_task_with("Classified", link("regression_from", rated.clone())));
    let recorded = merged(rated, json!({ "severity_source": "filer" }));
    assert_eq!(
        rels(&id, &mut cl),
        link("regression_from", recorded)["relations"]
    );
    let expect_line = concat!(
        "(nature: defect_in_new, escape: test_not_selected, ",
        "severity: high, severity source: filer)",
    );
    assert!(stdout(&ws.run_ok(&["task", "show", &id])).contains(expect_line));

    let refused = cl
        .add_task_err("Unrated", link("regression_from", unrated.clone()))
        .to_string();
    assert!(refused.contains("`regression.severity` is required"));
    cl.update_task(&id, link("regression_from", unrated));
    assert_eq!(rels(&id, &mut cl)[0]["regression"]["severity"], "high");

    let read_back = rels(&id, &mut cl);
    cl.update_task(&id, json!({ "relations": read_back }));
    let explicit = json!({
        "nature": "unclassified", "escape": "unclassified",
        "severity": "nit", "severity_source": "filer",
    });
    for want in [Value::Null, explicit] {
        let payload = link("regression_from", want);
        cl.update_task(&id, payload.clone());
        assert_eq!(rels(&id, &mut cl), payload["relations"]);
    }

    let flaky = link(
        "regression_from",
        json!({"nature": "flaky", "escape": "no_test"}),
    );
    let unknown = cl
        .err("orbit_task_update", merged(json!({ "id": id }), flaky))
        .to_string();
    for allowed in argv("broke_existing merge_reintroduced contract_drift unclassified") {
        assert!(unknown.contains(allowed), "missing `{allowed}`: {unknown}");
    }
    let bad = link(
        "related_to",
        json!({"nature": "incomplete", "escape": "review_missed"}),
    );
    assert!(
        cl.add_task_err("Misplaced", bad)
            .to_string()
            .contains("only regression_from accepts one")
    );
    assert_eq!(
        rels(&id, &mut cl)[0]["regression"]["nature"],
        "unclassified"
    );
}

fn mcp_task_eligible_is_advertised_read_only_and_answers_over_stdio() {
    let (_ws, mut cl, id) = McpWorkspace::with_task("eligibility probe");
    let tool = cl.listed_tool("orbit_task_eligible");
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    let props = tool["inputSchema"]["properties"].as_object().unwrap();
    for opt in ["status", "path", "limit", "explain"] {
        assert!(props.contains_key(opt), "{opt}");
    }
    let elig = cl.ok("orbit_task_eligible", json!({ "explain": true }));
    check_ptrs!(
        elig,
        "/tasks/0/id" => id, "/total" => 1, "/truncated" => false, "/conflicting" => json!([]),
    );
    for input in [json!({ "status": "review" }), json!({ "tag": "cli" })] {
        cl.err_code("orbit_task_eligible", input, "invalid_input");
    }
}

fn mcp_scheduled_range_is_inclusive_and_validates_bounds() {
    let (_ws, mut cl) = McpWorkspace::served();
    let mut ids = Vec::new();
    for (title, time) in [
        ("No schedule", None),
        ("Before", Some("2099-01-31T23:59:59Z")),
        ("Lower", Some("2099-02-01T01:00:00+01:00")),
        ("Upper", Some("2099-02-02T00:00:00Z")),
        ("After", Some("2099-02-02T00:00:01Z")),
    ] {
        let id = cl.add_task(title, "Scheduled range fixture.");
        if let Some(ts) = time {
            cl.update_task(&id, json!({ "not_before": ts, "model": "codex" }));
        }
        ids.push(id);
    }
    let (feb1, feb2) = ("2099-02-01T00:00:00Z", "2099-02-02T00:00:00Z");
    for (bounds, expected) in [
        (
            json!({"not_before_from": feb1, "not_before_until": feb2}),
            [2, 3],
        ),
        (json!({"not_before_from": feb2}), [3, 4]),
        (json!({"not_before_until": feb1}), [1, 2]),
    ] {
        let res = cl.task_list(bounds.clone());
        let rows = array_of(&res, "tasks");
        let found: BTreeSet<&str> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
        let want: BTreeSet<&str> = expected.map(|idx| ids[idx].as_str()).into();
        assert_eq!(found, want, "{bounds}");
        assert!(rows.iter().all(|row| row["not_before"].is_string()));
    }
    assert!(
        array_of(&cl.task_list(json!({})), "tasks")
            .iter()
            .all(|row| row.get("not_before").is_some())
    );
    for field in ["not_before_from", "not_before_until"] {
        for raw in ["tomorrow", ""] {
            cl.err_msg("orbit_task_list", json!({field: raw}), &[field, raw]);
        }
    }
}

#[test]
fn governed_session_admission() {
    rows!(
        mcp_server_hides_uncallable_governed_tools_but_preserves_direct_call_denials,
        a_replica_mcp_session_enforces_checkout_capability_classes,
        an_operator_served_mcp_session_reaches_a_governed_tool
    );
}

#[test]
fn forwarded_caller_authorization() {
    for (name, operator) in [
        (
            "a_remote_originated_operator_session_reaches_a_governed_tool",
            true,
        ),
        (
            "the_forwarded_caller_label_reaches_the_destinations_authorization_audit_row",
            false,
        ),
    ] {
        run_case(name, || {
            let ws = McpWorkspace::init();
            let mut args = vec!["--remote-caller-machine-id", "hm_caller"];
            if operator {
                args.push("--operator");
            }
            let mut cl = ws.serve_with_args_and_env(&args, &[SSH_ENV]);
            if operator {
                assert_run_list_empty(&mut cl);
            } else {
                cl.err_code("orbit_run", json!({"action": "list"}), "capability_denied");
                drop(cl);
                let sql = "SELECT arguments_json FROM audit_events \
                    WHERE command = 'authorization' AND target_id = 'orbit.workflow.run.list' \
                    ORDER BY id DESC LIMIT 1";
                let arguments = ws
                    .store()
                    .query_row(sql, [], |row| row.get::<_, Option<String>>(0))
                    .unwrap()
                    .unwrap();
                assert!(arguments.contains("hm_caller"), "{arguments}");
            }
        });
    }
}

#[test]
fn session_authority_and_unbound_discovery() {
    rows!(mcp_serve_lists_the_canonical_surface_outside_any_checkout);
}

#[test]
fn global_artifacts_and_workspace_selectors() {
    rows!(
        task_artifact_get_is_global_by_default_across_tool_run_task_cli_and_mcp,
        every_workspace_scoped_tool_behavior_matches_its_advertised_selector_requirement,
        uninitialized_unbound_mcp_launch_gives_setup_guidance_without_operator_authority
    );
}

#[test]
fn transport_peer_identity() {
    rows!(
        ssh_marked_mcp_server_audits_caller_and_server_identity_separately,
        mcp_listen_round_trips_over_a_loopback_socket_and_audits_the_peer_ip,
        mcp_listen_workspace_flag_binds_the_sessions_it_accepts
    );
}

#[test]
fn record_mutation_and_error_protocol() {
    rows!(
        mcp_serve_round_trips_records_against_a_temp_workspace,
        mcp_regression_from_classification_round_trips_and_refuses_unknown_values,
        mcp_serve_error_paths_return_tool_errors_and_keep_serving,
        mcp_workspace_argument_must_be_a_string_and_a_blank_one_defers_to_the_session,
        task_update_refusal_names_a_reachable_status,
        task_add_accepts_dependencies_in_the_creation_write
    );
}

#[test]
fn task_projection_search_and_audit() {
    rows!(
        mcp_task_list_fields_projects_each_task_to_an_object_of_just_those_fields,
        cli_tool_run_task_list_honors_json_input_fields,
        task_mutations_are_immediately_searchable_from_the_cli_and_mcp,
        mcp_calls_are_audited_once_including_unknown_raw_names,
        mcp_task_eligible_is_advertised_read_only_and_answers_over_stdio,
        mcp_task_list_fields_cli_example_runs_with_canonical_tool_name,
        mcp_scheduled_range_is_inclusive_and_validates_bounds
    );
}

#[test]
fn worktree_and_federated_routing() {
    rows!(
        worktree_backed_activity_routes_task_and_search_by_advertised_workspace_argument,
        managed_mcp_config_updates_a_task_without_a_workspace_argument,
        federated_mcp_serve_requires_the_machine_qualified_list_selector,
        managed_mcp_config_routes_a_linked_worktree_by_its_logical_workspace_id
    );
}

#[test]
fn federated_local_destinations() {
    run_case(
        "federated_mcp_serve_lists_and_routes_local_workspaces_without_destinations",
        local_federation_row,
    );
    rows!(
        direct_and_federated_local_calls_record_equivalent_audit_contexts,
        read_audit_warning_reaches_the_client_once,
        federated_taskless_act_uses_host_workspace_from_replica_and_owner_binding,
        federated_friction_add_and_update_use_session_provenance
    );
}

#[test]
fn federated_host_configuration() {
    rows!(
        federated_mcp_serve_reads_the_host_file_and_refuses_both_host_files,
        routed_remote_attention_reports_the_unreachable_holder_not_the_reader
    );
}

#[test]
fn managed_environment_binding() {
    rows!(
        managed_mcp_env_binding_updates_without_a_workspace_argument,
        managed_codex_mcp_env_enforces_activity_tools_and_agent_actor_kind,
        unmanaged_orbit_workspace_env_does_not_bind_mcp
    );
}

#[test]
fn global_task_reads_and_source_inspection() {
    rows!(
        managed_source_inspection_mcp_search_uses_the_dispatching_workspace,
        task_show_is_global_by_default_across_tool_run_and_mcp,
        task_read_surfaces_tolerate_a_crew_this_host_does_not_define
    );
}

#[test]
fn live_runtime_and_app_presentation() {
    rows!(
        workspace_tool_calls_reuse_one_runtime_until_the_registry_changes,
        workspace_tool_calls_observe_a_config_toml_edit_made_during_the_session,
        mcp_apps_presentation_reads_explicit_tasks_without_authority_or_workspace_fallback
    );
}

#[cfg(unix)]
#[test]
fn observational_read_only_stores() {
    bool_rows!(
        absent_unwritable_partition_keeps_cli_tool_reads_observational,
        read_only_registry_files_keep_uncheckpointed_wal_reads_observational,
        absent_global_semantic_index_keeps_read_only_cli_reads_observational
    );
}

#[cfg(unix)]
#[test]
fn observational_read_only_stores_report_unavailable_coverage() {
    const TEST: &str = "mcp_roundtrip::observational_read_only_stores";
    let root = tempdir().unwrap();
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    test_env::clear_inherited_authority(|name| {
        cmd.env_remove(name);
    });
    cmd.args(["--exact", TEST, "--nocapture"])
        .env("ORBIT_TEST_WRITABLE_READ_ONLY_FIXTURE", "1");
    let out = test_env::run_child_test(&mut cmd, TEST, root.path());
    let text = String::from_utf8_lossy(&out.stderr);
    let mut rem: Vec<&str> = text.lines().collect();
    for name in [
        "absent_unwritable_partition_keeps_cli_tool_reads_observational",
        "read_only_registry_files_keep_uncheckpointed_wal_reads_observational",
        "absent_global_semantic_index_keeps_read_only_cli_reads_observational",
    ] {
        let notice = format!("SKIP: {name}: host permits writes to the read-only fixture");
        assert!(rem.contains(&notice.as_str()), "missing {notice}: {text}");
        rem.retain(|line| *line != notice);
    }
    assert!(
        !text
            .lines()
            .any(|line| line.starts_with("qa-scenario-pass:")),
        "{text}"
    );
    test_env::assert_child_test_passed(TEST, out.status, out.stdout, rem.join("\n"));
}

#[cfg(unix)]
#[test]
fn mcp_operator_requeue_shares_discard_admission() {
    use chrono::Utc;
    use orbit_core::app::run as core_run;
    use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::task::{ExternalRef, TaskStatus};
    use orbit_types::workflow::{JobRunState, PipelineState};

    let ws = McpWorkspace::init();
    let rt = orbit_cmd::test_support::open_resolved_roots(orbit_core::runtime::OrbitRuntimeRoots {
        global_root: ws.home.join(".orbit"),
        shared_root: ws.work.join(".orbit"),
        local_root: ws.work.join(".orbit"),
    })
    .and_then(orbit_core::composition::Opening::into_run)
    .expect("open MCP fixture runtime");
    let stored = rt.stored();
    let jobs = stored.stores().jobs();
    let now = Utc::now();
    let past = now - chrono::Duration::seconds(60);

    let add_seeded =
        |title: &str, status: TaskStatus, state: Option<JobRunState>, pr: Option<&str>| {
            let initial = if status == TaskStatus::Archived {
                TaskStatus::Backlog
            } else {
                status
            };
            let params = task::TaskAddParams {
                title: title.into(),
                description: "MCP requeue parity fixture".into(),
                status: Some(initial),
                ..Default::default()
            };
            let id = task::add_task(&rt, params).expect("seed task").id;
            if status == TaskStatus::Archived {
                task::archive_task_as_operator(&rt, &id, false).unwrap();
            }
            if let Some(run_state) = state {
                let payload = json!({"task_id": id, "task_ids": [id]});
                let run = jobs
                    .insert_job_run("task_pr_pipeline", 1, now, Some(payload.clone()), None)
                    .unwrap();
                if run_state == JobRunState::Running {
                    jobs.mark_job_run_running(&run.run_id, past, std::process::id())
                        .unwrap();
                } else {
                    jobs.finalize_job_run(&run.run_id, run_state, now, Some(1))
                        .unwrap();
                }
                let mut pipe = PipelineState::new(run.run_id.clone(), run.job_id.clone(), payload);
                pipe.pipeline["push"] =
                    json!({"branch": format!("orbit/{id}-aaaa1111"), "head_sha": "abc"});
                core_run::write_run_state(stored, &run.run_id, &pipe).unwrap();
                if let Some(pr_num) = pr {
                    let upd = TaskAutomationUpdate {
                        job_run_id: Some(run.run_id),
                        external_refs: vec![ExternalRef::github_pr(pr_num).unwrap()],
                        ..Default::default()
                    };
                    orbit_core::test_support::EngineHost::new(&rt)
                        .apply_task_automation_update(&id, upd)
                        .unwrap();
                }
            }
            id
        };

    let intr = Some(JobRunState::Interrupted);
    let review_id = add_seeded("MCP stopped review", TaskStatus::Review, intr, Some("17"));
    let live_owner_id = add_seeded(
        "MCP live owner",
        TaskStatus::Review,
        Some(JobRunState::Running),
        None,
    );
    let live_parent_id = add_seeded("MCP live parent", TaskStatus::Review, intr, None);
    let p_in = Some(json!({"task_ids": [live_parent_id]}));
    let parent = jobs
        .insert_job_run("task_auto_pipeline", 1, now, p_in, None)
        .unwrap();
    jobs.mark_job_run_running(&parent.run_id, past, std::process::id())
        .unwrap();

    let done_id = add_seeded("MCP done", TaskStatus::Done, intr, None);
    let archived_id = add_seeded("MCP archived", TaskStatus::Archived, intr, None);
    let empty_review_id = add_seeded("MCP empty review", TaskStatus::Review, None, None);
    let blocked_id = add_seeded("MCP blocked", TaskStatus::Blocked, None, None);

    let bin = McpWorkspace::stub_bin_dir(&ws.home);
    fs::create_dir_all(&bin).unwrap();
    let closed_pr = ws.home.join("closed-pr");
    let pr_row = format!(
        "[{{\"number\":17,\"headRefName\":\"orbit/{review_id}-aaaa1111\",\
         \"body\":\"Delivers {review_id}.\",\"author\":{{\"login\":\"orbit-bot\"}}}}]"
    );
    let script = format!(
        "#!/bin/sh\ncase \"$1 $2\" in\n 'pr list') printf '%s\\n' '{pr_row}' ;;\n \
         'api user') echo orbit-bot ;;\n 'pr close') printf '%s\\n' \"$3\" > '{}' ;;\n \
         'pr view') echo '{{\"number\":17,\"state\":\"OPEN\"}}' ;;\n *) exit 1 ;;\nesac\n",
        closed_pr.display()
    );
    write_exec(&bin.join("gh"), &script);

    let mut cl = ws.serve_with_args(&["--operator"]);
    let refused =
        |mcp: &mut McpClient, id: &str, rsn: &str, disc: bool, st: TaskStatus, msg: &str| {
            let before = task::get_task_history(stored, id).unwrap().len();
            let req =
                json!({ "action": "requeue", "id": id, "reason": rsn, "discard_candidate": disc });
            mcp.err_parts("orbit_task_recover", req, "invalid_input", &[msg]);
            assert_eq!(task::get_task(stored, id).unwrap().status, st, "{id}");
            assert_eq!(
                task::get_task_history(stored, id).unwrap().len(),
                before,
                "{id}"
            );
        };
    refused(
        &mut cl,
        &review_id,
        "   ",
        true,
        TaskStatus::Review,
        orbit_common::REQUEUE_REASON_REQUIRED_MESSAGE,
    );
    refused(
        &mut cl,
        &review_id,
        "resume review",
        false,
        TaskStatus::Review,
        "only a blocked task can be requeued",
    );

    let disc_req = json!({
        "action": "requeue", "id": review_id,
        "reason": "discard stale review over MCP", "discard_candidate": true,
    });
    let disc = cl.ok("orbit_task_recover", disc_req);
    check_ptrs!(
        disc,
        "/id" => review_id, "/status" => "backlog", "/candidate_discarded" => true,
        "/discard_closure" => "settled", "/resumes" => Value::Null,
    );
    assert!(
        disc["next_step"]
            .as_str()
            .unwrap_or_default()
            .contains("implements fresh")
    );
    assert_eq!(fs::read_to_string(&closed_pr).unwrap().trim(), "17");

    let after = task::get_task(stored, &review_id).unwrap();
    assert!(
        after.status == TaskStatus::Backlog
            && !task::task_has_discardable_candidate(&rt, &after).unwrap()
    );
    let hist = task::get_task_history(stored, &review_id).unwrap();
    for ev in ["candidate_discarded", "pull_request_closed"] {
        assert!(hist.iter().any(|en| en.event == ev), "missing {ev}");
    }
    let has_requeue = hist.iter().any(|en| {
        en.event == "operator_requeued"
            && en
                .note
                .as_deref()
                .unwrap_or_default()
                .contains("discard stale review over MCP")
    });
    assert!(has_requeue);
    let cmts = task::get_task_comments(stored, &review_id).unwrap();
    assert!(
        cmts.iter()
            .any(|cm| cm.message.contains("discard stale review over MCP"))
    );

    let live_msg = "cannot be requeued yet";
    let no_cand = "no candidate to discard";
    let only_blk = "only a blocked task";
    for (id, st, msg) in [
        (&live_owner_id, TaskStatus::Review, live_msg),
        (&live_parent_id, TaskStatus::Review, live_msg),
        (&done_id, TaskStatus::Done, only_blk),
        (&archived_id, TaskStatus::Archived, only_blk),
        (&empty_review_id, TaskStatus::Review, no_cand),
        (&review_id, TaskStatus::Backlog, no_cand),
    ] {
        refused(&mut cl, id, "should refuse", true, st, msg);
    }

    let blk_req =
        json!({ "action": "requeue", "id": blocked_id, "reason": "retry blocked over MCP" });
    let blk = cl.ok("orbit_task_recover", blk_req);
    check_ptrs!(
        blk,
        "/status" => "backlog",
        "/candidate_discarded" => false,
        "/discard_closure" => Value::Null,
    );
}

#[test]
fn experiment_conclude_validates_arm_and_reason_across_cli_and_mcp() {
    let ws = McpWorkspace::init();
    ws.append_config(true, "\n[experiments]\nenabled = true\n");
    let mut cl = ws.serve_with_args(&["--operator", "--toolset", "experiments"]);

    let start_fresh = |mcp: &mut McpClient, name: &str| -> String {
        let req = json!({
            "name": name,
            "arms": [{ "name": "control", "control": true }, { "name": "treatment" }],
            "primary_metric": "total_tokens",
        });
        let id = id_of(&mcp.ok("orbit_experiment_create", req));
        let st = mcp.ok(
            "orbit_experiment_start",
            json!({ "id": &id, "reason": "start" }),
        );
        assert_eq!(st["status"], "running");
        id
    };
    let task_count = |mcp: &mut McpClient| array_of(&mcp.task_list(json!({})), "tasks").len();
    let assert_unchanged = |mcp: &mut McpClient, id: &str, want_tasks: usize| {
        let shown = mcp.ok("orbit_experiment_show", json!({ "id": id }));
        check_ptrs!(shown, "/status" => "running", "/concluded_arm" => Value::Null);
        assert!(
            array_of(&shown, "events")
                .iter()
                .all(|ev| ev["kind"] != "concluded")
        );
        assert_eq!(task_count(mcp), want_tasks);
    };
    let run_cli = |args: &[&str]| {
        ws.cmd()
            .env("ORBIT_OPERATOR", "1")
            .args(args)
            .output()
            .unwrap()
    };
    let conclude_cli = |id: &str, arm: Option<&str>, reason: Option<&str>| {
        let mut args = vec!["experiment", "conclude", id, "--json"];
        if let Some(arm) = arm {
            args.extend(["--arm", arm]);
        }
        if let Some(reason) = reason {
            args.extend(["--reason", reason]);
        }
        run_cli(&args)
    };
    let assert_concluded = |doc: &Value, arm: Option<&str>, reason: &str| {
        let want_arm = arm.map_or(Value::Null, |nm| json!(nm));
        check_ptrs!(doc, "/status" => "concluded", "/concluded_arm" => want_arm);
        let last = array_of(doc, "events").last().unwrap();
        assert_eq!(last["reason"], json!(reason));
        let promotion_task = last["detail"].get("promotion_task");
        match arm {
            Some(_) => assert!(promotion_task.is_some_and(Value::is_string), "{last}"),
            None => assert!(promotion_task.is_none(), "{last}"),
        }
    };

    let base_tasks = task_count(&mut cl);
    let cli_ref = start_fresh(&mut cl, "cli-refuse");
    let bad_arm = "`arm` must not be empty";
    let bad_reason = "conclude needs a reason; it is recorded with the decision";
    for (arm, reason, code, phrase) in [
        (Some(""), Some("done"), None, Some(bad_arm)),
        (Some("   "), Some("done"), None, Some(bad_arm)),
        (None, Some("   "), None, Some(bad_reason)),
        (None, None, Some(2), None),
    ] {
        let out = conclude_cli(&cli_ref, arm, reason);
        assert!(!out.status.success());
        if let Some(want_code) = code {
            assert_eq!(out.status.code(), Some(want_code));
        }
        if let Some(msg) = phrase {
            let text = format!("{}{}", stderr(&out), stdout(&out));
            assert!(text.contains(msg), "{text}");
        }
        assert_unchanged(&mut cl, &cli_ref, base_tasks);
    }

    for (name, arm, reason, want_arm, want_reason) in [
        ("cli-omitted", None, "  no winner  ", None, "no winner"),
        (
            "cli-win",
            Some("  treatment  "),
            "  clear win  ",
            Some("treatment"),
            "clear win",
        ),
    ] {
        let out = conclude_cli(&start_fresh(&mut cl, name), arm, Some(reason));
        assert!(out.status.success());
        assert_concluded(&stdout_json(&out), want_arm, want_reason);
        assert_eq!(
            task_count(&mut cl),
            base_tasks + usize::from(want_arm.is_some())
        );
    }

    let mcp_tasks = base_tasks + 1;
    let mcp_ref = start_fresh(&mut cl, "mcp-refuse");
    for (extra, phrase) in [
        (json!({ "arm": "", "reason": "done" }), bad_arm),
        (json!({ "arm": "   ", "reason": "done" }), bad_arm),
        (json!({ "reason": "   " }), "conclude needs a reason"),
        (json!({}), "missing `reason`"),
    ] {
        let req = merged(json!({ "id": &mcp_ref }), extra);
        cl.err_parts("orbit_experiment_conclude", req, "invalid_input", &[phrase]);
        assert_unchanged(&mut cl, &mcp_ref, mcp_tasks);
    }
    let tool_in = json!({ "id": &mcp_ref, "arm": "   ", "reason": "done" }).to_string();
    let out = run_cli(&[
        "tool",
        "run",
        "orbit.experiment.conclude",
        "--input",
        &tool_in,
    ]);
    assert!(!out.status.success() && format!("{}{}", stderr(&out), stdout(&out)).contains(bad_arm));
    assert_unchanged(&mut cl, &mcp_ref, mcp_tasks);

    for (name, arm, reason, want_arm, want_reason) in [
        ("mcp-omitted", None, "  omitted  ", None, "omitted"),
        ("mcp-null", Some(Value::Null), "null win", None, "null win"),
        (
            "mcp-win",
            Some(json!("  treatment  ")),
            "  clear win  ",
            Some("treatment"),
            "clear win",
        ),
    ] {
        let mut req = json!({ "id": start_fresh(&mut cl, name), "reason": reason });
        if let Some(arm_val) = arm {
            req["arm"] = arm_val;
        }
        assert_concluded(
            &cl.ok("orbit_experiment_conclude", req),
            want_arm,
            want_reason,
        );
        assert_eq!(
            task_count(&mut cl),
            mcp_tasks + usize::from(want_arm.is_some())
        );
    }
}
