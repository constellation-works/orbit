//! `/api/on/:host/*rest` between two real dashboards. A serves; B is a second
//! fixture with its own root and machine identity; A's `ssh` is a stub with
//! OpenSSH's `-L` argv contract whose forward lands on B's real port.
//! Tunnel lifecycle (single flight, dead child, idle) is in the unit tests.

use chrono::{SecondsFormat, Utc};
use orbit_common::process::ancestry::process_start_key;
use orbit_common::test_fixtures::TEST_CODEX_MODEL;
use orbit_core::adapter::command::{PluginAddOptions, PluginEnableOptions};
use orbit_core::app::plugin;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::test_support::fixture_store::{AuditEventFilter, Store};
use orbit_types::plugin::{MAX_PAGE_FILES, MAX_PAGE_NAME_BYTES};
use orbit_types::task::TaskArtifact;
use orbit_types::task::TaskStatus;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::JobRunState;
use reqwest::blocking::Response;
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use super::audit::row as audit_row;
use super::support::{
    Fixture, Server, error_code, executable_stub_dir, isolated, json_ok, walk_audit_pages,
};

const WS: &str = "?workspace=ws_http_fixture";

/// A spawn first waits out the attach budget, so a request that owns one uses
/// this explicit bound rather than the shared fixture deadline.
const SLOW_REQUEST: Duration = Duration::from_secs(40);

/// The stub's directory, config and call log. Dropping it kills every stub it
/// logged, so a failed assertion cannot leak one.
pub(super) struct StubSsh {
    dir: tempfile::TempDir,
}

impl StubSsh {
    pub(super) fn new(hosts: Value) -> Self {
        let dir = executable_stub_dir();
        let script = dir.path().join("ssh");
        fs::write(&script, include_str!("stub_ssh.py")).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let config = json!({
            "log": dir.path().join("calls.jsonl"),
            "release": dir.path().join("release"),
            "hosts": hosts,
        });
        fs::write(dir.path().join("ssh.json"), config.to_string()).unwrap();
        Self { dir }
    }

    pub(super) fn bin(&self) -> &Path {
        self.dir.path()
    }

    pub(super) fn calls(&self) -> Vec<Value> {
        self.records("calls.jsonl")
    }

    /// One record per ssh child's bind syscall: `errno` is null for the child
    /// that bound its `-L` port.
    fn bind_events(&self) -> Vec<Value> {
        self.records("bind-events.jsonl")
    }

    fn records(&self, file: &str) -> Vec<Value> {
        fs::read_to_string(self.dir.path().join(file))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// Lets every held exit host's ssh run on to its exit.
    fn release(&self) {
        fs::write(self.dir.path().join("release"), "").unwrap();
    }
}

impl Drop for StubSsh {
    fn drop(&mut self) {
        if thread::panicking() {
            for name in ["calls.jsonl", "bind-events.jsonl", "phases.jsonl"] {
                // Diagnostic I/O must not interrupt child cleanup during unwind.
                let _ = writeln!(
                    std::io::stderr(),
                    "SSH fixture {name}: {}",
                    fs::read_to_string(self.dir.path().join(name))
                        .unwrap_or_else(|error| format!("unavailable: {error}"))
                );
            }
        }
        for call in self.calls() {
            // Only a process that still has its logged start key is the stub
            // this fixture started; a reaped pid may now belong to another process.
            let Some(pid) = call["pid"].as_i64() else {
                continue;
            };
            if alive(&call) {
                // SAFETY: the logged start key still matches, so this pid is the stub.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
        }
    }
}

/// Whether the process logged in `call` is still that process, including as
/// a zombie. The pid and the kernel start key must both match: a pid alone
/// can be reaped and reused. A call without a usable start key never matches,
/// so teardown signals nothing and the stub's own watchdog ends it.
fn alive(call: &Value) -> bool {
    let (Some(pid), Some(starttime)) = (call["pid"].as_u64(), call["starttime"].as_u64()) else {
        return false;
    };
    let Ok(pid) = u32::try_from(pid) else {
        return false;
    };
    process_start_key(pid).is_some_and(|key| key.starttime == starttime)
}

/// Teardown signals a logged stub only while its start key still matches. A
/// record whose pid now holds a process with another start key, as after a
/// stub was reaped and its pid reused, is left alone; the matching sentinel
/// is killed. Both sentinels are children this test starts, and each is
/// killed and reaped on drop.
#[test]
fn teardown_signals_only_a_logged_stub_whose_start_key_still_matches() {
    struct Sentinel(Child);
    impl Drop for Sentinel {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let spawn_sentinel = || Sentinel(Command::new("sleep").arg("60").spawn().unwrap());
    let mut owned = spawn_sentinel();
    let mut reused = spawn_sentinel();
    let owned_record = |child: &Sentinel| {
        let pid = child.0.id();
        json!({"pid": pid, "starttime": process_start_key(pid).unwrap().starttime})
    };
    let logged = owned_record(&owned);
    let mut stale = owned_record(&reused);
    stale["starttime"] = json!(stale["starttime"].as_u64().unwrap() + 1);
    let stub = StubSsh::new(json!({}));
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(stub.dir.path().join("calls.jsonl"))
        .unwrap();
    writeln!(log, "{logged}").unwrap();
    writeln!(log, "{stale}").unwrap();
    drop(log);
    assert!(
        alive(&logged),
        "the logged sentinel matches its own start key"
    );
    assert!(
        !alive(&stale),
        "a pid holding another start key is not the logged stub"
    );

    drop(stub);
    wait_until(
        "teardown to kill the logged stub",
        Duration::from_secs(10),
        || owned.0.try_wait().unwrap().is_some(),
    );
    assert!(
        reused.0.try_wait().unwrap().is_none(),
        "teardown must not signal a process whose start key differs from the log"
    );
}

/// Startup and reaping are liveness guards, so allow the same scheduling
/// slack as the request that owns the ssh child.
fn wait_until(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn port(server: &Server) -> u16 {
    server.origin.rsplit(':').next().unwrap().parse().unwrap()
}

/// Write `hosts.toml` schema v1 with `(name, machine_id, ssh, task_prefix)` rows.
pub(super) fn write_hosts(fixture: &Fixture, entries: &[(&str, &str, &str, &str)]) {
    let mut text = String::from("schema_version = 1\n");
    for (name, machine_id, ssh, prefix) in entries {
        text.push_str(&format!(
            "\n[[hosts]]\nname = \"{name}\"\nmachine_id = \"{machine_id}\"\nssh = \"{ssh}\"\ntask_prefix = \"{prefix}\"\n"
        ));
    }
    fs::write(fixture.global.join("hosts.toml"), text).unwrap();
}

/// Register the standard remote host in an isolated local fixture.
fn local_for(remote: &Fixture) -> Fixture {
    let local = Fixture::new();
    write_hosts(
        &local,
        &[("hostb", &remote.machine_id(), "hostb-ssh", "HB")],
    );
    local
}

/// Start a local dashboard with an attached tunnel to the given host.
fn attached_dashboard(
    remote: &Fixture,
    remote_port: u16,
    operator: bool,
) -> (Fixture, StubSsh, Server) {
    let local = local_for(remote);
    let stub = StubSsh::new(json!({"hostb-ssh": {"attach": remote_port, "spawn": null}}));
    let server = local.server_with_path(operator, stub.bin());
    (local, stub, server)
}

/// A dashboard from before `/api/hosts`: healthy, and 404 for everything else.
fn old_dashboard() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    serve_dashboard(listener, None);
    port
}

/// Answer `/healthz` with 200, `/api/hosts?probe=false` with `identity` (404
/// without one) and everything else with 404. Returns the connection count.
fn serve_dashboard(listener: TcpListener, identity: Option<Value>) -> Arc<AtomicUsize> {
    let connections = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&connections);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let request = &buf[..n];
            let (status, body) = match &identity {
                _ if request.starts_with(b"GET /healthz ") => ("200 OK", String::new()),
                Some(identity) if request.starts_with(b"GET /api/hosts?probe=false ") => {
                    ("200 OK", identity.to_string())
                }
                _ => ("404 Not Found", String::new()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    connections
}

/// A graceful shutdown must stop every SSH child owned by the dashboard.
fn assert_shutdown(server: &mut Server, calls: &[Value]) {
    assert!(server.terminate().success());
    for call in calls {
        assert!(
            !alive(call),
            "graceful shutdown stops every owned ssh child"
        );
    }
}

/// The local port a stub call was told to forward (`-L 127.0.0.1:<port>:…`).
fn forwarded_port(call: &Value) -> u16 {
    let argv: Vec<&str> = call["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    let spec = argv[argv.iter().position(|arg| *arg == "-L").unwrap() + 1];
    spec.split(':').nth(1).unwrap().parse().unwrap()
}

/// Take `port` before the held `ssh` binds it. A parallel process can hold a
/// just-released port briefly, so wait for it to let go; one that keeps the
/// port makes `ssh` lose it just the same, and there is nothing to hold.
fn hold_port(port: u16) -> Option<TcpListener> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            Ok(listener) => return Some(listener),
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                if Instant::now() >= deadline {
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("hold reserved port {port}: {error}"),
        }
    }
}

/// The `ssh` call that holds the one open forward, proven from the stub's bind
/// records. A local port collision makes the product start `ssh` again on a
/// fresh port, so one tunnel may take several starts: every start reports its
/// bind, each earlier one lost its port (EADDRINUSE) and only the last bound.
fn bound_call(stub: &StubSsh) -> Value {
    let calls = stub.calls();
    let events = stub.bind_events();
    assert_eq!(
        events.len(),
        calls.len(),
        "every ssh start reports its bind: {calls:?} {events:?}"
    );
    let (bound, earlier) = calls.split_last().expect("an ssh start");
    let errno = |call: &Value| {
        let event = events.iter().find(|event| event["pid"] == call["pid"]);
        event.expect("a bind record for every ssh start")["errno"].clone()
    };
    assert!(
        errno(bound).is_null(),
        "the last ssh start holds the forward: {events:?}"
    );
    for call in earlier {
        assert_eq!(
            errno(call),
            json!(libc::EADDRINUSE),
            "an earlier ssh start only lost its port to another listener: {events:?}"
        );
    }
    bound.clone()
}

/// B's task with an HTML artifact, which the dashboard serves as a sandboxed download.
fn seed_task(fixture: &Fixture) -> String {
    let task = task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: "Remote task".into(),
            description: "Lives on B.".into(),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    task::update_task_with_identity(
        &fixture.runtime,
        &task.id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact {
                path: "reports/page.html".into(),
                media_type: "text/html; charset=utf-8".into(),
                content: b"<p>remote artifact</p>".to_vec(),
                created_by: None,
            }],
            ..Default::default()
        },
        Some("codex".into()),
        Some(TEST_CODEX_MODEL.into()),
    )
    .unwrap();
    task.id
}

fn log_line(step: &str) -> String {
    format!(
        "{}\n",
        json!({
            "timestamp":"2026-10-08T01:00:00Z", "level":"INFO", "target":"orbit.job.step_started",
            "fields":{"job_run_id":"host-forward","step_id":step},
        })
    )
}

/// Read SSE events until one carries `step`; the request timeout bounds it.
fn await_event(reader: &mut BufReader<Response>, step: &str) {
    loop {
        let mut line = String::new();
        assert!(
            reader
                .read_line(&mut line)
                .expect("SSE line within timeout")
                > 0,
            "SSE stream ended before {step}"
        );
        if line.starts_with("data:") && line.contains(step) {
            return;
        }
    }
}

fn comments(server: &Server, id: &str) -> usize {
    json_ok(server.get(&format!("/api/tasks/{id}{WS}")))["comments"]
        .as_array()
        .unwrap()
        .len()
}

#[test]
fn proposed_creation_forward_preserves_frozen_owner_target_and_receipt() {
    isolated(
        "host_forward::proposed_creation_forward_preserves_frozen_owner_target_and_receipt",
        || {
            let owner = Fixture::host("hostb", "HB");
            if !owner.has_forward_socket() {
                return;
            }
            let owner_server = owner.server(true);
            let (local, stub, server) = attached_dashboard(&owner, port(&owner_server), true);
            let rows = json_ok(server.get("/api/on/hostb/workspaces"));
            let body = json!({
                "request_id": "forwarded-proposal", "binding": rows[0]["creation_binding"],
                "title": "Proposal on selected host", "description": "Forward preserves JSON request identity",
                "complexity": "medium", "acceptance_criteria": ["Only the selected owner stores one task"],
            });
            let path = "/api/on/hostb/tasks/create?workspace=ws_http_fixture";
            let receipt = json_ok(server.send("POST", path, body.clone()));
            assert!(receipt["id"].as_str().unwrap().starts_with("HB-"));
            assert_eq!(json_ok(server.send("POST", path, body.clone())), receipt);
            let readonly = local.server_with_path(false, stub.bin());
            let refusal = readonly.send("POST", path, body.clone());
            assert_eq!(refusal.status().as_u16(), 403);
            assert!(refusal.json::<Value>().unwrap().get("id").is_none());
            // Sending the frozen remote body to this host cannot fall back to its
            // local workspace, even though both fixture catalogs use the same ID.
            assert!(
                !server
                    .send("POST", "/api/tasks/create?workspace=ws_http_fixture", body)
                    .status()
                    .is_success()
            );
            assert!(task::list_tasks(local.runtime.stored()).unwrap().is_empty());
            assert_eq!(task::list_tasks(owner.runtime.stored()).unwrap().len(), 1);
        },
    );
}

/// Browser fetch must decode the gzip that crosses both dashboard servers.
#[test]
fn gzip_forward_negotiates_upstream_and_preserves_encoding_and_vary() {
    isolated(
        "host_forward::gzip_forward_negotiates_upstream_and_preserves_encoding_and_vary",
        || {
            let b = Fixture::host("hostb", "HB");
            let b_server = b.server(false);
            let identity = json_ok(b_server.get("/api/hosts?probe=false")).to_string();
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let remote_port = listener.local_addr().unwrap().port();
            // A remote stub exposes the received negotiation in its JSON.
            // One route is pre-encoded; the other models an older dashboard.
            thread::spawn(move || {
                for stream in listener.incoming() {
                    // A tunnel readiness probe can connect and close without
                    // sending a request. That connection must not kill the
                    // only serving thread: every later forwarded request
                    // would then be refused. Serve each connection
                    // best-effort and keep accepting.
                    let Ok(mut stream) = stream else { continue };
                    if stream
                        .set_read_timeout(Some(Duration::from_secs(10)))
                        .is_err()
                    {
                        continue;
                    }
                    let Ok(clone) = stream.try_clone() else {
                        continue;
                    };
                    let mut reader = BufReader::new(clone);
                    let mut first = String::new();
                    if !matches!(reader.read_line(&mut first), Ok(1..)) {
                        continue;
                    }
                    let mut encoding = String::new();
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        if line == "\r\n" || line.is_empty() {
                            break;
                        }
                        if let Some((name, value)) = line.split_once(':')
                            && name.eq_ignore_ascii_case("accept-encoding")
                        {
                            encoding = value.trim().to_string();
                        }
                    }
                    let mut extra_headers = String::new();
                    let body = if first.starts_with("GET /healthz ") {
                        Vec::new()
                    } else if first.starts_with("GET /api/hosts?") {
                        identity.as_bytes().to_vec()
                    } else {
                        let json = serde_json::to_vec(&json!({
                            "accept_encoding": encoding,
                            "message": "remote JSON payload".repeat(100),
                        }))
                        .unwrap();
                        extra_headers.push_str("Vary: Accept\r\nVary: Accept-Encoding\r\n");
                        if first.starts_with("GET /api/encoded?") {
                            extra_headers.push_str("Content-Encoding: gzip\r\n");
                            let mut gzip = flate2::write::GzEncoder::new(
                                Vec::new(),
                                flate2::Compression::default(),
                            );
                            gzip.write_all(&json).unwrap();
                            gzip.finish().unwrap()
                        } else {
                            json
                        }
                    };
                    // The peer may have closed after the headers (a probe
                    // that only needs the status line). A broken pipe on
                    // one connection is not a fixture failure.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(&body);
                }
            });
            // A readiness probe that connects and closes without a request
            // must not take the remote stub down before the real requests.
            drop(TcpStream::connect((Ipv4Addr::LOCALHOST, remote_port)).unwrap());
            drop(TcpStream::connect((Ipv4Addr::LOCALHOST, remote_port)).unwrap());
            let (_a, _stub, a_server) = attached_dashboard(&b, remote_port, false);
            for route in ["encoded", "legacy"] {
                let response = a_server
                    .request("GET", &format!("/api/on/hostb/{route}{WS}"))
                    .header("accept-encoding", "gzip")
                    .send()
                    .unwrap();
                assert_eq!(response.status(), 200);
                assert_eq!(response.headers()["content-encoding"], "gzip");
                assert!(response.headers().get("content-length").is_none());
                let vary: Vec<_> = response
                    .headers()
                    .get_all("vary")
                    .iter()
                    .map(|value| value.to_str().unwrap())
                    .collect();
                assert_eq!(vary, ["Accept", "Accept-Encoding"]);
                let bytes = response.bytes().unwrap();
                let mut decoded = Vec::new();
                flate2::read::GzDecoder::new(bytes.as_ref())
                    .read_to_end(&mut decoded)
                    .unwrap();
                let value: Value =
                    serde_json::from_slice(&decoded).expect("one gzip decoding yields JSON");
                assert_eq!(
                    value["accept_encoding"], "gzip",
                    "negotiation crosses the SSH hop"
                );
                assert_eq!(value["message"], "remote JSON payload".repeat(100));
            }
            let response = a_server.get(&format!("/api/on/hostb/legacy{WS}"));
            assert!(response.headers().get("content-encoding").is_none());
            assert_eq!(json_ok(response)["accept_encoding"], "");
        },
    );
}

