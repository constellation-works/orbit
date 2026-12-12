//! `orbit web serve` must exit promptly on SIGTERM even with open dashboard
//! connections (ORB-11246).
//!
//! Incident: a live `systemctl --user restart orbit-web.service` sent SIGTERM
//! to the running dashboard, but the process stayed in `stop-sigterm` for the
//! full `TimeoutStopUSec=90s` before systemd fell back to SIGKILL. Root cause:
//! `axum::serve(...).with_graceful_shutdown(...)` waits indefinitely for every
//! open connection to finish, and `/api/log/stream` (crates/orbit-web/src/api/log.rs)
//! is a long-lived SSE stream that only ends when the client disconnects or
//! the server tells it to close — a browser dashboard tab left open across a
//! restart never does either on its own.
//!
//! This test spawns the real `orbit web serve` binary, opens one idle and one
//! active (in-flight SSE) connection against it, sends SIGTERM, and asserts
//! the process exits well before systemd would have force-killed it — without
//! this test's own cleanup path (`Child::kill`, which is SIGKILL) ever firing.
//! It then confirms a fresh server on a new port serves `/healthz` normally,
//! proving the fix does not leave shutdown half-done.

// SIGTERM delivery is the behaviour under test.
#![cfg(unix)]
#![allow(missing_docs)]
// Integration fixtures use expect/unwrap for concise failure diagnostics.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use orbit_common::test_env;
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::tempdir;

use crate::bound_server::{Announcement, BoundServer};
use crate::web_fixture_io::{DeadlineStream, OPERATION_TIMEOUT, http_get, http_get_with_timeout};

/// Upper bound this test allows between SIGTERM and process exit. Generous
/// relative to orbit-web's own `SHUTDOWN_GRACE_PERIOD` (10s, see
/// `crates/orbit-web/src/serve.rs`) so the assertion only fires on a real
/// regression back to "hangs until systemd's SIGKILL", not on CI jitter, while
/// staying far below `orbit-web.service`'s `TimeoutStopUSec=90s`.
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(20);

/// Bound how much of a peer's response we accept before finding the HTTP head
/// delimiter. `DeadlineStream` independently bounds the elapsed time.
const SSE_RESPONSE_HEAD_LIMIT: usize = 16 * 1024;

/// How long to wait for the dashboard to start accepting connections.
const STARTUP_DEADLINE: Duration = Duration::from_secs(10);

/// Outer Rust cutoff before escalating to SIGKILL on the QA subreaper group.
/// Covers the embedded Python `handle_term` cleanup budget (0.4 s TERM grace
/// + 2.0 s post-SIGKILL reap window) plus headroom for `/proc` scans and exit.
#[cfg(target_os = "linux")]
const SUBREAPER_TERMINATE_CUTOFF: Duration = Duration::from_secs(4);

/// Embedded Python subreaper that owns the QA process group and enforces the
/// 0.4 s TERM grace + 2.0 s post-SIGKILL reap window on SIGTERM.
#[cfg(target_os = "linux")]
const QA_SUBREAPER_RUNNER: &str = r#"
import ctypes, os, signal, subprocess, sys, time
script, child_pid_file, observed_pid_file, descendant_pid_file = sys.argv[1:5]
libc = ctypes.CDLL(None)
if libc.prctl(36, 1, 0, 0, 0) != 0:
    raise SystemExit("prctl(PR_SET_CHILD_SUBREAPER) failed")

def proc_state(pid):
    try:
        with open(f"/proc/{pid}/stat") as handle:
            stat = handle.read()
    except OSError:
        return None
    try:
        return stat.rsplit(")", 1)[1].split()[0]
    except (IndexError, ValueError):
        return None

def read_pid(path):
    try:
        pid = int(open(path).read().strip())
    except (OSError, ValueError):
        return 0
    return pid if pid > 1 else 0

def classify(pid):
    if not pid:
        return "missing"
    state = proc_state(pid)
    if state == "Z":
        return "zombie_left_by_harness"
    if state is not None:
        return "alive"
    try:
        waited, status = os.waitpid(pid, os.WNOHANG)
    except ChildProcessError:
        return "reaped"
    if waited == pid:
        note_reap(pid, status)
        return "zombie_left_by_harness"
    return "reaped"

def proc_identity(pid):
    # (process group, start time) from one read of /proc/<pid>/stat, so the
    # group and the incarnation come from the same observation. None once the
    # process is gone; any other read failure propagates as an OSError.
    try:
        with open(f"/proc/{pid}/stat") as handle:
            stat = handle.read()
    except (FileNotFoundError, ProcessLookupError):
        return None
    fields = stat.rsplit(")", 1)[1].split()
    return int(fields[2]), int(fields[19])

def group_members(pgid):
    # Members of the group as (pid, starttime), or None when the table cannot
    # be read, which callers count as unverified rather than empty.
    try:
        names = os.listdir("/proc")
    except OSError:
        return None
    members = []
    for name in names:
        if not name.isdigit():
            continue
        pid = int(name)
        if pid <= 1:
            continue
        try:
            identity = proc_identity(pid)
        except (OSError, IndexError, ValueError):
            return None
        if identity is not None and identity[0] == pgid:
            members.append((pid, identity[1]))
    return members

def others_alive():
    members = group_members(os.getpgrp())
    if members is None:
        return True
    me = os.getpid()
    return any(pid != me for pid, _ in members)

reaped_status = {}
reap_hold_until = None
term_watch = {"after_term": "missing", "reaped_by": "", "unverified": 0, "descendant_term": "missing"}

def note_reap(pid, status):
    if pid > 0:
        reaped_status[pid] = status

def reap_zombies():
    if reap_hold_until is not None and time.monotonic() < reap_hold_until:
        return
    while True:
        try:
            pid, status = os.waitpid(-1, os.WNOHANG)
        except ChildProcessError:
            return
        if pid == 0:
            return
        note_reap(pid, status)

def ignores_term(pid):
    # Linux SigIgn uses bit (signum - 1). SIGTERM is 15, so the bit is 0x4000.
    if not pid:
        return ""
    term_bit = 1 << (signal.SIGTERM - 1)
    try:
        with open(f"/proc/{pid}/status") as handle:
            for line in handle:
                if line.startswith("SigIgn:"):
                    mask = int(line.split()[1], 16)
                    return "1" if mask & term_bit else "0"
    except (OSError, ValueError, IndexError):
        return "0"
    return "0"

def descendant_liveness(pid):
    if not pid:
        return "missing"
    state = proc_state(pid)
    if state is None:
        return "gone"
    if state == "Z":
        return "zombie"
    return "alive"

def observe_after_term(pid):
    # Wait out delivery. A default disposition dies in this window; SIG_IGN stays.
    if not pid:
        return "missing"
    deadline = time.monotonic() + 0.2
    while True:
        state = descendant_liveness(pid)
        if state != "alive" or time.monotonic() >= deadline:
            return state
        reap_zombies()
        time.sleep(0.02)

