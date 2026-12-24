//! Framing diagnostics through the exported SSH transport, with no live host.
//! The same scripted-peer approach carries the legacy internal-drain RPC refusal.

use orbit_common::OrbitError;
use orbit_mcp::McpSessionAuthority;
use orbit_mcp::federated::{Destination, DestinationProbe, SshDestinationProbe};
use orbit_types::tool::ToolSessionContext;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::{Duration, Instant};

const CHILD: &str = "ORBIT_OVERSIZED_LINE_FIXTURE";

const CAP: u64 = 1024;

const PAYLOAD_SECRET: &str = "PAYLOAD_SECRET_MUST_NOT_ESCAPE";

const ARGUMENT_SECRET: &str = "ARGUMENT_SECRET_MUST_NOT_ESCAPE";

const STDERR_SECRET: &str = "STDERR_SECRET_MUST_NOT_ESCAPE";

const PEER: &str = r#"#!/usr/bin/env python3
import json, os, sys
case = os.environ['ORBIT_OVERSIZED_LINE_FIXTURE']
fixture = os.environ['ORBIT_FIXTURE_DIR']
with open(os.path.join(fixture, 'cwd'), 'w') as file:
    file.write(os.getcwd())
with open(os.path.join(fixture, 'peer.pid'), 'w') as file:
    file.write(str(os.getpid()))
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request:
        continue
    with open(os.path.join(fixture, 'journal'), 'a') as file:
        file.write(request['method'] + '\n')
    if request['method'] == 'initialize' and case != 'initialize':
        result = {'protocolVersion': request['params']['protocolVersion']}
        if case != 'peer-request':
            result['serverInfo'] = {'name': 'fixture', 'version': '1.2.3'}
    elif case == 'normal':
        result = {'structuredContent': {'ok': True}}
    else:
        print('STDERR_SECRET_MUST_NOT_ESCAPE', file=sys.stderr, flush=True)
        if case in ('notification', 'bad-projection'):
            prefix = '{"jsonrpc":"2.0","method":"notifications/message","params":"'
        elif case == 'peer-request':
            prefix = '{"jsonrpc":"2.0","id":%s,"method":"ping","params":"' % request['id']
        else:
            prefix = 'unparseable:'
        # A finite oversized prefix without a newline. Wait for EOF rather
        # than finishing it: diagnostics must not drain to compute a length.
        suffix = '"}\n' if case in ('notification', 'bad-projection', 'peer-request') else ''
        sys.stdout.write(prefix + 'PAYLOAD_SECRET_MUST_NOT_ESCAPE' + 'x' * 1100 + suffix)
        sys.stdout.flush()
        for remaining in sys.stdin:
            with open(os.path.join(fixture, 'journal'), 'a') as file:
                file.write('unexpected-replay\n')
        sys.exit(0)
    print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
"#;

const LEGACY_CHILD: &str = "ORBIT_LEGACY_RPC_REFUSAL_FIXTURE";

/// An owner whose internal drain registry predates late effort reports.
///
/// The reply is the old server's invalid-params JSON-RPC error, spoken on the
/// exported SSH route rather than a private session.
const LEGACY_PEER: &str = r#"#!/usr/bin/env python3
import json, os, sys
fixture = os.environ['ORBIT_FIXTURE_DIR']
with open(os.path.join(fixture, 'argv'), 'w') as file:
    file.write('\n'.join(sys.argv))
with open(os.path.join(fixture, 'peer.pid'), 'w') as file:
    file.write(str(os.getpid()))
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request:
        continue
    with open(os.path.join(fixture, 'journal'), 'a') as file:
        file.write(request['method'] + '\n')
    if request['method'] == 'initialize':
        result = {'protocolVersion': request['params']['protocolVersion']}
        response = {'result': result}
    elif request['method'] == 'orbit/internal/drain/call':
        response = {'error': {'code': -32602, 'message': 'unknown internal drain operation'}}
    else:
        raise SystemExit('unexpected request: ' + request['method'])
    response.update(jsonrpc='2.0', id=request['id'])
    print(json.dumps(response), flush=True)