#[test]
fn reads_through_the_forward_match_the_remote_dashboard() {
    isolated(
        "host_forward::reads_through_the_forward_match_the_remote_dashboard",
        || {
            let b = Fixture::host("hostb", "HB");
            let task = seed_task(&b);
            b.job("remote-job");
            let run = b.seed_run("jrun-remote", "remote-job", JobRunState::Success);
            let b_server = b.server(false);
            let (_a, stub, a_server) = attached_dashboard(&b, port(&b_server), false);

            for path in [
                "/workspaces".to_string(),
                format!("/tasks{WS}"),
                format!("/tasks/{task}{WS}"),
                format!("/runs/{}{WS}", run.run_id),
            ] {
                assert_eq!(
                    json_ok(a_server.get(&format!("/api/on/hostb{path}"))),
                    json_ok(b_server.get(&format!("/api{path}"))),
                    "{path} through A matches B direct"
                );
            }
            // The resource sample is live, so compare what does not move.
            let forwarded = json_ok(a_server.get("/api/on/HOSTB/host/resources"));
            let direct = json_ok(b_server.get("/api/host/resources"));
            assert_eq!(forwarded["thresholds"], direct["thresholds"]);
            assert_eq!(forwarded["disk"]["path"], direct["disk"]["path"]);

            let artifact = format!("/tasks/{task}/artifacts/reports/page.html{WS}");
            let forwarded = a_server.get(&format!("/api/on/{}{artifact}", b.machine_id()));
            let direct = b_server.get(&format!("/api{artifact}"));
            assert_eq!(forwarded.status(), 200);
            for name in [
                "content-type",
                "content-disposition",
                "content-security-policy",
            ] {
                assert_eq!(
                    forwarded.headers().get(name),
                    direct.headers().get(name),
                    "artifact {name} survives the forward"
                );
            }
            assert_eq!(
                forwarded.headers()["content-security-policy"],
                "sandbox; default-src 'none'"
            );
            assert_eq!(forwarded.bytes().unwrap(), direct.bytes().unwrap());

            let stream = a_server
                .request("GET", "/api/on/hostb/log/stream?from=0")
                .header("accept-encoding", "gzip")
                .timeout(Duration::from_secs(20))
                .send()
                .unwrap();
            assert_eq!(stream.status(), 200);
            assert_eq!(stream.headers()["content-type"], "text/event-stream");
            assert!(stream.headers().get("content-encoding").is_none());
            let mut stream = BufReader::new(stream);
            let mut log = OpenOptions::new()
                .create(true)
                .append(true)
                .open(b.path("process.log"))
                .unwrap();
            log.write_all(log_line("appended-on-b").as_bytes()).unwrap();
            await_event(&mut stream, "appended-on-b");
            drop(stream);

            // The change stream is SSE too: B's notices cross the forward
            // uncompressed, including a write made outside B's dashboard.
            let events = a_server
                .request("GET", &format!("/api/on/hostb/events/stream{WS}"))
                .header("accept-encoding", "gzip")
                .timeout(Duration::from_secs(60))
                .send()
                .unwrap();
            assert_eq!(events.status(), 200);
            assert_eq!(events.headers()["content-type"], "text/event-stream");
            assert!(events.headers().get("content-encoding").is_none());
            let mut events = BufReader::new(events);
            await_event(&mut events, r#""kind":"drain""#);
            task::update_task_as_human(
                &b.runtime,
                &task,
                TaskUpdateParams {
                    status: Some(TaskStatus::InProgress),
                    ..Default::default()
                },
                "test operator".into(),
            )
            .unwrap();
            await_event(&mut events, &format!(r#""id":"{task}""#));
            drop(events);

            let local = json_ok(a_server.get(&format!("/api/tasks{WS}")));
            assert_ne!(
                local,
                json_ok(b_server.get(&format!("/api/tasks{WS}"))),
                "A's own /api still answers from A"
            );
            assert_eq!(
                json_ok(a_server.get(&format!("/api/on/http-fixture/tasks{WS}"))),
                local,
                "the serving host's own name is answered locally"
            );

            let state = json_ok(a_server.get("/api/hosts/hostb/connection"));
            assert_eq!(state["reachable"], true, "{state}");
            assert_eq!(state["origin"], "attached");
            assert_eq!(state["machine_id"], b.machine_id().as_str());
            assert_eq!(state["skew"], false, "{state}");
            assert!(state["binary_version"].as_str().is_some(), "{state}");

            let calls = stub.calls();
            assert_eq!(calls.len(), 1, "every read shares one tunnel: {calls:?}");
            assert_eq!(calls[0]["mode"], "attach");
            assert_eq!(
                calls[0]["command"], "",
                "attach mode sends no remote command"
            );
        },
    );
}

#[test]
fn machine_id_forward_does_not_route_to_a_colliding_name() {
    isolated(
        "host_forward::machine_id_forward_does_not_route_to_a_colliding_name",
        || {
            let b = Fixture::host("hostb", "HB");
            if !b.has_forward_socket() {
                return;
            }
            let id = b.machine_id();
            let socket_dir = b.path(".orbit/run/fw-00000001");
            fs::create_dir_all(&socket_dir).unwrap();
            fs::set_permissions(&socket_dir, fs::Permissions::from_mode(0o700)).unwrap();
            let socket_path = socket_dir.join("s");
            let unix_listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
            thread::spawn(move || {
                for stream in unix_listener.incoming() {
                    let Ok(mut stream) = stream else { break };
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                    let Ok(clone) = stream.try_clone() else {
                        continue;
                    };
                    let mut reader = BufReader::new(clone);
                    let mut first = String::new();
                    if !matches!(reader.read_line(&mut first), Ok(1..)) {
                        continue;
                    }
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) if line == "\r\n" || line.is_empty() => break,
                            Ok(_) => {}
                        }
                    }
                    let body = json!({"destination": "replica"}).to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            let identity = json!({
                "hosts": [{
                    "local": true,
                    "machine_id": id,
                    "write_socket": socket_path.to_str().unwrap(),
                }]
            })
            .to_string();
            let remote = serve_routes(identity, Vec::new());
            // The serving host's name may equal the replica's ID.
            let a = Fixture::host(&id, "HA");
            write_hosts(&a, &[("hostb", &id, "hostb-ssh", "HB")]);
            let stub = StubSsh::new(json!({"hostb-ssh": {"attach": remote, "spawn": null}}));
            let server = a.server_with_path(true, stub.bin());
            let path = format!("/api/on-id/{id}/workflows/auto{WS}");
            let body = json!({"for_duration": "1h", "pull": "owner/workspace"});
            let ambiguous = format!("/api/on/{id}/workflows/auto{WS}");
            error_code(
                server.send("POST", &ambiguous, body.clone()),
                409,
                "ambiguous_destination",
            );
            assert!(stub.calls().is_empty(), "ambiguity must precede SSH");
            assert_eq!(
                json_ok(server.send("POST", &path, body.clone()))["destination"],
                "replica"
            );
            drop(server);

            // A removed ID must not fall back to the serving host's name.
            write_hosts(&a, &[]);
            let server = a.server_with_path(true, stub.bin());
            error_code(server.send("POST", &path, body), 404, "unknown_host");
        },
    );
}

#[test]
fn fetch_metadata_blocks_cross_site_gets_before_host_side_effects() {
    isolated(
        "host_forward::fetch_metadata_blocks_cross_site_gets_before_host_side_effects",
        || {
            let b = Fixture::host("hostb", "HB");
            let b_server = b.server(false);
            let (_a, stub, server) = attached_dashboard(&b, port(&b_server), false);

            for path in [format!("/api/on/hostb/tasks{WS}"), "/api/hosts".to_string()] {
                let response = server
                    .request("GET", &path)
                    .header("sec-fetch-site", "cross-site")
                    .send()
                    .unwrap();
                assert_eq!(response.status(), 403, "cross-site GET {path}");
                assert!(stub.calls().is_empty(), "{path} starts no SSH probe");
            }

            let dashboard = server
                .request("GET", &format!("/api/on/hostb/tasks{WS}"))
                .header("origin", &server.origin)
                .header("sec-fetch-site", "same-origin")
                .send()
                .unwrap();
            assert_eq!(dashboard.status(), 200);
            let _: Value = dashboard.json().unwrap();
            bound_call(&stub); // The same-origin dashboard GET opened one tunnel.

            let cli = json_ok(server.get("/api/hosts?probe=false"));
            assert!(
                cli["hosts"].is_array(),
                "CLI GET without Fetch Metadata works"
            );
        },
    );
}

#[test]
fn forwarded_writes_need_the_operator_session() {
    isolated(
        "host_forward::forwarded_writes_need_the_operator_session",
        || {
            let b = Fixture::host("hostb", "HB");
            if !b.has_forward_socket() {
                return;
            }
            let task = seed_task(&b);
            let b_server = b.server(false);
            let a = local_for(&b);
            let stub =
                StubSsh::new(json!({"hostb-ssh": {"attach": port(&b_server), "spawn": null}}));
            let comment = format!("/api/on/hostb/tasks/{task}/comments{WS}");
            let body = json!({"message": "from A"});

            let agent = a.server_with_path(false, stub.bin());
            for (origin, label) in [
                (Some("http://evil.example"), "cross-origin"),
                (None, "no Origin"),
            ] {
                let mut request = agent.request("POST", &comment).json(&body);
                if let Some(origin) = origin {
                    request = request.header("origin", origin);
                }
                assert_eq!(request.send().unwrap().status(), 403, "{label}");
            }
            assert!(stub.calls().is_empty(), "the origin guard runs before ssh");
            let denied = error_code(
                agent.send("POST", &comment, body.clone()),
                403,
                "authorization_denied",
            );
            assert_eq!(denied["operation"], "host.forward", "{denied}");
            assert!(stub.calls().is_empty(), "a denied write starts no ssh");
            assert_eq!(comments(&b_server, &task), 0, "B records nothing");
            json_ok(agent.get(&format!("/api/on/hostb/tasks{WS}")));
            let refused = json_ok(agent.get("/api/hosts/hostb/connection"));
            assert_eq!(refused["forward_writes"]["authorized"], false, "{refused}");
            assert!(
                refused["forward_writes"]["reason"]
                    .as_str()
                    .is_some_and(|reason| !reason.is_empty()),
                "a refused session is told why: {refused}"
            );
            drop(agent);

            let operator = a.server_with_path(true, stub.bin());
            let allowed = json_ok(operator.get("/api/hosts/hostb/connection"));
            assert_eq!(allowed["forward_writes"]["authorized"], true, "{allowed}");
            // Without `--operator` on B, B binds no forward socket: reads still
            // work, and a forwarded write is refused before it is sent.
            json_ok(operator.get(&format!("/api/on/hostb/tasks{WS}")));
            let no_socket = error_code(
                operator.send("POST", &comment, body.clone()),
                403,
                "forward_socket_unavailable",
            );
            assert!(
                no_socket["error"]
                    .as_str()
                    .is_some_and(|message| message.contains("orbit web serve --operator")),
                "{no_socket}"
            );
            assert_eq!(comments(&b_server, &task), 0, "B records nothing");
            drop(operator);
            drop(b_server);

            let b_operator = b.server(true);
            let stub =
                StubSsh::new(json!({"hostb-ssh": {"attach": port(&b_operator), "spawn": null}}));
            let operator = a.server_with_path(true, stub.bin());
            json_ok(operator.send("POST", &comment, body));
            assert_eq!(comments(&b_operator, &task), 1, "the comment lands on B");
        },
    );
}

/// A read-only session's forward refuses each of the three Friction edits (the
/// status pill, the tags editor and Resolve) with the established refusal and
/// starts no ssh, so the remote's record stays as it was.
#[test]
fn read_only_forward_refuses_each_friction_edit() {
    isolated(
        "host_forward::read_only_forward_refuses_each_friction_edit",
        || {
            let b = Fixture::host("hostb", "HB");
            let b_server = b.server(true);
            let created = json_ok(b_server.send(
                "POST",
                &format!("/api/frictions{WS}"),
                json!({"body": "Remote friction", "tags": ["docs"]}),
            ));
            let id = created["id"].as_str().unwrap().to_string();
            let (_a, stub, agent) = attached_dashboard(&b, port(&b_server), false);

            let path = format!("/api/on/hostb/frictions/{id}{WS}");
            let resolve = format!("/api/on/hostb/frictions/{id}/resolve{WS}");
            for (method, target, body) in [
                ("PATCH", &path, json!({"status": "triaged"})),
                ("PATCH", &path, json!({"tags": ["tooling"]})),
                ("POST", &resolve, json!({})),
            ] {
                let denied = error_code(
                    agent.send(method, target, body.clone()),
                    403,
                    "authorization_denied",
                );
                assert_eq!(denied["operation"], "host.forward", "{method} {denied}");
            }
            assert!(stub.calls().is_empty(), "a denied write starts no ssh");

            let unchanged = json_ok(b_server.get(&format!("/api/frictions/{id}{WS}")));
            assert_eq!(unchanged["status"], created["status"], "{unchanged}");
            assert_eq!(unchanged["tags"], created["tags"], "{unchanged}");
            let refused = json_ok(agent.get("/api/hosts/hostb/connection"));
            assert_eq!(refused["forward_writes"]["authorized"], false, "{refused}");
        },
    );
}

/// A reused forward must refuse a write when its identity can no longer be verified.
/// With `collide`, the first `ssh` loses its local port, so opening the tunnel
/// takes a second start.
fn reused_tunnel_scenario(collide: bool) {
    isolated(
        if collide {
            "host_forward::reused_tunnel_after_a_port_collision_refuses_write_without_machine_id"
        } else {
            "host_forward::reused_tunnel_refuses_write_when_identity_loses_machine_id"
        },
        move || {
            let a = Fixture::new();
            let b = Fixture::host("hostb", "HB");
            let machine_id = b.machine_id();
            let invalid = Arc::new(AtomicBool::new(false));
            let mutations = Arc::new(AtomicUsize::new(0));
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let remote_port = listener.local_addr().unwrap().port();
            let flag = Arc::clone(&invalid);
            let writes = Arc::clone(&mutations);
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { break };
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let request = &buf[..n];
                    let body = if request.starts_with(b"GET /api/hosts?probe=false ") {
                        if flag.load(Ordering::SeqCst) {
                            json!({"hosts": [{"local": true}]})
                        } else {
                            json!({"hosts": [{"local": true, "machine_id": machine_id}]})
                        }
                    } else {
                        if request.starts_with(b"POST ") {
                            writes.fetch_add(1, Ordering::SeqCst);
                        }
                        json!({})
                    };
                    let body = body.to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            write_hosts(&a, &[("hostb", &b.machine_id(), "hostb-ssh", "HB")]);
            let stub = StubSsh::new(json!({"hostb-ssh": {
                "attach": remote_port, "bind_gate": collide.then_some("first"),
            }}));
            let server = a.server_with_path(true, stub.bin());
            // The listener that takes the reserved port lives until the test ends.
            let _occupant = thread::scope(|scope| {
                let read = scope.spawn(|| server.get(&format!("/api/on/hostb/tasks{WS}")));
                let occupant = collide.then(|| {
                    wait_until("the held first ssh", SLOW_REQUEST, || {
                        !stub.calls().is_empty()
                    });
                    let first = stub.calls()[0].clone();
                    let reserved = forwarded_port(&first);
                    let listener = hold_port(reserved);
                    let release = format!("release-{}", first["pid"].as_i64().unwrap());
                    fs::write(stub.bin().join(release), "").unwrap();
                    listener
                });
                json_ok(read.join().unwrap());
                occupant
            });
            let tunnel = bound_call(&stub);
            let opened = stub.calls().len();
            if collide {
                assert!(opened > 1, "the held port forced another ssh start");
            }
            invalid.store(true, Ordering::SeqCst);
            let response = error_code(
                server.send(
                    "POST",
                    &format!("/api/on/hostb/tasks/anything/comments{WS}"),
                    json!({"message": "refused"}),
                ),
                502,
                "unreachable_destination",
            );
            let message = response["error"].as_str().unwrap();
            assert!(message.contains("did not close the tunnel"), "{message}");
            assert_eq!(mutations.load(Ordering::SeqCst), 0);
            assert_eq!(
                stub.calls().len(),
                opened,
                "no second transport was started"
            );
            json_ok(server.get(&format!("/api/on/hostb/tasks{WS}")));
            assert_eq!(stub.calls().len(), opened, "the existing tunnel was reused");
            assert!(alive(&tunnel));
        },
    );
}

#[test]
fn reused_tunnel_refuses_write_when_identity_loses_machine_id() {
    reused_tunnel_scenario(false);
}

/// Deterministic form of the port race: the test holds the reserved port
/// before the first `ssh` binds it.
#[test]
fn reused_tunnel_after_a_port_collision_refuses_write_without_machine_id() {
    reused_tunnel_scenario(true);
}

/// Models a rolling upgrade while preserving the attached TCP endpoint.
#[test]
fn attached_tunnel_refreshes_write_capability_before_each_mutation() {
    isolated(
        "host_forward::attached_tunnel_refreshes_write_capability_before_each_mutation",
        || {
            let a = Fixture::new();
            let b = Fixture::host("hostb", "HB");
            if !b.has_forward_socket() {
                return;
            }
            let b_server = b.server(true);
            let a_task = seed_task(&a);
            let b_task = seed_task(&b);
            let identity = json_ok(b_server.get("/api/hosts?probe=false"));
            let mut old_identity = identity.clone();
            let local = old_identity["hosts"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|row| row["local"] == true)
                .unwrap();
            local.as_object_mut().unwrap().remove("write_socket");
            let advertised = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&advertised);
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let proxy_port = listener.local_addr().unwrap().port();
            let destination = port(&b_server);
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { break };
                    let flag = Arc::clone(&flag);
                    let old_identity = old_identity.clone();
                    let identity = identity.clone();
                    thread::spawn(move || {
                        let mut first = Vec::new();
                        let mut byte = [0];
                        while stream.read_exact(&mut byte).is_ok() {
                            first.push(byte[0]);
                            if byte[0] == b'\n' || first.len() > 4096 {
                                break;
                            }
                        }
                        if first.starts_with(b"GET /api/hosts?probe=false ") {
                            let mut headers = Vec::new();
                            while stream.read_exact(&mut byte).is_ok() {
                                headers.push(byte[0]);
                                if headers.ends_with(b"\r\n\r\n") || headers.len() > 8192 {
                                    break;
                                }
                            }
                            let body = if flag.load(Ordering::SeqCst) {
                                identity.to_string()
                            } else {
                                old_identity.to_string()
                            };
                            let _ = write!(
                                stream,
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                        } else if let Ok(mut upstream) =
                            TcpStream::connect((Ipv4Addr::LOCALHOST, destination))
                        {
                            if upstream.write_all(&first).is_err() {
                                return;
                            }
                            let Ok(mut input) = stream.try_clone() else {
                                return;
                            };
                            let Ok(mut output) = upstream.try_clone() else {
                                return;
                            };
                            thread::spawn(move || {
                                let _ = std::io::copy(&mut input, &mut output);
                                let _ = output.shutdown(std::net::Shutdown::Write);
                            });
                            let _ = std::io::copy(&mut upstream, &mut stream);
                        }
                    });
                }
            });
            write_hosts(&a, &[("hostb", &b.machine_id(), "hostb-ssh", "HB")]);
            let stub = StubSsh::new(json!({"hostb-ssh": {"attach": proxy_port}}));
            let a_server = a.server_with_path(true, stub.bin());
            let body = json!({"message": "rolling upgrade"});
            let local_path = format!("/api/tasks/{a_task}/comments{WS}");
            let remote_path = format!("/api/tasks/{b_task}/comments{WS}");
            let forwarded = format!("/api/on/hostb/tasks/{b_task}/comments{WS}");
            let callers = |fixture: &Fixture, task: &str| {
                orbit_core::app::audit::list_audit_events(
                    fixture.runtime.stored(),
                    None,
                    Some("task.mutation".into()),
                    None,
                    None,
                    20,
                )
                .unwrap()
                .into_iter()
                .filter(|row| {
                    row.target_id.as_deref() == Some(task)
                        && row.subcommand.as_deref() == Some("comment")
                })
                .map(|row| row.origin_session_id.unwrap())
                .collect::<Vec<_>>()
            };
            json_ok(a_server.send("POST", &local_path, body.clone()));
            let a_session = callers(&a, &a_task).pop().unwrap();
            json_ok(b_server.send("POST", &remote_path, body.clone()));
            let b_session = callers(&b, &b_task).pop().unwrap();
            json_ok(a_server.get(&format!("/api/on/hostb/tasks{WS}")));
            assert_eq!(
                stub.calls().len(),
                1,
                "the attached TCP tunnel is established"
            );
            let refused = error_code(
                a_server.send("POST", &forwarded, body.clone()),
                403,
                "forward_socket_unavailable",
            );
            assert!(
                refused["error"]
                    .as_str()
                    .is_some_and(|message| message.contains("orbit web serve --operator")),
                "{refused}"
            );
            assert_eq!(
                stub.calls().len(),
                1,
                "refused before spawning a private forward"
            );
            assert_eq!(callers(&b, &b_task), vec![b_session.clone()]);
            json_ok(a_server.get(&format!("/api/on/hostb/tasks{WS}")));
            advertised.store(true, Ordering::SeqCst);
            json_ok(a_server.send("POST", &forwarded, body));
            let mut actual = callers(&b, &b_task);
            actual.sort();
            let mut expected = vec![b_session, a_session];
            expected.sort();
            assert_eq!(
                actual, expected,
                "each comment has exactly one audit event from its transport's session"
            );
            assert_eq!(comments(&b_server, &b_task), 2);
            assert_eq!(
                stub.calls()
                    .iter()
                    .filter(|call| call["argv"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|arg| arg.as_str().is_some_and(|s| s.starts_with("127.0.0.1:"))))
                    .count(),
                1,
                "the original TCP tunnel stays attached"
            );
        },
    );
}