def reaped_signal(pid):
    status = reaped_status.get(pid)
    if not pid or status is None:
        return ""
    if os.WIFSIGNALED(status):
        return str(os.WTERMSIG(status))
    if os.WIFEXITED(status):
        return "exit:%d" % os.WEXITSTATUS(status)
    return "unknown"

def signal_confirmed(pid, starttime, pgid, sig):
    # Signal only through a pidfd bound to the observed incarnation, as
    # scripts/qa/test-qa-full-sweep.py _signal_confirmed does: a bare kill(pid)
    # can reach an unrelated process when a member exits and its PID is
    # reused between observation and delivery. Returns "sent", "gone" (the
    # observed incarnation is no longer a member, nothing was signalled) or
    # "unverified" (no identity-bound handle: nothing is sent).
    if not hasattr(os, "pidfd_open") or not hasattr(signal, "pidfd_send_signal"):
        return "unverified"
    try:
        pidfd = os.pidfd_open(pid, 0)
    except ProcessLookupError:
        return "gone"
    except OSError:
        return "unverified"
    try:
        try:
            identity = proc_identity(pid)
        except (OSError, IndexError, ValueError):
            return "unverified"
        if identity != (pgid, starttime):
            return "gone"
        try:
            signal.pidfd_send_signal(pidfd, sig)
        except ProcessLookupError:
            return "gone"
        except OSError:
            return "unverified"
        return "sent"
    finally:
        os.close(pidfd)

def signal_others(sig):
    # Every refused or unobservable delivery is counted as unverified cleanup.
    # Returns {pid: result} for the observed members (excluding this process),
    # so callers can require delivery to a watched PID instead of assuming a
    # later KILL proves the earlier TERM was sent.
    pgid = os.getpgrp()
    members = group_members(pgid)
    if members is None:
        term_watch["unverified"] += 1
        return {}
    me = os.getpid()
    results = {}
    for pid, starttime in members:
        if pid == me:
            continue
        result = signal_confirmed(pid, starttime, pgid, sig)
        results[pid] = result
        if result == "unverified":
            term_watch["unverified"] += 1
    return results

def wait_for_group_reap(timeout, resignal_after=None):
    deadline = time.monotonic() + timeout
    resignal_deadline = None if resignal_after is None else time.monotonic() + resignal_after
    resignaled = False
    while True:
        reap_zombies()
        if not others_alive():
            return False
        now = time.monotonic()
        if resignal_deadline is not None and not resignaled and now >= resignal_deadline:
            signal_others(signal.SIGKILL)
            resignaled = True
        remaining = deadline - now
        if remaining <= 0:
            return True
        time.sleep(min(0.02, remaining))

def finish(proc, rc, descendant_pid):
    # Polite signal, bounded grace, then SIGKILL. A membership probe that
    # cannot answer counts as survival. Skip this process: it is the reaper.
    # Sample the descendant after SIGTERM and before any SIGKILL, so a child
    # that died from the first signal cannot be reported as escalated.
    # Record whether TERM reached the watched descendant: a later KILL must
    # not stand in for a missed TERM.
    term_results = signal_others(signal.SIGTERM)
    if not descendant_pid:
        term_watch["descendant_term"] = "missing"
    elif descendant_pid in term_results:
        term_watch["descendant_term"] = term_results[descendant_pid]
    elif descendant_liveness(descendant_pid) == "gone":
        term_watch["descendant_term"] = "gone"
    else:
        term_watch["descendant_term"] = "unverified"
        term_watch["unverified"] += 1
    if rc is None:
        try:
            rc = proc.wait(timeout=0.5)
        except subprocess.TimeoutExpired:
            rc = None
    term_watch["after_term"] = observe_after_term(descendant_pid)
    if rc is None:
        signal_others(signal.SIGKILL)
        rc = proc.wait(timeout=5)
    wait_for_group_reap(5.0, resignal_after=1.0)
    reap_zombies()
    term_watch["reaped_by"] = reaped_signal(descendant_pid)
    return rc

def handle_term(_signum, _frame):
    global reap_hold_until
    # The Rust guard already sent SIGTERM to the group. Reap what died, then
    # SIGKILL any descendant that ignored it, before this process exits.
    term_started = time.monotonic()
    wait_for_group_reap(0.4)
    signal_others(signal.SIGKILL)
    late_reap_hold = float(os.environ.get("QA_LATE_REAP_AFTER_KILL_SECS", "0"))
    if late_reap_hold > 0:
        reap_hold_until = time.monotonic() + late_reap_hold
    still_alive = wait_for_group_reap(2.0)
    reap_hold_until = None
    reap_zombies()
    if late_reap_hold > 0:
        descendant = read_pid(descendant_pid_file)
        print(f"late_reap_done={0 if still_alive else 1}")
        print(f"late_reap_elapsed_ms={int((time.monotonic() - term_started) * 1000)}")
        print(f"late_reap_descendant_reaped_by={reaped_signal(descendant)}")
        print(f"late_reap_group_survived={1 if others_alive() else 0}")
        marker = os.environ.get("QA_LATE_REAP_MARKER_FILE", "")
        if marker:
            with open(marker, "w") as handle:
                handle.write(
                    f"done={0 if still_alive else 1}\n"
                    f"reaped_by={reaped_signal(descendant)}\n"
                    f"group_survived={1 if others_alive() else 0}\n"
                )
    sys.stdout.flush()
    sys.stderr.flush()
    os._exit(143)

if os.environ.get("QA_RUNNER_IGNORE_TERM") == "1":
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
else:
    signal.signal(signal.SIGTERM, handle_term)
boundary = os.environ.get("QA_BOUNDARY", "")
start = time.monotonic()
proc = subprocess.Popen(["bash", script])
rc = None
timed_out = 0
while True:
    try:
        rc = proc.wait(timeout=0.05)
        break
    except subprocess.TimeoutExpired:
        # Once the parent has recorded the held child, do not wait out the
        # recipe's readiness loop. That is the timeout under test.
        if boundary == "timeout" and os.path.isfile(observed_pid_file) and os.path.getsize(observed_pid_file) > 0:
            timed_out = 1
            break
        if time.monotonic() - start > float(os.environ.get("QA_RUNNER_TIMEOUT", "10")):
            timed_out = 1
            break
observed = read_pid(observed_pid_file)
published = read_pid(child_pid_file)
descendant = read_pid(descendant_pid_file)
# The stub writes the ready FIFO only after the descendant inherits SIG_IGN,
# and the hook waits on that FIFO, so this read is before teardown.
descendant_ignores_term = ignores_term(descendant)
child = observed or published
child_state = classify(child)
descendant_state = classify(descendant)
rc = finish(proc, rc, descendant)
reap_zombies()

def after(pid):
    if not pid:
        return "missing"
    return "gone" if proc_state(pid) is None else "present"

