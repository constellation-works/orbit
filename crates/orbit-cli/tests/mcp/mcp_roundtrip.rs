//! Production MCP round trips over real stdio and TCP transports, through
//! workspace resolution, Run and persistent stores in private roots.
//! The tools/list snapshot guards the breaking agent schema (RELEASING.md).
#![allow(missing_docs)]
// tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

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
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use tempfile::{TempDir, tempdir};

use crate::bound_server::{Announcement, BoundServer};
use crate::child_guard::ChildGuard;

/// Scenario-row table: each entry is a scenario function whose own name is
/// its recorded row label.
macro_rules! rows {
    ($($f:ident),+ $(,)?) => { run_rows(&[$((stringify!($f), $f as fn())),+]) };
}

#[cfg(unix)]
macro_rules! bool_rows {
    ($($f:ident),+ $(,)?) => { run_bool_rows(&[$((stringify!($f), $f as fn() -> bool)),+]) };
}

const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);

/// Synthetic Claude worker credential for stub providers on macOS [ORB-15154].
/// Not a real token. The guard refuses `claude` unless this name is both in
/// `[execution.env] pass` and present on the server that launches the worker.
const FIXTURE_CLAUDE_WORKER_TOKEN: &str = "fixture-claude-worker-token";

const FIXTURE_CLAUDE_WORKER_TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// Path of the checked-in `tools/list` snapshot, relative to the crate root.
const SNAPSHOT_RELATIVE_PATH: &str = "tests/snapshots/mcp_tools_list.json";

/// The SSH session marker every remote-originated scenario presents.
const SSH_ENV: (&str, &str) = ("SSH_CONNECTION", "192.0.2.8 43100 198.51.100.2 22");

/// The one `workspace` description every advertised selector uses.
const SHARED_WORKSPACE_DESCRIPTION: &str = "Workspace selector from orbit_workspace_list.";

/// Child `RUST_LOG` for the task-show stderr check. `orbit.common.fs.file_lock`
/// warns when a lock wait or hold crosses its threshold, and its lock path can
/// name the workspace directory (ORB-29891). Under runner contention that warning
/// fires in one child and not another, so this target is silenced; every other
/// warning stays enabled, as in a normal CLI run.
const TASK_SHOW_STDERR_LOG_FILTER: &str = "warn,orbit.common.fs.file_lock=off";

// ---------------------------------------------------------------------------
// Fixture: an initialized Orbit workspace fully isolated from ~/.orbit.
// ---------------------------------------------------------------------------

struct McpWorkspace {
    _temp: TempDir,
    home: PathBuf,
    work: PathBuf,
}

impl McpWorkspace {
    fn init() -> Self {
        Self::init_with_workspace_name("mcp-roundtrip")
    }

    /// A checkout registered as a replica of `owner_machine_id`, the shape a
    /// `git clone` on a second machine produces.
    fn init_replica_of(owner_machine_id: &str) -> Self {
        Self::init_with_workspace_args(
            "mcp-roundtrip",
            &["--role", "replica", "--owner", owner_machine_id],
        )
    }

    fn init_with_workspace_name(workspace_name: &str) -> Self {
        Self::init_with_workspace_args(workspace_name, &[])
    }

    fn init_with_workspace_args(workspace_name: &str, extra_workspace_args: &[&str]) -> Self {
        Self::init_with_task_prefix(workspace_name, extra_workspace_args, "TST")
    }

    fn init_with_task_prefix(
        workspace_name: &str,
        extra_workspace_args: &[&str],
        task_prefix: &str,
    ) -> Self {
        let temp = tempdir().expect("tempdir");
        Self::init_in(temp, workspace_name, extra_workspace_args, task_prefix)
    }

    /// A workspace whose host can bind a run's broker socket, however long the
    /// temporary directory's own path is.
    #[cfg(unix)]
    fn init_for_broker() -> Self {
        let root = orbit_common::test_env::short_socket_temp_dir(
            "home/.orbit/state/plugin-broker/0000000000000000/broker.sock",
        );
        let temp = tempfile::tempdir_in(root).expect("short tempdir");
        orbit_common::test_env::harden_dir_chain(temp.path(), "home/.orbit/state");
        Self::init_in(temp, "mcp-roundtrip", &[], "TST")
    }

    fn init_in(
        temp: TempDir,
        workspace_name: &str,
        extra_workspace_args: &[&str],
        task_prefix: &str,
    ) -> Self {
        let home = temp.path().join("home");
        let work = temp.path().join("work");
        std::fs::create_dir_all(&home).expect("create home");
        std::fs::create_dir_all(&work).expect("create work");
        // Orbit registers and reports the checkout at its resolved path, and
        // tests compare what it reports with `work`, so spell it that way.
        // The default macOS temp directory sits behind `/var`, a symlink.
        let work = work.canonicalize().expect("resolve work");

        // Init freezes crew seeding to detected agent CLIs. Plant codex so
        // hosts without a provider still seed the crew used by these fixtures.
        plant_agent_cli_stub(&Self::stub_bin_dir(&home), "codex");

        crate::git_repo::run(&work, &["init", "--quiet"]);
        assert!(
            work.join(".git").is_dir(),
            "fixture needs its own repository"
        );

        let init_args = vec![
            "init",
            "--non-interactive",
            // This disposable transport fixture does not dispatch sandboxed
            // work. Host prerequisite probes would prevent its reads from
            // being exercised inside a managed executor's outer sandbox.
            "--skip-host-prerequisites",
            "--machine-name",
            "mcp-roundtrip-host",
            "--task-prefix",
            task_prefix,
        ];
        orbit_ok(Self::orbit_command(&work, &home).args(init_args));

        let mut workspace_init_args = vec!["workspace", "init", "--name", workspace_name];
        workspace_init_args.extend_from_slice(extra_workspace_args);
        orbit_ok(Self::orbit_command(&work, &home).args(workspace_init_args));

        Self {
            _temp: temp,
            home,
            work,
        }
    }

    /// Directory holding the fixture's stub agent CLIs, derived from `home` so
    /// every `orbit` invocation resolves the same one.
    fn stub_bin_dir(home: &Path) -> PathBuf {
        home.join("stub-bin")
    }

    fn orbit_command(work: &Path, home: &Path) -> Command {
        Self::orbit_program_command(Path::new(env!("CARGO_BIN_EXE_orbit")), work, home)
    }

    /// An `orbit` command rooted at this workspace's checkout and home.
    fn cmd(&self) -> Command {
        Self::orbit_command(&self.work, &self.home)
    }

    /// Run the fixture CLI in this workspace; the run must succeed.
    fn run_ok(&self, args: &[&str]) -> std::process::Output {
        cli_ok(&self.work, &self.home, args)
    }

    /// Run the fixture CLI in this workspace without asserting success.
    fn run(&self, args: &[&str]) -> std::process::Output {
        cli(&self.work, &self.home, args)
    }

    /// `orbit tool run <tool> --input <input>` in this workspace; must succeed.
    fn tool_ok(&self, tool: &str, input: Value) -> std::process::Output {
        tool_ok_at(&self.work, &self.home, tool, input)
    }

    /// The fixture's global store, for scenarios that seed or audit rows.
    fn store(&self) -> Connection {
        Connection::open(self.home.join(".orbit/orbit.db")).expect("open fixture store")
    }

    /// A fresh workspace and its connected `serve` client, in one step.
    fn served() -> (Self, McpClient) {
        let workspace = Self::init();
        let client = workspace.serve();
        (workspace, client)
    }

    /// A CLI-authored task and a fresh bound stdio session. Each caller owns
    /// its workspace and server; no mutable state crosses scenario rows.
    fn with_task(title: &str) -> (Self, McpClient, String) {
        let workspace = Self::init();
        let task_id = author_task(&workspace, title);
        let client = workspace.serve();
        (workspace, client, task_id)
    }

    fn scratch(&self, name: &str) -> PathBuf {
        let path = self.home.join(name);
        std::fs::create_dir_all(&path).expect("create fixture launch directory");
        path
    }

    fn ssh_log(&self) -> PathBuf {
        let log = self.home.join("ssh-invocations.log");
        plant_ssh_stub(&Self::stub_bin_dir(&self.home), &log);
        log
    }

    /// Remote-originated server launched outside the checkout, with an explicit
    /// initialize selector. Keep its raw handshake response for protocol checks.
    fn remote_from_scratch(&self, name: &str) -> (McpClient, Value) {
        let child = Self::orbit_command(&self.scratch("server-scratch"), &self.home)
            .args(["mcp", "serve", "--remote-caller-machine-id", "hm_caller"])
            .env(SSH_ENV.0, SSH_ENV.1)
            .spawn_piped();
        McpClient::initialized(
            child,
            McpClient::initialize_params(name, Some("ws_mcp-roundtrip")),
        )
    }

    /// Stub both possible frozen providers and admit only the synthetic worker
    /// credential. Caller-specific argv and environment remain explicit.
    fn serve_agent(&self, script: &str, args: &[&str], env: &[(&str, &str)]) -> McpClient {
        plant_both_providers(self, script);
        let resources = self.home.join(".orbit/resources");
        for provider in ["codex", "claude"] {
            let path = resources.join(format!("executors/{provider}.yaml"));
            let mut executor: serde_yaml::Value =
                serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            executor["spec"]["sandbox"] = serde_yaml::Value::String("off".to_string());
            std::fs::write(path, serde_yaml::to_string(&executor).unwrap()).unwrap();
        }

        std::fs::write(
            resources.join("activities/historical_invocation.yaml"),
            r#"schemaVersion: 2
kind: Activity
metadata:
  name: historical_invocation
spec:
  type: agent_loop
  description: Exercise ordinary invocation observation.
  instruction: Return the fixture response envelope.
  require_completion_envelope: true
  require_response_envelope: true
  wall_clock_timeout_seconds: 30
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
      target: activity:historical_invocation
"#,
        )
        .unwrap();
        admit_fixture_claude_worker_token(self);
        let mut env = env.to_vec();
        env.push((FIXTURE_CLAUDE_WORKER_TOKEN_ENV, FIXTURE_CLAUDE_WORKER_TOKEN));
        self.serve_with_args_and_env(args, &env)
    }

    /// A session marked as SSH-originated from machine `hm_caller`-style
    /// labels: the caller passes the full extra argv, this adds `SSH_ENV`.
    fn serve_remote(&self, extra_args: &[&str]) -> McpClient {
        self.serve_with_args_and_env(extra_args, &[SSH_ENV])
    }

    fn orbit_program_command(program: &Path, work: &Path, home: &Path) -> Command {
        let mut command = Command::new(program);
        // ORB-11300: one shared list for every fixture that spawns `orbit`.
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

    /// Spawn `orbit mcp serve`, run the MCP initialize handshake (announcing
    /// this workspace via `_meta.orbit.workspace`), and return the connected
    /// client.
    fn serve(&self) -> McpClient {
        self.serve_with_args(&[])
    }

    fn serve_with_args(&self, extra_args: &[&str]) -> McpClient {
        self.serve_with_args_and_env(extra_args, &[])
    }

    /// Spawn the server with extra argv and extra environment. `env` exists to
    /// pin what the MCP surface must *ignore*: the server's own process
    /// environment never contributes capabilities to a session.
    fn serve_with_args_and_env(&self, extra_args: &[&str], env: &[(&str, &str)]) -> McpClient {
        let mut args = vec!["mcp", "serve"];
        args.extend_from_slice(extra_args);
        let mut command = Self::orbit_command(&self.work, &self.home);
        // A real credential inherited from the test process must not satisfy
        // the macOS guard. Callers that dispatch a stub set a synthetic token.
        command.env_remove("CLAUDE_CODE_OAUTH_TOKEN");
        command.env_remove("ANTHROPIC_API_KEY");
        for (key, value) in env {
            command.env(key, value);
        }
        let child = command.args(args).spawn_piped();
        let mut client = McpClient::new(child);
        self.initialize(&mut client);
        client
    }

    /// Log runtime opens to a file (never an undrained pipe). The server's
    /// synchronous stderr log is complete for every answered call.
    fn serve_logging_runtime_opens(&self, log_path: &Path) -> McpClient {
        let log = std::fs::File::create(log_path).expect("create the server log");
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

    /// Spawn `orbit mcp listen` on an ephemeral port announced by the server
    /// and run the same handshake over the socket it accepts.
    fn listen(&self) -> (McpClient<BoundServer>, SocketAddr) {
        let (mut client, addr) = self.listen_client(&[]);
        self.initialize(&mut client);
        (client, addr)
    }

    /// Spawn `orbit mcp listen --workspace <selector>` and connect without
    /// announcing any workspace at initialize, so the only binding the session
    /// can have is the one the listener was launched with.
    fn listen_bound_to(&self, selector: &str) -> McpClient<BoundServer> {
        let (mut client, _) = self.listen_client(&["--workspace", selector]);
        let response = client.initialize(McpClient::initialize_params("listen-bound", None));
        assert_eq!(response["result"]["serverInfo"]["name"], "orbit-mcp");
        client
    }

    fn listen_client(&self, extra_args: &[&str]) -> (McpClient<BoundServer>, SocketAddr) {
        let mut child = BoundServer::spawn(
            Self::orbit_command(&self.work, &self.home)
                .args(["mcp", "listen"])
                .args(extra_args)
                .arg("127.0.0.1:0")
                .env("RUST_LOG", "info")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped()),
            Announcement::Mcp,
        )
        .expect("spawn orbit mcp listen");
        let addr = child
            .wait_for_address(RESPONSE_TIMEOUT)
            .expect("MCP listener bind announcement");
        let stream = TcpStream::connect(addr).expect("connect to announced MCP listener");
        (McpClient::over_tcp(child, stream), addr)
    }

    /// The MCP initialize handshake, announcing this workspace via
    /// `_meta.orbit.workspace`.
    fn initialize<C>(&self, client: &mut McpClient<C>) {
        let workspace = utf8(&self.work);
        let response = client.initialize(McpClient::initialize_params(
            "orbit-mcp-roundtrip-test",
            Some(workspace),
        ));
        let result = &response["result"];
        assert_eq!(result["protocolVersion"], "2025-06-18");
        assert_eq!(result["serverInfo"]["name"], "orbit-mcp");
        assert!(
            result["capabilities"]["tools"].is_object(),
            "tools capability missing: {result}"
        );
    }
}

/// Spawn with all three streams piped, guarded so the child dies with the test.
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

/// One named scenario row: its recorded label and its check.
type Row = (&'static str, fn());

/// One named scenario row whose coverage can be unavailable on this host.
#[cfg(unix)]
type BoolRow = (&'static str, fn() -> bool);

// ---------------------------------------------------------------------------
// Minimal JSON-RPC client over the server's newline-delimited byte stream —
// the child's stdio, or a socket when the server is a listener. Responses may
// arrive out of order (the server fans tool calls into blocking workers), so
// match strictly by id.
// ---------------------------------------------------------------------------

struct McpClient<C = ChildGuard> {
    child: C,
    writer: Box<dyn Write + Send>,
    lines: Receiver<String>,
    next_id: i64,
}

impl McpClient {
    fn initialize_params(name: &str, workspace: Option<&str>) -> Value {
        let mut params = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": name, "version": "0" },
        });
        if let Some(workspace) = workspace {
            params["_meta"] = json!({ "orbit": { "workspace": workspace } });
        }
        params
    }

    /// Complete the standard MCP handshake for a custom server launch.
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
}

impl<C> McpClient<C> {
    fn initialize(&mut self, params: Value) -> Value {
        let response = self.request("initialize", params);
        self.notify("notifications/initialized");
        response
    }

    /// A session against `orbit mcp listen`, where the same protocol runs over
    /// an accepted socket instead of the child's stdio.
    fn over_tcp(child: C, stream: TcpStream) -> Self {
        let reader = stream.try_clone().expect("clone the MCP socket for reads");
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

    fn send(&mut self, message: &Value) {
        let mut line = serde_json::to_string(message).expect("serialize message");
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .expect("write to the server");
        self.writer.flush().expect("flush the server stream");
    }

    fn notify(&mut self, method: &str) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method }));
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let mut message = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if !params.is_null() {
            message["params"] = params;
        }
        self.send(&message);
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
            let response: Value = serde_json::from_str(line.trim())
                .unwrap_or_else(|err| panic!("server emitted invalid JSON ({err}): {line}"));
            if response.get("id").and_then(Value::as_i64) == Some(id) {
                return response;
            }
        }
    }

    /// `tools/call` helper asserting a result envelope came back.
    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        response
            .get("result")
            .cloned()
            .unwrap_or_else(|| panic!("tools/call `{name}` returned no result: {response}"))
    }

    /// Assert the expected envelope and retain the full structured payload.
    fn checked_tool_result(&mut self, name: &str, arguments: Value, is_error: bool) -> Value {
        let result = self.call_tool(name, arguments);
        assert_eq!(result["isError"], is_error, "`{name}`: {result}");
        result
            .get("structuredContent")
            .cloned()
            .unwrap_or_else(|| panic!("`{name}` returned no structuredContent: {result}"))
    }

    /// `tools/call` that must succeed; returns the structured content.
    fn call_tool_ok(&mut self, name: &str, arguments: Value) -> Value {
        self.checked_tool_result(name, arguments, false)
    }

    /// The raw `tools/list` response envelope.
    fn tools_list(&mut self) -> Value {
        self.request("tools/list", Value::Null)
    }

    /// The advertised tool objects from `tools/list`.
    fn listed_tools(&mut self) -> Vec<Value> {
        self.tools_list()["result"]["tools"]
            .as_array()
            .expect("tools array")
            .clone()
    }

    /// One advertised tool object, by name.
    fn listed_tool(&mut self, name: &str) -> Value {
        find_tool(&self.listed_tools(), name).clone()
    }

    /// The advertised tool names, owned so the session stays usable.
    fn advertised(&mut self) -> BTreeSet<String> {
        let listed = self.tools_list();
        tool_names(&listed)
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// `orbit_task_update` on `id` with `fields` merged in; must succeed.
    fn update_task(&mut self, id: &str, fields: Value) -> Value {
        self.call_tool_ok("orbit_task_update", merged(json!({ "id": id }), fields))
    }

    /// `orbit_task_add` of a low-complexity task with `fields` merged in.
    fn add_task_with(&mut self, title: &str, fields: Value) -> Value {
        let base = json!({ "title": title, "description": title, "complexity": "low" });
        self.call_tool_ok("orbit_task_add", merged(base, fields))
    }

    /// `orbit_task_add` of a low-complexity task that must be refused.
    fn add_task_err(&mut self, title: &str, fields: Value) -> Value {
        let base = json!({ "title": title, "description": title, "complexity": "low" });
        self.call_tool_err("orbit_task_add", merged(base, fields))
    }

    /// `orbit_task_show` for one task, which must succeed.
    fn show_task(&mut self, id: &str) -> Value {
        self.call_tool_ok("orbit_task_show", json!({ "id": id }))
    }

    /// `orbit_task_add` with the fixture's standard fields; returns the id.
    fn add_task(&mut self, title: &str, description: &str) -> String {
        id_of(&self.add_task_full(title, description))
    }

    /// `orbit_task_add` with the fixture's standard fields; returns the record.
    fn add_task_full(&mut self, title: &str, description: &str) -> Value {
        self.call_tool_ok(
            "orbit_task_add",
            json!({ "title": title, "description": description, "complexity": "low", "model": "codex" }),
        )
    }

    /// `tools/call` that must fail as a structured tool error; returns it.
    fn call_tool_err(&mut self, name: &str, arguments: Value) -> Value {
        self.checked_tool_result(name, arguments, true)
    }

    #[track_caller]
    fn assert_tool_error(&mut self, name: &str, arguments: Value, code: &str) -> Value {
        let error = self.call_tool_err(name, arguments.clone());
        assert_eq!(error["code"], code, "{name} {arguments}: {error}");
        error
    }
}

/// Spawn `command` piped and complete the handshake as client `name`,
/// announcing `workspace` at initialize only when one is given.
fn handshake(command: &mut Command, name: &str, workspace: Option<&str>) -> McpClient {
    let params = McpClient::initialize_params(name, workspace);
    McpClient::initialized(command.spawn_piped(), params).0
}

/// Write an executable no-op named `name` into `bin`, standing in for an agent
/// CLI during detection. Tests that dispatch overwrite it with a response
/// fixture before starting the server.
fn plant_agent_cli_stub(bin: &Path, name: &str) {
    std::fs::create_dir_all(bin).expect("create stub CLI directory");
    let stub = bin.join(name);
    std::fs::write(&stub, "#!/bin/sh\nexit 0\n").expect("write stub agent CLI");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
            .expect("mark the stub agent CLI executable");
    }
}

/// Admit the synthetic credential in the workspace pass list when present;
/// that list replaces the global list seeded by init.
fn admit_fixture_claude_worker_token(workspace: &McpWorkspace) {
    let workspace_config = workspace.work.join(".orbit").join("config.toml");
    let global_config = workspace.home.join(".orbit").join("config.toml");
    let path = if workspace_config.is_file() {
        workspace_config
    } else {
        global_config
    };
    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    let updated = ensure_pass_contains(&raw, FIXTURE_CLAUDE_WORKER_TOKEN_ENV);
    if updated != raw {
        std::fs::write(&path, updated).expect("write fixture claude worker pass list");
    }
}

fn ensure_pass_contains(config: &str, name: &str) -> String {
    let mut document: toml_edit::DocumentMut = config.parse().expect("fixture config TOML");
    let mut pass = document
        .get("execution")
        .and_then(|execution| execution.get("env"))
        .and_then(|env| env.get("pass"))
        .and_then(toml_edit::Item::as_array)
        .cloned()
        .unwrap_or_else(|| {
            [
                "HOME",
                "PATH",
                "CODEX_HOME",
                "TMPDIR",
                "USER",
                "__CF_USER_TEXT_ENCODING",
            ]
            .into_iter()
            .collect()
        });
    if pass.iter().any(|entry| entry.as_str() == Some(name)) {
        return config.to_string();
    }
    // Init may seed a compact array without a trailing comma; edit TOML rather
    // than splicing text that only works for the global multiline template.
    pass.push(name);
    document["execution"]["env"]["pass"] = toml_edit::value(pass);
    document.to_string()
}

/// `PATH` with the fixture's stub directory first, so agent detection sees the
/// stubs regardless of what the host has installed.
fn stub_first_path(bin: &Path) -> std::ffi::OsString {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let mut entries = vec![bin.to_path_buf()];
    entries.extend(std::env::split_paths(&inherited));
    std::env::join_paths(entries).expect("join PATH entries")
}

/// Run a fixture CLI command in its already-isolated child process and keep
/// both streams in the failure report. The caller can inspect stdout/stderr.
fn orbit_ok(command: &mut Command) -> std::process::Output {
    let output = command.output().expect("run fixture orbit CLI");
    assert_command_succeeded("orbit CLI", &output);
    output
}

/// `orbit <args>` at an explicit checkout/home pair; the run must succeed.
fn cli_ok(work: &Path, home: &Path, args: &[&str]) -> std::process::Output {
    orbit_ok(McpWorkspace::orbit_command(work, home).args(args))
}

/// `orbit <args>` at an explicit checkout/home pair, success not asserted.
fn cli(work: &Path, home: &Path, args: &[&str]) -> std::process::Output {
    McpWorkspace::orbit_command(work, home)
        .args(args)
        .output()
        .expect("run fixture orbit CLI")
}

/// `orbit tool run <tool> --input <input>` at a checkout; must succeed.
fn tool_ok_at(work: &Path, home: &Path, tool: &str, input: Value) -> std::process::Output {
    cli_ok(
        work,
        home,
        &["tool", "run", tool, "--input", &input.to_string()],
    )
}

/// A command's stdout as text.
fn stdout(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A command's stderr as text.
fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The tool objects inside a `tools/list` response envelope.
fn tools_array(listed: &Value) -> &Vec<Value> {
    listed["result"]["tools"].as_array().expect("tools array")
}

/// One advertised tool object inside a listed tools array, by name.
fn find_tool<'a>(tools: &'a [Value], name: &str) -> &'a Value {
    tools
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap_or_else(|| panic!("{name} is advertised"))
}

/// The advertised tool names inside a `tools/list` response envelope.
fn tool_names(listed: &Value) -> Vec<&str> {
    tools_array(listed)
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect()
}

/// `orbit audit list <args> --json` in this workspace, parsed.
fn audit_rows(workspace: &McpWorkspace, args: &[&str]) -> Value {
    let mut full = vec!["audit", "list"];
    full.extend_from_slice(args);
    full.push("--json");
    stdout_json(&workspace.run_ok(&full))
}

/// One audit aggregate row: `COUNT(*)` plus `cols` text columns, by position.
fn audit_tuple(conn: &Connection, sql: &str, cols: usize) -> (i64, Vec<Option<String>>) {
    conn.query_row(sql, [], |row| {
        let mut values = Vec::with_capacity(cols);
        for i in 1..=cols {
            values.push(row.get::<_, Option<String>>(i)?);
        }
        Ok((row.get::<_, i64>(0)?, values))
    })
    .expect("audit aggregate row")
}

/// Create a task through the CLI `tool run` surface; returns its id.
fn add_task_cli(workspace: &McpWorkspace, title: &str, description: &str) -> String {
    let output = workspace.tool_ok(
        "orbit.task.add",
        json!({
            "title": title, "description": description, "workspace": workspace.work,
            "complexity": "low", "model": "codex",
        }),
    );
    id_of(&stdout_json(&output))
}

/// Plant the same agent script under both provider names the fixture's
/// default crew might have frozen at init.
fn plant_both_providers(workspace: &McpWorkspace, script: &str) {
    for provider in ["codex", "claude"] {
        plant_agent_cli_stub(&McpWorkspace::stub_bin_dir(&workspace.home), provider);
        std::fs::write(
            McpWorkspace::stub_bin_dir(&workspace.home).join(provider),
            script,
        )
        .unwrap();
    }
}

/// Assert a bound session advertises `tool`'s workspace selector as optional.
fn assert_selector_optional<C>(client: &mut McpClient<C>, tool: &str) {
    let listed = client.tools_list();
    let description = tool_workspace_description(&listed, tool);
    assert_eq!(
        description, SHARED_WORKSPACE_DESCRIPTION,
        "workspace selectors share one description"
    );
    let schema = find_tool(tools_array(&listed), tool);
    assert!(
        !requires_selector(schema),
        "a bound session must advertise {tool}'s selector as optional: {schema}"
    );
}

/// Assert an unbound session lists `tool` with the shared, required selector.
fn assert_selector_required(listed: &Value, tool: &str) {
    let description = tool_workspace_description(listed, tool);
    assert_eq!(description, SHARED_WORKSPACE_DESCRIPTION, "{tool}");
    let schema = find_tool(tools_array(listed), tool);
    assert!(
        requires_selector(schema),
        "{tool} selector must be required: {schema}"
    );
}

/// `base` with every top-level field of `extra` set over it.
fn merged(mut base: Value, extra: Value) -> Value {
    if let Value::Object(fields) = extra {
        for (key, value) in fields {
            base[key] = value;
        }
    }
    base
}

/// Whether a listed tool's schema requires the `workspace` selector.
fn requires_selector(tool: &Value) -> bool {
    tool["inputSchema"]["required"]
        .as_array()
        .is_some_and(|required| required.iter().any(|field| field == "workspace"))
}

/// Split a fixed CLI argv written as one line; no argument holds a space.
fn argv(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

/// Assert an optional audit column is present and starts with `prefix`.
#[track_caller]
fn assert_prefixed(value: &Option<String>, prefix: &str) {
    assert!(
        value.as_deref().is_some_and(|id| id.starts_with(prefix)),
        "expected a {prefix}* value, got {value:?}"
    );
}

/// Assert each JSON pointer of `value` holds its expected value.
#[track_caller]
fn assert_pointers(value: &Value, expected: &[(&str, Value)]) {
    for (pointer, want) in expected {
        assert_eq!(value.pointer(pointer), Some(want), "{pointer}: {value}");
    }
}

/// A command's stdout parsed as JSON.
fn stdout_json(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("parse CLI JSON output")
}

/// The `id` of a created record.
fn id_of(value: &Value) -> String {
    value["id"].as_str().expect("task id").to_string()
}

/// Whether a structured tool error's `message` contains `needle`.
fn message_contains(value: &Value, needle: &str) -> bool {
    value["message"]
        .as_str()
        .is_some_and(|message| message.contains(needle))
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

/// A public response collection must contain the exact field value.
#[track_caller]
fn assert_record_field(value: &Value, collection: &str, field: &str, expected: Value) {
    assert!(
        array_of(value, collection)
            .iter()
            .any(|row| row[field] == expected),
        "{collection} must contain {field}={expected}: {value}"
    );
}

/// The array at `key` of a JSON object.
fn array_of<'a>(value: &'a Value, key: &str) -> &'a Vec<Value> {
    value[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key} array: {value}"))
}

/// Assert a scenario spawned no SSH: the stub's invocation log is absent/empty.
fn assert_no_ssh(ssh_log: &Path, why: &str) {
    assert!(
        !ssh_log.exists()
            || std::fs::read_to_string(ssh_log)
                .expect("read ssh log")
                .is_empty(),
        "{why}"
    );
}

/// A fixture path as UTF-8 text.
fn utf8(path: &Path) -> &str {
    path.to_str().expect("utf8 fixture path")
}

/// Run named scenario rows, recording each pass under its own label so a
/// failure still names the case and QA rows keep their pinned labels.
fn run_rows(rows: &[Row]) {
    for (name, check) in rows {
        run_case(name, check);
    }
}

fn run_case(name: &str, check: impl FnOnce()) {
    let _ = writeln!(std::io::stderr(), "scenario: {name}");
    check();
    orbit_common::test_env::record_scenario_pass(name);
}

/// Rows whose coverage can be unavailable on this host (`false`): the pass
/// is recorded only when the row actually ran.
#[cfg(unix)]
fn run_bool_rows(rows: &[BoolRow]) {
    for (name, check) in rows {
        tracing::info!(case = name, "MCP contract row");
        if check() {
            orbit_common::test_env::record_scenario_pass(name);
        } else {
            let _ = writeln!(
                std::io::stderr(),
                "SKIP: {name}: host permits writes to the read-only fixture"
            );
        }
    }
}

/// Create a second Git checkout at `dir` and register it as workspace `name`
/// under the fixture home `home`.
fn init_checkout(home: &Path, dir: &Path, name: &str) {
    std::fs::create_dir_all(dir).expect("create the second checkout");
    crate::git_repo::run(dir, &["init", "--quiet"]);
    cli_ok(dir, home, &["workspace", "init", "--name", name]);
}

