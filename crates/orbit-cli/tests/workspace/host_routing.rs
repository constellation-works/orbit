//! [ORB-14449] Task ids route to the host their prefix names, and `--host`
//! names the host for `--workspace` and `--pull`.
//!
//! Host A is the fleet's local install (`LB`); host B is a second install
//! (`BR`) reached through the fake `ssh` (see `host_fleet`). Everything B
//! reports — its workspace, its refusals — is what B's own binary answered.

mod handoff_retry;
mod handoff_revocation;

use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest};
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
use orbit_core::test_support::fixture_engine::blocked_workflow_failure_update;
use orbit_types::task::{TaskArtifact, TaskComplexity, TaskHistoryEntry, TaskStatus};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use crate::child_guard::ChildGuard;
use crate::git_repo;
use crate::host_dashboard::Dashboard;
use crate::host_fleet::{Fleet, Install};

/// `cmd!` splits the formatted command on whitespace and appends extra arguments.
macro_rules! cmd {
    ($line:literal) => { argv(&format!($line)) };
    ($line:literal, $($extra:expr),+ $(,)?) => {{
        let mut args = argv(&format!($line));
        $(args.push($extra.to_string());)+
        args
    }};
}

/// Run named contract rows in their isolated child process.
macro_rules! contract_wrapper {
    ($name:ident, $($scenario:ident),+ $(,)?) => {{
        if crate::isolated_test::run_in_child(concat!("host_routing::", stringify!($name))) {
            return;
        }
        $(
            tracing::info!(case = stringify!($scenario), "CLI contract row");
            $scenario();
        )+
    }};
}

/// The `ORBIT_OPERATOR` session environment.
const OPERATOR: &[(&str, &str)] = &[("ORBIT_OPERATOR", "1")];

/// `codex` is canonical; other names log attribution warnings to stderr.
const OPERATOR_AGENT: &[(&str, &str)] = &[("ORBIT_OPERATOR", "1"), ("ORBIT_AGENT_NAME", "codex")];

const FEDERATED: &[&str] = &["mcp", "serve", "--mode", "federated"];

