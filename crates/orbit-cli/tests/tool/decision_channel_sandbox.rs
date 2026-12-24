//! A confined decision-channel plugin runs its digest and submit callbacks
//! end to end under the real plugin sandbox (design
//! `docs/design/human-decision-channel/2_design.md` §3.2–§3.3).
//!
//! The channel store holds every channel's token key, so every plugin child is
//! denied it, and before the host route a sandboxed backend's two callbacks
//! were refused as not visible. Everything here runs the built `orbit`: the
//! operator calls an installed plugin tool, the default-sandboxed backend runs
//! the nested `orbit tool run orbit.decision.*` itself, and the host that
//! spawned it answers the call.
#![cfg(target_os = "linux")]

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use orbit_core::app::task::{self, DecisionSubmitCaller, DecisionSubmitParams};
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::test_support::EngineHost;
use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{
    DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest, PluginApply,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tempfile::TempDir;

use crate::confined_answer::defer_confined_answer;
use crate::git_repo;

const CHILD_TIMEOUT: Duration = Duration::from_secs(120);

const CHANNEL: &str = "approvals";

const SENDER: &str = "alex@example.com";

/// Runs the callback its tool name selects and leaves the nested `orbit`'s
/// exit status, stdout and stderr in its own state directory; `probe` reports
/// whether the channel store is readable from inside the sandbox.
const BACKEND: &str = r#"#!/bin/sh
cat >/dev/null
st="$ORBIT_PLUGIN_STATE"
case "$ORBIT_TOOL_NAME" in
  *.digest) orbit tool run orbit.decision.digest --input "{\"channel\":\"approvals\"}" >"$st/out" 2>"$st/err"; echo $? >"$st/status" ;;
  *.submit) orbit tool run orbit.decision.submit --input-file "$st/submit.json" >"$st/out" 2>"$st/err"; echo $? >"$st/status" ;;
  *.probe)
    seen=readable
    cat "$HOME/.orbit/state/decision-channels/channels.json" >/dev/null 2>&1 || seen=denied
    ls "$HOME/.orbit/state/decision-channels" >/dev/null 2>&1 && seen="$seen,listed"
    echo "$seen" >"$st/status" ;;
esac
printf '{"ok":true,"output":{}}\n'
"#;

struct Host {
    _temp: TempDir,
    root: PathBuf,
    home: PathBuf,
    work: PathBuf,
}

impl Host {
    fn new() -> Self {
        let temp = tempfile::tempdir_in(test_env::canonical_temp_dir()).expect("tempdir");
        let root = temp.path().to_path_buf();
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
            "decision-sandbox",
            "--task-prefix",
            "TST",
        ]);
        host.ok(&["workspace", "init", "--name", "decision-sandbox"]);
        host.ok(&["config", "set", "decision_channel.enabled", "true"]);
        host
    }

    /// `orbit` pinned to this host with no inherited authority. The built
    /// binary's directory leads `PATH`, which the backend inherits, so the
    /// confined child can execute the same `orbit`.
    fn orbit(&self, env: &[(&str, &str)]) -> assert_cmd::Command {
        let bin_dir = Path::new(env!("CARGO_BIN_EXE_orbit"))
            .parent()
            .expect("binary directory");
        let mut command = cargo_bin_cmd!("orbit");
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
            .timeout(CHILD_TIMEOUT);
        for (name, value) in env {
            command.env(name, value);
        }
        command
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.orbit(env).args(args).output().expect("run orbit")
    }

    fn ok(&self, args: &[&str]) -> Output {
        let output = self.run(args, &[]);
        assert!(output.status.success(), "orbit {args:?}: {}", text(&output));
        output
    }

    fn state(&self, namespace: &str) -> PathBuf {
        self.home.join(".orbit/state/plugins").join(namespace)
    }

    /// A default-sandboxed plugin granted both decision callbacks and its
    /// own state for the callback's output.
    fn add_plugin(&self, namespace: &str) {
        let tree = self
            .root
            .join("sources")
            .join(namespace)
            .join(".orbit-plugin");
        std::fs::create_dir_all(tree.join("bin")).expect("plugin tree");
        let backend = tree.join("bin/backend.sh");
        std::fs::write(&backend, BACKEND).expect("backend");
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
            .expect("chmod backend");
        std::fs::write(
            tree.join("plugin.yaml"),
            format!(
                "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {namespace}\n  version: 0.1.0\n  \
                 description: Decision channel transport fixture.\nspec:\n  permissions:\n    \
                 orbit_tools: [orbit.decision.digest, orbit.decision.submit]\n    fs:\n      \
                 write: [\"{{{{plugin_state}}}}\"]\n  secrets:\n    - name: channel_key\n      \
                 description: Decision-channel token key managed by Orbit.\n      rotatable: true\n  \
                 backend:\n    type: exec\n    command: bin/backend.sh\n  tools:\n    - name: digest\n      \
                 description: Run the digest.\n      execution_kind: mutating\n      mcp_scope: workspace\n    \
                 - name: submit\n      description: Submit an answer.\n      execution_kind: mutating\n      \
                 mcp_scope: workspace\n    - name: probe\n      description: Probe the channel store.\n      \
                 execution_kind: read_only\n      mcp_scope: workspace\n"
            ),
        )
        .expect("manifest");
        let source = tree
            .parent()
            .expect("source")
            .to_str()
            .expect("utf8 source");
        self.ok(&[
            "plugin",
            "add",
            source,
            "--enable",
            "--grant",
            "orbit_tools,fs",
        ]);
    }

    /// Call `<namespace>.<verb>` as the operator and read what its backend's
    /// nested callback left behind.
    fn callback(&self, namespace: &str, verb: &str) -> Callback {
        let state = self.state(namespace);
        for file in ["status", "out", "err"] {
            let _ = std::fs::remove_file(state.join(file));
        }
        let tool = format!("{namespace}.{verb}");
        let output = self.run(
            &["tool", "run", &tool, "--input", "{}"],
            &[("ORBIT_OPERATOR", "1")],
        );
        assert!(output.status.success(), "{tool}: {}", text(&output));
        let read = |file: &str| std::fs::read_to_string(state.join(file)).unwrap_or_default();
        Callback {
            status: read("status").trim().to_string(),
            stdout: read("out"),
            stderr: read("err"),
        }
    }

    fn task_status(&self, id: &str) -> String {
        let shown: Value = serde_json::from_slice(&self.ok(&["task", "show", id, "--json"]).stdout)
            .expect("task show JSON");
        shown["status"].as_str().expect("status").to_string()
    }
}