/// Rewrite the registry's logical workspace ID to `ws_legacy-logical`,
/// diverging it from the checkout identity `from` that keys the task store.
fn diverge_registry_id(workspace: &McpWorkspace, from: &str) {
    let registry_path = workspace.home.join(".orbit").join("workspaces.json");
    let registry = std::fs::read_to_string(&registry_path).expect("read workspace registry");
    std::fs::write(&registry_path, registry.replace(from, "ws_legacy-logical"))
        .expect("write diverged workspace registry");
}

/// Assert a governed session's run list is reachable and empty.
fn assert_run_list_empty(client: &mut McpClient) {
    assert_eq!(
        client.call_tool_ok("orbit_run", json!({"action": "list"}))["items"],
        json!([])
    );
}

/// Assert an unprivileged session is denied the governed run list.
fn assert_run_list_denied(client: &mut McpClient) {
    client.assert_tool_error("orbit_run", json!({"action": "list"}), "capability_denied");
}

/// Poll a workflow run over MCP until it reaches a terminal state.
fn wait_for_run(client: &mut McpClient, run_id: &str) -> Value {
    let deadline = Instant::now() + RESPONSE_TIMEOUT;
    loop {
        let shown = client.call_tool_ok("orbit_run", json!({"action": "show", "id": run_id }));
        if matches!(
            shown["state"].as_str(),
            Some("success" | "failed" | "timeout" | "cancelled" | "interrupted")
        ) {
            return shown;
        }
        assert!(
            Instant::now() < deadline,
            "agent invocation did not finish: {shown}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn task_update_refusal_names_a_reachable_status() {
    let (_workspace, mut client, task_id) = McpWorkspace::with_task("Fallback lifecycle guidance");

    let refused = client.assert_tool_error(
        "orbit_task_update",
        json!({ "id": task_id, "status": "review", "model": "codex" }),
        "invalid_input",
    );
    assert_message_parts(&refused, &["backlog"]);

    let unchanged = client.show_task(&task_id);
    assert_eq!(
        unchanged["status"], "proposed",
        "a refused status was written"
    );
}

/// [ORB-19171] A missing scorecard row over MCP still refuses with
/// `invalid_input`, keeps crew, role and window, and offers a usable
/// scorecard or window-selection next step instead of implying the crew is
/// unconfigured: a configured crew with no work in the window also has no
/// row. The fixture workspace holds no agent rows, as in the report.
#[test]
fn agents_show_missing_row_names_scorecard_and_window_recovery() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--toolset", "analytics"]);

    let scorecard = client.call_tool_ok(
        "orbit_agents_scorecard",
        json!({ "role": "implementers", "window": "last1000" }),
    );
    assert_eq!(scorecard["requested_window"], "last1000", "{scorecard}");
    assert_eq!(scorecard["window_attempts"], 1000, "{scorecard}");

    let refused = client.assert_tool_error(
        "orbit_agents_show",
        json!({ "role": "implementers", "crew": "missing-crew", "model": "codex" }),
        "invalid_input",
    );
    assert_message_parts(
        &refused,
        &[
            "missing-crew",
            "implementers",
            "30d",
            "orbit_agents_scorecard",
            "window",
            "no work in the window has no row",
        ],
    );
    // The MCP refusal excludes other surfaces and configuration diagnoses.
    let excluded = "unconfigured|not configured|unknown crew|--window|orbit agent |orbit.agents.";
    let mut excluded: Vec<&str> = excluded.split('|').collect();
    excluded.push("dashboard");
    assert_message_lacks(&refused, &excluded);
}

/// Write the host's `machine.mcp.toolsets` selection.
fn set_host_toolsets(workspace: &McpWorkspace, toolsets: &[&str]) {
    let config_path = workspace.home.join(".orbit/config.toml");
    let mut config: toml_edit::DocumentMut = std::fs::read_to_string(&config_path)
        .unwrap_or_default()
        .parse()
        .expect("fixture config TOML");
    config["machine"]["mcp"]["toolsets"] =
        toml_edit::value(toml_edit::Array::from_iter(toolsets.iter().copied()));
    std::fs::write(&config_path, config.to_string()).expect("write host toolsets");
}

/// [ORB-20234] Opt-in toolsets stay off the default `tools/list`, a call to
/// one of their tools is refused with the toolset and the flag that enables
/// it, in bound and federated sessions alike, and `--toolset` or the
/// `machine.mcp.toolsets` host config restores exactly the named groups.
#[test]
fn opt_in_toolsets_are_withheld_by_default_and_restored_by_flag_or_config() {
    const OPT_IN: [(&str, &str); 6] = [
        ("orbit_experiment_list", "experiments"),
        ("orbit_agents_scorecard", "analytics"),
        ("orbit_agents_show", "analytics"),
        ("orbit_decision_digest", "decision-channel"),
        ("orbit_notice_post", "notice"),
        ("orbit_notice_list", "notice"),
    ];
    let workspace = McpWorkspace::init();
    for (case, args) in [
        ("bound", &["--operator"][..]),
        ("federated", &["--operator", "--mode", "federated"][..]),
    ] {
        let mut client = workspace.serve_with_args(args);
        let names = client.advertised();
        for kept in ["orbit_decision", "orbit_task_show"] {
            assert!(
                names.contains(kept),
                "{case}: {kept} left the default surface"
            );
        }
        for (tool, toolset) in OPT_IN {
            assert!(
                !names.contains(tool),
                "{case}: {tool} is advertised by default"
            );
            let refused = client.assert_tool_error(tool, json!({}), "toolset_not_enabled");
            assert_eq!(refused["toolset"], toolset, "{case} {tool}: {refused}");
            assert_eq!(
                refused["enable"]["flag"],
                format!("--toolset {toolset}"),
                "{case} {tool}: {refused}"
            );
        }
    }

    // `orbit tool run` reaches a toolset's tools without enabling it.
    let listed = stdout_json(&workspace.tool_ok("orbit.notice.list", json!({})));
    assert!(
        listed["notices"].is_array(),
        "tool run notice list: {listed}"
    );

    // (case, host config, argv, env, toolsets that must be listed). A managed
    // run's dispatch stamp overrides the configured host selection.
    let all = ["experiments", "analytics", "decision-channel", "notice"];
    let flag = [
        "--operator",
        "--toolset",
        "experiments,analytics,decision-channel,notice",
    ];
    let stamp = [("ORBIT_ACTIVITY_MCP_TOOLSETS", "notice")];
    let (op, op_all) = (["--operator"], ["--operator", "--toolset", "all"]);
    type Case<'a> = (
        &'a str,
        Option<&'a str>,
        &'a [&'a str],
        &'a [(&'a str, &'a str)],
        &'a [&'a str],
    );
    let cases: [Case; 5] = [
        ("--toolset list", None, &flag, &[], &all),
        ("--toolset all", None, &op_all, &[], &all),
        ("config notice", Some("notice"), &op, &[], &["notice"]),
        (
            "config experiments",
            Some("experiments"),
            &op,
            &[],
            &["experiments"],
        ),
        ("stamp over config", None, &op, &stamp, &["notice"]),
    ];
    for (case, config, args, env, expected) in cases {
        if let Some(toolset) = config {
            set_host_toolsets(&workspace, &[toolset]);
        }
        let names = workspace.serve_with_args_and_env(args, env).advertised();
        for (tool, toolset) in OPT_IN {
            assert_eq!(
                names.contains(tool),
                expected.contains(&toolset),
                "{case}: {tool} listing must match the enabled toolsets {expected:?}"
            );
        }
    }
}

#[test]
fn agent_task_deletion_is_denied_through_every_dispatch_path() {
    if crate::isolated_test::run_in_child_with_env(
        "mcp_roundtrip::agent_task_deletion_is_denied_through_every_dispatch_path",
        &[("ORBIT_AGENT_MODEL", "codex")],
    ) {
        return;
    }

    use orbit_core::adapter::command::ToolEntryPoint;

    use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};

    let runtime = orbit_core::composition::in_memory().expect("isolated runtime");
    let task = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.add",
        json!({
            "workspace": "fixture", "title": "Deletion guard", "description": "Keep history",
            "complexity": "low", "model": "codex",
        }),
    )
    .expect("seed a disposable task");
    let task_id = task["id"].as_str().expect("created task id");
    let input = json!({"id": task_id, "force": true});
    let delete = "orbit.task.delete";
    let as_human =
        orbit_core::adapter::tool_execution::run_tool_as_human(&runtime, delete, input.clone());
    for (path, result) in [
        (
            "runtime",
            orbit_core::adapter::tool_execution::run_tool(&runtime, delete, input.clone()),
        ),
        ("human", as_human),
    ] {
        assert!(
            matches!(result, Err(orbit_common::OrbitError::CapabilityDenied(_))),
            "agent deletion must be capability-denied through {path}: {result:?}"
        );
        assert!(
            task::get_task(runtime.stored(), task_id).is_ok(),
            "{path} deleted the task"
        );
    }
    for entry in [ToolEntryPoint::Cli, ToolEntryPoint::Mcp] {
        for transport in [McpTransport::Local, McpTransport::SshMcp] {
            let result =
                orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
                    &runtime,
                    "orbit.task.delete",
                    input.clone(),
                    None,
                    Some("codex".into()),
                    entry,
                    ToolSessionContext {
                        effective_capabilities: BTreeSet::from([McpCapability::Agent]),
                        transport: Some(transport),
                        caller_machine_id: Some("agent-origin".into()),
                        ..ToolSessionContext::default()
                    },
                );
            let path = format!("{entry:?}/{transport:?}");
            assert!(result.is_err(), "agent deletion reached {path}: {result:?}");
            assert!(
                task::get_task(runtime.stored(), task_id).is_ok(),
                "{path} deleted the task"
            );
        }
    }
    // Positive control: the same handler really deletes when an operator authorizes it.
    {
        // The child declares an agent; the override is a person's act, so the
        // control runs as a plain operator shell with that declaration removed.
        let _operator =
            test_env::scoped([("ORBIT_OPERATOR", Some("1")), ("ORBIT_AGENT_MODEL", None)]);
        // The runtime resolves the caller from the Env it is built with.
        orbit_core::adapter::tool_execution::run_tool(
            &orbit_core::test_support::with_runtime_env(
                runtime.clone(),
                orbit_common::Env::capture(),
            ),
            "orbit.task.delete",
            input,
        )
        .expect("operator reaches task deletion");
        assert!(
            task::get_task(runtime.stored(), task_id).is_err(),
            "operator deletion must persist"
        );
    }
    // Ordinary agent MCP discovery hides deletion, but guessed names must also fail.
    let workspace = McpWorkspace::init();
    let real_task_id = author_task(&workspace, "MCP deletion guard");
    for args in [vec![], vec!["--remote-caller-machine-id", "hm_agent"]] {
        let mut client = workspace.serve_with_args(&args);
        for name in ["orbit_task_delete", "orbit.task.delete"] {
            let guessed = json!({"id": real_task_id, "force": true});
            client.assert_tool_error(name, guessed, "tool_not_found");
            let shown = client.show_task(&real_task_id);
            assert_eq!(shown["id"], real_task_id, "MCP deletion destroyed the task");
        }
    }
}

#[test]
fn attention_reserved_input_is_hidden_on_default_and_all_toolsets() {
    let workspace = McpWorkspace::init();
    for args in [&[][..], &["--toolset", "all"][..]] {
        let mut client = workspace.serve_with_args(args);
        let tools = client.listed_tools();
        let attention = tools
            .iter()
            .find(|tool| tool["name"] == "orbit_attention")
            .expect("attention listed");
        assert!(
            attention["inputSchema"]["properties"]
                .get("candidate_read")
                .is_none()
        );
        assert!(
            attention["inputSchema"]["properties"]
                .get("wait_grant")
                .is_some()
        );
        let refusal = client.assert_tool_error(
            "orbit_attention",
            json!({"candidate_read": true}),
            "candidate_read_not_permitted",
        );
        assert!(
            refusal.to_string().contains("Omit candidate_read"),
            "{refusal}"
        );
    }
}

#[test]
fn mcp_serve_tools_list_matches_production_snapshot() {
    let (_workspace, mut client) = McpWorkspace::served();

    let response = client.tools_list();
    let tools = response["result"]["tools"].clone();

    let names = tool_names(&response);
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "tools/list must be name-sorted");
    for expected in ["orbit_friction", "orbit_task_show"] {
        assert!(names.contains(&expected), "missing {expected}: {names:?}");
    }

    // The bound-session snapshot includes names and schemas; changes are
    // breaking per RELEASING.md. Unbound wording is checked separately.
    let snapshot_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SNAPSHOT_RELATIVE_PATH);
    if std::env::var("ORBIT_MCP_UPDATE_SNAPSHOT").as_deref() == Ok("1") {
        std::fs::create_dir_all(snapshot_path.parent().expect("snapshot dir"))
            .expect("create snapshot dir");
        let mut serialized = serde_json::to_string_pretty(&tools).expect("serialize snapshot");
        serialized.push('\n');
        std::fs::write(&snapshot_path, serialized).expect("write snapshot");
        return;
    }
    let expected: Value = serde_json::from_str(
        &std::fs::read_to_string(&snapshot_path).unwrap_or_else(|err| {
            panic!(
                "cannot read {} ({err}); regenerate it with \
                 `ORBIT_MCP_UPDATE_SNAPSHOT=1 cargo test -p orbit-cli --test mcp mcp_roundtrip::`",
                snapshot_path.display()
            )
        }),
    )
    .expect("parse snapshot JSON");
    assert_eq!(
        tools, expected,
        "tools/list drifted from {SNAPSHOT_RELATIVE_PATH}. MCP tool schema changes are \
         BREAKING (see RELEASING.md). If the change is intentional, regenerate the snapshot \
         with `ORBIT_MCP_UPDATE_SNAPSHOT=1 cargo test -p orbit-cli --test mcp mcp_roundtrip::` and \
         call the release breaking."
    );
    // The snapshot pins the text; this pins the guidance an agent needs before it
    // calls artifact get: the bytes come back inline, and the CLI save route names
    // `orbit task artifact get --out`.
    let artifact = tools_array(&response)
        .iter()
        .find(|tool| tool["name"] == "orbit_task_artifact")
        .expect("orbit_task_artifact is advertised");
    let description = artifact["description"]
        .as_str()
        .expect("artifact description");
    assert!(
        description.contains("`get` returns bytes inline")
            && description.contains("orbit task artifact get")
            && description.contains("--out"),
        "advertised artifact guidance lost the inline or --out route: {description}"
    );
}

/// The control-center resource tells the Jobs view which calls this session
/// serves. `orbit_run` is advertised when any action is served, so a
/// dispatch-only session lists it with `resume` but not the `list` catalog
/// read; the panel must see that read as withheld. Adding `runs` serves it,
/// and the Run job write stays gated by `pipelines`.
#[test]
fn control_center_withholds_the_jobs_catalog_read_without_the_runs_toolset() {
    let workspace = McpWorkspace::init();
    let session_tools = |client: &mut McpClient| -> Value {
        let resource = client.request(
            "resources/read",
            json!({"uri":"ui://orbit/control-center/v1/index.html"}),
        );
        let html = resource["result"]["contents"][0]["text"]
            .as_str()
            .expect("control-center html")
            .to_string();
        let open = "<script type=\"application/json\" id=\"orbit-session-tools\">";
        let start = html.find(open).expect("session tools block") + open.len();
        let end = html[start..].find("</script>").expect("block end") + start;
        serde_json::from_str(&html[start..end]).expect("session tools JSON")
    };

    let mut dispatch_only =
        workspace.serve_with_args(&["--operator", "--role", "agent", "--toolset", "dispatch,ui"]);
    let names = tool_names(&dispatch_only.tools_list())
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert!(names.iter().any(|name| name == "orbit_run"), "{names:?}");
    let tools = session_tools(&mut dispatch_only);
    assert_eq!(tools["orbit_run:list"], false, "{tools}");
    assert_eq!(tools["orbit_pipeline_invoke"], false, "{tools}");

    let mut with_runs = workspace.serve_with_args(&[
        "--operator",
        "--role",
        "agent",
        "--toolset",
        "dispatch,runs,ui",
    ]);
    let tools = session_tools(&mut with_runs);
    assert_eq!(tools["orbit_run:list"], true, "{tools}");
    assert_eq!(tools["orbit_pipeline_invoke"], false, "{tools}");
}

/// A managed caller can leave `ORBIT_ACTIVITY_MCP_TOOLSETS` on the test
/// process after the pre-`main` scrub. The default `tools/list` fixture must
/// still match the committed snapshot, including the bytes the snapshot-update
/// path writes from that response. The deliberate opt-in, which sets the stamp
/// on the child after the fixture scrub, is
/// `opt_in_toolsets_are_withheld_by_default_and_restored_by_flag_or_config`.
#[test]
fn ambient_activity_mcp_toolset_does_not_change_default_tools_list() {
    let snapshot_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SNAPSHOT_RELATIVE_PATH);
    let original = std::fs::read(&snapshot_path).expect("read tools/list snapshot");
    // The startup scrub has already run. Reintroduce the stamp here, the way
    // a managed parent still has it when this test spawns `orbit`.
    let _stamp = test_env::scoped([(
        orbit_common::security::child_env::ACTIVITY_MCP_TOOLSETS_ENV,
        Some("notice"),
    )]);

    let (_workspace, mut client) = McpWorkspace::served();
    let response = client.tools_list();
    let names = tool_names(&response);
    assert!(
        !names.contains(&"orbit_notice_post"),
        "ambient ORBIT_ACTIVITY_MCP_TOOLSETS must not advertise orbit_notice_post: {names:?}"
    );
    let tools = &response["result"]["tools"];
    let expected: Value = serde_json::from_slice(&original).expect("parse tools/list snapshot");
    assert_eq!(
        tools, &expected,
        "ambient toolset stamp changed the default tools/list schemas"
    );

    // Same serialization `mcp_serve_tools_list_matches_production_snapshot`
    // writes when `ORBIT_MCP_UPDATE_SNAPSHOT=1`.
    let mut serialized = serde_json::to_string_pretty(tools).expect("serialize tools/list");
    serialized.push('\n');
    assert_eq!(
        serialized.as_bytes(),
        original.as_slice(),
        "snapshot update would rewrite the committed tools/list"
    );
}

#[test]
fn mcp_repeated_field_metadata_stays_within_context_budget() {
    let (_workspace, mut client) = McpWorkspace::served();
    let listed = client.tools_list();
    let mut workspace_bytes = 0;
    let mut model_bytes = 0;
    for tool in tools_array(&listed) {
        let properties = &tool["inputSchema"]["properties"];
        let workspace_description_bytes = properties["workspace"]["description"]
            .as_str()
            .map_or(0, str::len);
        assert!(
            workspace_description_bytes <= 120,
            "ORB-21943: each workspace field must stay concise, got {workspace_description_bytes} bytes for {}",
            tool["name"]
        );
        workspace_bytes += workspace_description_bytes;
        if matches!(
            tool["name"].as_str(),
            Some("orbit_attention" | "orbit_decision")
        ) {
            let description_bytes = tool["description"]
                .as_str()
                .expect("tool description")
                .len();
            assert!(
                description_bytes <= 300,
                "ORB-21943: long tool policy belongs in installed references, got {description_bytes} bytes for {}",
                tool["name"]
            );
        }
        for keyword in ["description", "pattern"] {
            model_bytes += properties["model"][keyword].as_str().map_or(0, str::len);
        }
    }
    assert!(
        workspace_bytes <= 4_434,
        "ORB-21943: repeated workspace metadata must use at most half the observed 8,868 bytes, got {workspace_bytes}"
    );
    assert_eq!(
        model_bytes, 0,
        "no MCP tool schema advertises a model property, got {model_bytes} description/pattern bytes"
    );
}

/// Operator `tools/list` measured as Python `json.dumps` of each tool object.
///
/// The length is `len(json.dumps(tool))` with default separators, matching the
/// federated `--operator` pipe. A regression that puts rule prose back on the
/// wire fails here.
#[test]
fn operator_tools_list_stays_within_byte_budget() {
    // ORB-24434 requires the guarded request_id description to name its
    // modes' fields; that minimal wording measured 4532 (ORB-24608). The
    // resident `archive_superseded` evidence field brought it to 4685. The
    // ORB-40578 `note` description, which names its status requirement and the
    // `comment` alternative, brought it to 4749. ORB-40410 restores what an
    // agent needs from the schema alone (`context_files` replaces the whole
    // list, `request_id` is optional for an ordinary update, and `repilot`,
    // `accept_shortfall` and `delivery_pr` say what they set); that brought it
    // to 5044, so the budget rises by 300 to leave room for the wording.
    const TASK_UPDATE_BUDGET: usize = 5_100;
    const TASK_ADD_BUDGET: usize = 3_500;
    const TASK_LIST_BUDGET: usize = 2_500;
    const OPERATOR_LIST_BUDGET: usize = 50_000;

    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--operator", "--mode", "federated"]);
    let tools = client.listed_tools();
    let mut sizes = Vec::new();
    for tool in &tools {
        let name = tool["name"].as_str().unwrap_or("").to_string();
        let size = python_json_dumps(tool).len();
        sizes.push((name, size));
    }
    sizes.sort_by_key(|left| std::cmp::Reverse(left.1));
    let total: usize = sizes.iter().map(|(_, size)| size).sum();
    let size_of = |name: &str| {
        sizes
            .iter()
            .find(|(tool, _)| tool == name)
            .map(|(_, size)| *size)
    };
    for (name, budget) in [
        ("orbit_task_update", TASK_UPDATE_BUDGET),
        ("orbit_task_add", TASK_ADD_BUDGET),
        ("orbit_task_list", TASK_LIST_BUDGET),
    ] {
        let size = size_of(name).unwrap_or_else(|| panic!("{name} is advertised"));
        assert!(size <= budget, "{name} is {size} chars; budget is {budget}");
    }
    assert!(
        total <= OPERATOR_LIST_BUDGET,
        "operator tools/list is {total} chars across {} tools; budget is {OPERATOR_LIST_BUDGET}; largest: {sizes:?}",
        tools.len()
    );
}

/// Bound the serialized tools/list response and per-field descriptions across
/// discovery profiles, and check experiment `primary_metric` enum + refusal.
#[test]
fn role_tools_list_descriptions_and_byte_budgets() {
    const MAX_ADVERTISED_FIELD_DESCRIPTION_CHARS: usize = 200;

    let workspace = McpWorkspace::init();
    for (name, args, budget) in [
        ("default", &[][..], None),
        ("agent", &["--role", "agent"][..], Some(32_000)),
        ("manager", &["--role", "manager"][..], Some(29_000)),
        ("resident", &["--role", "resident"][..], None),
        ("operator", &["--operator"][..], None),
        (
            "all operator",
            &["--toolset", "all", "--operator"][..],
            Some(80_000),
        ),
    ] {
        let mut client = workspace.serve_with_args(args);
        let response = client.tools_list();
        if let Some(budget) = budget {
            let size = serde_json::to_vec(&response)
                .expect("serialize response")
                .len();
            assert!(size <= budget, "{name}: {size} > {budget}");
        }
        for tool in response["result"]["tools"].as_array().expect("tools") {
            if let Some(properties) = tool["inputSchema"]["properties"].as_object() {
                for (field, property) in properties {
                    if let Some(description) = property["description"].as_str() {
                        assert!(
                            !description.starts_with("See "),
                            "{name}: {}.{field}: {description}",
                            tool["name"]
                        );
                        if field != "workspace" {
                            let chars = description.chars().count();
                            assert!(
                                chars <= MAX_ADVERTISED_FIELD_DESCRIPTION_CHARS,
                                "{name}: {}.{field} is {chars} chars (> {MAX_ADVERTISED_FIELD_DESCRIPTION_CHARS}): {description}",
                                tool["name"]
                            );
                        }
                    }
                }
            }
        }
        if name == "all operator" {
            let step_local: BTreeSet<&str> =
                orbit_core::app::experiment::step_local_metric_names().collect();
            let expected_metrics: Vec<Value> =
                orbit_core::app::experiment::experiment_metric_names()
                    .filter(|metric| !step_local.contains(metric))
                    .map(|metric| json!(metric))
                    .collect();
            let tools = response["result"]["tools"].as_array().expect("tools");
            for tool_name in ["orbit_experiment_create", "orbit_experiment_update"] {
                let tool = find_tool(tools, tool_name);
                assert_eq!(
                    tool["inputSchema"]["properties"]["primary_metric"]["enum"],
                    Value::Array(expected_metrics.clone()),
                    "{tool_name}.primary_metric enum must match whole-task experiment metrics"
                );
            }
            let create_bad = client.assert_tool_error(
                "orbit_experiment_create",
                json!({ "name": "bad-metric", "primary_metric": "not_a_metric" }),
                "invalid_input",
            );
            assert!(
                create_bad["message"]
                    .as_str()
                    .is_some_and(|msg| msg.contains("unknown metric `not_a_metric`")),
                "{create_bad}"
            );
            client.call_tool_ok(
                "orbit_experiment_create",
                json!({ "name": "enum-check", "primary_metric": "total_tokens" }),
            );
            let update_bad = client.assert_tool_error(
                "orbit_experiment_update",
                json!({ "id": "enum-check", "primary_metric": "not_a_metric" }),
                "invalid_input",
            );
            assert!(
                update_bad["message"]
                    .as_str()
                    .is_some_and(|msg| msg.contains("unknown metric `not_a_metric`")),
                "{update_bad}"
            );
            let update_step_local = client.assert_tool_error(
                "orbit_experiment_update",
                json!({ "id": "enum-check", "primary_metric": "implement_duration" }),
                "invalid_input",
            );
            assert!(
                update_step_local["message"]
                    .as_str()
                    .is_some_and(|msg| msg.contains("step-local")),
                "{update_step_local}"
            );
        }
    }
}

/// `orbit_task_add` takes `dependencies` in the creation write and validates
/// them as `orbit_task_update` does: a blank id is refused, an id this
/// workspace cannot read is stored with a warning, and a new task has no id
/// yet, so it cannot close a cycle.
#[test]
fn task_add_accepts_dependencies_in_the_creation_write() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve();
    let first_id = client.add_task("Prerequisite", "Disposable prerequisite");
    let codex = |dependencies: Value| json!({ "model": "codex", "dependencies": dependencies });

    let added = client.add_task_with("Dependent", codex(json!([first_id])));
    let shown = client.show_task(&id_of(&added));
    assert_eq!(shown["dependencies"], json!([first_id]));

    let refused_blank = client.add_task_err("Blank", codex(json!([" "])));
    assert!(
        refused_blank
            .to_string()
            .contains("entries must not be empty"),
        "{refused_blank}"
    );

    // An unreadable id is stored with the same warning on create and update.
    let unknown = client.add_task_with("Unknown", codex(json!(["ORB-99999"])));
    let updated = client.update_task(&id_of(&added), codex(json!(["ORB-99999"])));
    for warned in [unknown, updated] {
        let text = warned.to_string();
        assert!(
            text.contains("dependency task 'ORB-99999' was not found"),
            "{text}"
        );
    }

    let mut guarded = codex(json!([first_id]));
    guarded["request_id"] = json!("deps-guarded-1");
    guarded["workspace"] = json!(utf8(&workspace.work));
    let guarded = client.add_task_err("Guarded", guarded);
    assert!(guarded.to_string().contains("dependencies"), "{guarded}");
}

/// ORB-23869: no advertised description is cut mid-clause, and the value
/// lists a shortened description drops are carried whole by a schema `enum`.
#[test]
fn advertised_descriptions_are_complete_and_value_lists_move_to_enums() {
    const DANGLING: &[&str] = &[
        "a", "an", "the", "and", "or", "but", "nor", "by", "with", "without", "for", "to", "of",
        "in", "on", "at", "from", "as", "per", "via", "over", "under", "into", "between",
        "through", "before", "after", "about",
    ];
    let mut violations = Vec::new();
    let mut ends_complete = |owner: &str, description: &str| {
        let last = description
            .trim()
            .rsplit(|ch: char| ch.is_whitespace())
            .next()
            .unwrap_or("")
            .trim_matches(|ch: char| "`\"'().,;:".contains(ch))
            .to_ascii_lowercase();
        if DANGLING.contains(&last.as_str()) {
            violations.push(format!("{owner} ends in {last:?}: {description}"));
        }
    };

    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--toolset", "all"]);
    let tools = client.listed_tools();
    for tool in &tools {
        let name = tool["name"].as_str().unwrap_or("");
        if let Some(description) = tool["description"].as_str() {
            ends_complete(name, description);
        }
        if let Some(properties) = tool["inputSchema"]["properties"].as_object() {
            for (field, property) in properties {
                if let Some(description) = property["description"].as_str() {
                    ends_complete(&format!("{name}.{field}"), description);
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "descriptions ending mid-clause:\n{}",
        violations.join("\n")
    );

    // (tool, field, expected values): each set is advertised as an `enum`,
    // on the property itself or on its array items.
    let resident_rights = ResidentRight::ALL.map(ResidentRight::as_str);
    let priority: &[&str] = &["low", "medium", "high", "critical"];
    let complexity: &[&str] = &["low", "medium", "hard", "xhard"];
    let kind: &[&str] = &["feature", "bug", "refactor", "chore"];
    let origin: &[&str] = &["operator_request", "orchestrator_initiative", "automation"];
    let mut statuses = vec![
        "proposed",
        "backlog",
        "someday",
        "in-progress",
        "review",
        "done",
    ];
    statuses.extend(["blocked", "archived", "rejected"]);
    let mut list_statuses = statuses.clone();
    let someday = list_statuses.remove(2);
    list_statuses.push(someday);
    let windows = "1h 24h 7d 30d 90d all last50 last200 last500 last1000";
    let windows = argv(windows);
    let mut enum_cases: Vec<(&str, &str, &[&str])> = Vec::new();
    for tool in ["orbit_task_add", "orbit_task_update"] {
        enum_cases.extend([
            (tool, "priority", priority),
            (tool, "complexity", complexity),
        ]);
        enum_cases.extend([(tool, "type", kind), (tool, "origin", origin)]);
    }
    enum_cases.extend([
        ("orbit_task_update", "status", &statuses[..]),
        ("orbit_task_list", "status", &list_statuses[..]),
        ("orbit_task_list", "type", kind),
        ("orbit_task_list", "origin", origin),
        ("orbit_task_list", "runs_on", &["linux", "macos", "windows"]),
        ("orbit_task_list", "priority", priority),
        (
            "orbit_agents_scorecard",
            "role",
            &["implementers", "reviewers", "pilots"],
        ),
        ("orbit_agents_scorecard", "window", &windows),
        (
            "orbit_agents_ci_failures",
            "class",
            &["code", "flaky", "infrastructure", "unknown"],
        ),
        ("orbit_task_eligible", "status", &["backlog", "proposed"]),
        ("orbit_resident_grant", "add", &resident_rights),
        ("orbit_resident_grant", "remove", &resident_rights),
    ]);
    for (tool_name, field, expected) in &enum_cases {
        let tool = find_tool(&tools, tool_name);
        let property = &tool["inputSchema"]["properties"][field];
        let advertised = property["enum"]
            .as_array()
            .or_else(|| property["items"]["enum"].as_array())
            .unwrap_or_else(|| panic!("{tool_name}.{field} advertises no enum: {property}"));
        let advertised: Vec<&str> = advertised.iter().filter_map(Value::as_str).collect();
        assert_eq!(
            advertised, *expected,
            "{tool_name}.{field} enum must list every valid value"
        );
    }

    // A shortened tool description keeps its docs pointer.
    let attention = find_tool(&tools, "orbit_attention");
    let description = attention["description"].as_str().unwrap_or("");
    assert!(
        description.contains("references/attention-reading.md"),
        "orbit_attention lost its docs pointer: {description}"
    );
}

/// Python `json.dumps` default encoding: spaces after separators, ASCII escapes.
fn python_json_dumps(value: &Value) -> String {
    let mut out = String::new();
    write_python_json(value, &mut out);
    out
}

fn write_python_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(text) => write_python_json_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_python_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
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
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                let code = control as u32;
                out.push_str(&format!("\\u{code:04x}"));
            }
            non_bmp if (non_bmp as u32) > 0xFFFF => {
                let shifted = (non_bmp as u32) - 0x10000;
                let high = 0xD800 + (shifted >> 10);
                let low = 0xDC00 + (shifted & 0x3FF);
                out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
            }
            non_ascii if !non_ascii.is_ascii() => {
                out.push_str(&format!("\\u{code:04x}", code = non_ascii as u32));
            }
            ascii => out.push(ascii),
        }
    }
    out.push('"');
}