print(f"harness_timeout={timed_out}")
print(f"harness_rc={rc}")
print(f"elapsed_ms={int((time.monotonic() - start) * 1000)}")
print(f"observed_pid={observed or ''}")
print(f"published_pid={published or ''}")
print(f"child_pid={child or ''}")
print(f"child_state={child_state}")
print(f"descendant_pid={descendant or ''}")
print(f"descendant_state={descendant_state}")
print(f"descendant_ignores_term={descendant_ignores_term}")
print(f"descendant_term={term_watch['descendant_term']}")
print(f"descendant_after_term={term_watch['after_term']}")
print(f"descendant_reaped_by={term_watch['reaped_by']}")
print(f"child_after={after(child)}")
print(f"descendant_after={after(descendant)}")
print(f"group_survived={1 if others_alive() else 0}")
print(f"cleanup_unverified={term_watch['unverified']}")
sys.stdout.flush()
"#;

/// Own the QA runner and every descendant in its process group.
///
/// Drop and the deadline path send SIGTERM while this child is still unreaped,
/// so the group id cannot have been reused, then SIGKILL only if it is still
/// the live leader. When spawned inside an isolated subreaper test process,
/// `terminate` also explicitly reaps any orphaned descendants adopted by that
/// subreaper after SIGKILL escalation.
#[cfg(target_os = "linux")]
struct OwnedRunner {
    child: Child,
    adopt_descendants: bool,
    adopted_reaps: Vec<(libc::pid_t, libc::c_int)>,
}

#[cfg(target_os = "linux")]
impl OwnedRunner {
    fn spawn(command: &mut Command) -> Self {
        Self::spawn_inner(command, false)
    }

    fn spawn_in_subreaper(command: &mut Command) -> Self {
        Self::spawn_inner(command, true)
    }

    fn spawn_inner(command: &mut Command, adopt_descendants: bool) -> Self {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        let child = command.spawn().expect("spawn subreaper runner");
        Self {
            child,
            adopt_descendants,
            adopted_reaps: Vec::new(),
        }
    }

    fn adopted_reap_signal(&self, pid: libc::pid_t) -> Option<libc::c_int> {
        self.adopted_reaps
            .iter()
            .rev()
            .find_map(|&(reaped_pid, status)| {
                (reaped_pid == pid && libc::WIFSIGNALED(status)).then(|| libc::WTERMSIG(status))
            })
    }

    fn terminate(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            if self.adopt_descendants {
                self.reap_adopted_descendants();
            }
            return;
        }
        let pgid = self.child.id() as libc::pid_t;
        if pgid <= 1 {
            return;
        }
        // SAFETY: `pgid` is the pid of this unreaped child, which leads the
        // group created at spawn. `kill(-pgid)` signals only that group.
        unsafe { libc::kill(-pgid, libc::SIGTERM) };
        let deadline = Instant::now() + SUBREAPER_TERMINATE_CUTOFF;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => {
                    if self.adopt_descendants {
                        self.reap_adopted_descendants();
                    }
                    return;
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => break,
            }
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            // SAFETY: the leader is still unreaped, so the group id is still
            // the one this fixture created.
            unsafe { libc::kill(-pgid, libc::SIGKILL) };
            let _ = self.child.wait();
        }
        if self.adopt_descendants {
            self.reap_adopted_descendants();
        }
    }

    fn reap_adopted_descendants(&mut self) {
        let deadline = Instant::now() + SUBREAPER_TERMINATE_CUTOFF;
        loop {
            loop {
                let mut status: libc::c_int = 0;
                // SAFETY: `adopt_descendants` is enabled only inside an
                // isolated subreaper test process with no concurrent child
                // owners, so `waitpid(-1, WNOHANG)` reaps only this fixture's
                // adopted descendants without touching any other test's child.
                let rc = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
                if rc > 0 {
                    self.adopted_reaps.push((rc, status));
                    continue;
                }
                if rc == -1 {
                    match std::io::Error::last_os_error().raw_os_error() {
                        Some(libc::EINTR) => continue,
                        Some(libc::ECHILD) => return,
                        _ => return,
                    }
                }
                break;
            }
            if Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_finished(&mut self, deadline: Duration) -> Option<std::process::ExitStatus> {
        let start = Instant::now();
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                if self.adopt_descendants {
                    self.reap_adopted_descendants();
                }
                return Some(status);
            }
            if start.elapsed() >= deadline {
                self.terminate();
                return self.child.try_wait().ok().flatten();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn output_text(&mut self) -> (String, String) {
        fn read_capped(pipe: impl Read) -> String {
            let mut text = String::new();
            let _ = pipe.take(256 * 1024).read_to_string(&mut text);
            text
        }
        let stdout = self
            .child
            .stdout
            .take()
            .map(read_capped)
            .unwrap_or_default();
        let stderr = self
            .child
            .stderr
            .take()
            .map(read_capped)
            .unwrap_or_default();
        (stdout, stderr)
    }
}

#[cfg(target_os = "linux")]
impl Drop for OwnedRunner {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[test]
fn dashboard_exits_promptly_on_sigterm_with_open_connections() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).expect("create home");

    let mut server = spawn_dashboard(&home);
    let port = server
        .wait_for_address(STARTUP_DEADLINE)
        .expect("dashboard bound")
        .port();

    // Idle connection: accepted by the listener, no request in flight. Must
    // not, by itself, block a graceful shutdown.
    let idle = DeadlineStream::connect(port, OPERATION_TIMEOUT).expect("open idle connection");

    // Active connection: an in-flight `/api/log/stream` SSE response, the
    // exact shape of open connection the 2026-09-05 restart hung on. Confirm
    // it is actually streaming before sending SIGTERM.
    let active = open_sse(port, OPERATION_TIMEOUT);

    let before_sigterm = Instant::now();
    send_sigterm(&server);

    let status = wait_with_deadline(&mut server, SHUTDOWN_DEADLINE).unwrap_or_else(|| {
        panic!(
            "orbit web serve did not exit within {SHUTDOWN_DEADLINE:?} of SIGTERM \
             with an open SSE connection -- this is the systemd stop-sigterm \
             timeout this test guards against (ORB-11246)"
        )
    });
    let shutdown_duration = before_sigterm.elapsed();
    // `shutdown_duration` is the restart-duration evidence for the
    // acceptance criterion; the assertion message below reports it.
    assert!(
        status.success(),
        "expected the in-process graceful-shutdown path to exit cleanly \
         within {SHUTDOWN_DEADLINE:?}, got {status:?} after {shutdown_duration:?}; \
         stderr tail: {}",
        server.stderr_tail()
    );

    drop(idle);
    drop(active);

    // A fresh server on a new port must come up and serve /healthz normally:
    // shutdown must not have wedged process-owned resources (log-stream gate
    // permits, etc) that a restarted process would inherit.
    let mut restarted = spawn_dashboard(&home);
    let port2 = restarted
        .wait_for_address(STARTUP_DEADLINE)
        .expect("restarted dashboard bound")
        .port();
    let body = http_get(port2, "/healthz");
    assert!(
        body.contains("ok"),
        "expected /healthz to report ok after restart, got: {body}"
    );

    let before_sigterm2 = Instant::now();
    send_sigterm(&restarted);
    let status2 = wait_with_deadline(&mut restarted, SHUTDOWN_DEADLINE)
        .expect("restarted server did not exit within the shutdown deadline");
    let shutdown_duration2 = before_sigterm2.elapsed();
    assert!(
        status2.success(),
        "expected the restarted dashboard to exit cleanly within {SHUTDOWN_DEADLINE:?}, \
         got {status2:?} after {shutdown_duration2:?}; stderr tail: {}",
        restarted.stderr_tail()
    );
}

fn open_sse(port: u16, timeout: Duration) -> DeadlineStream {
    let mut active = DeadlineStream::connect(port, timeout).expect("open active connection");
    active
        .write_all(
            b"GET /api/log/stream HTTP/1.1\r\n\
              Host: 127.0.0.1\r\n\
              Connection: keep-alive\r\n\r\n",
        )
        .expect("send SSE request");
    let head = read_http_head(&mut active, SSE_RESPONSE_HEAD_LIMIT)
        .expect("read complete SSE response head");
    assert_sse_response_head(&head).unwrap_or_else(|error| {
        panic!(
            "expected an open SSE stream before sending SIGTERM: {error}; head={:?}",
            String::from_utf8_lossy(&head)
        )
    });

    active
}

fn read_http_head(reader: &mut impl Read, byte_limit: usize) -> io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(byte_limit.min(1024));
    loop {
        if let Some(delimiter) = head.windows(4).position(|window| window == b"\r\n\r\n") {
            head.truncate(delimiter + 4);
            return Ok(head);
        }
        if head.len() == byte_limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("HTTP response head exceeded {byte_limit} bytes without a delimiter"),
            ));
        }

        let remaining = byte_limit - head.len();
        let mut buffer = [0_u8; 1024];
        let read_limit = remaining.min(buffer.len());
        let count = reader.read(&mut buffer[..read_limit])?;
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "HTTP response ended before the complete head delimiter",
            ));
        }
        head.extend_from_slice(&buffer[..count]);
    }
}

