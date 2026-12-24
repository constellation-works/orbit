//! Routed-session pooling through the exported SSH probe, with no live host.
//!
//! A scripted `ssh` peer stands in for the destination's `orbit mcp serve`,
//! so every case drives `SshDestinationProbe::open_route` (the production
//! choose / health-check / rediscover / discard / replace composition) and
//! observes only public results plus the peer's own journal: which process
//! served each call, how many handshakes it saw, and whether a discarded
//! session's process is gone. `PATH` is process-wide, so each case re-runs
//! itself in an isolated child that sees the scripted `ssh`.
//!
//! The cases are the reproduced incidents of the reverted pool: a reused
//! session hanging a later call (ORB-11023, ORB-24631) and a parked runtime
//! holding the destination against a fresh one.

use orbit_common::OrbitError;
use orbit_mcp::McpSessionAuthority;
use orbit_mcp::federated::{
    Destination, DestinationProbe, RoutedSession, RoutedSessionPool, SshDestinationProbe,
};
use orbit_types::tool::ToolSessionContext;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const CHILD: &str = "ORBIT_SSH_POOL_FIXTURE";

const MODE: &str = "ORBIT_SSH_POOL_MODE";

/// The scripted peer. Each `ssh` process is one destination session and
/// journals `<pid> <event>` per request so a case can tell sessions apart:
/// - `healthy`: answers everything.
/// - `never-answers-call`: consumes a routed `tools/call` and stays silent.
/// - `wedged-after-call`: answers one routed call, then never answers `ping`.
/// - `stale-response-before-ping`: answers a `ping` only after re-sending the
///   previous routed call's response, which nobody is awaiting.
const PEER: &str = r#"#!/usr/bin/env python3
import json, os, sys
mode = os.environ['ORBIT_SSH_POOL_MODE']
pid = os.getpid()
journal = os.path.join(os.environ['ORBIT_FIXTURE_DIR'], 'journal')
calls = 0
last_call_id = None


def note(event):
    with open(journal, 'a') as file:
        file.write('%d %s\n' % (pid, event))


for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request:
        continue
    method = request['method']
    if method == 'initialize':
        note('initialize')
        result = {'protocolVersion': request['params']['protocolVersion']}
    elif method == 'ping':
        note('ping')
        if mode == 'wedged-after-call' and calls >= 1:
            continue
        if mode == 'stale-response-before-ping' and last_call_id is not None:
            print(json.dumps({'jsonrpc': '2.0', 'id': last_call_id, 'result': {'stale': True}}), flush=True)
        result = {}
    elif method == 'tools/call' and request['params']['name'] == 'orbit_federated_destination_workspace_list':
        note('discovery')
        result = {'structuredContent': {'machine_id': 'hm_fixture', 'workspaces': []}}
    elif method == 'tools/call':
        note('call')
        if mode == 'never-answers-call':
            continue
        calls += 1
        last_call_id = request['id']
        result = {'structuredContent': {'pid': pid, 'calls': calls}}
    elif method == 'tools/list':
        result = {'tools': []}
    else:
        continue
    print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
"#;

/// Scripted `ssh` peer for ownership tests:
/// - `shared-mux-group`: verifies Shared SSH did not call `process_group(0)`,
///   then moves into a new group with a live `sleep 60` sibling so any improper
///   `killpg` kills the sibling. Behavior is driven by `dir/scenario`.
/// - `dedicated-descendant-timeout`: verifies Dedicated SSH passed `-S none`,
///   `-o ControlMaster=no`, and `process_group(0)`, spawns a TERM-ignoring
///   descendant, and hangs on `orbit/internal/drain/call`.
/// - `dedicated-startup-exit-with-peer`: spawns a live `sleep 60` peer in its
///   owned group, then exits 1 before `initialize` so `exit_code` reaps it.
const OWNERSHIP_PEER: &str = r#"#!/usr/bin/env python3
import json, os, subprocess, sys, time

dir_path = os.environ['ORBIT_FIXTURE_DIR']
mode = os.environ['ORBIT_SSH_POOL_MODE']
pid = os.getpid()