/// Whether a JSON schema advertises `model` as an input property or names it
/// in a `propertyNames` enum.
fn schema_advertises_model(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(schema_advertises_model),
        Value::Object(map) => {
            if map
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|properties| properties.contains_key("model"))
            {
                return true;
            }
            if map
                .get("propertyNames")
                .and_then(|names| names.get("enum"))
                .and_then(Value::as_array)
                .is_some_and(|items| items.iter().any(|item| item.as_str() == Some("model")))
            {
                return true;
            }
            map.values().any(schema_advertises_model)
        }
        _ => false,
    }
}

/// No MCP tool schema exposes `model`. Provenance is the managed session crew,
/// and initialize `clientInfo` is recorded only as the audit actor.
#[test]
fn mcp_schemas_omit_model_and_session_records_provenance() {
    let (workspace, mut client) = McpWorkspace::served();
    let listed = client.tools_list();
    for tool in tools_array(&listed) {
        let name = tool["name"].as_str().unwrap_or("?");
        assert!(
            !schema_advertises_model(&tool["inputSchema"]),
            "{name} must not advertise a model property: {}",
            tool["inputSchema"]
        );
    }
    let tools = tools_array(&listed);
    for (name, field) in [
        ("orbit_task_list", "agent"),
        ("orbit_task_add", "context"),
        ("orbit_task_update", "context"),
    ] {
        assert!(
            find_tool(tools, name)["inputSchema"]["properties"]
                .get(field)
                .is_none(),
            "{name} must not advertise `{field}`"
        );
    }

    let agent = client.call_tool_err("orbit_task_list", json!({ "agent": "codex" }));
    assert_message_parts(
        &agent,
        &[
            "orbit_task_list no longer accepts `agent`",
            "attribution comes from the session",
        ],
    );
    let liar = json!({ "model": "gpt-liar" });
    let added = client.add_task_err("Alias refused", json!({ "context": "file:README.md" }));
    assert_message_parts(&added, &["unknown field 'context'", "context_files"]);
    let created = client.add_task_with("Unattributed MCP create", liar.clone());
    let created_id = id_of(&created);
    assert_ne!(
        created["created_by"].as_str(),
        Some("orbit-mcp-roundtrip-test"),
        "clientInfo must not become created_by: {created}"
    );
    let context = client.call_tool_err(
        "orbit_task_update",
        json!({ "id": created_id, "context": "file:README.md" }),
    );
    assert_message_parts(&context, &["unknown field 'context'", "context_files"]);
    drop(client);

    // The newest `orbit.task.add` audit row whose session model is `model`.
    let task_add_row = |model: &str| {
        let rows = audit_rows(&workspace, &["--tool", "orbit.task.add"]);
        let found = rows.as_array().and_then(|all| {
            all.iter()
                .find(|row| row["session_model"] == model)
                .cloned()
        });
        found.unwrap_or_else(|| panic!("no task add audit row for {model}: {rows}"))
    };
    let rows = audit_rows(&workspace, &["--tool", "orbit.task.add"]);
    let adds = rows.as_array().expect("task add audit rows");
    assert!(!adds.is_empty(), "task add must leave an audit row");
    for row in adds {
        assert_eq!(
            row["self_reported_actor"], "orbit-mcp-roundtrip-test",
            "initialize clientInfo is the audit actor: {row}"
        );
        assert_eq!(
            row["role"], "unverified",
            "unmanaged MCP stays unverified: {row}"
        );
        assert_eq!(
            row["session_model"], "orbit-mcp-roundtrip-test",
            "unmanaged MCP records clientInfo, ignoring a tool-input model: {row}"
        );
    }

    let mut managed = workspace.serve_with_args_and_env(
        &[],
        &[
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_RUN_ID", "jrun-session-provenance"),
            ("ORBIT_AGENT_NAME", "codex"),
            ("ORBIT_AGENT_MODEL", "gpt-6-sol"),
            ("ORBIT_TASK_ACTOR_KIND", "agent"),
            ("ORBIT_ACTIVITY_TOOLS", "orbit.task.add"),
        ],
    );
    let attributed = managed.add_task_with("Session crew provenance", liar.clone());
    assert_eq!(attributed["created_by"], "codex");
    assert_eq!(attributed["created_by_model"], "gpt-6-sol");
    drop(managed);
    let managed_row = task_add_row("gpt-6-sol");
    assert_ne!(
        managed_row["role"], "unverified",
        "a managed worker keeps its crew role: {managed_row}"
    );

    let config_path = workspace.home.join(".orbit/config.toml");
    let baseline = std::fs::read_to_string(&config_path).expect("read the seeded config");
    std::fs::write(
        &config_path,
        format!(
            "{baseline}\n[crews.session-orch]\nprovider = \"codex\"\nmodel = \"gpt-orch-session\"\n"
        ),
    )
    .expect("define the orchestrator crew");
    let mut orchestrated = workspace.serve_with_args(&["--orchestrator", "session-orch"]);
    orchestrated.add_task_with("Orchestrator session model", liar);
    drop(orchestrated);
    let orchestrated_row = task_add_row("gpt-orch-session");
    assert_eq!(
        orchestrated_row["role"], "unverified",
        "an orchestrator crew model must not become the role: {orchestrated_row}"
    );
    assert_eq!(
        orchestrated_row["self_reported_actor"], "orbit-mcp-roundtrip-test",
        "{orchestrated_row}"
    );
}

#[test]
fn mcp_task_list_fields_cli_example_runs_with_canonical_tool_name() {
    let (workspace, mut client, task_id) = McpWorkspace::with_task("CLI example probe");
    let listed = client.tools_list();
    let fields_description = find_tool(tools_array(&listed), "orbit_task_list")["inputSchema"]["properties"]["fields"]["description"]
        .as_str()
        .expect("task-list fields description");

    assert!(
        fields_description.contains("fetch one task with `orbit_task_show`"),
        "prose cross-references must keep using the advertised callable MCP name: {fields_description}"
    );
    let cli_tool = fields_description
        .split("orbit tool run ")
        .nth(1)
        .and_then(|example| example.split('`').next())
        .expect("task-list fields description includes an orbit tool run example");

    let cli_input = json!({ "limit": 1, "model": "codex" }).to_string();
    let cli_output = workspace.run(&["tool", "run", cli_tool, "--input", &cli_input]);
    assert!(
        cli_output.status.success(),
        "running the command advertised by MCP must succeed; status: {}, stderr: {}",
        cli_output.status,
        stderr(&cli_output)
    );
    assert_eq!(
        cli_tool, "orbit.task.list",
        "a runnable CLI example must retain the canonical dotted tool name"
    );

    let task_list = stdout_json(&cli_output);
    assert!(
        task_list["tasks"]
            .as_array()
            .is_some_and(|tasks| { tasks.iter().any(|task| task["id"] == task_id) }),
        "the advertised CLI example must return the documented task-list envelope: {task_list}"
    );
}

fn mcp_server_hides_uncallable_governed_tools_but_preserves_direct_call_denials() {
    use orbit_common::governance::authorization::governed_tool;
    use orbit_types::tool::{McpCapability, mcp_advertised_tool_name, tool_family};

    let workspace = McpWorkspace::init();
    // Every canonical definition, opt-in toolsets included, for each session.
    set_host_toolsets(&workspace, &["all"]);
    let mut client = workspace.serve();
    let mut operator = workspace.serve_with_args(&["--operator"]);
    let operator_list = operator.tools_list();
    let operator_names = tool_names(&operator_list);
    let response = client.tools_list();
    let names = tool_names(&response);

    let run_bound = run_bound_tool_names();
    for definition in orbit_mcp::canonical_mcp_tool_definitions().expect("canonical definitions") {
        let canonical = definition.schema.name.as_str();
        let name = mcp_advertised_tool_name(canonical);
        // A run-bound tool is served only to a managed run whose dispatch
        // stamp names it, never to an operator or agent session.
        if run_bound.contains(canonical) {
            assert!(
                !operator_names.contains(&name.as_str()) && !names.contains(&name.as_str()),
                "run-bound {name} must not be listed"
            );
            continue;
        }
        assert!(
            operator_names.contains(&name.as_str()),
            "operator missing {name}"
        );
        let agent_denied = |operation: &str| {
            governed_tool(operation)
                .is_some_and(|operation| !operation.allowed.contains(&McpCapability::Agent))
        };
        // A family is hidden only when an agent can call none of its actions.
        let family = tool_family(canonical);
        let uncallable = family.map_or_else(
            || agent_denied(canonical),
            |family| {
                family
                    .actions
                    .iter()
                    .all(|entry| agent_denied(entry.operation))
            },
        );
        assert_eq!(
            names.contains(&name.as_str()),
            !uncallable,
            "agent advertisement for {name} must reflect its capability"
        );
        if uncallable {
            let mut input = json!({"workspace": "ws_mcp-roundtrip"});
            if let Some(family) = family {
                input["action"] = json!(family.actions[0].action);
            }
            client.assert_tool_error(&name, input, "capability_denied");
        }
    }
    // Filtering must also hold when the adapter serves its cached list, and
    // when no workspace has been bound to the session.
    assert_eq!(client.tools_list()["result"], response["result"]);
    let mut unbound = serve_mcp_from(
        &workspace.home,
        &workspace.home,
        McpClient::initialize_params("unbound-agent-advertisement", None),
    );
    let unbound_list = unbound.tools_list();
    assert_eq!(tool_names(&unbound_list), names);

    let marker = workspace.work.join("command-exec-must-not-run");
    client.assert_tool_error(
        "orbit_command_exec",
        json!({ "argv": ["touch", utf8(&marker)], "working_directory": workspace.work, }),
        "capability_denied",
    );
    assert!(!marker.exists(), "denied command reached domain execution");
}

/// Index of `step_id` in a shipped job, read from the job asset itself so the
/// fixture checkpoints the step the host would.
fn shipped_step_index(job_id: &str, step_id: &str) -> u32 {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../orbit-core/assets/jobs")
        .join(format!("{job_id}.yaml"));
    let job: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&path).expect("read shipped job"))
            .expect("parse shipped job");
    job["spec"]["steps"]
        .as_sequence()
        .expect("job steps")
        .iter()
        .position(|step| step["id"].as_str() == Some(step_id))
        .and_then(|index| u32::try_from(index).ok())
        .unwrap_or_else(|| panic!("{job_id} has step {step_id}"))
}

/// [ORB-13744] An ordinary, non-operator MCP session reads the bounded delivery
/// observation of a PR run — host commit and merge checkpoints only — while
/// the full run view stays operator-only. The call is audited, and nothing the
/// run was submitted with reaches the wire.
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
    use orbit_types::workflow::{JobRunState, JobRunStep, JobTargetType, PipelineState};

    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--toolset", "runs"]);
    let task_id = client.add_task("Deliver over MCP", "Observed through the delivery read.");
    let foreign_task_id = client.add_task("Task outside delivery run", "Not submitted with it.");
    assert_ne!(foreign_task_id, task_id);

    // The run row and its checkpoints, written against the fixture's own
    // disposable roots exactly as the host's pipeline worker leaves them.
    let runtime = orbit_core::composition::from_roots(
        &workspace.home.join(".orbit"),
        &workspace.work.join(".orbit"),
    )
    .expect("fixture runtime");
    let workspace_id = runtime.base().workspace_id().expect("workspace identity");
    workspace
        .store()
        .execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, input_json,
                 scheduled_at, started_at, finished_at, duration_ms, created_at)
             VALUES (?1, ?2, 'task_pr_pipeline', 1, 'success', ?3,
                 '2026-10-03T01:00:00+00:00', '2026-10-03T01:00:01+00:00',
                 '2026-10-03T01:30:00+00:00', 1799000, '2026-10-03T01:00:00+00:00')",
            rusqlite::params![
                RUN_ID,
                workspace_id,
                json!({ "task_ids": [task_id], "prompt": SECRET }).to_string(),
            ],
        )
        .expect("seed delivery run");
    let mut state = PipelineState::new(RUN_ID.into(), "task_pr_pipeline".into(), json!({}));
    for (step_id, output) in [
        (
            "commit",
            json!({
                "phase": "commit", "decision": "performed", "committed": true,
                "commit_sha": HEAD, "base_sha": BASE, "job_run_id": RUN_ID,
                "task_id": task_id,
            }),
        ),
        (
            "complete_pr",
            json!({
                "phase": "complete",
                "merge": {
                    "merged": true, "pr_number": "4242", "landed_commit": LANDED,
                    "delivery_evidence": { "token": SECRET },
                },
            }),
        ),
    ] {
        let index = shipped_step_index("task_pr_pipeline", step_id);
        state.record_step(index, JobRunState::Success, Some(output.clone()), None);
        state.record_pipeline_output(step_id, output);
    }
    orbit_core::app::run::write_run_state(runtime.stored(), RUN_ID, &state)
        .expect("write run checkpoints");

    let delivery = |client: &mut McpClient, run_id: Option<&str>| {
        let mut input = json!({ "id": task_id, "field": "delivery" });
        if let Some(run_id) = run_id {
            input["run_id"] = json!(run_id);
        }
        client.call_tool_ok("orbit_task_show", input)
    };
    let observed = delivery(&mut client, Some(RUN_ID));
    // Without a run ID the read answers from the newest delivery run.
    let newest = delivery(&mut client, None);
    assert_eq!(newest, observed);
    assert_pointers(
        &observed,
        &[
            ("/delivery_status", json!("landed")),
            ("/workspace_id", json!(workspace_id)),
            ("/commit/status", json!("committed")),
            ("/commit/base_sha", json!(BASE)),
            ("/commit/head_sha", json!(HEAD)),
            ("/commit/provenance/activity", json!("git_commit")),
            ("/landing/status", json!("merged")),
            ("/landing/method", json!("pull_request")),
            ("/landing/landed_commit", json!(LANDED)),
            ("/landing/pr_number", json!(4242)),
        ],
    );
    let delivery_fields = argv(
        "schema_version workspace_id repository task_id run_id job_id run_state \
         run_finished_at delivery_status commit landing",
    );
    assert_eq!(
        observed
            .as_object()
            .expect("observation object")
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        delivery_fields.iter().copied().collect::<BTreeSet<_>>(),
        "the observation is a closed, bounded shape"
    );
    assert!(
        !observed.to_string().contains(SECRET),
        "run input or step output leaked: {observed}"
    );

    // The real foreign task is absent from the run input above, so this call
    // must reach the run-membership refusal instead of failing task lookup.
    let foreign = client.assert_tool_error(
        "orbit_task_show",
        json!({ "id": foreign_task_id, "field": "delivery", "run_id": RUN_ID }),
        "invalid_input",
    );
    for field in &delivery_fields {
        assert!(
            foreign.get(field).is_none(),
            "refused delivery response included observation field {field}: {foreign}"
        );
    }

    // The full run view is still the operator's.
    let show_run = json!({"action": "show", "id": RUN_ID });
    client.assert_tool_error("orbit_run", show_run, "capability_denied");
    drop(client);

    let rows = audit_rows(&workspace, &["--tool", "orbit.task.show"]);
    let statuses = array_of(&json!({ "rows": rows }), "rows")
        .iter()
        .map(|row| row["status"].as_str().expect("audit status").to_string())
        .collect::<Vec<_>>();
    let successes = statuses
        .iter()
        .filter(|status| *status == "success")
        .count();
    assert_eq!(successes, 2, "each answered read is audited once: {rows}");
    assert_eq!(statuses.len(), 3, "the refused read is audited too: {rows}");

    // The observation is a response of its own, not the bare value of a
    // `delivery` field, so CLI `--fields` selects from its keys.
    let filtered = cli_ok(
        &workspace.work,
        &workspace.home,
        &[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({ "id": task_id, "field": "delivery" }).to_string(),
            "--fields",
            "run_id,delivery_status",
        ],
    );
    assert_eq!(
        serde_json::from_str::<Value>(&stdout(&filtered)).expect("filtered observation"),
        json!({ "run_id": RUN_ID, "delivery_status": "landed" }),
    );
    assert!(!rows.to_string().contains(SECRET), "audit leaked run input");

    // Reproduce the public-resume reporting gap on the same public MCP/CLI
    // boundary. The host fixture's failed source retains its actual commit;
    // public resume admission copies that checkpoint without rewriting it.
    let mut client = workspace.serve();
    let plan = "Read deterministic delivery checkpoints.";
    client.update_task(&task_id, json!({ "plan": plan, "model": "codex" }));
    client.update_task(&task_id, json!({ "status": "backlog", "model": "codex" }));
    drop(client);
    let store = runtime.stored().sqlite_store().unwrap();
    let mut source = orbit_core::app::run::show_job_run_observed(runtime.stored(), RUN_ID).unwrap();
    source.state = JobRunState::Failed;
    store
        .write(|tx| tx.job_run().put(&workspace_id, &source, None))
        .unwrap();
    let landing_index = shipped_step_index("task_pr_pipeline", "complete_pr");
    state.step_states.remove(&landing_index);
    state.step_outputs.remove(&landing_index);
    state
        .pipeline
        .as_object_mut()
        .unwrap()
        .remove("complete_pr");
    orbit_core::app::run::write_run_state(runtime.stored(), RUN_ID, &state).unwrap();
    let record = |run_id: &str, index: u32, id: &str, at| {
        store
            .write(|tx| {
                tx.job_run().put_step(
                    &workspace_id,
                    run_id,
                    &JobRunStep {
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
                    },
                )
            })
            .unwrap();
    };
    record(
        RUN_ID,
        shipped_step_index("task_pr_pipeline", "commit"),
        "commit",
        source.created_at,
    );
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let submitted =
        orbit_core::app::run::submit_resume_run(&runtime, RUN_ID, Some("fixture"), None).unwrap();
    let resumed_ids = std::slice::from_ref(&submitted.run_id);
    orbit_core::app::run::wait_pipeline_runs(&runtime, resumed_ids, 10, 1, Some("fixture"))
        .unwrap();
    let mut resumed =
        orbit_core::app::run::show_job_run_observed(runtime.stored(), &submitted.run_id).unwrap();
    let mut inherited = orbit_core::app::run::read_run_state(runtime.stored(), &resumed.run_id)
        .unwrap()
        .unwrap();
    let completed = json!({"phase":"complete", "merge":{"merged":true,
        "pr_number":"4242", "landed_commit":LANDED}});
    inherited.record_step(
        landing_index,
        JobRunState::Success,
        Some(completed.clone()),
        None,
    );
    inherited.record_pipeline_output("complete_pr", completed);
    inherited.record_pipeline_output(
        "sync_base",
        json!({"head_before":HEAD, "head_after":"4".repeat(40)}),
    );
    inherited.compact_for_terminal(JobRunState::Success);
    orbit_core::app::run::write_run_state(runtime.stored(), &resumed.run_id, &inherited).unwrap();
    // This is the first executed step of the resumed tail, not logical step 0.
    record(&resumed.run_id, 0, "complete_pr", resumed.created_at);
    resumed.state = JobRunState::Success;
    store
        .write(|tx| tx.job_run().put(&workspace_id, &resumed, None))
        .unwrap();

    let mut client = workspace.serve();
    let original = delivery(&mut client, Some(RUN_ID));
    assert_eq!(original["delivery_status"], "committed");
    assert_eq!(original["landing"]["status"], "not_reached");
    let observed = delivery(&mut client, Some(&resumed.run_id));
    let default = delivery(&mut client, None);
    assert_eq!(default, observed);
    assert_pointers(
        &observed,
        &[
            ("/delivery_status", json!("landed")),
            ("/commit/head_sha", json!(HEAD)),
            ("/commit/observed_at", json!(source.created_at)),
            ("/commit/provenance/source_run_id", json!(RUN_ID)),
            ("/landing/provenance/source_run_id", json!(resumed.run_id)),
            ("/landing/provenance/step_index", json!(landing_index)),
            ("/landing/landed_commit", json!(LANDED)),
        ],
    );
    assert_eq!(
        orbit_core::app::run::read_run_state(runtime.stored(), RUN_ID)
            .unwrap()
            .unwrap(),
        state
    );
    assert!(
        !observed.to_string().contains(SECRET),
        "inherited observation leaked run input"
    );
    drop(client);
    let show = json!({"id":task_id,"field":"delivery","run_id":resumed.run_id});
    let cli = stdout_json(&workspace.tool_ok("orbit.task.show", show));
    assert_eq!(
        cli, observed,
        "CLI and MCP report the same authenticated resume"
    );
}

fn a_replica_mcp_session_enforces_checkout_capability_classes() {
    let workspace = McpWorkspace::init_replica_of("hm_remote_owner");
    let mut client = workspace.serve_with_args(&["--toolset", "automation,runs,exec"]);

    for (name, arguments) in [
        (
            "orbit_friction",
            json!({"action": "add", "body": "must not fork a replica friction", "model": "codex", }),
        ),
        (
            "orbit_search",
            json!({ "query": "must not search replica coordination", "model": "codex", }),
        ),
        ("orbit_auto_task", json!({"action": "list"})),
        (
            "orbit_friction",
            json!({"action": "update", "id": "F2099-01-001", "status": "triaged" }),
        ),
    ] {
        let refused = client.assert_tool_error(name, arguments, "capability_refused");
        assert_message_parts(&refused, &["control_plane"]);
    }

    let listed: Value =
        stdout_json(&workspace.run_ok(&["friction", "list", "--status", "all", "--json"]));
    let items = listed.as_array().or_else(|| {
        listed
            .get("items")
            .and_then(Value::as_array)
            .or_else(|| listed.get("frictions").and_then(Value::as_array))
    });
    assert!(
        items.is_some_and(Vec::is_empty),
        "refused friction.add must not mutate local coordination state: {listed}"
    );

    let listed = client.call_tool_ok("orbit_workspace_list", json!({ "include": ["crews"] }));
    let rows = array_of(&listed, "workspaces");
    assert!(
        !rows.is_empty()
            && rows
                .iter()
                .all(|row| row["crews"]["crews"].is_array() || row["crews_error"].is_string()),
        "unclassified discovery with crews must remain permitted: {listed}"
    );

    let marker = workspace.work.join("replica-command-exec-must-not-run");
    for (name, arguments) in [
        ("orbit_run", json!({"action": "list"})),
        (
            "orbit_command_exec",
            json!({ "argv": ["touch", utf8(&marker)], "working_directory": workspace.work, }),
        ),
    ] {
        // Pass the catalog-role gate and reach the independent authorization check.
        client.assert_tool_error(name, arguments, "capability_denied");
    }
    assert!(
        !marker.exists(),
        "execute-class command.exec must not run after its independent denial"
    );
}

/// The operator MCP surface, over the real transport: a server an operator
/// started deliberately performs governed tools, and one an agent started does
/// not — however the launching environment was set up.
fn an_operator_served_mcp_session_reaches_a_governed_tool() {
    let workspace = McpWorkspace::init();

    // Same governed tool, same process environment that authorizes it on the
    // CLI, but an ordinary session: still refused, and told the truth about it.
    let mut agent =
        workspace.serve_with_args_and_env(&["--toolset", "runs"], &[("ORBIT_OPERATOR", "1")]);
    let denied =
        agent.assert_tool_error("orbit_run", json!({"action": "list"}), "capability_denied");
    let message = denied["message"]
        .as_str()
        .expect("denial carries a message");
    assert!(
        !message.contains("re-run it with ORBIT_OPERATOR=1"),
        "the MCP surface ignores the override, so it must not advise it: {message}"
    );
    assert!(message.contains("orbit mcp serve --operator"), "{message}");
    drop(agent);

    let mut operator = workspace.serve_with_args(&["--operator"]);
    assert_run_list_empty(&mut operator);
}

/// Compact reads bound the serialized answer even when the provider capture
/// admits much more, while the full MCP read retains every structured value.
#[test]
fn compact_agent_answers_have_a_serialized_budget() {
    let workspace = McpWorkspace::init();
    let response_file = workspace.home.join("oversized-answer.json");
    let mut client = workspace.serve_agent(
        &format!(
            "#!/bin/sh\ncat > /dev/null\ncat {}\n",
            orbit_common::process::shell::quote_posix_arg(response_file.to_str().unwrap())
        ),
        &["--operator", "--toolset", "pipelines"],
        &[("ORBIT_CLI_RUNNER_OUTPUT_CAPTURE_LIMIT_BYTES", "2097152")],
    );
    let large_text = "界🙂\n\"\\".repeat(24_000);
    for result in [
        json!({"summary": "large report", "report_markdown": large_text}),
        json!({"summary": "nested values", "nested": {"reports": [{"text": large_text}]}}),
        json!({
            "summary": "large collections",
            "findings": vec![json!({"detail": "界🙂\n\"\\".repeat(20)}); 600],
            "next_steps": vec![json!({"action": "界🙂\n\"\\".repeat(20)}); 600],
        }),
        json!({"summary": "界🙂\n\"\\\u{0001}".repeat(2000)}),
    ] {
        let envelope =
            json!({"schemaVersion": 1, "status": "success", "result": result, "error": null});
        std::fs::write(&response_file, serde_json::to_vec(&envelope).unwrap()).unwrap();
        let invoke = json!({"job_name": "agent_invoke_pipeline", "input": {}, "model": "codex"});
        let submitted = client.call_tool_ok("orbit_pipeline_invoke", invoke);
        let run_id = submitted["run_id"].as_str().unwrap();
        let terminal = wait_for_run(&mut client, run_id);
        assert_eq!(terminal["state"], "success", "{terminal}");
        let mut previous = None;
        for limit in [1, 50] {
            let view =
                json!({"action": "show", "workspace": "ws_mcp-roundtrip", "view": "bounded"});
            let bounded = client.call_tool_ok(
                "orbit_run",
                merged(view, json!({"id": run_id, "limit": limit})),
            );
            let invocation = &bounded["run"]["agent_invocation"];
            let answer = &invocation["answer"];
            let bytes = serde_json::to_vec(answer).unwrap();
            assert!(
                bytes.len() <= 4096,
                "compact answer returned {} bytes",
                bytes.len()
            );
            assert_eq!(invocation["answer_max_bytes"], 4096);
            assert_eq!(invocation["answer_truncated"], true);
            assert!(invocation.get("preview").is_none());
            assert!(answer.get("final_message").is_none());
            assert_eq!(invocation["summary"], answer["summary"]);
            let omitted = invocation["answer_omitted_fields"].as_array().unwrap();
            if result.get("report_markdown").is_some() || result.get("nested").is_some() {
                assert!(omitted.contains(&json!("extra")));
                assert!(answer.get("extra").is_none());
            } else if result.get("findings").is_some() {
                for field in ["findings", "next_steps"] {
                    assert!(omitted.contains(&json!(field)));
                    assert!(answer.get(field).is_none());
                }
            } else {
                assert_ne!(answer["summary"], result["summary"]);
            }
            let text = std::str::from_utf8(&bytes).expect("UTF-8 compact answer");
            assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *answer);
            if let Some(summary) = answer["summary"].as_str() {
                assert!(result["summary"].as_str().unwrap().starts_with(summary));
                assert!(!summary.is_empty(), "keep a useful summary excerpt");
            }
            if let Some(previous) = &previous {
                assert_eq!(
                    answer, previous,
                    "log page length must not alter the answer budget"
                );
            }
            previous = Some(answer.clone());
            let retrieval = &invocation["answer_retrieval"];
            assert_eq!(retrieval["tool"], "orbit.run");
            assert_eq!(retrieval["arguments"]["action"], "show");
            assert!(retrieval["arguments"].get("view").is_none());
            let full = client.call_tool_ok("orbit_run", retrieval["arguments"].clone());
            let full_answer = &full["agent_invocation"]["answer"];
            assert_eq!(full_answer["summary"], result["summary"]);
            for field in ["findings", "next_steps"] {
                let expected = result.get(field).cloned().unwrap_or(json!([]));
                assert_eq!(full_answer[field], expected);
            }
            let mut extra = result.as_object().unwrap().clone();
            for field in ["summary", "findings", "next_steps"] {
                extra.remove(field);
            }
            assert_eq!(full_answer["extra"], Value::Object(extra));
        }
    }
}

/// [ORB-13899] An invocation that exits 0 without a response envelope did not
/// answer. It fails with a reason naming the envelope, and its raw output
/// stays reachable although a failed step checkpoints nothing.
fn an_invocation_without_a_response_envelope_fails_with_its_reason() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_agent(
        "#!/bin/sh\ncat > /dev/null\nprintf '%s\\n' 'I looked around and everything seems fine.'\n",
        &["--operator", "--toolset", "pipelines"],
        &[],
    );
    let submitted = client.call_tool_ok(
        "orbit_pipeline_invoke",
        json!({"job_name": "agent_invoke_pipeline", "input": {}, "model": "codex"}),
    );
    let run_id = submitted["run_id"].as_str().expect("run id").to_string();

    let terminal = wait_for_run(&mut client, &run_id);
    let invocation = &terminal["agent_invocation"];
    assert_eq!(terminal["state"], "failed", "{terminal}");
    let reason = invocation["failure_reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("response envelope"),
        "the reason must name the missing envelope: {terminal}"
    );
    assert!(
        invocation["stdout_blob_ref"].as_str().is_some(),
        "the raw output must stay reachable: {terminal}"
    );
    assert_eq!(invocation["answer"], Value::Null, "{terminal}");

    let bounded = client.call_tool_ok(
        "orbit_run",
        json!({"action": "show", "workspace": "ws_mcp-roundtrip", "view": "bounded", "id": run_id }),
    );
    let bounded_invocation = &bounded["run"]["agent_invocation"];
    assert_eq!(bounded_invocation["outcome"], "failed", "{bounded}");
    assert!(
        bounded_invocation["failure_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("response envelope")),
        "failed bounded invocation keeps its reason: {bounded}"
    );
    assert!(
        bounded_invocation["stdout_blob_ref"].as_str().is_some(),
        "failed bounded invocation keeps the output reference: {bounded}"
    );

    let logs = workspace.run_ok(&["run", "logs", &run_id]);
    assert!(
        stdout(&logs).contains("everything seems fine"),
        "`orbit run logs` must print the raw output"
    );
}