/// What one nested callback left behind.
struct Callback {
    status: String,
    stdout: String,
    stderr: String,
}

type ThreadOutcome<T> = Option<std::thread::Result<T>>;

struct ParkedOutcome<T> {
    release: io::Result<()>,
    submit: ThreadOutcome<T>,
    other: ThreadOutcome<()>,
    replay: ThreadOutcome<()>,
    ready: ThreadOutcome<()>,
}

/// Panic-safe owner for a parked plugin-apply handshake.
///
/// Unwinding out of a checkpoint after readiness arrives would otherwise drop
/// the join handles and temporary host while the backend waits on `release`.
/// Releasing the FIFO first and joining every spawned worker on drop ensures
/// the backend is terminated and reaped before the original diagnostic unwinds.
struct ParkedBackend<T> {
    cleaned: bool,
    other_thread: Option<std::thread::JoinHandle<()>>,
    ready_path: PathBuf,
    ready_thread: Option<std::thread::JoinHandle<()>>,
    release_path: PathBuf,
    release_timeout: Duration,
    released: bool,
    replay_thread: Option<std::thread::JoinHandle<()>>,
    submit_thread: Option<std::thread::JoinHandle<T>>,
}

impl<T> ParkedBackend<T> {
    fn create(ready_path: PathBuf, release_path: PathBuf, release_timeout: Duration) -> Self {
        let _ = std::fs::remove_file(&ready_path);
        let _ = std::fs::remove_file(&release_path);
        test_env::create_fixture_fifo(&ready_path).expect("ready FIFO");
        if let Err(error) = test_env::create_fixture_fifo(&release_path) {
            let _ = std::fs::remove_file(&ready_path);
            panic!("release FIFO: {error}");
        }
        Self {
            cleaned: false,
            other_thread: None,
            ready_path,
            ready_thread: None,
            release_path,
            release_timeout,
            released: false,
            replay_thread: None,
            submit_thread: None,
        }
    }

    fn release_and_join(&mut self, always_release: bool) -> ParkedOutcome<T> {
        let submit_running = self
            .submit_thread
            .as_ref()
            .is_some_and(|handle| !handle.is_finished());
        let release = if !self.released && (always_release || submit_running) {
            self.released = true;
            test_env::release_fixture_fifo(
                &self.release_path,
                Instant::now() + self.release_timeout,
            )
        } else {
            Ok(())
        };
        let submit = self.submit_thread.take().map(std::thread::JoinHandle::join);
        let other = self.other_thread.take().map(std::thread::JoinHandle::join);
        let replay = self.replay_thread.take().map(std::thread::JoinHandle::join);
        let ready = self.ready_thread.take().map(std::thread::JoinHandle::join);
        if !self.cleaned {
            self.cleaned = true;
            let _ = std::fs::remove_file(&self.ready_path);
            let _ = std::fs::remove_file(&self.release_path);
        }
        ParkedOutcome {
            release,
            submit,
            other,
            replay,
            ready,
        }
    }
}

impl<T> Drop for ParkedBackend<T> {
    fn drop(&mut self) {
        let _ = self.release_and_join(false);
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

/// The documented token contract: the first 26 characters of unpadded
/// Base32 of `HMAC-SHA256(key, request_id|task_id|epoch|expires_at)`.
fn channel_token(key_hex: &str, epoch: u64, request: &Value) -> String {
    let key: Vec<u8> = (0..key_hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&key_hex[at..at + 2], 16).expect("hex key"))
        .collect();
    let expires =
        chrono::DateTime::parse_from_rfc3339(request["expires_at"].as_str().expect("expires_at"))
            .expect("RFC 3339 expiry")
            .timestamp();
    let message = format!(
        "{}|{}|{epoch}|{expires}",
        request["id"].as_str().expect("id"),
        request["task_id"].as_str().expect("task_id")
    );
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(&key));
    } else {
        block[..key.len()].copy_from_slice(&key);
    }
    let pad = |byte: u8| block.iter().map(|k| k ^ byte).collect::<Vec<u8>>();
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(message.as_bytes())
        .finalize();
    let mac = Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize();
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let (mut buffer, mut bits) = (0u32, 0u32);
    for byte in mac {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
    }
    out.truncate(26);
    out
}