fn assert_sse_response_head(head: &[u8]) -> io::Result<()> {
    if !head.ends_with(b"\r\n\r\n") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "HTTP response head is not terminated",
        ));
    }
    let text = std::str::from_utf8(head).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("HTTP head is not UTF-8: {error}"),
        )
    })?;
    let mut lines = text[..text.len() - 4].split("\r\n");
    let status_line = lines.next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "HTTP response head has no status line",
        )
    })?;
    let mut status_fields = status_line.split_whitespace();
    let version = status_fields.next();
    let status = status_fields.next();
    if !matches!(version, Some("HTTP/1.0" | "HTTP/1.1")) || status != Some("200") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected HTTP/1.x status 200, got {status_line:?}"),
        ));
    }

    let mut content_type = None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed HTTP response header {line:?}"),
            )
        })?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed HTTP response header name {name:?}"),
            ));
        }
        if name.eq_ignore_ascii_case("content-type") && content_type.replace(value.trim()).is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP response has multiple Content-Type headers",
            ));
        }
    }

    let content_type = content_type.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "HTTP response has no Content-Type header",
        )
    })?;
    if !content_type
        .split(';')
        .next()
        .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("text/event-stream"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected text/event-stream, got {content_type:?}"),
        ));
    }
    Ok(())
}

/// A stalled peer must fail before releasing the peer, unwind through the
/// live dashboard's guard, and reap it instead of leaking a fixture process.
#[test]
fn stalled_http_and_sse_reads_fail_with_deadlines_and_reap_the_dashboard() {
    for (name, sse, prefix) in [
        ("HTTP without response bytes", false, b"".as_slice()),
        (
            "HTTP without EOF",
            false,
            b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nok".as_slice(),
        ),
        ("SSE without response head", true, b"".as_slice()),
        (
            "SSE response head without its delimiter",
            true,
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n".as_slice(),
        ),
    ] {
        exercise_stalled_peer(name, sse, prefix);
    }
}

fn exercise_stalled_peer(name: &str, sse: bool, prefix: &'static [u8]) {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).expect("create home");
    let mut port = None;
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind stalled peer");
    let peer_port = listener.local_addr().expect("stalled peer address").port();
    listener.set_nonblocking(true).expect("nonblocking accept");
    let (release, released) = std::sync::mpsc::sync_channel(1);
    let (request_seen, seen) = std::sync::mpsc::sync_channel(1);
    let mut spawned = None;
    let mut started = None;
    let (result, elapsed) = std::thread::scope(|scope| {
        let peer = scope.spawn(move || {
            // Safety ceilings also bound a broken client/fixture. Successful
            // execution releases this peer explicitly, never by sleeping.
            let deadline = Instant::now() + test_env::FIXTURE_STEP_DEADLINE;
            let mut socket = loop {
                if released.try_recv().is_ok() {
                    return;
                }
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "stalled peer accept deadline");
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(error) => panic!("stalled peer accept: {error}"),
                }
            };
            socket.set_nonblocking(false).expect("blocking peer IO");
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .expect("stalled peer request deadline");
                socket
                    .set_read_timeout(Some(remaining))
                    .expect("peer read timeout");
                let mut byte = [0];
                socket.read_exact(&mut byte).expect("peer reads request");
                request.push(byte[0]);
                assert!(request.len() < 4096, "fixture request is bounded");
            }
            socket
                .set_write_timeout(Some(test_env::FIXTURE_STEP_DEADLINE))
                .expect("peer write timeout");
            socket.write_all(prefix).expect("write partial response");
            request_seen.send(()).expect("report request received");
            released
                .recv_timeout(test_env::FIXTURE_STEP_DEADLINE)
                .expect("peer must be released after the client fails");
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut server = spawn_dashboard(&home);
            port = Some(
                server
                    .wait_for_address(STARTUP_DEADLINE)
                    .expect("dashboard bound")
                    .port(),
            );
            assert!(matches!(server.try_wait(), Ok(None)), "dashboard is alive");
            spawned = Some(server.id());
            started = Some(Instant::now());
            let timeout = Duration::from_secs(1);
            if sse {
                let _ = open_sse(peer_port, timeout);
            } else {
                http_get_with_timeout(peer_port, "/healthz", timeout);
            }
        }));
        let elapsed = started.map(|started| started.elapsed());
        let _ = release.send(());
        peer.join().expect("stalled peer completed");
        (result, elapsed)
    });
    seen.try_recv()
        .expect("peer received the full fixture request");
    let pid = spawned.expect("dashboard was listening before the IO failure");
    let failure = result.expect_err("stalled IO must unwind through the child guard");
    let diagnostic = failure
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| failure.downcast_ref::<&str>().copied())
        .expect("IO panic includes a diagnostic");
    assert!(
        diagnostic.contains("response read")
            && diagnostic.contains("fixture operation deadline")
            && diagnostic.contains(&peer_port.to_string()),
        "{name} must report the failed operation, deadline and peer: {diagnostic}"
    );
    assert!(
        elapsed.expect("IO started") < Duration::from_secs(10),
        "{name} must bound the 1s IO deadline plus child cleanup, got {elapsed:?}"
    );
    // SAFETY: signal zero only probes the fixture PID; waitpid verifies that
    // the guard reaped it rather than leaving a zombie behind.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    assert_eq!(
        unsafe { libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), libc::WNOHANG) },
        -1
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
    assert!(
        DeadlineStream::connect(port.expect("dashboard bound"), OPERATION_TIMEOUT).is_err(),
        "the dashboard must release its listening port during unwinding"
    );
}