def record(name, line):
    with open(os.path.join(dir_path, name), 'a') as file:
        file.write(line + '\n')

if mode == 'shared-mux-group':
    with open(os.path.join(dir_path, 'caller_pgrp')) as file:
        caller_pgrp = int(file.read().strip())
    assert os.getpgrp() == caller_pgrp, (os.getpgrp(), caller_pgrp)
    os.setpgrp()
    sibling = subprocess.Popen(
        ['sleep', '60'],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    record('sessions', f'{pid} {sibling.pid}')
    with open(os.path.join(dir_path, 'scenario')) as file:
        scenario = file.read().strip()
    if scenario == 'startup-error':
        os._exit(1)
    for line in sys.stdin:
        request = json.loads(line)
        if 'id' not in request:
            continue
        method = request['method']
        if method == 'initialize':
            result = {'protocolVersion': request['params']['protocolVersion']}
            if scenario == 'write-timeout':
                print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
                time.sleep(30)
                os._exit(0)
        elif method == 'tools/call' and request['params']['name'] == 'orbit_federated_destination_workspace_list':
            result = {'structuredContent': {'machine_id': 'hm_fixture', 'workspaces': []}}
        elif method == 'tools/list':
            result = {'tools': []}
        elif method == 'tools/call':
            if scenario == 'read-timeout':
                continue
            result = {'structuredContent': {'pid': pid}}
            print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
            if scenario == 'pooled-exit-reap':
                exit_flag = os.path.join(dir_path, 'exit_parked')
                deadline = time.monotonic() + 5.0
                while not os.path.exists(exit_flag) and time.monotonic() < deadline:
                    time.sleep(0.01)
                os._exit(0)
            continue
        else:
            continue
        print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
elif mode == 'dedicated-descendant-timeout':
    argv = sys.argv[1:]
    assert '-S' in argv and argv[argv.index('-S') + 1] == 'none', argv
    assert 'ControlMaster=no' in argv, argv
    assert os.getpgrp() == pid, (os.getpgrp(), pid)
    descendant = subprocess.Popen(
        ['/bin/sh', '-c', "trap '' TERM; echo ready; exec sleep 60"],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    assert descendant.stdout.readline() == 'ready\n'
    descendant.stdout.close()
    record('sessions', f'{pid} {descendant.pid}')
    for line in sys.stdin:
        request = json.loads(line)
        if 'id' not in request:
            continue
        method = request['method']
        if method == 'initialize':
            result = {'protocolVersion': request['params']['protocolVersion']}
        elif method == 'orbit/internal/drain/call':
            continue
        else:
            continue
        print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
elif mode == 'dedicated-startup-exit-with-peer':
    assert os.getpgrp() == pid, (os.getpgrp(), pid)
    peer = subprocess.Popen(
        ['sleep', '60'],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    record('sessions', f'{pid} {peer.pid}')
    os._exit(1)
"#;

struct PeerCleanup(Vec<i32>);

impl Drop for PeerCleanup {
    fn drop(&mut self) {
        for pid in self.0.drain(..) {
            // SAFETY: only kills child/grandchild `sleep` fixtures spawned by this test.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// Run `body` in a child process whose `PATH` starts with the scripted `ssh`
/// peer in `mode`; in the child itself, run it directly.
fn isolated(test: &str, mode: &str, body: fn(&Path)) {
    isolated_with_peer(test, mode, PEER, body);
}

fn isolated_with_peer(test: &str, mode: &str, script: &str, body: fn(&Path)) {
    if let Ok(dir) = std::env::var("ORBIT_FIXTURE_DIR")
        && std::env::var(CHILD).is_ok()
    {
        body(Path::new(&dir));
        return;
    }
    let fixture = tempfile::Builder::new()
        .prefix("orbit-ssh-pool-")
        .tempdir_in("/tmp")
        .unwrap();
    let bin = fixture.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let peer = bin.join("ssh");
    fs::write(&peer, script).unwrap();
    fs::set_permissions(&peer, fs::Permissions::from_mode(0o700)).unwrap();
    let output = orbit_common::process::run_bounded(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("ssh_pool::{test}"), "--nocapture"])
            .current_dir(fixture.path())
            .env(CHILD, "1")
            .env(MODE, mode)
            .env("ORBIT_FIXTURE_DIR", fixture.path())
            .env("HOME", fixture.path())
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            ),
        Duration::from_secs(30),
    )
    .unwrap();
    assert!(
        output.status.success(),
        "{test}: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn destination() -> Destination {
    Destination::ssh("fake-peer", "hm_fixture")
}

fn probe(probe_timeout: Duration, delivery_timeout: Duration) -> SshDestinationProbe {
    probe_for(probe_timeout, delivery_timeout, None)
}

fn probe_for(
    probe_timeout: Duration,
    delivery_timeout: Duration,
    orchestrator: Option<&str>,
) -> SshDestinationProbe {
    SshDestinationProbe::new(
        &orbit_common::EnvSnapshot::capture(),
        "hm_caller".into(),
        probe_timeout,
        delivery_timeout,
        orchestrator.map(ToOwned::to_owned),
        McpSessionAuthority::Agent,
    )
}

fn open(probe: &SshDestinationProbe) -> Box<dyn RoutedSession> {
    probe
        .open_route(&destination())
        .expect("open a routed session")
}

fn call(route: &mut dyn RoutedSession) -> Result<Value, OrbitError> {
    route.call_tool(
        "orbit.task.add",
        json!({"request_id": "pool-test"}),
        ToolSessionContext::default(),
    )
}

/// One complete routed call; the session is dropped at the end so an intact
/// one parks exactly as a finished call's would.
fn routed_call(probe: &SshDestinationProbe) -> Value {
    call(open(probe).as_mut()).expect("routed call")
}

/// `(pid, event)` for every request the peers received, in order.
fn journal(dir: &Path) -> Vec<(i32, String)> {
    fs::read_to_string(dir.join("journal"))
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let (pid, event) = line.split_once(' ').unwrap();
            (pid.parse().unwrap(), event.to_string())
        })
        .collect()
}

fn count(dir: &Path, event: &str) -> usize {
    journal(dir)
        .iter()
        .filter(|(_, recorded)| recorded == event)
        .count()
}

fn pid(answer: &Value) -> i32 {
    i32::try_from(answer["pid"].as_i64().unwrap()).unwrap()
}

/// True once a direct child of this process has been waited on. `kill(pid, 0)`
/// still sees an unreaped zombie, so this fails until the owner collects the
/// child. Use it for the SSH children the probe spawns; `process_gone` is for
/// reparented grandchildren, which only init can reap.
fn process_reaped(pid: i32) -> bool {
    // SAFETY: signal 0 only probes for the process's existence.
    let result = unsafe { libc::kill(pid, 0) };
    result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// True once `pid` can no longer run. An unreaped zombie counts as gone: cleanup
/// has already killed it, and only its parent or init has not yet collected it.
/// For a direct child that is too weak to prove reaping; use `process_reaped`.
fn process_gone(pid: i32) -> bool {
    !u32::try_from(pid).is_ok_and(orbit_common::process::identity::process_is_alive)
}

fn recorded_sessions(dir: &Path) -> Vec<(i32, i32)> {
    fs::read_to_string(dir.join("sessions"))
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let (ssh_pid, peer_pid) = line.split_once(' ').unwrap();
            (ssh_pid.parse().unwrap(), peer_pid.parse().unwrap())
        })
        .collect()
}

#[test]
fn a_healthy_session_is_reused_for_the_next_routed_call_without_a_new_handshake() {
    isolated(
        "a_healthy_session_is_reused_for_the_next_routed_call_without_a_new_handshake",
        "healthy",
        |dir| {
            let probe = probe(Duration::from_secs(5), Duration::from_secs(5));
            let first = routed_call(&probe);
            assert_eq!(first["calls"], 1);
            let second = routed_call(&probe);
            assert_eq!(
                (pid(&second), &second["calls"]),
                (pid(&first), &json!(2)),
                "the reused session serves the second call"
            );
            assert_eq!(
                count(dir, "initialize"),
                1,
                "the reused session serves the second call with no second initialize"
            );
            assert_eq!(count(dir, "ping"), 1, "reuse is gated by one health check");

            // Checkout is exclusive: while one in-flight call holds the
            // parked session, a second never shares it.
            let mut held = open(&probe);
            let mut concurrent = open(&probe);
            let held_answer = call(held.as_mut()).expect("held call");
            let concurrent_answer = call(concurrent.as_mut()).expect("concurrent call");
            assert_eq!(pid(&held_answer), pid(&first));
            assert_ne!(
                pid(&concurrent_answer),
                pid(&first),
                "a second in-flight call never shares the checked-out session"
            );
            assert_eq!(count(dir, "initialize"), 2);
        },
    );
}

#[test]
fn a_session_left_mid_call_is_discarded_instead_of_parked() {
    isolated(
        "a_session_left_mid_call_is_discarded_instead_of_parked",
        "never-answers-call",
        |dir| {
            let probe = probe(Duration::from_secs(5), Duration::from_millis(300));
            let mut route = open(&probe);
            let error = call(route.as_mut())
                .expect_err("the destination never answers the dispatched call");
            assert!(
                matches!(error, OrbitError::OutcomeUnknown { .. }),
                "a lost dispatched answer stays outcome_unknown: {error}"
            );
            drop(route);
            let abandoned = journal(dir)[0].0;
            assert!(
                process_reaped(abandoned),
                "a session whose call timed out unanswered is closed, not parked"
            );

            let _next = open(&probe);
            assert_eq!(
                (count(dir, "initialize"), count(dir, "ping")),
                (2, 0),
                "the next call opens a fresh session instead of reusing the abandoned one"
            );
        },
    );
}

#[test]
fn a_wedged_parked_session_fails_its_health_check_and_is_not_reused() {
    isolated(
        "a_wedged_parked_session_fails_its_health_check_and_is_not_reused",
        "wedged-after-call",
        |dir| {
            let probe = probe(Duration::from_millis(1500), Duration::from_secs(5));
            let first = routed_call(&probe);
            let second = routed_call(&probe);
            assert_ne!(
                pid(&second),
                pid(&first),
                "a parked session that no longer answers ping is replaced, not reused"
            );
            assert_eq!(second["calls"], 1);
            assert_eq!(count(dir, "ping"), 1);
            assert_eq!(count(dir, "initialize"), 2);
            assert!(
                process_reaped(pid(&first)),
                "the wedged session is closed so it cannot hold the destination"
            );
        },
    );
}

#[test]
fn a_parked_session_with_a_stale_response_is_discarded_during_its_health_check() {
    isolated(
        "a_parked_session_with_a_stale_response_is_discarded_during_its_health_check",
        "stale-response-before-ping",
        |dir| {
            let probe = probe(Duration::from_secs(5), Duration::from_secs(5));
            let first = routed_call(&probe);
            let second = routed_call(&probe);
            assert_ne!(
                pid(&second),
                pid(&first),
                "a response for an earlier request is a framing mismatch and discards the session"
            );
            assert_eq!(second["calls"], 1);
            assert_eq!(count(dir, "ping"), 1);
            assert_eq!(count(dir, "initialize"), 2);
            assert!(process_reaped(pid(&first)));
        },
    );
}

#[test]
fn parking_keeps_at_most_one_session_per_destination() {
    isolated(
        "parking_keeps_at_most_one_session_per_destination",
        "healthy",
        |dir| {
            let pool = RoutedSessionPool::default();
            let first_probe = probe(Duration::from_secs(5), Duration::from_secs(5))
                .with_session_pool(pool.clone());
            let second_probe = probe_for(
                Duration::from_secs(5),
                Duration::from_secs(5),
                Some("other-orchestrator"),
            )
            .with_session_pool(pool);

            // Both sessions are in flight, so neither open closes the other;
            // parking is what must keep one runtime per destination.
            let mut first = open(&first_probe);
            let mut second = open(&second_probe);
            let first_pid = pid(&call(first.as_mut()).expect("first destination call"));
            let second_pid = pid(&call(second.as_mut()).expect("second destination call"));
            assert_ne!(first_pid, second_pid);
            drop(first);
            assert!(!process_gone(first_pid), "the first session parks");
            drop(second);
            assert!(
                process_reaped(first_pid),
                "parking the second session closes the first: one parked runtime per destination"
            );
            assert!(
                !process_gone(second_pid),
                "the most recently parked session for the destination survives"
            );

            let reused = routed_call(&second_probe);
            assert_eq!(
                (pid(&reused), count(dir, "initialize")),
                (second_pid, 2),
                "the surviving session serves the next call under its own key"
            );
        },
    );
}

#[test]
fn shared_ssh_cleanup_respects_group_ownership_across_discard_timeout_startup_and_reap() {
    isolated_with_peer(
        "shared_ssh_cleanup_respects_group_ownership_across_discard_timeout_startup_and_reap",
        "shared-mux-group",
        OWNERSHIP_PEER,
        |dir| {
            // SAFETY: getpgrp only queries the calling process's group.
            let caller_pgrp = unsafe { libc::getpgrp() };
            fs::write(dir.join("caller_pgrp"), caller_pgrp.to_string()).unwrap();
            let mut cleanup = PeerCleanup(Vec::new());

            // 1. Normal discard after discovery probe.
            fs::write(dir.join("scenario"), "discard").unwrap();
            let probe_client = probe(Duration::from_secs(5), Duration::from_secs(5));
            probe_client
                .probe(&destination())
                .expect("shared discovery probe succeeds");
            let (ssh_pid, sibling_pid) = *recorded_sessions(dir).last().unwrap();
            cleanup.0.push(sibling_pid);
            assert!(process_reaped(ssh_pid), "shared probe ssh child is reaped");
            assert!(
                !process_gone(sibling_pid),
                "shared discard must not signal an unowned process group"
            );

            // 2. Read timeout on a routed call.
            fs::write(dir.join("scenario"), "read-timeout").unwrap();
            let timeout_probe = probe(Duration::from_secs(5), Duration::from_millis(250));
            let mut route = open(&timeout_probe);
            let error = call(route.as_mut()).expect_err("read timeout");
            assert!(matches!(error, OrbitError::OutcomeUnknown { .. }));
            drop(route);
            let (ssh_pid, sibling_pid) = *recorded_sessions(dir).last().unwrap();
            cleanup.0.push(sibling_pid);
            assert!(process_reaped(ssh_pid), "timed-out shared ssh is reaped");
            assert!(
                !process_gone(sibling_pid),
                "shared read timeout must not signal an unowned process group"
            );

            // 3. Write timeout on a routed call whose peer stopped reading stdin.
            fs::write(dir.join("scenario"), "write-timeout").unwrap();
            let write_probe = probe(Duration::from_secs(5), Duration::from_millis(200));
            let mut route = open(&write_probe);
            let payload = "x".repeat(2 * 1024 * 1024);
            let error = route
                .call_tool(
                    "orbit.task.add",
                    json!({"payload": payload}),
                    ToolSessionContext::default(),
                )
                .expect_err("write timeout");
            assert!(matches!(
                error,
                OrbitError::UnreachableDestination(_) | OrbitError::OutcomeUnknown { .. }
            ));
            drop(route);
            let (ssh_pid, sibling_pid) = *recorded_sessions(dir).last().unwrap();
            cleanup.0.push(sibling_pid);
            assert!(
                process_reaped(ssh_pid),
                "write-timed-out shared ssh is reaped"
            );
            assert!(
                !process_gone(sibling_pid),
                "shared write timeout must not signal an unowned process group"
            );

            // 4. Startup error before handshake completes.
            fs::write(dir.join("scenario"), "startup-error").unwrap();
            let err = probe_client
                .probe(&destination())
                .expect_err("startup error");
            assert!(matches!(err, OrbitError::UnreachableDestination(_)));
            let (ssh_pid, sibling_pid) = *recorded_sessions(dir).last().unwrap();
            cleanup.0.push(sibling_pid);
            assert!(
                process_reaped(ssh_pid),
                "failed startup shared ssh is reaped"
            );
            assert!(
                !process_gone(sibling_pid),
                "shared startup error must not signal an unowned process group"
            );

            // 5. Pooled session that exits on its own and is reaped during checkout.
            fs::write(dir.join("scenario"), "pooled-exit-reap").unwrap();
            let pool_probe = probe(Duration::from_secs(5), Duration::from_secs(5));
            let _ = routed_call(&pool_probe);
            let (exited_ssh_pid, sibling_pid) = *recorded_sessions(dir).last().unwrap();
            cleanup.0.push(sibling_pid);
            fs::write(dir.join("exit_parked"), "1").unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            #[cfg(target_os = "linux")]
            while !matches!(
                orbit_common::process::identity::linux_process_state(exited_ssh_pid as u32),
                Some(('Z', _))
            ) {
                assert!(Instant::now() < deadline, "parked ssh never exited");
                std::thread::sleep(Duration::from_millis(10));
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = deadline;
                std::thread::sleep(Duration::from_millis(100));
            }
            fs::write(dir.join("scenario"), "discard").unwrap();
            let next = open(&pool_probe);
            drop(next);
            let (replacement_pid, replacement_sibling) = *recorded_sessions(dir).last().unwrap();
            cleanup.0.push(replacement_sibling);
            assert_ne!(replacement_pid, exited_ssh_pid);
            assert!(process_reaped(exited_ssh_pid), "checked-out ssh is reaped");
            assert!(
                !process_gone(sibling_pid),
                "post-reap pool discard must not signal an unowned process group"
            );
        },
    );
}

#[test]
fn dedicated_owner_probe_cleans_up_child_and_descendants_on_timeout() {
    isolated_with_peer(
        "dedicated_owner_probe_cleans_up_child_and_descendants_on_timeout",
        "dedicated-descendant-timeout",
        OWNERSHIP_PEER,
        |dir| {
            let probe = SshDestinationProbe::new(
                &orbit_common::EnvSnapshot::capture(),
                "hm_caller".into(),
                Duration::from_secs(5),
                Duration::from_millis(250),
                None,
                McpSessionAuthority::Agent,
            )
            .with_internal_drain_deadline(Instant::now() + Duration::from_secs(5));
            let mut route = probe
                .open_internal_drain_route(&destination())
                .expect("dedicated owner readiness session opens");
            let error = route
                .call_internal_drain("orbit.task.pull", json!({}), ToolSessionContext::default())
                .expect_err("timed out waiting for internal drain answer");
            assert!(matches!(error, OrbitError::OutcomeUnknown { .. }));
            drop(route);

            let (ssh_pid, descendant_pid) = recorded_sessions(dir)[0];
            assert!(process_reaped(ssh_pid), "dedicated ssh leader is reaped");
            assert!(
                process_gone(descendant_pid),
                "dedicated owner probe cleanup kills and drains TERM-ignoring descendants"
            );
        },
    );
}

#[test]
fn dedicated_owner_probe_never_signals_group_after_exit_code_reaps_owner() {
    isolated_with_peer(
        "dedicated_owner_probe_never_signals_group_after_exit_code_reaps_owner",
        "dedicated-startup-exit-with-peer",
        OWNERSHIP_PEER,
        |dir| {
            let mut cleanup = PeerCleanup(Vec::new());
            let probe = SshDestinationProbe::new(
                &orbit_common::EnvSnapshot::capture(),
                "hm_caller".into(),
                Duration::from_secs(5),
                Duration::from_secs(5),
                None,
                McpSessionAuthority::Agent,
            )
            .with_internal_drain_deadline(Instant::now() + Duration::from_secs(5));
            let error = probe
                .open_internal_drain_route(&destination())
                .err()
                .expect("startup failure before initialize");
            assert!(matches!(error, OrbitError::UnreachableDestination(_)));

            let (ssh_pid, peer_pid) = recorded_sessions(dir)[0];
            cleanup.0.push(peer_pid);
            assert!(
                process_reaped(ssh_pid),
                "startup error exit_code reaps dedicated ssh owner"
            );
            assert!(
                !process_gone(peer_pid),
                "dedicated cleanup must never signal its process group after exit_code reaped the owner"
            );
        },
    );
}