/// The `arguments_json` of the most recent authorization row for the governed
/// workflow-list tool.
fn last_authorization_arguments(workspace: &McpWorkspace) -> String {
    let connection = workspace.store();
    connection
        .query_row(
            "SELECT arguments_json FROM audit_events \
             WHERE command = 'authorization' AND target_id = 'orbit.workflow.run.list' \
             ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get::<_, Option<String>>(0),
        )
        .expect("an authorization row for the governed tool")
        .expect("the grant is recorded beside the effective set")
}

/// Initialization's tracked edits still block local setup, while its unrelated
/// untracked MCP files are omitted from the refusal. PR setup accepts both.
#[test]
fn fresh_workspace_init_mcp_explains_local_ship_and_allows_pr_worktree_setup() {
    for mode in ["local", "pr"] {
        let temp = tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let work = temp.path().join("work");
        let remote = temp.path().join("remote.git");
        std::fs::create_dir_all(&home).expect("create home");
        std::fs::create_dir_all(&work).expect("create work");
        plant_agent_cli_stub(&McpWorkspace::stub_bin_dir(&home), "codex");

        let git = |dir: &Path, line: &str| crate::git_repo::run(dir, &argv(line));
        git(&work, "init --quiet -b main");
        crate::git_repo::run(&work, &["config", "user.name", "Orbit Test"]);
        git(&work, "config user.email orbit-test@example.invalid");
        std::fs::write(work.join("README.md"), "first commit\n").expect("write first commit");
        std::fs::write(work.join(".gitignore"), "").expect("track ignore file before init");
        git(&work, "add README.md .gitignore");
        crate::git_repo::run(&work, &["commit", "--quiet", "-m", "first commit"]);
        crate::git_repo::run(temp.path(), &["init", "--quiet", "--bare", utf8(&remote)]);
        crate::git_repo::run(&work, &["remote", "add", "origin", utf8(&remote)]);
        git(&work, "push --quiet -u origin main");
        if mode == "pr" {
            // PR admission needs a remote on a forge host. Delivery still
            // fetches and pushes through the local `origin`; this one is
            // never contacted.
            git(
                &work,
                "remote add upstream https://github.com/orbit-test/fresh-host.git",
            );
        }

        let init = "init --non-interactive --machine-name fresh-host --task-prefix FRH";
        cli_ok(&work, &home, &argv(init));
        std::fs::create_dir_all(work.join(".claude")).expect("mark Claude installed");
        let init = format!("workspace init --mcp --ship-mode {mode}");
        let initialized = cli_ok(&work, &home, &argv(&init));
        let human_report = String::from_utf8(initialized.stdout).expect("init report is UTF-8");
        for path in [".claude/settings.json", ".gitignore", ".mcp.json"] {
            assert!(
                human_report.contains(path),
                "init omitted {path}: {human_report}"
            );
        }
        assert!(human_report.contains("commit"), "{human_report}");
        let status = crate::git_repo::command()
            .args(["status", "--porcelain", "--untracked-files=all"])
            .current_dir(&work)
            .output()
            .expect("read fresh checkout status");
        assert_command_succeeded("git status", &status);
        let status = String::from_utf8(status.stdout).expect("Git status is UTF-8");
        for entry in status.lines() {
            let path = &entry[3..];
            assert!(
                human_report.contains(path),
                "init omitted {path}: {human_report}"
            );
        }
        for path in [".claude/settings.json", ".gitignore", ".mcp.json"] {
            assert!(work.join(path).is_file(), "init did not write {path}");
        }

        let mut add = argv("task add --complexity low --context file:README.md --crew sol");
        add.extend(["--status", "backlog", "--json", "--title", "First task"]);
        let task = stdout_json(&cli_ok(&work, &home, &add));
        let ship = format!("run ship {} --json", id_of(&task));
        let submission = stdout_json(&cli_ok(&work, &home, &argv(&ship)));
        let parent_run_id = submission["run_id"].as_str().expect("run id");

        let deadline = Instant::now() + RESPONSE_TIMEOUT;
        let history = format!("run history -j task_{mode}_pipeline --no-reconcile --json");
        let leaf_run = loop {
            let history = stdout_json(&cli_ok(&work, &home, &argv(&history)));
            let Some(run_id) = history["runs"][0]["run_id"].as_str() else {
                assert!(
                    Instant::now() < deadline,
                    "ship {parent_run_id} did not dispatch: {history}"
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
            assert!(
                Instant::now() < deadline,
                "worktree setup did not finish: {run}"
            );
            std::thread::sleep(Duration::from_millis(100));
        };
        if mode == "local" {
            assert_eq!(leaf_run["run"]["state"], "failed", "{leaf_run}");
            let error = leaf_run["run"]["error_message"]
                .as_str()
                .expect("local refusal");
            assert!(
                error.contains("worktree_setup")
                    && error.contains(".gitignore")
                    && error.contains("Commit or stash"),
                "{error}"
            );
            assert!(
                !error.contains(".claude/settings.json") && !error.contains(".mcp.json"),
                "unrelated untracked init files do not block local delivery: {error}"
            );
        } else {
            assert!(
                leaf_run["pipeline_state"]["step_states"]["0"] == "success",
                "PR mode must complete worktree setup despite init files: {leaf_run}"
            );
        }
    }
}

fn mcp_serve_lists_the_canonical_surface_outside_any_checkout() {
    let workspace = McpWorkspace::init();
    let scratch = workspace.scratch("scratch");
    let mut client = serve_mcp_from(
        &scratch,
        &workspace.home,
        McpClient::initialize_params("outside-checkout", None),
    );

    let listed = client.tools_list();
    let names = tool_names(&listed);
    assert!(names.contains(&"orbit_task_show"));

    // `task show` needs no selector — it follows the ID — so a server outside
    // any checkout reports the ID as unknown rather than as unaddressable.
    let missing = client.call_tool_err("orbit_task_show", json!({ "id": "ORB-00001" }));
    assert_message_parts(&missing, &["ORB-00001"]);
    // Every other workspace-scoped tool still requires one. This session was
    // launched with no `--workspace` and announced none at initialize, so it
    // is unbound and must stay fail-closed [ORB-10967].
    let unscoped = client.call_tool_err("orbit_task_list", json!({}));
    assert_message_parts(
        &unscoped,
        &[
            "requires an explicit workspace selector",
            "orbit_workspace_list",
            "returned `ws_*` ID",
            "orbit workspace init",
            "never infers one from the server process cwd",
        ],
    );
    assert_selector_required(&listed, "orbit_task_list");

    // An explicit valid selector is the one way out, and it works.
    let scoped = client.call_tool_ok(
        "orbit_task_list",
        json!({ "workspace": "ws_mcp-roundtrip", "limit": 1 }),
    );
    assert!(
        scoped.get("tasks").is_some(),
        "an explicit selector must route an unbound session: {scoped}"
    );
    drop(client);

    let connection = workspace.store();
    let (count, audited) = audit_tuple(
        &connection,
        "SELECT COUNT(*), status, trace_id, caller_machine_id, process_machine_id
         FROM audit_events WHERE tool_name = 'orbit.task.show'",
        4,
    );
    assert_eq!(count, 1, "recognized setup failure is audited once");
    assert_eq!(audited[0].as_deref(), Some("failure"));
    assert_prefixed(&audited[1], "trace-");
    assert_eq!(audited[2], audited[3]);
}

/// [ORB-12263 / ORB-12254] Artifact reads follow a foreign task ID on all three
/// public surfaces; an explicit foreign workspace remains a fail-closed filter.
fn task_artifact_get_is_global_by_default_across_tool_run_task_cli_and_mcp() {
    let workspace = McpWorkspace::init();

    let checkout_b = workspace.home.join("checkout-b");
    init_checkout(&workspace.home, &checkout_b, "checkout-b");

    let checkout_b_selector = utf8(&checkout_b);
    let in_b = |tool: &str, input: Value| {
        let input = merged(
            input,
            json!({ "workspace": checkout_b_selector, "model": "codex" }),
        );
        stdout_json(&tool_ok_at(&checkout_b, &workspace.home, tool, input))
    };
    let title = "Owned by checkout B, read from checkout A";
    let add = json!({ "title": title, "description": title, "complexity": "low" });
    let task_id = id_of(&in_b("orbit.task.add", add));

    let payload = "globally addressable payload";
    std::fs::write(checkout_b.join("qa-note.md"), payload).expect("write the artifact source");
    let put = json!({ "action": "put", "id": task_id, "source_path": "qa-note.md" });
    in_b(
        "orbit.task.artifact",
        merged(put, json!({ "path": "qa/note.md" })),
    );

    // Checkout A (`workspace.work`) does not own the task. An id-only read
    // must follow the id past cwd on every surface.
    let checkout_a_selector = utf8(&workspace.work);
    let get = json!({ "action": "get", "id": task_id, "path": "qa/note.md" });
    let via_tool_run = stdout_json(&workspace.tool_ok("orbit.task.artifact", get.clone()));
    assert_eq!(via_tool_run["content"], payload);

    let output = workspace.run_ok(&["task", "artifact", "get", &task_id, "qa/note.md"]);
    let printed = stdout(&output);
    assert!(
        printed.contains(payload),
        "`orbit task artifact get` must print it: {printed}"
    );

    // The MCP session announces checkout A at initialize and must still
    // follow the task id, matching ORB-12254.
    let read = workspace
        .serve()
        .call_tool_ok("orbit_task_artifact", get.clone());
    assert_eq!(read["content"], payload);

    // An explicit foreign `workspace` selector stays a fail-closed filter on
    // every surface: checkout A does not own the task.
    let foreign_input = merged(get, json!({ "workspace": checkout_a_selector })).to_string();
    let tool_run = [
        "tool",
        "run",
        "orbit.task.artifact",
        "--input",
        &foreign_input,
    ];
    let flag = [
        "--workspace",
        checkout_a_selector,
        "task",
        "artifact",
        "get",
    ];
    let task_cli = [&flag[..], &[&task_id, "qa/note.md"]].concat();
    for (args, why) in [
        (
            &tool_run[..],
            "an explicit foreign `workspace` input must filter",
        ),
        (
            &task_cli[..],
            "an explicit foreign `--workspace` must filter",
        ),
    ] {
        let missed = workspace.run(args);
        assert!(!missed.status.success(), "{why}");
        let missed_stderr = stderr(&missed);
        assert!(
            missed_stderr.contains(&task_id),
            "the not-found error must name the task id: {missed_stderr}"
        );
    }
}

/// The run/task confusion and missing-delivery refusals give executable
/// recovery steps on each public surface, preserving their error codes.
#[test]
fn task_and_delivery_refusals_use_the_calling_surface_syntax() {
    let workspace = McpWorkspace::init();
    let task_id = author_task(&workspace, "Surface-specific task recovery");
    for (args, code, remedy) in [
        (
            vec!["run", "show", &task_id],
            "job_run_not_found",
            format!("orbit task show {task_id} --fields delivery"),
        ),
        (
            vec!["task", "show", &task_id, "--fields", "delivery"],
            "invalid_input",
            format!("orbit task show {task_id}"),
        ),
        (
            vec!["task", "show", "TST-99999"],
            "task_not_found",
            "orbit task list".to_string(),
        ),
    ] {
        let output = workspace.run(&args);
        let message = stderr(&output);
        assert_eq!(output.status.code(), Some(1), "{message}");
        assert!(message.contains(&remedy), "{message}");
        assert!(
            !message.contains("orbit.task.") && !message.contains("orbit_task_"),
            "CLI recovery must use CLI syntax: {message}"
        );
        let mut json_args = args;
        json_args.push("--json");
        let output = workspace.run(&json_args);
        assert_eq!(output.status.code(), Some(1));
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["code"], code, "{error}");
        assert!(error["error"].as_str().unwrap().contains(&remedy));
    }
    // Execute both CLI recovery steps instead of merely checking their text.
    workspace.run_ok(&["task", "show", &task_id]);
    workspace.run_ok(&["task", "list"]);

    let mut client = workspace.serve_with_args(&argv("--operator --role operator"));
    let names = client.advertised();
    for tool in ["orbit_task_list", "orbit_task_show", "orbit_run"] {
        assert!(names.contains(tool), "{tool} is advertised");
    }
    let missing_run = client.assert_tool_error(
        "orbit_run",
        json!({"action": "show", "id": task_id}),
        "not_found",
    );
    let delivery_remedy = format!(
        "orbit_task_show {}",
        json!({"id": task_id, "field": "delivery"})
    );
    assert_message_parts(
        &missing_run,
        &["orbit_run {\"action\":\"list\"}", &delivery_remedy],
    );
    assert_message_lacks(
        &missing_run,
        &["ask an operator", "orbit run ", "orbit.task."],
    );
    client.call_tool_ok("orbit_run", json!({"action": "list"}));

    // [ORB-25809] A run-shaped nonexistent ID gives the list remedy without
    // suggesting task show with that run ID, on CLI and MCP alike.
    let output = workspace.run(&["run", "show", "jrun-bogus"]);
    let message = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{message}");
    assert!(message.contains("orbit run history"), "{message}");
    assert!(!message.contains("task show"), "{message}");

    let missing_run_id = client.assert_tool_error(
        "orbit_run",
        json!({"action": "show", "id": "jrun-bogus"}),
        "not_found",
    );
    assert_message_parts(&missing_run_id, &["orbit_run {\"action\":\"list\"}"]);
    assert_message_lacks(
        &missing_run_id,
        &["ask an operator", "orbit_task_show", "task show"],
    );
    let missing =
        client.assert_tool_error("orbit_task_show", json!({"id": "TST-99999"}), "not_found");
    assert_message_parts(&missing, &["orbit_task_list"]);
    assert_message_lacks(&missing, &["orbit task ", "orbit.task."]);
    client.call_tool_ok("orbit_task_list", json!({}));

    let no_delivery = client.assert_tool_error(
        "orbit_task_show",
        json!({"id": task_id, "field": "delivery"}),
        "invalid_input",
    );
    let remedy = format!("orbit_task_show {}", json!({"id": task_id}));
    assert_message_parts(&no_delivery, &[&remedy]);
    assert_message_lacks(&no_delivery, &["orbit task ", "orbit.task."]);
    client.call_tool_ok("orbit_task_show", json!({"id": task_id}));

    let mut reader = workspace.serve_with_args(&argv("--operator --role reader"));
    let names = reader.advertised();
    for tool in ["orbit_run", "orbit_task_show"] {
        assert!(names.contains(tool), "reader: {tool} is advertised");
    }
    let reader_missing_run = reader.assert_tool_error(
        "orbit_run",
        json!({"action": "show", "id": "jrun-bogus"}),
        "not_found",
    );
    assert_message_parts(&reader_missing_run, &["orbit_run {\"action\":\"list\"}"]);
    assert_message_lacks(&reader_missing_run, &["ask an operator", "orbit_task_show"]);
    reader.call_tool_ok("orbit_run", json!({"action": "list"}));
}

/// [ORB-17648] A missing artifact path refuses with the listing remedy in the
/// caller's own surface syntax: the CLI names `orbit task show --fields
/// artifacts`, while MCP uses the advertised `orbit_task_show` spelling.
#[test]
fn missing_artifact_names_the_listing_in_each_surface_syntax() {
    let workspace = McpWorkspace::init();
    let task_id = author_task(&workspace, "Surface-specific artifact hint");

    let missed = workspace.run(&["task", "artifact", "get", &task_id, "nope.txt"]);
    assert!(
        !missed.status.success(),
        "a missing artifact must refuse on the CLI"
    );
    let stderr = stderr(&missed);
    assert!(
        stderr.contains("orbit task show") && stderr.contains("--fields artifacts"),
        "the CLI refusal must name the CLI listing command: {stderr}"
    );
    assert!(
        !stderr.contains("orbit.task.show"),
        "the CLI refusal must not name the MCP tool: {stderr}"
    );

    let mut client = workspace.serve();
    let refused = client.call_tool_err(
        "orbit_task_artifact",
        json!({"action": "get", "id": task_id, "path": "nope.txt" }),
    );
    let message = refused["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("orbit_task_show") && message.contains("field: \"artifacts\""),
        "the MCP refusal must keep the MCP listing spelling: {refused}"
    );

    // [ORB-17784] MCP resolves the task before the artifact, so a missing task
    // and a missing artifact stay distinct refusals.
    let prefix = task_id.split_once('-').map_or("ORB", |(prefix, _)| prefix);
    let unknown = format!("{prefix}-99999");
    let missing_task = client.call_tool_err(
        "orbit_task_artifact",
        json!({"action": "get", "id": unknown, "path": "nope.txt" }),
    );
    assert_eq!(
        missing_task,
        json!({ "code": "not_found", "message": format!("task not found: {unknown}; see `orbit_task_list {{}}` for valid task IDs") }),
        "a missing task is not reported as a missing artifact"
    );
    assert_eq!(refused["code"], "not_found", "{refused}");
    assert!(
        message.starts_with(&format!("task artifact not found: {task_id}/nope.txt")),
        "a missing artifact names the artifact: {refused}"
    );
}

/// The builtin tools in the run-bound toolset, which no operator's `mcp serve`
/// selection enables.
fn run_bound_tool_names() -> BTreeSet<String> {
    let mut registry = orbit_tools::ToolRegistry::new();
    registry.register_builtins();
    registry
        .all_schemas()
        .into_iter()
        .map(|schema| schema.name)
        .filter(|name| registry.is_run_bound(name))
        .collect()
}