/// The scripted dashboard QA recipe in `docs/development/qa.md` must not abandon
/// its server when SIGTERM lands between the spawn, the PID capture and the
/// token capture (ORB-25593), nor terminate a background job its caller
/// started when it runs in the documented `( )` subshell and the signal lands
/// before the spawn (ORB-25606: the subshell inherits the caller's `$!`). A
/// Bash `DEBUG` hook fires the signal deterministically just before the spawn
/// and each assignment. The two post-spawn boundaries hold the stub on a FIFO
/// before it can publish its PID; the hook records `$!`, and a Linux
/// subreaper parent proves that exact child was reaped. `unreaped` and
/// `timeout` leave that child and a SIGTERM-ignoring descendant alive, and
/// the parent must notice and sweep the process group it owns. The descendant
/// inherits that ignore disposition before the stub publishes readiness, and
/// both cases require the disposition to be set before teardown, SIGTERM to be
/// sent to the descendant, the descendant to survive it, and SIGKILL to reap it.
/// `wrapper_stall`
/// stops the outer wrapper just after it starts the caller's job, before the
/// recipe runs: the runner times out, and the sweep must reap the wrapper and
/// that job so output collection reaches EOF (ORB-25620).
#[cfg(target_os = "linux")]
#[test]
fn dashboard_qa_recipe_reaps_child_when_interrupted_at_identity_boundaries() {
    for boundary in [
        "before_spawn",
        "spawn_pid",
        "pid_token",
        "none",
        "unreaped",
        "timeout",
        "wrapper_stall",
    ] {
        exercise_qa_recipe_boundary(boundary);
    }
}

#[cfg(target_os = "linux")]
fn exercise_qa_recipe_boundary(boundary: &str) {
    use std::path::Path;

    let temp = tempdir().expect("tempdir");
    let qa_base = temp.path().join("qa");
    let shots = qa_base.join("shots");
    std::fs::create_dir_all(&shots).expect("create shots");
    std::fs::write(shots.join("sentinel.txt"), "keep").expect("write sentinel");
    let qa_repo = temp.path().join("repo");
    std::fs::create_dir_all(&qa_repo).expect("create qa repo");

    let docs = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/development/qa.md"),
    )
    .expect("read qa.md");
    let section = docs
        .find("#### Scripted dashboard QA")
        .expect("scripted QA section");
    let fence = docs[section..]
        .find("```bash\n")
        .map(|index| section + index + "```bash\n".len())
        .expect("scripted QA bash fence");
    let end = docs[fence..]
        .find("\n```")
        .map(|index| fence + index)
        .expect("scripted QA fence end");
    let mut recipe = docs[fence..end].to_string();

    let serve_start = recipe.find("SERVE_CMD=(").expect("SERVE_CMD line");
    let serve_end = recipe[serve_start..]
        .find('\n')
        .map(|index| serve_start + index)
        .expect("SERVE_CMD line end");
    recipe.replace_range(
        serve_start..serve_end,
        // Hold `spawn_pid` and `pid_token` before `$$` is published, so the
        // runner cannot learn the PID from the child. `unreaped` and `timeout`
        // ignore SIGTERM in this shell, then fork. The descendant inherits
        // that disposition — an ignored signal is kept across fork and exec —
        // and this shell restores the default before writing the ready FIFO.
        // The DEBUG hook waits on that FIFO, so teardown cannot start until
        // the descendant already ignores SIGTERM.
        r#"SERVE_CMD=(/bin/sh -c 'case "$QA_BOUNDARY" in unreaped|timeout) trap "" TERM; (exec sleep 300) & printf "%s\n" "$!" >"$QA_BASE/descendant.pid"; trap - TERM; printf ready >"$QA_BASE/ready.fifo"; read -r _ <"$QA_BASE/hold.fifo" ;; spawn_pid|pid_token) read -r _ <"$QA_BASE/hold.fifo" ;; esac; echo $$ >"$QA_BASE/child.pid"; exec /usr/bin/python3 "$QA_BASE/listener.py"')"#,
    );
    // The stub owns its loopback listener: it binds an ephemeral port, announces
    // that port and keeps it open until it exits. A fixed announced port would
    // let an unrelated local service decide the recipe's "still listening"
    // teardown probe (STD-04 §R7).
    std::fs::write(
        qa_base.join("listener.py"),
        r#"import os, socket, time
listener = socket.socket()
listener.bind(("127.0.0.1", 0))
listener.listen(8)
port = listener.getsockname()[1]
with open(os.path.join(os.environ["QA_BASE"], "port"), "w") as handle:
    handle.write(str(port))
print(f"Dashboard listening on http://127.0.0.1:{port}", flush=True)
time.sleep(300)
"#,
    )
    .expect("write listener stub");
    // Patterns are single-quoted: `$!` inside double quotes would expand in
    // the DEBUG trap and miss the assignment command.
    let hook = r#"