/// The bound plugin, confined by the default plugin sandbox, raises the
/// approval digest and submits a human's answer through its own callbacks,
/// and its child still cannot read the channel store. An unbound plugin and
/// an agent are refused with the existing codes and apply nothing.
#[test]
fn a_confined_bound_plugin_runs_the_digest_and_submission_end_to_end() {
    let probe = orbit_exec::probe_landlock();
    if !probe.available {
        // Reported as the orbit-exec Landlock suite does, never as a pass of
        // the native boundary.
        #[allow(clippy::print_stdout)]
        {
            println!("skipping the native Landlock run: {}", probe.detail);
        }
        return;
    }
    let host = Host::new();
    host.add_plugin(CHANNEL);
    host.add_plugin("bystander");
    host.ok(&[
        "decision",
        "channel",
        "register",
        CHANNEL,
        "--human",
        "Alex Rivera",
        "--plugin",
        CHANNEL,
        "--allow-sender",
        SENDER,
    ]);
    let added: Value = serde_json::from_slice(
        &host
            .ok(&[
                "task",
                "add",
                "--title",
                "Proposed work",
                "--description",
                "Held for a human.",
                "--status",
                "proposed",
                "--complexity",
                "low",
                "--acceptance-criteria",
                "[\"done\"]",
                "--json",
            ])
            .stdout,
    )
    .expect("task add JSON");
    let task = added["id"].as_str().expect("task id").to_string();

    for namespace in [CHANNEL, "bystander"] {
        assert_eq!(
            host.callback(namespace, "probe").status,
            "denied",
            "{namespace}: the confined child neither reads nor lists the channel store"
        );
    }

    let digest = host.callback(CHANNEL, "digest");
    assert_eq!(
        digest.status, "0",
        "digest: {}{}",
        digest.stdout, digest.stderr
    );
    let digest: Value = serde_json::from_str(&digest.stdout).expect("digest JSON");
    let request = digest["raised"]
        .as_array()
        .and_then(|raised| {
            raised
                .iter()
                .find(|request| request["task_id"] == task.as_str())
        })
        .unwrap_or_else(|| panic!("the digest raised the task's approval request: {digest}"))
        .clone();

    let store: Value = serde_json::from_slice(
        &std::fs::read(
            host.home
                .join(".orbit/state/decision-channels/channels.json"),
        )
        .expect("channel store"),
    )
    .expect("channel store JSON");
    let registration = &store["channels"][CHANNEL];
    let token = channel_token(
        registration["key_hex"].as_str().expect("key"),
        registration["epoch"].as_u64().expect("epoch"),
        &request,
    );
    let submission = json!({
        "channel": CHANNEL,
        "id": request["id"],
        "answer": "reject",
        "token": token,
        "note": "Not this quarter.",
        "sender": SENDER,
        "auth_results": "mx.example.com; dkim=pass header.d=example.com; spf=pass",
    });
    for namespace in [CHANNEL, "bystander"] {
        std::fs::write(
            host.state(namespace).join("submit.json"),
            submission.to_string(),
        )
        .expect("submission input");
    }

    // A plugin the channel is not bound to: refused on both callbacks.
    for verb in ["digest", "submit"] {
        let refused = host.callback("bystander", verb);
        assert_ne!(refused.status, "0", "bystander {verb} must be refused");
        assert!(
            refused
                .stderr
                .contains("\"code\":\"channel_not_registered\""),
            "bystander {verb}: {}{}",
            refused.stdout,
            refused.stderr
        );
    }
    // An agent presenting the same valid token outside any callback session.
    let agent = host.run(
        &[
            "tool",
            "run",
            "orbit.decision.submit",
            "--input",
            &submission.to_string(),
        ],
        &[("ORBIT_AGENT_NAME", "claude")],
    );
    assert!(!agent.status.success(), "the agent must be refused");
    assert!(
        text(&agent).contains("\"code\":\"capability_denied\""),
        "{}",
        text(&agent)
    );
    assert_eq!(
        host.task_status(&task),
        "proposed",
        "nothing was applied yet"
    );

    if defer_confined_answer(
        "decision_channel_sandbox::a_confined_bound_plugin_runs_the_digest_and_submission_end_to_end",
    ) {
        return;
    }
    let submitted = host.callback(CHANNEL, "submit");
    assert_eq!(
        submitted.status, "0",
        "submit: {}{}",
        submitted.stdout, submitted.stderr
    );
    let answered: Value = serde_json::from_str(&submitted.stdout).expect("submit JSON");
    assert_eq!(answered["state"], "answered", "{answered}");
    assert_eq!(host.task_status(&task), "rejected");

    let replayed = host.callback(CHANNEL, "submit");
    assert!(
        replayed.stderr.contains("\"code\":\"token_consumed\""),
        "the token is single-use across the route: {}{}",
        replayed.stdout,
        replayed.stderr
    );
}