/// [ORB-12254 / ORB-14449] Audit the canonical surface: optional selectors must
/// resolve without one; required selectors fail closed. Task reads route by ID.
fn every_workspace_scoped_tool_behavior_matches_its_advertised_selector_requirement() {
    let workspace = McpWorkspace::init();
    let scratch = workspace.scratch("scratch");
    // Use the operator surface to keep checking every canonical tool's
    // selector contract, including tools omitted from agent listings and
    // every opt-in toolset.
    let mut command = McpWorkspace::orbit_command(&scratch, &workspace.home);
    command.args(argv("mcp serve --operator --toolset all"));
    let mut client = handshake(&mut command, "selector-wording-audit", None);
    let listed = client.tools_list();
    let advertised = tools_array(&listed);

    let definitions = orbit_mcp::canonical_mcp_tool_definitions()
        .expect("canonical MCP tool definitions must build");

    // Global-scope tools never go through the session-selector gate at all;
    // only `WorkspaceRequired` tools carry the selector contract this test
    // checks.
    let run_bound = run_bound_tool_names();
    for definition in definitions.iter().filter(|definition| {
        definition.scope == orbit_types::tool::McpToolScope::WorkspaceRequired
            && !run_bound.contains(definition.schema.name.as_str())
    }) {
        let name = definition.schema.name.as_str();
        let advertised_name = orbit_types::tool::mcp_advertised_tool_name(name);
        let advertised_tool = advertised
            .iter()
            .find(|tool| tool["name"] == json!(advertised_name))
            .unwrap_or_else(|| {
                panic!(
                    "{name}: canonical workspace-scoped definition is not advertised; \
                     --toolset all must expose every audited definition: {advertised_name}"
                )
            });
        let requires_selector = requires_selector(advertised_tool);

        let result = client.call_tool(&advertised_name, json!({}));
        let structured = result.get("structuredContent");
        let code = structured
            .and_then(|content| content.get("code"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert_ne!(
            code, "toolset_not_enabled",
            "{name}: --toolset all must expose every audited definition; \
             a toolset refusal is incomplete coverage, not a selector agreement: {result}"
        );
        let message = structured
            .and_then(|content| content.get("message"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let refused_for_missing_selector = result["isError"] == true
            && message.contains("requires an explicit workspace selector");

        assert_eq!(
            refused_for_missing_selector, requires_selector,
            "{name}: the unbound schema requires workspace={requires_selector} but the \
             session's behavior disagrees (refused_for_missing_selector={refused_for_missing_selector}): {message}"
        );
    }
}

fn uninitialized_unbound_mcp_launch_gives_setup_guidance_without_operator_authority() {
    let registry_metadata = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server.json");
    let registry: Value = serde_json::from_str(
        &std::fs::read_to_string(&registry_metadata).expect("read checked-in registry metadata"),
    )
    .expect("parse checked-in registry metadata");
    assert_eq!(registry["name"], "io.github.constellation-works/orbit");
    assert_eq!(registry["packages"][0]["identifier"], "@orbit-tools/cli");
    assert_eq!(
        registry["packages"][0]["packageArguments"],
        json!([
            { "type": "positional", "value": "mcp" },
            { "type": "positional", "value": "serve" }
        ])
    );
    assert!(
        !serde_json::to_string(&registry)
            .expect("serialize registry metadata")
            .contains("--operator"),
        "the registry install path must not grant operator authority"
    );

    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let scratch = temp.path().join("scratch");
    std::fs::create_dir_all(&home).expect("create clean home");
    std::fs::create_dir_all(&scratch).expect("create non-workspace launch dir");

    // This is the registry-launch shape: no workspace binding, no operator
    // flag, and a cwd that cannot supply an ambient workspace.
    let child = McpWorkspace::orbit_command(&scratch, &home)
        .args(["mcp", "serve"])
        .spawn_piped();
    let (mut client, initialized) = McpClient::initialized(
        child,
        McpClient::initialize_params("registry-clean-launch", None),
    );
    assert_eq!(initialized["result"]["serverInfo"]["name"], "orbit-mcp");

    let listed = client.tools_list();
    assert!(
        tool_names(&listed).contains(&"orbit_workspace_list"),
        "the first routing tool must be available from a clean launch: {listed}"
    );
    let tools = tools_array(&listed);
    assert!(requires_selector(find_tool(tools, "orbit_task_list")));
    assert!(!requires_selector(find_tool(tools, "orbit_task_show")));

    let unscoped = client.call_tool_err("orbit_task_list", json!({}));
    assert_message_parts(
        &unscoped,
        &[
            "orbit_workspace_list",
            "returned `ws_*` ID",
            "orbit init",
            "orbit workspace init",
            "never infers one from the server process cwd",
        ],
    );

    let workspaces = client.call_tool_ok("orbit_workspace_list", json!({}));
    assert_eq!(workspaces["workspaces"], json!([]));
}

fn ssh_marked_mcp_server_audits_caller_and_server_identity_separately() {
    let workspace = McpWorkspace::init();
    let (mut client, initialized) = workspace.remote_from_scratch("remote-roundtrip");
    assert_eq!(initialized["result"]["serverInfo"]["name"], "orbit-mcp");

    let listed = client.tools_list();
    let names = tool_names(&listed);
    assert!(
        names.contains(&"orbit_task_add"),
        "missing task surface: {names:?}"
    );
    assert!(names.contains(&"orbit_friction"));

    let workspaces = client.call_tool_ok("orbit_workspace_list", json!({}));
    assert!(workspaces["machine_id"].as_str().is_some());
    assert!(
        workspaces["workspaces"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        "server-local workspace discovery returned no workspaces: {workspaces}"
    );

    let selected = json!({ "workspace": "ws_mcp-roundtrip", "model": "codex" });
    let created = client.add_task_with("Remote server round trip", selected);
    assert_eq!(created["title"], "Remote server round trip");
    let wire_payload = serde_json::to_string(&(listed, created)).expect("serialize wire payload");
    assert!(!wire_payload.contains(workspace.work.to_string_lossy().as_ref()));
    assert!(!wire_payload.contains(workspace.home.to_string_lossy().as_ref()));
    drop(client);

    let connection = workspace.store();
    let (count, audit) = audit_tuple(
        &connection,
        "SELECT COUNT(*), workspace_id, caller_machine_id, process_machine_id, transport, trace_id, caller_ip
         FROM audit_events WHERE tool_name = 'orbit.task.add'",
        6,
    );
    assert_eq!(count, 1, "one audit row per accepted call");
    assert_eq!(audit[0].as_deref(), Some("ws_mcp-roundtrip"));
    assert_eq!(audit[1].as_deref(), Some("hm_caller"));
    assert_prefixed(&audit[2], "hm_");
    assert_ne!(
        audit[1], audit[2],
        "caller and server process stay distinct"
    );
    assert_eq!(audit[3].as_deref(), Some("ssh-mcp"));
    assert_prefixed(&audit[4], "trace-");
    assert_eq!(audit[5].as_deref(), Some("192.0.2.8"));

    let (ws_count, workspace_audit) = audit_tuple(
        &connection,
        "SELECT COUNT(*), workspace_id, caller_machine_id, process_machine_id, process_machine_name, transport, trace_id, caller_ip
         FROM audit_events WHERE tool_name = 'orbit.workspace.list'",
        7,
    );
    assert_eq!(
        ws_count, 1,
        "workspace discovery records exactly one MCP audit row"
    );
    assert_eq!(workspace_audit[0], None, "global call has no workspace id");
    assert_eq!(workspace_audit[1].as_deref(), Some("hm_caller"));
    assert_prefixed(&workspace_audit[2], "hm_");
    assert!(workspace_audit[3].as_deref().is_some());
    assert_eq!(workspace_audit[4].as_deref(), Some("ssh-mcp"));
    assert_prefixed(&workspace_audit[5], "trace-");
    assert_eq!(workspace_audit[6].as_deref(), Some("192.0.2.8"));
}

/// The TCP listener through the production binary: same tool surface, same
/// single Core dispatch and audit boundary, plus the accepted peer's IP.
fn mcp_listen_round_trips_over_a_loopback_socket_and_audits_the_peer_ip() {
    let workspace = McpWorkspace::init();
    let (mut client, addr) = workspace.listen();

    let listed = client.tools_list();
    let names: BTreeSet<_> = tool_names(&listed).into_iter().collect();
    assert!(
        names.contains("orbit_task_add"),
        "listener serves the same surface as stdio: {names:?}"
    );

    let created = client.add_task_full("Listener round trip", "Created over the MCP TCP listener");
    assert_eq!(created["title"], "Listener round trip");
    let task_id = id_of(&created);
    assert_eq!(client.show_task(&task_id)["title"], "Listener round trip");

    // Dropping the client kills the server, which closes the listening socket.
    drop(client);
    assert!(
        TcpStream::connect(addr).is_err(),
        "the listening socket must be gone once the server exits"
    );

    let connection = workspace.store();
    let (count, audit) = audit_tuple(
        &connection,
        "SELECT COUNT(*), status, transport, caller_ip, trace_id
         FROM audit_events WHERE tool_name = 'orbit.task.add'",
        4,
    );
    assert_eq!(count, 1, "one audit row per accepted call");
    assert_eq!(audit[0].as_deref(), Some("success"));
    assert_eq!(
        audit[1].as_deref(),
        Some("local"),
        "a listener session is served by the same local process as stdio"
    );
    assert_eq!(
        audit[2].as_deref(),
        Some("127.0.0.1"),
        "the accepted peer's IP is persisted through the audit context"
    );
    assert_prefixed(&audit[3], "trace-");
}

/// `orbit mcp listen --workspace <selector>` binds the sessions it accepts the
/// way `orbit mcp serve --workspace` does, instead of accepting the flag and
/// leaving every session unbound.
fn mcp_listen_workspace_flag_binds_the_sessions_it_accepts() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.listen_bound_to("ws_mcp-roundtrip");

    assert_selector_optional(&mut client, "orbit_task_list");

    let created = client.add_task_full("Bound listener task", "Created with no per-call workspace");
    assert_eq!(created["title"], "Bound listener task");
    let tasks = client.call_tool_ok("orbit_task_list", json!({ "limit": 5 }));
    assert_record_field(&tasks, "tasks", "title", json!("Bound listener task"));
}

fn mcp_serve_round_trips_records_against_a_temp_workspace() {
    let (workspace, mut client) = McpWorkspace::served();

    // Task create → show → list. No explicit `workspace` argument anywhere:
    // the ambient session workspace announced via initialize `_meta` must be
    // applied.
    let relation = json!({ "type": "related_to", "target": "DK-00042" });
    let description = "Created over the MCP stdio transport";
    let created = client.add_task_with(
        "MCP round-trip task",
        json!({
            "description": description, "complexity": "medium", "type": "chore",
            "tags": ["mcp-roundtrip"], "crew": "sol", "orchestrator": "sol",
            "relations": [relation],
        }),
    );
    let task_id = id_of(&created);
    assert_eq!(created["title"], "MCP round-trip task");
    assert_eq!(created["status"], "proposed");
    client.update_task(&task_id, json!({ "job_run_id": "jrun-mcp-projection" }));

    let shown = client.show_task(&task_id);
    assert_pointers(
        &shown,
        &[
            ("/id", json!(task_id)),
            ("/title", json!("MCP round-trip task")),
            ("/description", json!(description)),
            ("/tags", json!(["mcp-roundtrip"])),
            ("/crew", json!("sol")),
            ("/orchestrator", json!("sol")),
            ("/job_run_id", json!("jrun-mcp-projection")),
        ],
    );
    let identity = shown["workspace"].clone();
    assert!(identity["id"].is_string() && identity["name"].is_string());
    let workspace_field = json!({ "fields": ["workspace"] });
    let shown_workspace = client.call_tool_ok(
        "orbit_task_show",
        merged(json!({ "id": task_id }), workspace_field.clone()),
    );
    assert_eq!(shown_workspace, json!({ "workspace": identity }));
    let medium = merged(json!({ "priority": "medium" }), workspace_field.clone());
    assert_eq!(client.update_task(&task_id, medium)["workspace"], identity);
    let added_workspace = client.add_task_with("Workspace projection", workspace_field);
    assert_eq!(added_workspace["workspace"], identity);

    let verified = merged(relation, json!({ "verification": "not verifiable here" }));
    let mixed = ["status", "relations", "external_refs", "job_run_id"];
    let expected_projection = json!({
        "status": "proposed", "relations": [verified], "external_refs": [],
        "job_run_id": "jrun-mcp-projection",
    });
    for (input, expected) in [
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
        (json!({ "fields": mixed }), expected_projection.clone()),
        (
            json!({ "field": "relations" }),
            json!({ "items": [verified] }),
        ),
    ] {
        let input = merged(json!({ "id": task_id }), input);
        let shown = client.call_tool_ok("orbit_task_show", input.clone());
        assert_eq!(shown, expected, "{input}");
    }

    // Write projections follow the same rule: a one-element `fields`
    // array stays keyed, while the `field` alias answers bare (carried
    // on the MCP wire as `{"value": ...}`).
    let status = json!({ "priority": "medium", "fields": ["status"] });
    assert_eq!(
        client.update_task(&task_id, status),
        json!({"status": "proposed", "redactions_applied": false, "redactions": []})
    );
    let added = client.add_task_with("MCP projection write", json!({ "fields": ["status"] }));
    assert_eq!(added["status"], json!("proposed"), "{added}");
    assert!(
        added["warnings"].is_array(),
        "a one-field `fields` write projection is an object and carries warnings: {added}"
    );
    let bare = client.add_task_with("MCP bare-alias write", json!({ "field": "status" }));
    assert_eq!(bare, json!({ "value": "proposed" }));
    let default = client.update_task(&task_id, json!({ "priority": "medium" }));
    assert!(
        default.get("comments").is_none() && default.get("history").is_none(),
        "a write omits both unless its input asks: {default}"
    );
    let requested = client.update_task(&task_id, json!({ "fields": ["comments"] }));
    assert!(requested["comments"].is_array(), "{requested}");
    for (field, expected) in [
        ("status", json!({ "value": "proposed" })),
        ("terminal", json!({ "terminal": false })),
    ] {
        let input = json!({ "id": task_id, "field": field });
        assert_eq!(client.call_tool_ok("orbit_task_show", input), expected);
    }

    let output = workspace.run_ok(&["task", "show", &task_id]);
    let stdout = stdout(&output);
    assert!(stdout.contains("Execution Crew: sol"), "{stdout}");
    assert!(stdout.contains("Orchestrator: sol"), "{stdout}");

    // Compact JSON holds no spaces, so each CLI argv is written as one line.
    let show = |fields: &str| format!("task show {task_id} --json --fields {fields}");
    let tool_show = |fields: Value| {
        let input = json!({ "id": task_id, "fields": fields });
        format!("tool run orbit.task.show --input {input}")
    };
    for (line, expected) in [
        (show("orchestrator"), json!("sol")),
        (show("status"), json!("proposed")),
        (
            tool_show(json!(["status"])),
            json!({ "status": "proposed" }),
        ),
        (show(&mixed.join(",")), expected_projection.clone()),
        (tool_show(json!(mixed)), expected_projection),
    ] {
        assert_eq!(
            stdout_json(&workspace.run_ok(&argv(&line))),
            expected,
            "{line}"
        );
    }

    let listed = client.call_tool_ok("orbit_task_list", json!({}));
    assert_record_field(&listed, "tasks", "id", json!(task_id));
    let by_stable_id = json!({ "workspace": "ws_mcp-roundtrip" });
    assert!(client.call_tool_ok("orbit_task_list", by_stable_id)["tasks"].is_array());

    // V1 exposes one complete surface. Domain validation and mutation still run
    // on the authoritative server-side runtime.
    let friction = client.call_tool_ok(
        "orbit_friction",
        json!({"action": "add", "body": "MCP D2 exposure regression", "model": "codex" }),
    );
    let friction_id = id_of(&friction);
    let updated = client.call_tool_ok(
        "orbit_friction",
        json!({"action": "update", "id": friction_id, "status": "triaged", "model": "codex" }),
    );
    assert_eq!(updated["status"], "triaged");
}

fn mcp_serve_error_paths_return_tool_errors_and_keep_serving() {
    let workspace = McpWorkspace::init();
    let config_path = workspace.work.join(".orbit/config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap_or_default();
    config.push_str("\n[decision_channel]\nenabled = true\n");
    std::fs::write(config_path, config).unwrap();
    let mut client = workspace.serve_with_args(&["--toolset", "decisions"]);

    // Bad params: missing required field is a structured `invalid_input`
    // tool error, not a JSON-RPC failure or a crash.
    let bad_params = client.assert_tool_error("orbit_task_add", json!({}), "invalid_input");
    assert_message_parts(&bad_params, &["title"]);

    client.assert_tool_error(
        "orbit_decision",
        json!({"action": "show", "id": "missing-request"}),
        "request_not_found",
    );

    let mut operator = workspace.serve_with_args(&["--operator", "--toolset", "decision-channel"]);
    operator.assert_tool_error(
        "orbit_decision_submit",
        json!({
            "channel": "missing-channel", "id": "missing-request",
            "answer": "approve", "token": "invalid-token",
        }),
        "channel_not_registered",
    );

    // Inactive tools remain absent from the advertised MCP registry.
    client.assert_tool_error(
        "orbit_task_delete",
        json!({ "id": "ORB-00000" }),
        "tool_not_found",
    );

    // Entirely unknown tool name.
    client.assert_tool_error("orbit_definitely_not_a_tool", json!({}), "tool_not_found");

    // Unknown JSON-RPC method: proper protocol-level error.
    let response = client.request("orbit/no_such_method", Value::Null);
    assert_eq!(
        response["error"]["code"], -32601,
        "unknown methods must yield JSON-RPC method-not-found: {response}"
    );

    // The server must still answer after every error path above.
    let listed = client.call_tool_ok("orbit_task_list", json!({}));
    assert!(listed["tasks"].is_array(), "server wedged: {listed}");
}

fn mcp_workspace_argument_must_be_a_string_and_a_blank_one_defers_to_the_session() {
    let (_workspace, mut client, task_id) = McpWorkspace::with_task("selector probe");

    // A selector of the wrong type used to be read as absent, so the call was
    // silently served from the session's workspace instead of the one named.
    for wrong_type in [json!(5), json!(["other"]), json!({ "name": "other" })] {
        let refused = client.assert_tool_error(
            "orbit_task_list",
            json!({ "workspace": wrong_type }),
            "invalid_input",
        );
        assert_message_parts(&refused, &["`workspace` must be a string"]);
    }

    // A blank selector names nothing. It must not override the bound session
    // and then fail as if no workspace were bound.
    for blank in ["", "   "] {
        let listed = client.call_tool_ok("orbit_task_list", json!({ "workspace": blank }));
        assert!(
            listed["tasks"]
                .as_array()
                .is_some_and(|tasks| tasks.iter().any(|task| task["id"] == json!(task_id))),
            "a blank selector must fall back to the session workspace: {listed}"
        );
        let shown = client.call_tool_ok(
            "orbit_task_show",
            json!({ "id": task_id, "workspace": blank, "fields": ["title", "status"] }),
        );
        assert_eq!(shown["title"], "selector probe", "{shown}");
    }
}

fn mcp_task_list_fields_projects_each_task_to_an_object_of_just_those_fields() {
    let (workspace, mut client, task_id) = McpWorkspace::with_task("projection probe");

    // The default is the compact row `orbit tool run orbit.task.list` returns:
    // no long-text fields, and the same keys on both surfaces.
    let compact = client.call_tool_ok("orbit_task_list", json!({}));
    for field in argv("description plan execution_summary acceptance_criteria") {
        assert!(
            compact["tasks"][0].get(field).is_none(),
            "an unprojected list must omit `{field}`: {compact}"
        );
    }
    let cli = stdout_json(&workspace.tool_ok("orbit.task.list", json!({})));
    let expected_keys = BTreeSet::from([
        "id".to_string(),
        "title".to_string(),
        "status".to_string(),
        "priority".to_string(),
        "type".to_string(),
        "dependencies".to_string(),
        "resolved_dependencies".to_string(),
        "implemented_by".to_string(),
        "not_before".to_string(),
        "created_at".to_string(),
        "updated_at".to_string(),
    ]);
    let declared_keys = orbit_common::governance::task::MINIMAL_TASK_FIELDS
        .iter()
        .map(|field| (*field).to_string())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        declared_keys, expected_keys,
        "MINIMAL_TASK_FIELDS must name exactly the shipped default row keys"
    );
    let keys = |listed: &Value| {
        listed["tasks"][0]
            .as_object()
            .map(|row| row.keys().cloned().collect::<BTreeSet<_>>())
    };
    assert_eq!(
        keys(&compact),
        Some(expected_keys.clone()),
        "MCP default row keys must match MINIMAL_TASK_FIELDS: {compact}"
    );
    assert_eq!(
        keys(&cli),
        Some(expected_keys),
        "CLI default row keys must match MINIMAL_TASK_FIELDS: {cli}"
    );
    // Long-text fields stay available on request.
    let requested = client.call_tool_ok(
        "orbit_task_list",
        json!({ "fields": ["id", "description", "acceptance_criteria"] }),
    );
    assert!(
        requested["tasks"][0]["description"].is_string(),
        "an explicit `fields` request returns long text: {requested}"
    );

    // `view: bounded` needs an explicit selector even in a bound session, and
    // the refusal says which input to add and where to get it.
    let bounded = client.call_tool_err("orbit_task_list", json!({ "view": "bounded", "limit": 1 }));
    assert_message_parts(&bounded, &["`workspace`", "orbit_workspace_list"]);

    // A single field must still be an object per task; `orbit_task_show`'s
    // bare-value shape for one field would make the element shape depend on
    // how many fields were asked for.
    for fields in [json!(["id"]), json!("id"), json!(" id ")] {
        let listed = client.call_tool_ok("orbit_task_list", json!({ "fields": fields }));
        assert_eq!(
            listed["tasks"],
            json!([{ "id": task_id }]),
            "one field: {listed}"
        );
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["truncated"], false);
    }

    let listed = client.call_tool_ok(
        "orbit_task_list",
        json!({ "fields": "id, title,status", "status": ["proposed"] }),
    );
    assert_eq!(
        listed["tasks"],
        json!([{ "id": task_id, "title": "projection probe", "status": "proposed" }]),
        "comma-separated fields: {listed}"
    );

    // An unknown field is refused even when the filter matches no task, so a
    // typo is not mistaken for "nothing to project".
    let refused = client.assert_tool_error(
        "orbit_task_list",
        json!({ "fields": ["id", "titel"], "status": ["done"] }),
        "invalid_input",
    );
    assert_message_parts(&refused, &["titel"]);
}

fn cli_tool_run_task_list_honors_json_input_fields() {
    let (workspace, mut client) = McpWorkspace::served();
    let criteria = json!(["First criterion", "Second criterion"]);
    let created = stdout_json(&workspace.tool_ok(
        "orbit.task.add",
        json!({
            "title": "CLI projection probe", "description": "Keep this description",
            "acceptance_criteria": criteria, "complexity": "low", "model": "codex",
        }),
    ));
    let task_id = id_of(&created);
    let probe = |listed: &Value| {
        array_of(listed, "tasks")
            .iter()
            .find(|task| task["id"] == json!(task_id))
            .unwrap_or_else(|| panic!("the projection must keep the probe task: {listed}"))
            .clone()
    };
    let cli_list = |input: Value| stdout_json(&workspace.tool_ok("orbit.task.list", input));

    // A JSON-input `fields` projection must survive CLI shaping without
    // `--full`, matching the MCP surface [ORB-18485].
    let fields = json!({ "fields": ["id", "description", "acceptance_criteria"] });
    let row = probe(&cli_list(fields.clone()));
    assert_eq!(row["description"], json!("Keep this description"), "{row}");
    assert_eq!(row["acceptance_criteria"], criteria, "{row}");
    let expected = probe(&client.call_tool_ok("orbit_task_list", fields));
    assert_eq!(row, expected, "CLI and MCP projections must match");

    // (case, rows, per-row predicate): the comma-separated string form is the
    // same projection intent, the default stays compact, and explicit CLI
    // controls keep their semantics.
    let flags = |flag: &str| {
        let line = format!("tool run orbit.task.list --input {{}} {flag}");
        stdout_json(&workspace.run_ok(&argv(&line)))
    };
    let has = |task: &Value, field: &str| task.get(field).is_some();
    type Check<'a> = &'a dyn Fn(&Value) -> bool;
    let cases: [(&str, Value, Check); 3] = [
        (
            "string fields",
            cli_list(json!({ "fields": "id, description" })),
            &|task| has(task, "description"),
        ),
        ("default", cli_list(json!({})), &|task| {
            !has(task, "description") && !has(task, "acceptance_criteria")
        }),
        ("--fields", flags("--fields id,description"), &|task| {
            has(task, "id") && !has(task, "acceptance_criteria")
        }),
    ];
    for (case, listed, check) in cases {
        assert!(
            array_of(&listed, "tasks").iter().all(check),
            "{case}: {listed}"
        );
    }
    let full = flags("--full");
    assert_eq!(
        probe(&full)["description"],
        "Keep this description",
        "--full: {full}"
    );
}

fn task_mutations_are_immediately_searchable_from_the_cli_and_mcp() {
    let (workspace, mut client) = McpWorkspace::served();
    let task = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "Cobalt routing observatory regression",
            "description": "Synchronous lexical indexing",
            "complexity": "low", "model": "codex"
        }),
    );
    let id = task["id"].as_str().expect("id");
    let search = |query: &str| {
        stdout_json(&workspace.run_ok(&["search", query, "--kind", "task", "--json"]))
    };
    assert_eq!(search("Cobalt observatory")["results"][0]["id"], id);
    client.call_tool_ok(
        "orbit_task_update",
        json!({"id": id, "title": "Quartz routing telescope regression", "model": "codex"}),
    );
    assert_eq!(search("Quartz telescope")["results"][0]["id"], id);
    assert!(
        search("Cobalt observatory")["results"]
            .as_array()
            .expect("results")
            .is_empty()
    );
    let rebuilt = workspace.run_ok(&["search", "reindex", "--json"]);
    let report: Value = stdout_json(&rebuilt);
    assert!(report["chunks"].as_u64().expect("chunk count") > 0);
    assert_eq!(search("Quartz telescope")["results"][0]["id"], id);
}

fn mcp_calls_are_audited_once_including_unknown_raw_names() {
    let workspace = McpWorkspace::init();
    let mut client = workspace.serve_with_args(&["--toolset", "dispatch"]);

    let codex = |input: Value| merged(input, json!({ "model": "codex" }));
    client.call_tool_ok(
        "orbit_search",
        codex(json!({ "query": "mcp-audit-marker" })),
    );
    for (tool, input, code) in [
        (
            "orbit_task_add",
            json!({ "description": "missing title" }),
            "invalid_input",
        ),
        ("orbit_removed_tool", json!({}), "tool_not_found"),
        (
            "orbit_workflow",
            json!({"action": "ship", "task_ids": ["ORB-00001"]}),
            "capability_denied",
        ),
    ] {
        client.assert_tool_error(tool, codex(input), code);
    }
    drop(client);

    let only_row = |tool_name: &str| {
        let rows = audit_rows(&workspace, &["--tool", tool_name]);
        let rows = rows.as_array().expect("audit row array");
        assert_eq!(rows.len(), 1, "exactly one audit row for {tool_name}");
        rows[0].clone()
    };
    let assert_common = |row: &Value, tool_name: &str, status: &str| {
        assert_eq!(row["tool_name"], tool_name);
        assert_eq!(row["subcommand"], "run-mcp");
        assert_eq!(row["status"], status);
        assert_eq!(row["role"], "unverified");
        assert_eq!(row["transport"], "local");
        assert_eq!(row["effective_capabilities"], json!(["agent"]));
        assert!(row["caller_machine_id"].as_str().is_some());
        assert_eq!(row["caller_machine_id"], row["process_machine_id"]);
        assert!(row["trace_id"].as_str().is_some());
        assert!(row["origin_session_id"].as_str().is_some());
    };
    for (tool_name, status) in [
        ("orbit.search", "success"),
        ("orbit.task.add", "failure"),
        ("orbit.workflow.ship", "denied"),
    ] {
        let row = only_row(tool_name);
        assert_common(&row, tool_name, status);
        assert!(row["workspace_id"].as_str().is_some());
        assert!(row["mcp_call_id"].is_null());
        assert!(row["duration_ms"].as_i64().is_some_and(|value| value >= 1));
    }

    let row = only_row("orbit_removed_tool");
    assert_common(&row, "orbit_removed_tool", "denied");
    assert!(row["workspace_id"].is_null());
    assert!(row["process_machine_name"].as_str().is_some());

    // Audit defaults must include NULL workspace IDs as well as attributed
    // rows, or unknown-tool denials disappear from the host-global log.
    let rows = audit_rows(&workspace, &["--limit", "500"]);
    let rows = rows.as_array().expect("unscoped audit row array");
    for (tool, attributed) in [("orbit_removed_tool", false), ("orbit.search", true)] {
        let kept = rows.iter().any(|row| {
            let id = &row["workspace_id"];
            row["tool_name"] == tool
                && if attributed {
                    id.is_string()
                } else {
                    id.is_null()
                }
        });
        assert!(kept, "unscoped audit list keeps the {tool} row: {rows:?}");
    }
}

/// ORB-10448 / F2026-07-099: unbound worktree clients must see the selector
/// schema and reach the CLI's partition despite divergent logical IDs (L-0098).
fn worktree_backed_activity_routes_task_and_search_by_advertised_workspace_argument() {
    let workspace = McpWorkspace::init();

    // Diverge the logical registry ID from the checkout identity that keys the
    // coordination task registry. This is the production shape the friction was
    // filed from; a freshly initialized workspace writes both from one value.
    diverge_registry_id(&workspace, "ws_mcp-roundtrip");
    let identity =
        std::fs::read_to_string(workspace.work.join(".orbit").join("config.yaml")).expect("read");
    assert!(
        identity.contains("ws_mcp-roundtrip"),
        "checkout identity must keep the pre-divergence ID: {identity}"
    );

    // A task authored through the checkout-local CLI surface. Before the fix,
    // MCP looked for it under the logical ID and found an empty partition.
    let (task_id, worktree) = worktree_task_fixture(&workspace, "Worktree routing regression");

    // The executor's client: no `_meta.orbit.workspace`, cwd inside the linked
    // worktree.
    let mut client = spawn_unbound_worktree_server(&workspace, &worktree, None);

    // Every workspace-scoped tool must advertise the selector it requires.
    let listed = client.tools_list();
    let unadvertised = tools_array(&listed)
        .iter()
        .filter(|tool| tool["name"] != "orbit_workspace_list")
        .filter(|tool| tool["inputSchema"]["properties"]["workspace"].is_null())
        .filter_map(|tool| tool["name"].as_str())
        .collect::<Vec<_>>();
    assert!(
        unadvertised.is_empty(),
        "workspace-scoped tools require a selector they do not advertise: {unadvertised:?}"
    );

    let selector = utf8(&worktree);
    for workspace_selector in [selector, "ws_legacy-logical"] {
        let shown = client.call_tool_ok(
            "orbit_task_show",
            json!({ "id": task_id, "workspace": workspace_selector }),
        );
        assert_eq!(
            shown["id"],
            json!(task_id),
            "task show must resolve through selector `{workspace_selector}`"
        );
        assert_eq!(shown["title"], "Worktree routing regression");
    }

    let rejected = client.call_tool_err(
        "orbit_task_show",
        json!({ "id": task_id, "workspace": "ws_not_registered" }),
    );
    assert_message_parts(&rejected, &["ws_not_registered"]);

    let summary = "Routed from a linked worktree";
    assert_summary_update(
        &mut client,
        &task_id,
        summary,
        json!({ "workspace": selector }),
    );

    let found = client.call_tool_ok(
        "orbit_search",
        json!({ "query": "Worktree routing regression", "workspace": selector }),
    );
    assert_record_field(&found, "results", "id", json!(task_id));
    drop(client);

    // The `orbit tool run` fallback stays functional from the worktree, and it
    // observes the write MCP just made — both surfaces address one partition.
    assert_eq!(
        cli_task_execution_summary(&workspace, &worktree, &task_id),
        summary
    );
}

/// ORB-10967: generated MCP argv must bind the workspace when clients cannot
/// announce initialize metadata. Advertising a selector alone is insufficient.
fn managed_mcp_config_updates_a_task_without_a_workspace_argument() {
    let workspace = McpWorkspace::init();
    let task_id = author_task(&workspace, "Managed executor routing");
    let args = generate_managed_mcp_config(&workspace);
    let expected_args = argv("mcp serve --operator --workspace ws_mcp-roundtrip");
    assert_eq!(
        args, expected_args,
        "bootstrap must generate a bound operator launch"
    );
    assert_eq!(
        generate_managed_mcp_config(&workspace),
        expected_args,
        "re-running bootstrap must preserve one operator flag and workspace binding"
    );

    // Launch outside any checkout, without initialize metadata or payload
    // selectors: only the generated argv can supply workspace authority.
    let mut client = spawn_generated_server(&workspace, &workspace.home, &args);
    // Generated operator authority must reach a governed tool.
    assert_run_list_empty(&mut client);

    // The advertised schema must tell this session the truth: it is bound, so
    // the selector is optional here.
    assert_selector_optional(&mut client, "orbit_task_update");

    // A managed session must update a task without naming a workspace.
    let launch = "Routed by the session's launch binding";
    assert_summary_update(&mut client, &task_id, launch, json!({}));

    // An explicit selector for the bound workspace is accepted. Naming a
    // workspace that does not exist fails closed rather than falling back to
    // the binding.
    let explicit = json!({ "workspace": utf8(&workspace.work) });
    assert_summary_update(
        &mut client,
        &task_id,
        "Routed by an explicit selector",
        explicit,
    );
    assert_unregistered_selector_refused(&mut client, &task_id);
    drop(client);

    // The checkout-local CLI surface observes the same partition MCP wrote to.
    assert_eq!(
        cli_task_execution_summary(&workspace, &workspace.work, &task_id),
        "Routed by an explicit selector"
    );
}

/// ORB-11017: federated workspace calls route with a selector returned by the
/// federated list and reject a bare `ws_*` before forwarding. `orbit.task.show`
/// does not inherit the v1 id-only default in this namespace.
fn federated_mcp_serve_requires_the_machine_qualified_list_selector() {
    let workspace = McpWorkspace::init();
    let mut client = federated_client(&workspace);

    let listed = client.call_tool_ok("orbit_workspace_list", json!({}));
    let rows = array_of(&listed, "workspaces");
    let (machine_id, _) = machine_identity(&workspace.home);
    let local = rows
        .iter()
        .find(|row| row["machine_id"] == machine_id)
        .expect("the federated list includes the local workspace");
    let selector = local["selector"].as_str().expect("host-qualified selector");
    let local_workspace_id = local["id"].as_str().expect("workspace ID");
    assert_eq!(
        selector,
        format!("{machine_id}/{local_workspace_id}"),
        "federated list selectors identify both the host and workspace"
    );
    let routed = client.call_tool_ok("orbit_task_list", json!({ "workspace": selector }));
    assert!(
        routed["tasks"].is_array(),
        "host-qualified selector routes: {routed}"
    );

    // An id-only call routes by the id's prefix [ORB-14449]; it is never
    // read as a minted selector.
    client.assert_tool_error(
        "orbit_task_show",
        json!({ "id": "ORB-00001" }),
        "unknown_task_prefix",
    );

    // An unqualified selector must fail before forwarding.
    client.assert_tool_error(
        "orbit_task_show",
        json!({ "id": "ORB-00001", "workspace": local_workspace_id }),
        "unknown_selector",
    );

    // An unqualified selector must fail before forwarding.
    client.assert_tool_error(
        "orbit_task_list",
        json!({ "workspace": local_workspace_id }),
        "unknown_selector",
    );
}

fn federated_client(workspace: &McpWorkspace) -> McpClient {
    let mut command = workspace.cmd();
    command.args(argv("mcp serve --mode federated"));
    handshake(&mut command, "federated-roundtrip", None)
}

#[test]
fn federated_taskless_act_uses_host_workspace_from_replica_and_owner_binding() {
    let workspace = McpWorkspace::init_replica_of("hm_remote_owner");
    let owned = workspace.scratch("owned-checkout");
    init_checkout(&workspace.home, &owned, "act-owner");
    let other = workspace.scratch("other-checkout");
    init_checkout(&workspace.home, &other, "other-owner");
    let mut discovery = federated_client(&workspace);
    let listing = discovery.call_tool_ok("orbit_workspace_list", json!({}));
    let rows = listing["workspaces"].as_array().expect("workspace list");
    let selector = |name: &str| -> String {
        rows.iter()
            .find(|row| row["name"] == name)
            .expect("workspace row")["selector"]
            .as_str()
            .expect("selector")
            .to_string()
    };
    let replica = selector("mcp-roundtrip");
    let owner = selector("act-owner");
    let other_owner = selector("other-owner");
    let owner_id = owner.split('/').next_back().expect("workspace id");
    drop(discovery);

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
    let connect = |selector: &str| {
        let mut command = workspace.cmd();
        command.args(argv("mcp serve --mode federated --operator"));
        handshake(&mut command, "federated-act-test", Some(selector))
    };
    let mut missing = connect(&replica);
    let error = missing.call_tool_err("orbit_decision", input.clone());
    assert!(error.to_string().contains("acts.host_workspace"), "{error}");
    drop(missing);

    workspace.run_ok(&["config", "set", "--global", "acts.host_workspace", owner_id]);
    let mut replica_client = connect(&replica);
    let raised = replica_client.call_tool_ok("orbit_decision", input.clone());
    assert_eq!(raised["gate"], "act_request", "{raised}");
    let holder = raised["task_id"].as_str().expect("holder id");
    let shown =
        replica_client.call_tool_ok("orbit_task_show", json!({"id":holder, "workspace":owner}));
    assert!(
        shown["tags"]
            .as_array()
            .expect("tags")
            .iter()
            .any(|tag| tag == "act-request"),
        "{shown}"
    );
    drop(replica_client);

    let mut owner_client = connect(&other_owner);
    let mut owner_input = input;
    owner_input["question"] = json!("Post an owner notice?");
    let raised = owner_client.call_tool_ok("orbit_decision", owner_input);
    assert_eq!(raised["gate"], "act_request", "{raised}");
    let holder = raised["task_id"].as_str().expect("owner holder id");
    let shown = owner_client.call_tool_ok(
        "orbit_task_show",
        json!({"id":holder, "workspace":other_owner}),
    );
    assert!(
        shown["tags"]
            .as_array()
            .expect("tags")
            .iter()
            .any(|tag| tag == "act-request"),
        "{shown}"
    );
}

/// A model-free call must use the owner session's write actor, just like tasks.
#[test]
fn federated_friction_add_and_update_use_session_provenance() {
    let workspace = McpWorkspace::init();
    let mut client = federated_client(&workspace);
    let listed = client.call_tool_ok("orbit_workspace_list", json!({}));
    let selector = array_of(&listed, "workspaces")[0]["selector"]
        .as_str()
        .expect("qualified workspace selector")
        .to_string();
    let task_input = json!({
        "workspace": selector, "title": "Friction route comparison", "complexity": "low",
        "description": "Compare attribution over the same model-free federated session"
    });
    let task = client.call_tool_ok("orbit_task_add", task_input.clone());
    let input = json!({
        "workspace": selector, "action": "add", "body": "Federated friction reproduction",
        "during_task": task["id"]
    });
    let record = &client.call_tool_ok("orbit_friction", input.clone());
    let _ = writeln!(
        std::io::stderr(),
        "task {task_input}: {task}; friction {input}"
    );
    assert_eq!(record["model"], task["created_by"]);
    assert!(
        record["model"]
            .as_str()
            .is_some_and(|model| !model.is_empty())
    );
    let updated = client.call_tool_ok(
        "orbit_friction",
        json!({
            "workspace": selector, "action": "update", "id": record["id"],
            "status": "triaged", "body": "Federated update succeeded"
        }),
    );
    assert_eq!(updated["model"], record["model"]);
    assert_eq!(updated["status"], "triaged");
    assert_eq!(updated["body"], "Federated update succeeded");
    drop(client);
    let show = format!("friction show {} --json", id_of(&updated));
    let stored = stdout_json(&workspace.run_ok(&argv(&show)));
    assert_eq!(stored["body"], updated["body"]);
    assert_eq!(stored["model"], task["created_by"]);
}

#[test]
fn federated_attention_reads_a_replica_only_host_without_a_workspace() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::federated_attention_reads_a_replica_only_host_without_a_workspace",
    ) {
        return;
    }
    let workspace = McpWorkspace::init_replica_of("hm_remote_owner");
    let (machine_id, _) = machine_identity(&workspace.home);
    let mut client = federated_client(&workspace);
    let listing = client.call_tool_ok("orbit_workspace_list", json!({}));
    let selector = listing["workspaces"][0]["selector"].as_str().unwrap();

    // A named workspace already succeeds on this replica. Omitting it must
    // read the same checkout, rather than requiring control-plane authority.
    let scoped = client.call_tool_ok(
        "orbit_attention",
        json!({"workspace": selector, "kind": "notice_open"}),
    );
    let unbound = client.call_tool_ok("orbit_attention", json!({"kind": "notice_open"}));
    for response in [&scoped, &unbound] {
        assert_eq!(response["hosts"].as_array().unwrap().len(), 1, "{response}");
        assert_eq!(response["hosts"][0]["machine_id"], machine_id, "{response}");
        assert_eq!(
            response["hosts"][0]["reachability"], "reachable",
            "{response}"
        );
        assert_eq!(response["items"], json!([]), "{response}");
        assert!(
            response["degraded"]
                .as_array()
                .unwrap()
                .iter()
                .all(|entry| {
                    entry["code"] == "source_unavailable"
                        && entry["scope"] == "host:hm_remote_owner"
                }),
            "only the unconfigured owner may be unread: {response}"
        );
    }
    assert_eq!(
        unbound["filters"]["workspace"],
        scoped["filters"]["workspace"]
    );
    let bare = client.call_tool_ok("orbit_attention", json!({}));
    assert_eq!(bare["hosts"][0]["reachability"], "reachable", "{bare}");
    assert_eq!(bare["filters"]["workspace"], scoped["filters"]["workspace"]);

    // The ordinary bound server still answers this checkout and refuses a
    // request to widen its scope.
    let mut bound = workspace.serve();
    let response = bound.call_tool_ok("orbit_attention", json!({"kind": "notice_open"}));
    assert_eq!(response["items"], json!([]), "{response}");
    bound.assert_tool_error(
        "orbit_attention",
        json!({"all": true}),
        "scope_not_permitted",
    );
}

fn machine_identity(home: &Path) -> (String, String) {
    let parsed: toml::Value = toml::from_str(
        &std::fs::read_to_string(home.join(".orbit").join("config.toml"))
            .expect("read config.toml"),
    )
    .expect("parse config.toml");
    let machine = &parsed["machine"];
    (
        machine["id"].as_str().expect("machine.id").to_string(),
        machine["name"].as_str().expect("machine.name").to_string(),
    )
}