browser_start() { :; }
browser_shoot() { qa_listening "${1##*:}" || return 1; echo shot > "$SHOTS/dashboard-dark-1280.png"; }
browser_close() { :; }
__boundary_fired=
__record_child() {
  [ -n "${!:-}" ] || return 0
  [ "${!:-}" = "${QA_SPAWN_PRIOR:-}" ] && return 0
  printf '%s\n' "$!" > "$QA_BASE/observed.pid"
}
__hook() {
  case "$BASH_COMMAND" in
    'qa_serve_start 30') [ "$QA_BOUNDARY" = before_spawn ] || return 0 ;;
    'SERVER_PID=$!')
      if [ "$QA_BOUNDARY" = unreaped ] || [ "$QA_BOUNDARY" = timeout ]; then
        read -r _ < "$QA_BASE/ready.fifo"
      fi
      __record_child
      case "$QA_BOUNDARY" in spawn_pid|unreaped) ;; *) return 0 ;; esac
      ;;
    'SERVER_TOKEN="$(qa_token "$SERVER_PID")"')
      __record_child
      [ "$QA_BOUNDARY" = pid_token ] || return 0
      ;;
    *) return 0 ;;
  esac
  [ -n "$__boundary_fired" ] && return 0
  __boundary_fired=1
  trap - DEBUG
  if [ "$QA_BOUNDARY" = unreaped ]; then kill -KILL "$BASHPID"; else kill -TERM "$BASHPID"; fi
}
trap __hook DEBUG
set -T
"#;
    let capture = recipe
        .find("# Capture.")
        .expect("capture marker in QA recipe");
    recipe.insert_str(capture, hook);
    // The documented form: the recipe runs in a `( )` subshell, after the
    // caller started a background job whose PID the subshell inherits in `$!`.
    let recipe = format!(
        r#"sleep 300 &
caller_job=$!
echo "caller_job_pid=$caller_job"
[ "$QA_BOUNDARY" = wrapper_stall ] && kill -STOP "$$"
(
{recipe}
)
sub_rc=$?
sleep 0.3
if kill -0 "$caller_job" 2>/dev/null; then echo caller_job=alive; kill -KILL "$caller_job"; else echo caller_job=terminated; fi
exit "$sub_rc"
"#
    );
    let script_path = temp.path().join("script.sh");
    std::fs::write(&script_path, recipe).expect("write QA harness");

    let child_pid_file = qa_base.join("child.pid");
    let observed_pid_file = qa_base.join("observed.pid");
    let descendant_pid_file = qa_base.join("descendant.pid");
    make_fifo(&qa_base.join("hold.fifo"));
    make_fifo(&qa_base.join("ready.fifo"));
    let mut command = Command::new("/usr/bin/python3");
    command
        .arg("-c")
        .arg(QA_SUBREAPER_RUNNER)
        .arg(&script_path)
        .arg(&child_pid_file)
        .arg(&observed_pid_file)
        .arg(&descendant_pid_file)
        .env("QA_BASE", &qa_base)
        .env("QA_HOME", temp.path().join("home"))
        .env("QA_REPO", &qa_repo)
        .env("QA_BOUNDARY", boundary)
        .env("QA_TERM_GRACE", "5")
        // The stalled wrapper never reaches the recipe, so only the runner
        // timeout ends it; keep that wait short.
        .env(
            "QA_RUNNER_TIMEOUT",
            if boundary == "wrapper_stall" {
                "2"
            } else {
                "10"
            },
        )
        .env("ORBIT_BIN", "/bin/true")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut runner = OwnedRunner::spawn(&mut command);
    let started = Instant::now();
    let status = runner
        .wait_finished(Duration::from_secs(25))
        .unwrap_or_else(|| panic!("{boundary}: subreaper runner did not finish"));
    let (stdout, stderr) = runner.output_text();
    let field = |name: &str| {
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .unwrap_or("")
            .to_string()
    };
    assert!(
        status.success(),
        "{boundary}: runner failed: {stdout} {stderr}"
    );
    let expect_timeout = if matches!(boundary, "timeout" | "wrapper_stall") {
        "1"
    } else {
        "0"
    };
    assert_eq!(
        field("harness_timeout="),
        expect_timeout,
        "{boundary}: unexpected timeout flag: {stdout} {stderr}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{boundary}: harness took too long: {stdout}"
    );
    // The timeout sweep stops the recipe before its epilogue can report the
    // caller's job. Every path that returns to the outer script must leave it.
    if !matches!(boundary, "timeout" | "wrapper_stall") {
        assert_eq!(
            field("caller_job="),
            "alive",
            "{boundary}: the caller's own background job must be left untouched: {stdout} {stderr}"
        );
    }
    let expected_rc = match boundary {
        "none" => Some("0"),
        "unreaped" => Some("137"),
        "timeout" | "wrapper_stall" => None,
        _ => Some("143"),
    };
    if let Some(expected_rc) = expected_rc {
        assert_eq!(
            field("harness_rc="),
            expected_rc,
            "{boundary}: unexpected harness exit: {stdout} {stderr}"
        );
    }
    let expected_child = match boundary {
        "before_spawn" | "wrapper_stall" => "missing",
        "unreaped" | "timeout" => "alive",
        _ => "reaped",
    };
    assert_eq!(
        field("child_state="),
        expected_child,
        "{boundary}: unexpected child state: {stdout} {stderr}"
    );
    let expected_after = if matches!(boundary, "before_spawn" | "wrapper_stall") {
        "missing"
    } else {
        "gone"
    };
    assert_eq!(
        field("child_after="),
        expected_after,
        "{boundary}: child was not reaped: {stdout} {stderr}"
    );
    let expected_descendant = if matches!(boundary, "unreaped" | "timeout") {
        "alive"
    } else {
        "missing"
    };
    assert_eq!(
        field("descendant_state="),
        expected_descendant,
        "{boundary}: unexpected descendant state: {stdout} {stderr}"
    );
    let expected_descendant_after = if matches!(boundary, "unreaped" | "timeout") {
        "gone"
    } else {
        "missing"
    };
    assert_eq!(
        field("descendant_after="),
        expected_descendant_after,
        "{boundary}: descendant was not reaped: {stdout} {stderr}"
    );
    // Checked before cleanup_unverified: an unverified TERM also counts as
    // unverified cleanup, which would otherwise be the only failure reported.
    if matches!(boundary, "unreaped" | "timeout") {
        assert_eq!(
            field("descendant_term="),
            "sent",
            "{boundary}: SIGTERM was not sent to the recorded descendant: {stdout} {stderr}"
        );
    }
    assert_eq!(
        field("group_survived="),
        "0",
        "{boundary}: owned process group still has a member: {stdout} {stderr}"
    );
    assert_eq!(
        field("cleanup_unverified="),
        "0",
        "{boundary}: a group member was signalled without a confirmed identity or could not be observed: {stdout} {stderr}"
    );
    // The held stub must not publish. The normal run publishes the same PID
    // the parent recorded.
    let published_on_disk = std::fs::read_to_string(&child_pid_file)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    if boundary == "none" {
        assert_eq!(
            field("published_pid="),
            field("observed_pid="),
            "{boundary}: parent and child disagree on the server pid: {stdout} {stderr}"
        );
        assert!(
            published_on_disk.is_some(),
            "{boundary}: normal stub did not publish its pid: {stdout}"
        );
    } else {
        assert_eq!(
            field("published_pid="),
            "",
            "{boundary}: stub published a pid the fixture must not need: {stdout} {stderr}"
        );
        assert!(
            published_on_disk.is_none(),
            "{boundary}: pid file exists: {published_on_disk:?}"
        );
    }
    if boundary == "wrapper_stall" {
        // The wrapper stopped before the recipe, so the caller's job is the
        // fixture-owned process the sweep must have reaped.
        let caller_pid: libc::pid_t = field("caller_job_pid=").parse().expect("caller job pid");
        assert_pid_gone(caller_pid, "wrapper_stall caller job");
    }
    if !matches!(boundary, "before_spawn" | "wrapper_stall") {
        let child_pid = field("child_pid=");
        let caller_pid = field("caller_job_pid=");
        assert!(
            !child_pid.is_empty() && child_pid != caller_pid,
            "{boundary}: expected the spawned server pid, distinct from the caller job {caller_pid}: {stdout} {stderr}"
        );
        let child_pid: libc::pid_t = child_pid.parse().expect("server pid");
        assert_pid_gone(child_pid, &format!("{boundary} server"));
    }
    if matches!(boundary, "unreaped" | "timeout") {
        assert_eq!(
            field("descendant_ignores_term="),
            "1",
            "{boundary}: descendant must ignore SIGTERM before teardown: {stdout} {stderr}"
        );
        assert_eq!(
            field("descendant_after_term="),
            "alive",
            "{boundary}: SIGTERM must leave the ignoring descendant alive: {stdout} {stderr}"
        );
        assert_eq!(
            field("descendant_reaped_by="),
            "9",
            "{boundary}: escalation must reap the descendant with SIGKILL: {stdout} {stderr}"
        );
        let descendant_pid: libc::pid_t = field("descendant_pid=").parse().expect("descendant pid");
        assert_pid_gone(descendant_pid, &format!("{boundary} descendant"));
    }
    // The log is created by the start itself, so it exists only after the spawn.
    assert!(
        shots.join("sentinel.txt").exists()
            && (matches!(boundary, "before_spawn" | "wrapper_stall")
                || qa_base.join("serve.log").exists()),
        "{boundary}: teardown must leave artifacts in place: {stdout}"
    );
    if boundary == "none" {
        // The capture stub only writes after connecting to the announced port,
        // so the capture proves the fixture's own listener was open. The
        // recipe's teardown probe then found it closed (exit 0 above) after the
        // child was reaped.
        assert!(
            shots.join("dashboard-dark-1280.png").exists(),
            "normal recipe run must keep its capture: {stdout}"
        );
        let port: u16 = std::fs::read_to_string(qa_base.join("port"))
            .expect("listener stub must record the port it owns")
            .trim()
            .parse()
            .expect("listener port");
        assert!(
            port > 1024 && port != 9,
            "the stub must own an ephemeral port, not a fixed one: {port}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn owned_runner_allows_subreaper_late_reap_and_retains_bounded_escalation() {
    use std::os::unix::process::ExitStatusExt;

    if crate::isolated_test::run_in_child(
        "web_serve_shutdown::owned_runner_allows_subreaper_late_reap_and_retains_bounded_escalation",
    ) {
        return;
    }

    assert_eq!(
        // SAFETY: this isolated child process runs only this test, so setting
        // PR_SET_CHILD_SUBREAPER makes this fixture own and reap any descendant
        // orphaned when SIGKILL escalation kills the Python subreaper runner,
        // without affecting other tests in the parallel runner.
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) },
        0,
        "enable fixture subreaper: {}",
        std::io::Error::last_os_error()
    );

    fn spawn_stalled_subreaper(
        temp_dir: &std::path::Path,
        late_reap_after_kill_secs: Option<&str>,
        marker_file: Option<&std::path::Path>,
        ignore_term: bool,
    ) -> (OwnedRunner, libc::pid_t, libc::pid_t) {
        let script_path = temp_dir.join("late_reap.sh");
        let child_pid_file = temp_dir.join("child.pid");
        let observed_pid_file = temp_dir.join("observed.pid");
        let descendant_pid_file = temp_dir.join("descendant.pid");
        let ready_file = temp_dir.join("ready.flag");
        std::fs::write(
            &script_path,
            r#"trap "" TERM
(exec sleep 300) &
printf "%s\n" "$!" >"$QA_DESCENDANT_PID_FILE"
trap - TERM
printf ready >"$QA_READY_FILE"
exec sleep 300
"#,
        )
        .expect("write late-reap script");

        let mut command = Command::new("/usr/bin/python3");
        command
            .arg("-c")
            .arg(QA_SUBREAPER_RUNNER)
            .arg(&script_path)
            .arg(&child_pid_file)
            .arg(&observed_pid_file)
            .arg(&descendant_pid_file)
            .env("QA_DESCENDANT_PID_FILE", &descendant_pid_file)
            .env("QA_READY_FILE", &ready_file)
            .env("QA_RUNNER_TIMEOUT", "30")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(delay) = late_reap_after_kill_secs {
            command.env("QA_LATE_REAP_AFTER_KILL_SECS", delay);
        }
        if let Some(marker) = marker_file {
            command.env("QA_LATE_REAP_MARKER_FILE", marker);
        }
        if ignore_term {
            command.env("QA_RUNNER_IGNORE_TERM", "1");
        }

        let mut runner = OwnedRunner::spawn_in_subreaper(&mut command);
        let ready_deadline = Instant::now() + Duration::from_secs(5);
        while !ready_file.exists() {
            assert!(
                matches!(runner.child.try_wait(), Ok(None)),
                "subreaper runner exited before signalling readiness"
            );
            assert!(
                Instant::now() < ready_deadline,
                "timed out waiting for subreaper descendant readiness"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let descendant_pid: libc::pid_t = std::fs::read_to_string(&descendant_pid_file)
            .expect("read descendant pid")
            .trim()
            .parse()
            .expect("parse descendant pid");
        let runner_pid = runner.child.id() as libc::pid_t;
        (runner, runner_pid, descendant_pid)
    }

    let parse_field = |text: &str, name: &str| -> String {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .unwrap_or("")
            .to_string()
    };

    // 1. Late reap through wait_finished deadline path (> 2.0s from SIGTERM,
    //    within the 0.4s TERM grace + 2.0s post-SIGKILL reap window).
    let wait_temp = tempdir().expect("tempdir");
    let (mut wait_runner, _, wait_descendant_pid) =
        spawn_stalled_subreaper(wait_temp.path(), Some("1.75"), None, false);
    let started = Instant::now();
    let status = wait_runner
        .wait_finished(Duration::from_millis(50))
        .expect("late-reap runner should finish through outer terminate");
    let (stdout, stderr) = wait_runner.output_text();
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "late-reap outer cleanup took too long: {stdout} {stderr}"
    );
    assert_eq!(
        status.code(),
        Some(143),
        "subreaper should finish handle_term and exit 143 instead of being killed by outer SIGKILL: status={status:?} stdout={stdout} stderr={stderr}"
    );
    assert_eq!(
        parse_field(&stdout, "late_reap_done="),
        "1",
        "subreaper should complete the late reap within its window: {stdout} {stderr}"
    );
    assert_eq!(
        parse_field(&stdout, "late_reap_descendant_reaped_by="),
        "9",
        "late reap should record SIGKILL on the TERM-ignoring descendant: {stdout} {stderr}"
    );
    assert_eq!(
        parse_field(&stdout, "late_reap_group_survived="),
        "0",
        "late reap should leave no surviving group members: {stdout} {stderr}"
    );
    let handle_term_elapsed_ms: u64 = parse_field(&stdout, "late_reap_elapsed_ms=")
        .parse()
        .expect("late_reap_elapsed_ms");
    assert!(
        handle_term_elapsed_ms >= 2000,
        "regression must actually reap past the former 2s cutoff, got {handle_term_elapsed_ms}ms"
    );
    assert_pid_gone(wait_descendant_pid, "late_reap wait_finished descendant");

    // 2. Late reap through Drop cleanup guard.
    let drop_temp = tempdir().expect("tempdir");
    let marker_file = drop_temp.path().join("drop_late_reap.marker");
    let (drop_runner, drop_runner_pid, drop_descendant_pid) =
        spawn_stalled_subreaper(drop_temp.path(), Some("1.75"), Some(&marker_file), false);
    drop(drop_runner);
    let marker = std::fs::read_to_string(&marker_file)
        .expect("Drop must allow subreaper handle_term to finish its late reap");
    assert_eq!(
        parse_field(&marker, "done="),
        "1",
        "Drop late-reap marker should report completion: {marker}"
    );
    assert_eq!(
        parse_field(&marker, "reaped_by="),
        "9",
        "Drop late-reap marker should report SIGKILL on descendant: {marker}"
    );
    assert_eq!(
        parse_field(&marker, "group_survived="),
        "0",
        "Drop late-reap marker should report no survivors: {marker}"
    );
    assert_pid_gone(drop_runner_pid, "late_reap Drop runner");
    assert_pid_gone(drop_descendant_pid, "late_reap Drop descendant");

    // 3. Bounded escalation when the runner itself ignores SIGTERM past the cutoff.
    let escalate_temp = tempdir().expect("tempdir");
    let (mut escalate_runner, escalate_runner_pid, escalate_descendant_pid) =
        spawn_stalled_subreaper(escalate_temp.path(), None, None, true);
    let escalate_started = Instant::now();
    let escalate_status = escalate_runner
        .wait_finished(Duration::from_millis(50))
        .expect("unresponsive runner must be escalated and reaped");
    assert_eq!(
        escalate_status.signal(),
        Some(libc::SIGKILL),
        "outer guard must escalate to SIGKILL when runner exceeds cutoff: {escalate_status:?}"
    );
    assert!(
        escalate_started.elapsed() < Duration::from_secs(10),
        "outer guard escalation must remain bounded, took {:?}",
        escalate_started.elapsed()
    );
    assert_eq!(
        escalate_runner.adopted_reap_signal(escalate_descendant_pid),
        Some(libc::SIGKILL),
        "fixture subreaper must own and explicitly reap the SIGKILLed orphaned descendant"
    );
    assert_pid_gone(escalate_runner_pid, "escalated runner");
    assert_pid_gone(escalate_descendant_pid, "escalated descendant");

    // 4. Forced SIGKILL escalation and descendant reaping through Drop.
    let escalate_drop_temp = tempdir().expect("tempdir");
    let (escalate_drop_runner, escalate_drop_runner_pid, escalate_drop_descendant_pid) =
        spawn_stalled_subreaper(escalate_drop_temp.path(), None, None, true);
    let escalate_drop_started = Instant::now();
    drop(escalate_drop_runner);
    assert!(
        escalate_drop_started.elapsed() < Duration::from_secs(10),
        "Drop guard escalation must remain bounded, took {:?}",
        escalate_drop_started.elapsed()
    );
    assert_pid_gone(escalate_drop_runner_pid, "escalated Drop runner");
    assert_pid_gone(escalate_drop_descendant_pid, "escalated Drop descendant");
}