/// Read one readiness line, or time out when no writer publishes one.
///
/// On Linux, `O_RDWR` admits this worker without a peer. A blocking
/// `read_to_string` does not: after `test_env::release_fixture_fifo` returns
/// the no-reader timeout, nothing is left to open the write end, and the join
/// never reaches the fixture diagnostic. The same descriptor is the write
/// side, so a missing backend is `WouldBlock` until `deadline` rather than an
/// immediate empty read.
fn read_readiness_line(path: &Path, deadline: Instant) -> io::Result<String> {
    if Instant::now() >= deadline {
        return Err(readiness_timeout());
    }
    let mut fifo = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 64];
    loop {
        match fifo.read(&mut tmp) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "readiness FIFO closed before a line",
                ));
            }
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(end) = buf.iter().position(|byte| *byte == b'\n') {
                    return std::str::from_utf8(&buf[..=end])
                        .map(str::to_owned)
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
                }
                if buf.len() >= tmp.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "readiness FIFO line exceeded 64 bytes",
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_for_readiness(&fifo, deadline)?;
            }
            Err(error) => return Err(error),
        }
    }
}

fn wait_for_readiness(fifo: &std::fs::File, deadline: Instant) -> io::Result<()> {
    let mut pollfd = libc::pollfd {
        fd: fifo.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(readiness_timeout());
        }
        let timeout_ms = i32::try_from(remaining.as_millis())
            .unwrap_or(i32::MAX)
            .max(1);
        // SAFETY: one live pollfd for the FIFO this worker owns; poll keeps no pointer.
        let rc = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
        if rc < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if rc == 0 || Instant::now() >= deadline {
            return Err(readiness_timeout());
        }
        return Ok(());
    }
}

fn readiness_timeout() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "readiness FIFO had no line before the deadline",
    )
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        String::new()
    }
}