/// Register host `hm_remote` behind an SSH target the stub refuses; returns
/// the stub's invocation log.
fn register_unreachable_remote_host(workspace: &McpWorkspace) -> PathBuf {
    std::fs::write(
        workspace.home.join(".orbit/hosts.toml"),
        "schema_version = 1\n\n[[hosts]]\nname = \"remote\"\nmachine_id = \"hm_remote\"\n\
         ssh = \"orbit-missing-host\"\ntask_prefix = \"RM\"\n",
    )
    .expect("write host file");
    workspace.ssh_log()
}

fn plant_ssh_stub(bin: &Path, log: &Path) {
    plant_agent_cli_stub(bin, "ssh");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 1\n",
        log.display()
    );
    std::fs::write(bin.join("ssh"), script).expect("write ssh stub");
}

/// Local-only federation routes in-process.
fn local_federation_row() {
    let workspace = McpWorkspace::init();
    let (machine_id, machine_name) = machine_identity(&workspace.home);
    let ssh_log = workspace.ssh_log();
    let mut client = federated_client(&workspace);
    let listed = client.call_tool_ok("orbit_workspace_list", json!({}));
    let rows = array_of(&listed, "workspaces");
    assert_eq!(
        rows.len(),
        1,
        "local-only membership lists this machine: {listed}"
    );
    let row = &rows[0];
    assert_eq!(row["machine_id"], machine_id);
    assert_eq!(row["machine_name"], machine_name);
    assert_eq!(row["reachability"], "reachable");
    assert_eq!(row["checkout_health"], "active");
    assert!(
        row["capabilities"]
            .as_array()
            .is_some_and(|caps| caps.iter().any(|cap| cap == "control_plane")),
        "owner checkout advertises control_plane: {row}"
    );
    let selector = row["selector"].as_str().expect("selector");
    assert_eq!(
        selector,
        format!("{machine_id}/{}", row["id"].as_str().expect("id"))
    );
    client.call_tool_ok("orbit_task_list", json!({ "workspace": selector }));
    let with_crews = client.call_tool_ok("orbit_workspace_list", json!({ "include": ["crews"] }));
    let crews = &with_crews["workspaces"][0]["crews"];
    assert_eq!(
        crews["workspace_id"], row["id"],
        "the local row carries crews its own machine resolved: {with_crews}"
    );
    assert!(crews["crews"].is_array(), "{with_crews}");
    assert_no_ssh(&ssh_log, "local federated routing must not spawn SSH");
}

/// A successful read still returns its document when the audit sink fails.
/// Both server compositions must deliver the warning only on that response.
fn read_audit_warning_reaches_the_client_once() {
    let workspace = McpWorkspace::init();
    let mut direct = workspace.serve();
    let mut federated = federated_client(&workspace);
    let listed = federated.call_tool_ok("orbit_workspace_list", json!({}));
    let selector = listed["workspaces"][0]["selector"].as_str().unwrap();
    let db = Connection::open(workspace.home.join(".orbit/orbit.db")).unwrap();
    for (client, input) in [
        (&mut direct, json!({})),
        (&mut federated, json!({"workspace": selector})),
    ] {
        let expected = client.call_tool_ok("orbit_task_list", input.clone());
        db.execute_batch(
            "CREATE TRIGGER refuse_read_audit BEFORE INSERT ON audit_events
             WHEN NEW.tool_name = 'orbit.task.list'
             BEGIN SELECT RAISE(ABORT, 'fixture audit refusal'); END;",
        )
        .unwrap();
        let result = client.call_tool("orbit_task_list", input.clone());
        db.execute_batch("DROP TRIGGER refuse_read_audit").unwrap();
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(result["structuredContent"], expected);
        assert!(
            result["_meta"]["orbit"]["audit_warning"]
                .as_str()
                .is_some_and(|warning| warning.contains("audit")),
            "missing warning for {input}: {result}"
        );
        assert!(!result.to_string().contains("fixture audit refusal"));
        let next = client.call_tool("orbit_task_list", input);
        assert_eq!(next["isError"], false, "{next}");
        assert!(next["_meta"]["orbit"]["audit_warning"].is_null(), "{next}");
    }
}

/// ORB-11048: in-process federation must preserve the outer MCP call's audit
/// evidence while retaining the accepting server's trusted session fields.
fn direct_and_federated_local_calls_record_equivalent_audit_contexts() {
    let workspace = McpWorkspace::init();
    let (machine_id, machine_name) = machine_identity(&workspace.home);

    let mut direct = workspace.serve();
    direct.call_tool_ok("orbit_task_list", json!({}));
    drop(direct);

    let mut federated = federated_client(&workspace);
    let listed = federated.call_tool_ok("orbit_workspace_list", json!({}));
    let selector = listed["workspaces"][0]["selector"]
        .as_str()
        .expect("local selector");
    federated.call_tool_ok("orbit_task_list", json!({ "workspace": selector }));
    drop(federated);

    let rows = audit_rows(&workspace, &["--tool", "orbit.task.list"]);
    let rows = rows.as_array().expect("audit row array");
    assert_eq!(rows.len(), 2, "one direct and one federated call: {rows:?}");

    let direct_row = rows
        .iter()
        .find(|row| row["self_reported_actor"] == "orbit-mcp-roundtrip-test")
        .expect("direct audit row preserves initialize actor");
    let federated_row = rows
        .iter()
        .find(|row| row["self_reported_actor"] == "federated-roundtrip")
        .expect("federated audit row preserves initialize actor");
    let direct_trace = direct_row["trace_id"].as_str().expect("direct trace");
    let federated_trace = federated_row["trace_id"].as_str().expect("federated trace");
    assert_ne!(direct_trace, federated_trace);

    for row in [direct_row, federated_row] {
        assert_eq!(row["caller_machine_id"], machine_id);
        assert_eq!(row["caller_machine_name"], machine_name);
        assert_eq!(row["process_machine_id"], machine_id);
        assert_eq!(row["process_machine_name"], machine_name);
        assert_eq!(row["transport"], "local");
        assert_eq!(row["effective_capabilities"], json!(["agent"]));
    }
}

/// ORB-14448: federated serve reads its remotes from the host file `orbit
/// host` writes, and refuses to choose while the legacy file also exists.
fn federated_mcp_serve_reads_the_host_file_and_refuses_both_host_files() {
    let workspace = McpWorkspace::init();
    let ssh_log = register_unreachable_remote_host(&workspace);

    let mut client = federated_client(&workspace);
    let listed = client.call_tool_ok("orbit_workspace_list", json!({}));
    let remote = array_of(&listed, "workspaces")
        .iter()
        .find(|row| row["machine_id"] == "hm_remote")
        .unwrap_or_else(|| panic!("registered host is listed: {listed}"));
    assert_eq!(remote["reachability"], "unreachable");
    assert!(
        std::fs::read_to_string(&ssh_log).is_ok_and(|log| log.contains("orbit-missing-host")),
        "the registered host's SSH target is the one dialed"
    );
    drop(client);

    std::fs::write(
        workspace.home.join(".orbit/mcp-destinations.toml"),
        "[[destinations]]\nssh = \"orbit-missing-host\"\nmachine_id = \"hm_remote\"\n",
    )
    .expect("write legacy destinations");
    let output = workspace.run(&["mcp", "serve", "--mode", "federated"]);
    assert!(!output.status.success(), "both host files must fail closed");
    let stderr = stderr(&output);
    assert!(
        stderr.contains("host_file_conflict")
            && stderr.contains("hosts.toml")
            && stderr.contains("mcp-destinations.toml"),
        "the refusal names both files: {stderr}"
    );
}

/// ORB-28043: a remote-workspace attention call is routed through
/// `routed_client`, whose fan-out holds only remote destinations. The reading
/// host never enters that fan-out, and the unreachable holder stays visible.
fn routed_remote_attention_reports_the_unreachable_holder_not_the_reader() {
    let workspace = McpWorkspace::init();
    // The SSH stub is planted on PATH with the host file, before the run.
    let ssh_log = register_unreachable_remote_host(&workspace);
    let output = workspace.run(&argv(
        "--workspace hm_remote/ws_remote tool run orbit.attention --input {}",
    ));
    assert!(
        std::fs::read_to_string(&ssh_log).is_ok_and(|log| log.contains("orbit-missing-host")),
        "the routed call must dial the remote holder: {}",
        stderr(&output)
    );
    let response = stdout_json(&output);
    let hosts = array_of(&response, "hosts");
    assert_eq!(
        hosts.len(),
        1,
        "the fan-out holds only the remote: {response}"
    );
    assert_eq!(hosts[0]["machine_id"], "hm_remote", "{response}");
    let unreachable = "unreachable_destination";
    assert_eq!(hosts[0]["reachability"], unreachable, "{response}");
    // The unreachable holder is degraded and listed as a host_unhealthy item.
    assert_record_field(&response, "degraded", "code", json!(unreachable));
    assert!(
        array_of(&response, "items").iter().any(|item| {
            item["host"]["machine_id"] == "hm_remote" && item["kind"] == "host_unhealthy"
        }),
        "the unreachable holder is a host_unhealthy item: {response}"
    );
}

/// ORB-10967 / ORB-10961: generated argv binds the logical registry ID even
/// from a linked worktree whose checkout identity diverged from that ID.
#[test]
fn managed_mcp_config_routes_a_linked_worktree_by_its_logical_workspace_id() {
    let workspace = McpWorkspace::init_with_workspace_name("orbit-5c61b3");

    // Diverge the logical registry ID from the checkout identity that keys the
    // coordination task registry, then generate the integration, so the config
    // is written for the diverged logical ID.
    diverge_registry_id(&workspace, "ws_orbit-5c61b3");
    let identity = std::fs::read_to_string(workspace.work.join(".orbit").join("config.yaml"))
        .expect("read checkout identity");
    assert!(
        identity.contains("ws_orbit-5c61b3"),
        "checkout identity must keep the pre-divergence ID: {identity}"
    );

    let task_id = author_task(&workspace, "Linked worktree routing");
    // `orbit mcp init` is the agent-authority generation path; it resolves the
    // binding from the registry rather than from the checkout's own identity.
    let args = generate_agent_mcp_config(&workspace);
    assert_eq!(
        args,
        argv("mcp serve --workspace ws_legacy-logical"),
        "the generated config must bind the logical registry ID, not the checkout identity"
    );

    let worktree = add_linked_worktree(&workspace.work);
    let mut client = spawn_generated_server(&workspace, &worktree, &args);
    let summary = "Routed from a linked worktree";
    assert_summary_update(&mut client, &task_id, summary, json!({}));
    drop(client);

    // The `orbit tool run` fallback from the worktree observes the same write:
    // both surfaces address one partition.
    assert_eq!(
        cli_task_execution_summary(&workspace, &worktree, &task_id),
        summary
    );
}

/// ORB-11117: a managed MCP child launched without `--workspace` still uses
/// the trusted envelope selector. A general-purpose client that omits
/// `_meta.orbit.workspace` must not see workspace-required.
fn managed_mcp_env_binding_updates_without_a_workspace_argument() {
    let workspace = McpWorkspace::init();
    let (task_id, worktree) = worktree_task_fixture(&workspace, "Managed envelope MCP routing");
    write_shadow_worktree_identity(&worktree);

    let mut client = spawn_unbound_worktree_server(&workspace, &worktree, Some("ws_mcp-roundtrip"));

    assert_selector_optional(&mut client, "orbit_task_update");
    let summary = "Routed by the managed envelope";
    assert_summary_update(&mut client, &task_id, summary, json!({}));

    let friction = client.call_tool_ok(
        "orbit_friction",
        json!({"action": "add", "body": "Managed MCP envelope routed friction add.", "model": "codex", }),
    );
    assert!(
        friction.get("id").and_then(Value::as_str).is_some(),
        "friction add must persist through the envelope binding: {friction}"
    );

    // The read path must use the same canonical workspace.
    let listed_tasks = client.call_tool_ok("orbit_task_list", json!({ "limit": 10 }));
    assert_record_field(&listed_tasks, "tasks", "id", json!(task_id));
    for tool in ["orbit.task.update", "orbit.friction.add", "orbit.task.list"] {
        assert_eq!(
            latest_tool_audit_workspace(&workspace, tool).as_deref(),
            Some("ws_mcp-roundtrip"),
            "{tool}"
        );
    }

    assert_unregistered_selector_refused(&mut client, &task_id);
    drop(client);

    assert_eq!(
        cli_task_execution_summary(&workspace, &workspace.work, &task_id),
        summary
    );
    assert_no_shadow_task_store(&worktree);
}

/// A nested Codex server receives these names via its configured `env_vars`.
/// Exercise the real MCP entry point with the resulting managed environment:
/// an allowed task write succeeds, while an omitted tool is refused before
/// dispatch, and the write is audited as an agent action.
fn managed_codex_mcp_env_enforces_activity_tools_and_agent_actor_kind() {
    let workspace = McpWorkspace::init();
    let task_id = author_task(&workspace, "Managed Codex activity policy");
    let mut client = workspace.serve_with_args_and_env(
        &[],
        &[
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_RUN_ID", "jrun-codex-policy-test"),
            ("ORBIT_AGENT_NAME", "codex"),
            ("ORBIT_AGENT_MODEL", "gpt-6-sol"),
            ("ORBIT_TASK_ACTOR_KIND", "agent"),
            (
                "ORBIT_ACTIVITY_TOOLS",
                "orbit.task.show,orbit.task.update,orbit.task.add",
            ),
        ],
    );

    // The session crew, not a tool-input model, attributes MCP and CLI writes.
    let opus = json!({ "model": "claude-opus-5-5" });
    let mcp_added = client.add_task_with("Managed MCP creator", opus.clone());
    let input = merged(
        json!({ "title": "Managed tool creator", "complexity": "low" }),
        opus,
    );
    let input = merged(input, json!({ "description": "Managed attribution" })).to_string();
    let cli_added = stdout_json(&orbit_ok(
        workspace
            .cmd()
            .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
            .env("ORBIT_AGENT_NAME", "codex")
            .env("ORBIT_AGENT_MODEL", "gpt-6-sol")
            .args(["tool", "run", "orbit.task.add", "--input", &input]),
    ));
    for added in [mcp_added, cli_added] {
        assert_eq!(added["created_by"], "codex", "{added}");
        assert_eq!(added["created_by_model"], "gpt-6-sol", "{added}");
    }

    assert_eq!(client.show_task(&task_id)["id"], task_id);
    let comment = json!({ "comment": "Allowed managed Codex write", "model": "codex" });
    assert_eq!(client.update_task(&task_id, comment)["id"], task_id);

    let denied = client.assert_tool_error(
        "orbit_search",
        json!({ "query": "policy test", "model": "codex" }),
        "policy_denied",
    );
    assert_message_parts(&denied, &["not in the activity allowlist"]);
    drop(client);

    let actor_kind: String = workspace
        .store()
        .query_row(
            "SELECT actor_kind FROM audit_events WHERE tool_name = 'orbit.task.update'
             ORDER BY rowid DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .expect("read managed task-write actor kind");
    assert_eq!(actor_kind, "agent");
}

/// ORB-11117: an inherited `ORBIT_WORKSPACE` without managed provenance is not
/// a launch binding.
fn unmanaged_orbit_workspace_env_does_not_bind_mcp() {
    let workspace = McpWorkspace::init();
    let mut command = workspace.cmd();
    command
        .env("ORBIT_WORKSPACE", "ws_mcp-roundtrip")
        .env("ORBIT_SESSION_ID", "inherited-inspection-id")
        .args(["mcp", "serve"]);
    let mut client = handshake(&mut command, "unmanaged-env", None);
    let unscoped = client.call_tool_err("orbit_task_list", json!({}));
    assert_message_parts(&unscoped, &["requires an explicit workspace selector"]);
}

/// A source-inspection provider has an Orbit invocation identity but no job
/// run. The MCP server it starts must bind before its first tool call.
fn managed_source_inspection_mcp_search_uses_the_dispatching_workspace() {
    let workspace = McpWorkspace::init();
    let task_id = author_task(&workspace, "Inspection binding search fixture");
    let mut command = workspace.cmd();
    command
        .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
        .env_remove("ORBIT_RUN_ID")
        .env("ORBIT_SESSION_ID", "inspection-invocation")
        .env("ORBIT_WORKSPACE", "ws_mcp-roundtrip")
        .env("PATH", McpWorkspace::stub_bin_dir(&workspace.home))
        .args(["mcp", "serve"]);
    let mut client = handshake(&mut command, "inspection-provider", None);

    // The inspection session must advertise workspace as optional.
    assert_selector_optional(&mut client, "orbit_search");
    let query = json!({ "query": "Inspection binding search fixture", "model": "codex" });
    let found = client.call_tool_ok("orbit_search", query.clone());
    assert!(found.to_string().contains(&task_id), "{found}");
    assert_eq!(
        latest_tool_audit_workspace(&workspace, "orbit.search").as_deref(),
        Some("ws_mcp-roundtrip")
    );
    let conflicting = merged(query, json!({ "workspace": "ws_not_registered" }));
    let conflicting = client.call_tool_err("orbit_search", conflicting);
    assert_message_parts(&conflicting, &["ws_not_registered"]);
}

/// Author one task through the checkout-local CLI surface and return its ID.
fn author_task(workspace: &McpWorkspace, title: &str) -> String {
    add_task_cli(workspace, title, "Authored via the CLI fallback")
}

/// The two binding modes share a task authored in the checkout and a linked
/// worktree, but configure their registry and runtime identity independently.
fn worktree_task_fixture(workspace: &McpWorkspace, title: &str) -> (String, PathBuf) {
    let task_id = author_task(workspace, title);
    let worktree = add_linked_worktree(&workspace.work);
    (task_id, worktree)
}

/// Run the operator-facing bootstrap (`orbit workspace init --mcp`) and return
/// the exact argv the integration it generated launches Orbit with.
fn generate_managed_mcp_config(workspace: &McpWorkspace) -> Vec<String> {
    std::fs::create_dir_all(workspace.work.join(".claude")).expect("create .claude marker");
    workspace.run_ok(&[
        "workspace",
        "init",
        "--name",
        "mcp-roundtrip",
        "--force",
        "--mcp",
    ]);
    read_generated_claude_args(workspace)
}

/// Run the agent-authority registration (`orbit mcp init --claude`) and return
/// the argv the integration it generated launches Orbit with.
fn generate_agent_mcp_config(workspace: &McpWorkspace) -> Vec<String> {
    workspace.run_ok(&["mcp", "init", "--claude"]);
    read_generated_claude_args(workspace)
}

fn read_generated_claude_args(workspace: &McpWorkspace) -> Vec<String> {
    let claude_mcp: Value = serde_json::from_str(
        &std::fs::read_to_string(workspace.work.join(".mcp.json"))
            .expect("read generated claude mcp config"),
    )
    .expect("parse generated claude mcp config");
    claude_mcp["mcpServers"]["orbit"]["args"]
        .as_array()
        .expect("generated args array")
        .iter()
        .map(|value| value.as_str().expect("arg is a string").to_string())
        .collect()
}

/// Spawn the generated argv from `cwd` and complete the handshake a real
/// managed client performs: `clientInfo` only, no `_meta.orbit.workspace`.
fn spawn_generated_server(workspace: &McpWorkspace, cwd: &Path, args: &[String]) -> McpClient {
    let mut command = McpWorkspace::orbit_command(cwd, &workspace.home);
    handshake(command.args(args), "managed-executor", None)
}

/// Write `summary` with `extra` inputs over MCP and assert it is returned.
#[track_caller]
fn assert_summary_update(client: &mut McpClient, task_id: &str, summary: &str, extra: Value) {
    let input = merged(
        json!({ "execution_summary": summary, "model": "codex" }),
        extra,
    );
    let updated = client.update_task(task_id, input);
    assert_eq!(updated["execution_summary"], summary, "{updated}");
}

/// A bound session refuses an update naming a workspace that is not registered.
fn assert_unregistered_selector_refused(client: &mut McpClient, task_id: &str) {
    let input = json!({ "id": task_id, "workspace": "ws_not_registered", "model": "codex" });
    let rejected = client.call_tool_err("orbit_task_update", input);
    assert_message_parts(&rejected, &["ws_not_registered"]);
}

/// Read one task's execution summary back through the CLI surface at `cwd`.
fn cli_task_execution_summary(workspace: &McpWorkspace, cwd: &Path, task_id: &str) -> String {
    let input = json!({ "id": task_id });
    let line = format!("tool run orbit.task.show --input {input} --fields id,execution_summary");
    let shown = stdout_json(&cli_ok(cwd, &workspace.home, &argv(&line)));
    assert_eq!(shown["id"], json!(task_id));
    shown["execution_summary"]
        .as_str()
        .expect("execution summary")
        .to_string()
}

/// Launch from a linked worktree with a client that sends no initialize
/// workspace metadata. `managed_selector` supplies the trusted run envelope
/// only for the managed-binding case.
fn spawn_unbound_worktree_server(
    workspace: &McpWorkspace,
    cwd: &Path,
    managed_selector: Option<&str>,
) -> McpClient {
    let mut command = McpWorkspace::orbit_command(cwd, &workspace.home);
    if let Some(selector) = managed_selector {
        command
            .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
            .env("ORBIT_RUN_ID", "jrun-managed-mcp")
            .env("ORBIT_WORKSPACE", selector);
    }
    handshake(command.args(["mcp", "serve"]), "managed-executor", None)
}

fn write_shadow_worktree_identity(worktree: &Path) {
    let orbit_dir = worktree.join(".orbit");
    std::fs::create_dir_all(&orbit_dir).expect("worktree local orbit");
    std::fs::write(
        orbit_dir.join("config.yaml"),
        "schema_version: 1\nworkspace_id: daniel-e9c542\n",
    )
    .expect("shadow worktree identity");
}

fn assert_no_shadow_task_store(worktree: &Path) {
    assert!(
        !worktree.join(".orbit/tasks").exists(),
        "managed routing must not create a worktree-local shadow task store"
    );
}

fn latest_tool_audit_workspace(workspace: &McpWorkspace, tool_name: &str) -> Option<String> {
    let connection = workspace.store();
    connection
        .query_row(
            "SELECT workspace_id FROM audit_events
             WHERE tool_name = ?1 AND workspace_id IS NOT NULL
             ORDER BY rowid DESC LIMIT 1",
            [tool_name],
            |row| row.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
}

/// The advertised `workspace` selector documentation for one listed tool.
fn tool_workspace_description(listed: &Value, tool_name: &str) -> String {
    let properties = &find_tool(tools_array(listed), tool_name)["inputSchema"]["properties"];
    properties["workspace"]["description"]
        .as_str()
        .expect("selector carries routing guidance")
        .to_string()
}

/// ORB-10961 / ORB-10952: task reads follow their ID past a divergent worktree
/// identity; other workspace-scoped tools still require registered selectors.
fn task_show_is_global_by_default_across_tool_run_and_mcp() {
    let workspace = McpWorkspace::init_with_workspace_name("orbit-5c61b3");

    diverge_registry_id(&workspace, "ws_orbit-5c61b3");

    let elsewhere = workspace.home.join("elsewhere");
    init_checkout(&workspace.home, &elsewhere, "mcp-elsewhere");

    let task_id = add_task_cli(
        &workspace,
        "Owned despite runtime identity ws_orbit-5c61b3",
        "Addressed by ID from a linked worktree and a foreign cwd",
    );
    let show_input = json!({ "id": task_id, "model": "codex" }).to_string();

    let worktree = add_linked_worktree(&workspace.work);
    let scratch = workspace.scratch("scratch");

    for cwd in [&worktree, &elsewhere, &scratch] {
        let mut command = McpWorkspace::orbit_command(cwd, &workspace.home);
        let show = argv("tool run orbit.task.show --input");
        command
            .env("RUST_LOG", TASK_SHOW_STDERR_LOG_FILTER)
            .args(show)
            .arg(&show_input);
        let output = orbit_ok(&mut command);
        let stderr = stderr(&output);
        assert!(
            !stderr.contains("ws_orbit-5c61b3"),
            "tool run must not promote the runtime identity into a selector from {}: {stderr}",
            cwd.display()
        );
        assert_owned_by_legacy_logical(&stdout_json(&output), &task_id);
    }

    let invalid = (
        "no-such-workspace",
        "an invalid explicit selector must be named",
    );
    let runtime_id = (
        "ws_orbit-5c61b3",
        "an explicit runtime identity remains fail-closed",
    );
    for (selector, why) in [invalid, runtime_id] {
        let input = json!({ "id": task_id, "workspace": selector, "model": "codex" });
        let line = format!("tool run orbit.task.show --input {input}");
        let refused = cli(&scratch, &workspace.home, &argv(&line));
        assert!(!refused.status.success(), "{why}");
        let refused_stderr = stderr(&refused);
        assert!(refused_stderr.contains(selector), "{why}: {refused_stderr}");
    }

    let serve = |cwd: &Path, name: &str, bound: Option<&str>| {
        serve_mcp_from(
            cwd,
            &workspace.home,
            McpClient::initialize_params(name, bound),
        )
    };
    let mut client = serve(&worktree, "managed-executor", Some("ws_orbit-5c61b3"));
    let task_show = client.listed_tool("orbit_task_show");
    let description = task_show["description"].as_str().expect("description");
    assert!(
        description.contains("globally unique"),
        "advertised help must say id is globally resolved: {description}"
    );
    let workspace_help = task_show["inputSchema"]["properties"]["workspace"]["description"]
        .as_str()
        .expect("optional workspace filter advertised");
    assert_eq!(
        workspace_help, SHARED_WORKSPACE_DESCRIPTION,
        "task.show uses the shared workspace description: {workspace_help}"
    );
    assert!(
        !workspace_help.contains("_meta.orbit.workspace"),
        "session-default copy would make clients inject ambient identity: {workspace_help}"
    );

    assert_owned_by_legacy_logical(&client.show_task(&task_id), &task_id);

    let listed_err = client.call_tool_err("orbit_task_list", json!({}));
    assert_message_parts(&listed_err, &["ws_orbit-5c61b3"]);
    drop(client);

    let mut client = serve(&scratch, "no-initialize-workspace", None);
    let shown = client.show_task(&task_id);
    assert_eq!(shown["id"], json!(task_id));
    let unscoped = client.call_tool_err("orbit_task_list", json!({}));
    let guidance = [
        "requires an explicit workspace selector",
        "orbit_workspace_list",
    ];
    assert_message_parts(&unscoped, &guidance);
    assert_message_parts(&unscoped, &["orbit workspace init"]);
    drop(client);

    let mut client = serve(&scratch, "other-session", Some(utf8(&elsewhere)));
    let shown = client.show_task(&task_id);
    let why = "id-only show must ignore a session bound to another workspace";
    assert_eq!(shown["id"], json!(task_id), "{why}: {shown}");
    let foreign = json!({ "id": task_id, "workspace": utf8(&elsewhere) });
    let missed = client.call_tool_err("orbit_task_show", foreign);
    assert!(
        message_contains(&missed, &task_id),
        "an explicit foreign workspace must filter: {missed}"
    );
}

/// The task this scenario authored, reported under its diverged registry ID.
#[track_caller]
fn assert_owned_by_legacy_logical(shown: &Value, task_id: &str) {
    assert_eq!(shown["id"], json!(task_id), "{shown}");
    assert_eq!(shown["workspace"]["id"], "ws_legacy-logical", "{shown}");
    assert_eq!(shown["workspace"]["name"], "orbit-5c61b3", "{shown}");
}

/// ORB-10968: foreign host-local crews stay readable verbatim over CLI and
/// local/SSH MCP, with an unresolved marker. Dispatch still fails closed.
fn task_read_surfaces_tolerate_a_crew_this_host_does_not_define() {
    let workspace = McpWorkspace::init();
    let config_path = workspace.home.join(".orbit").join("config.toml");
    let baseline = std::fs::read_to_string(&config_path).expect("read the seeded config");

    // Author the task while the crew exists, the way its owning machine would.
    std::fs::write(
        &config_path,
        format!("{baseline}\n[crews.remote-only]\nprovider = \"codex\"\nmodel = \"gpt-6-sol\"\n"),
    )
    .expect("define the authoring host's crew");
    let title = "Authored against a crew only the other host defines";
    let add_input = json!({
        "title": title, "description": title, "workspace": utf8(&workspace.work),
        "complexity": "low", "crew": "remote-only", "model": "codex",
    });
    let task_id = id_of(&stdout_json(
        &workspace.tool_ok("orbit.task.add", add_input),
    ));

    // Serve it from a host that never had that crew.
    std::fs::write(&config_path, &baseline).expect("drop the crew from this host");
    let show_input = json!({ "id": task_id, "model": "codex" }).to_string();

    // (1) CLI tool-run, from a directory outside any workspace, so the read
    // also goes through the global id lookup.
    let scratch = workspace.scratch("scratch");
    // `--full` because tool-run projects a minimal task shape by default, and
    // the crew fields are what this asserts.
    let show = [
        "tool",
        "run",
        "orbit.task.show",
        "--full",
        "--input",
        &show_input,
    ];
    assert_unresolved_crew_projection(&stdout_json(&cli_ok(&scratch, &workspace.home, &show)));

    // (2) A local MCP session bound to the workspace.
    let mut client = workspace.serve();
    assert_unresolved_crew_projection(&client.show_task(&task_id));
    let listed = client.call_tool_ok(
        "orbit_task_list",
        json!({ "workspace": utf8(&workspace.work) }),
    );
    assert_record_field(&listed, "tasks", "id", json!(task_id));
    drop(client);

    // (3) The SSH-marked remote session that first hit this (four failed
    // `orbit.task.show` calls in one session).
    let (mut client, _) = workspace.remote_from_scratch("remote-crew-roundtrip");
    assert_unresolved_crew_projection(&client.show_task(&task_id));
    drop(client);

    // Execution still fails closed: starting the task needs a crew this host
    // can actually dispatch to.
    let start_input = json!({ "id": task_id, "status": "in_progress" });
    let started = workspace.run(&argv(&format!(
        "tool run orbit.task.update --input {start_input}"
    )));
    assert!(
        !started.status.success(),
        "start must not tolerate the crew"
    );
    let stderr = stderr(&started);
    assert!(
        stderr.contains("remote-only") && stderr.contains("not defined"),
        "start must fail with the actionable crew-validation error: {stderr}"
    );
}

/// The tolerant read contract: the stored crew stays verbatim, the resolved
/// projection is withheld rather than guessed, and the reason is reported as a
/// non-fatal field.
fn assert_unresolved_crew_projection(shown: &Value) {
    assert_eq!(
        shown["crew"],
        json!("remote-only"),
        "the raw stored crew stays visible: {shown}"
    );
    assert!(
        shown.get("resolved_crew").is_none() && shown.get("crew_model").is_none(),
        "an unresolvable crew must not be projected: {shown}"
    );
    assert!(
        shown["crew_unresolved"]
            .as_str()
            .is_some_and(|reason| reason.contains("remote-only")),
        "the unresolved marker must name the crew: {shown}"
    );
}

fn serve_mcp_from(cwd: &Path, home: &Path, initialize: Value) -> McpClient {
    let child = McpWorkspace::orbit_command(cwd, home)
        .args(["mcp", "serve"])
        .spawn_piped();
    McpClient::initialized(child, initialize).0
}

/// ORB-10963: real Bubblewrap EROFS mounts preserve CLI/MCP reads and WAL data
/// while the linked checkout stays writable; permissions alone cannot prove it.
#[cfg(target_os = "linux")]
#[test]
fn readonly_state_mount_keeps_cli_and_mcp_reads_observational() {
    if let Some(detail) = bubblewrap_mount_namespaces_unavailable() {
        // Some nested container runners and agent lanes deny user/mount
        // namespaces. The production behavior remains covered by the focused
        // store and dispatch tests; an unrestricted Linux host executes this
        // path.
        orbit_exec::report_bwrap_deferral(
            "readonly_state_mount_keeps_cli_and_mcp_reads_observational",
            &detail,
        );
        return;
    }

    let workspace = McpWorkspace::init();
    let task_id = add_task_cli(
        &workspace,
        "Read-only managed fixture",
        "State is warmed before it is remounted read-only",
    );

    // Materialize every optional cache/import/index before the mount changes.
    // The assertions below still prove that opening and reading those stores
    // does not require a new sidecar, access-time, or audit write.
    let search = json!({ "query": "read-only managed fixture", "model": "codex" });
    let scoped_search = merged(search.clone(), json!({ "workspace": workspace.work }));
    workspace.tool_ok("orbit.search", scoped_search.clone());

    // Leave a committed registry write behind in the WAL, the state the mount
    // has to read through (ORB-12090). The holder pins the snapshot taken
    // before the next task is created, so nothing checkpoints that task back
    // into the main database file.
    let canonical_root = workspace.home.join(".orbit");
    let registry = canonical_root.join("tasks").join("index.sqlite");
    let registry_holder = hold_uncheckpointed_registry_snapshot(&registry);
    let wal_only_task_id = task_in_registry_wal(&workspace, &registry);

    let worktree = add_linked_worktree(&workspace.work);
    let workspace_state_root = workspace.work.join(".orbit");
    let protected_state = snapshot_fixture_state(&[&canonical_root, &workspace_state_root]);

    let ro = || {
        readonly_orbit_command(
            &worktree,
            &workspace.home,
            &canonical_root,
            &workspace_state_root,
        )
    };
    orbit_ok(ro().args(["tool", "list", "--json"]));

    for (name, input) in [
        (
            "orbit.task.show",
            json!({ "id": task_id, "model": "codex" }),
        ),
        (
            "orbit.task.show",
            json!({ "id": wal_only_task_id, "model": "codex" }),
        ),
        (
            "orbit.task.list",
            json!({ "workspace": workspace.work, "model": "codex" }),
        ),
        ("orbit.search", scoped_search),
    ] {
        orbit_ok(ro().args(rooted_tool_run(name, &canonical_root, input)));
    }

    // A mutating call reserves its audit record before it runs, so on this
    // mount the first write refused is the reservation in the canonical audit
    // database, for the CLI and the MCP route alike. The denial must name
    // that database and say it is not writable; nothing ran.
    let unpersisted = json!({ "id": task_id, "execution_summary": "must not persist" });
    let unpersisted = merged(unpersisted, json!({ "model": "codex" }));
    let mutation = ro()
        .args(rooted_tool_run(
            "orbit.task.update",
            &canonical_root,
            unpersisted.clone(),
        ))
        .output()
        .expect("attempt task mutation through the read-only mount");
    assert_readonly_reservation_refused("CLI", &canonical_root, &mutation);

    let mut child = ro();
    child.args(["mcp", "serve"]);
    // `ORBIT_ROOT` locates the canonical data root and the session selects
    // the registered checkout, while the server itself still runs from the
    // linked worktree like a managed executor.
    let initialize =
        McpClient::initialize_params("readonly-managed-executor", Some(utf8(&workspace.work)));
    let (mut client, initialized) = McpClient::initialized(child.spawn_piped(), initialize);
    assert_eq!(initialized["result"]["protocolVersion"], "2025-06-18");

    let listed = client.tools_list();
    assert!(listed["result"]["tools"].is_array(), "{listed}");
    assert_eq!(client.show_task(&task_id)["id"], task_id);
    assert_eq!(client.show_task(&wal_only_task_id)["id"], wal_only_task_id);
    let listed = client.call_tool_ok("orbit_task_list", json!({}));
    assert_record_field(&listed, "tasks", "id", json!(wal_only_task_id));
    assert_eq!(
        client.call_tool_ok("orbit_search", search)["mode"],
        "lexical"
    );
    let mutation = client.call_tool_err("orbit_task_update", unpersisted);
    assert_audit_database_not_writable(
        "MCP",
        &canonical_root,
        mutation["message"].as_str().unwrap_or_default(),
    );
    drop(client);

    assert_eq!(
        snapshot_fixture_state(&[&canonical_root, &workspace_state_root]),
        protected_state,
        "read-only CLI and MCP calls must leave canonical and workspace state unchanged"
    );
    drop(registry_holder);
}

/// CLI tool dispatch may request a writable runtime before it knows the tool
/// is a read. A denied, absent canonical partition must not refuse that read,
/// nor may the fallback silently allow a subsequent mutation.
#[cfg(unix)]
fn absent_unwritable_partition_keeps_cli_tool_reads_observational() -> bool {
    let workspace = McpWorkspace::init();
    let canonical_root = workspace.home.join(".orbit");
    let partitions = canonical_root.join("tasks/workspaces");
    let unbound_partition = partitions.join("ws_unbound-data-dir");
    assert!(
        !unbound_partition.exists(),
        "fixture must leave the unbound partition absent"
    );
    // Record writes require a registered workspace; remove the registered
    // workspace's empty partition directory so both reads and the denied
    // mutation target an absent partition under the unwritable parent.
    let workspace_config = std::fs::read_to_string(workspace.work.join(".orbit/config.yaml"))
        .expect("read workspace config");
    let partition_id = workspace_config
        .lines()
        .find_map(|line| line.strip_prefix("workspace_id:").map(str::trim))
        .filter(|id| !id.is_empty())
        .expect("workspace_id in checkout config.yaml")
        .to_string();
    let registered_partition = partitions.join(&partition_id);
    if registered_partition.exists() {
        std::fs::remove_dir_all(&registered_partition)
            .expect("clear empty registered partition before denying writes");
    }
    assert!(
        !registered_partition.exists(),
        "fixture must leave the registered partition absent"
    );
    // A writable probe cannot exercise the creation-denial path.
    let Some(original) = deny_dir_writes(&partitions, || {
        std::fs::create_dir(partitions.join("probe"))
    }) else {
        return false;
    };
    let before = snapshot_fixture_state(&[&partitions]);
    let rooted = |tool: &str, workspace_selector: Option<&str>, input: Value| {
        let mut args = rooted_tool_run(tool, &canonical_root, input);
        if let Some(selector) = workspace_selector {
            args.push("--workspace".to_string());
            args.push(selector.to_string());
        }
        workspace
            .cmd()
            .args(args)
            .output()
            .expect("run fixture orbit CLI")
    };
    let unbound_read = rooted("orbit.task.list", None, json!({ "model": "codex" }));
    let registered_read = rooted(
        "orbit.task.list",
        Some("mcp-roundtrip"),
        json!({ "model": "codex" }),
    );
    let title = "Must not persist";
    let add = json!({ "title": title, "description": title, "complexity": "low" });
    let mutation = rooted(
        "orbit.task.add",
        Some("mcp-roundtrip"),
        merged(add, json!({ "model": "codex" })),
    );
    let after = snapshot_fixture_state(&[&partitions]);
    std::fs::set_permissions(&partitions, original).expect("restore partition permissions");

    assert_command_succeeded(
        "read through an absent unbound denied partition",
        &unbound_read,
    );
    let unbound_read: Value = stdout_json(&unbound_read);
    assert_eq!(unbound_read["tasks"], json!([]));
    assert_command_succeeded(
        "read through an absent registered denied partition",
        &registered_read,
    );
    let registered_read: Value = stdout_json(&registered_read);
    assert_eq!(registered_read["tasks"], json!([]));
    assert_readonly_mutation_failed("CLI add", &canonical_root, &partition_id, &mutation);
    assert_eq!(
        after, before,
        "reads and refused writes must create no partition files or directories"
    );
    true
}

/// ORB-12097: scrub inherited worker authority before bwrap can forward it.
/// The unmounted sentinel stays writable, so only the scrub can protect it
/// against ORBIT_REGISTRY_ROOT outranking the explicit canonical --root.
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
    let sentinel_registry_root = sentinel.home.join(".orbit");
    let sentinel_before = snapshot_fixture_state(&[&sentinel_registry_root]);

    let workspace = McpWorkspace::init();
    let task_id = add_task_cli(&workspace, "Scrub regression fixture", "Guards ORB-12097");

    let worktree = add_linked_worktree(&workspace.work);
    let canonical_root = workspace.home.join(".orbit");
    let workspace_state_root = workspace.work.join(".orbit");

    // Present the sentinel exactly the way a managed Orbit run presents live
    // authority to every process it launches, including the test binary
    // itself. This complete body runs alone in an isolated child, so the
    // deliberate process-wide changes cannot reach sibling parent tests.
    let _ambient_authority = test_env::scoped([
        ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
        ("ORBIT_RUN_ID", Some("jrun-orb-12097-regression")),
        ("ORBIT_REGISTRY_ROOT", Some(utf8(&sentinel_registry_root))),
    ]);

    let mutation = readonly_orbit_command(
        &worktree,
        &workspace.home,
        &canonical_root,
        &workspace_state_root,
    )
    .args(rooted_tool_run(
        "orbit.task.update",
        &canonical_root,
        json!({ "id": task_id, "execution_summary": "must not persist", "model": "codex" }),
    ))
    .output()
    .expect("attempt task mutation with ambient managed-run authority present");

    assert_readonly_reservation_refused("CLI", &canonical_root, &mutation);
    assert_eq!(
        snapshot_fixture_state(&[&sentinel_registry_root]),
        sentinel_before,
        "the ambient ORBIT_REGISTRY_ROOT must never reach the sandboxed orbit child"
    );
}

/// Carry WAL reads on Unix hosts without mount namespaces by denying registry
/// file writes. Keep the mount case: permission bits still permit its denied
/// directory and sidecar creation paths.
#[cfg(unix)]
fn read_only_registry_files_keep_uncheckpointed_wal_reads_observational() -> bool {
    use std::os::unix::fs::PermissionsExt;

    let workspace = McpWorkspace::init();
    let registry = workspace.home.join(".orbit/tasks/index.sqlite");
    add_task_cli(
        &workspace,
        "Warmed before the registry files turn read-only",
        "Every commit here is checkpointed into the main database file",
    );

    let registry_holder = hold_uncheckpointed_registry_snapshot(&registry);
    let wal_only_task_id = task_in_registry_wal(&workspace, &registry);

    let registry_files: Vec<PathBuf> = ["", "-wal", "-shm"]
        .iter()
        .map(|suffix| PathBuf::from(format!("{}{suffix}", registry.display())))
        .collect();
    for file in &registry_files {
        std::fs::set_permissions(
            file,
            std::fs::Permissions::from_mode(read_only_fixture_mode(0o400)),
        )
        .unwrap_or_else(|error| panic!("make {} read-only: {error}", file.display()));
    }
    for file in &registry_files {
        match std::fs::OpenOptions::new().write(true).open(file) {
            Ok(_) => return false,
            Err(error) => assert_eq!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied,
                "verify write denial for {}: {error}",
                file.display()
            ),
        }
    }
    let before: Vec<Vec<u8>> = registry_files
        .iter()
        .map(|file| std::fs::read(file).expect("snapshot registry file"))
        .collect();

    let show = json!({ "id": wal_only_task_id, "model": "codex" });
    let shown = stdout_json(&workspace.tool_ok("orbit.task.show", show));
    assert_eq!(shown["id"], json!(wal_only_task_id));

    let after: Vec<Vec<u8>> = registry_files
        .iter()
        .map(|file| std::fs::read(file).expect("re-read registry file"))
        .collect();
    assert_eq!(
        after, before,
        "observing must not change the registry database, WAL, or SHM"
    );
    drop(registry_holder);
    true
}