"#;

#[test]
fn oversized_lines_retain_safe_uncorrelated_context_without_replay() {
    if let Ok(case) = std::env::var(CHILD) {
        exercise(&case);
        return;
    }
    for long_home in [false, true] {
        for case in [
            "notification",
            "peer-request",
            "unparseable",
            "bad-projection",
            "metadata",
            "initialize",
            "normal",
        ] {
            let fixture = tempfile::Builder::new()
                .prefix("orbit-oversized-lines-")
                .tempdir_in("/tmp")
                .unwrap();
            let home = if long_home {
                let home = fixture.path().join("h".repeat(100));
                fs::create_dir(&home).unwrap();
                home
            } else {
                fixture.path().to_path_buf()
            };
            let expected_ssh_cwd = if long_home {
                home.join(".orbit/ssh")
            } else {
                fixture.path().to_path_buf()
            };
            let bin = fixture.path().join("bin");
            fs::create_dir(&bin).unwrap();
            let peer = bin.join("ssh");
            fs::write(&peer, PEER).unwrap();
            fs::set_permissions(&peer, fs::Permissions::from_mode(0o700)).unwrap();
            let output = orbit_common::process::run_bounded(
                Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "oversized_lines::oversized_lines_retain_safe_uncorrelated_context_without_replay",
                        "--nocapture",
                    ])
                    .current_dir(fixture.path())
                    .env(CHILD, case)
                    .env("ORBIT_FIXTURE_DIR", fixture.path())
                    .env("HOME", &home)
                    .env(
                        "PATH",
                        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
                    ),
                Duration::from_secs(15),
            )
            .unwrap();
            let captured = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            for secret in [PAYLOAD_SECRET, ARGUMENT_SECRET, STDERR_SECRET] {
                assert!(
                    !captured.contains(secret),
                    "{case}: diagnostic logs leaked a secret"
                );
            }
            assert!(
                output.status.success(),
                "{case} with {} HOME: {captured}",
                if long_home { "long" } else { "short" }
            );
            let actual_ssh_cwd = fs::read_to_string(fixture.path().join("cwd")).unwrap();
            assert_eq!(
                std::path::PathBuf::from(actual_ssh_cwd),
                expected_ssh_cwd.canonicalize().unwrap(),
                "{case}: verify the SSH socket-path cwd for the selected HOME length"
            );
            if long_home {
                assert!(
                    !expected_ssh_cwd.join("journal").exists()
                        && !expected_ssh_cwd.join("peer.pid").exists(),
                    "{case}: peer outputs must remain in the fixture root"
                );
            }
            let journal = fs::read_to_string(fixture.path().join("journal")).unwrap();
            assert_eq!(
                journal,
                if case == "initialize" {
                    "initialize\n"
                } else {
                    "initialize\ntools/call\n"
                },
                "the transport must not replay the dispatched call or add a version probe"
            );
        }
    }
}

/// Asserts, from the process that spawned the SSH peer, that the peer has been
/// waited on. Run it while this process is still alive: once the owner exits,
/// init would reap a leaked peer and hide the leak.
fn assert_peer_reaped() {
    let dir = std::env::var("ORBIT_FIXTURE_DIR").unwrap();
    let pid: i32 = fs::read_to_string(std::path::Path::new(&dir).join("peer.pid"))
        .unwrap()
        .parse()
        .unwrap();
    // SAFETY: signal zero observes existence without signaling a process.
    let result = unsafe { libc::kill(pid, 0) };
    let errno = std::io::Error::last_os_error().raw_os_error();
    assert!(
        result == -1 && errno == Some(libc::ESRCH),
        "the SSH peer must be reaped by its owner (kill result {result}, errno {errno:?})"
    );
}