/// Answering a seeded plugin request applies it in two phases: the answer is
/// recorded durably first with `apply_state: pending`, then the confined
/// plugin's apply tool runs once with the pinned input plus the reserved
/// `decision` object, and the plugin's own error code is kept verbatim when
/// it fails. A revoked apply tool refuses `plugin_unavailable` and leaves the
/// request open, and an answered request refuses a second answer.
#[test]
fn an_answered_plugin_request_runs_its_apply_tool_once() {
    if crate::isolated_test::run_in_child(
        "decision_channel_sandbox::an_answered_plugin_request_runs_its_apply_tool_once",
    ) {
        return;
    }

    let probe = orbit_exec::probe_landlock();
    if !probe.available {
        #[expect(
            clippy::print_stdout,
            reason = "the skip notice is reported in test output instead of passing silently"
        )]
        {
            println!("skipping the native Landlock run: {}", probe.detail);
        }
        return;
    }
    let host = Host::new();
    let source = host.root.join("sources/settler/.orbit-plugin");
    std::fs::create_dir_all(source.join("bin")).expect("plugin source");
    let backend = source.join("bin/backend.sh");
    std::fs::write(
        &backend,
        r#"#!/bin/sh
st="$ORBIT_PLUGIN_STATE"
cat >>"$st/applied"
printf '\n' >>"$st/applied"
if [ -p "$st/ready" ]; then
  printf 'ready\n' >"$st/ready"
  if [ -e "$st/exit-after-ready" ]; then exit 1; fi
  read -r release <"$st/release"
  printf '{"ok":true,"output":{"summary":"settled result-1"}}\n'
elif [ -e "$st/slow" ]; then
  sleep 10
elif [ -e "$st/fail" ]; then
  printf '{"ok":false,"error":{"code":"stale_revision","message":"the result moved on"}}\n'
else
  printf '{"ok":true,"output":{"summary":"settled result-1"}}\n'
fi
"#,
    )
    .expect("plugin backend");
    std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
        .expect("chmod backend");
    std::fs::write(
        source.join("plugin.yaml"),
        "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: settler\n  version: 0.1.0\n  description: Plugin decision apply fixture.\nspec:\n  permissions:\n    fs:\n      read: [\"{{plugin_state}}\"]\n      write: [\"{{plugin_state}}\"]\n  backend:\n    type: exec\n    command: bin/backend.sh\n    timeout_ms: 5000\n  tools:\n    - name: apply\n      description: Fixture apply tool.\n      execution_kind: mutating\n      agent_callable: false\n      mcp_scope: none\n",
    )
    .expect("plugin manifest");
    host.ok(&[
        "plugin",
        "add",
        source.to_str().expect("utf8 plugin source"),
        "--enable",
        "--grant",
        "fs",
    ]);
    let plugin_info: Value = serde_json::from_slice(
        &host
            .ok(&["plugin", "show", "settler", "--format", "json"])
            .stdout,
    )
    .expect("plugin show JSON");
    let manifest_digest = plugin_info["manifest_digest"]
        .as_str()
        .expect("manifest digest")
        .to_string();
    host.ok(&["decision", "apply-tool", "allow", "settler.apply"]);
    let added: Value = serde_json::from_slice(
        &host
            .ok(&[
                "task",
                "add",
                "--title",
                "Settle a plugin result",
                "--description",
                "A plugin decision applies through its tool.",
                "--complexity",
                "low",
                "--acceptance-criteria",
                "[\"result is settled\"]",
                "--json",
            ])
            .stdout,
    )
    .expect("task JSON");
    let task_id = added["id"].as_str().expect("task id").to_string();
    let state = host.state("settler");
    std::fs::create_dir_all(&state).expect("plugin state");
    let workspace: Value =
        serde_json::from_slice(&host.ok(&["workspace", "show", "--format", "json"]).stdout)
            .expect("workspace JSON");
    let orbit_root = PathBuf::from(workspace["orbit_root"].as_str().expect("orbit root"));
    let runtime = {
        let _authority = test_env::unset(test_env::INHERITED_AUTHORITY_ENV.iter().copied());
        orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&host.home.join(".orbit"), &orbit_root)
                .expect("runtime"),
            ActorIdentity::human("fixture-operator"),
        )
    };
    let seed = |subject: &str| -> String {
        let request = DecisionRequest::new(
            task_id.clone(),
            DecisionGate::PluginRequest,
            vec![
                DecisionAnswer::plain("accept", "Accept", "Settle the result."),
                DecisionAnswer::plain("reject", "Reject", "Discard the result."),
            ],
            DecisionBinding::PluginObject {
                plugin: "settler".into(),
                subject: subject.into(),
                revision: "rev-1".into(),
                manifest_digest: manifest_digest.clone(),
            },
            "settler".into(),
            chrono::Utc::now(),
        )
        .with_plugin_apply(PluginApply {
            plugin: "settler".into(),
            subject: subject.into(),
            tool: "settler.apply".into(),
            manifest_digest: manifest_digest.clone(),
            input: json!({"result": subject}),
            revision: "rev-1".into(),
            requested_by: Some("settler".into()),
        });
        let id = request.id.clone();
        EngineHost::new(&runtime)
            .apply_task_automation_update(
                &task_id,
                TaskAutomationUpdate {
                    append_history: vec![request.history_entry("settler")],
                    ..Default::default()
                },
            )
            .expect("seed plugin request");
        id
    };
    let answer = |id: &str| {
        host.run(
            &["decision", "answer", id, "accept", "--json"],
            &[("ORBIT_OPERATOR", "1")],
        )
    };
    let applied_calls = || {
        std::fs::read_to_string(state.join("applied"))
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).expect("apply envelope"))
            .collect::<Vec<_>>()
    };

    let first = seed("result-1");
    // A revoked apply tool refuses before anything is written.
    host.ok(&["decision", "apply-tool", "revoke", "settler.apply"]);
    if defer_confined_answer(
        "decision_channel_sandbox::an_answered_plugin_request_runs_its_apply_tool_once",
    ) {
        return;
    }
    let refused = answer(&first);
    assert!(!refused.status.success(), "{}", text(&refused));
    let refusal: Value = serde_json::from_slice(&refused.stderr).expect("refusal JSON");
    assert_eq!(refusal["code"], "plugin_unavailable", "{refusal}");
    let shown: Value =
        serde_json::from_slice(&host.ok(&["decision", "show", &first, "--json"]).stdout)
            .expect("show JSON");
    assert_eq!(shown["state"], "open", "{shown}");
    assert!(applied_calls().is_empty(), "a refused answer runs nothing");

    host.ok(&["decision", "apply-tool", "allow", "settler.apply"]);
    // Park the real apply backend after its answer commits. A FIFO handshake
    // makes the interleaving independent of scheduler timing.
    task::register_decision_channel(
        runtime.base(),
        "channel-a",
        "fixture-operator",
        "settler",
        vec![],
    )
    .unwrap();
    task::register_decision_channel(
        runtime.base(),
        "channel-b",
        "fixture-operator",
        "settler",
        vec![],
    )
    .unwrap();
    let token = task::mint_decision_token(&runtime, "channel-a", &first).unwrap();
    let params = DecisionSubmitParams {
        channel: "channel-a".into(),
        request_id: first.clone(),
        answer_id: "accept".into(),
        note: None,
        token,
        sender: None,
        auth_results: None,
        raw_message: None,
        caller: DecisionSubmitCaller::Operator,
    };
    let ready = state.join("ready");
    let release = state.join("release");
    let mut parked = ParkedBackend::create(ready.clone(), release.clone(), Duration::from_secs(1));
    let readiness_deadline = Instant::now() + Duration::from_secs(25);
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
    let ready_reader = ready.clone();
    parked.ready_thread = Some(std::thread::spawn(move || {
        if let Ok(line) = read_readiness_line(&ready_reader, readiness_deadline) {
            let _ = ready_tx.send(line);
        }
    }));
    let submit_runtime = runtime.clone();
    let submit_params = params.clone();
    parked.submit_thread = Some(std::thread::spawn(move || {
        task::submit_decision_via_channel(&submit_runtime, submit_params)
    }));
    let reached = ready_rx.recv_timeout(Duration::from_secs(25)).is_ok();
    if !reached {
        // Release the backend if it reached the gate after the wait, then reap
        // both workers before surfacing the diagnostic.
        let outcome = parked.release_and_join(false);
        outcome.ready.expect("ready thread").expect("ready thread");
        let result = outcome
            .submit
            .expect("submit thread")
            .expect("submit thread");
        panic!("backend did not reach the checkpoint: {result:?}");
    }
    // While the backend is parked, the answer is already durable to a fresh
    // process and neither the task lock nor the channel store lock is held.
    let durable_before_release: Value =
        serde_json::from_slice(&host.ok(&["decision", "show", &first, "--json"]).stdout)
            .expect("show JSON while apply is parked");
    assert_eq!(
        durable_before_release["state"], "answered",
        "{durable_before_release}"
    );
    assert_eq!(
        durable_before_release["apply_state"], "pending",
        "{durable_before_release}"
    );
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
    let other_runtime = runtime.clone();
    parked.other_thread = Some(std::thread::spawn(move || {
        let result = task::revoke_decision_channel(other_runtime.base(), "channel-b");
        let _ = done_tx.send(result);
    }));
    let (replay_tx, replay_rx) = std::sync::mpsc::sync_channel(1);
    let replay_runtime = runtime.clone();
    parked.replay_thread = Some(std::thread::spawn(move || {
        let _ = replay_tx.send(task::submit_decision_via_channel(&replay_runtime, params));
    }));
    let other_before_release = done_rx.recv_timeout(Duration::from_secs(20));
    let replay_before_release = replay_rx.recv_timeout(Duration::from_secs(20));
    let outcome = parked.release_and_join(true);
    let answered = outcome
        .submit
        .expect("submit thread")
        .expect("submit thread");
    outcome
        .other
        .expect("other channel thread")
        .expect("other channel thread");
    outcome
        .replay
        .expect("replay thread")
        .expect("replay thread");
    outcome.ready.expect("ready thread").expect("ready thread");
    outcome.release.expect("release backend before deadline");
    let answered = answered.expect("channel answer");
    assert!(
        other_before_release
            .expect("other channel waited for backend")
            .is_ok()
    );
    let error = replay_before_release
        .expect("replay waited for backend")
        .expect_err("replay must be refused");
    assert_eq!(error.wire_code(), "token_consumed");
    let answered = serde_json::to_value(answered).expect("answer JSON");
    assert_eq!(answered["state"], "answered", "{answered}");
    let apply = &answered["resolution"]["apply"];
    assert_eq!(apply["state"], "applied", "{answered}");
    assert_eq!(apply["summary"], "settled result-1", "{answered}");
    let calls = applied_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let input = &calls[0]["input"];
    assert_eq!(input["result"], "result-1", "{input}");
    assert_eq!(input["decision"]["request_id"], first.as_str(), "{input}");
    assert_eq!(input["decision"]["answer"], "accept", "{input}");
    assert_eq!(input["decision"]["revision"], "rev-1", "{input}");
    let shown: Value =
        serde_json::from_slice(&host.ok(&["decision", "show", &first, "--json"]).stdout)
            .expect("show JSON");
    assert_eq!(shown["apply_state"], "applied", "{shown}");
    // The apply call's audit row carries the decision it applies and the
    // plugin's provenance, never the human as the plugin's writer.
    let audited: Value = serde_json::from_slice(
        &host
            .ok(&["audit", "list", "--tool", "settler.apply", "--json"])
            .stdout,
    )
    .expect("audit JSON");
    let rows = audited
        .as_array()
        .or_else(|| audited["events"].as_array())
        .cloned()
        .unwrap_or_default();
    let row = rows
        .iter()
        .find(|row| row["decision"]["request_id"] == first.as_str())
        .unwrap_or_else(|| panic!("no audit row carries the decision: {audited}"));
    assert!(
        row["decision"]["via"]
            .as_str()
            .unwrap()
            .starts_with("decision-channel channel-a"),
        "{row}"
    );
    assert_eq!(row["plugin"]["name"], "settler", "{row}");

    // The answer is final: a second answer is refused and runs nothing.
    let again = answer(&first);
    assert!(!again.status.success(), "{}", text(&again));
    let refusal: Value = serde_json::from_slice(&again.stderr).expect("refusal JSON");
    assert_eq!(refusal["code"], "request_superseded", "{refusal}");
    assert_eq!(applied_calls().len(), 1);

    // A failed apply keeps the plugin's own code; the answer stands.
    let second = seed("result-2");
    // Neither precedent nor automation answers a plugin request.
    {
        let _authority = test_env::unset(test_env::INHERITED_AUTHORITY_ENV.iter().copied());
        for writer in ["precedent", "system", "claude"] {
            let refused = task::answer_decision_request_as_human(
                &runtime,
                &second,
                "accept",
                None,
                writer.into(),
                None,
            )
            .expect_err(writer);
            assert!(
                refused.to_string().contains("caller_not_allowed")
                    || refused.wire_code() == "caller_not_allowed",
                "{writer}: {refused}"
            );
        }
    }
    assert_eq!(applied_calls().len(), 1, "a refused writer runs nothing");
    std::fs::write(state.join("fail"), "").expect("fail flag");
    let failed = answer(&second);
    assert!(failed.status.success(), "{}", text(&failed));
    let failed: Value = serde_json::from_slice(&failed.stdout).expect("answer JSON");
    assert_eq!(failed["state"], "answered", "{failed}");
    assert_eq!(failed["resolution"]["apply"]["state"], "failed", "{failed}");
    assert_eq!(
        failed["resolution"]["apply"]["code"], "stale_revision",
        "{failed}"
    );
    let shown: Value =
        serde_json::from_slice(&host.ok(&["decision", "show", &second, "--json"]).stdout)
            .expect("show JSON");
    assert_eq!(shown["apply_state"], "failed", "{shown}");
    assert_eq!(shown["apply_code"], "stale_revision", "{shown}");
    assert_eq!(applied_calls().len(), 2);

    // A timed-out call records an `unknown` outcome: it reads `unknown` in
    // the answer and in every later read, and nothing retries it.
    let third = seed("result-3");
    std::fs::write(state.join("slow"), "").expect("slow flag");
    let timed_out = answer(&third);
    assert!(timed_out.status.success(), "{}", text(&timed_out));
    let timed_out: Value = serde_json::from_slice(&timed_out.stdout).expect("answer JSON");
    assert_eq!(timed_out["state"], "answered", "{timed_out}");
    assert_eq!(
        timed_out["resolution"]["apply"]["state"], "unknown",
        "{timed_out}"
    );
    let shown: Value =
        serde_json::from_slice(&host.ok(&["decision", "show", &third, "--json"]).stdout)
            .expect("show JSON");
    assert_eq!(shown["apply_state"], "unknown", "{shown}");
    assert_eq!(applied_calls().len(), 3, "a timed-out apply never retries");

    // Force the reader to disappear after its readiness signal, before the
    // release attempt. The same bounded release used above must diagnose it.
    std::fs::remove_file(state.join("slow")).unwrap();
    let fourth = seed("result-4");
    std::fs::write(state.join("exit-after-ready"), "").unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&ready)
            .arg(&release)
            .status()
            .unwrap()
            .success()
    );
    let readiness_deadline = Instant::now() + Duration::from_secs(25);
    let ready_reader = ready.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let ready_thread = std::thread::spawn(move || {
        if let Ok(line) = read_readiness_line(&ready_reader, readiness_deadline) {
            let _ = ready_tx.send(line);
        }
    });
    let token = task::mint_decision_token(&runtime, "channel-a", &fourth).unwrap();
    let submit_runtime = runtime.clone();
    let submit = std::thread::spawn(move || {
        task::submit_decision_via_channel(
            &submit_runtime,
            DecisionSubmitParams {
                channel: "channel-a".into(),
                request_id: fourth,
                answer_id: "accept".into(),
                note: None,
                token,
                sender: None,
                auth_results: None,
                raw_message: None,
                caller: DecisionSubmitCaller::Operator,
            },
        )
    });
    // The submit join shows the backend has exited before the release writer
    // opens. The readiness join reaps a reader that may open only after this
    // wait; that read is bounded, so a missing signal still reaches the
    // diagnostic below.
    let signal = ready_rx.recv_timeout(Duration::from_secs(25));
    let result = submit.join().expect("submit thread");
    ready_thread.join().expect("ready thread");
    let signal = signal.expect("backend readiness deadline");
    assert_eq!(signal, "ready\n");
    let deadline = Instant::now() + Duration::from_millis(100);
    let error = test_env::release_fixture_fifo(&release, deadline).expect_err("reader exited");
    assert_eq!(
        error.kind(),
        std::io::ErrorKind::TimedOut,
        "{error}; submit: {result:?}"
    );
    assert!(error.to_string().contains("no reader"), "{error}");

    // A fresh-process `decision show` failure while the real apply backend is
    // parked must release the backend and join both fixture workers before the
    // original diagnostic surfaces.
    std::fs::remove_file(state.join("exit-after-ready")).unwrap();
    let fifth = seed("result-5");
    let calls_before = applied_calls().len();
    let token = task::mint_decision_token(&runtime, "channel-a", &fifth).unwrap();
    let fifth_params = DecisionSubmitParams {
        channel: "channel-a".into(),
        request_id: fifth.clone(),
        answer_id: "accept".into(),
        note: None,
        token,
        sender: None,
        auth_results: None,
        raw_message: None,
        caller: DecisionSubmitCaller::Operator,
    };
    let ready_done = Arc::new(AtomicBool::new(false));
    let submit_done = Arc::new(AtomicBool::new(false));
    let injected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut parked =
            ParkedBackend::create(ready.clone(), release.clone(), Duration::from_secs(1));
        let readiness_deadline = Instant::now() + Duration::from_secs(25);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let ready_reader = ready.clone();
        let ready_done_flag = Arc::clone(&ready_done);
        parked.ready_thread = Some(std::thread::spawn(move || {
            if let Ok(line) = read_readiness_line(&ready_reader, readiness_deadline) {
                let _ = ready_tx.send(line);
            }
            ready_done_flag.store(true, Ordering::Release);
        }));
        let submit_runtime = runtime.clone();
        let submit_done_flag = Arc::clone(&submit_done);
        parked.submit_thread = Some(std::thread::spawn(move || {
            let result = task::submit_decision_via_channel(&submit_runtime, fifth_params);
            submit_done_flag.store(true, Ordering::Release);
            result
        }));
        assert!(
            ready_rx.recv_timeout(Duration::from_secs(25)).is_ok(),
            "backend did not reach the injected failure checkpoint"
        );
        assert!(
            !submit_done.load(Ordering::Acquire),
            "backend must still be parked before the injected failure"
        );
        let _ = host.ok(&["decision", "show", "dr-nonexistent-checkpoint", "--json"]);
    }));
    let payload = injected.expect_err("injected decision show failure must surface");
    let diagnostic = panic_message(payload.as_ref());
    assert!(
        diagnostic.contains("dr-nonexistent-checkpoint"),
        "expected original diagnostic, got: {diagnostic}"
    );
    assert!(
        submit_done.load(Ordering::Acquire),
        "submit worker was not joined before the checkpoint failure surfaced"
    );
    assert!(
        ready_done.load(Ordering::Acquire),
        "readiness worker was not joined before the checkpoint failure surfaced"
    );
    assert!(!ready.exists(), "ready FIFO was not removed on unwind");
    assert!(!release.exists(), "release FIFO was not removed on unwind");
    let shown: Value =
        serde_json::from_slice(&host.ok(&["decision", "show", &fifth, "--json"]).stdout)
            .expect("show JSON after unwind");
    assert_eq!(shown["state"], "answered", "{shown}");
    assert_eq!(shown["apply_state"], "applied", "{shown}");
    assert_eq!(applied_calls().len(), calls_before + 1);
}

