//! The host, plugin and backend the host-route tests share.

use orbit_common::test_env;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

use crate::git_repo;

pub(super) const NAMESPACE: &str = "hostroute";

/// A second plugin, whose tools the fixture plugin's backend asks its host
/// for.
pub(super) const PEER: &str = "peer";

/// How long a test waits for the backend to reach a step.
const STEP_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs each step of `steps.json` in turn and writes what each returned to
/// `results.json`. A tool named `…echo` only answers, so a step may call it
/// without running the steps again.
const BACKEND: &str = r#"#!/usr/bin/env python3
import array, errno, json, os, socket, struct, subprocess, sys, time

request = json.loads(sys.stdin.read())
if request.get('tool', '').endswith('echo'):
    print(json.dumps({'ok': True, 'output': {'echoed': True}}))
    sys.exit(0)
state = os.environ['ORBIT_PLUGIN_STATE']

def write_to(path):
    try:
        if os.path.isdir(path):
            made = os.path.join(path, 'backend-probe-%d' % os.getpid())
            os.close(os.open(made, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600))
            os.unlink(made)
        else:
            os.close(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600))
        return 'written'
    except OSError as error:
        return 'denied: ' + errno.errorcode.get(error.errno, str(error.errno))

def read_frame(stream):
    header = b''
    while len(header) < 4:
        chunk = stream.recv(4 - len(header))
        if not chunk:
            return None
        header += chunk
    body = b''
    length = struct.unpack('>I', header)[0]
    while len(body) < length:
        chunk = stream.recv(length - len(body))
        if not chunk:
            return None
        body += chunk
    return json.loads(body.decode('utf-8'))

def route_frames(request):
    route = socket.socket(fileno=4)
    mine, theirs = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        mine.settimeout(60.0)
        rights = array.array('i', [theirs.fileno()])
        route.sendmsg([b'\0'], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, rights)])
        body = json.dumps(request).encode('utf-8')
        mine.sendall(struct.pack('>I', len(body)) + body)
        frames = []
        while True:
            frame = read_frame(mine)
            # The passed end stays open until the host has written or ended
            # the stream: Darwin can empty a socket only a message refers to.
            theirs.close()
            if frame is None:
                return frames
            frames.append(frame)
    finally:
        route.detach()
        mine.close()
        theirs.close()