fn exercise(case: &str) {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .init();
    let started = Instant::now();
    let probe = SshDestinationProbe::new(
        &orbit_common::EnvSnapshot::capture(),
        "hm_caller".into(),
        Duration::from_secs(5),
        Duration::from_secs(5),
        None,
        McpSessionAuthority::Agent,
    )
    .with_test_line_cap(CAP);
    let route = probe.open_route(&Destination::ssh("fake-peer", "hm_fixture"));
    let error = if case == "initialize" {
        match route {
            Ok(_) => panic!("oversized initialization must be refused"),
            Err(error) => error,
        }
    } else {
        let mut route = route.unwrap();
        let result = route.call_tool(
            "orbit.task.show",
            json!({
                "id": ARGUMENT_SECRET,
                "_worker_read": if case == "bad-projection" { ARGUMENT_SECRET } else if case == "metadata" { "task_metadata" } else { "task" },
                "fields": ["title", ARGUMENT_SECRET, "status"],
                "metadata_page": {"ids": [ARGUMENT_SECRET], "scan_id": ARGUMENT_SECRET, "cursor": {"id": ARGUMENT_SECRET}},
                ARGUMENT_SECRET: ARGUMENT_SECRET,
            }),
            ToolSessionContext::default(),
        );
        drop(route);
        if case == "normal" {
            assert_eq!(result.unwrap(), json!({"ok": true}));
            drop(probe);
            assert_peer_reaped();
            return;
        }
        result.unwrap_err()
    };
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "refusal and cleanup must not await the unterminated line or the deadline"
    );
    drop(probe);
    assert_peer_reaped();
    let rendered = error.to_string();
    for secret in [PAYLOAD_SECRET, ARGUMENT_SECRET, STDERR_SECRET] {
        assert!(
            !rendered.contains(secret),
            "returned diagnostics leaked a secret"
        );
    }
    assert!(rendered.len() < 2048, "diagnostics must remain bounded");
    let message = match error {
        OrbitError::OutcomeUnknown {
            mcp_call_id,
            message,
        } if case != "initialize" => {
            assert_eq!(mcp_call_id, "hm_fixture/orbit.task.show#2");
            message
        }
        OrbitError::UnreachableDestination(message) if case == "initialize" => message,
        other => panic!("incorrect dispatch classification: {other}"),
    };
    let (_, metadata) = message.split_once("diagnostic=").unwrap_or_else(|| {
        panic!("oversized framing must retain safe diagnostic metadata: {message}")
    });
    let diagnostic = serde_json::Deserializer::from_str(metadata)
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(diagnostic["correlation"], "unknown");
    assert_eq!(diagnostic["destination_machine_id"], "hm_fixture");
    assert_eq!(diagnostic["local_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(diagnostic["local_build"], "unknown");
    assert_eq!(diagnostic["peer_build"], "unknown");
    assert_eq!(
        diagnostic["peer_version"],
        if matches!(case, "initialize" | "peer-request") {
            "unknown"
        } else {
            "1.2.3"
        }
    );
    assert_eq!(diagnostic["line_cap_bytes"], CAP);
    let observed = diagnostic["observed_bytes_lower_bound"].as_u64().unwrap();
    assert!(
        observed > CAP && observed <= 1300,
        "count only observed bytes of the refused line"
    );
    let pending = &diagnostic["pending"];
    assert_eq!(
        pending["request_id"],
        if case == "initialize" { 1 } else { 2 }
    );
    assert_eq!(
        pending["phase"],
        if case == "initialize" {
            "probe"
        } else {
            "dispatched_call"
        }
    );
    assert_eq!(
        pending["method"],
        if case == "initialize" {
            "initialize"
        } else {
            "tools/call"
        }
    );
    assert_eq!(
        pending["tool"],
        if case == "initialize" {
            "unknown"
        } else {
            "orbit_task_show"
        }
    );
    assert_eq!(
        pending["projection"]["_worker_read"],
        if matches!(case, "initialize" | "bad-projection") {
            "unknown"
        } else if case == "metadata" {
            "task_metadata"
        } else {
            "task"
        }
    );
    assert_eq!(
        pending["projection"]["selected_fields"],
        if case == "initialize" {
            json!([])
        } else {
            json!(["title", "status"])
        }
    );
}

#[test]
fn unknown_internal_drain_operation_preserves_the_legacy_rpc_refusal() {
    if std::env::var(LEGACY_CHILD).is_ok() {
        exercise_legacy_rpc_refusal();
        return;
    }
    let fixture = tempfile::Builder::new()
        .prefix("orbit-legacy-rpc-refusal-")
        .tempdir_in("/tmp")
        .unwrap();
    let bin = fixture.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let peer = bin.join("ssh");
    fs::write(&peer, LEGACY_PEER).unwrap();
    fs::set_permissions(&peer, fs::Permissions::from_mode(0o700)).unwrap();
    let output = orbit_common::process::run_bounded(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "oversized_lines::unknown_internal_drain_operation_preserves_the_legacy_rpc_refusal",
                "--nocapture",
            ])
            .current_dir(fixture.path())
            .env(LEGACY_CHILD, "1")
            .env("ORBIT_FIXTURE_DIR", fixture.path())
            .env("HOME", fixture.path())
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            ),
        Duration::from_secs(15),
    )
    .unwrap();
    let captured = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "legacy RPC refusal through the public SSH route: {captured}"
    );
    let argv = fs::read_to_string(fixture.path().join("argv")).unwrap();
    assert!(
        argv.contains("--internal-drain"),
        "open_internal_drain_route must ask the peer for the internal route: {argv}"
    );
    let journal = fs::read_to_string(fixture.path().join("journal")).unwrap();
    assert_eq!(
        journal, "initialize\norbit/internal/drain/call\n",
        "the exported route must handshake, then deliver the drain call once"
    );
}