/// A readiness reader admitted only after the no-reader release has returned
/// must still reach a diagnostic and be reaped.
///
/// The first half is the unrepaired order: cleanup returns the no-reader
/// timeout, then a blocking read has no writer and does not finish. The
/// second half admits the bounded reader on that same order.
#[test]
fn late_readiness_reader_is_reaped_after_cleanup_starts() {
    let root = TempDir::new().expect("temp dir");

    let blocked = root.path().join("blocked");
    test_env::create_fixture_fifo(&blocked).expect("blocked FIFO");
    let (start_tx, start_rx) = std::sync::mpsc::sync_channel(0);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let blocked_reader = blocked.clone();
    let blocked_worker = std::thread::spawn(move || {
        start_rx.recv().expect("admit blocked reader");
        let _ = entered_tx.send(());
        let result = std::fs::read_to_string(&blocked_reader);
        let _ = done_tx.send(result);
    });
    let release =
        test_env::release_fixture_fifo(&blocked, Instant::now() + Duration::from_millis(200))
            .expect_err("no reader is admitted during cleanup");
    assert_eq!(release.kind(), io::ErrorKind::TimedOut, "{release}");
    assert!(release.to_string().contains("no reader"), "{release}");
    start_tx.send(()).expect("admit blocked reader");
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("reader reached the blocking read");
    assert!(
        done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "unrepaired blocking read finished without a writer"
    );
    std::fs::write(&blocked, "failed\n").expect("rescue the blocked reader");
    let rescued = done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("rescued reader");
    assert_eq!(rescued.expect("rescue read"), "failed\n");
    blocked_worker.join().expect("reap unrepaired reader");

    let bounded = root.path().join("bounded");
    test_env::create_fixture_fifo(&bounded).expect("bounded FIFO");
    let (admit_tx, admit_rx) = std::sync::mpsc::sync_channel(0);
    let bounded_reader = bounded.clone();
    let bounded_worker = std::thread::spawn(move || {
        let deadline = admit_rx.recv().expect("admit bounded reader");
        read_readiness_line(&bounded_reader, deadline)
    });
    let release =
        test_env::release_fixture_fifo(&bounded, Instant::now() + Duration::from_millis(200))
            .expect_err("cleanup starts before the reader opens");
    assert_eq!(release.kind(), io::ErrorKind::TimedOut, "{release}");
    let deadline = Instant::now() + Duration::from_millis(500);
    let started = Instant::now();
    admit_tx.send(deadline).expect("admit after cleanup");
    let outcome = bounded_worker.join().expect("reap bounded reader");
    let elapsed = started.elapsed();
    let outcome = outcome.expect_err("no backend signal");
    assert_eq!(outcome.kind(), io::ErrorKind::TimedOut, "{outcome}");
    assert!(
        elapsed >= Duration::from_millis(200),
        "bounded reader returned without waiting for a writer: {elapsed:?}"
    );
    assert!(
        elapsed <= Duration::from_secs(2),
        "bounded reader outlived its deadline: {elapsed:?}"
    );
}