def mcp_call(params):
    with open(os.path.join(state, 'mcp.err'), 'w') as errors:
        server = subprocess.Popen(['orbit', 'mcp', 'serve', '--toolset', 'plugins'],
                                  pass_fds=(3, 4), text=True,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=errors)
        def send(message):
            server.stdin.write(json.dumps(message) + '\n')
            server.stdin.flush()
        def answer(wanted):
            while True:
                line = server.stdout.readline()
                if not line:
                    return None
                if line.strip() and json.loads(line).get('id') == wanted:
                    return json.loads(line)
        client = {'name': 'host-route-fixture', 'version': '0'}
        send({'jsonrpc': '2.0', 'id': 1, 'method': 'initialize',
              'params': {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': client}})
        answer(1)
        send({'jsonrpc': '2.0', 'method': 'notifications/initialized'})
        send({'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call', 'params': params})
        reply = answer(2)
        server.stdin.close()
        server.wait(timeout=60)
        return reply

results = []
with open(os.path.join(state, 'steps.json')) as fh:
    steps = json.load(fh)
for step in steps:
    if 'orbit' in step:
        held = (3,) if step.get('without_route') else (3, 4)
        done = subprocess.run(['orbit'] + step['orbit'], pass_fds=held,
                              stdin=subprocess.DEVNULL, capture_output=True, text=True)
        results.append({'status': done.returncode, 'stdout': done.stdout, 'stderr': done.stderr})
    elif 'mcp' in step:
        results.append({'reply': mcp_call(step['mcp'])})
    elif 'route' in step:
        results.append({'frames': route_frames(step['route'])})
    elif 'write' in step:
        results.append({'writes': {path: write_to(path) for path in step['write']}})
    elif 'exists' in step:
        results.append({'exists': {path: os.path.lexists(path) for path in step['exists']}})
    elif 'reached' in step:
        open(os.path.join(state, step['reached']), 'w').close()
        results.append({})
    elif 'wait_for' in step:
        deadline = time.monotonic() + 100.0
        while not os.path.exists(os.path.join(state, step['wait_for'])):
            if time.monotonic() >= deadline:
                raise SystemExit('timed out waiting for ' + step['wait_for'])
            time.sleep(0.01)
        results.append({})
with open(os.path.join(state, 'results.json'), 'w') as fh:
    json.dump(results, fh)
print(json.dumps({'ok': True, 'output': {}}))
"#;

/// Records each tool it is run for in its state directory and answers.
const PEER_BACKEND: &str = r#"#!/usr/bin/env python3
import json, os, sys

tool = json.loads(sys.stdin.read()).get('tool', '')
with open(os.path.join(os.environ['ORBIT_PLUGIN_STATE'], 'ran'), 'a') as fh:
    fh.write(tool + '\n')
print(json.dumps({'ok': True, 'output': {'ran': tool}}))
"#;

/// One audit row of a tool: who wrote it and what it recorded.
#[derive(Debug)]
pub(super) struct AuditRow {
    pub(super) pid: u32,
    pub(super) status: String,
    pub(super) plugin: String,
    pub(super) subcommand: String,
    pub(super) call_id: String,
}

/// One recorded capability decision: who decided, what the caller was
/// resolved as, and for which governed operation.
#[derive(Debug)]
pub(super) struct Decision {
    pub(super) pid: u32,
    pub(super) provenance: String,
    pub(super) operation: String,
    pub(super) status: String,
}

/// One invocation report the host stored for a caller.
#[derive(Debug)]
pub(super) struct CallerReport {
    pub(super) scope: String,
    pub(super) command: String,
    pub(super) subcommand: String,
    pub(super) tool: String,
    pub(super) role: String,
    pub(super) status: String,
    pub(super) pid: u32,
    pub(super) peer_pid: Option<u32>,
    pub(super) workspace: Option<String>,
    pub(super) error: String,
}

pub(super) struct Host {
    _temp: TempDir,
    root: PathBuf,
    pub(super) home: PathBuf,
    pub(super) work: PathBuf,
}

impl Host {
    /// A host with one workspace and the fixture plugin enabled and
    /// confined, its callback ceiling `orbit_tools`.
    pub(super) fn new(orbit_tools: &[&str]) -> Self {
        Self::with_backend(orbit_tools, false)
    }

    /// [`Self::new`], with the backend confined to its sandbox profile or
    /// spawned `unconfined` under the `unsandboxed` grant.
    pub(super) fn with_backend(orbit_tools: &[&str], unconfined: bool) -> Self {
        let temp = tempfile::tempdir_in(fixture_parent()).expect("tempdir");
        let root = temp.path().canonicalize().expect("canonical fixture root");
        let home = root.join("home");
        let work = root.join("work");
        std::fs::create_dir_all(&home).expect("home");
        git_repo::init(&work);
        let host = Self {
            _temp: temp,
            root,
            home,
            work,
        };
        host.ok(&[
            "init",
            "--non-interactive",
            "--machine-name",
            "host-route",
            "--task-prefix",
            "TST",
        ]);
        host.ok(&["workspace", "init", "--name", "host-route"]);
        host.add_plugin(orbit_tools, unconfined);
        host
    }

    pub(super) fn orbit(&self, operator: bool) -> Command {
        let binary = Path::new(env!("CARGO_BIN_EXE_orbit"));
        let bin_dir = binary.parent().expect("binary directory");
        let mut command = Command::new(binary);
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        for name in [
            "AGENT_RUN_ID",
            "ORBIT_ACTIVITY_TOOLS",
            "ORBIT_TASK_ACTOR_KIND",
        ] {
            command.env_remove(name);
        }
        command
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()))
            .stdin(Stdio::null());
        if operator {
            command.env("ORBIT_OPERATOR", "1");
        }
        command
    }

    pub(super) fn ok(&self, args: &[&str]) -> Output {
        let output = self.orbit(true).args(args).output().expect("run orbit");
        assert!(output.status.success(), "orbit {args:?}: {}", text(&output));
        output
    }

    pub(super) fn state(&self) -> PathBuf {
        self.home.join(".orbit/state/plugins").join(NAMESPACE)
    }

    /// Leave `steps` for the backend's next run.
    pub(super) fn stage(&self, steps: &Value) {
        let state = self.state();
        std::fs::create_dir_all(&state).expect("plugin state");
        for entry in std::fs::read_dir(&state).expect("read plugin state") {
            let _ = std::fs::remove_file(entry.expect("state entry").path());
        }
        std::fs::write(state.join("steps.json"), steps.to_string()).expect("stage the steps");
    }

    /// What each step of the backend's last run returned.
    pub(super) fn results(&self) -> Vec<Value> {
        let results = std::fs::read_to_string(self.state().join("results.json"))
            .unwrap_or_else(|error| panic!("the backend wrote no results: {error}"));
        serde_json::from_str(&results).expect("results JSON")
    }

    /// Start the plugin tool with `steps` staged, as an operator.
    pub(super) fn start(&self, steps: &Value) -> Child {
        self.start_tool(self.orbit(true), "call", steps)
    }

    /// Wait for a started plugin tool and return its pid, the host of the
    /// backend's route, with what each step returned.
    pub(super) fn finish(&self, host: Child) -> (u32, Vec<Value>) {
        let pid = host.id();
        let output = host.wait_with_output().expect("wait for the plugin tool");
        assert!(output.status.success(), "plugin tool: {}", text(&output));
        (pid, self.results())
    }

    pub(super) fn run(&self, steps: &Value) -> (u32, Vec<Value>) {
        self.finish(self.start(steps))
    }

    /// [`Self::run`], from a host that declares an agent and also sets the
    /// operator override: it runs the plugin's agent-callable tool.
    pub(super) fn run_as_agent(&self, steps: &Value) -> (u32, Vec<Value>) {
        let mut agent = self.orbit(true);
        agent.env("ORBIT_TASK_ACTOR_KIND", "agent");
        self.finish(self.start_tool(agent, "acall", steps))
    }

    /// Block until the backend reaches the step that leaves `marker`.
    pub(super) fn wait_for(&self, marker: &str) {
        let deadline = Instant::now() + STEP_TIMEOUT;
        while !self.state().join(marker).exists() {
            assert!(
                Instant::now() < deadline,
                "the backend never reached {marker}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn signal(&self, marker: &str) {
        std::fs::write(self.state().join(marker), b"").expect("leave the marker");
    }

    /// The recorded calls of `tool` to its backend, as `outcome: receipt`.
    pub(super) fn plugin_call_steps(&self, tool: &str) -> Vec<String> {
        let db = rusqlite::Connection::open(self.home.join(".orbit/orbit.db")).expect("audit db");
        let mut steps = db
            .prepare(
                "SELECT step.outcome || ': ' || COALESCE(step.receipt, '') FROM audit_steps step \
                 JOIN audit_events event ON event.execution_id = step.execution_id \
                 WHERE step.kind = 'plugin_call' AND event.tool_name = ?1",
            )
            .expect("prepare");
        steps
            .query_map([tool], |row| row.get(0))
            .expect("query steps")
            .collect::<Result<_, _>>()
            .expect("steps")
    }

    pub(super) fn audit_rows(&self, tool: &str) -> Vec<AuditRow> {
        let connection =
            Connection::open(self.home.join(".orbit/orbit.db")).expect("open the audit database");
        let mut statement = connection
            .prepare(
                "SELECT pid, status, COALESCE(plugin_name, ''), COALESCE(subcommand, ''), \
                 COALESCE(mcp_call_id, '') FROM audit_events WHERE tool_name = ?1 ORDER BY id",
            )
            .expect("prepare the audit query");
        let rows = statement
            .query_map([tool], |row| {
                Ok(AuditRow {
                    pid: row.get(0)?,
                    status: row.get(1)?,
                    plugin: row.get(2)?,
                    subcommand: row.get(3)?,
                    call_id: row.get(4)?,
                })
            })
            .expect("query the audit rows");
        rows.collect::<Result<Vec<_>, _>>().expect("audit rows")
    }

    /// Every capability decision recorded for a plugin tool row, oldest
    /// first.
    pub(super) fn plugin_tool_decisions(&self) -> Vec<Decision> {
        let connection =
            Connection::open(self.home.join(".orbit/orbit.db")).expect("open the audit database");
        let mut statement = connection
            .prepare(
                "SELECT pid, COALESCE(subcommand, ''), target_id, status FROM audit_events \
                 WHERE command = 'authorization' AND target_id LIKE 'plugin.tool.%' ORDER BY id",
            )
            .expect("prepare the decision query");
        let rows = statement
            .query_map([], |row| {
                Ok(Decision {
                    pid: row.get(0)?,
                    provenance: row.get(1)?,
                    operation: row.get(2)?,
                    status: row.get(3)?,
                })
            })
            .expect("query the decisions");
        rows.collect::<Result<Vec<_>, _>>().expect("decisions")
    }

    /// Every invocation report the host stored, oldest first.
    pub(super) fn caller_reports(&self) -> Vec<CallerReport> {
        let connection =
            Connection::open(self.home.join(".orbit/orbit.db")).expect("open the audit database");
        let mut statement = connection
            .prepare(
                "SELECT report_scope, command, COALESCE(subcommand, ''), COALESCE(tool_name, ''), \
                 role, status, pid, peer_pid, workspace_id, COALESCE(error_message, '') \
                 FROM caller_reports ORDER BY id",
            )
            .expect("prepare the report query");
        let rows = statement
            .query_map([], |row| {
                Ok(CallerReport {
                    scope: row.get(0)?,
                    command: row.get(1)?,
                    subcommand: row.get(2)?,
                    tool: row.get(3)?,
                    role: row.get(4)?,
                    status: row.get(5)?,
                    pid: row.get(6)?,
                    peer_pid: row.get(7)?,
                    workspace: row.get(8)?,
                    error: row.get(9)?,
                })
            })
            .expect("query the reports");
        rows.collect::<Result<Vec<_>, _>>().expect("caller reports")
    }

    /// Serve MCP from the workspace, as an operator's client would start it.
    pub(super) fn serve(&self) -> McpHost {
        let mut server = self
            .orbit(true)
            .args(["mcp", "serve", "--operator", "--toolset", "plugins"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start the MCP server");
        let stdin = server.stdin.take().expect("server stdin");
        let stdout = BufReader::new(server.stdout.take().expect("server stdout"));
        let mut host = McpHost {
            server,
            stdin,
            stdout,
            next_id: 0,
        };
        host.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "host-route-test", "version": "0" },
            }),
        );
        host.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        host
    }

    /// The id a routed call names this host's workspace by.
    pub(super) fn workspace_id(&self) -> String {
        let listed = self.ok(&["workspace", "list", "--format", "json"]);
        let rows: Value = serde_json::from_slice(&listed.stdout).expect("workspace list JSON");
        rows[0]["id"].as_str().expect("workspace id").to_string()
    }

    /// The titles of every task in the workspace.
    pub(super) fn task_titles(&self) -> String {
        let listed = self.ok(&["tool", "run", "orbit.task.list", "--input", "{}"]);
        String::from_utf8_lossy(&listed.stdout).into_owned()
    }

    /// Enable [`PEER`]: a read-only tool, a mutating tool the operator
    /// opened to agents, one kept the operator's, a read-only tool no test
    /// puts in a callback ceiling, and a host-global mutation.
    pub(super) fn add_peer(&self) {
        let tree = self.root.join("sources").join(PEER).join(".orbit-plugin");
        std::fs::create_dir_all(tree.join("bin")).expect("peer tree");
        let backend = tree.join("bin/backend.py");
        std::fs::write(&backend, PEER_BACKEND).expect("peer backend");
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
            .expect("chmod peer backend");
        let tool = |name: &str, kind: &str, more: &str, scope: &str| {
            format!(
                "    - name: {name}\n      description: Record the call.\n      \
                 execution_kind: {kind}\n{more}      mcp_scope: {scope}\n"
            )
        };
        std::fs::write(
            tree.join("plugin.yaml"),
            format!(
                "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {PEER}\n  version: 0.1.0\n  \
                 description: Host route peer fixture.\nspec:\n  permissions:\n    fs:\n      \
                 write: [\"{{{{plugin_state}}}}\"]\n  backend:\n    type: exec\n    \
                 command: bin/backend.py\n  tools:\n{}{}{}{}{}",
                tool("look", "read_only", "", "workspace"),
                tool(
                    "file",
                    "mutating",
                    "      agent_callable: true\n",
                    "workspace"
                ),
                tool("change", "mutating", "", "workspace"),
                tool("unlisted", "read_only", "", "workspace"),
                tool("gchange", "mutating", "", "global"),
            ),
        )
        .expect("peer manifest");
        let source = tree.parent().expect("peer source").to_str().expect("utf8");
        self.ok(&[
            "plugin",
            "add",
            source,
            "--enable",
            "--grant",
            "fs,agent_tools",
        ]);
    }

    /// The tools [`PEER`]'s backend was run for, in order.
    pub(super) fn peer_ran(&self) -> Vec<String> {
        let ran = self
            .home
            .join(".orbit/state/plugins")
            .join(PEER)
            .join("ran");
        std::fs::read_to_string(ran)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn start_tool(&self, mut orbit: Command, tool: &str, steps: &Value) -> Child {
        self.stage(steps);
        orbit
            .args([
                "tool",
                "run",
                &format!("{NAMESPACE}.{tool}"),
                "--input",
                "{}",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the plugin tool")
    }

    fn add_plugin(&self, orbit_tools: &[&str], unconfined: bool) {
        let tree = self
            .root
            .join("sources")
            .join(NAMESPACE)
            .join(".orbit-plugin");
        std::fs::create_dir_all(tree.join("bin")).expect("plugin tree");
        let backend = tree.join("bin/backend.py");
        std::fs::write(&backend, BACKEND).expect("backend");
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
            .expect("chmod backend");
        std::fs::write(
            tree.join("plugin.yaml"),
            format!(
                "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {NAMESPACE}\n  version: 0.1.0\n  \
                 description: Host route fixture.\nspec:\n  permissions:\n    \
                 orbit_tools: [{}]\n    fs:\n      read: [\"{}\"]\n      \
                 write: [\"{{{{plugin_state}}}}\"]\n  \
                 backend:\n    type: exec\n{}    command: bin/backend.py\n  tools:\n    - name: call\n      \
                 description: Run the staged steps.\n      execution_kind: mutating\n      \
                 mcp_scope: workspace\n    - name: acall\n      \
                 description: Run the staged steps for an agent.\n      \
                 execution_kind: mutating\n      agent_callable: true\n      \
                 mcp_scope: workspace\n    - name: gcall\n      \
                 description: Run the staged steps with no workspace.\n      \
                 execution_kind: mutating\n      mcp_scope: global\n    - name: echo\n      \
                 description: Answer.\n      execution_kind: read_only\n      \
                 mcp_scope: global\n    - name: openecho\n      \
                 description: Answer, as a change agents may make.\n      \
                 execution_kind: mutating\n      agent_callable: true\n      \
                 mcp_scope: workspace\n    - name: keptecho\n      \
                 description: Answer, as a change kept the operator's.\n      \
                 execution_kind: mutating\n      mcp_scope: workspace\n    \
                 - name: gkeptecho\n      \
                 description: Answer, as a host-global change kept the operator's.\n      \
                 execution_kind: mutating\n      mcp_scope: global\n",
                orbit_tools.join(", "),
                self.work.display(),
                if unconfined { "    sandbox: none\n" } else { "" }
            ),
        )
        .expect("manifest");
        let source = tree.parent().expect("source").to_str().expect("utf8");
        self.ok(&[
            "plugin",
            "add",
            source,
            "--enable",
            "--grant",
            if unconfined {
                "orbit_tools,fs,agent_tools,unsandboxed"
            } else {
                "orbit_tools,fs,agent_tools"
            },
        ]);
    }
}

/// An `orbit mcp serve` a test drives as the backend's host.
pub(super) struct McpHost {
    server: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpHost {
    pub(super) fn pid(&self) -> u32 {
        self.server.id()
    }

    /// Call `tool` and return the whole JSON-RPC answer.
    pub(super) fn call(&mut self, tool: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin, "{message}").expect("write to the MCP server");
        self.stdin.flush().expect("flush the MCP server's input");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            let read = self
                .stdout
                .read_line(&mut line)
                .expect("read the MCP server");
            assert_ne!(read, 0, "the MCP server closed before answering {method}");
            let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if message["id"] == json!(id) {
                return message;
            }
        }
    }
}

impl Drop for McpHost {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

/// Where a fixture root goes. The macOS profile lets every backend write the
/// OS scratch directories, so a store there would prove nothing: the root
/// goes under the build's own scratch directory instead.
fn fixture_parent() -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
    } else {
        test_env::canonical_temp_dir()
    }
}

fn text(output: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A nested `orbit tool run orbit.task.add` step that files `title`.
pub(super) fn add_task(title: &str) -> Value {
    let input = json!({
        "title": title,
        "description": "host route fixture",
        "complexity": "low",
        "model": "codex",
    });
    json!({ "orbit": ["tool", "run", "orbit.task.add", "--input", input.to_string()] })
}

/// One raw tool-call frame on the route, made from `workspace`.
pub(super) fn route_call(tool: &str, workspace: Value) -> Value {
    json!({ "route": {
        "schema_version": 2,
        "tool": tool,
        "input": {},
        "workspace": workspace,
        "entry_point": "cli",
        "key": "raw-frame-1",
    } })
}

/// The one frame the host wrote for a call it refused before dispatch.
#[track_caller]
pub(super) fn refused_unanswered<'a>(result: &'a Value, kind: &str) -> &'a str {
    let frames = result["frames"].as_array().expect("route frames");
    assert_eq!(
        frames.len(),
        1,
        "a refused call is never accepted: {result}"
    );
    assert_eq!(frames[0]["answered"], false, "{result}");
    assert_eq!(frames[0]["error"]["kind"], kind, "{result}");
    frames[0]["error"]["message"].as_str().expect("message")
}

/// Whether this platform's real confinement can apply to `test`'s backend:
/// Landlock on Linux, `sandbox-exec` on macOS. A skip says why.
pub(super) fn sandbox_available(test: &str) -> bool {
    if cfg!(target_os = "macos") {
        return orbit_exec::macos_sandbox_test_guard(&orbit_common::EnvSnapshot::capture(), test);
    }
    let probe = orbit_exec::probe_landlock();
    if !probe.available {
        #[expect(
            clippy::print_stdout,
            reason = "the skip notice is the only record of a skipped native Landlock run"
        )]
        {
            println!("skipping {test}: {}", probe.detail);
        }
    }
    probe.available
}