fn exercise_legacy_rpc_refusal() {
    let probe = SshDestinationProbe::new(
        &orbit_common::EnvSnapshot::capture(),
        "hm_caller".into(),
        Duration::from_secs(5),
        Duration::from_secs(5),
        None,
        McpSessionAuthority::Agent,
    );
    let mut route = probe
        .open_internal_drain_route(&Destination::ssh("fake-peer", "hm_fixture"))
        .expect("handshake the legacy owner over the exported SSH route");
    let error = route
        .call_internal_drain(
            "orbit.drain.claim.effort",
            json!({"claim_id": "claim"}),
            ToolSessionContext::default(),
        )
        .expect_err("the old owner must refuse the unknown operation");
    let OrbitError::RemoteTool {
        code,
        message,
        payload,
    } = error
    else {
        panic!("the JSON-RPC refusal is preserved as structured data: {error}");
    };
    assert_eq!(code.as_str(), "invalid_input", "{code}");
    assert_eq!(error_rpc_code(&payload), Some(-32602), "{payload}");
    assert_eq!(
        payload["rpc_message"], "unknown internal drain operation",
        "{payload}"
    );
    assert!(
        message.contains(
            "'orbit/internal/drain/call' failed: {\"code\":-32602,\"message\":\"unknown internal drain operation\"}"
        ),
        "keep the diagnostic text as detail: {message}"
    );
    // The preserved structured fields classify the legacy reply without
    // reading the formatted message.
    let preserved = OrbitError::RemoteTool {
        code,
        message,
        payload,
    };
    assert!(preserved.is_unknown_internal_drain_operation());
    assert!(preserved.is_json_rpc_refusal());
    drop(route);
    drop(probe);
    assert_peer_reaped();
}

fn error_rpc_code(payload: &Value) -> Option<i64> {
    payload["rpc_code"].as_i64()
}
