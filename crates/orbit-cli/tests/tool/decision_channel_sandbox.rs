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
use orbit_types::task::{DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};
use tempfile::TempDir;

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

/// A task-form plugin request retires an already-open generic approval before
/// the callback returns, so a previously issued approval cannot still be
/// answered alongside the plugin's decision. The raise is refused until the
/// operator allows its apply tool, again once an upgrade suspends that
/// consent, and after a revoke; the confined child cannot read the allowlist.
#[test]
fn a_plugin_request_retires_an_open_task_approval() {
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
    let source = host.root.join("sources/requester/.orbit-plugin");
    std::fs::create_dir_all(source.join("bin")).expect("plugin source");
    let backend = source.join("bin/backend.sh");
    std::fs::write(
        &backend,
        r#"#!/bin/sh
cat >/dev/null
st="$ORBIT_PLUGIN_STATE"
case "$ORBIT_TOOL_NAME" in
  *.probe)
    seen=readable
    cat "$HOME/.orbit/state/decision-channels/apply-tools.json" >/dev/null 2>&1 || seen=denied
    ls "$HOME/.orbit/state/decision-channels" >/dev/null 2>&1 && seen="$seen,listed"
    echo "$seen" >"$st/status" ;;
  *)
    orbit tool run orbit.decision.plugin_raise --input-file "$st/raise.json" >"$st/out" 2>"$st/err"
    printf '%s\n' "$?" >"$st/status" ;;