#[cfg(target_os = "linux")]
fn make_fifo(path: &std::path::Path) {
    use std::os::unix::ffi::OsStrExt;
    let mut bytes = path.as_os_str().as_bytes().to_vec();
    bytes.push(0);
    // SAFETY: `bytes` is a NUL-terminated path this fixture owns, with no
    // interior NUL. `mkfifo` creates that FIFO and nothing else.
    let rc = unsafe { libc::mkfifo(bytes.as_ptr().cast(), 0o600) };
    assert_eq!(
        rc,
        0,
        "mkfifo {}: {}",
        path.display(),
        std::io::Error::last_os_error()
    );
}

#[cfg(target_os = "linux")]
fn assert_pid_gone(pid: libc::pid_t, context: &str) {
    assert!(pid > 1, "{context}: pid {pid} is not a fixture child");
    // SAFETY: signal 0 only probes this fixture's recorded pid.
    let kill_rc = unsafe { libc::kill(pid, 0) };
    let kill_err = std::io::Error::last_os_error().raw_os_error();
    assert_eq!(kill_rc, -1, "{context}: pid {pid} still exists");
    assert_eq!(
        kill_err,
        Some(libc::ESRCH),
        "{context}: pid {pid} probe returned {kill_err:?}"
    );
    // SAFETY: WNOHANG wait of a pid this fixture spawned. It does not block,
    // and ECHILD means this process does not still have it as a zombie.
    let wait_rc = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
    let wait_err = std::io::Error::last_os_error().raw_os_error();
    assert_eq!(wait_rc, -1, "{context}: pid {pid} was left unreaped");
    assert_eq!(
        wait_err,
        Some(libc::ECHILD),
        "{context}: pid {pid} reap probe returned {wait_err:?}"
    );
}