/// Carry absent-semantic-index reads on Unix via creation denial at the
/// canonical state directory. Keep the stricter mount case: mode bits cannot
/// prove the same directory and sidecar write denial as EROFS.
#[cfg(unix)]
fn absent_global_semantic_index_keeps_read_only_cli_reads_observational() -> bool {
    let workspace = McpWorkspace::init();
    let task_id = add_task_cli(
        &workspace,
        "Readable without a global semantic index",
        "The canonical root never built one",
    );

    // The canonical root is not the checkout: nothing has run `orbit semantic
    // index` against it, so its optional index is absent.
    let canonical_root = workspace.home.join(".orbit");
    let state_dir = canonical_root.join("state");
    std::fs::create_dir_all(&state_dir).expect("canonical state directory");
    let semantic_db = state_dir.join("semantic.db");
    for suffix in ["", "-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", semantic_db.display()));
        if sidecar.exists() {
            std::fs::remove_file(&sidecar).expect("clear the unbuilt semantic index");
        }
    }

    let worktree = add_linked_worktree(&workspace.work);
    // A user that ignores the mode bits (typically root) cannot reproduce
    // the creation denial this fixture is about.
    let Some(original) = deny_dir_writes(&state_dir, || {
        std::fs::File::create(state_dir.join("probe")).map(|_| ())
    }) else {
        return false;
    };

    let from_worktree = |args: Vec<String>| {
        let mut command = McpWorkspace::orbit_command(&worktree, &workspace.home);
        orbit_ok(command.env("ORBIT_ROOT", &canonical_root).args(args))
    };
    let listed = from_worktree(vec!["tool".into(), "list".into(), "--json".into()]);
    let show = json!({ "id": task_id, "model": "codex" });
    let shown = from_worktree(rooted_tool_run("orbit.task.show", &canonical_root, show));
    std::fs::set_permissions(&state_dir, original).expect("restore state permissions");

    let listed: Value = stdout_json(&listed);
    assert!(
        listed
            .as_array()
            .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "orbit.task.show")),
        "tool listing needs no semantic index and must still answer: {listed}"
    );
    let shown: Value = stdout_json(&shown);
    assert_eq!(shown["id"], json!(task_id));
    assert!(
        !semantic_db.exists(),
        "an unavailable index must not be created by a read"
    );
    true
}

/// `tool run <tool> --root <root> --input <input>`, the argv every read-only
/// fixture uses to address the canonical data root explicitly.
#[cfg(unix)]
fn rooted_tool_run(tool: &str, root: &Path, input: Value) -> Vec<String> {
    let root = utf8(root).to_string();
    let input = input.to_string();
    ["tool", "run", tool, "--root", &root, "--input", &input]
        .map(str::to_string)
        .to_vec()
}

/// Called only after a snapshot holder is open; retain the main-file negative
/// control for both the read-only mount and registry-file permission cases.
#[cfg(unix)]
fn task_in_registry_wal(workspace: &McpWorkspace, registry: &Path) -> String {
    let task_id = add_task_cli(
        workspace,
        "Committed into the registry WAL",
        "Only a WAL-aware read-only open reports this task",
    );
    assert!(
        !main_registry_file_has_task(registry, &task_id),
        "the fixture must keep {task_id} out of the main registry file"
    );
    task_id
}

/// Pin the registry's current snapshot so every write that follows stays in the
/// WAL: SQLite checkpoints when the last connection closes, and otherwise
/// copies frames back only as far as the oldest reader allows.
#[cfg(unix)]
fn hold_uncheckpointed_registry_snapshot(registry: &Path) -> Connection {
    assert!(
        registry.exists(),
        "warmed fixture registry: {}",
        registry.display()
    );
    let holder = Connection::open(registry).expect("open registry snapshot holder");
    let journal_mode: String = holder
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .expect("read registry journal mode");
    assert_eq!(
        journal_mode.to_lowercase(),
        "wal",
        "this fixture needs the registry's WAL"
    );
    holder
        .pragma_update(None, "wal_autocheckpoint", 0)
        .expect("keep new frames in the WAL");
    holder
        .execute_batch("BEGIN")
        .expect("start the pinning read transaction");
    holder
        .query_row("SELECT count(*) FROM task_bundle_bindings", [], |row| {
            row.get::<_, i64>(0)
        })
        .expect("pin the current registry snapshot");
    holder
}