esac
printf '{"ok":true,"output":{}}\n'
"#,
    )
    .expect("plugin backend");
    std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
        .expect("chmod backend");
    let manifest = |version: &str| {
        format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: requester\n  version: {version}\n  description: Plugin decision retirement fixture.\nspec:\n  permissions:\n    orbit_tools: [orbit.decision.plugin_raise]\n    fs:\n      read: [\"{{{{plugin_state}}}}\"]\n      write: [\"{{{{plugin_state}}}}\"]\n  backend:\n    type: exec\n    command: bin/backend.sh\n  tools:\n    - name: ask\n      description: Raise a fixture decision.\n      execution_kind: mutating\n      mcp_scope: none\n    - name: probe\n      description: Probe the apply-tool allowlist.\n      execution_kind: read_only\n      mcp_scope: none\n    - name: apply\n      description: Fixture apply tool.\n      execution_kind: mutating\n      agent_callable: false\n      mcp_scope: none\n"
        )
    };
    std::fs::write(source.join("plugin.yaml"), manifest("0.1.0")).expect("plugin manifest");
    let source_arg = source.to_str().expect("utf8 plugin source");
    host.ok(&[
        "plugin",
        "add",
        source_arg,
        "--enable",
        "--grant",
        "fs,orbit_tools",
    ]);

    let added: Value = serde_json::from_slice(
        &host
            .ok(&[
                "task",
                "add",
                "--title",
                "Proposed result",
                "--description",
                "A plugin decision competes with the approval.",
                "--status",
                "proposed",
                "--complexity",
                "low",
                "--acceptance-criteria",
                "[\"result is ready\"]",
                "--json",
            ])
            .stdout,
    )
    .expect("task JSON");
    let task_id = added["id"].as_str().expect("task id").to_string();
    let approval_id = {
        let _authority = test_env::unset(test_env::INHERITED_AUTHORITY_ENV.iter().copied());
        let workspace_root = host.ok(&["workspace", "show", "--format", "json"]).stdout;
        let workspace: Value = serde_json::from_slice(&workspace_root).expect("workspace JSON");
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(
                &host.home.join(".orbit"),
                Path::new(workspace["orbit_root"].as_str().expect("orbit root")),
            )
            .expect("runtime"),
            ActorIdentity::human("fixture-operator"),
        );
        let task = task::get_task(runtime.stored(), &task_id).expect("proposed task");
        let request = DecisionRequest::new(
            task.id.clone(),
            DecisionGate::ProposedApproval,
            vec![
                DecisionAnswer::plain("approve", "Approve", "Move to backlog."),
                DecisionAnswer::plain("reject", "Reject", "Decline the task."),
            ],
            DecisionBinding::for_task(&task, None),
            "fixture".into(),
            chrono::Utc::now(),
        );
        let id = request.id.clone();
        EngineHost::new(runtime.run())
            .apply_task_automation_update(
                &task_id,
                TaskAutomationUpdate {
                    append_history: vec![request.history_entry("fixture")],
                    ..Default::default()
                },
            )
            .expect("seed open approval");
        id
    };
    let state = host.state("requester");
    std::fs::create_dir_all(&state).expect("plugin state");
    std::fs::write(
        state.join("raise.json"),
        json!({
            "task_id": task_id,
            "subject": "result-1",
            "summary": "Accept the plugin result?",
            "answers": [
                {"id": "accept", "label": "Accept", "consequence": "Record acceptance."},
                {"id": "reject", "label": "Reject", "consequence": "Record rejection."}
            ],
            "recommended": "accept",
            "apply": {
                "tool": "requester.apply",
                "revision": "rev-1",
                "input": {"result": "result-1"}
            }
        })
        .to_string(),
    )
    .expect("plugin input");
    let ask = || {
        let callback = host.run(
            &["tool", "run", "requester.ask", "--input", "{}"],
            &[("ORBIT_OPERATOR", "1")],
        );
        assert!(callback.status.success(), "{}", text(&callback));
        let read = |file: &str| std::fs::read_to_string(state.join(file)).unwrap_or_default();
        (read("status").trim().to_string(), read("out"), read("err"))
    };
    let allowlist = host
        .home
        .join(".orbit/state/decision-channels/apply-tools.json");

    // No allowlist yet: the raise is refused and writes nothing.
    let (status, _, err) = ask();
    assert_ne!(
        status, "0",
        "an unallowed apply tool must be refused: {err}"
    );
    assert!(err.contains("\"code\":\"caller_not_allowed\""), "{err}");
    let still_open: Value = serde_json::from_slice(
        &host
            .ok(&["decision", "show", &approval_id, "--json"])
            .stdout,
    )
    .expect("approval JSON");
    assert_eq!(
        still_open["state"], "open",
        "a refused raise retires nothing"
    );

    // Consent is the operator's: an agent envelope is refused and writes nothing.
    let agent = host.run(
        &["decision", "apply-tool", "allow", "requester.apply"],
        &[("ORBIT_AGENT_NAME", "claude")],
    );
    assert!(!agent.status.success(), "{}", text(&agent));
    assert!(!allowlist.exists(), "a refused allow writes no allowlist");

    host.ok(&["decision", "apply-tool", "allow", "requester.apply"]);
    assert_eq!(
        std::fs::metadata(&allowlist)
            .expect("allowlist")
            .permissions()
            .mode()
            & 0o777,
        0o600,
        "the allowlist is owner-only"
    );
    let listed: Value = serde_json::from_slice(
        &host
            .ok(&["decision", "apply-tool", "list", "--json"])
            .stdout,
    )
    .expect("allowlist JSON");
    assert_eq!(listed[0]["tool"], "requester.apply", "{listed}");
    assert_eq!(listed[0]["state"], "allowed", "{listed}");
    assert!(
        listed[0]["allowed_by"]
            .as_str()
            .is_some_and(|by| !by.is_empty()),
        "{listed}"
    );

    // The confined child neither reads nor lists the allowlist beside the channel store.
    let probe = host.run(
        &["tool", "run", "requester.probe", "--input", "{}"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert!(probe.status.success(), "{}", text(&probe));
    assert_eq!(
        std::fs::read_to_string(state.join("status"))
            .expect("probe status")
            .trim(),
        "denied"
    );

    let (status, out, err) = ask();
    assert_eq!(status, "0", "{out}{err}");

    let retired: Value = serde_json::from_slice(
        &host
            .ok(&["decision", "show", &approval_id, "--json"])
            .stdout,
    )
    .expect("retired approval JSON");
    assert_eq!(retired["state"], "superseded", "{retired}");
    let raised: Value =
        serde_json::from_slice(&std::fs::read(state.join("out")).expect("plugin callback output"))
            .expect("plugin decision JSON");
    assert_eq!(raised["state"], "open", "{raised}");
    assert_eq!(raised["gate"], "plugin_request", "{raised}");

    let answer = host.run(
        &["decision", "answer", &approval_id, "approve", "--json"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert!(
        !answer.status.success(),
        "the retired approval was answered"
    );
    let refusal: Value = serde_json::from_slice(&answer.stderr).expect("refusal JSON");
    assert_eq!(refusal["code"], "request_superseded", "{refusal}");
    assert_eq!(host.task_status(&task_id), "proposed");

    // An upgrade changes the manifest digest and suspends the entry until
    // the operator allows the tool again.
    std::fs::write(source.join("plugin.yaml"), manifest("0.1.1")).expect("upgraded manifest");
    host.ok(&[
        "plugin",
        "upgrade",
        "requester",
        source_arg,
        "--grant",
        "fs,orbit_tools",
    ]);
    let listed: Value = serde_json::from_slice(
        &host
            .ok(&["decision", "apply-tool", "list", "--json"])
            .stdout,
    )
    .expect("allowlist JSON");
    assert_eq!(listed[0]["state"], "suspended", "{listed}");
    let (status, _, err) = ask();
    assert_ne!(status, "0", "a suspended apply tool must be refused: {err}");
    assert!(err.contains("\"code\":\"plugin_unavailable\""), "{err}");

    host.ok(&["decision", "apply-tool", "allow", "requester.apply"]);
    let (status, out, err) = ask();
    assert_eq!(status, "0", "re-allowed: {out}{err}");

    host.ok(&["decision", "apply-tool", "revoke", "requester.apply"]);
    let listed: Value = serde_json::from_slice(
        &host
            .ok(&["decision", "apply-tool", "list", "--json"])
            .stdout,
    )
    .expect("allowlist JSON");
    assert_eq!(listed, json!([]), "{listed}");
    let (status, _, err) = ask();
    assert_ne!(status, "0", "a revoked apply tool must be refused: {err}");
    assert!(err.contains("\"code\":\"caller_not_allowed\""), "{err}");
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

/// Answering a plugin request applies it in two phases: the answer is
/// recorded first, then the plugin's apply tool runs once with the pinned
/// input plus the reserved `decision` object, and the plugin's own error
/// code is kept verbatim when it fails. A revoked apply tool refuses
/// `plugin_unavailable` and leaves the request open, and an answered
/// request refuses a second answer.
#[test]
fn an_answered_plugin_request_runs_its_apply_tool_once() {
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
case "$ORBIT_TOOL_NAME" in
  *.apply)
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
    fi ;;
  *)
    cat >/dev/null
    orbit tool run orbit.decision.plugin_raise --input-file "$st/raise.json" >"$st/out" 2>"$st/err"
    printf '%s\n' "$?" >"$st/status"
    printf '{"ok":true,"output":{}}\n' ;;
esac
"#,
    )
    .expect("plugin backend");
    std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
        .expect("chmod backend");
    std::fs::write(
        source.join("plugin.yaml"),
        "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: settler\n  version: 0.1.0\n  description: Plugin decision apply fixture.\nspec:\n  permissions:\n    orbit_tools: [orbit.decision.plugin_raise]\n    fs:\n      read: [\"{{plugin_state}}\"]\n      write: [\"{{plugin_state}}\"]\n  backend:\n    type: exec\n    command: bin/backend.sh\n    timeout_ms: 5000\n  tools:\n    - name: ask\n      description: Raise a fixture decision.\n      execution_kind: mutating\n      mcp_scope: none\n    - name: apply\n      description: Fixture apply tool.\n      execution_kind: mutating\n      agent_callable: false\n      mcp_scope: none\n",
    )
    .expect("plugin manifest");
    host.ok(&[
        "plugin",
        "add",
        source.to_str().expect("utf8 plugin source"),
        "--enable",
        "--grant",
        "fs,orbit_tools",
    ]);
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
    let raise = |subject: &str| -> String {
        std::fs::write(
            state.join("raise.json"),
            json!({
                "task_id": task_id,
                "subject": subject,
                "summary": "Accept the plugin result?",
                "answers": [
                    {"id": "accept", "label": "Accept", "consequence": "Settle the result."},
                    {"id": "reject", "label": "Reject", "consequence": "Discard the result."}
                ],
                "apply": {
                    "tool": "settler.apply",
                    "revision": "rev-1",
                    "input": {"result": subject}
                }
            })
            .to_string(),
        )
        .expect("raise input");
        let callback = host.run(
            &["tool", "run", "settler.ask", "--input", "{}"],
            &[("ORBIT_OPERATOR", "1")],
        );
        assert!(callback.status.success(), "{}", text(&callback));
        let out = std::fs::read_to_string(state.join("out")).unwrap_or_default();
        let raised: Value = serde_json::from_str(&out).unwrap_or_else(|_| {
            panic!(
                "raise: {out}{}",
                std::fs::read_to_string(state.join("err")).unwrap_or_default()
            )
        });
        raised["id"].as_str().expect("request id").to_string()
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

    let first = raise("result-1");
    // A revoked apply tool refuses before anything is written.
    host.ok(&["decision", "apply-tool", "revoke", "settler.apply"]);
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
    let workspace: Value =
        serde_json::from_slice(&host.ok(&["workspace", "show", "--format", "json"]).stdout)
            .expect("workspace JSON");
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(
            &host.home.join(".orbit"),
            Path::new(workspace["orbit_root"].as_str().expect("orbit root")),
        )
        .expect("runtime"),
        ActorIdentity::human("fixture-operator"),
    );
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
    let token = task::mint_decision_token(runtime.run(), "channel-a", &first).unwrap();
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
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&ready)
            .arg(&release)
            .status()
            .unwrap()
            .success()
    );
    let readiness_deadline = Instant::now() + Duration::from_secs(25);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let ready_reader = ready.clone();
    let ready_thread = std::thread::spawn(move || {
        if let Ok(line) = read_readiness_line(&ready_reader, readiness_deadline) {
            let _ = ready_tx.send(line);
        }
    });
    let submit_runtime = runtime.clone();
    let submit_params = params.clone();
    let submit = std::thread::spawn(move || {
        task::submit_decision_via_channel(submit_runtime.run(), submit_params)
    });
    let reached = ready_rx.recv_timeout(Duration::from_secs(25)).is_ok();
    if !reached {
        // The reader may open only after this wait. The read shares the same
        // deadline and does not block in `open`, so the join reaps it and the
        // checkpoint diagnostic still runs.
        ready_thread.join().expect("ready thread");
        let result = submit.join().expect("submit thread");
        panic!("backend did not reach the checkpoint: {result:?}");
    }
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let other_runtime = runtime.clone();
    let other = std::thread::spawn(move || {
        let result = task::revoke_decision_channel(other_runtime.base(), "channel-b");
        let _ = done_tx.send(result);
    });
    let (replay_tx, replay_rx) = std::sync::mpsc::channel();
    let replay_runtime = runtime.clone();
    let replay = std::thread::spawn(move || {
        let _ = replay_tx.send(task::submit_decision_via_channel(
            replay_runtime.run(),
            params,
        ));
    });
    let other_before_release = done_rx.recv_timeout(Duration::from_secs(20));
    let replay_before_release = replay_rx.recv_timeout(Duration::from_secs(20));
    let released =
        test_env::release_fixture_fifo(&release, Instant::now() + Duration::from_secs(1));
    let answered = submit.join().expect("submit thread");
    other.join().expect("other channel thread");
    replay.join().expect("replay thread");
    ready_thread.join().expect("ready thread");
    released.expect("release backend before deadline");
    let answered = answered.expect("channel answer");
    assert!(reached, "backend did not reach the checkpoint");
    assert!(
        other_before_release
            .expect("other channel waited for backend")
            .is_ok()
    );
    let error = replay_before_release
        .expect("replay waited for backend")
        .expect_err("replay must be refused");
    assert_eq!(error.wire_code(), "token_consumed");
    std::fs::remove_file(state.join("ready")).unwrap();
    std::fs::remove_file(&release).unwrap();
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
    let second = raise("result-2");
    // Neither precedent nor automation answers a plugin request.
    {
        let _authority = test_env::unset(test_env::INHERITED_AUTHORITY_ENV.iter().copied());
        let workspace: Value =
            serde_json::from_slice(&host.ok(&["workspace", "show", "--format", "json"]).stdout)
                .expect("workspace JSON");
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(
                &host.home.join(".orbit"),
                Path::new(workspace["orbit_root"].as_str().expect("orbit root")),
            )
            .expect("runtime"),
            ActorIdentity::human("fixture-operator"),
        );
        for writer in ["precedent", "system", "claude"] {
            let refused = task::answer_decision_request_as_human(
                runtime.run(),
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
    let third = raise("result-3");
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
    let fourth = raise("result-4");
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
    let token = task::mint_decision_token(runtime.run(), "channel-a", &fourth).unwrap();
    let submit_runtime = runtime.clone();
    let submit = std::thread::spawn(move || {
        task::submit_decision_via_channel(
            submit_runtime.run(),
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