#[test]
fn forwarded_task_audit_follows_the_private_transport() {
    isolated(
        "host_forward::forwarded_task_audit_follows_the_private_transport",
        || {
            let a = Fixture::new();
            let b = Fixture::host("hostb", "HB");
            if !b.has_forward_socket() {
                return;
            }
            let mut b_server = b.server(true);
            write_hosts(&a, &[("hostb", &b.machine_id(), "hostb-ssh", "HB")]);
            let stub = StubSsh::new(json!({"hostb-ssh": {"attach": port(&b_server)}}));
            let mut a_server = a.server_with_path(true, stub.bin());
            let a_task = seed_task(&a);
            let b_task = seed_task(&b);
            let body = json!({"message": "Attribution check"});

            let write = |server: &Server, path: &str| {
                json_ok(
                    server
                        .request("POST", path)
                        .header("origin", &server.origin)
                        .header("x-orbit-forwarded-session", "web-operator-1-2-3")
                        .header("x-orbit-web-caller", "legacy-test-metadata")
                        .json(&body)
                        .send()
                        .unwrap(),
                );
            };
            let callers = |fixture: &Fixture, task: &str| {
                orbit_core::app::audit::list_audit_events(
                    fixture.runtime.stored(),
                    None,
                    Some("task.mutation".into()),
                    None,
                    None,
                    20,
                )
                .unwrap()
                .into_iter()
                .filter(|row| {
                    row.target_id.as_deref() == Some(task)
                        && row.subcommand.as_deref() == Some("comment")
                })
                .map(|row| {
                    let caller = row.origin_session_id.expect("operator session in audit");
                    let args: Value = serde_json::from_str(&row.arguments_json.unwrap()).unwrap();
                    assert_eq!(args["caller"], caller);
                    caller
                })
                .collect::<Vec<_>>()
            };

            json_ok(a_server.send(
                "POST",
                &format!("/api/tasks/{a_task}/comments{WS}"),
                body.clone(),
            ));
            let a_session = callers(&a, &a_task).pop().unwrap();
            write(
                &a_server,
                &format!("/api/on-id/{}/tasks/{a_task}/comments{WS}", a.machine_id()),
            );
            assert_eq!(callers(&a, &a_task), vec![a_session.clone(); 2]);

            json_ok(b_server.send(
                "POST",
                &format!("/api/tasks/{b_task}/comments{WS}"),
                body.clone(),
            ));
            let b_session = callers(&b, &b_task).pop().unwrap();
            write(&b_server, &format!("/api/tasks/{b_task}/comments{WS}"));
            assert_eq!(callers(&b, &b_task), vec![b_session.clone(); 2]);

            let hosts = json_ok(b_server.get("/api/hosts?probe=false"));
            let socket = hosts["hosts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["local"] == true)
                .unwrap()["write_socket"]
                .as_str()
                .unwrap();
            let private_client = reqwest::blocking::Client::builder()
                .unix_socket(Path::new(socket))
                .timeout(SLOW_REQUEST)
                .build()
                .unwrap();
            for metadata in [None, Some("web-operator-")] {
                let mut request = private_client
                    .post(format!(
                        "{}/api/tasks/{b_task}/comments{WS}",
                        b_server.origin
                    ))
                    .header("origin", &b_server.origin)
                    .json(&body);
                if let Some(metadata) = metadata {
                    request = request.header("x-orbit-forwarded-session", metadata);
                }
                json_ok(request.send().unwrap());
            }
            assert_eq!(callers(&b, &b_task), vec![b_session.clone(); 4]);

            let forwarded = format!("/api/on/hostb/tasks/{b_task}/comments{WS}");
            write(&a_server, &forwarded);
            let mut recorded = callers(&b, &b_task);
            recorded.sort();
            let mut expected = vec![b_session.clone(); 4];
            expected.push(a_session.clone());
            expected.sort();
            assert_eq!(recorded, expected);

            let response = a_server.send(
                "POST",
                &format!("/api/on/hostb/plugins/sample/pages/overview/actions/run{WS}"),
                json!({"tool": "mutate", "input": {}}),
            );
            assert_eq!(response.status(), 403);
            let page_rows = orbit_core::app::audit::list_audit_events_with_kind(
                b.runtime.stored(),
                None,
                None,
                Some("plugin.page_action".into()),
                None,
                None,
                10,
            )
            .unwrap();
            assert_eq!(
                page_rows.first().and_then(|row| row.session_id.as_deref()),
                Some(a_session.as_str())
            );

            let local_run = format!("{}/", a.path(".orbit/run").display());
            let remote_run = format!(":{}/", b.path(".orbit/run").display());
            assert!(
                stub.calls()
                    .iter()
                    .any(|call| call["argv"].as_array().unwrap().iter().any(|arg| {
                        arg.as_str().is_some_and(|arg| {
                            arg.starts_with(&local_run) && arg.contains(&remote_run)
                        })
                    }))
            );

            // Keep the workspace registry untouched by auditing only a refused
            // registration against a path that does not exist in the fixture.
            let registration = json!({
                "root": b.work.join("missing-replica"),
                "owner": a.machine_id(),
                "workspace": {
                    "id": "ws_preview",
                    "name": "preview",
                    "base_branch": "main",
                    "ship_mode": "pr",
                    "git_remote": "https://example.invalid/preview.git"
                },
                "dry_run": true,
            });
            for (server, path) in [
                (&b_server, "/api/workspaces"),
                (&a_server, "/api/on/hostb/workspaces"),
            ] {
                error_code(
                    server.send("POST", path, registration.clone()),
                    422,
                    "root_missing",
                );
            }
            let audit_path = orbit_config::resolved_audit_db_path(
                &orbit_common::Env::capture(),
                &orbit_config::ConfigRoots::global_only(&b.global),
            )
            .unwrap();
            let audit = Store::open_read_only(&audit_path).unwrap();
            let mut registration_callers: Vec<_> = audit
                .read()
                .unwrap()
                .audit_event()
                .list(&AuditEventFilter {
                    target_type: Some("workspace.register".into()),
                    ..Default::default()
                })
                .unwrap()
                .into_iter()
                .map(|row| {
                    let args: Value = serde_json::from_str(&row.arguments_json.unwrap()).unwrap();
                    args["caller"].as_str().unwrap().to_owned()
                })
                .collect();
            registration_callers.sort();
            let mut expected = vec![a_session, b_session];
            expected.sort();
            assert_eq!(registration_callers, expected);

            assert!(a_server.terminate().success());
            assert!(b_server.terminate().success());
        },
    );
}

#[test]
fn forward_failures_are_typed_and_bounded() {
    isolated(
        "host_forward::forward_failures_are_typed_and_bounded",
        || {
            let b = Fixture::host("hostb", "HB");
            let b_server = b.server(false);
            let old = old_dashboard();
            let a = Fixture::new();
            write_hosts(
                &a,
                &[
                    ("hostb", &b.machine_id(), "hostb-ssh", "HB"),
                    ("deadhost", "hm_deadhost", "dead-ssh", "HD"),
                    ("imposter", "hm_imposter", "imposter-ssh", "HI"),
                    ("oldhost", "hm_oldhost", "old-ssh", "HO"),
                ],
            );
            let stub = StubSsh::new(json!({
                "hostb-ssh": {"attach": port(&b_server), "spawn": null},
                "dead-ssh": {"exit": 255, "hold": true},
                "imposter-ssh": {"attach": port(&b_server), "spawn": null},
                "old-ssh": {"attach": old, "spawn": null},
            }));
            let a_server = a.server_with_path(false, stub.bin());

            let unknown = error_code(
                a_server.get(&format!("/api/on/nohost/tasks{WS}")),
                404,
                "unknown_host",
            );
            assert_eq!(unknown["host"], "nohost");
            assert!(stub.calls().is_empty(), "an unknown host starts no ssh");

            for path in [
                "/api/on/hostb/hosts",
                "/api/on/hostb/%68osts",
                "/api/on/hostb/on/hostc/tasks",
            ] {
                error_code(a_server.get(path), 400, "invalid_input");
            }
            assert!(stub.calls().is_empty(), "a refused path starts no ssh");

            let started = Instant::now();
            let origin = a_server.origin.clone();
            let dead = thread::spawn(move || {
                reqwest::blocking::Client::builder()
                    .no_proxy()
                    .timeout(SLOW_REQUEST)
                    .build()
                    .unwrap()
                    .get(format!("{origin}/api/on/deadhost/tasks"))
                    .send()
                    .unwrap()
            });
            wait_until("the dead host's ssh to start", SLOW_REQUEST, || {
                !stub.calls().is_empty()
            });
            // The dead host's ssh is held, so its request is still in flight here.
            json_ok(a_server.get(&format!("/api/tasks{WS}")));
            assert!(
                !dead.is_finished(),
                "the dead host's request was still in flight when the local request succeeded"
            );
            stub.release();
            let dead = error_code(dead.join().unwrap(), 502, "unreachable_destination");
            assert!(started.elapsed() < Duration::from_secs(20), "bounded");
            assert!(
                dead["error"].as_str().unwrap().contains("exit 255"),
                "{dead}"
            );
            assert_eq!(dead["host"], "deadhost");
            let state = json_ok(
                a_server
                    .request("GET", "/api/hosts/deadhost/connection")
                    .timeout(SLOW_REQUEST)
                    .send()
                    .unwrap(),
            );
            assert_eq!(state["reachable"], false, "{state}");
            assert_eq!(state["error"]["code"], "unreachable_destination", "{state}");

            let before = stub.calls().len();
            let mismatch = error_code(
                a_server.get("/api/on/imposter/workspaces"),
                409,
                "host_identity_mismatch",
            );
            assert_eq!(mismatch["host"], "imposter");
            let imposter = stub.calls()[before].clone();
            wait_until("the mismatched tunnel's ssh to exit", SLOW_REQUEST, || {
                !alive(&imposter)
            });

            error_code(
                a_server.get("/api/on/oldhost/workspaces"),
                409,
                "host_too_old",
            );
            json_ok(a_server.get("/api/on/hostb/workspaces"));
        },
    );
}

/// The reserved local port is released before ssh binds it. A healthy
/// dashboard that takes it first, reporting another machine, must never be
/// read as the tunnel: the request fails with ssh's own exit, not a 409.
/// With `preoccupied`, an unrelated counted listener already holds each
/// reserved port before the fixture tries to bind it, modelling the
/// parallel-process port race deterministically.
fn foreign_listener_scenario(preoccupied: bool) {
    isolated(
        if preoccupied {
            "host_forward::a_preoccupied_reserved_port_is_never_the_tunnel"
        } else {
            "host_forward::a_foreign_listener_on_the_reserved_port_is_never_the_tunnel"
        },
        move || {
            let a = Fixture::new();
            write_hosts(
                &a,
                &[
                    ("deadhost", "hm_deadhost", "dead-ssh", "HD"),
                    ("takenhost", "hm_takenhost", "taken-ssh", "HT"),
                ],
            );
            let behind = old_dashboard();
            // The same controlled interleaving covers an unrelated exit while
            // its port is occupied, and collision exhaustion. Neither may
            // trust a foreign dashboard or start a remote command.
            let stub = StubSsh::new(json!({
                "dead-ssh": {"exit": 255, "hold": true},
                "taken-ssh": {"attach": behind, "spawn": behind, "bind_gate": "every"},
            }));
            let a_server = a.server_with_path(false, stub.bin());
            let foreign_identity = json!({"hosts": [{"local": true, "machine_id": "hm_foreign"}]});

            for host in ["deadhost", "takenhost"] {
                let before = stub.calls().len();
                let origin = a_server.origin.clone();
                let request = thread::spawn(move || {
                    reqwest::blocking::Client::builder()
                        .no_proxy()
                        .timeout(SLOW_REQUEST)
                        .build()
                        .unwrap()
                        .get(format!("{origin}/api/on/{host}/workspaces"))
                        .send()
                        .unwrap()
                });
                let allocations = if host == "takenhost" { 3 } else { 1 };
                let mut foreign_probes = Vec::new();
                for allocation in 0..allocations {
                    wait_until(
                        &format!("{host}'s allocation {allocation}"),
                        SLOW_REQUEST,
                        || stub.calls().len() > before + allocation,
                    );
                    let call = stub.calls()[before + allocation].clone();
                    let reserved = forwarded_port(&call);
                    // Deterministic variant: an unrelated listener wins the
                    // race for the reserved port before the fixture binds it.
                    // The application has already released this ephemeral
                    // port, so an unrelated process may claim it before the
                    // test can. That occupant still exercises the failed
                    // forward path; it simply cannot be counted as a probe.
                    let preoccupying_probes = if preoccupied {
                        match TcpListener::bind((Ipv4Addr::LOCALHOST, reserved)) {
                            Ok(unrelated) => {
                                Some(serve_dashboard(unrelated, Some(foreign_identity.clone())))
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => None,
                            Err(error) => {
                                panic!("preoccupying listener on reserved port {reserved}: {error}")
                            }
                        }
                    } else {
                        None
                    };
                    match TcpListener::bind((Ipv4Addr::LOCALHOST, reserved)) {
                        Ok(foreign) => {
                            foreign_probes
                                .push(serve_dashboard(foreign, Some(foreign_identity.clone())));
                            if let Some(probes) = preoccupying_probes {
                                foreign_probes.push(probes);
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                            // The port is already held: that holder is the
                            // foreign occupant. Its counted listener is the
                            // probe target in the deterministic variant; in
                            // the original scenario an external holder cannot
                            // be counted, so the 502/exit-255, reaping and
                            // no-spawn assertions below prove it is never
                            // trusted as the tunnel.
                            match preoccupying_probes {
                                Some(probes) => foreign_probes.push(probes),
                                None => {
                                    foreign_probes.push(Arc::new(AtomicUsize::new(0)));
                                }
                            }
                        }
                        Err(error) => {
                            panic!("bind foreign listener on reserved port {reserved}: {error}")
                        }
                    }
                    if host == "deadhost" {
                        stub.release();
                    } else {
                        fs::write(
                            stub.bin()
                                .join(format!("release-{}", call["pid"].as_i64().unwrap())),
                            "",
                        )
                        .unwrap();
                    }
                }

                let failed = error_code(request.join().unwrap(), 502, "unreachable_destination");
                assert_eq!(failed["host"], host, "{failed}");
                assert!(
                    failed["error"].as_str().unwrap().contains("exit 255"),
                    "{host}: ssh's own failure is reported: {failed}"
                );
                for probes in foreign_probes {
                    assert_eq!(
                        probes.load(Ordering::SeqCst),
                        0,
                        "{host}: nothing is probed through a port its ssh never bound"
                    );
                }
                for call in &stub.calls()[before..] {
                    assert!(!alive(call), "{host}: every refused child is reaped");
                    assert_eq!(call["mode"], "attach", "{host}: no remote command starts");
                }
                assert_eq!(
                    stub.calls().len(),
                    before + allocations,
                    "{host}: only proven local collisions reallocate, within a fixed bound"
                );
            }
        },
    );
}

#[test]
fn a_foreign_listener_on_the_reserved_port_is_never_the_tunnel() {
    foreign_listener_scenario(false);
}

/// Deterministic regression for the parallel-runner port race: the
/// selected port is already held by an unrelated listener when the
/// fixture tries to bind it as the foreign listener.
#[test]
fn a_preoccupied_reserved_port_is_never_the_tunnel() {
    foreign_listener_scenario(true);
}

#[test]
fn a_spawned_remote_is_operator_matched_and_stopped_on_shutdown() {
    spawned_remote_scenario(
        "host_forward::a_spawned_remote_is_operator_matched_and_stopped_on_shutdown",
        false,
        false,
        true,
        false,
    );
}

/// Deterministic regression for the parallel-runner port race: an unrelated
/// listener occupies the first ssh allocation before the fixture tries to
/// bind it as the foreign listener.
#[test]
fn a_preoccupied_reserved_port_still_spawns_operator_matched_remote() {
    spawned_remote_scenario(
        "host_forward::a_preoccupied_reserved_port_still_spawns_operator_matched_remote",
        true,
        false,
        true,
        false,
    );
}

/// A spawn losing the local bind race after its attach probe succeeded must
/// reallocate and still spawn with exactly this session's authority, for
/// both operator modes. This scenario plans only that one collision: the
/// product allows three allocations per establish, so one planned collision
/// leaves a spare allocation for an unrelated process that takes a port
/// this establish was given. (Planning the reserved-port collision here as
/// well left no spare and failed on one ambient collision.) The
/// reserved-port collision is covered above, and
/// `a_spawn_bind_collision_reallocates_on_a_fresh_port` covers the spawn
/// collision's fresh-port reallocation alone.
#[test]
fn a_spawn_bind_collision_still_spawns_operator_matched_remote() {
    spawned_remote_scenario(
        "host_forward::a_spawn_bind_collision_still_spawns_operator_matched_remote",
        false,
        true,
        false,
        false,
    );
}

/// A transient foreign listener leaves before the held first attach child
/// binds. Nothing keeps the port free afterwards, so an ambient collision may
/// still cost a retry; `successful_attach_spawn_trace_needs_no_collision_retry`
/// covers the exact two-call trace without ports.
#[test]
fn a_released_foreign_listener_still_spawns_operator_matched_remote() {
    spawned_remote_scenario(
        "host_forward::a_released_foreign_listener_still_spawns_operator_matched_remote",
        false,
        false,
        true,
        true,
    );
}

/// Deterministic form of that collision: another listener takes the released
/// port before the held first attach child binds it, and keeps it.
#[test]
fn a_retaken_released_port_still_spawns_operator_matched_remote() {
    spawned_remote_scenario(
        "host_forward::a_retaken_released_port_still_spawns_operator_matched_remote",
        true,
        false,
        true,
        true,
    );
}

/// Each scenario plans at most one collision (`take_reserved` chooses whether
/// the reserved port is taken at all; `preoccupied` adds an unrelated holder,
/// which with `release_reserved_before_bind` takes the port after its
/// release), so one ambient collision on top of the planned one still leaves
/// the product's third allocation to succeed on.
fn spawned_remote_scenario(
    test_name: &str,
    preoccupied: bool,
    fail_first_spawn_bind: bool,
    take_reserved: bool,
    release_reserved_before_bind: bool,
) {
    isolated(test_name, || {
        let b = Fixture::host("hostb", "HB");
        let b_server = b.server(true);
        let a = local_for(&b);
        for operator in [false, true] {
            // F363: hold the initial child after allocation, optionally
            // take its port so its real bind fails, then let it proceed.
            // After the scenario's one planned collision a fresh
            // allocation must still spawn with exactly this session's
            // authority.
            let stub = StubSsh::new(json!({"hostb-ssh": {
                "attach": null,
                "spawn": port(&b_server),
                "bind_gate": "first",
                "fail_first_spawn_bind": fail_first_spawn_bind,
            }}));
            let mut a_server = a.server_with_path_envs(
                operator,
                stub.bin(),
                &[(
                    "ORBIT_TEST_HOST_FORWARD_ATTACH_TIMEOUT_MS",
                    std::ffi::OsStr::new("300"),
                )],
            );
            let origin = a_server.origin.clone();
            let request = thread::spawn(move || {
                reqwest::blocking::Client::builder()
                    .no_proxy()
                    .timeout(SLOW_REQUEST)
                    .build()
                    .unwrap()
                    .get(format!("{origin}/api/hosts/hostb/connection"))
                    .send()
                    .unwrap()
            });
            wait_until("the held initial ssh", SLOW_REQUEST, || {
                !stub.calls().is_empty()
            });
            let first = stub.calls()[0].clone();
            let reserved = forwarded_port(&first);
            let mut foreign_probes = Vec::new();
            let foreign_identity = Some(json!({"hosts": [{
                "local": true, "machine_id": b.machine_id(),
            }]}));
            if release_reserved_before_bind {
                assert!(take_reserved, "only a taken port can be released");
                // `None` means another process keeps the port: `ssh` loses it
                // and the product reallocates, as for any local collision.
                drop(hold_port(reserved));
                if preoccupied && let Some(retaken) = hold_port(reserved) {
                    foreign_probes.push(serve_dashboard(retaken, foreign_identity));
                }
            } else if take_reserved {
                let preoccupying_probes = if preoccupied {
                    match TcpListener::bind((Ipv4Addr::LOCALHOST, reserved)) {
                        Ok(unrelated) => Some(serve_dashboard(unrelated, foreign_identity.clone())),
                        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => None,
                        Err(error) => {
                            panic!("preoccupying listener on reserved port {reserved}: {error}")
                        }
                    }
                } else {
                    None
                };
                match TcpListener::bind((Ipv4Addr::LOCALHOST, reserved)) {
                    Ok(foreign) => {
                        foreign_probes.push(serve_dashboard(foreign, foreign_identity));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                        // An unrelated process or the deterministic
                        // preoccupier already holds this allocation. ssh's
                        // bind event below proves it failed and reallocated.
                    }
                    Err(error) => {
                        panic!("bind foreign listener on reserved port {reserved}: {error}")
                    }
                }
                if let Some(probes) = preoccupying_probes {
                    foreign_probes.push(probes);
                }
            }
            fs::write(
                stub.bin()
                    .join(format!("release-{}", first["pid"].as_i64().unwrap())),
                "",
            )
            .unwrap();
            let state = json_ok(request.join().unwrap());
            let calls = stub.calls();
            let events = stub.bind_events();
            assert_eq!(
                state["reachable"], true,
                "a proven local collision must reallocate: {state}"
            );
            assert_eq!(state["origin"], "spawned", "{state}");
            assert_eq!(state["machine_id"], b.machine_id());
            json_ok(a_server.get("/api/on/hostb/workspaces"));
            let expected = if operator {
                "orbit web serve --no-open --operator --port 7878"
            } else {
                "orbit web serve --no-open --port 7878"
            };
            let port_held = !foreign_probes.is_empty();
            let (successful_attach_index, spawn_index, retried_spawns) =
                assert_spawned_remote_calls(
                    &calls,
                    &events,
                    &first["pid"],
                    reserved,
                    port_held,
                    expected,
                );
            if release_reserved_before_bind && preoccupied && port_held {
                assert!(
                    successful_attach_index >= 1,
                    "the retaken port must cost the first attach its bind: {calls:?}, {events:?}"
                );
            }
            if fail_first_spawn_bind {
                assert!(
                    retried_spawns >= 1,
                    "expected at least one (attach ok, spawn EADDRINUSE) retry pair: {calls:?}, {events:?}"
                );
            }
            for probes in foreign_probes {
                assert_eq!(
                    probes.load(Ordering::SeqCst),
                    0,
                    "even a matching identity on a foreign listener is never read"
                );
            }
            for call in &calls[..successful_attach_index] {
                assert!(!alive(call), "each earlier child is reaped before handoff");
            }
            let pids = stub.calls();
            assert!(
                !alive(&pids[successful_attach_index]),
                "the successful attach probe is reaped before spawn handoff"
            );
            assert!(
                alive(&pids[spawn_index]),
                "only the owned spawn child serves the verified tunnel"
            );
            assert_shutdown(&mut a_server, &pids);
        }
    });
}

fn assert_spawned_remote_calls(
    calls: &[Value],
    events: &[Value],
    first_pid: &Value,
    reserved: u16,
    port_held: bool,
    expected_command: &str,
) -> (usize, usize, usize) {
    assert!(
        calls.len() >= 2,
        "successful attach probe, then spawn (with any earlier retries): {calls:?}"
    );
    assert_eq!(events.len(), calls.len(), "one bind event per ssh call");
    let event_for_call = |call: &Value| {
        let event = events
            .iter()
            .find(|event| event["pid"] == call["pid"])
            .unwrap_or_else(|| panic!("missing bind event for call: {call:?}"));
        assert_eq!(event["mode"], call["mode"]);
        assert_eq!(event["port"], forwarded_port(call));
        event
    };

    assert_eq!(calls[0]["pid"], *first_pid);
    assert_eq!(calls[0]["mode"], "attach");
    assert_eq!(forwarded_port(&calls[0]), reserved);
    // The first attach either lost the reserved port (EADDRINUSE, handled
    // in the loop below) or bound it and its spawn retry pair follows.

    let spawn_index = calls.len() - 1;
    assert_eq!(
        calls[spawn_index]["mode"], "spawn",
        "spawn is the final ssh call: {calls:?}"
    );
    let successful_attach_index = spawn_index - 1;
    assert_eq!(
        calls[successful_attach_index]["mode"], "attach",
        "spawn follows a successful attach: {calls:?}"
    );

    // Before the final (successful attach, spawn) pair, allow failed attach
    // probes and (successful attach, spawn EADDRINUSE) retry pairs (ORB-25377).
    // The first allocation may use the reserved port, whether its attach
    // lost it or its spawn retry pair shares it. Only a held port cannot be reused.
    let mut retried_spawns = 0;
    let mut index = 0;
    while index < successful_attach_index {
        let call = &calls[index];
        if port_held && index > 0 {
            assert_ne!(
                forwarded_port(call),
                reserved,
                "only the first allocation may use the deliberately reserved port"
            );
        }
        let event = event_for_call(call);
        if call["mode"] == "spawn" && event["errno"].is_null() {
            panic!("only the final spawn may bind successfully: {call:?}, {event:?}");
        }
        if call["mode"] == "attach" && event["errno"].is_null() {
            assert!(
                index + 1 < successful_attach_index,
                "a successful attach before the final attach must be followed by a failed spawn: {call:?}"
            );
            let spawn_attempt = &calls[index + 1];
            assert_eq!(
                spawn_attempt["mode"], "spawn",
                "a successful attach before the final attach must be followed by a failed spawn: {call:?}, {spawn_attempt:?}"
            );
            if port_held && index > 0 {
                assert_ne!(
                    forwarded_port(spawn_attempt),
                    reserved,
                    "only the first allocation may use the deliberately reserved port"
                );
            }
            assert_eq!(
                forwarded_port(spawn_attempt),
                forwarded_port(call),
                "spawn retries the same port as its preceding attach probe: {call:?}, {spawn_attempt:?}"
            );
            let spawn_event = event_for_call(spawn_attempt);
            assert!(
                !spawn_event["errno"].is_null(),
                "only the final spawn may bind successfully: {spawn_attempt:?}, {spawn_event:?}"
            );
            assert_eq!(
                spawn_event["errno"],
                libc::EADDRINUSE,
                "every failed call before the successful attach must be a recorded EADDRINUSE collision: {spawn_attempt:?}, {spawn_event:?}"
            );
            retried_spawns += 1;
            index += 2;
        } else {
            assert_eq!(
                event["errno"],
                libc::EADDRINUSE,
                "every failed call before the successful attach must be a recorded EADDRINUSE collision: {call:?}, {event:?}"
            );
            assert_eq!(
                call["mode"], "attach",
                "a failed spawn before the final attach must follow a successful attach probe: {call:?}, {event:?}"
            );
            index += 1;
        }
    }

    let successful_attach = &calls[successful_attach_index];
    let successful_attach_event = event_for_call(successful_attach);
    assert!(
        successful_attach_event["errno"].is_null(),
        "the attach before spawn must have bound successfully: {successful_attach_event:?}"
    );
    if port_held {
        assert_ne!(
            forwarded_port(successful_attach),
            reserved,
            "only the first attach may use the deliberately reserved port"
        );
    }
    let spawn = &calls[spawn_index];
    let spawn_event = event_for_call(spawn);
    assert!(
        spawn_event["errno"].is_null(),
        "the spawn must bind successfully: {spawn_event:?}"
    );
    if port_held {
        assert_ne!(
            forwarded_port(spawn),
            reserved,
            "only the first attach may use the deliberately reserved port"
        );
    }
    assert_eq!(forwarded_port(successful_attach), forwarded_port(spawn));
    assert_eq!(spawn["command"], expected_command);
    (successful_attach_index, spawn_index, retried_spawns)
}

#[test]
fn successful_attach_spawn_trace_needs_no_collision_retry() {
    let command = "orbit web serve --no-open --operator --port 7878";
    let calls: Vec<Value> = [(1, "attach"), (2, "spawn")]
        .into_iter()
        .map(|(pid, mode)| {
            json!({"pid": pid, "mode": mode, "argv": ["-L", "127.0.0.1:12345:localhost:7878"],
                   "command": command})
        })
        .collect();
    let events: Vec<Value> = calls
        .iter()
        .map(|call| {
            json!({
                "pid": call["pid"], "mode": call["mode"], "port": 12345,
                "errno": Value::Null,
            })
        })
        .collect();

    assert_eq!(
        assert_spawned_remote_calls(&calls, &events, &calls[0]["pid"], 12345, false, command),
        (0, 1, 0)
    );
}

#[test]
fn released_port_can_recur_in_spawn_collision_trace() {
    let command = "orbit web serve --no-open --operator --port 7878";
    let spawn_calls: Vec<Value> = [(1, "attach"), (2, "spawn"), (3, "attach"), (4, "spawn")]
        .into_iter()
        .map(|(pid, mode)| {
            json!({"pid": pid, "mode": mode, "argv": ["-L", "127.0.0.1:12345:localhost:7878"],
                   "command": command})
        })
        .collect();
    let spawn_events: Vec<Value> = spawn_calls
        .iter()
        .map(|call| {
            json!({
                "pid": call["pid"], "mode": call["mode"], "port": 12345,
                "errno": if call["pid"] == 2 { Some(libc::EADDRINUSE) } else { None },
            })
        })
        .collect();
    assert_eq!(
        assert_spawned_remote_calls(
            &spawn_calls,
            &spawn_events,
            &spawn_calls[0]["pid"],
            12345,
            false,
            command
        ),
        (2, 3, 1)
    );
    assert!(
        std::panic::catch_unwind(|| assert_spawned_remote_calls(
            &spawn_calls,
            &spawn_events,
            &spawn_calls[0]["pid"],
            12345,
            true,
            command
        ))
        .is_err()
    );
    let mut bad_spawn_events = spawn_events.clone();
    bad_spawn_events[1]["errno"] = json!(libc::EACCES);
    assert!(
        std::panic::catch_unwind(|| assert_spawned_remote_calls(
            &spawn_calls,
            &bad_spawn_events,
            &spawn_calls[0]["pid"],
            12345,
            false,
            command
        ))
        .is_err()
    );
    assert!(
        std::panic::catch_unwind(|| assert_spawned_remote_calls(
            &spawn_calls,
            &spawn_events,
            &spawn_calls[0]["pid"],
            12345,
            false,
            "orbit web serve --no-open --port 7878"
        ))
        .is_err()
    );

    let attach_calls: Vec<Value> = [(1, "attach"), (2, "attach"), (3, "spawn")]
        .into_iter()
        .map(|(pid, mode)| {
            json!({"pid": pid, "mode": mode, "argv": ["-L", "127.0.0.1:12345:localhost:7878"],
                   "command": command})
        })
        .collect();
    let attach_events: Vec<Value> = attach_calls
        .iter()
        .map(|call| {
            json!({
                "pid": call["pid"], "mode": call["mode"], "port": 12345,
                "errno": if call["pid"] == 1 { Some(libc::EADDRINUSE) } else { None },
            })
        })
        .collect();
    assert_eq!(
        assert_spawned_remote_calls(
            &attach_calls,
            &attach_events,
            &attach_calls[0]["pid"],
            12345,
            false,
            command
        ),
        (1, 2, 0)
    );
    assert!(
        std::panic::catch_unwind(|| assert_spawned_remote_calls(
            &attach_calls,
            &attach_events,
            &attach_calls[0]["pid"],
            12345,
            true,
            command
        ))
        .is_err()
    );
    let mut bad_attach_events = attach_events.clone();
    bad_attach_events[0]["errno"] = json!(libc::EACCES);
    assert!(
        std::panic::catch_unwind(|| assert_spawned_remote_calls(
            &attach_calls,
            &bad_attach_events,
            &attach_calls[0]["pid"],
            12345,
            false,
            command
        ))
        .is_err()
    );
}

/// ORB-25377: the spawn child reuses the attach child's port, so it can lose
/// the same local bind race. A proven spawn bind collision (ssh exits 255
/// before binding, with its exact diagnostic) reallocates and spawns with
/// this session's authority instead of reporting the host unreachable.
#[test]
fn a_spawn_bind_collision_reallocates_on_a_fresh_port() {
    isolated(
        "host_forward::a_spawn_bind_collision_reallocates_on_a_fresh_port",
        || {
            let b = Fixture::host("hostb", "HB");
            let b_server = b.server(true);
            let a = local_for(&b);
            let stub = StubSsh::new(json!({"hostb-ssh": {
                "attach": null, "spawn": port(&b_server),
                "fail_first_spawn_bind": true,
            }}));
            let mut a_server = a.server_with_path_envs(
                false,
                stub.bin(),
                &[(
                    "ORBIT_TEST_HOST_FORWARD_ATTACH_TIMEOUT_MS",
                    std::ffi::OsStr::new("300"),
                )],
            );
            let state = json_ok(a_server.get("/api/hosts/hostb/connection"));
            assert_eq!(
                state["reachable"], true,
                "a proven spawn bind collision must reallocate: {state}"
            );
            assert_eq!(state["origin"], "spawned", "{state}");
            assert_eq!(state["machine_id"], b.machine_id());
            let calls = stub.calls();
            let events = stub.bind_events();
            let expected = "orbit web serve --no-open --port 7878";
            // No listener stays held in this scenario, so the OS may return
            // the same ephemeral port after the injected spawn EADDRINUSE.
            let (_successful_attach_index, final_spawn_index, retried_spawns) =
                assert_spawned_remote_calls(
                    &calls,
                    &events,
                    &calls[0]["pid"],
                    forwarded_port(&calls[0]),
                    false,
                    expected,
                );
            assert!(
                retried_spawns >= 1,
                "the injected spawn bind collision must be recorded: {calls:?}, {events:?}"
            );
            let final_spawn = &calls[final_spawn_index];
            for call in &calls {
                if call["pid"] != final_spawn["pid"] {
                    assert!(
                        !alive(call),
                        "every failed child and the successful attach probe are reaped: {call:?}"
                    );
                }
            }
            assert!(alive(final_spawn), "the final spawn serves the tunnel");
            assert_shutdown(&mut a_server, &calls);
        },
    );
}

/// B's audit window walked through A: every page's ids and cursor match the
/// direct walk, so the forward keeps `x-audit-next-before`, and the walk
/// reaches each matching event once, newest first, with no cursor at the end.
#[test]
fn forwarded_audit_cursor_walks_the_remote_window_page_by_page() {
    isolated(
        "host_forward::forwarded_audit_cursor_walks_the_remote_window_page_by_page",
        || {
            let b = Fixture::host("hostb", "HB");
            let mut seeded = Vec::new();
            for index in 0..35 {
                let (id, tool, status) = if index < 12 {
                    (
                        format!("probe-{index}"),
                        "orbit.drain.probe",
                        AuditEventStatus::Success,
                    )
                } else if index < 15 {
                    (
                        format!("probe-fail-{index}"),
                        "orbit.drain.probe",
                        AuditEventStatus::Failure,
                    )
                } else {
                    (
                        format!("agent-{index}"),
                        "orbit.task.show",
                        AuditEventStatus::Success,
                    )
                };
                orbit_core::app::audit::record_audit_event(
                    b.runtime.stored(),
                    &audit_row(&id, Some(tool), status),
                )
                .unwrap();
                seeded.push((id, status));
            }
            let b_server = b.server(false);
            let (_a, _stub, a_server) = attached_dashboard(&b, port(&b_server), false);

            // The unfiltered SQL window, a Rust-side needle that pages through the
            // scan, and a SQL status filter whose three matches span two pages.
            type Keep = fn(&str, AuditEventStatus) -> bool;
            let cases: [(&str, usize, Keep); 3] = [
                ("", 8, |_, _| true),
                ("q=probe", 8, |id, _| id.starts_with("probe")),
                ("status=failure", 2, |_, status| {
                    status == AuditEventStatus::Failure
                }),
            ];
            for (query, limit, keep) in cases {
                let direct =
                    walk_audit_pages(|path| b_server.get(path), "/api/audit", query, limit);
                let forwarded = walk_audit_pages(
                    |path| a_server.get(path),
                    "/api/on/hostb/audit",
                    query,
                    limit,
                );
                assert_eq!(forwarded, direct, "{query}: forwarded pages match B direct");
                assert!(direct.len() > 1, "{query}: the walk followed a cursor");
                assert!(
                    forwarded.last().unwrap().1.is_none(),
                    "{query}: the window's last page carries no cursor"
                );
                let expected: Vec<String> = seeded
                    .iter()
                    .rev()
                    .filter(|(id, status)| keep(id, *status))
                    .map(|(id, _)| id.clone())
                    .collect();
                let reached: Vec<String> = forwarded.into_iter().flat_map(|(ids, _)| ids).collect();
                assert_eq!(reached, expected, "{query}: every match once, newest first");
            }
        },
    );
}

/// The serving host's own name is answered locally: outer `/on/<host>/<rest>`
/// captures must not leak into the inner router, or every inner `Path<_>`
/// sees host, rest and its own capture (ORB-20148).
#[test]
fn local_forward_preserves_inner_path_params() {
    isolated(
        "host_forward::local_forward_preserves_inner_path_params",
        || {
            let fixture = Fixture::new();
            let task = seed_task(&fixture);
            let server = fixture.server(false);

            // Pin the window end so the direct and forwarded scorecards
            // report the same `since`/`until` even when the two requests
            // straddle a second boundary (ORB-23462).
            let until = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
            let direct_score = server.get(
                &format!("/api/agents/implementers/scorecard?workspace=ws_http_fixture&window=last500&min_support=1&until={until}"),
            );
            let direct_status = direct_score.status();
            let direct_body = direct_score.text().unwrap();
            assert_eq!(
                direct_status.as_u16(),
                200,
                "direct scorecard: {direct_body}"
            );
            let direct_score_json: Value = serde_json::from_str(&direct_body).unwrap();
            let forwarded_score = server.get(
                &format!("/api/on/http-fixture/agents/implementers/scorecard?workspace=ws_http_fixture&window=last500&min_support=1&until={until}"),
            );
            let status = forwarded_score.status();
            let body = forwarded_score.text().unwrap();
            assert_eq!(status.as_u16(), 200, "host-qualified scorecard: {body}");
            let forwarded_score_json: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(
                forwarded_score_json, direct_score_json,
                "host-qualified scorecard matches the direct route"
            );

            let direct_task = json_ok(server.get(&format!("/api/tasks/{task}{WS}")));
            let forwarded_task = server.get(&format!("/api/on/http-fixture/tasks/{task}{WS}"));
            let status = forwarded_task.status();
            let body = forwarded_task.text().unwrap();
            assert_eq!(status.as_u16(), 200, "host-qualified task: {body}");
            let forwarded_task_json: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(
                forwarded_task_json, direct_task,
                "host-qualified task keeps its own id param"
            );
        },
    );
}

/// A scan that hits its cap on a page with no matches returns an empty page
/// that still carries a cursor. The forward must not drop it, or the rest of
/// the window stays unreachable from the host dashboard.
#[test]
fn forwarded_audit_cursor_survives_a_capped_short_page() {
    isolated(
        "host_forward::forwarded_audit_cursor_survives_a_capped_short_page",
        || {
            let b = Fixture::host("hostb", "HB");
            // More rows than one scan examines, none matching the needle.
            for index in 0..10_001 {
                orbit_core::app::audit::record_audit_event(
                    b.runtime.stored(),
                    &audit_row(
                        &format!("bulk-{index}"),
                        Some("orbit.task.show"),
                        AuditEventStatus::Success,
                    ),
                )
                .unwrap();
            }
            let b_server = b.server(false);
            let (_a, _stub, a_server) = attached_dashboard(&b, port(&b_server), false);

            let query = "q=no-such-needle";
            let direct = walk_audit_pages(|path| b_server.get(path), "/api/audit", query, 50);
            let forwarded =
                walk_audit_pages(|path| a_server.get(path), "/api/on/hostb/audit", query, 50);
            assert_eq!(forwarded, direct, "forwarded pages match B direct");
            let (first_ids, first_cursor) = &forwarded[0];
            assert!(
                first_ids.is_empty() && first_cursor.is_some(),
                "a capped short page forwards its cursor: {forwarded:?}"
            );
            assert!(forwarded.len() > 1, "the capped scan was resumed");
            assert!(
                forwarded.last().unwrap().1.is_none(),
                "the window's last page carries no cursor"
            );
        },
    );
}

/// [ORB-24160] A task's run link opens the run on the host that holds it.
/// When that host cannot be reached, run detail fails naming the host and
/// the reason, not "run not found".
#[test]
fn run_detail_on_an_unreachable_holding_host_names_the_host_and_reason() {
    isolated(
        "host_forward::run_detail_on_an_unreachable_holding_host_names_the_host_and_reason",
        || {
            let a = Fixture::new();
            write_hosts(&a, &[("deadhost", "hm_deadhost", "dead-ssh", "HD")]);
            let stub = StubSsh::new(json!({"dead-ssh": {"exit": 255}}));
            let server = a.server_with_path(false, stub.bin());
            let response = server
                .request("GET", &format!("/api/on/deadhost/runs/jrun-held-c1{WS}"))
                .timeout(SLOW_REQUEST)
                .send()
                .unwrap();
            let dead = error_code(response, 502, "unreachable_destination");
            assert_eq!(dead["host"], "deadhost", "{dead}");
            let message = dead["error"].as_str().unwrap();
            assert!(message.contains("deadhost"), "names the host: {dead}");
            assert!(message.contains("exit 255"), "says why: {dead}");
        },
    );
}

/// The serving dashboard decides what a forwarded response may do in a
/// browser. A remote that sends active content with no protective headers, or
/// with permissive ones, gets it delivered as a sandboxed download; inert
/// types keep their own media type. The fixtures are inert bytes.
#[test]
fn forwarded_active_content_is_isolated_by_the_serving_dashboard() {
    isolated(
        "host_forward::forwarded_active_content_is_isolated_by_the_serving_dashboard",
        || {
            let b = Fixture::host("hostb", "HB");
            let b_server = b.server(false);
            let identity = json_ok(b_server.get("/api/hosts?probe=false")).to_string();
            let routes = [
                (
                    "html",
                    "Content-Type: text/html; charset=utf-8\r\n",
                    "<p>inert</p>",
                ),
                (
                    "html-inline",
                    concat!(
                        "Content-Type: TEXT/HTML\r\nContent-Disposition: inline\r\n",
                        "Content-Security-Policy: default-src *\r\n"
                    ),
                    "<p>inert</p>",
                ),
                (
                    "svg",
                    "Content-Type: image/svg+xml\r\nContent-Disposition: inline\r\n",
                    "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
                ),
                (
                    "xhtml",
                    "Content-Type: application/xhtml+xml\r\n",
                    "<html/>",
                ),
                ("untyped", "", "inert"),
                (
                    "json",
                    "Content-Type: application/json; charset=utf-8\r\n",
                    "{\"ok\":true}",
                ),
                ("text", "Content-Type: text/plain\r\n", "inert"),
                (
                    "download",
                    "Content-Type: application/octet-stream\r\nContent-Disposition: attachment\r\n",
                    "inert",
                ),
            ]
            .into_iter()
            .map(|(path, headers, body)| {
                (
                    format!("/api/{path}"),
                    (200, headers.to_string(), body.to_string()),
                )
            })
            .collect();
            let remote_port = serve_routes(identity, routes);
            let (_a, _stub, a_server) = attached_dashboard(&b, remote_port, false);

            for route in ["html", "html-inline", "svg", "xhtml", "untyped"] {
                let response = a_server.get(&format!("/api/on/hostb/{route}{WS}"));
                assert_eq!(response.status(), 200, "{route}");
                let headers = response.headers().clone();
                assert_eq!(
                    headers["content-type"], "application/octet-stream",
                    "{route} is not rendered"
                );
                assert_eq!(headers["content-disposition"], "attachment", "{route}");
                assert_eq!(
                    headers["content-security-policy"], "sandbox; default-src 'none'",
                    "{route}: the local policy replaces the remote's"
                );
                assert_eq!(headers["x-content-type-options"], "nosniff", "{route}");
                assert_eq!(headers.get_all("content-type").iter().count(), 1);
                assert_eq!(headers.get_all("content-disposition").iter().count(), 1);
                assert!(!response.bytes().unwrap().is_empty(), "{route} body intact");
            }

            for (route, content_type, disposition) in [
                ("json", "application/json; charset=utf-8", None),
                ("text", "text/plain", None),
                ("download", "application/octet-stream", Some("attachment")),
            ] {
                let response = a_server.get(&format!("/api/on/hostb/{route}{WS}"));
                assert_eq!(response.status(), 200, "{route}");
                let headers = response.headers();
                assert_eq!(headers["content-type"], content_type, "{route}");
                assert_eq!(
                    headers
                        .get("content-disposition")
                        .map(|v| v.to_str().unwrap()),
                    disposition,
                    "{route}"
                );
                assert_eq!(
                    headers["content-security-policy"], "sandbox; default-src 'none'",
                    "{route}"
                );
            }
        },
    );
}

/// A remote dashboard that answers `/healthz`, `/api/hosts` with `identity`
/// and each path in `routes` with its `(status, headers, body)`; anything
/// else is a 404. Returns its port.
fn serve_routes(identity: String, routes: Vec<(String, (u16, String, String))>) -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            if stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .is_err()
            {
                continue;
            }
            let Ok(clone) = stream.try_clone() else {
                continue;
            };
            let mut reader = BufReader::new(clone);
            let mut first = String::new();
            if !matches!(reader.read_line(&mut first), Ok(1..)) {
                continue;
            }
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            let path = first.split_whitespace().nth(1).unwrap_or_default();
            let path = path.split('?').next().unwrap_or_default();
            let (status, headers, body) = match path {
                "/healthz" => (200, String::new(), String::new()),
                "/api/hosts" => (
                    200,
                    "Content-Type: application/json\r\n".to_string(),
                    identity.clone(),
                ),
                _ => routes
                    .iter()
                    .find(|(route, _)| route == path)
                    .map(|(_, answer)| answer.clone())
                    .unwrap_or((404, String::new(), String::new())),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Parts JSON as a remote's parts route returns it.
fn remote_parts(
    kit: Value,
    markup: &[u8],
    scripts: &[(&str, &[u8])],
    styles: &[(&str, &[u8])],
) -> String {
    let files = |files: &[(&str, &[u8])]| -> Vec<Value> {
        files
            .iter()
            .map(|(name, bytes)| json!({"name": name, "content": b64(bytes)}))
            .collect()
    };
    json!({
        "encoding": "base64",
        "kit": kit,
        "markup": b64(markup),
        "scripts": files(scripts),
        "styles": files(styles),
    })
    .to_string()
}

fn get_frame(server: &super::support::Server, path: &str) -> Response {
    server
        .request("GET", path)
        .header("sec-fetch-site", "same-origin")
        .header("sec-fetch-dest", "iframe")
        .header("sec-fetch-mode", "navigate")
        .send()
        .unwrap()
}

/// Every `script` element's content, in document order.
fn script_elements(body: &str) -> Vec<&str> {
    let mut contents = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("<script") {
        let open_end = start + rest[start..].find('>').unwrap() + 1;
        let close = open_end + rest[open_end..].find("</script>").unwrap();
        contents.push(&rest[open_end..close]);
        rest = &rest[close + "</script>".len()..];
    }
    contents
}

/// Another host's page is written by this dashboard from the parts that
/// host returns, with this dashboard's kit, policy and per-script hashes; a
/// remote's own policy is ignored, and parts that fail a refusal a local
/// page's files get return a diagnostic and no document (plugin-pages
/// design §5). Coverage admitted by the owner's exception in
/// `docs/design/plugin-pages/4_decisions.md`.
#[test]
fn a_remote_page_is_written_here_from_its_checked_parts() {
    isolated(
        "host_forward::a_remote_page_is_written_here_from_its_checked_parts",
        || {
            use sha2::{Digest, Sha256};
            const MARKUP: &[u8] = b"<main id=\"remote\">Remote &amp; page</main>";
            const APP_JS: &[u8] = b"window.remoteApp = 1;";
            const MOD_MJS: &[u8] = b"export const remoteModule = 1;";
            const APP_CSS: &[u8] = b"main { color: red; }";
            let json_headers =
                "Content-Type: application/json\r\nContent-Security-Policy: default-src *\r\n"
                    .to_string();
            let big = vec![b'a'; 2 * 1024 * 1024 + 1];
            let cases: Vec<(&str, String, &str)> = vec![
                (
                    "markup-script",
                    remote_parts(json!(null), b"<main><SCRIPT>x()</SCRIPT></main>", &[], &[]),
                    "`<script` element",
                ),
                (
                    "markup-link",
                    remote_parts(json!(null), b"<link rel=stylesheet href=x>", &[], &[]),
                    "`<link` element",
                ),
                (
                    "script-end",
                    remote_parts(json!(null), MARKUP, &[("a.js", b"x='</Script>'")], &[]),
                    "contains `</script`",
                ),
                (
                    "script-comment",
                    remote_parts(json!(null), MARKUP, &[("a.js", b"x='<!--'")], &[]),
                    "contains `<!--`",
                ),
                (
                    "style-end",
                    remote_parts(json!(null), MARKUP, &[], &[("a.css", b"x{}</style>")]),
                    "contains `</style`",
                ),
                (
                    "script-name",
                    remote_parts(json!(null), MARKUP, &[("a.txt", APP_JS)], &[]),
                    "script 'a.txt' does not end in `.js` or `.mjs`",
                ),
                (
                    "style-name",
                    remote_parts(json!(null), MARKUP, &[], &[("a.scss", APP_CSS)]),
                    "style 'a.scss' does not end in `.css`",
                ),
                (
                    "too-large",
                    remote_parts(json!(null), &big, &[], &[]),
                    "at most 2097152 bytes",
                ),
                (
                    "unknown-kit",
                    remote_parts(json!(2), MARKUP, &[], &[]),
                    "kit version 2, which this dashboard does not know",
                ),
            ];
            let b = Fixture::host("hostb", "HB");
            let b_server = b.server(false);
            let identity = json_ok(b_server.get("/api/hosts?probe=false")).to_string();
            let mut routes = vec![(
                "/api/plugins/remote/pages/overview/parts".to_string(),
                (
                    200,
                    json_headers.clone(),
                    remote_parts(
                        json!(1),
                        MARKUP,
                        &[("app.js", APP_JS), ("mod.mjs", MOD_MJS)],
                        &[("app.css", APP_CSS)],
                    ),
                ),
            )];
            for (page, parts, _) in &cases {
                routes.push((
                    format!("/api/plugins/remote/pages/{page}/parts"),
                    (200, json_headers.clone(), parts.clone()),
                ));
            }
            let remote_port = serve_routes(identity, routes);
            let (_a, _stub, a_server) = attached_dashboard(&b, remote_port, false);
            let page = |id: &str| format!("/api/on/hostb/plugins/remote/pages/{id}/{WS}");

            let response = get_frame(&a_server, &page("overview"));
            assert_eq!(response.status(), 200);
            let headers = response.headers().clone();
            assert_eq!(headers["content-type"], "text/html; charset=utf-8");
            assert_eq!(headers["x-content-type-options"], "nosniff");
            assert_eq!(headers["cache-control"], "no-store");
            assert_eq!(headers.get_all("content-security-policy").iter().count(), 1);
            let policy = headers["content-security-policy"]
                .to_str()
                .unwrap()
                .to_string();
            let body = response.text().unwrap();
            let scripts = script_elements(&body);
            assert_eq!(
                scripts.len(),
                3,
                "this dashboard's kit, then the remote's scripts: {body}"
            );
            assert!(scripts[0].contains("Orbit plugin-page kit, bridge version 1"));
            assert_eq!(scripts[1].as_bytes(), APP_JS);
            assert_eq!(scripts[2].as_bytes(), MOD_MJS);
            assert!(body.contains("<script type=\"module\">export const remoteModule"));
            assert!(body.contains("<style>main { color: red; }</style>"));
            assert!(body.contains(std::str::from_utf8(MARKUP).unwrap()));
            let hashes: Vec<String> = scripts
                .iter()
                .map(|script| format!("'sha256-{}'", b64(&Sha256::digest(script.as_bytes()))))
                .collect();
            assert_eq!(
                policy,
                format!(
                    "sandbox allow-scripts; default-src 'none'; script-src {}; style-src \
                     'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; \
                     frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none'; \
                     frame-ancestors 'self'",
                    hashes.join(" ")
                ),
                "this dashboard's policy, never the remote's `default-src *`"
            );

            // The document gate applies here before anything is forwarded.
            let response = a_server.get(&page("overview"));
            assert_eq!(response.status(), 403);
            assert_eq!(
                response.headers()["content-security-policy"],
                "sandbox; default-src 'none'"
            );
            assert_eq!(response.json::<Value>().unwrap()["code"], "frame_required");

            // The parts route itself is ordinary relayed data.
            let response = a_server.get(&format!(
                "/api/on/hostb/plugins/remote/pages/overview/parts{WS}"
            ));
            assert_eq!(response.status(), 200);
            assert_eq!(response.headers()["content-type"], "application/json");
            assert_eq!(
                response.headers()["content-security-policy"],
                "sandbox; default-src 'none'"
            );

            // A remote refusal (here an unknown page) is relayed as it is.
            let response = get_frame(&a_server, &page("unknown"));
            assert_eq!(response.status(), 404);
            assert_eq!(
                response.headers()["content-security-policy"],
                "sandbox; default-src 'none'"
            );

            for (id, _, reason) in &cases {
                let response = get_frame(&a_server, &page(id));
                assert_eq!(response.status(), 502, "{id}");
                let headers = response.headers().clone();
                assert_eq!(headers["content-type"], "application/json", "{id}");
                assert_eq!(
                    headers["content-security-policy"], "sandbox; default-src 'none'",
                    "{id}"
                );
                let text = response.text().unwrap();
                assert!(!text.contains("<!doctype"), "{id}: no document: {text}");
                let payload: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(payload["code"], "page_refused", "{id}");
                let message = payload["error"].as_str().unwrap();
                assert!(message.contains(reason), "{id}: {message}");
                assert!(message.contains("on host 'hostb'"), "{id}: {message}");
            }
        },
    );
}

/// Install an active plugin page on `fixture` with 2,000 distinct 199-byte
/// style paths of 1,000 bytes each (2,000,033 content bytes <= 2 MiB, while its
/// serialized `/parts` JSON exceeds the former 3,058,348-byte cap).
fn install_many_style_page(fixture: &Fixture, namespace: &str) {
    let source = fixture.path(&format!("source-{namespace}/.orbit-plugin"));
    let backend = source.join("bin/backend.sh");
    fs::create_dir_all(backend.parent().unwrap()).unwrap();
    fs::write(
        &backend,
        "#!/bin/sh\ncat >/dev/null\nprintf '{\"ok\":true,\"output\":{}}\\n'\n",
    )
    .unwrap();
    fs::set_permissions(&backend, fs::Permissions::from_mode(0o755)).unwrap();

    let page_root = source.join("web/overview");
    let styles_dir = page_root.join("styles");
    fs::create_dir_all(&styles_dir).unwrap();
    fs::write(
        page_root.join("index.html"),
        "<main id=\"many\">Many files</main>",
    )
    .unwrap();

    let style_body = format!("/* {} */\n", "a".repeat(993));
    assert_eq!(style_body.len(), 1_000);
    let mut style_names = Vec::with_capacity(2_000);
    for index in 0..2_000 {
        let name = format!("styles/{index:0188}.css");
        assert_eq!(name.len(), 199);
        fs::write(page_root.join(&name), &style_body).unwrap();
        style_names.push(name);
    }
    let styles_yaml = style_names
        .iter()
        .map(|name| format!("          - {name}\n"))
        .collect::<String>();
    fs::write(
        source.join("plugin.yaml"),
        format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {namespace}\n  version: 0.1.0\n  \
             description: Many-file page fixture.\nspec:\n  backend:\n    type: exec\n    \
             command: bin/backend.sh\n    sandbox: none\n  tools:\n    - name: status\n      \
             description: Read status.\n      execution_kind: read_only\n      \
             mcp_scope: workspace\n  web:\n    pages:\n      - id: overview\n        \
             title: Overview\n        root: web/overview\n        styles:\n{styles_yaml}"
        ),
    )
    .unwrap();
    plugin::add_plugin(
        fixture.runtime.host(),
        source.to_str().unwrap(),
        &PluginAddOptions::default(),
    )
    .unwrap();
    plugin::enable_plugin(
        fixture.runtime.host(),
        namespace,
        &PluginEnableOptions {
            grants: vec!["unsandboxed".into()],
            ..Default::default()
        },
    )
    .unwrap();
}

/// ORB-29869: an active locally valid page with 2,000 style files whose
/// serialized parts JSON exceeds the former 3,058,348-byte allowance renders
/// through a remote host, while untrusted parts responses remain bounded.
#[test]
fn a_valid_remote_page_with_many_files_exceeding_former_allowance_renders() {
    isolated(
        "host_forward::a_valid_remote_page_with_many_files_exceeding_former_allowance_renders",
        || {
            const FORMER_REMOTE_PARTS_LIMIT_BYTES: usize = 3_058_348;

            let b = Fixture::host("hostb", "HB");
            install_many_style_page(&b, "many");
            let b_server = b.server(false);
            let direct_parts = b_server.get(&format!("/api/plugins/many/pages/overview/parts{WS}"));
            assert_eq!(direct_parts.status(), 200);
            let direct_parts_bytes = direct_parts.bytes().unwrap();
            assert!(
                direct_parts_bytes.len() > FORMER_REMOTE_PARTS_LIMIT_BYTES,
                "active valid bundle parts ({} bytes) must exceed former allowance ({FORMER_REMOTE_PARTS_LIMIT_BYTES})",
                direct_parts_bytes.len()
            );

            let (a, _stub, a_server) = attached_dashboard(&b, port(&b_server), false);
            let response = get_frame(
                &a_server,
                &format!("/api/on/hostb/plugins/many/pages/overview/{WS}"),
            );
            assert_eq!(response.status(), 200);
            assert_eq!(
                response.headers()["content-type"],
                "text/html; charset=utf-8"
            );
            let body = response.text().unwrap();
            assert!(body.contains("<main id=\"many\">Many files</main>"));
            assert_eq!(body.matches("<style>").count(), 2_000);
            drop(a_server);
            drop(b_server);

            // Untrusted remote responses exceeding file count, name bytes, or the
            // transport cap remain refused with `page_refused`.
            let identity =
                json!({"hosts": [{"local": true, "machine_id": b.machine_id()}]}).to_string();
            let too_many_files: Vec<(String, &[u8])> = (0..=MAX_PAGE_FILES)
                .map(|index| (format!("s{index}.css"), b"".as_slice()))
                .collect();
            let too_many_refs: Vec<(&str, &[u8])> = too_many_files
                .iter()
                .map(|(name, bytes)| (name.as_str(), *bytes))
                .collect();
            let name_len = 2_625;
            let name_count = MAX_PAGE_NAME_BYTES / name_len + 1;
            let long_names: Vec<(String, &[u8])> = (0..name_count)
                .map(|index| {
                    (
                        format!("styles/{index:0width$}.css", width = name_len - 11),
                        b"".as_slice(),
                    )
                })
                .collect();
            let long_name_refs: Vec<(&str, &[u8])> = long_names
                .iter()
                .map(|(name, bytes)| (name.as_str(), *bytes))
                .collect();
            let cases = [
                (
                    "too-many-files",
                    remote_parts(json!(null), b"<main/>", &[], &too_many_refs),
                    format!("at most {MAX_PAGE_FILES} files"),
                ),
                (
                    "names-too-large",
                    remote_parts(json!(null), b"<main/>", &[], &long_name_refs),
                    format!("at most {MAX_PAGE_NAME_BYTES} bytes"),
                ),
                (
                    "over-transport-limit",
                    " ".repeat(6 * 1024 * 1024),
                    "could not be read whole within".to_string(),
                ),
            ];
            let json_headers = "Content-Type: application/json\r\n".to_string();
            let routes: Vec<(String, (u16, String, String))> = cases
                .iter()
                .map(|(id, payload, _)| {
                    (
                        format!("/api/plugins/remote/pages/{id}/parts"),
                        (200, json_headers.clone(), payload.clone()),
                    )
                })
                .collect();
            let remote_port = serve_routes(identity, routes);
            let stub = StubSsh::new(json!({"hostb-ssh": {"attach": remote_port, "spawn": null}}));
            let a_server = a.server_with_path(false, stub.bin());
            for (id, _, expected) in &cases {
                let response = get_frame(
                    &a_server,
                    &format!("/api/on/hostb/plugins/remote/pages/{id}/{WS}"),
                );
                assert_eq!(response.status(), 502, "{id}");
                let payload = response.json::<Value>().unwrap();
                assert_eq!(payload["code"], "page_refused", "{id}: {payload}");
                let message = payload["error"].as_str().unwrap();
                assert!(message.contains(expected), "{id}: {message}");
            }
        },
    );
}

#[test]
fn rewritten_forwarded_error_drops_encoding_and_preserves_vary() {
    isolated(
        "host_forward::rewritten_forwarded_error_drops_encoding_and_preserves_vary",
        || {
            let b = Fixture::host("hostb", "HB");
            let b_server = b.server(false);
            let identity = json_ok(b_server.get("/api/hosts?probe=false")).to_string();
            let remote = serve_routes(
                identity,
                vec![(
                    "/api/error".into(),
                    (
                        400,
                        concat!(
                            "Content-Type: text/plain\r\nContent-Encoding: gzip\r\n",
                            "Vary: Accept\r\nVary: Origin\r\n"
                        )
                        .into(),
                        "broken".into(),
                    ),
                )],
            );
            let (_a, _stub, server) = attached_dashboard(&b, remote, false);
            let response = server.get(&format!("/api/on/hostb/error{WS}"));
            assert_eq!(response.status(), 400);
            assert!(response.headers().get("content-encoding").is_none());
            let vary: Vec<_> = response
                .headers()
                .get_all("vary")
                .iter()
                .map(|v| v.to_str().unwrap().to_string())
                .collect();
            assert!(vary.iter().any(|v| v == "Accept"));
            assert!(vary.iter().any(|v| v == "Origin"));
            let body: Value = response.json().unwrap();
            assert_eq!(body["error"], "broken");
        },
    );
}

#[test]
fn forwarded_uppercase_event_stream_closes_on_shutdown() {
    isolated(
        "host_forward::forwarded_uppercase_event_stream_closes_on_shutdown",
        || {
            let b = Fixture::host("hostb", "HB");
            let b_server = b.server(false);
            let identity = json_ok(b_server.get("/api/hosts?probe=false")).to_string();
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let remote = listener.local_addr().unwrap().port();
            thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let identity = identity.clone();
                    thread::spawn(move || {
                        let mut stream = stream;
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut first = String::new();
                        if reader.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                                break;
                            }
                        }
                        if first.starts_with("GET /api/events") {
                            let _ = stream.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Type: TEXT/EVENT-STREAM\r\n\r\n: ready\n\n",
                            );
                            let mut byte = [0];
                            let _ = stream.read(&mut byte);
                        } else {
                            let body = if first.starts_with("GET /api/hosts") {
                                identity.as_str()
                            } else {
                                ""
                            };
                            let _ = write!(
                                stream,
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                        }
                    });
                }
            });
            let (_a, _stub, mut server) = attached_dashboard(&b, remote, false);
            let response = server.get(&format!("/api/on/hostb/events{WS}"));
            assert_eq!(response.status(), 200);
            let started = Instant::now();
            assert!(server.terminate().success());
            assert!(started.elapsed() < Duration::from_secs(8));
            drop(response);
        },
    );
}