/// Whether the main registry file alone — the view `immutable=1` gives, which
/// ignores the WAL entirely — knows about `task_id`.
#[cfg(unix)]
fn main_registry_file_has_task(registry: &Path, task_id: &str) -> bool {
    let main_file_only = Connection::open_with_flags(
        format!("file:{}?immutable=1", registry.display()),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("open the main registry file alone");
    let bindings: i64 = main_file_only
        .query_row(
            "SELECT count(*) FROM task_bundle_bindings WHERE task_id = ?1",
            [task_id],
            |row| row.get(0),
        )
        .expect("count bindings in the main registry file");
    bindings > 0
}

/// Why Bubblewrap cannot create a mount namespace here, or `None` when it can.
#[cfg(target_os = "linux")]
fn bubblewrap_mount_namespaces_unavailable() -> Option<String> {
    match Command::new("bwrap")
        .args([
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "--",
            "/bin/true",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(output) if output.status.success() => None,
        Ok(output) => Some(format!(
            "bwrap exited {}: {}",
            output.status,
            stderr(&output).trim()
        )),
        Err(error) => Some(format!("bwrap could not start: {error}")),
    }
}

#[cfg(target_os = "linux")]
fn readonly_orbit_command(
    worktree: &Path,
    home: &Path,
    canonical_root: &Path,
    workspace_state_root: &Path,
) -> Command {
    let mut command = Command::new("bwrap");
    // ORB-12097: bwrap forwards its own process environment into the sandbox
    // unless told otherwise, so a managed run's ORBIT_RUN_ID/REGISTRY_ROOT/
    // WORKSPACE would otherwise reach the `orbit` child through bwrap rather
    // than through this fixture's deliberate --setenv values below.
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command.args(["--die-with-parent", "--bind", "/", "/"]);
    for root in [canonical_root, workspace_state_root] {
        command.arg("--ro-bind").arg(root).arg(root);
    }
    command.arg("--chdir").arg(worktree);
    let path = stub_first_path(&McpWorkspace::stub_bin_dir(home));
    let vars = [
        ("HOME", home.as_os_str()),
        ("USERPROFILE", home.as_os_str()),
    ];
    let vars = vars.into_iter().chain([("PATH", path.as_os_str())]);
    for (name, value) in vars.chain([("ORBIT_ROOT", canonical_root.as_os_str())]) {
        command.arg("--setenv").arg(name).arg(value);
    }
    command.arg("--").arg(env!("CARGO_BIN_EXE_orbit"));
    command
}

#[cfg(unix)]
fn snapshot_fixture_state(roots: &[&Path]) -> BTreeSet<(PathBuf, Option<Vec<u8>>)> {
    let mut state = BTreeSet::new();

    for root in roots {
        snapshot_fixture_state_at(root, &mut state);
    }

    state
}

#[cfg(unix)]
fn snapshot_fixture_state_at(root: &Path, state: &mut BTreeSet<(PathBuf, Option<Vec<u8>>)>) {
    for entry in std::fs::read_dir(root).expect("read protected fixture state directory") {
        let entry = entry.expect("read protected fixture state entry");
        let path = entry.path();
        let file_type = entry
            .file_type()
            .expect("read protected fixture state type");

        if file_type.is_dir() {
            state.insert((path.clone(), None));
            snapshot_fixture_state_at(&path, state);
        } else if file_type.is_file() {
            state.insert((
                path.clone(),
                Some(std::fs::read(&path).expect("read protected fixture state")),
            ));
        }
    }
}

// Shared by CLI fixtures on every supported platform.
fn assert_command_succeeded(label: &str, output: &std::process::Output) {
    assert!(
        output.status.success(),
        "{label} failed\nstdout:\n{}\nstderr:\n{}",
        stdout(output),
        stderr(output)
    );
}

#[cfg(unix)]
fn assert_readonly_mutation_failed(
    label: &str,
    canonical_root: &Path,
    partition_id: &str,
    output: &std::process::Output,
) {
    assert!(
        !output.status.success(),
        "{label} mutation unexpectedly succeeded"
    );
    let raw_stderr = stderr(output);
    let parsed: Value = serde_json::from_str(raw_stderr.trim()).unwrap_or_else(|err| {
        panic!("{label} refusal must be one JSON object ({err}): {raw_stderr}")
    });
    let message = parsed["error"]
        .as_str()
        .unwrap_or_else(|| panic!("{label} refusal JSON missing error string: {parsed}"));
    assert_readonly_diagnostic(label, canonical_root, partition_id, message);
}

/// A mutation on a read-only state mount is refused at its audit reservation,
/// before the tool runs.
#[cfg(target_os = "linux")]
fn assert_readonly_reservation_refused(
    label: &str,
    canonical_root: &Path,
    output: &std::process::Output,
) {
    assert!(
        !output.status.success(),
        "{label} mutation unexpectedly succeeded"
    );
    assert_audit_database_not_writable(label, canonical_root, &stderr(output));
}

/// The refusal names the canonical audit database it could not write, a real
/// file under the protected root, and asks for it to be made writable rather
/// than retried.
#[cfg(target_os = "linux")]
fn assert_audit_database_not_writable(label: &str, canonical_root: &Path, diagnostic: &str) {
    let database = canonical_root.join("orbit.db");
    assert!(
        database.is_file(),
        "{label}: {} must exist",
        database.display()
    );
    let database = utf8(&database);
    assert!(
        diagnostic.contains(database),
        "{label} diagnostic must name the audit database {database}: {diagnostic}"
    );
    assert!(
        diagnostic.contains("is not writable") && diagnostic.contains("Nothing was changed"),
        "{label} diagnostic must say the database is not writable and nothing ran: {diagnostic}"
    );
    assert!(
        !diagnostic.contains("can be retried"),
        "{label} diagnostic must not advise a retry: {diagnostic}"
    );
}

/// The denial must name the task partition the write actually targeted, not
/// a stale pre-layout-v3 lock path.
#[cfg(unix)]
fn assert_readonly_diagnostic(
    label: &str,
    canonical_root: &Path,
    partition_id: &str,
    diagnostic: &str,
) {
    let partition = canonical_root
        .join("tasks")
        .join("workspaces")
        .join(partition_id);
    let partition = utf8(&partition);
    assert!(
        diagnostic.contains(partition),
        "{label} diagnostic must attribute the task partition {partition}: {diagnostic}"
    );
    let normalized = diagnostic.to_ascii_lowercase();
    assert!(
        normalized.contains("read-only file system")
            || normalized.contains("permission denied")
            || normalized.contains("not writable"),
        "{label} diagnostic must identify EROFS/EACCES: {diagnostic}"
    );
}

/// Commit the checkout and attach a linked worktree, mirroring how the engine
/// stages a managed run.
fn add_linked_worktree(work: &Path) -> PathBuf {
    crate::git_repo::run(
        work,
        &[
            "-c",
            "user.email=mcp-roundtrip@orbit.test",
            "-c",
            "user.name=mcp-roundtrip",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "worktree fixture base",
        ],
    );
    let worktree = work
        .parent()
        .expect("checkout parent")
        .join("linked-worktree");
    crate::git_repo::run(
        work,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "orbit/worktree-fixture",
            utf8(&worktree),
        ],
    );
    assert!(
        worktree.join(".git").is_file(),
        "fixture needs a linked worktree"
    );
    worktree
}

/// LongLived sessions reuse a runtime until an external registry edit, then
/// rebuild once and reuse again while preserving the stored task.
fn workspace_tool_calls_reuse_one_runtime_until_the_registry_changes() {
    let workspace = McpWorkspace::init();
    let log = workspace._temp.path().join("serve-runtime-opens.log");
    let mut client = workspace.serve_logging_runtime_opens(&log);

    assert_eq!(
        client.call_tool_ok("orbit_task_list", json!({}))["tasks"],
        json!([])
    );
    let task_id = client.add_task("runtime reuse", "a write and its reads share one runtime");
    client.show_task(&task_id);
    assert_runtime_opens(
        &log,
        1,
        "three workspace-scoped calls must share one runtime",
    );

    // An ordinary registry write from another process: registering a second
    // workspace rewrites `workspaces.json`, and the live session must compose
    // against the file as it now stands rather than what it cached.
    let second = workspace._temp.path().join("second");
    init_checkout(&workspace.home, &second, "second");

    client.show_task(&task_id);
    assert_runtime_opens(
        &log,
        2,
        "a registry edit must invalidate the cached runtime",
    );

    // The rebuilt runtime is reused in turn, and still serves the same state.
    let listed = client.call_tool_ok("orbit_task_list", json!({}));
    assert_eq!(listed["tasks"][0]["id"], Value::String(task_id));
    assert_eq!(runtime_opens(&log), 2);
}

/// A live session must rebuild after either config.toml layer changes, so
/// crew projection and strict validation observe the new configuration.
fn workspace_tool_calls_observe_a_config_toml_edit_made_during_the_session() {
    let workspace = McpWorkspace::init();
    let log = workspace._temp.path().join("serve-runtime-opens.log");
    let mut client = workspace.serve_logging_runtime_opens(&log);

    let title = "config.toml edits reach a live session";
    let task_id = id_of(&client.add_task_with(title, json!({ "crew": "sol" })));
    let shown = client.show_task(&task_id);
    assert_eq!(shown["resolved_crew"], json!("sol"));
    let seeded_model = shown["crew_model"]
        .as_str()
        .expect("the seeded crew projects its model")
        .to_string();
    assert_eq!(runtime_opens(&log), 1);

    // Workspace layer: `<checkout>/.orbit/config.toml` did not exist when the
    // runtime was built. Its appearance overrides one crew field.
    let workspace_config = workspace.work.join(".orbit").join("config.toml");
    let layer = "[crews.sol]\nmodel = \"gpt-session-override\"\n";
    std::fs::write(&workspace_config, layer).expect("write the workspace config layer");
    assert_ne!(seeded_model, "gpt-session-override");
    let shown = client.show_task(&task_id);
    assert_eq!(
        shown["crew_model"],
        json!("gpt-session-override"),
        "a workspace config.toml written after the runtime opened must be served: {shown}"
    );
    assert_eq!(shown["resolved_crew"], json!("sol"));
    assert_runtime_opens(
        &log,
        2,
        "the workspace config edit must invalidate the runtime",
    );

    // Global layer: a crew defined in `~/.orbit/config.toml` after the rebuild.
    // Assigning it goes through strict crew validation, which fails closed
    // against a crews table that does not know the name.
    let global_config = workspace.home.join(".orbit").join("config.toml");
    let baseline = std::fs::read_to_string(&global_config).expect("read the seeded config");
    std::fs::write(
        &global_config,
        format!(
            "{baseline}\n[crews.late-arrival]\nprovider = \"codex\"\nmodel = \"gpt-late-arrival\"\n"
        ),
    )
    .expect("define a crew in the global config layer");
    client.update_task(&task_id, json!({ "crew": "late-arrival" }));
    let shown = client.show_task(&task_id);
    assert_eq!(shown["resolved_crew"], json!("late-arrival"));
    assert_eq!(shown["crew_model"], json!("gpt-late-arrival"));
    assert_runtime_opens(
        &log,
        3,
        "the global config edit must invalidate the runtime",
    );

    // With both layers at rest the rebuilt runtime is reused again.
    client.show_task(&task_id);
    assert_eq!(runtime_opens(&log), 3);
}

/// Assert the server has opened exactly `expected` workspace runtimes so far.
fn assert_runtime_opens(log: &Path, expected: usize, why: &str) {
    assert_eq!(
        runtime_opens(log),
        expected,
        "{why}:\n{}",
        std::fs::read_to_string(log).unwrap_or_default()
    );
}

/// How many workspace runtimes the server reported opening, from the tracing
/// target `crates/orbit-cli/src/command/mcp/server/host/workspace.rs` emits once per open.
fn runtime_opens(log_path: &Path) -> usize {
    let log = std::fs::read_to_string(log_path).expect("read the server log");
    log.lines()
        .filter(|line| line.contains("opened a workspace runtime"))
        .count()
}

/// Read-only presentation uses the production host's task filter and audit path.
fn mcp_apps_presentation_reads_explicit_tasks_without_authority_or_workspace_fallback() {
    let workspace = McpWorkspace::init();
    let task_id = author_task(&workspace, "<script>unsafe task title</script>");
    let selector = workspace.work.to_str().expect("workspace path");
    let mut client = workspace.serve_with_args(&["--toolset", "ui,dispatch"]);
    let listed = client.tools_list();
    let tools = tools_array(&listed);
    let tool = find_tool(tools, "orbit_ui");
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(
        tool["_meta"]["ui"]["resourceUri"],
        "ui://orbit/control-center/v1/index.html"
    );
    assert_eq!(
        tool["_meta"]["openai/ui"]["entrypoints"],
        json!([{"type": "global"}, {"type": "thread"}])
    );
    let ordinary = find_tool(tools, "orbit_task_show");
    assert!(
        ordinary.get("_meta").is_none(),
        "ordinary reads remain widget-free"
    );
    let empty = client.call_tool_ok("orbit_ui", json!({"action": "open"}));
    assert!(empty["task"].is_null());
    let inspect = |fields: Value| merged(json!({ "action": "inspect" }), fields);
    let panel = client.call_tool_ok(
        "orbit_ui",
        inspect(json!({"workspace":selector,"id":task_id})),
    );
    assert_eq!(panel["schema_version"], 1);
    assert_eq!(panel["workspace"], selector);
    assert_eq!(panel["task"]["id"], task_id);
    assert_eq!(panel["task"]["title"], "<script>unsafe task title</script>");
    assert!(panel["task"]["updated_at"].is_string());
    let ordinary = client.show_task(&task_id);
    assert_eq!(ordinary["title"], panel["task"]["title"]);
    for arguments in [
        json!({"id":task_id}),
        json!({"workspace":selector}),
        json!({"workspace":"", "id":task_id}),
        json!({"workspace":selector,"id":task_id,"actor":"human"}),
        json!({"workspace":selector,"id":task_id,"status":"done"}),
    ] {
        let refused = client.call_tool_err("orbit_ui", inspect(arguments));
        assert_eq!(refused["code"], "invalid_input", "{refused}");
    }
    let wrong = inspect(json!({"workspace":"missing-workspace", "id":task_id}));
    assert!(client.call_tool_err("orbit_ui", wrong)["code"].is_string());
    let elsewhere = workspace.home.join("another-workspace");
    init_checkout(&workspace.home, &elsewhere, "another-workspace");
    client.call_tool_err(
        "orbit_ui",
        inspect(json!({"workspace":elsewhere, "id":task_id})),
    );
    client.call_tool_err(
        "orbit_ui",
        inspect(json!({"workspace":selector, "id":"TST-999999"})),
    );
    let ship = json!({"action": "ship", "task_ids":[task_id]});
    let denied_before = client.call_tool_err("orbit_workflow", ship.clone());
    let open = json!({"action": "open", "workspace":selector,"id":task_id});
    client.call_tool_ok("orbit_ui", open);
    let denied_after = client.call_tool_err("orbit_workflow", ship);
    assert_eq!(denied_before["code"], "capability_denied");
    assert_eq!(denied_after["code"], denied_before["code"]);
    let unchanged = client.show_task(&task_id);
    assert_eq!(unchanged["updated_at"], ordinary["updated_at"]);
    assert_eq!(unchanged["status"], ordinary["status"]);

    let mut federated = workspace.serve_with_args(&["--mode", "federated", "--toolset", "ui"]);
    let discovered = federated.call_tool_ok("orbit_workspace_list", json!({}));
    let descriptors = array_of(&discovered, "workspaces");
    let local = |row: &&Value| row["repo_root"] == selector || row["name"] == "mcp-roundtrip";
    let qualified = descriptors.iter().find(local).expect("local descriptor")["selector"].clone();
    assert!(
        qualified.is_string(),
        "copy a returned selector: {discovered}"
    );
    let panel = federated.call_tool_ok(
        "orbit_ui",
        inspect(json!({"workspace":qualified,"id":task_id})),
    );
    assert_eq!(panel["workspace"], qualified);
    assert_eq!(panel["task"]["id"], task_id);
    let bare = inspect(json!({"workspace":selector,"id":task_id}));
    federated.assert_tool_error("orbit_ui", bare, "unknown_selector");
    let static_resource = federated.request(
        "resources/read",
        json!({"uri":"ui://orbit/control-center/v1/index.html"}),
    );
    assert_eq!(
        static_resource["result"]["contents"][0]["mimeType"],
        "text/html;profile=mcp-app"
    );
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
    // ORB-12564: argv alone supplies authority; the forwarded caller label is
    // attribution. Each labeled variant still owns a fresh workspace/server.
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
            let workspace = McpWorkspace::init();
            let mut args = vec!["--remote-caller-machine-id", "hm_caller"];
            if operator {
                args.push("--operator");
            }
            let mut client = workspace.serve_remote(&args);
            if operator {
                assert_run_list_empty(&mut client);
            } else {
                assert_run_list_denied(&mut client);
                drop(client);
                let arguments = last_authorization_arguments(&workspace);
                assert!(
                    arguments.contains("hm_caller"),
                    "the forwarded label must be recorded as attribution: {arguments}"
                );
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

/// A `regression_from` link carries its typed nature and escape through
/// `orbit_task_add`, `orbit_task_update` and `orbit_task_show`; an unclassified
/// link reads back without the payload, which an explicit `unclassified` keeps.
fn mcp_regression_from_classification_round_trips_and_refuses_unknown_values() {
    let (workspace, mut client) = McpWorkspace::served();
    let culprit = author_task(&workspace, "culprit delivery");
    let relations = |id: &str, client: &mut McpClient| {
        let input = json!({ "id": id, "fields": ["relations"] });
        client.call_tool_ok("orbit_task_show", input)["relations"].clone()
    };
    // A one-link `relations` input of `kind` to the culprit, with `regression`.
    let link = |kind: &str, regression: Value| {
        let mut link = json!({ "type": kind, "target": culprit });
        if !regression.is_null() {
            link["regression"] = regression;
        }
        json!({ "relations": [link] })
    };
    let rated =
        json!({"nature": "defect_in_new", "escape": "test_not_selected", "severity": "high"});
    let unrated = json!({"nature": "defect_in_new", "escape": "no_test"});

    let classified = id_of(&client.add_task_with(
        "Classified regression",
        link("regression_from", rated.clone()),
    ));
    let recorded = merged(rated, json!({ "severity_source": "filer" }));
    assert_eq!(
        relations(&classified, &mut client),
        link("regression_from", recorded)["relations"]
    );
    let output = workspace.run_ok(&["task", "show", &classified]);
    let stdout = stdout(&output);
    assert!(
        stdout.contains(
            "(nature: defect_in_new, escape: test_not_selected, severity: high, severity source: filer)"
        ),
        "the human show names the classification: {stdout}"
    );

    // A new classified link must rate its severity; a link the task already
    // holds may be re-sent without one and keeps its recorded rating.
    let refused = client.add_task_err(
        "Unrated regression",
        link("regression_from", unrated.clone()),
    );
    let text = refused.to_string();
    assert!(text.contains("`regression.severity` is required"), "{text}");
    client.update_task(&classified, link("regression_from", unrated));
    assert_eq!(
        relations(&classified, &mut client)[0]["regression"]["severity"],
        "high",
        "a re-sent link keeps its recorded severity"
    );

    // Relation item fields are not repeated on the MCP schema. A stored link,
    // including its recorded severity source, still round-trips on update.
    let read_back = relations(&classified, &mut client);
    client.update_task(&classified, json!({ "relations": read_back }));

    // An unclassified link — the shape every link stored before the payload
    // existed has — reads back without one; an explicit `unclassified`
    // payload stays distinct from that absent payload.
    let explicit = json!({
        "nature": "unclassified", "escape": "unclassified",
        "severity": "nit", "severity_source": "filer",
    });
    for expected in [Value::Null, explicit] {
        let expected = link("regression_from", expected);
        client.update_task(&classified, expected.clone());
        assert_eq!(relations(&classified, &mut client), expected["relations"]);
    }

    let flaky = link(
        "regression_from",
        json!({"nature": "flaky", "escape": "no_test"}),
    );
    let unknown = client.call_tool_err(
        "orbit_task_update",
        merged(json!({ "id": classified }), flaky),
    );
    let message = unknown.to_string();
    for allowed in [
        "broke_existing",
        "merge_reintroduced",
        "contract_drift",
        "unclassified",
    ] {
        assert!(
            message.contains(allowed),
            "the refusal lists `{allowed}`: {message}"
        );
    }
    let misplaced = link(
        "related_to",
        json!({"nature": "incomplete", "escape": "review_missed"}),
    );
    let misplaced = client.add_task_err("Misplaced classification", misplaced);
    let text = misplaced.to_string();
    assert!(text.contains("only regression_from accepts one"), "{text}");
    assert_eq!(
        relations(&classified, &mut client)[0]["regression"]["nature"],
        "unclassified",
        "a refused write leaves the stored classification untouched"
    );
}

#[test]
fn record_mutation_and_error_protocol() {
    rows!(
        mcp_serve_round_trips_records_against_a_temp_workspace,
        mcp_regression_from_classification_round_trips_and_refuses_unknown_values,
        mcp_serve_error_paths_return_tool_errors_and_keep_serving,
        mcp_workspace_argument_must_be_a_string_and_a_blank_one_defers_to_the_session
    );
}

/// `orbit_task_eligible` over stdio is advertised read-only, answers a task
/// that holds nothing, and refuses a holder status or an unknown filter.
/// Lock overlap stays on the CLI eligibility test.
fn mcp_task_eligible_is_advertised_read_only_and_answers_over_stdio() {
    let (_workspace, mut client, task_id) = McpWorkspace::with_task("eligibility probe");

    let tool = client.listed_tool("orbit_task_eligible");
    assert_eq!(tool["annotations"]["readOnlyHint"], true, "{tool}");
    let properties = tool["inputSchema"]["properties"]
        .as_object()
        .expect("input properties");
    for option in ["status", "path", "limit", "explain"] {
        assert!(properties.contains_key(option), "{option}: {tool}");
    }

    // A proposed task declaring no context holds nothing, so nothing in flight
    // can collide with it.
    let eligible = client.call_tool_ok("orbit_task_eligible", json!({ "explain": true }));
    assert_eq!(eligible["tasks"][0]["id"], task_id, "{eligible}");
    assert_eq!(eligible["total"], 1);
    assert_eq!(eligible["truncated"], false);
    assert_eq!(eligible["conflicting"], json!([]));

    // Holders are not candidates, and the tool takes no filters beyond its own.
    for input in [json!({ "status": "review" }), json!({ "tag": "cli" })] {
        client.assert_tool_error("orbit_task_eligible", input.clone(), "invalid_input");
    }
}

#[test]
fn task_projection_search_and_audit() {
    rows!(
        mcp_task_list_fields_projects_each_task_to_an_object_of_just_those_fields,
        cli_tool_run_task_list_honors_json_input_fields,
        task_mutations_are_immediately_searchable_from_the_cli_and_mcp,
        mcp_calls_are_audited_once_including_unknown_raw_names,
        mcp_task_eligible_is_advertised_read_only_and_answers_over_stdio
    );
}

#[test]
fn worktree_and_federated_routing() {
    rows!(
        worktree_backed_activity_routes_task_and_search_by_advertised_workspace_argument,
        managed_mcp_config_updates_a_task_without_a_workspace_argument,
        federated_mcp_serve_requires_the_machine_qualified_list_selector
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
        read_audit_warning_reaches_the_client_once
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

/// Make `dir` unwritable and verify with `probe` that this host honors the
/// mode bits. Returns the original permissions to restore, or `None` when a
/// writable probe means this host cannot exercise the creation denial.
#[cfg(unix)]
fn deny_dir_writes(
    dir: &Path,
    probe: impl FnOnce() -> std::io::Result<()>,
) -> Option<std::fs::Permissions> {
    use std::os::unix::fs::PermissionsExt;
    let original = std::fs::metadata(dir)
        .expect("fixture dir metadata")
        .permissions();
    std::fs::set_permissions(
        dir,
        std::fs::Permissions::from_mode(read_only_fixture_mode(0o500)),
    )
    .expect("deny fixture dir writes");
    match probe() {
        Ok(()) => {
            std::fs::set_permissions(dir, original).expect("restore fixture dir permissions");
            None
        }
        Err(error) => {
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied,
                "the fixture must refuse writes through permissions"
            );
            Some(original)
        }
    }
}

#[cfg(unix)]
fn read_only_fixture_mode(mode: u32) -> u32 {
    // The subprocess regression leaves owner writes enabled to deterministically
    // reproduce a host (such as root) that can write despite read-only mode bits.
    if std::env::var("ORBIT_TEST_WRITABLE_READ_ONLY_FIXTURE").as_deref() == Ok("1") {
        mode | 0o200
    } else {
        mode
    }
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
    let root = tempdir().expect("read-only coverage regression scratch");
    let mut command = Command::new(std::env::current_exe().expect("test binary"));
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .args(["--exact", TEST, "--nocapture"])
        .env("ORBIT_TEST_WRITABLE_READ_ONLY_FIXTURE", "1");
    let output = test_env::run_child_test(&mut command, TEST, root.path());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut remaining: Vec<&str> = stderr.lines().collect();
    for name in [
        "absent_unwritable_partition_keeps_cli_tool_reads_observational",
        "read_only_registry_files_keep_uncheckpointed_wal_reads_observational",
        "absent_global_semantic_index_keeps_read_only_cli_reads_observational",
    ] {
        let notice = format!("SKIP: {name}: host permits writes to the read-only fixture");
        assert!(
            remaining.contains(&notice.as_str()),
            "missing {notice}: {stderr}"
        );
        remaining.retain(|line| *line != notice);
    }
    assert!(
        !stderr
            .lines()
            .any(|line| line.starts_with("qa-scenario-pass:")),
        "unavailable read-only coverage must receive no scenario-pass credit: {stderr}"
    );
    // Consume only the three intentional skips checked above; forward any
    // unexpected notices through the normal child-test contract.
    test_env::assert_child_test_passed(TEST, output.status, output.stdout, remaining.join("\n"));
}

#[test]
fn mcp_scheduled_range_is_inclusive_and_validates_bounds() {
    let (_workspace, mut client) = McpWorkspace::served();
    let mut ids = Vec::new();
    for (title, time) in [
        ("No schedule", None),
        ("Before", Some("2099-01-31T23:59:59Z")),
        ("Lower", Some("2099-02-01T01:00:00+01:00")),
        ("Upper", Some("2099-02-02T00:00:00Z")),
        ("After", Some("2099-02-02T00:00:01Z")),
    ] {
        let id = client.add_task(title, "Scheduled range fixture.");
        if let Some(time) = time {
            client.update_task(&id, json!({ "not_before": time, "model": "codex" }));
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
        let result = client.call_tool_ok("orbit_task_list", bounds.clone());
        let rows = array_of(&result, "tasks");
        let found: BTreeSet<&str> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
        let expected: BTreeSet<&str> = expected.map(|index| ids[index].as_str()).into();
        assert_eq!(found, expected, "{bounds}");
        assert!(
            rows.iter().all(|row| row["not_before"].is_string()),
            "{result}"
        );
    }
    let all = client.call_tool_ok("orbit_task_list", json!({}));
    let scheduled = array_of(&all, "tasks")
        .iter()
        .all(|row| row.get("not_before").is_some());
    assert!(scheduled, "{all}");
    for field in ["not_before_from", "not_before_until"] {
        for raw in ["tomorrow", ""] {
            let error = client.call_tool_err("orbit_task_list", json!({field:raw}));
            assert_message_parts(&error, &[field, raw]);
        }
    }
}

#[test]
fn invocation_response_envelope_failure_remains_observable() {
    an_invocation_without_a_response_envelope_fails_with_its_reason();
}

#[cfg(unix)]
#[test]
fn mcp_operator_requeue_shares_discard_admission() {
    use chrono::Utc;
    use orbit_core::app::run as core_run;
    use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::task::{ExternalRef, TaskStatus};
    use orbit_types::workflow::{JobRunState, PipelineState};
    use std::os::unix::fs::PermissionsExt;

    let workspace = McpWorkspace::init();
    let runtime =
        orbit_cmd::test_support::open_resolved_roots(orbit_core::runtime::OrbitRuntimeRoots {
            global_root: workspace.home.join(".orbit"),
            shared_root: workspace.work.join(".orbit"),
            local_root: workspace.work.join(".orbit"),
        })
        .and_then(orbit_core::composition::Opening::into_run)
        .expect("open MCP fixture runtime");

    let add_with_status = |title: &str, status: TaskStatus| -> String {
        let initial = if status == TaskStatus::Archived {
            TaskStatus::Backlog
        } else {
            status
        };
        let id = task::add_task(
            &runtime,
            task::TaskAddParams {
                title: title.into(),
                description: "MCP requeue parity fixture".into(),
                status: Some(initial),
                ..Default::default()
            },
        )
        .expect("seed task")
        .id;
        if status == TaskStatus::Archived {
            task::archive_task_as_operator(&runtime, &id, false).expect("archive task");
        }
        id
    };
    let seed_published_candidate = |id: &str, state: JobRunState, pr_number: Option<&str>| {
        let run = runtime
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
            .expect("insert run");
        if state == JobRunState::Running {
            runtime
                .stored()
                .stores()
                .jobs()
                .mark_job_run_running(
                    &run.run_id,
                    Utc::now() - chrono::Duration::seconds(60),
                    std::process::id(),
                )
                .expect("mark live run");
        } else {
            runtime
                .stored()
                .stores()
                .jobs()
                .finalize_job_run(&run.run_id, state, Utc::now(), Some(1))
                .expect("finalize run");
        }
        let mut pipeline = PipelineState::new(
            run.run_id.clone(),
            run.job_id.clone(),
            json!({"task_id": id, "task_ids": [id]}),
        );
        pipeline.pipeline["push"] =
            json!({"branch": format!("orbit/{id}-aaaa1111"), "head_sha": "abc"});
        core_run::write_run_state(runtime.stored(), &run.run_id, &pipeline)
            .expect("write pipeline state");
        if let Some(pr) = pr_number {
            orbit_core::test_support::EngineHost::new(&runtime)
                .apply_task_automation_update(
                    id,
                    TaskAutomationUpdate {
                        job_run_id: Some(run.run_id),
                        external_refs: vec![ExternalRef::github_pr(pr.to_string()).unwrap()],
                        ..Default::default()
                    },
                )
                .expect("record PR ref");
        }
    };

    let review_id = add_with_status("MCP stopped review candidate", TaskStatus::Review);
    seed_published_candidate(&review_id, JobRunState::Interrupted, Some("17"));

    let live_owner_id = add_with_status("MCP live owner review", TaskStatus::Review);
    seed_published_candidate(&live_owner_id, JobRunState::Running, None);

    let live_parent_id = add_with_status("MCP live parent review", TaskStatus::Review);
    seed_published_candidate(&live_parent_id, JobRunState::Interrupted, None);
    let parent = runtime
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
        .expect("insert parent");
    runtime
        .stored()
        .stores()
        .jobs()
        .mark_job_run_running(
            &parent.run_id,
            Utc::now() - chrono::Duration::seconds(60),
            std::process::id(),
        )
        .expect("mark live parent");

    let done_id = add_with_status("MCP done candidate", TaskStatus::Done);
    seed_published_candidate(&done_id, JobRunState::Interrupted, None);
    let archived_id = add_with_status("MCP archived candidate", TaskStatus::Archived);
    seed_published_candidate(&archived_id, JobRunState::Interrupted, None);
    let empty_review_id = add_with_status("MCP review without candidate", TaskStatus::Review);
    let blocked_id = add_with_status("MCP blocked plain requeue", TaskStatus::Blocked);

    let bin = McpWorkspace::stub_bin_dir(&workspace.home);
    std::fs::create_dir_all(&bin).expect("create stub bin");
    let closed_pr = workspace.home.join("closed-pr");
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
    std::fs::write(bin.join("gh"), script).expect("write gh stub");
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755))
        .expect("chmod gh");

    let mut client = workspace.serve_with_args(&["--operator"]);

    // Blank reason hits the shared core reason invariant and keeps tool error shape.
    let review_history_before = task::get_task_history(runtime.stored(), &review_id).unwrap();
    let blank = client.assert_tool_error(
        "orbit_task_recover",
        json!({
            "action": "requeue",
            "id": review_id,
            "reason": "   ",
            "discard_candidate": true
        }),
        "invalid_input",
    );
    assert!(
        blank["message"]
            .as_str()
            .unwrap_or_default()
            .contains(orbit_common::REQUEUE_REASON_REQUIRED_MESSAGE),
        "{blank}"
    );
    assert_eq!(
        task::get_task_history(runtime.stored(), &review_id)
            .unwrap()
            .len(),
        review_history_before.len()
    );

    // Non-discard requeue stays blocked-only.
    let no_discard = client.assert_tool_error(
        "orbit_task_recover",
        json!({
            "action": "requeue",
            "id": review_id,
            "reason": "resume review",
            "discard_candidate": false
        }),
        "invalid_input",
    );
    assert!(
        no_discard["message"]
            .as_str()
            .unwrap_or_default()
            .contains("only a blocked task can be requeued"),
        "{no_discard}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &review_id).unwrap().status,
        TaskStatus::Review
    );
    assert_eq!(
        task::get_task_history(runtime.stored(), &review_id)
            .unwrap()
            .len(),
        review_history_before.len()
    );

    // Discard on the stopped review candidate moves to backlog, records reason, and closes PR #17.
    let discarded = client.call_tool_ok(
        "orbit_task_recover",
        json!({
            "action": "requeue",
            "id": review_id,
            "reason": "discard stale review over MCP",
            "discard_candidate": true
        }),
    );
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
    assert_eq!(std::fs::read_to_string(&closed_pr).unwrap().trim(), "17");
    let task_after = task::get_task(runtime.stored(), &review_id).unwrap();
    assert_eq!(task_after.status, TaskStatus::Backlog);
    assert!(!task::task_has_discardable_candidate(&runtime, &task_after).unwrap());
    let history_after = task::get_task_history(runtime.stored(), &review_id).unwrap();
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
                .contains("discard stale review over MCP")
    }));
    assert!(
        history_after
            .iter()
            .any(|e| e.event == "pull_request_closed")
    );
    assert!(
        task::get_task_comments(runtime.stored(), &review_id)
            .unwrap()
            .iter()
            .any(|c| c.message.contains("discard stale review over MCP"))
    );

    // Live owners, terminal tasks, and non-blocked tasks with no candidate are
    // refused without history changes.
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
        let before_history = task::get_task_history(runtime.stored(), id).unwrap();
        let refused = client.assert_tool_error(
            "orbit_task_recover",
            json!({
                "action": "requeue",
                "id": id,
                "reason": "should refuse",
                "discard_candidate": true
            }),
            "invalid_input",
        );
        assert!(
            refused["message"]
                .as_str()
                .unwrap_or_default()
                .contains(expected_phrase),
            "{id}: {refused}"
        );
        assert_eq!(
            task::get_task(runtime.stored(), id).unwrap().status,
            expected_status
        );
        assert_eq!(
            task::get_task_history(runtime.stored(), id).unwrap().len(),
            before_history.len()
        );
    }

    // Blocked requeue without discard keeps its existing behavior.
    let blocked = client.call_tool_ok(
        "orbit_task_recover",
        json!({
            "action": "requeue",
            "id": blocked_id,
            "reason": "retry blocked over MCP"
        }),
    );
    assert_eq!(blocked["status"], json!("backlog"));
    assert_eq!(blocked["candidate_discarded"], json!(false));
    assert!(blocked["discard_closure"].is_null());
}

#[test]
fn experiment_conclude_validates_arm_and_reason_across_cli_and_mcp() {
    let workspace = McpWorkspace::init();
    let config_path = workspace.work.join(".orbit/config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap_or_default();
    config.push_str("\n[experiments]\nenabled = true\n");
    std::fs::write(&config_path, config).expect("enable experiments");

    let mut client = workspace.serve_with_args(&["--operator", "--toolset", "experiments"]);
    let start_fresh = |client: &mut McpClient, name: &str| -> String {
        let arms = json!([
            { "name": "control", "control": true },
            { "name": "treatment" }
        ]);
        let created = client.call_tool_ok(
            "orbit_experiment_create",
            json!({
                "name": name,
                "arms": arms,
                "primary_metric": "total_tokens",
            }),
        );
        let id = created["id"].as_str().expect("experiment id").to_string();
        let started = client.call_tool_ok(
            "orbit_experiment_start",
            json!({ "id": &id, "reason": "start" }),
        );
        assert_eq!(started["status"], json!("running"), "{started}");
        id
    };
    let task_count = |client: &mut McpClient| -> usize {
        client.call_tool_ok("orbit_task_list", json!({}))["tasks"]
            .as_array()
            .expect("tasks array")
            .len()
    };
    let assert_unchanged = |client: &mut McpClient, id: &str, expected_tasks: usize| {
        let shown = client.call_tool_ok("orbit_experiment_show", json!({ "id": id }));
        assert_eq!(shown["status"], json!("running"), "{shown}");
        assert!(shown["concluded_arm"].is_null(), "{shown}");
        assert!(
            shown["events"]
                .as_array()
                .expect("events")
                .iter()
                .all(|event| event["kind"] != "concluded"),
            "{shown}"
        );
        assert_eq!(task_count(client), expected_tasks);
    };
    let run_cli = |args: &[&str]| -> std::process::Output {
        McpWorkspace::orbit_command(&workspace.work, &workspace.home)
            .env("ORBIT_OPERATOR", "1")
            .args(args)
            .output()
            .expect("run orbit CLI")
    };

    let base_tasks = task_count(&mut client);

    // Native CLI rejections leave no event, status change or promotion task.
    let cli_refuse_id = start_fresh(&mut client, "cli-refuse");
    for blank_arm in ["", "   "] {
        let output = run_cli(&[
            "experiment",
            "conclude",
            &cli_refuse_id,
            "--arm",
            blank_arm,
            "--reason",
            "done",
            "--json",
        ]);
        assert!(!output.status.success(), "{output:?}");
        let err_text = format!("{}{}", stderr(&output), stdout(&output));
        assert!(err_text.contains("`arm` must not be empty"), "{err_text}");
        assert_unchanged(&mut client, &cli_refuse_id, base_tasks);
    }
    let cli_blank_reason = run_cli(&[
        "experiment",
        "conclude",
        &cli_refuse_id,
        "--reason",
        "   ",
        "--json",
    ]);
    assert!(!cli_blank_reason.status.success(), "{cli_blank_reason:?}");
    let cli_blank_reason_text =
        format!("{}{}", stderr(&cli_blank_reason), stdout(&cli_blank_reason));
    assert!(
        cli_blank_reason_text.contains("conclude needs a reason; it is recorded with the decision"),
        "{cli_blank_reason_text}"
    );
    assert_unchanged(&mut client, &cli_refuse_id, base_tasks);
    let cli_missing_reason = run_cli(&["experiment", "conclude", &cli_refuse_id, "--json"]);
    assert_eq!(cli_missing_reason.status.code(), Some(2));
    assert_unchanged(&mut client, &cli_refuse_id, base_tasks);

    // Native CLI omission and trimmed winner.
    let cli_omitted_id = start_fresh(&mut client, "cli-omitted");
    let cli_omitted = run_cli(&[
        "experiment",
        "conclude",
        &cli_omitted_id,
        "--reason",
        "  no winner  ",
        "--json",
    ]);
    assert!(cli_omitted.status.success(), "{cli_omitted:?}");
    let cli_omitted_json: Value = serde_json::from_slice(&cli_omitted.stdout).unwrap();
    assert_eq!(cli_omitted_json["status"], json!("concluded"));
    assert!(cli_omitted_json["concluded_arm"].is_null());
    let omitted_event = cli_omitted_json["events"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(omitted_event["reason"], json!("no winner"));
    assert!(omitted_event["detail"].get("promotion_task").is_none());
    assert_eq!(task_count(&mut client), base_tasks);

    let cli_win_id = start_fresh(&mut client, "cli-win");
    let cli_win = run_cli(&[
        "experiment",
        "conclude",
        &cli_win_id,
        "--arm",
        "  treatment  ",
        "--reason",
        "  clear win  ",
        "--json",
    ]);
    assert!(cli_win.status.success(), "{cli_win:?}");
    let cli_win_json: Value = serde_json::from_slice(&cli_win.stdout).unwrap();
    assert_eq!(cli_win_json["status"], json!("concluded"));
    assert_eq!(cli_win_json["concluded_arm"], json!("treatment"));
    let cli_win_event = cli_win_json["events"].as_array().unwrap().last().unwrap();
    assert_eq!(cli_win_event["reason"], json!("clear win"));
    assert!(cli_win_event["detail"]["promotion_task"].is_string());
    assert_eq!(task_count(&mut client), base_tasks + 1);

    // MCP and `orbit tool run` rejections and accepted cases.
    let mcp_tasks = base_tasks + 1;
    let mcp_refuse_id = start_fresh(&mut client, "mcp-refuse");
    for blank_arm in ["", "   "] {
        let refused = client.assert_tool_error(
            "orbit_experiment_conclude",
            json!({ "id": &mcp_refuse_id, "arm": blank_arm, "reason": "done" }),
            "invalid_input",
        );
        assert!(
            refused["message"]
                .as_str()
                .is_some_and(|msg| msg.contains("`arm` must not be empty")),
            "{refused}"
        );
        assert_unchanged(&mut client, &mcp_refuse_id, mcp_tasks);
    }
    let tool_cli_blank = run_cli(&[
        "tool",
        "run",
        "orbit.experiment.conclude",
        "--input",
        &json!({ "id": &mcp_refuse_id, "arm": "   ", "reason": "done" }).to_string(),
    ]);
    assert!(!tool_cli_blank.status.success(), "{tool_cli_blank:?}");
    let tool_cli_blank_text = format!("{}{}", stderr(&tool_cli_blank), stdout(&tool_cli_blank));
    assert!(
        tool_cli_blank_text.contains("`arm` must not be empty"),
        "{tool_cli_blank_text}"
    );
    assert_unchanged(&mut client, &mcp_refuse_id, mcp_tasks);

    let mcp_blank_reason = client.assert_tool_error(
        "orbit_experiment_conclude",
        json!({ "id": &mcp_refuse_id, "reason": "   " }),
        "invalid_input",
    );
    assert!(
        mcp_blank_reason["message"]
            .as_str()
            .is_some_and(|msg| msg.contains("conclude needs a reason")),
        "{mcp_blank_reason}"
    );
    assert_unchanged(&mut client, &mcp_refuse_id, mcp_tasks);
    let mcp_missing_reason = client.assert_tool_error(
        "orbit_experiment_conclude",
        json!({ "id": &mcp_refuse_id }),
        "invalid_input",
    );
    assert!(
        mcp_missing_reason["message"]
            .as_str()
            .is_some_and(|msg| msg.contains("missing `reason`")),
        "{mcp_missing_reason}"
    );
    assert_unchanged(&mut client, &mcp_refuse_id, mcp_tasks);

    let mcp_omitted_id = start_fresh(&mut client, "mcp-omitted");
    let mcp_omitted = client.call_tool_ok(
        "orbit_experiment_conclude",
        json!({ "id": &mcp_omitted_id, "reason": "  omitted  " }),
    );
    assert_eq!(mcp_omitted["status"], json!("concluded"));
    assert!(mcp_omitted["concluded_arm"].is_null());
    assert_eq!(
        mcp_omitted["events"].as_array().unwrap().last().unwrap()["reason"],
        json!("omitted")
    );
    assert_eq!(task_count(&mut client), mcp_tasks);

    let mcp_null_id = start_fresh(&mut client, "mcp-null");
    let mcp_null = client.call_tool_ok(
        "orbit_experiment_conclude",
        json!({ "id": &mcp_null_id, "arm": Value::Null, "reason": "null win" }),
    );
    assert_eq!(mcp_null["status"], json!("concluded"));
    assert!(mcp_null["concluded_arm"].is_null());
    assert_eq!(task_count(&mut client), mcp_tasks);

    let mcp_win_id = start_fresh(&mut client, "mcp-win");
    let mcp_win = client.call_tool_ok(
        "orbit_experiment_conclude",
        json!({ "id": &mcp_win_id, "arm": "  treatment  ", "reason": "  clear win  " }),
    );
    assert_eq!(mcp_win["status"], json!("concluded"));
    assert_eq!(mcp_win["concluded_arm"], json!("treatment"));
    let mcp_win_event = mcp_win["events"].as_array().unwrap().last().unwrap();
    assert_eq!(mcp_win_event["reason"], json!("clear win"));
    assert!(mcp_win_event["detail"]["promotion_task"].is_string());
    assert_eq!(task_count(&mut client), mcp_tasks + 1);
}