const FEDERATED_OPERATOR: &[&str] = &["mcp", "serve", "--mode", "federated", "--operator"];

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
        assert!(remote_task.starts_with("BR-"), "BR ids: {remote_task}");
        assert!(local_task.starts_with("LB-"), "LB ids: {local_task}");
        Self {
            fleet,
            bravo,
            remote_task,
            local_task,
            local_runtime,
            remote_runtime,
        }
    }

    /// Run on host A from its checkout with `env` set.
    fn run<S: AsRef<str>>(&self, args: &[S], env: &[(&str, &str)]) -> Output {
        let args = strs(args);
        let (home, repo) = (&self.fleet.local.home, &self.fleet.local_repo);
        let mut command = self.fleet.orbit_in(home, repo, &args);
        command.envs(env.iter().copied());
        command.output().expect("spawn orbit")
    }

    /// Run on host A, expecting success.
    fn ok_with<S: AsRef<str>>(&self, args: &[S], env: &[(&str, &str)]) -> Output {
        expect_ok(self.run(args, env), &strs(args))
    }

    fn json_with<S: AsRef<str>>(&self, args: &[S], env: &[(&str, &str)]) -> Value {
        parse(&self.ok_with(args, env).stdout, &strs(args))
    }

    /// Run on host A from its checkout and parse the JSON answer.
    fn json<S: AsRef<str>>(&self, args: &[S]) -> Value {
        self.json_with(args, &[])
    }

    /// A successful run's human stdout, as a pipe reads it.
    fn text<S: AsRef<str>>(&self, args: &[S]) -> String {
        String::from_utf8(self.ok_with(args, &[]).stdout).expect("task show output is UTF-8")
    }

    /// A successful run's stdout on a pseudo-terminal `columns` wide, with
    /// the PTY's CRLF line endings folded to LF.
    fn terminal<S: AsRef<str>>(&self, args: &[S], columns: u16) -> String {
        let (home, cwd) = (&self.fleet.local.home, &self.fleet.local_repo);
        let output = self
            .fleet
            .orbit_on_terminal(home, cwd, &strs(args), columns);
        String::from_utf8(output.stdout)
            .expect("terminal output is UTF-8")
            .replace("\r\n", "\n")
    }

    /// Run on host A from its checkout, expecting a refusal; returns
    /// `(code, message)`.
    fn refused<S: AsRef<str>>(&self, args: &[S]) -> (String, String) {
        self.refused_with(args, &[])
    }

    fn refused_with<S: AsRef<str>>(&self, args: &[S], env: &[(&str, &str)]) -> (String, String) {
        let output = self.run(args, env);
        assert!(!output.status.success(), "{:?} must be refused", strs(args));
        let error = error_json(&output, &strs(args));
        (
            error["code"].as_str().unwrap_or_default().to_string(),
            error["error"]
                .as_str()
                .or(error["message"].as_str())
                .unwrap_or_default()
                .to_string(),
        )
    }

    /// A refusal with `code`; returns its message.
    fn refused_as<S: AsRef<str>>(&self, args: &[S], code: &str) -> String {
        let (got, message) = self.refused(args);
        assert_eq!(got, code, "{:?}: {message}", strs(args));
        message
    }

    /// Run on bravo from `cwd` with bravo's own binary and home.
    fn bravo_in<S: AsRef<str>>(&self, cwd: &Path, args: &[S]) -> Output {
        let args = strs(args);
        let output = self.fleet.orbit_in(&self.bravo.home, cwd, &args).output();
        output.expect("spawn orbit on bravo")
    }

    /// Run on bravo from its checkout, expecting success.
    fn bravo_ok<S: AsRef<str>>(&self, args: &[S]) -> Output {
        expect_ok(self.bravo_in(&self.bravo.repo(), args), &strs(args))
    }

    /// Run on bravo from its checkout and parse the JSON answer.
    fn bravo_json<S: AsRef<str>>(&self, args: &[S]) -> Value {
        parse(&self.bravo_ok(args).stdout, &strs(args))
    }

    /// The route spellings that reach bravo's workspace: the id's prefix
    /// alone, a host-qualified `--workspace`, and `--host`.
    fn routes(&self) -> [String; 3] {
        [
            String::new(),
            format!("--workspace {}", self.bravo_selector()),
            "--host bravo --workspace bravo-ws".to_string(),
        ]
    }

    /// Bravo's own store holds a comment on `id` with this body.
    fn bravo_has_comment(&self, id: &str, body: &str) -> bool {
        comments_in(&self.remote_runtime, id)
            .iter()
            .any(|c| c == body)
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

    /// Nothing was forwarded to a remote host since the last call.
    fn assert_nothing_dialed(&self, why: &str) {
        assert!(self.take_remote_argv().is_empty(), "{why}");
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

    fn call_checked(&mut self, name: &str, arguments: Value, is_error: bool) -> Value {
        let result = self.call(name, arguments);
        let outcome = if is_error { "succeeded" } else { "failed" };
        assert_eq!(result["isError"], is_error, "{name} {outcome}: {result}");
        result["structuredContent"].clone()
    }

    fn call_ok(&mut self, name: &str, arguments: Value) -> Value {
        self.call_checked(name, arguments, false)
    }

    fn call_err(&mut self, name: &str, arguments: Value) -> Value {
        self.call_checked(name, arguments, true)
    }
}

impl Drop for StdioClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Bound both process exit and stdout EOF, including when a descendant holds the pipe.
fn closed_stderr_output(command: &mut Command, args: &[String], timeout: Duration) -> Output {
    let mut child = ChildGuard::spawn(command).expect("spawn orbit");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.read_to_end(&mut bytes).map(|_| bytes);
        let _ = sender.send(result);
    });
    let deadline = Instant::now() + timeout;
    let mut status = None;
    let mut output = None;
    loop {
        if status.is_none() {
            status = child.try_wait().expect("poll orbit");
        }
        if output.is_none() {
            match receiver.try_recv() {
                Ok(result) => output = Some(result.expect("read orbit stdout")),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(error) => panic!("stdout reader failed for {args:?}: {error}"),
            }
        }
        if let Some(status) = status
            && let Some(stdout) = output.take()
        {
            return Output {
                status,
                stdout,
                stderr: Vec::new(),
            };
        }
        assert!(
            Instant::now() < deadline,
            "stalled invocation {args:?} after {timeout:?}; {}",
            orbit_common::test_env::host_load()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn closed_stderr_command_deadline_reports_stall() {
    let mut command = Command::new("sh");
    command
        .args(["-c", "exec sleep 30"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let args = vec!["stalled fixture command".to_string()];
    let started = Instant::now();
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        closed_stderr_output(&mut command, &args, Duration::from_millis(100));
    }))
    .expect_err("stalled command must time out");
    let message = panic.downcast_ref::<String>().expect("timeout diagnostic");
    assert!(message.contains("stalled fixture command"), "{message}");
    assert!(message.contains("host load average"), "{message}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// Observe readiness or EOF without leaving a blocked FIFO reader behind.
#[cfg(target_os = "linux")]
fn observe_fifo(
    file: &mut fs::File,
    readiness: bool,
    timeout: Duration,
    mut child: Option<&mut ChildGuard>,
) -> std::io::Result<()> {
    let deadline = Instant::now() + timeout;
    let mut received = Vec::new();
    loop {
        if let Some(child) = child.as_deref_mut()
            && let Some(status) = child.try_wait()?
        {
            return Err(std::io::Error::other(format!(
                "fixture exited before readiness: {status}"
            )));
        }
        let mut bytes = [0; 64];
        match file.read(&mut bytes) {
            Ok(0) if !readiness => return Ok(()),
            Ok(0) => {}
            Ok(count) if readiness => {
                received.extend_from_slice(&bytes[..count]);
                if received == b"ready\n" {
                    return Ok(());
                }
                if !b"ready\n".starts_with(&received) {
                    return Err(std::io::Error::other("unexpected FIFO readiness"));
                }
            }
            Ok(_) => {
                return Err(std::io::Error::other(
                    "unexpected FIFO data after readiness",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                if readiness {
                    "FIFO readiness timed out"
                } else {
                    "FIFO EOF timed out"
                },
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
fn open_fifo_observer(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

/// Poll a fixture process with a deadline, including after a kill.
#[cfg(target_os = "linux")]
fn wait_fixture(
    child: &mut ChildGuard,
    timeout: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "fixture exit timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A killed fixture runs no destructors, so its separately grouped command
/// must still die with it.
#[cfg(target_os = "linux")]
#[test]
fn closed_stderr_command_dies_with_its_fixture() {
    use std::os::unix::process::ExitStatusExt;

    const NAME: &str = "host_routing::closed_stderr_command_dies_with_its_fixture";
    const FIFO: &str = "ORBIT_TEST_CLOSED_STDERR_FIFO";
    const MODE: &str = "ORBIT_TEST_CLOSED_STDERR_MODE";
    const BOUND: Duration = Duration::from_secs(10);
    const SHORT: Duration = Duration::from_millis(200);

    if let Some(fifo) = std::env::var_os(FIFO) {
        match std::env::var(MODE).expect("fixture mode").as_str() {
            "early" => std::process::exit(73),
            "after-ready" => {
                let mut writer = fs::OpenOptions::new()
                    .write(true)
                    .open(fifo)
                    .expect("open FIFO");
                writer.write_all(b"ready\n").expect("write readiness");
                std::process::exit(73);
            }
            "missing-writer" => {
                std::thread::sleep(Duration::from_secs(30));
                return;
            }
            "live" => {}
            mode => panic!("unknown fixture mode: {mode}"),
        }
        // The descendant writes readiness and retains the FIFO across exec.
        let mut command = Command::new("sh");
        let script = r#"exec 3>"$1"; sh -c 'echo ready >&3; exec sleep 30' & wait"#;
        command
            .args(["-c", script, "sh"])
            .arg(fifo)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let args = vec!["orphaned fixture command".to_string()];
        closed_stderr_output(&mut command, &args, Duration::from_secs(60));
        return;
    }

    orbit_common::test_env::assert_child_test_exists(NAME);
    let root = tempfile::tempdir().expect("fixture root");
    let fifo = root.path().join("held");
    orbit_common::test_env::create_fixture_fifo(&fifo).expect("fixture FIFO");
    let mut held = open_fifo_observer(&fifo).expect("open FIFO observer");
    let spawn = |mode: &str| {
        let mut command = Command::new(std::env::current_exe().expect("test binary"));
        orbit_common::test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .args(["--exact", NAME, "--nocapture"])
            .env(FIFO, &fifo)
            .env(MODE, mode);
        ChildGuard::new(command.spawn().expect("spawn fixture"))
    };

    for mode in ["early", "after-ready"] {
        let mut child = spawn(mode);
        // Force the post-readiness exit to precede observation; observe the
        // early exit directly while it happens.
        if mode == "after-ready" {
            assert_eq!(
                wait_fixture(&mut child, BOUND)
                    .expect("fixture exit")
                    .code(),
                Some(73)
            );
        }
        let started = Instant::now();
        let error = observe_fifo(&mut held, true, BOUND, Some(&mut child))
            .expect_err("exited fixture must fail readiness");
        assert!(
            error
                .to_string()
                .contains("fixture exited before readiness"),
            "{error}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        // Drain the post-exit readiness before the next fixture.
        let mut bytes = [0; 64];
        let _ = held.read(&mut bytes);
    }

    let mut child = spawn("missing-writer");
    assert_eq!(
        observe_fifo(&mut held, true, SHORT, Some(&mut child))
            .expect_err("missing writer")
            .kind(),
        std::io::ErrorKind::TimedOut
    );
    child.kill().expect("kill missing-writer fixture");
    assert_eq!(
        wait_fixture(&mut child, BOUND)
            .expect("reap missing-writer fixture")
            .signal(),
        Some(libc::SIGKILL)
    );

    let mut child = spawn("live");
    observe_fifo(&mut held, true, BOUND, Some(&mut child)).expect("fixture command readiness");
    assert_eq!(
        observe_fifo(&mut held, false, SHORT, None)
            .expect_err("live writer holds FIFO")
            .kind(),
        std::io::ErrorKind::TimedOut
    );
    child.kill().expect("kill ready fixture");
    assert_eq!(
        wait_fixture(&mut child, BOUND)
            .expect("reap fixture")
            .signal(),
        Some(libc::SIGKILL),
        "fixture must be killed, not exit independently"
    );
    observe_fifo(&mut held, false, BOUND, None)
        .expect("the command group outlived its killed fixture");
}

/// The argv words of a whitespace-separated command line.
fn argv(line: &str) -> Vec<String> {
    line.split_whitespace().map(ToOwned::to_owned).collect()
}

/// `text` contains `needle`; `why` names the case.
fn has(text: &str, needle: &str, why: &str) {
    let found = text.contains(needle);
    assert!(found, "{why}: expected {needle:?} in {text}");
}

fn strs<S: AsRef<str>>(args: &[S]) -> Vec<&str> {
    args.iter().map(AsRef::as_ref).collect()
}

fn out(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn err(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn federated_decisions() -> Vec<&'static str> {
    "mcp serve --mode federated --toolset decisions"
        .split_whitespace()
        .collect()
}

fn expect_ok(output: Output, args: &[&str]) -> Output {
    let ok = output.status.success();
    assert!(ok, "{args:?} failed: {}{}", out(&output), err(&output));
    output
}

fn parse(stdout: &[u8], args: &impl std::fmt::Debug) -> Value {
    serde_json::from_slice(stdout).unwrap_or_else(|error| {
        let text = String::from_utf8_lossy(stdout);
        panic!("{args:?} JSON: {error}: {text}")
    })
}

/// The JSON a failed command printed on stderr (or stdout).
fn error_json(output: &Output, args: &[&str]) -> Value {
    serde_json::from_slice(&output.stderr)
        .or_else(|_| serde_json::from_slice(&output.stdout))
        .unwrap_or_else(|_| panic!("{args:?} error JSON: {}{}", out(output), err(output)))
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

/// A low-complexity task to build on.
fn low(title: &str) -> TaskAddParams {
    TaskAddParams {
        title: title.into(),
        complexity: TaskComplexity::Low,
        ..Default::default()
    }
}

fn add_task(runtime: &Run, title: &str) -> String {
    task::add_task(runtime, low(title))
        .expect("fixture task")
        .id
        .to_string()
}

/// A backlog task held by the human crew `dk`.
fn add_human_task(runtime: &Run, title: &str) -> String {
    let params = TaskAddParams {
        crew: Some("dk".into()),
        status: Some(TaskStatus::Backlog),
        ..low(title)
    };
    task::add_task(runtime, params)
        .expect("human task")
        .id
        .to_string()
}

/// Make crew `dk` human in the config under `home`.
fn make_dk_human(home: &Path) {
    let path = home.join(".orbit/config.toml");
    let mut config: toml_edit::DocumentMut = fs::read_to_string(&path)
        .expect("read config")
        .parse()
        .expect("parse config");
    config["crews"]["dk"]["kind"] = toml_edit::value("human");
    fs::write(&path, config.to_string()).expect("write human crew");
}

fn comments_in(runtime: &Run, id: &str) -> Vec<String> {
    task::get_task_comments(runtime.stored(), id)
        .expect("owning task comments")
        .into_iter()
        .map(|comment| comment.message)
        .collect()
}

fn history_len(runtime: &Run, id: &str) -> usize {
    task::get_task_history(runtime.stored(), id)
        .expect("task history")
        .len()
}

fn task_show_projections_match_the_owning_host() {
    let routed = Routed::new();
    let remote = routed.remote_task.as_str();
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

    let all = "title,comments,readiness,terminal";
    let mut local_projections = BTreeMap::new();
    for fields in ["title", "comments", "readiness", "terminal", all] {
        let args = cmd!("task show {remote} --fields {fields} --json");
        let local = routed.bravo_json(&args);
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
                    let single: &Value = &local_projections[field];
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
        assert_eq!(routed.json(&args), local, "{args:?}");
    }

    // All projection shapes cross the prefix route above. The other actual
    // selector spellings converge before the same renderer; compare every
    // field in one real payload on each, preserving destination/forwarding.
    for route in &routed.routes()[1..] {
        let args = cmd!("task show {remote} --fields {all} --json {route}");
        assert_eq!(routed.json(&args), local_projections[all], "{args:?}");
    }

    let args = cmd!("task show {remote} --fields readiness");
    let text = routed.text(&args);
    let value = text
        .trim()
        .strip_prefix("readiness: ")
        .unwrap_or_else(|| panic!("readiness field line: {text}"));
    let shown: Value = serde_json::from_str(value).expect("full readiness object");
    assert_eq!(shown, local_projections["readiness"], "{args:?}");

    // The owning host's tool answer is bounded; a routed `task show` still
    // prints the whole record.
    let append_history = (0..30)
        .map(|row| TaskHistoryEntry::new(chrono::Utc::now(), "system", format!("row_{row}")))
        .collect();
    orbit_core::test_support::EngineHost::new(&routed.remote_runtime)
        .apply_task_automation_update(
            remote,
            TaskAutomationUpdate {
                append_history,
                ..Default::default()
            },
        )
        .expect("long fixture history");
    let args = cmd!("task show {remote} --json");
    let local = routed.bravo_json(&args);
    let shown = routed.json(&args);
    assert!(local["history"].as_array().expect("history").len() > 20);
    assert_eq!(shown["history"], local["history"]);
    assert_eq!(shown["comments"], local["comments"]);
    assert!(shown.get("history_omitted").is_none(), "{shown}");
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

/// Routed `orbit task show` text prints the same `Next:` and `Final Recovery:`
/// words as the local CLI, and its JSON carries both objects.
fn routed_task_show_prints_the_same_blocked_guidance() {
    let routed = Routed::new();
    let id = add_task(&routed.remote_runtime, "blocked on bravo");
    let run_id = "jrun-routed-guidance";
    block_with_final_recovery(&routed.remote_runtime, &routed.bravo.repo(), &id, run_id);
    let shown = routed.json(&cmd!("task show {id} --json"));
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
    let before = chrono::Utc::now();
    let text = routed.text(&cmd!("task show {id}"));
    let after = chrono::Utc::now();
    let raw_at = shown["final_recovery"]["at"].as_str().unwrap();
    let ats = [
        crate::short_time::short_utc_str_at(raw_at, before),
        crate::short_time::short_utc_str_at(raw_at, after),
    ];
    let next_expected = format!(
        "Next: move the task back to backlog with `orbit task update {id} --status backlog` to run it again"
    );
    assert!(
        text.lines().any(|line| line == next_expected),
        "routed show Next: line:\n{text}"
    );
    assert!(
        ats.iter().any(|at| {
            let expected = format!("Final Recovery: escalate (escalated) by run {run_id} at {at}");
            text.lines().any(|line| line == expected)
        }),
        "routed show Final Recovery: line ({ats:?}):\n{text}"
    );
}

fn assert_fits(text: &str, columns: u16) {
    for line in text.lines() {
        let fits = line.chars().count() <= usize::from(columns);
        assert!(fits, "{columns} columns overflow: {line:?}\n{text}");
    }
}

/// The words of `text`, in order.
fn words(text: &str) -> Vec<&str> {
    text.split_whitespace().collect()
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
            description: format!(
                "{FIRST_PARAGRAPH}\nA second paragraph keeps its own explicit line break."
            ),
            acceptance_criteria: vec![CRITERION.into()],
            ..low("Wrapped routed task show")
        },
    )
    .expect("fixture task")
    .id
    .to_string();

    for route in &routed.routes() {
        let show = cmd!("task show {id} {route}");
        let piped = routed.text(&show);
        for (line, what) in [
            (format!("Description: {FIRST_PARAGRAPH}"), "description"),
            (format!("  - {CRITERION}"), "criterion"),
        ] {
            let whole = piped.lines().any(|l| l == line);
            assert!(whole, "{show:?} keeps the {what} whole in a pipe:\n{piped}");
        }
        for columns in [60, 80, 120] {
            let shown = routed.terminal(&show, columns);
            assert_fits(&shown, columns);
            let at = format!("{show:?} at {columns} columns");
            let (kept, whole) = (words(&shown), words(&piped));
            assert_eq!(kept, whole, "{at} keeps every word:\n{shown}");
            let wraps = shown.lines().count() > piped.lines().count();
            assert!(wraps, "{at} must wrap its prose:\n{shown}");
            let lines = shown.lines().collect::<Vec<_>>();
            let item = lines
                .iter()
                .position(|line| line.starts_with("  - The routed criterion"))
                .unwrap_or_else(|| panic!("criterion item at {columns} columns:\n{shown}"));
            let wrapped = lines[item + 1..]
                .iter()
                .take_while(|line| line.starts_with(' '))
                .collect::<Vec<_>>();
            let indented = !wrapped.is_empty() && wrapped.iter().all(|l| l.starts_with("  "));
            assert!(indented, "indent kept at {columns}:\n{shown}");
        }
    }

    // The routes converge on one renderer, so the field, plain and JSON
    // shapes run once, on the prefix route.
    let record_piped = routed.text(&cmd!("task show {id}"));
    let fields = cmd!("task show {id} --fields title,description");
    let fields_piped = routed.text(&fields);
    let plain = cmd!("task show {id} --format plain");
    let json = cmd!("task show {id} --json");
    let expected_json = routed.json(&json);
    for columns in [60, 80, 120] {
        let shown = routed.terminal(&fields, columns);
        assert_fits(&shown, columns);
        let at = format!("--fields at {columns} columns");
        let (kept, whole) = (words(&shown), words(&fields_piped));
        assert_eq!(kept, whole, "{at} keeps every word:\n{shown}");
        let wraps = shown.lines().count() > fields_piped.lines().count();
        assert!(wraps, "{at} must wrap its prose:\n{shown}");
        let plain_shown = routed.terminal(&plain, columns);
        assert_eq!(plain_shown, record_piped, "--format plain at {columns}");
        let json_shown = parse(routed.terminal(&json, columns).as_bytes(), &json);
        assert_eq!(json_shown, expected_json, "--json at {columns} columns");
    }
}

/// Routed `orbit task show` text shows terminal controls stored in a task as
/// escapes, as the local show does; its JSON keeps the stored text.
fn routed_task_show_neutralizes_terminal_controls() {
    let routed = Routed::new();
    let title = "Probe \u{1b}[31mred\u{9b}0m";
    let description = "Body \u{1b}]52;c;YWJj\u{07}clipboard\nsecond\tline \u{7f}tail";
    let comment = "Note \u{1b}[2K\u{9b}2Kdone";
    let id = task::add_task(
        &routed.remote_runtime,
        TaskAddParams {
            description: description.into(),
            ..low(title)
        },
    )
    .expect("fixture task")
    .id
    .to_string();
    routed.json(&cmd!("task update {id} --json --comment", comment));

    let shown = routed.json(&cmd!("task show {id} --json"));
    assert_eq!(shown["title"], title, "{shown}");
    assert_eq!(shown["description"], description, "{shown}");
    assert_eq!(shown["comments"][0]["message"], comment, "{shown}");
    for (show, expected) in [
        (
            cmd!("task show {id}"),
            r"Title: Probe \u{1b}[31mred\u{9b}0m",
        ),
        (
            cmd!("task show {id} --fields title,description"),
            "\\u{1b}]52;c;YWJj\\u{7}clipboard\nsecond\tline \\u{7f}tail",
        ),
        // Comments print as JSON, which has its own escape for ESC.
        (
            cmd!("task show {id} --fields comments"),
            r"\u001b[2K\u{9b}2Kdone",
        ),
    ] {
        let text = routed.text(&show);
        let leaked = text
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\t'));
        assert!(!leaked, "{show:?} leaked a control: {text:?}");
        has(&text, expected, "the visible text stays");
    }
}

fn cli_task_ids_route_to_the_host_their_prefix_names() {
    let routed = Routed::new();
    let remote = routed.remote_task.as_str();
    let local_id = routed.local_task.as_str();
    routed.take_remote_argv();

    let shown = routed.json(&cmd!("task show {remote} --json"));
    assert_eq!(shown["id"], remote);
    assert_eq!(shown["host"]["name"], "bravo", "B answered: {shown}");
    assert_eq!(shown["host"]["machine_id"], routed.bravo.machine_id);
    assert_eq!(shown["workspace"]["name"], "bravo-ws", "{shown}");

    let updated = routed.json(&cmd!(
        "task update {remote} --json --comment",
        "routed from A"
    ));
    assert_eq!(updated["host"]["name"], "bravo");
    let landed = routed.bravo_has_comment(remote, "routed from A");
    assert!(landed, "the comment landed in B's store");

    let tool = routed.json(&cmd!(
        "tool run orbit.task.show --input",
        json!({ "id": remote })
    ));
    assert_eq!(tool["id"], remote, "`tool run` routes the same way: {tool}");
    let dialed = routed.take_remote_argv();
    assert!(!dialed.is_empty(), "the remote calls went over SSH");

    let local = routed.json(&cmd!("task show {local_id} --json"));
    assert_eq!(local["id"], local_id);
    assert!(local.get("host").is_none(), "a local id runs in-process");
    routed.assert_nothing_dialed("a local-prefix id opens no remote session");

    let message = routed.refused_as(&["task", "show", "ZZ-1", "--json"], "unknown_task_prefix");
    has(&message, "ZZ", "the refusal names the prefix");
    routed.assert_nothing_dialed("an unregistered prefix dials no host");

    routed.fleet.unroute("bravo");
    // An unreachable owner is not a missing task.
    let message = routed.refused_as(&cmd!("task show {remote} --json"), "owner_unreachable");
    has(&message, "bravo", "the refusal names the host");
}

fn federated_mcp_routes_an_id_only_call_by_prefix() {
    let routed = Routed::new();
    let remote = routed.remote_task.as_str();
    let mut client = StdioClient::spawn(&routed.fleet, FEDERATED);

    let shown = client.call_ok("orbit_task_show", json!({ "id": remote }));
    assert_eq!(shown["id"], remote);
    assert_eq!(shown["workspace"]["name"], "bravo-ws", "{shown}");
    let update = json!({ "id": remote, "comment": "routed over federated MCP" });
    client.call_ok("orbit_task_update", update);
    let landed = routed.bravo_has_comment(remote, "routed over federated MCP");
    assert!(landed, "the federated write landed in B's store");

    // Routed updates share the task app's update input rules on the destination:
    // complexity aliases, object-only hold + shared error message, not_before
    // set/clear/refusal, and `type` wire name.
    let updated = client.call_ok(
        "orbit_task_update",
        json!({
            "id": remote,
            "complexity": "big",
            "type": "bug",
            "hold": { "reason": "Waiting on remote", "until": "Remote clears" },
            "not_before": "2099-02-01T10:00:00+01:00",
        }),
    );
    assert_eq!(updated["complexity"], "hard", "{updated}");
    assert_eq!(updated["type"], "bug", "{updated}");
    assert_eq!(updated["hold"]["reason"], "Waiting on remote", "{updated}");
    assert_eq!(updated["not_before"], "2099-02-01T09:00:00Z", "{updated}");

    let bad_hold = client.call_err(
        "orbit_task_update",
        json!({ "id": remote, "hold": { "reason": "only" } }),
    );
    assert_eq!(bad_hold["code"], "invalid_input", "{bad_hold}");
    has(
        bad_hold["message"].as_str().unwrap_or_default(),
        "hold must be an object with string fields reason and until",
        "routed malformed hold uses the shared task-app message",
    );
    for invalid in [
        json!({ "id": remote, "hold": ["waiting", "tomorrow"] }),
        json!({ "id": remote, "complexity": "unassessed" }),
        json!({ "id": remote, "not_before": "tomorrow" }),
    ] {
        let refused = client.call_err("orbit_task_update", invalid.clone());
        assert_eq!(refused["code"], "invalid_input", "{invalid}: {refused}");
    }
    let bad_type_key = client.call_err(
        "orbit_task_update",
        json!({ "id": remote, "task_type": "feature" }),
    );
    assert_eq!(
        bad_type_key["code"], "tool_not_on_this_host",
        "{bad_type_key}"
    );
    has(
        bad_type_key["message"].as_str().unwrap_or_default(),
        "'task_type'",
        "federated mux refuses HTTP wire key `task_type` against the destination schema",
    );
    let cleared = client.call_ok(
        "orbit_task_update",
        json!({ "id": remote, "hold": {}, "not_before": "" }),
    );
    assert!(cleared.get("hold").is_none(), "{cleared}");
    assert!(cleared.get("not_before").is_none(), "{cleared}");

    routed.take_remote_argv();
    let local = client.call_ok("orbit_task_show", json!({ "id": routed.local_task }));
    assert_eq!(local["id"], routed.local_task);
    routed.assert_nothing_dialed("a local-prefix id is served in-process");

    let unknown = client.call_err("orbit_task_show", json!({ "id": "ZZ-1" }));
    assert_eq!(unknown["code"], "unknown_task_prefix", "{unknown}");
    drop(client);

    // A v1 server does not relay: it names the holder instead of reporting
    // the task missing.
    let mut v1 = StdioClient::spawn(&routed.fleet, &["mcp", "serve"]);
    routed.take_remote_argv();
    let refused = v1.call_err("orbit_task_show", json!({ "id": remote }));
    assert_eq!(refused["code"], "task_prefix_remote", "{refused}");
    let message = refused["message"].as_str().unwrap_or_default();
    has(message, "bravo", "the refusal names the holder");
    routed.assert_nothing_dialed("a v1 server dials nothing");
}

fn a_routed_call_carries_the_callers_authority_and_no_more() {
    let routed = Routed::new();
    let remote = routed.remote_task.as_str();
    let reset = cmd!("task review-reset {remote} --lineage review:none --reason routed --json");
    routed.take_remote_argv();

    // An agent that also sets the operator override is still an agent: the
    // destination is asked for no operator session and refuses an
    // operator-only call as it refuses any agent's.
    let (code, message) = routed.refused_with(&reset, OPERATOR_AGENT);
    let dialed = routed.take_remote_argv();
    let no_operator = dialed.iter().all(|line| !line.contains("--operator"));
    assert!(!dialed.is_empty() && no_operator, "agent asked: {dialed:?}");
    let denied = ["capability_denied", "capability_refused"];
    assert!(denied.contains(&code.as_str()), "agent: {code}: {message}");

    // The same call as an operator gets past authorization on B and fails
    // on the missing lineage instead.
    let (operator_code, operator_message) = routed.refused_with(&reset, OPERATOR);
    let dialed = routed.take_remote_argv();
    let asked = dialed.iter().any(|line| line.contains("--operator"));
    assert!(asked, "an operator CLI is an operator on B: {dialed:?}");
    let past = !denied.contains(&operator_code.as_str());
    assert!(past, "operator: {operator_code}: {operator_message}");
    assert_eq!(operator_code, "invalid_input", "{operator_message}");
    // backend.rs `review_reset` no-ledger.
    has(&operator_message, "lineage", "refusal names the lineage");
}

/// A shell holding no capability is refused `orbit attention` whatever scope it
/// names: a workspace, host or `--all` selector must not route around the
/// grant-only rule through the federated read.
fn a_shell_without_a_capability_reads_no_attention_through_a_selector() {
    let routed = Routed::new();
    let bravo = routed.bravo_selector();
    let cases = [
        "attention --json".to_string(),
        "attention --workspace local-ws --json".to_string(),
        format!("attention --workspace {bravo} --json"),
        "attention --host bravo --workspace bravo-ws --json".to_string(),
        "attention --all --json".to_string(),
        "attention --host bravo --json".to_string(),
    ];
    for line in &cases {
        routed.refused_as(&argv(line), "capability_denied");
    }
    // An operator still reads across hosts.
    routed.ok_with(&["attention", "--all", "--json"], OPERATOR);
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
    let titles = ["local attention fixture", "remote attention fixture"];
    for (home, repo, title) in [
        (
            &routed.fleet.local.home,
            &routed.fleet.local_repo,
            titles[0],
        ),
        (&routed.bravo.home, &routed.bravo.repo(), titles[1]),
    ] {
        let args = [
            "notice", "post", "--kind", "warn", "--title", title, "--json",
        ];
        let mut command = routed.fleet.orbit_in(home, repo, &args);
        command.envs(OPERATOR.iter().copied());
        expect_ok(command.output().unwrap(), &args);
    }
    let (code, message) = routed.refused_with(
        &["attention", "--workspace", "ws_missing_candidate", "--json"],
        OPERATOR,
    );
    has(&message, "ws_missing_candidate", &code);
    let mut initial = StdioClient::spawn(&routed.fleet, FEDERATED_OPERATOR);
    initial.call_err("orbit_attention", json!({"workspace": "ws_missing"}));
    drop(initial);
    let mut hosts = fs::OpenOptions::new()
        .append(true)
        .open(routed.fleet.local.home.join(".orbit/hosts.toml"))
        .unwrap();
    writeln!(hosts, "\n[[hosts]]\nname = \"down\"").unwrap();
    writeln!(hosts, "machine_id = \"hm_downhost000001\"").unwrap();
    writeln!(hosts, "ssh = \"missing-host\"\ntask_prefix = \"DN\"").unwrap();
    let all = ["attention", "--all", "--json"];
    let cli = routed.json_with(&all, OPERATOR);
    let mut mcp = StdioClient::spawn(&routed.fleet, FEDERATED_OPERATOR);
    let server = mcp.call_ok("orbit_attention", json!({"all": true}));
    let dashboard = Dashboard::start(&routed.fleet, true);
    let http = crate::host_dashboard::ok(dashboard.get("/api/attention?workspace=all"));
    for result in [&cli, &server, &http] {
        let hosts = result["hosts"].as_array().unwrap();
        let reachable = |id: &str, up: bool| {
            let host =
                |h: &&Value| h["machine_id"] == id && (h["reachability"] == "reachable") == up;
            hosts.iter().any(|h| host(&h))
        };
        for id in [&routed.fleet.local.machine_id, &routed.bravo.machine_id] {
            assert!(reachable(id, true), "{result}");
        }
        assert!(reachable("hm_downhost000001", false), "{result}");
        let degraded = result["degraded"].as_array().unwrap();
        assert!(!degraded.is_empty(), "{result}");
        assert!(result["cursor"]["next"].as_str().is_some(), "{result}");
        let items = result["items"].as_array().unwrap();
        for title in titles {
            assert!(items.iter().any(|item| item["reason"] == title), "{result}");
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
    let delta = routed.json_with(&cmd!("attention --all --since {cursor} --json"), OPERATOR);
    assert!(delta["items"].as_array().unwrap().is_empty(), "{delta}");
    let since = json!({"all": true, "since": server["cursor"]["next"]});
    let delta = mcp.call_ok("orbit_attention", since);
    assert!(delta["items"].as_array().unwrap().is_empty(), "{delta}");
}

fn a_write_through_a_mirror_selector_is_refused_by_that_hosts_sole_writer_rule() {
    let routed = Routed::new();
    // B keeps a replica checkout of A's workspace: a mirror of A's tasks.
    let mirror = routed.bravo.home.join("mirror-of-a");
    git_repo::init(&mirror);
    let owner = &routed.fleet.local.machine_id;
    let init = cmd!("workspace init --name a-mirror --role replica --owner {owner}");
    let init = routed.bravo_in(&mirror, &init);
    assert!(init.status.success(), "replica init on B: {}", err(&init));

    let local = routed.local_task.as_str();
    // The route refuses on the capability classes B advertises for its
    // replica checkout, before any write is delivered.
    let message = routed.refused_as(
        &cmd!(
            "task update {local} --host bravo --workspace a-mirror --json --comment",
            "written on a mirror"
        ),
        "capability_refused",
    );
    has(&message, "control_plane", "the replica's write class");
    // And B's own store refuses the same write when it is handed one.
    let args = cmd!("task update {local} --workspace a-mirror --comment x --json");
    let direct = routed.bravo_in(&mirror, &args);
    assert!(!direct.status.success(), "B refuses a write on its mirror");
    let refusal = error_json(&direct, &strs(&args));
    assert_eq!(refusal["code"], "capability_refused", "{refusal}");
    let error = refusal["error"].as_str().unwrap_or_default();
    has(error, owner, "B names the task's writer, this host");
    let here = comments_in(&routed.local_runtime, local);
    let leaked = here.contains(&"written on a mirror".to_string());
    assert!(!leaked, "something reached the owner's copy");
}

fn local_task_commands_refuse_remote_selection_without_delivering_or_mutating() {
    let routed = Routed::new();
    let selector = routed.bravo_selector();
    let local_before = task::list_tasks(routed.local_runtime.stored()).expect("local tasks");
    let remote_before = task::list_tasks(routed.remote_runtime.stored()).expect("remote tasks");
    assert!(local_before.iter().any(|task| task.id == routed.local_task));
    assert!(remote_before.iter().any(|t| t.id == routed.remote_task));
    routed.take_remote_argv();

    let add = [
        "task",
        "add",
        "--title",
        "must not be created",
        "--complexity",
        "low",
    ];
    for command in [vec!["task", "list"], add.to_vec()] {
        let tail = ["--workspace", "bravo-ws", "--json"];
        for host_flag in ["--host bravo", "--host=bravo"] {
            let args = [command.clone(), words(host_flag), tail.to_vec()].concat();
            let message = routed.refused_as(&args, "usage_error");
            has(&message, "--host", "the refusal names the flag");
            let original = [vec!["orbit"], command.clone(), tail.to_vec()].concat();
            let hint = ssh_hint_remote_argv(&message);
            assert_eq!(hint, original, "hint is the original: {message}");
        }

        let args = [command.clone(), vec!["--workspace", &selector, "--json"]].concat();
        let message = routed.refused_as(&args, "invalid_input");
        for (needle, why) in [
            ("--workspace", "names the selector flag"),
            ("--host", "explains the host restriction"),
            ("orbit tool run", "names the supported remote surface"),
        ] {
            has(&message, needle, &format!("the refusal {why}"));
        }
    }

    routed.assert_nothing_dialed("refused local commands never contact the remote host");
    let local_after = task::list_tasks(routed.local_runtime.stored()).expect("local tasks");
    let remote_after = task::list_tasks(routed.remote_runtime.stored()).expect("remote tasks");
    assert_eq!(local_after, local_before, "local tasks changed");
    assert_eq!(remote_after, remote_before, "remote tasks changed");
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
    let before = task::get_task(routed.remote_runtime.stored(), id).unwrap();
    for route in &routed.routes()[1..] {
        routed.take_remote_argv();
        let message = routed.refused_as(
            &cmd!("task update {id} --pr-status aproved --json {route}"),
            "invalid_input",
        );
        has(&message, "unknown PR status 'aproved'", "a typo'd status");
        let now = task::get_task(routed.remote_runtime.stored(), id).unwrap();
        assert_eq!(now, before, "a refused update changes nothing");
        // The qualified selector needs no discovery call. Starting an MCP
        // session here proves the CLI did not refuse the typo before routing.
        let dialed = routed.take_remote_argv();
        let reached = dialed.iter().any(|arg| arg.contains("mcp"));
        assert!(reached, "an unknown status must reach the owner");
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
        let set = |status: &str| {
            routed.json(&cmd!(
                "task update {id} --host bravo --workspace bravo-ws --json --pr-status",
                status
            ))
        };
        if value.trim().is_empty() {
            set("approve");
        }
        set(value);
        let expected = (!value.trim().is_empty()).then(|| value.trim().to_string());
        let stored = task::get_task(routed.remote_runtime.stored(), id).unwrap();
        assert_eq!(stored.pr_status, expected, "{value:?}");
    }
    let bravo_before = comments_in(&routed.remote_runtime, id);
    routed.take_remote_argv();
    // `--artifact` is not an `orbit.task.update` field; the routed command is
    // `orbit task artifact put`, one per artifact path.
    let message = routed.refused_as(
        &cmd!(
            "task update {id} --json",
            "--artifact",
            "notes.md=a=b",
            "--artifact",
            "dir/two words.md=x"
        ),
        "invalid_input",
    );
    let puts = hinted_commands(&message)
        .iter()
        // The placeholder is for the caller to fill in; make it one shell word.
        .map(|hint| posix_shell_split(&hint.replace("<source-file>", "SRC")))
        .collect::<Vec<_>>();
    let expected = ["notes.md", "dir/two words.md"].map(|path| {
        vec![
            "orbit", "task", "artifact", "put", id, "SRC", "--path", path,
        ]
    });
    assert_eq!(puts, expected, "one routed put per artifact: {message}");

    // `--approve` is a human lifecycle action on the owning host (its note
    // survives both shells); `--force` and `--discard-candidate` keep the ssh
    // remedy.
    for (args, tail) in [
        (cmd!("task update {id} --approve --json"), vec!["--approve"]),
        (
            cmd!("task update {id} --approve --json --note", "ok by me"),
            vec!["--approve", "--note", "ok by me"],
        ),
        (
            cmd!("task update {id} --status backlog --force --json"),
            vec!["…"],
        ),
        (
            cmd!("task update {id} --discard-candidate --json"),
            vec!["…"],
        ),
    ] {
        let message = routed.refused_as(&args, "invalid_input");
        let hints = hinted_commands(&message);
        assert_eq!(hints.len(), 1, "{args:?}: {message}");
        let words = posix_shell_split(&hints[0]);
        assert_eq!(&words[..2], &["ssh", "bravo"], "{message}");
        let hinted = posix_shell_split(&words[2..].join(" "));
        let original = [&["orbit", "task", "update", id][..], &tail].concat();
        assert_eq!(hinted, original, "{args:?}: {message}");
    }

    routed.assert_nothing_dialed("refused updates never contact the owning host");
    let after = comments_in(&routed.remote_runtime, id);
    assert_eq!(after, bravo_before, "a refusal wrote on the owner");
}

fn host_flag_resolves_to_the_selector_that_host_lists() {
    let routed = Routed::new();
    let remote = routed.remote_task.as_str();
    let selector = routed.bravo_selector();
    let machine = &routed.bravo.machine_id;

    let show = cmd!("task show {remote} --host bravo --workspace bravo-ws --json");
    let by_host = routed.json(&show);
    let by_selector = routed.json(&cmd!("task show {remote} --workspace {selector} --json"));
    assert_eq!(by_host, by_selector, "`--host` is the raw selector");
    assert_eq!(by_host["workspace"]["name"], "bravo-ws");

    let list = |host: &str, ws: &str| {
        let input = json!({ "workspace": ws });
        routed.json(&cmd!("tool run orbit.task.list {host} --input", input))
    };
    let by_host = list(&format!("--host {machine}"), "bravo-ws");
    let by_selector = list("", &selector);
    assert_eq!(by_host, by_selector, "a machine id resolves the same way");

    // `--pull` resolves to the same selector, so both forms meet the same
    // pull admission on this (non-replica) checkout.
    let pull = |args: &[&str]| {
        let output = routed.fleet.orbit(&routed.fleet.local_repo, args);
        assert!(!output.status.success(), "{args:?}: no replica here");
        err(&output)
    };
    let by_host = pull(&["run", "auto", "--pull", "bravo-ws", "--host", "bravo"]);
    let by_selector = pull(&["run", "auto", "--pull", &selector]);
    assert_eq!(by_host, by_selector, "`--pull <ws> --host` admission");

    routed.take_remote_argv();
    let update = |host: &str, ws: &str| {
        cmd!(
            "task update {remote} --host {host} --workspace {ws} --json --comment",
            "never"
        )
    };
    routed.refused_as(&update("nowhere", "bravo-ws"), "unknown_host");
    routed.assert_nothing_dialed("an unknown host dials nothing");

    let message = routed.refused_as(&update("bravo", "no-such-ws"), "stale_route");
    has(&message, "bravo-ws", "refusal lists the host's workspaces");
    let delivered = routed.bravo_has_comment(remote, "never");
    assert!(!delivered, "a refused resolution delivers nothing");

    let (code, message) = routed.refused(&["run", "auto", "--pull", "bravo-ws", "--json"]);
    has(
        &message,
        "--host",
        &format!("bare `--pull` asks for a host ({code})"),
    );

    let list = ["workspace", "list", "--host", "bravo"];
    let output = routed.fleet.orbit(&routed.fleet.local_repo, &list);
    let code = output.status.code();
    assert_eq!(code, Some(2), "a host-local command takes no --host");
    let stderr = err(&output);
    has(
        &stderr,
        "ssh bravo orbit workspace list",
        "usage says where to run",
    );

    routed.fleet.unroute("bravo");
    routed.refused_as(&show, "unreachable_destination");
}

fn host_flag_forwards_retired_workspace_names_with_a_warning() {
    let routed = Routed::new();
    let rename = ["workspace", "rename", "bravo-ws", "bravo-renamed", "--json"];
    let renamed = routed
        .fleet
        .orbit_in(&routed.bravo.home, &routed.bravo.repo(), &rename)
        .envs(OPERATOR.iter().copied())
        .output()
        .expect("rename on bravo");
    expect_ok(renamed, &rename);
    routed.ok_with(
        &["workspace", "rename", "local-ws", "local-renamed", "--json"],
        OPERATOR,
    );

    // A remote host forwards its retired name with the warning naming it.
    let remote = routed.remote_task.as_str();
    let forwarded = routed.ok_with(
        &cmd!("task show {remote} --host bravo --workspace bravo-ws --json"),
        &[],
    );
    let shown = parse(&forwarded.stdout, &"remote --host forward");
    assert_eq!(shown["id"], remote);
    assert_eq!(shown["workspace"]["name"], "bravo-renamed");
    has(
        &err(&forwarded),
        "warning: host 'bravo': workspace 'bravo-ws' was renamed to 'bravo-renamed'",
        "remote `--host` forward warns on stderr",
    );
    let live = routed.ok_with(
        &cmd!("task show {remote} --host bravo --workspace bravo-renamed --json"),
        &[],
    );
    assert!(
        !err(&live).contains("was renamed to"),
        "a live name does not warn: {}",
        err(&live)
    );

    // This machine named by `--host` forwards and warns like `--workspace`.
    let local = routed.local_task.as_str();
    let forwarded = routed.ok_with(
        &cmd!("task show {local} --host local-box --workspace local-ws --json"),
        &[],
    );
    let shown = parse(&forwarded.stdout, &"local --host forward");
    assert_eq!(shown["id"], local);
    has(
        &err(&forwarded),
        "warning: workspace 'local-ws' was renamed to 'local-renamed'",
        "local `--host` forward warns on stderr",
    );
    assert!(
        !err(&forwarded).contains("host 'local-box':"),
        "the local warning is the plain workspace warning: {}",
        err(&forwarded)
    );
    let live = routed.ok_with(
        &cmd!("task show {local} --host local-box --workspace local-renamed --json"),
        &[],
    );
    assert!(
        !err(&live).contains("was renamed to"),
        "a live name does not warn: {}",
        err(&live)
    );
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
    let cases: [(&str, &str, &[u8]); 5] = [
        // A CRLF, an escape byte and a joined emoji: a pipe gets all three as
        // stored.
        (
            "notes/readme.txt",
            "text/plain",
            "h\u{e9}llo\r\n\x1b[31m\u{1f469}\u{200d}\u{1f4bb}\n".as_bytes(),
        ),
        ("notes/no-final-lf.txt", "text/plain", b"abc"),
        ("notes/empty.txt", "text/plain", b""),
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
        let held_path = held.to_str().expect("export path");
        let args = cmd!("task artifact get {remote} {path} --out {held_path} --json");
        let local = routed.bravo_json(&args);

        let routed_out = exports.join(format!("routed-{index}"));
        let out_path = routed_out.to_str().expect("export path");
        let doc = routed.json(&cmd!(
            "task artifact get {remote} {path} --out {out_path} --json"
        ));
        let written = fs::read(&routed_out).expect("routed export");
        assert_eq!(written, *content, "{path}: routed --out bytes");
        assert_eq!(fs::read(&held).expect("holder export"), *content, "{path}");
        assert_eq!(doc["size"], content.len(), "{path}: the stored size: {doc}");
        assert_eq!(doc["written_to"], out_path, "{path}");
        assert_eq!(doc["host"]["name"], "bravo", "{path}: {doc}");
        assert_eq!(doc["host"]["machine_id"], routed.bravo.machine_id);
        let (routed_doc, held_doc) = (
            without(doc, &["host", "written_to"]),
            without(local, &["written_to"]),
        );
        assert_eq!(routed_doc, held_doc, "{path}: routed export document");

        let human = routed.ok_with(
            &cmd!("task artifact get {remote} {path} --out {out_path}"),
            &[],
        );
        assert_eq!(
            out(&human).trim(),
            format!(
                "Wrote {} bytes of '{path}' from host 'bravo' to {out_path}",
                content.len()
            ),
            "{path}"
        );
    }

    for (path, _, content) in cases
        .iter()
        .filter(|(_, media_type, _)| *media_type == "text/plain")
    {
        let get = cmd!("task artifact get {remote} {path}");
        let held = expect_ok(routed.bravo_in(&routed.bravo.repo(), &get), &strs(&get));
        assert_eq!(held.stdout, *content, "local {path} prints as stored");
        let forwarded = routed.ok_with(&get, &[]);
        assert_eq!(forwarded.stdout, *content, "routed {path} prints as stored");
        if *path == "notes/readme.txt" {
            let terminal = routed.fleet.orbit_on_terminal(
                &routed.bravo.home,
                &routed.bravo.repo(),
                &strs(&get),
                80,
            );
            let terminal = String::from_utf8_lossy(&terminal.stdout);
            assert!(
                terminal.contains("\\u{1b}[31m"),
                "terminal content escapes stored control characters: {terminal:?}"
            );
        }
    }
    let text = cmd!("task artifact get {remote} notes/readme.txt");
    let doc = routed.json(&[&text[..], &["--json".to_string()]].concat());
    assert_eq!(doc["size"], cases[0].2.len(), "text size is stored size");
    assert_eq!(doc["presentation"], "text");
    assert_eq!(doc["written_to"], Value::Null);

    for (path, _, _) in cases
        .iter()
        .filter(|(_, media_type, _)| *media_type != "text/plain")
    {
        let message = routed.refused_as(
            &cmd!("task artifact get {remote} {path} --json"),
            "invalid_input",
        );
        let why = format!("{path}: without --out a binary read names the holding host");
        has(&message, "is not text; read it on host 'bravo'", &why);
        has(&message, "--out <FILE>", &why);
        let get = cmd!("task artifact get {remote} {path}");
        let local = routed.bravo_in(&routed.bravo.repo(), &get);
        assert!(
            !local.status.success(),
            "{path}: holder refuses a binary read"
        );
        has(
            &err(&local),
            "re-run with --out <FILE>",
            &format!("{path}: holder"),
        );
    }
}

fn host_ssh_command_hint_quotes_metacharacters_and_roundtrips_posix_argv() {
    let routed = Routed::new();
    let marker = routed.fleet.temp.path().join("injected_marker");
    let m = marker.display();
    let titles = [
        format!("fix Daniel's build; touch {m}"),
        format!("fix the build; touch {m}"),
        format!("literal $HOME $(touch {m}) `touch {m}` * \"quoted\""),
        "".to_string(),
        "~/build # comment".to_string(),
        "修复 build".to_string(),
    ];

    for title in titles {
        let args = ["task", "add", "--title", &title, "--complexity", "low"];
        let output = routed.fleet.orbit(
            &routed.fleet.local_repo,
            &[&args[..], &["--host", "bravo"]].concat(),
        );
        let code = output.status.code();
        assert_eq!(code, Some(2), "a host-local command takes no --host");
        assert!(
            !marker.exists(),
            "metacharacters executed building the hint"
        );
        let hint = ssh_hint_remote_argv(&err(&output));
        let original = [&["orbit"][..], &args].concat();
        assert_eq!(hint, original, "hint round-trips to the original argv");
        assert!(
            !marker.exists(),
            "evaluating the hint executed metacharacters"
        );
    }
}

fn routed_tool_run_carries_the_declared_model_to_the_owner() {
    let routed = Routed::new();
    let selector = routed.bravo_selector();
    // Run a routed `orbit.task.add` on host A addressed to bravo, optionally
    // with an input `model`, and return `(answer, remote argv)`.
    let run_add = |title: &str, extra: &[&str], env: &[(&str, &str)], model: Option<&str>| {
        let mut input = json!({
            "workspace": selector, "title": title,
            "description": "routed model regression", "complexity": "low",
        });
        if let Some(model) = model {
            input["model"] = json!(model);
        }
        let mut args = cmd!("tool run orbit.task.add --input", input);
        args.extend(extra.iter().map(|arg| arg.to_string()));
        routed.take_remote_argv();
        let added = routed.json_with(&args, env);
        (added, routed.take_remote_argv())
    };
    let owner_task = |added: &Value| {
        let id = added["id"].as_str().expect("routed task id");
        task::get_task(routed.remote_runtime.stored(), id).expect("task on the owning host")
    };
    // The owner records the declared model, attributed to its provider.
    let assert_declared = |added: &Value, model: &str| {
        let task = owner_task(added);
        assert_eq!(task.created_by.as_deref(), Some("claude"), "{added}");
        assert_eq!(task.created_by_model.as_deref(), Some(model), "{added}");
        task
    };

    // Flag: the same attribution the owner records for a local `--model`.
    let (added, dialed) = run_add(
        "routed model flag",
        &["--model", "claude-fable-5-2"],
        OPERATOR,
        None,
    );
    let no_operator = dialed.iter().all(|line| !line.contains("--operator"));
    assert!(
        no_operator,
        "a declared model asked for operator: {dialed:?}"
    );
    assert_declared(&added, "claude-fable-5-2");

    // The owner receives the launcher's native session metadata over SSH.
    // New records carry no automatic room or seat: only provider, session,
    // and model attribution crosses the route.
    let session_id = "native-session-on-launching-host";
    let env = [
        ("ORBIT_AGENT_MODEL", "claude-fable-5-2"),
        ("CLAUDE_CODE_SESSION_ID", session_id),
    ];
    let (added, _) = run_add("routed model env", &[], &env, None);
    let task = assert_declared(&added, "claude-fable-5-2");
    let task_id = &task.id;
    let shown = routed.json(&cmd!("task show {task_id} --json"));
    assert_eq!(shown["actor"]["session_id"], session_id);
    assert!(shown["actor"].get("formation_room").is_none());
    assert!(shown["actor"].get("seat").is_none());
    assert_eq!(shown["actor"]["provider"], "anthropic");

    // An input `model` keeps its precedence over the flag: only it is sent.
    let (added, _) = run_add(
        "routed input model",
        &["--model", "gpt-5.6-terra"],
        &[],
        Some("claude-opus-5-5"),
    );
    assert_declared(&added, "claude-opus-5-5");

    // No declared model: today's operator routing is unchanged.
    let (added, dialed) = run_add("routed no model", &[], OPERATOR, None);
    let operator = dialed.iter().any(|line| line.contains("--operator"));
    assert!(operator, "no declared model keeps operator: {dialed:?}");
    let task = owner_task(&added);
    assert_eq!(task.created_by_model, None, "{added}");
    assert_ne!(task.created_by.as_deref(), Some("claude"), "{added}");
}

fn routed_status_notes_use_owner_validation() {
    let routed = Routed::new();
    let id = &routed.remote_task;
    let token = format!("ghp_{}", "a".repeat(36));
    let note = format!("GITHUB_TOKEN={token}");
    let update = |flags: &str, note: &str| {
        cmd!(
            "task update {id} --host bravo --workspace bravo-ws {flags} --json --note",
            note
        )
    };
    routed.json(&update("--status blocked", &note));
    let history = task::get_task_history(routed.remote_runtime.stored(), id).unwrap();
    let redacted = history
        .iter()
        .any(|e| e.note.as_deref() == Some("GITHUB_TOKEN=[REDACTED_SECRET]"));
    assert!(redacted, "the note is redacted by the owner");
    for flags in ["", "--status blocked"] {
        let (_, message) = routed.refused(&update(flags, "orphan"));
        let need = "`note` requires a status change; use `comment` for free-form discussion";
        has(&message, need, flags);
    }
}

/// An enabled plugin whose one verb answers with the install it ran on and the
/// label it was given.
fn enable_probe_plugin(routed: &Routed, install: &Install, host: &str) {
    let source = routed.fleet.temp.path().join(format!("probe-{host}"));
    let root = source.join(".orbit-plugin");
    fs::create_dir_all(root.join("bin")).expect("plugin source");
    let backend = root.join("bin/backend.sh");
    let script = format!(
        r#"#!/bin/sh
label=$(sed -n 's/.*"label": *"\([^"]*\)".*/\1/p')
printf '{{"ok":true,"output":{{"host":"{host}","label":"%s"}}}}\n' "$label"
"#
    );
    fs::write(&backend, script).expect("plugin backend");
    fs::set_permissions(&backend, fs::Permissions::from_mode(0o755)).expect("chmod backend");
    let manifest = "schemaVersion: 2
kind: Plugin
metadata: { name: probe, version: 0.1.0, description: Host routing probe. }
spec:
  backend: { type: exec, command: bin/backend.sh }
  tools:
    - name: status
      description: Report the answering host.
      execution_kind: read_only
      mcp_scope: workspace
      input_schema:
        type: object
        properties:
          label: { type: string }
";
    fs::write(root.join("plugin.yaml"), manifest).expect("plugin manifest");
    let mut args = cmd!("plugin add", source.display());
    args.push("--enable".to_string());
    let repo = install.repo();
    let cwd = if install.home == routed.fleet.local.home {
        &routed.fleet.local_repo
    } else {
        &repo
    };
    let mut command = routed.fleet.orbit_in(&install.home, cwd, &strs(&args));
    expect_ok(command.output().expect("spawn orbit"), &strs(&args));
}

/// A plugin's derived verb is a spelling of `orbit tool run`, so a registered
/// remote selector takes it to the same host for the same answer.
fn a_plugin_verb_routes_like_the_raw_tool_call() {
    let routed = Routed::new();
    enable_probe_plugin(&routed, &routed.fleet.local, "local");
    enable_probe_plugin(&routed, &routed.bravo, "bravo");
    let selector = routed.bravo_selector();
    let input = json!({ "workspace": selector, "label": "x" });
    let raw_args = cmd!("tool run probe.status --input", input);
    routed.take_remote_argv();
    let raw = routed.json_with(&raw_args, OPERATOR);
    assert_eq!(raw["host"], "bravo", "{raw}");
    assert_eq!(raw["label"], "x", "{raw}");
    assert!(!routed.take_remote_argv().is_empty(), "raw call is routed");

    for args in [
        cmd!("--workspace {selector} probe status --label x"),
        cmd!("probe status --workspace {selector} --label x"),
        cmd!("probe status --input", input),
    ] {
        let derived = routed.json_with(&args, OPERATOR);
        assert_eq!(derived, raw, "{args:?}");
        assert!(!routed.take_remote_argv().is_empty(), "{args:?} is routed");
    }

    // `--explain` only spells the call, and local selectors stay here.
    let explained = routed.json_with(
        &cmd!("probe status --workspace {selector} --label x --explain --format json"),
        OPERATOR,
    );
    assert_eq!(explained["tool"], "probe.status", "{explained}");
    routed.assert_nothing_dialed("--explain delivers nothing");
    let local = format!("{}/", routed.fleet.local.machine_id);
    let shown = routed.json(&cmd!("workspace list --json"));
    let local_id = shown
        .as_array()
        .and_then(|list| list.iter().find(|ws| ws["name"] == "local-ws"))
        .and_then(|ws| ws["id"].as_str())
        .unwrap_or_else(|| panic!("local-ws is listed: {shown}"));
    for args in [
        cmd!("probe status --label x"),
        cmd!("probe status --workspace local-ws --label x"),
        cmd!("probe status --workspace {local}{local_id} --label x"),
    ] {
        let answer = routed.json_with(&args, OPERATOR);
        assert_eq!(answer["host"], "local", "{args:?}: {answer}");
        routed.assert_nothing_dialed("a local call stays local");
    }

    let dry_run = cmd!("probe status --workspace {selector} --dry-run --json");
    let message = error_json(&routed.run(&dry_run, OPERATOR), &strs(&dry_run));
    has(
        &message.to_string(),
        "--dry-run checks this host's tool admission",
        "a remote dry run is refused as the raw spelling is",
    );
    routed.assert_nothing_dialed("a refused dry run delivers nothing");
}

/// A routed `task update` once printed only its acknowledgement, dropping the
/// advisories the owning host returned. Local and routed writes must report
/// the same ones, once each, and leave stdout to the response.
fn routed_task_update_prints_the_owners_advisories() {
    let routed = Routed::new();
    for repo in [&routed.fleet.local_repo, &routed.bravo.repo()] {
        fs::create_dir_all(repo.join("src")).expect("create src");
        fs::write(repo.join("src/present.rs"), "").expect("write present.rs");
    }
    let advisories = |output: &Output| {
        err(output)
            .lines()
            .filter(|line| line.starts_with("warning: "))
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>()
    };
    let creation_intent = |selector: &str| {
        format!(
            "selector `{selector}` does not exist; recording creation intent because its \
             parent directory exists"
        )
    };
    let local = (routed.local_task.as_str(), String::new());
    let remote = routed.routes().map(|r| (routed.remote_task.as_str(), r));

    for (index, (id, route)) in std::iter::once(local).chain(remote).enumerate() {
        for (format, flag) in [("text", ""), ("json", "--json")] {
            let selector = format!("file:src/{format}-{index}.rs");
            let args = cmd!("task update {id} {route} {flag} --context {selector}");
            let output = routed.ok_with(&args, &[]);
            let warning = creation_intent(&selector);
            assert_eq!(
                advisories(&output),
                [format!("warning: {warning}")],
                "{args:?}"
            );
            if flag.is_empty() {
                has(
                    &out(&output),
                    &format!("Updated task '{id}'"),
                    "acknowledged",
                );
            } else {
                let response = parse(&output.stdout, &args);
                assert_eq!(response["warnings"], json!([warning]), "{args:?}");
            }
        }

        let args = cmd!("task update {id} {route} --json --context file:src/present.rs");
        let output = routed.ok_with(&args, &[]);
        assert_eq!(advisories(&output), Vec::<String>::new(), "{args:?}");
        assert!(parse(&output.stdout, &args).get("warnings").is_none());

        let args = cmd!("task update {id} {route} --context file:nodir/missing.rs");
        let output = routed.run(&args, &[]);
        assert!(!output.status.success(), "{args:?} must be refused");
        assert_eq!(out(&output), "", "{args:?}");
        assert_eq!(advisories(&output), Vec::<String>::new(), "{args:?}");
        let shown = routed.json(&cmd!(
            "task show {id} {route} --fields context_files --json"
        ));
        assert_eq!(shown, json!(["file:src/present.rs"]), "{args:?}");
    }

    // Closing stderr before a routed update that warns must not panic or drop
    // the stdout acknowledgement or JSON after the owner has applied it.
    let remote_id = routed.remote_task.as_str();
    for (format, flag) in [("text", ""), ("json", "--json")] {
        let selector = format!("file:src/closed-stderr-{format}.rs");
        let args = cmd!("task update {remote_id} {flag} --context {selector}");
        let warning = creation_intent(&selector);
        routed.take_remote_argv();
        let before_history = task::get_task_history(routed.remote_runtime.stored(), remote_id)
            .expect("remote history before")
            .len();
        let (reader, writer) = std::io::pipe().expect("stderr pipe");
        drop(reader);
        let mut command = routed.fleet.process(
            &routed.fleet.local.home,
            &routed.fleet.local_repo,
            &strs(&args),
        );
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(writer));
        let output = closed_stderr_output(
            &mut command,
            &args,
            orbit_common::test_env::FIXTURE_STEP_DEADLINE,
        );
        let output = expect_ok(output, &strs(&args));
        let after_history = task::get_task_history(routed.remote_runtime.stored(), remote_id)
            .expect("remote history after");
        let mut added_events = after_history[before_history..]
            .iter()
            .map(|entry| entry.event.as_str())
            .collect::<Vec<_>>();
        added_events.sort_unstable();
        assert_eq!(
            added_events,
            vec!["context_creation_authorized", "updated"],
            "{args:?} applied once on owner"
        );
        assert_eq!(
            routed.take_remote_argv().len(),
            1,
            "{args:?} dialed the owner once"
        );
        let stored =
            task::get_task(routed.remote_runtime.stored(), remote_id).expect("stored remote task");
        assert_eq!(stored.context_files, vec![selector.clone()], "{args:?}");
        if flag.is_empty() {
            has(
                &out(&output),
                &format!("Updated task '{remote_id}' on host 'bravo'"),
                "acknowledged with closed stderr",
            );
        } else {
            let response = parse(&output.stdout, &args);
            assert_eq!(response["host"]["name"], "bravo", "{args:?}");
            assert_eq!(response["context_files"], json!([selector]), "{args:?}");
            assert_eq!(response["warnings"], json!([warning]), "{args:?}");
        }
    }

    // The tool answer the routed CLI renders from carries the same field.
    let mut client = StdioClient::spawn(&routed.fleet, FEDERATED);
    let answer = client.call_ok(
        "orbit_task_update",
        json!({
            "id": routed.remote_task,
            "context_files": ["file:src/mcp.rs"],
            "model": "codex",
        }),
    );
    assert_eq!(
        answer["warnings"],
        json!([creation_intent("file:src/mcp.rs")])
    );

    // A crew defined when the task was filed and removed since.
    for (home, repo, route) in [
        (&routed.fleet.local.home, &routed.fleet.local_repo, ""),
        (
            &routed.bravo.home,
            &routed.bravo.repo(),
            "--host bravo --workspace bravo-ws",
        ),
    ] {
        let config = home.join(".orbit/config.toml");
        let baseline = fs::read_to_string(&config).expect("read config");
        let mut defined: toml_edit::DocumentMut = baseline.parse().expect("parse config");
        defined["crews"]["removed"]["provider"] = toml_edit::value("codex");
        defined["crews"]["removed"]["model"] = toml_edit::value("gpt-6-sol");
        fs::write(&config, defined.to_string()).expect("define crew");
        let params = TaskAddParams {
            crew: Some("removed".into()),
            ..low("filed for a removed crew")
        };
        let id = task::add_task(&owner_runtime(home, repo), params)
            .expect("fixture task")
            .id
            .to_string();
        fs::write(&config, baseline).expect("remove crew");

        let output = routed.ok_with(&cmd!("task update {id} {route} --comment note"), &[]);
        let lines = advisories(&output);
        assert_eq!(lines.len(), 1, "route {route:?}: {lines:?}");
        has(
            &lines[0],
            &format!("warning: crew for task {id} could not be resolved: "),
            route,
        );
    }
}

/// A routed `task artifact put` once printed only its acknowledgement,
/// dropping the advisories the owning host returned. Local and routed puts
/// must report the same ones, once each, and leave stdout to the response.
fn routed_artifact_put_prints_the_owners_advisories() {
    let routed = Routed::new();
    let source = routed.fleet.local_repo.join(".orbit/tmp/artifact-note.txt");
    fs::create_dir_all(source.parent().expect("tmp dir")).expect("create tmp dir");
    fs::write(&source, "artifact body\n").expect("write artifact source");
    let advisories = |output: &Output| {
        err(output)
            .lines()
            .filter(|line| line.starts_with("warning: "))
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>()
    };
    // A crew defined when the task was filed and removed since: every write
    // on that task reports it unresolved.
    let crew_task = |home: &Path, repo: &Path, title: &str| -> String {
        let config = home.join(".orbit/config.toml");
        let baseline = fs::read_to_string(&config).expect("read config");
        let mut defined: toml_edit::DocumentMut = baseline.parse().expect("parse config");
        defined["crews"]["removed"]["provider"] = toml_edit::value("codex");
        defined["crews"]["removed"]["model"] = toml_edit::value("gpt-6-sol");
        fs::write(&config, defined.to_string()).expect("define crew");
        let params = TaskAddParams {
            crew: Some("removed".into()),
            ..low(title)
        };
        let id = task::add_task(&owner_runtime(home, repo), params)
            .expect("fixture task")
            .id
            .to_string();
        fs::write(&config, baseline).expect("remove crew");
        id
    };

    let bravo_repo = routed.bravo.repo();
    let mut remote_crew_task = String::new();
    for (label, home, repo, route) in [
        (
            "local",
            routed.fleet.local.home.as_path(),
            routed.fleet.local_repo.as_path(),
            "",
        ),
        (
            "remote",
            routed.bravo.home.as_path(),
            bravo_repo.as_path(),
            "--host bravo --workspace bravo-ws",
        ),
    ] {
        let id = crew_task(home, repo, &format!("filed for a removed crew ({label})"));
        if label == "remote" {
            remote_crew_task = id.clone();
        }
        for (format, flag) in [("text", ""), ("json", "--json")] {
            let path = format!("crew-note-{label}-{format}.txt");
            let args = cmd!(
                "task artifact put {id} .orbit/tmp/artifact-note.txt {route} --path {path} {flag}"
            );
            let output = routed.ok_with(&args, &[]);
            let lines = advisories(&output);
            assert_eq!(lines.len(), 1, "{args:?}: {lines:?}");
            has(
                &lines[0],
                &format!("warning: crew for task {id} could not be resolved: "),
                &format!("{args:?}"),
            );
            if flag.is_empty() {
                let expected = if route.is_empty() {
                    format!("Stored artifact '{path}' on task '{id}'")
                } else {
                    format!("Stored an artifact on task '{id}' on host 'bravo'")
                };
                has(&out(&output), &expected, "acknowledged");
            } else {
                let response = parse(&output.stdout, &args);
                assert_eq!(response["id"], id, "{args:?}");
                assert!(
                    response["crew_unresolved"].as_str().is_some(),
                    "{args:?}: {response}"
                );
                assert_eq!(response["stored_artifacts"][0]["path"], path, "{args:?}");
                if !route.is_empty() {
                    assert_eq!(response["host"]["name"], "bravo", "{args:?}");
                }
            }
        }
    }

    // Closing stderr before a routed put that warns must not panic or drop
    // the stdout acknowledgement or JSON after the owner has applied it.
    for (format, flag) in [("text", ""), ("json", "--json")] {
        let path = format!("closed-stderr-{format}.txt");
        let args = cmd!(
            "task artifact put {remote_crew_task} .orbit/tmp/artifact-note.txt --path {path} {flag}"
        );
        routed.take_remote_argv();
        let (reader, writer) = std::io::pipe().expect("stderr pipe");
        drop(reader);
        let mut command = routed.fleet.process(
            &routed.fleet.local.home,
            &routed.fleet.local_repo,
            &strs(&args),
        );
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(writer));
        let output = closed_stderr_output(
            &mut command,
            &args,
            orbit_common::test_env::FIXTURE_STEP_DEADLINE,
        );
        let output = expect_ok(output, &strs(&args));
        assert_eq!(
            routed.take_remote_argv().len(),
            1,
            "{args:?} dialed the owner once"
        );
        let stored = task::get_task_artifacts(routed.remote_runtime.stored(), &remote_crew_task)
            .expect("stored remote artifacts");
        assert!(
            stored.iter().any(|artifact| artifact.path == path),
            "{args:?}: {stored:?}"
        );
        if flag.is_empty() {
            has(
                &out(&output),
                &format!("Stored an artifact on task '{remote_crew_task}' on host 'bravo'"),
                "acknowledged with closed stderr",
            );
        } else {
            let response = parse(&output.stdout, &args);
            assert_eq!(response["host"]["name"], "bravo", "{args:?}");
            assert_eq!(response["stored_artifacts"][0]["path"], path, "{args:?}");
            assert!(
                response["crew_unresolved"].as_str().is_some(),
                "{args:?}: {response}"
            );
        }
    }
}

#[test]
fn host_routing_contracts_0() {
    contract_wrapper!(
        host_routing_contracts_0,
        task_show_projections_match_the_owning_host,
        cli_task_ids_route_to_the_host_their_prefix_names,
        federated_mcp_routes_an_id_only_call_by_prefix,
        a_routed_call_carries_the_callers_authority_and_no_more,
        routed_task_show_prints_the_same_blocked_guidance,
        routed_task_show_prose_wraps_on_terminals_and_preserves_pipe_plain_and_json,
        routed_task_show_neutralizes_terminal_controls,
    );
}

#[test]
fn host_routing_contracts_1() {
    contract_wrapper!(
        host_routing_contracts_1,
        a_write_through_a_mirror_selector_is_refused_by_that_hosts_sole_writer_rule,
        local_task_commands_refuse_remote_selection_without_delivering_or_mutating,
        routed_status_notes_use_owner_validation,
        routed_task_update_refusals_offer_a_command_that_works,
        routed_task_update_prints_the_owners_advisories,
        routed_artifact_put_prints_the_owners_advisories,
        host_flag_resolves_to_the_selector_that_host_lists,
        a_shell_without_a_capability_reads_no_attention_through_a_selector,
    );
}

#[test]
fn host_routing_contracts_2() {
    contract_wrapper!(
        host_routing_contracts_2,
        host_ssh_command_hint_quotes_metacharacters_and_roundtrips_posix_argv,
        routed_artifact_export_writes_the_same_bytes_as_the_holders_export,
        routed_tool_run_carries_the_declared_model_to_the_owner,
        host_flag_forwards_retired_workspace_names_with_a_warning,
        a_plugin_verb_routes_like_the_raw_tool_call,
        routed_experiment_conclude_validates_arm_and_reason,
    );
}

fn routed_experiment_conclude_validates_arm_and_reason() {
    let routed = Routed::new();
    let bravo_config = routed.bravo.repo().join(".orbit/config.toml");
    let mut config = fs::read_to_string(&bravo_config).unwrap_or_default();
    config.push_str("\n[experiments]\nenabled = true\n");
    fs::write(&bravo_config, config).expect("enable experiments on bravo");

    let ws = routed.bravo_selector();
    let mut client = StdioClient::spawn(
        &routed.fleet,
        &[
            "mcp",
            "serve",
            "--mode",
            "federated",
            "--operator",
            "--toolset",
            "experiments",
        ],
    );
    let start_fresh = |client: &mut StdioClient, name: &str| -> String {
        let created = client.call_ok(
            "orbit_experiment_create",
            json!({
                "workspace": &ws,
                "name": name,
                "arms": [
                    { "name": "control", "control": true },
                    { "name": "treatment" }
                ],
                "primary_metric": "total_tokens",
            }),
        );
        let id = created["id"].as_str().expect("experiment id").to_string();
        let started = client.call_ok(
            "orbit_experiment_start",
            json!({ "workspace": &ws, "id": &id, "reason": "start" }),
        );
        assert_eq!(started["status"], json!("running"), "{started}");
        id
    };
    let task_count = |client: &mut StdioClient| -> usize {
        client.call_ok("orbit_task_list", json!({ "workspace": &ws }))["tasks"]
            .as_array()
            .expect("tasks array")
            .len()
    };
    let assert_unchanged = |client: &mut StdioClient, id: &str, expected_tasks: usize| {
        let shown = client.call_ok(
            "orbit_experiment_show",
            json!({ "workspace": &ws, "id": id }),
        );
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

    let base_tasks = task_count(&mut client);
    let refuse_id = start_fresh(&mut client, "routed-refuse");
    for blank_arm in ["", "   "] {
        let refused = client.call_err(
            "orbit_experiment_conclude",
            json!({ "workspace": &ws, "id": &refuse_id, "arm": blank_arm, "reason": "done" }),
        );
        assert_eq!(refused["code"], "invalid_input", "{refused}");
        has(
            refused["message"].as_str().unwrap_or_default(),
            "`arm` must not be empty",
            "routed blank arm",
        );
        assert_unchanged(&mut client, &refuse_id, base_tasks);
    }
    let blank_reason = client.call_err(
        "orbit_experiment_conclude",
        json!({ "workspace": &ws, "id": &refuse_id, "reason": "   " }),
    );
    assert_eq!(blank_reason["code"], "invalid_input", "{blank_reason}");
    has(
        blank_reason["message"].as_str().unwrap_or_default(),
        "conclude needs a reason; it is recorded with the decision",
        "routed blank reason",
    );
    assert_unchanged(&mut client, &refuse_id, base_tasks);

    let null_id = start_fresh(&mut client, "routed-null");
    let nulled = client.call_ok(
        "orbit_experiment_conclude",
        json!({ "workspace": &ws, "id": &null_id, "arm": Value::Null, "reason": "  null win  " }),
    );
    assert_eq!(nulled["status"], json!("concluded"));
    assert!(nulled["concluded_arm"].is_null());
    assert_eq!(
        nulled["events"].as_array().unwrap().last().unwrap()["reason"],
        json!("null win")
    );
    assert_eq!(task_count(&mut client), base_tasks);

    let win_id = start_fresh(&mut client, "routed-win");
    let won = client.call_ok(
        "orbit_experiment_conclude",
        json!({
            "workspace": &ws,
            "id": &win_id,
            "arm": "  treatment  ",
            "reason": "  clear win  ",
        }),
    );
    assert_eq!(won["status"], json!("concluded"));
    assert_eq!(won["concluded_arm"], json!("treatment"));
    let event = won["events"].as_array().unwrap().last().unwrap();
    assert_eq!(event["reason"], json!("clear win"));
    assert!(event["detail"]["promotion_task"].is_string());
    assert_eq!(task_count(&mut client), base_tasks + 1);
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
    });
    // What every complete response reports about the disabled cycle routine
    // and the unpersisted audit row.
    let assert_sidecars = |result: &Value| {
        assert_eq!(result["status"], "in-progress", "{result}");
        assert_eq!(result["cycle_routine_disabled"], true, "{result}");
        for key in ["cycle_routine_name", "warning"] {
            assert!(result[key].as_str().is_some(), "{result}");
        }
        let warnings = result["warnings"].as_array().unwrap();
        assert!(!warnings.is_empty(), "{result}");
        assert_eq!(result["redactions_applied"], false, "{result}");
        assert_eq!(result["redactions"], json!([]), "{result}");
    };
    let unpersisted = |result: &Value| {
        let code = &result["audit_warning"]["code"];
        assert_eq!(code, "audit_row_unpersisted", "{result}");
    };
    for flags in [&["--full"][..], &[], &["--fields", "id"]] {
        let mut args = cmd!("tool run orbit.task.artifact --host bravo --input", input);
        args.extend(flags.iter().map(|flag| flag.to_string()));
        let result = routed.json(&args);
        assert_eq!(result["id"], routed.remote_task, "{result}");
        unpersisted(&result);
        if flags.first() == Some(&"--fields") {
            let len = result.as_object().unwrap().len();
            assert_eq!(len, 2, "explicit fields stay filtered: {result}");
        } else {
            assert_sidecars(&result);
            let full = flags.first() == Some(&"--full");
            assert_eq!(result.get("description").is_some(), full, "{result}");
        }
    }

    let mut client = StdioClient::spawn(&routed.fleet, FEDERATED);
    let mut mcp_input = input;
    mcp_input["workspace"] = json!(routed.bravo_selector());
    let mcp = client.call_ok("orbit_task_artifact", mcp_input);
    assert_sidecars(&mcp);
    unpersisted(&mcp);
    assert!(
        mcp.get("description").is_some(),
        "MCP keeps the response: {mcp}"
    );
}

#[test]
fn routed_operator_requeue_shares_discard_admission() {
    use JobRunState::{Interrupted, Running};
    use TaskStatus::{Archived, Backlog, Blocked, Done, Review};
    use chrono::Utc;
    use orbit_core::app::run as core_run;
    use orbit_types::task::ExternalRef;
    use orbit_types::workflow::{JobRunState, PipelineState};
    use std::os::unix::fs::PermissionsExt;

    let routed = Routed::new();
    let remote_rt = &routed.remote_runtime;
    let jobs = remote_rt.stored().stores().jobs();
    // A live remote run of `job`, or one stopped by `state`.
    let start = |job: &str, payload: &Value, state: JobRunState| {
        let run = jobs
            .insert_job_run(job, 1, Utc::now(), Some(payload.clone()), None)
            .expect("insert remote run");
        if state == Running {
            let since = Utc::now() - chrono::Duration::seconds(60);
            jobs.mark_job_run_running(&run.run_id, since, std::process::id())
                .expect("mark live remote run");
        } else {
            jobs.finalize_job_run(&run.run_id, state, Utc::now(), Some(1))
                .expect("finalize remote run");
        }
        run
    };
    // A remote task in `status`, with a stopped (or live) task pipeline run
    // that pushed a candidate branch, and optionally a recorded PR number.
    let seed = |title: &str, status: TaskStatus, run: Option<(JobRunState, Option<&str>)>| {
        let params = TaskAddParams {
            description: "Routed requeue parity fixture".into(),
            // An archived task is created in the backlog and archived below.
            status: Some(if status == Archived { Backlog } else { status }),
            ..low(title)
        };
        let id = task::add_task(remote_rt, params).expect("seed task").id;
        if status == Archived {
            task::archive_task_as_operator(remote_rt, &id, false).expect("archive remote task");
        }
        let Some((state, pr_number)) = run else {
            return id;
        };
        let payload = json!({"task_id": id, "task_ids": [id]});
        let run = start("task_pr_pipeline", &payload, state);
        let mut pipeline = PipelineState::new(run.run_id.clone(), run.job_id.clone(), payload);
        pipeline.pipeline["push"] =
            json!({"branch": format!("orbit/{id}-aaaa1111"), "head_sha": "abc"});
        core_run::write_run_state(remote_rt.stored(), &run.run_id, &pipeline)
            .expect("write remote pipeline state");
        if let Some(pr) = pr_number {
            let update = TaskAutomationUpdate {
                job_run_id: Some(run.run_id),
                external_refs: vec![ExternalRef::github_pr(pr.to_string()).unwrap()],
                ..Default::default()
            };
            let engine = orbit_core::test_support::EngineHost::new(remote_rt);
            engine
                .apply_task_automation_update(&id, update)
                .expect("record remote PR ref");
        }
        id
    };
    let stopped = Some((Interrupted, None));
    let [
        review_id,
        live_owner_id,
        live_parent_id,
        done_id,
        archived_id,
        empty_review_id,
        blocked_id,
    ] = [
        (
            "Routed stopped review candidate",
            Review,
            Some((Interrupted, Some("17"))),
        ),
        ("Routed live owner review", Review, Some((Running, None))),
        ("Routed live parent review", Review, stopped),
        ("Routed done candidate", Done, stopped),
        ("Routed archived candidate", Archived, stopped),
        ("Routed review without candidate", Review, None),
        ("Routed blocked plain requeue", Blocked, None),
    ]
    .map(|(title, status, run)| seed(title, status, run));
    start(
        "task_auto_pipeline",
        &json!({"task_ids": [live_parent_id]}),
        Running,
    );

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
    let gh = routed.fleet.bin.join("gh");
    fs::write(&gh, script).expect("write routed gh stub");
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).expect("chmod routed gh");

    let requeue = |id: &str, flags: &str, reason: &str| {
        cmd!("task requeue {id} {flags} --json --reason", reason)
    };
    // A refused operator `task requeue` of `id`: the shared admission names
    // `phrase`, and neither the task's status nor its history changes.
    let assert_refused = |id: &str, flags: &str, reason: &str, phrase: &str, status: TaskStatus| {
        let history = history_len(remote_rt, id);
        let (code, message) = routed.refused_with(&requeue(id, flags, reason), OPERATOR);
        assert_eq!(code, "invalid_input", "{id}: {message}");
        has(&message, phrase, id);
        let after = task::get_task(remote_rt.stored(), id).unwrap();
        assert_eq!(after.status, status, "{id}: status changed");
        assert_eq!(history_len(remote_rt, id), history, "{id}: history changed");
    };

    // An agent session stays refused on bravo even with ORBIT_OPERATOR set.
    let review_history_before = history_len(remote_rt, &review_id);
    let args = requeue(&review_id, "--discard-candidate", "agent attempt");
    let (agent_code, agent_msg) = routed.refused_with(&args, OPERATOR_AGENT);
    let denied = ["capability_denied", "capability_refused"];
    assert!(
        denied.contains(&agent_code.as_str()),
        "agent: {agent_code}: {agent_msg}"
    );
    assert_eq!(history_len(remote_rt, &review_id), review_history_before);

    // A blank reason hits the shared core reason invariant, and a non-discard
    // requeue stays blocked-only.
    let blank = orbit_common::REQUEUE_REASON_REQUIRED_MESSAGE;
    assert_refused(&review_id, "--discard-candidate", "   ", blank, Review);
    let blocked_only = "only a blocked task can be requeued";
    assert_refused(&review_id, "", "resume review", blocked_only, Review);

    // Routed operator discard on the stopped review candidate succeeds on bravo and closes PR #17.
    let reason = "discard stale review remotely";
    let discard = requeue(&review_id, "--discard-candidate", reason);
    let discarded = routed.json_with(&discard, OPERATOR);
    for (key, expected) in [
        ("id", json!(review_id)),
        ("status", json!("backlog")),
        ("candidate_discarded", json!(true)),
        ("discard_closure", json!("settled")),
    ] {
        assert_eq!(discarded[key], expected, "{key}: {discarded}");
    }
    assert!(discarded["resumes"].is_null(), "{discarded}");
    let next = discarded["next_step"].as_str().unwrap_or_default();
    has(next, "implements fresh", "next step");
    assert_eq!(fs::read_to_string(&closed_pr).unwrap().trim(), "17");
    let task_after = task::get_task(remote_rt.stored(), &review_id).unwrap();
    assert_eq!(task_after.status, Backlog);
    assert!(!task::task_has_discardable_candidate(remote_rt, &task_after).unwrap());
    let history_after = task::get_task_history(remote_rt.stored(), &review_id).unwrap();
    for event in [
        "candidate_discarded",
        "operator_requeued",
        "pull_request_closed",
    ] {
        assert!(history_after.iter().any(|e| e.event == event), "{event}");
    }
    let noted = history_after.iter().any(|e| {
        e.event == "operator_requeued" && e.note.as_deref().unwrap_or_default().contains(reason)
    });
    assert!(noted, "the requeue note carries the reason");
    let comments = comments_in(remote_rt, &review_id);
    assert!(
        comments.iter().any(|c| c.contains(reason)),
        "reason commented"
    );

    // Live owners, terminal tasks, and non-blocked tasks with no candidate are
    // refused on bravo without changing history.
    let (live, none) = ("cannot be requeued yet", "no candidate to discard");
    for (id, status, phrase) in [
        (&live_owner_id, Review, live),
        (&live_parent_id, Review, live),
        (&done_id, Done, "only a blocked task"),
        (&archived_id, Archived, "only a blocked task"),
        (&empty_review_id, Review, none),
        (&review_id, Backlog, none),
    ] {
        assert_refused(id, "--discard-candidate", "should refuse", phrase, status);
    }

    // Routed blocked requeue without discard keeps its existing behavior.
    let retry = requeue(&blocked_id, "", "retry blocked remotely");
    let blocked = routed.json_with(&retry, OPERATOR);
    assert_eq!(blocked["status"], json!("backlog"));
    assert_eq!(blocked["candidate_discarded"], json!(false));
    assert!(blocked["discard_closure"].is_null());
}

/// A decision option whose act posts an info notice with `title`.
fn notice_option(title: &str) -> Value {
    json!({
        "label": "Post notice",
        "consequence": "Posts an info notice on bravo.",
        "acts": [{
            "kind": "orbit",
            "tool": "orbit.notice.post",
            "input": {"kind": "info", "title": title, "expires_in_hours": 1},
            "reason": "Scheduled maintenance."
        }]
    })
}

/// A raise by `model` over `options`; `extra` keys (`host`, `task_id`,
/// `workspace`) are merged in.
fn raise(model: &str, options: Value, extra: Value) -> Value {
    let mut payload = json!({
        "action": "raise", "model": model, "question": "Which path?", "options": options,
    });
    payload
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    payload
}

/// Options with one act that comments on `secondary`.
fn update_option(secondary: &str) -> Value {
    let act = json!({
        "kind": "orbit", "tool": "orbit.task.update",
        "input": {"id": secondary, "comment": "example"}, "reason": "Record it."
    });
    json!([{"label": "Update", "consequence": "Add a comment.", "acts": [act]}])
}

/// The holder task an `act_request` raise filed on bravo.
fn bravo_act_request_holder<'a>(raised: &'a Value, via: &str) -> &'a str {
    let result = raised.get("result").unwrap_or(raised);
    assert_eq!(result["gate"], "act_request", "{raised}");
    let holder = result["task_id"].as_str().expect("act-request holder task");
    assert!(
        holder.starts_with("BR-"),
        "{via} holder not on bravo: {raised}"
    );
    holder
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
    let colliding = orbit_registry::hosts::HostEntry {
        name: "peer-alias".to_string(),
        ssh: "charlie-ssh".to_string(),
        machine_id: charlie.machine_id.clone(),
        task_prefix: "CH".to_string(),
        host_os: None,
        offline: None,
    };
    orbit_registry::hosts::load_host_registry(&bravo.home.join(".orbit"))
        .expect("bravo host registry")
        .commit(vec![colliding])
        .expect("register colliding peer alias on bravo");
    make_dk_human(&bravo.home);

    let on_bravo = |args: &[&str]| {
        let output = fleet
            .orbit_in(&bravo.home, &bravo.repo(), args)
            .output()
            .unwrap();
        expect_ok(output, args)
    };
    let shown_args = ["workspace", "show", "--format", "json"];
    let bravo_ws_shown = parse(&on_bravo(&shown_args).stdout, &shown_args);
    let ws_id = bravo_ws_shown["workspace"]["id"]
        .as_str()
        .expect("bravo workspace id");
    on_bravo(&[
        "config",
        "set",
        "--global",
        "decision.host_workspace",
        ws_id,
    ]);

    let remote_runtime = owner_runtime(&bravo.home, &bravo.repo());
    let human = |title: &str| add_human_task(&remote_runtime, title);
    let mut client = StdioClient::spawn(&fleet, &federated_decisions());
    let bravo_selector = format!("{}/{ws_id}", bravo.machine_id);

    // 1. Host-only raise over federated MCP resolves decision.host_workspace on bravo.
    let options = json!([notice_option("MCP host-only maintenance")]);
    let host_args = raise("codex", options, json!({"host": "peer-alias"}));
    let host_only = client.call_ok("orbit_decision", host_args);
    let holder = bravo_act_request_holder(&host_only, "MCP");
    let holder_tags = task::get_task(remote_runtime.stored(), holder)
        .expect("holder task")
        .tags;
    let act = holder_tags.iter().any(|tag| tag == "act-request");
    assert!(
        act,
        "holder not in bravo decision.host_workspace: {host_only}"
    );

    // 2./3. A task-targeted raise, and a workspace-qualified one, carrying a
    // colliding caller-local host alias succeed.
    let ab = json!([
        { "label": "Option A", "consequence": "Path A.", "recommended": true },
        { "label": "Option B", "consequence": "Path B.", "recommended": false }
    ]);
    for (target, extra) in [
        (human("task-targeted raise target"), json!({})),
        (
            human("workspace-qualified raise target"),
            json!({"workspace": bravo_selector}),
        ),
    ] {
        let mut extra = extra;
        extra["host"] = json!("peer-alias");
        extra["task_id"] = json!(target);
        let routed = client.call_ok("orbit_decision", raise("codex", ab.clone(), extra));
        assert_eq!(routed["task_id"], target, "{routed}");
    }

    // Both surfaces deliver a same-owner multi-target request exactly once.
    let (mcp_primary, cli_primary, secondary) = (
        human("MCP primary"),
        human("CLI primary"),
        human("secondary"),
    );
    let count = || {
        let requests = task::list_decision_requests(&remote_runtime, None, None, true);
        requests.expect("list remote decisions").len()
    };
    let before = count();
    let multi = |primary: &str| {
        let extra = json!({"host": bravo.machine_id, "task_id": primary});
        raise("claude", update_option(&secondary), extra)
    };
    client.call_ok("orbit_decision", multi(&mcp_primary));
    assert_eq!(count(), before + 1);
    let cli_payload = multi(&cli_primary);
    fleet.orbit_ok(
        &fleet.local_repo,
        &strs(&cmd!(
            "tool run orbit.decision --input",
            cli_payload,
            "--json"
        )),
    );
    assert_eq!(count(), before + 2);
    drop(client);

    // 4. CLI `orbit tool run orbit.decision --host <alias>` forwards machine_id
    // and resolves decision.host_workspace on bravo.
    let options = json!([notice_option("CLI tool run maintenance")]);
    let args = cmd!(
        "tool run orbit.decision --host peer-alias --json --input",
        raise("codex", options, json!({}))
    );
    let tool = fleet.orbit_ok(&fleet.local_repo, &strs(&args));
    let tool_json = parse(&tool.stdout, &args);
    bravo_act_request_holder(&tool_json, "cli tool");

    // 5. CLI `orbit decision raise --host <alias>` forwards machine_id and
    // resolves decision.host_workspace on bravo.
    let options = json!([notice_option("CLI decision raise maintenance")]);
    let args = cmd!(
        "decision raise --host peer-alias --json --question",
        "Post a notice via decision raise --host?",
        "--options",
        options
    );
    let mut command = fleet.orbit_in(&fleet.local.home, &fleet.local_repo, &strs(&args));
    command.env("ORBIT_AGENT_MODEL", "codex");
    let raised = expect_ok(command.output().unwrap(), &strs(&args));
    let raise_json = parse(&raised.stdout, &args);
    bravo_act_request_holder(&raise_json, "cli raise");
}

/// `orbit decision act --host` changes the named host's list and no other,
/// for the operator alone: whoever this host would refuse reaches no host.
#[test]
fn standing_acts_on_another_host_are_the_operators() {
    let routed = Routed::new();
    let add = cmd!(
        "decision act add --cwd /srv/orbit --host bravo --json",
        "make install"
    );
    routed.take_remote_argv();

    let denied = "capability_denied";
    for env in [
        &[][..],
        &[("ORBIT_AGENT_NAME", "codex")],
        &[
            ("ORBIT_AGENT_NAME", "codex"),
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_OPERATOR", "1"),
        ],
    ] {
        let (code, message) = routed.refused_with(&add, env);
        assert!(
            code == denied || code == "policy_denied",
            "{env:?}: {code}: {message}"
        );
        routed.assert_nothing_dialed("a caller this host refuses dials no other");
    }
    let relative = argv("decision act add make --cwd src --host bravo --json");
    let (_, message) = routed.refused_with(&relative, OPERATOR);
    has(&message, "absolute path", "the directory is bravo's");
    routed.assert_nothing_dialed("a directory bravo cannot resolve is not sent");

    // The login lands outside every workspace, so bravo binds the one that
    // holds its host-level acts.
    let shown = routed.bravo_json(&argv("workspace show --format json"));
    let workspace = shown["workspace"]["id"].as_str().expect("workspace id");
    let host_workspace = "config set --global decision.host_workspace";
    routed.bravo_ok(&cmd!("{host_workspace}", workspace));
    let added = routed.json_with(&add, OPERATOR);
    assert_eq!(added["act"]["line"], "make install", "{added}");
    assert_eq!(added["act"]["cwd"], "/srv/orbit", "{added}");
    let list = argv("decision act list --json");
    let on_bravo = routed.bravo_json(&list);
    assert_eq!(on_bravo["acts"], json!([added["act"]]), "{on_bravo}");
    assert_eq!(routed.json_with(&list, OPERATOR)["acts"], json!([]));
    let id = added["act"]["id"].to_string();
    let off = cmd!("decision act off --host bravo --json", id);
    assert_eq!(routed.json_with(&off, OPERATOR)["act"]["enabled"], false);
    let shown = routed.json_with(&argv("decision act list --host bravo --json"), OPERATOR);
    assert_eq!(shown["acts"][0]["enabled"], false, "{shown}");
}

#[test]
fn decision_raise_rejects_mixed_owners_before_delivery() {
    let routed = Routed::new();
    // Valid human holders on both hosts, so a refusal that is not the
    // pre-delivery owner check cannot come from holder validation.
    make_dk_human(&routed.fleet.local.home);
    make_dk_human(&routed.bravo.home);
    let human = |runtime: &Run, title: &str| add_human_task(runtime, title);
    let local_task = human(&routed.local_runtime, "local holder");
    let local_other = human(&routed.local_runtime, "local secondary");
    let remote_task = human(&routed.remote_runtime, "remote holder");
    let remote_other = human(&routed.remote_runtime, "remote secondary");
    let count = |runtime: &Run| {
        let requests = task::list_decision_requests(runtime, None, None, true);
        requests.expect("list decisions").len()
    };
    // Decision raises that reached a runtime, as that host's own audit log
    // records them; a pre-delivery refusal never opens one.
    let dispatched = |bravo: bool| {
        let args = ["audit", "list", "--limit", "1000", "--json"];
        let output = if bravo {
            routed.bravo_ok(&args)
        } else {
            routed.ok_with(&args, &[])
        };
        let rows = parse(&output.stdout, &args);
        let named = |row: &&Value| {
            row["tool_name"]
                .as_str()
                .is_some_and(|n| n.starts_with("orbit.decision"))
        };
        rows.as_array()
            .expect("audit rows")
            .iter()
            .filter(named)
            .count()
    };
    let raise = |first: &str, second: &str| {
        raise("codex", update_option(second), json!({"task_id": first}))
    };
    let mut client = StdioClient::spawn(&routed.fleet, &federated_decisions());
    // Same-owner raises over the same holders are delivered, so the mixed
    // refusals below cannot come from holder or act validation.
    client.call_ok("orbit_decision", raise(&remote_task, &remote_other));
    routed.json(&cmd!(
        "tool run orbit.decision --json --input",
        raise(&local_task, &local_other)
    ));

    let (local_before, remote_before) =
        (count(&routed.local_runtime), count(&routed.remote_runtime));
    let (local_dispatched, remote_dispatched) = (dispatched(false), dispatched(true));
    routed.take_remote_argv();
    // Mixed owners, in both orders, then a requested host that is not the owner.
    let cases = [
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
        let args = cmd!("tool run orbit.decision --json --input", payload);
        routed.refused_as(&args, "invalid_input");
        // Refused before any host ran it: nothing dialed, no runtime saw the
        // raise, nothing persisted.
        assert_eq!(routed.take_remote_argv(), Vec::<String>::new(), "{payload}");
        assert_eq!(dispatched(false), local_dispatched, "{payload}");
        assert_eq!(dispatched(true), remote_dispatched, "{payload}");
        assert_eq!(count(&routed.local_runtime), local_before);
        assert_eq!(count(&routed.remote_runtime), remote_before);
    }
}

#[test]
fn routed_task_writes_match_local_identity_and_empty_update_checks() {
    if crate::isolated_test::run_in_child(
        "host_routing::routed_task_writes_match_local_identity_and_empty_update_checks",
    ) {
        return;
    }
    let routed = Routed::new();
    let local = routed.local_task.as_str();
    let remote = routed.remote_task.as_str();
    let agent_name_only: &[(&str, &str)] = &[("ORBIT_AGENT_NAME", "codex")];
    let agent_model_and_name: &[(&str, &str)] = &[
        ("ORBIT_AGENT_MODEL", "claude-opus-5-5"),
        ("ORBIT_AGENT_NAME", "codex"),
    ];

    use orbit_types::identity::RecordActorKind;

    let comment_actor = |runtime: &Run, id: &str, body: &str| {
        let comment = task::get_task_comments(runtime.stored(), id)
            .expect("task comments")
            .into_iter()
            .find(|comment| comment.message == body)
            .unwrap_or_else(|| panic!("missing comment {body:?} on {id}"));
        let actor = comment.actor.as_deref();
        (
            comment.by,
            actor.map(|a| a.actor_kind),
            actor.and_then(|a| a.provider.clone()),
            actor.and_then(|a| a.model.clone()),
        )
    };
    let artifact_created_by = |id: &str, path: &str| {
        let artifacts = routed.json(&cmd!("task show {id} --fields artifacts --json"));
        artifacts
            .as_array()
            .expect("artifacts array")
            .iter()
            .find(|entry| entry["path"] == path)
            .unwrap_or_else(|| panic!("missing artifact {path} on {id}: {artifacts}"))["created_by"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };

    // Row 1: `task update` with only `ORBIT_AGENT_NAME` set records the same
    // agent on the owning host whether run locally or routed (prefix, selector
    // or `--host`), without the destination inheriting caller env vars.
    let local_body = "local update with agent name";
    routed.json_with(
        &cmd!("task update {local} --json --comment", local_body),
        agent_name_only,
    );
    let expected_agent = (
        "codex".to_string(),
        Some(RecordActorKind::AgentSession),
        Some("openai".to_string()),
        None,
    );
    assert_eq!(
        comment_actor(&routed.local_runtime, local, local_body),
        expected_agent
    );
    for (index, route) in routed.routes().iter().enumerate() {
        let body = format!("routed update with agent name {index}");
        routed.json_with(
            &cmd!("task update {remote} {route} --json --comment", &body),
            agent_name_only,
        );
        assert_eq!(
            comment_actor(&routed.remote_runtime, remote, &body),
            expected_agent,
            "route {route:?}"
        );
    }

    // Row 2: `task artifact put` with only `ORBIT_AGENT_NAME` set records the
    // same `created_by` locally and across every routed spelling.
    let source = routed.fleet.local_repo.join(".orbit/tmp/agent-note.txt");
    fs::create_dir_all(source.parent().expect("tmp dir")).expect("create tmp dir");
    fs::write(&source, "artifact body\n").expect("write artifact source");
    routed.json_with(
        &cmd!("task artifact put {local} .orbit/tmp/agent-note.txt --path local-agent.txt --json"),
        agent_name_only,
    );
    assert_eq!(artifact_created_by(local, "local-agent.txt"), "codex");
    for (index, route) in routed.routes().iter().enumerate() {
        let path = format!("routed-agent-{index}.txt");
        routed.json_with(
            &cmd!(
                "task artifact put {remote} .orbit/tmp/agent-note.txt --path {path} {route} --json"
            ),
            agent_name_only,
        );
        assert_eq!(
            artifact_created_by(remote, &path),
            "codex",
            "route {route:?}"
        );
    }

    // Row 3: `task update` with only modifier flags (or no fields) is refused
    // locally and on every routed spelling with the same message, before any
    // host is dialed and without mutating history.
    let local_history_before = history_len(&routed.local_runtime, local);
    let remote_history_before = history_len(&routed.remote_runtime, remote);
    let modifier_cases = [
        "",
        "--model codex",
        "--allow-missing-context",
        "--allow-drop-system-tags",
        "--model codex --allow-missing-context --allow-drop-system-tags",
    ];
    for flags in modifier_cases {
        let local_msg =
            routed.refused_as(&cmd!("task update {local} {flags} --json"), "invalid_input");
        has(&local_msg, "nothing to update", flags);
        for route in &routed.routes() {
            routed.take_remote_argv();
            let routed_msg = routed.refused_as(
                &cmd!("task update {remote} {flags} {route} --json"),
                "invalid_input",
            );
            assert_eq!(
                routed_msg, local_msg,
                "flags {flags:?} route {route:?} must share one refusal message"
            );
            routed.assert_nothing_dialed(&format!(
                "empty update ({flags:?} via {route:?}) must not dial a host"
            ));
        }
    }
    assert_eq!(
        history_len(&routed.local_runtime, local),
        local_history_before,
        "refused local updates must not add history"
    );
    assert_eq!(
        history_len(&routed.remote_runtime, remote),
        remote_history_before,
        "refused routed updates must not add history"
    );

    // Row 5: explicit `--model` and `ORBIT_AGENT_MODEL` keep precedence over
    // `ORBIT_AGENT_NAME` on both local and routed update and artifact put.
    let expected_claude = (
        "claude-opus-5-5".to_string(),
        Some(RecordActorKind::AgentSession),
        Some("anthropic".to_string()),
        Some("claude-opus-5-5".to_string()),
    );
    for (label, extra, env) in [
        ("flag", "--model claude-opus-5-5", agent_name_only),
        ("env", "", agent_model_and_name),
    ] {
        let local_body = format!("local model {label}");
        routed.json_with(
            &cmd!("task update {local} {extra} --json --comment", &local_body),
            env,
        );
        assert_eq!(
            comment_actor(&routed.local_runtime, local, &local_body),
            expected_claude,
            "local {label}"
        );
        let remote_body = format!("routed model {label}");
        routed.json_with(
            &cmd!(
                "task update {remote} {extra} --json --comment",
                &remote_body
            ),
            env,
        );
        assert_eq!(
            comment_actor(&routed.remote_runtime, remote, &remote_body),
            expected_claude,
            "routed {label}"
        );
        let artifact = format!("model-{label}.txt");
        routed.json_with(
            &cmd!(
                "task artifact put {local} .orbit/tmp/agent-note.txt {extra} --path {artifact} --json"
            ),
            env,
        );
        let local_created_by = artifact_created_by(local, &artifact);
        assert_eq!(local_created_by, "claude", "local {label}");
        routed.json_with(
            &cmd!(
                "task artifact put {remote} .orbit/tmp/agent-note.txt {extra} --path {artifact} --json"
            ),
            env,
        );
        assert_eq!(
            artifact_created_by(remote, &artifact),
            local_created_by,
            "routed {label}"
        );
    }

    // Row 6: without a declared identity, a routed operator write keeps
    // operator authority and is not stamped as an agent.
    routed.take_remote_argv();
    let op_body = "routed operator update";
    routed.json_with(
        &cmd!("task update {remote} --json --comment", op_body),
        OPERATOR,
    );
    let dialed = routed.take_remote_argv();
    assert!(
        dialed.iter().any(|line| line.contains("--operator")),
        "no declared identity keeps operator authority: {dialed:?}"
    );
    let (op_by, _, _, op_model) = comment_actor(&routed.remote_runtime, remote, op_body);
    assert_ne!(op_by, "codex");
    assert_ne!(op_by, "claude");
    assert_eq!(op_model, None);

    routed.take_remote_argv();
    routed.json_with(
        &cmd!("task artifact put {remote} .orbit/tmp/agent-note.txt --path op-note.txt --json"),
        OPERATOR,
    );
    let dialed = routed.take_remote_argv();
    assert!(
        dialed.iter().any(|line| line.contains("--operator")),
        "routed artifact put without declared identity keeps operator authority: {dialed:?}"
    );
}

fn seed_live_running_claim(runtime: &Run, task_id: &str, claim_id: &str) {
    use orbit_core::test_support::fixture_store::contract::ExecutionClaimPhase;

    seed_live_claim(runtime, task_id, claim_id, ExecutionClaimPhase::Running);
}

/// Seed a running or handed-off claim with its task status, bound run, and pull history.
fn seed_live_claim(
    runtime: &Run,
    task_id: &str,
    claim_id: &str,
    phase: orbit_core::test_support::fixture_store::contract::ExecutionClaimPhase,
) {
    use orbit_core::test_support::fixture_store;
    use orbit_core::test_support::fixture_store::contract::{
        AdmissionRunContext, ClaimInspection, ClaimRun, ExecutionClaim, ExecutionClaimPhase,
        TaskDocumentUpdateParams,
    };
    use orbit_core::test_support::fixture_store::maintenance::task_registry::{
        TaskRegistryStore, task_registry_path,
    };
    use orbit_types::task::ExecutionLocation;

    let follower_machine_id = "hm_follower000001";
    let bound_run_id = format!("jrun-{claim_id}");
    task::update_task_as_human(
        runtime,
        task_id,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            plan: Some("Fixture claim recovery plan".into()),
            ..Default::default()
        },
        "fixture".into(),
    )
    .expect("move fixture task to backlog");
    task::update_task_as_human(
        runtime,
        task_id,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        "fixture".into(),
    )
    .expect("move fixture task to in-progress");

    let workspace_id = runtime.base().workspace_id().expect("workspace id");
    let store = runtime.stored().sqlite_store().expect("sqlite store");
    let registry =
        TaskRegistryStore::open(&task_registry_path(&runtime.base().global_root())).unwrap();
    let documents = fixture_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
        registry,
        workspace_id.clone(),
        store.clone(),
    )
    .unwrap()
    .task
    .document;
    documents
        .update_task_document(
            task_id,
            TaskDocumentUpdateParams {
                actor: "fixture".into(),
                job_run_id: Some(Some(bound_run_id.clone())),
                job_run_machine: Some(Some(ExecutionLocation {
                    machine_id: follower_machine_id.into(),
                    machine_name: Some("follower".into()),
                })),
                ..Default::default()
            },
        )
        .expect("bind task leaf run");

    let mut pulled = TaskHistoryEntry::new(chrono::Utc::now(), "fixture", "pulled_by");
    pulled.note = Some(json!({ "claim_id": claim_id }).to_string());
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                status: (phase == ExecutionClaimPhase::HandedOff).then_some(TaskStatus::Review),
                append_history: vec![pulled],
                ..Default::default()
            },
        )
        .expect("record pulled_by history");

    let now = chrono::Utc::now().to_rfc3339();
    let claim = ExecutionClaim {
        claim_id: claim_id.into(),
        task_id: task_id.into(),
        request_id: format!("req-{claim_id}"),
        executed_on: ExecutionLocation {
            machine_id: follower_machine_id.into(),
            machine_name: Some("follower".into()),
        },
        run_context: AdmissionRunContext {
            run_id: bound_run_id.clone(),
            job_name: "task_claimed_pipeline".into(),
            machine_name: Some("follower".into()),
        },
        footprint: vec!["file:src/main.rs".into()],
        reservation_id: format!("res-{claim_id}"),
        reservation_expires_at: now.clone(),
        phase,
        repair: None,
    };
    let inspection = ClaimInspection {
        claim: claim.clone(),
        bound_run: Some(ClaimRun {
            machine_id: follower_machine_id.into(),
            run_id: bound_run_id,
        }),
        created_at: now.clone(),
        updated_at: now.clone(),
        last_event: "claim_bound".into(),
        age_seconds: Some(0),
        unresolved_merge_intent: None,
        landing_invalidated: false,
        release: None,
        preserved_candidate: None,
        settlement: None,
        steering: None,
        leaf_run_evidence: None,
        late_leaf_effort: None,
        late_leaf_model: None,
        leaf_observation: None,
        leaf_invocations: None,
    };
    let claim_json = serde_json::to_string(&claim).expect("serialize claim");
    let inspection_json = serde_json::to_string(&inspection).expect("serialize inspection");
    let connection = store.connection();
    let connection = connection.lock().expect("sqlite connection");
    for (kind, payload) in [
        ("distributed-execution-claim-v1", claim_json),
        ("distributed-claim-lifecycle-v1", inspection_json),
    ] {
        connection
            .execute(
                "INSERT INTO task_coordination_rows \
                 (workspace_id, kind, row_id, payload_json, journal_id, created_at) \
                 VALUES (?1, ?2, ?3, ?4, 'fixture', ?5)",
                (&workspace_id, kind, claim_id, &payload, &now),
            )
            .expect("insert claim row");
    }
}

fn coordination_row_count(runtime: &Run) -> i64 {
    let store = runtime.stored().sqlite_store().expect("sqlite store");
    let connection = store.connection();
    let connection = connection.lock().expect("sqlite connection");
    connection
        .query_row("SELECT COUNT(*) FROM task_coordination_rows", [], |row| {
            row.get(0)
        })
        .expect("count coordination rows")
}

fn claim_phase_in(
    runtime: &Run,
    claim_id: &str,
) -> orbit_core::test_support::fixture_store::contract::ExecutionClaimPhase {
    let claim = task::resolve_execution_claims(runtime.stored())
        .expect("resolve claims")
        .into_iter()
        .find(|entry| entry.claim.claim_id == claim_id)
        .unwrap_or_else(|| panic!("missing claim {claim_id}"));
    claim.claim.phase
}

#[test]
fn routed_claim_recovery_reaches_selected_owner_with_parity_and_refusals() {
    if crate::isolated_test::run_in_child(
        "host_routing::routed_claim_recovery_reaches_selected_owner_with_parity_and_refusals",
    ) {
        return;
    }

    use orbit_core::test_support::fixture_store::contract::ExecutionClaimPhase;

    let claim_id = "claim-live-1";
    let reason = "follower host lost";
    let request_key = "recover-live-1";
    let expected_core_reply = json!({
        "claim_id": claim_id,
        "phase": "revoked",
        "task_status": "backlog",
        "redactions_applied": false,
        "redactions": [],
    });

    // 1. Isolated copies of the two-host fixture compare owner effects across
    // both native selector spellings, generic tool CLI, and federated MCP.
    let mut effects = Vec::new();
    let mut native_replies = Vec::new();
    for route in [
        "native_host_flag",
        "native_qualified_workspace",
        "generic_tool_cli",
        "federated_mcp",
    ] {
        let routed = Routed::new();
        let remote_id = routed.remote_task.as_str();
        let local_id = routed.local_task.as_str();
        let selector = routed.bravo_selector();
        seed_live_running_claim(&routed.remote_runtime, remote_id, claim_id);

        let local_status_before = task::get_task(routed.local_runtime.stored(), local_id)
            .expect("local task")
            .status;
        let local_history_before = history_len(&routed.local_runtime, local_id);
        let local_rows_before = coordination_row_count(&routed.local_runtime);
        let owner_history_before = history_len(&routed.remote_runtime, remote_id);
        let owner_rows_before = coordination_row_count(&routed.remote_runtime);

        let invoke = || -> Value {
            match route {
                "native_host_flag" => routed.json_with(
                    &cmd!(
                        "task recover-claim {claim_id} --host bravo --workspace bravo-ws \
                         --phase running --status backlog --request {request_key} --json --reason",
                        reason
                    ),
                    OPERATOR,
                ),
                "native_qualified_workspace" => routed.json_with(
                    &cmd!(
                        "task recover-claim {claim_id} --workspace {selector} \
                         --phase running --status backlog --request {request_key} --json --reason",
                        reason
                    ),
                    OPERATOR,
                ),
                "generic_tool_cli" => {
                    let input = json!({
                        "workspace": selector,
                        "claim_id": claim_id,
                        "expected_phase": "running",
                        "status": "backlog",
                        "reason": reason,
                        "request_key": request_key,
                    });
                    routed.json_with(
                        &cmd!("tool run orbit.task.recover_claim --json --input", input),
                        OPERATOR,
                    )
                }
                "federated_mcp" => {
                    let mut client = StdioClient::spawn(&routed.fleet, FEDERATED_OPERATOR);
                    client.call_ok(
                        "orbit_task_recover",
                        json!({
                            "action": "recover_claim",
                            "workspace": selector,
                            "claim_id": claim_id,
                            "expected_phase": "running",
                            "status": "backlog",
                            "reason": reason,
                            "request_key": request_key,
                        }),
                    )
                }
                _ => unreachable!(),
            }
        };

        let first = invoke();
        let owner_status_after = task::get_task(routed.remote_runtime.stored(), remote_id)
            .expect("owner task after recovery")
            .status;
        let owner_phase_after = claim_phase_in(&routed.remote_runtime, claim_id);
        let owner_history_after = history_len(&routed.remote_runtime, remote_id);
        let owner_rows_after = coordination_row_count(&routed.remote_runtime);

        assert_eq!(owner_status_after, TaskStatus::Backlog, "{route}: {first}");
        assert_eq!(
            owner_phase_after,
            ExecutionClaimPhase::Revoked,
            "{route}: {first}"
        );
        assert_eq!(
            owner_history_after,
            owner_history_before + 1,
            "{route}: exactly one owner task history entry"
        );
        assert_eq!(
            owner_rows_after,
            owner_rows_before + 1,
            "{route}: exactly one owner receipt row written"
        );

        // Preserve machine-readable reply envelopes on each surface.
        if route.starts_with("native_") {
            assert_eq!(first["host"]["name"], "bravo", "{route}: {first}");
            assert_eq!(
                first["host"]["machine_id"], routed.bravo.machine_id,
                "{route}: {first}"
            );
            let mut core_reply = first.clone();
            core_reply
                .as_object_mut()
                .expect("object reply")
                .remove("host");
            assert_eq!(core_reply, expected_core_reply, "{route}: {first}");
            native_replies.push(core_reply);
        } else {
            assert_eq!(first, expected_core_reply, "{route}: {first}");
        }

        // Identical reply on replay with no second owner write.
        let replay = invoke();
        assert_eq!(replay, first, "{route}: replay reply must be identical");
        assert_eq!(
            history_len(&routed.remote_runtime, remote_id),
            owner_history_after,
            "{route}: replay must not add history"
        );
        assert_eq!(
            coordination_row_count(&routed.remote_runtime),
            owner_rows_after,
            "{route}: replay must not add coordination rows"
        );

        // No local write on host A.
        assert_eq!(
            task::get_task(routed.local_runtime.stored(), local_id)
                .expect("local task")
                .status,
            local_status_before,
            "{route}: local task status unchanged"
        );
        assert_eq!(
            history_len(&routed.local_runtime, local_id),
            local_history_before,
            "{route}: local history unchanged"
        );
        assert_eq!(
            coordination_row_count(&routed.local_runtime),
            local_rows_before,
            "{route}: no local coordination writes"
        );

        effects.push((
            owner_status_after,
            owner_phase_after,
            owner_history_after - owner_history_before,
            owner_rows_after - owner_rows_before,
        ));
    }
    assert!(
        effects.windows(2).all(|pair| pair[0] == pair[1]),
        "all routes must produce identical owner effects: {effects:?}"
    );
    assert_eq!(
        native_replies[0], native_replies[1],
        "both native selector spellings must produce identical replies"
    );

    // 2. Local selectors (`--host` naming this machine and local-qualified
    // `--workspace`) keep normal local dispatch without dialing any remote.
    {
        let routed = Routed::new();
        let local_first = routed.local_task.clone();
        let local_second = add_task(&routed.local_runtime, "second local claim");
        let local_ws_id = routed
            .local_runtime
            .base()
            .workspace_id()
            .expect("local workspace id");
        let local_qualified = format!("{}/{local_ws_id}", routed.fleet.local.machine_id);
        seed_live_running_claim(&routed.local_runtime, &local_first, "claim-local-host");
        seed_live_running_claim(
            &routed.local_runtime,
            &local_second,
            "claim-local-qualified",
        );

        routed.take_remote_argv();
        let by_local_host = routed.json_with(
            &cmd!(
                "task recover-claim claim-local-host --host local-box --workspace local-ws \
                 --phase running --status backlog --request local-k1 --json --reason",
                reason
            ),
            OPERATOR,
        );
        assert_eq!(
            by_local_host,
            json!({
                "claim_id": "claim-local-host",
                "phase": "revoked",
                "task_status": "backlog",
                "redactions_applied": false,
                "redactions": [],
            })
        );
        let by_local_qualified = routed.json_with(
            &cmd!(
                "task recover-claim claim-local-qualified --workspace {local_qualified} \
                 --phase running --status backlog --request local-k2 --json --reason",
                reason
            ),
            OPERATOR,
        );
        assert_eq!(
            by_local_qualified,
            json!({
                "claim_id": "claim-local-qualified",
                "phase": "revoked",
                "task_status": "backlog",
                "redactions_applied": false,
                "redactions": [],
            })
        );
        routed.assert_nothing_dialed("local selectors must stay local");
        assert_eq!(
            task::get_task(routed.local_runtime.stored(), &local_first)
                .unwrap()
                .status,
            TaskStatus::Backlog
        );
        assert_eq!(
            task::get_task(routed.local_runtime.stored(), &local_second)
                .unwrap()
                .status,
            TaskStatus::Backlog
        );
    }

    // 3. Stale observed phase, missing/unknown destinations, non-operator
    // admission, and HTTP dashboard enforcement + envelope.
    {
        let routed = Routed::new();
        let remote_id = routed.remote_task.as_str();
        let local_id = routed.local_task.as_str();
        let selector = routed.bravo_selector();
        let stale_claim = "claim-stale-1";
        let http_claim = "claim-http-1";
        seed_live_running_claim(&routed.remote_runtime, remote_id, stale_claim);
        seed_live_running_claim(&routed.local_runtime, local_id, http_claim);

        let owner_history_before = history_len(&routed.remote_runtime, remote_id);
        let owner_rows_before = coordination_row_count(&routed.remote_runtime);

        // Stale observed phase rejected by owner check on native spellings,
        // generic tool CLI, and federated MCP.
        for args in [
            cmd!(
                "task recover-claim {stale_claim} --host bravo --workspace bravo-ws \
                 --phase claimed --status backlog --request stale-1 --json --reason",
                reason
            ),
            cmd!(
                "task recover-claim {stale_claim} --workspace {selector} \
                 --phase claimed --status backlog --request stale-2 --json --reason",
                reason
            ),
            cmd!(
                "tool run orbit.task.recover_claim --json --input",
                json!({
                    "workspace": selector,
                    "claim_id": stale_claim,
                    "expected_phase": "claimed",
                    "status": "backlog",
                    "reason": reason,
                    "request_key": "stale-3",
                })
            ),
        ] {
            let (code, message) = routed.refused_with(&args, OPERATOR);
            assert_eq!(code, "invalid_input", "{args:?}: {message}");
            has(&message, "stale_claim", "owner stale phase check");
        }
        {
            let mut client = StdioClient::spawn(&routed.fleet, FEDERATED_OPERATOR);
            let refusal = client.call_err(
                "orbit_task_recover",
                json!({
                    "action": "recover_claim",
                    "workspace": selector,
                    "claim_id": stale_claim,
                    "expected_phase": "claimed",
                    "status": "backlog",
                    "reason": reason,
                    "request_key": "stale-4",
                }),
            );
            assert_eq!(refusal["code"], "invalid_input", "{refusal}");
            has(
                refusal["message"].as_str().unwrap_or_default(),
                "stale_claim",
                "federated MCP owner stale phase check",
            );
        }

        // Missing or unknown destination refuses before mutation.
        let missing_bravo_ws = format!("{}/ws_missing000001", routed.bravo.machine_id);
        for (args, expected_code, must_not_dial) in [
            (
                cmd!(
                    "task recover-claim {stale_claim} --host nowhere --workspace bravo-ws \
                     --phase running --status backlog --request bad-1 --json --reason",
                    reason
                ),
                "unknown_host",
                true,
            ),
            (
                cmd!(
                    "task recover-claim {stale_claim} --host bravo --workspace no-such-ws \
                     --phase running --status backlog --request bad-2 --json --reason",
                    reason
                ),
                "stale_route",
                false,
            ),
            (
                cmd!(
                    "task recover-claim {stale_claim} --host bravo \
                     --phase running --status backlog --request bad-3 --json --reason",
                    reason
                ),
                "invalid_input",
                true,
            ),
            (
                cmd!(
                    "task recover-claim {stale_claim} --workspace hm_unknown000001/ws_unknown000001 \
                     --phase running --status backlog --request bad-4 --json --reason",
                    reason
                ),
                "unknown_selector",
                true,
            ),
            (
                cmd!(
                    "task recover-claim {stale_claim} --workspace {missing_bravo_ws} \
                     --phase running --status backlog --request bad-5 --json --reason",
                    reason
                ),
                "stale_route",
                false,
            ),
        ] {
            routed.take_remote_argv();
            let (code, message) = routed.refused_with(&args, OPERATOR);
            assert_eq!(code, expected_code, "{args:?}: {message}");
            if must_not_dial {
                routed.assert_nothing_dialed(&format!("{args:?} must refuse without dialing"));
            }
        }

        // Existing owner operator admission still rejects non-operators.
        let denied = ["capability_denied", "capability_refused"];
        for (args, env) in [
            (
                cmd!(
                    "task recover-claim {stale_claim} --host bravo --workspace bravo-ws \
                     --phase running --status backlog --request nonop-1 --json --reason",
                    reason
                ),
                &[][..],
            ),
            (
                cmd!(
                    "task recover-claim {stale_claim} --workspace {selector} \
                     --phase running --status backlog --request nonop-2 --json --reason",
                    reason
                ),
                OPERATOR_AGENT,
            ),
        ] {
            routed.take_remote_argv();
            let (code, message) = routed.refused_with(&args, env);
            assert!(
                denied.contains(&code.as_str()),
                "non-operator refused: {code}: {message}"
            );
            let dialed = routed.take_remote_argv();
            assert!(
                !dialed.is_empty() && dialed.iter().all(|line| !line.contains("--operator")),
                "non-operator must never dial with --operator: {dialed:?}"
            );
        }

        // None of the stale, unknown-destination, or non-operator refusals
        // mutated bravo's live claim or task.
        assert_eq!(
            claim_phase_in(&routed.remote_runtime, stale_claim),
            ExecutionClaimPhase::Running
        );
        assert_eq!(
            task::get_task(routed.remote_runtime.stored(), remote_id)
                .unwrap()
                .status,
            TaskStatus::InProgress
        );
        assert_eq!(
            history_len(&routed.remote_runtime, remote_id),
            owner_history_before
        );
        assert_eq!(
            coordination_row_count(&routed.remote_runtime),
            owner_rows_before
        );

        // HTTP dashboard enforces the same stale observed phase check and
        // preserves its `{ok, result}` envelope on success and replay.
        let local_ws_id = routed
            .local_runtime
            .base()
            .workspace_id()
            .expect("local workspace id");
        let dashboard = Dashboard::start(&routed.fleet, true);
        let uri = format!("/api/distributed/claims/{http_claim}/recover?workspace={local_ws_id}");
        let local_history_before = history_len(&routed.local_runtime, local_id);
        let local_rows_before = coordination_row_count(&routed.local_runtime);

        let (stale_status, stale_body) = dashboard.send(
            "POST",
            &uri,
            Some(json!({
                "expected_phase": "claimed",
                "status": "backlog",
                "reason": reason,
                "request_id": "http-stale-1",
            })),
        );
        assert_eq!(stale_status, 409, "HTTP stale phase: {stale_body}");
        assert_eq!(stale_body["code"], "stale_claim", "{stale_body}");
        assert_eq!(
            claim_phase_in(&routed.local_runtime, http_claim),
            ExecutionClaimPhase::Running
        );

        let live_body = json!({
            "expected_phase": "running",
            "status": "backlog",
            "reason": reason,
            "request_id": "http-live-1",
        });
        let (ok_status, ok_body) = dashboard.send("POST", &uri, Some(live_body.clone()));
        assert_eq!(ok_status, 200, "HTTP live recovery: {ok_body}");
        assert_eq!(
            ok_body,
            json!({
                "ok": true,
                "result": {
                    "claim_id": http_claim,
                    "phase": "revoked",
                    "task_status": "backlog",
                }
            })
        );
        assert_eq!(
            claim_phase_in(&routed.local_runtime, http_claim),
            ExecutionClaimPhase::Revoked
        );
        assert_eq!(
            task::get_task(routed.local_runtime.stored(), local_id)
                .unwrap()
                .status,
            TaskStatus::Backlog
        );
        assert_eq!(
            history_len(&routed.local_runtime, local_id),
            local_history_before + 1
        );
        assert_eq!(
            coordination_row_count(&routed.local_runtime),
            local_rows_before + 1
        );

        let (replay_status, replay_body) = dashboard.send("POST", &uri, Some(live_body));
        assert_eq!(replay_status, 200, "HTTP replay: {replay_body}");
        assert_eq!(replay_body, ok_body, "HTTP replay reply must be identical");
        assert_eq!(
            history_len(&routed.local_runtime, local_id),
            local_history_before + 1
        );
        assert_eq!(
            coordination_row_count(&routed.local_runtime),
            local_rows_before + 1
        );
    }
}