#[test]
fn forwarded_log_snapshot_and_stream_filter_legacy_agent_stdout_from_older_hosts() {
    isolated(
        "host_forward::forwarded_log_snapshot_and_stream_filter_legacy_agent_stdout_from_older_hosts",
        || {
            let b = Fixture::host("hostb", "HB");
            let b_server = b.server(false);
            let identity = json_ok(b_server.get("/api/hosts?probe=false")).to_string();
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let remote = listener.local_addr().unwrap().port();
            let snapshot_body = json!({
                "events": [
                    {
                        "ts": "2026-10-07T01:00:00Z",
                        "source": "codex",
                        "target": "orbit_engine::activity_job::cli_runner::supervisor",
                        "code": "INF",
                        "level": "info",
                        "message_html": "legacy-remote-stdout-relay",
                        "agent_stdout": true
                    },
                    {
                        "ts": "2026-10-07T01:00:01Z",
                        "source": "codex",
                        "target": "orbit_engine::activity_job::cli_runner::supervisor",
                        "code": "WRN",
                        "level": "warn",
                        "message_html": "legacy-remote-stderr-excerpt",
                        "agent_stdout": false
                    },
                    {
                        "ts": "2026-10-07T01:00:02Z",
                        "source": "job",
                        "target": "orbit.job.step_started",
                        "code": "INF",
                        "level": "info",
                        "message_html": "step <code>remote-op-snapshot</code> started"
                    }
                ],
                "offset": 123,
                "cursor": "123@oldgen"
            })
            .to_string();
            let sse_body = format!(
                "id: 124@oldgen\ndata: {}\n\nid: 125@oldgen\ndata: {}\n\nid: 126@oldgen\ndata: {}\n\n",
                json!({
                    "ts": "2026-10-07T01:00:03Z",
                    "source": "codex",
                    "target": "orbit.legacy",
                    "code": "INF",
                    "level": "info",
                    "message_html": "legacy-sse-agent-stdout",
                    "agent_stdout": true
                }),
                json!({
                    "ts": "2026-10-07T01:00:04Z",
                    "source": "codex",
                    "target": "orbit_engine::activity_job::cli_runner::supervisor",
                    "code": "WRN",
                    "level": "warn",
                    "message_html": "legacy-sse-supervisor-stderr",
                    "agent_stdout": false
                }),
                json!({
                    "ts": "2026-10-07T01:00:05Z",
                    "source": "job",
                    "target": "orbit.job.step_started",
                    "code": "INF",
                    "level": "info",
                    "message_html": "step <code>remote-op-stream</code> started"
                }),
            );
            thread::spawn(move || {
                for incoming in listener.incoming() {
                    let Ok(mut stream) = incoming else { break };
                    let identity = identity.clone();
                    let snapshot_body = snapshot_body.clone();
                    let sse_body = sse_body.clone();
                    thread::spawn(move || {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut first = String::new();
                        if reader.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                                break;
                            }
                        }
                        if first.starts_with("GET /api/log/stream") {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse_body}"
                            );
                        } else if first.starts_with("GET /api/log") {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{snapshot_body}",
                                snapshot_body.len()
                            );
                        } else {
                            let body = if first.starts_with("GET /api/hosts") {
                                identity.as_str()
                            } else {
                                ""
                            };
                            let _ = write!(
                                stream,
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                        }
                    });
                }
            });

            let (_a, _stub, mut server) = attached_dashboard(&b, remote, false);
            let snapshot = json_ok(server.get("/api/on/hostb/log?limit=20"));
            assert_eq!(snapshot["offset"], 123);
            assert_eq!(snapshot["cursor"], "123@oldgen");
            let events = snapshot["events"].as_array().unwrap();
            assert_eq!(
                events.len(),
                1,
                "only operational event survives: {snapshot}"
            );
            assert!(
                events[0]["message_html"]
                    .as_str()
                    .unwrap()
                    .contains("remote-op-snapshot")
            );
            let snapshot_text = snapshot.to_string();
            assert!(!snapshot_text.contains("legacy-remote-stdout-relay"));
            assert!(!snapshot_text.contains("legacy-remote-stderr-excerpt"));

            let sse_resp = server.get("/api/on/hostb/log/stream?cursor=123@oldgen");
            assert_eq!(sse_resp.status(), 200);
            let sse_text = sse_resp.text().unwrap();
            assert!(
                sse_text.contains("id: 126@oldgen") && sse_text.contains("remote-op-stream"),
                "operational SSE event must survive: {sse_text}"
            );
            assert!(
                !sse_text.contains("legacy-sse-agent-stdout")
                    && !sse_text.contains("legacy-sse-supervisor-stderr"),
                "legacy agent SSE frames must be filtered out: {sse_text}"
            );
            assert!(server.terminate().success());
        },
    );
}