fn spawn_dashboard(home: &std::path::Path) -> BoundServer {
    let mut command = Command::new(env!("CARGO_BIN_EXE_orbit"));
    // ORB-11300: the dashboard serves whichever workspace it resolves. Without
    // this the inherited `ORBIT_REGISTRY_ROOT`/`ORBIT_WORKSPACE` pair pointed
    // it at the live one instead of this fixture's empty home.
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    BoundServer::spawn(
        command
            .env("HOME", home)
            .env("USERPROFILE", home)
            .args(["web", "serve", "--port", "0", "--no-open"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        Announcement::Dashboard,
    )
    .expect("spawn orbit web serve")
}

fn send_sigterm(child: &Child) {
    // Safety: `kill` targets this test's own already-spawned child pid with
    // SIGTERM -- the same signal systemd sends on `systemctl restart`
    // (ORB-11246) -- and performs no other side effect.
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(
        rc,
        0,
        "failed to send SIGTERM: {}",
        std::io::Error::last_os_error()
    );
}

/// Poll for exit up to `deadline`. On timeout, force-kill (SIGKILL) so a
/// failing test doesn't leak a listening process into the rest of the CI
/// box -- that cleanup is not part of the behavior under test.
fn wait_with_deadline(child: &mut Child, deadline: Duration) -> Option<std::process::ExitStatus> {
    let start = Instant::now();
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if start.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
