use orbit_common::OrbitError;
use serde_json::json;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::host::plugin::broker::client::{
    ForwardCallError, forward_call_with_status, pipeline_wait_check, require_same_uid,
};
use crate::host::plugin::broker::protocol::{MAX_REQUEST_BYTES, read_frame};

const RESPONSE: &[u8] = br#"{"schema_version":1,"ok":true,"output":{"stalled":false}}"#;

/// Independent bounds on the fake broker's own waits (STD-03 §R22). A client
/// whose caller deadline already elapsed returns before opening any socket,
/// so a broker still blocked in `accept` has no client and no exit signal:
/// an unbounded join there hangs the test instead of failing it.
const PHASE_TIMEOUT: Duration = Duration::from_secs(2);

const FIXTURE_TIMEOUT: Duration = Duration::from_secs(5);

/// A fake broker thread that signals the exchange phase it reached and
/// reports completion, so the test thread can bound both waits instead of
/// joining a thread that may still be waiting for a client that never came.
struct BrokerFixture<T> {
    socket: PathBuf,
    phase: &'static str,
    phase_rx: mpsc::Receiver<()>,
    done_rx: mpsc::Receiver<T>,
    handle: Option<thread::JoinHandle<()>>,
}

impl<T: Send + 'static> BrokerFixture<T> {
    fn spawn(
        socket: &Path,
        listener: UnixListener,
        phase: &'static str,
        behaviour: impl FnOnce(UnixListener, mpsc::Sender<()>, mpsc::Sender<T>) + Send + 'static,
    ) -> Self {
        let (phase_tx, phase_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let handle = thread::spawn(move || behaviour(listener, phase_tx, done_tx));
        Self {
            socket: socket.to_path_buf(),
            phase,
            phase_rx,
            done_rx,
            handle: Some(handle),
        }
    }

    /// Wake a broker still blocked in `accept` with a throwaway connection;
    /// dropping it at once gives the broker's request read an EOF, so the
    /// broker thread can finish.
    fn release_listener(&self) {
        drop(UnixStream::connect(&self.socket));
    }

    /// Assert the broker reached its phase, then wait boundedly for it to
    /// finish and join it. A missing phase means the client returned before
    /// the exchange began (for example a pre-connect budget refusal, which
    /// the budget assertions alone cannot tell apart from a genuine
    /// mid-exchange expiry): release the listener and fail fast.
    fn finish(mut self) -> T {
        if let Err(error) = self.phase_rx.recv_timeout(PHASE_TIMEOUT) {
            self.release_listener();
            let _ = self.done_rx.recv_timeout(FIXTURE_TIMEOUT);
            panic!(
                "broker fixture never reached the {} phase ({error}); \
                 released the listener instead of joining a broker with no client",
                self.phase
            );
        }
        match self.done_rx.recv_timeout(FIXTURE_TIMEOUT) {
            Ok(value) => {
                self.handle
                    .take()
                    .expect("broker handle")
                    .join()
                    .expect("broker thread");
                value
            }
            Err(error) => {
                self.release_listener();
                panic!(
                    "broker fixture did not finish within {FIXTURE_TIMEOUT:?} \
                     after the {} phase ({error}); released the listener \
                     instead of joining it unbounded",
                    self.phase
                )
            }
        }
    }

    /// End the fixture when no phase is expected: release the listener and
    /// wait boundedly for the broker thread to finish.
    fn release_and_finish(mut self) -> T {
        self.release_listener();
        match self.done_rx.recv_timeout(FIXTURE_TIMEOUT) {
            Ok(value) => {
                self.handle
                    .take()
                    .expect("broker handle")
                    .join()
                    .expect("broker thread");
                value
            }
            Err(error) => panic!(
                "broker fixture did not finish within {FIXTURE_TIMEOUT:?} \
                 after the listener was released ({error})"
            ),
        }
    }
}

/// A broker that reads the request frame and then closes without answering,
/// so the client's read fails with a non-timeout I/O error.
fn spawn_closing_broker(socket: &Path) -> BrokerFixture<()> {
    let listener = UnixListener::bind(socket).unwrap();
    BrokerFixture::spawn(
        socket,
        listener,
        "read-request",
        |listener, phase_tx, done_tx| {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_frame(&mut stream, MAX_REQUEST_BYTES);
            let _ = phase_tx.send(());
            drop(stream);
            let _ = done_tx.send(());
        },
    )
}

fn deadline_ms_from_now(after: Duration) -> u64 {
    u64::try_from((SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + after).as_millis())
        .unwrap()
}

/// A broker that closes mid-exchange is a broker failure, not budget
/// exhaustion: the underlying read error is reported unchanged.
fn assert_a_closing_broker_is_not_budget_exhaustion(
    socket: &Path,
    input: serde_json::Value,
    phase: &str,
) {
    let broker = spawn_closing_broker(socket);
    let result = forward_call_with_status(
        socket,
        "github.pr.delivery",
        input,
        Path::new("/"),
        None,
        "cli",
    );
    broker.finish();
    let Err(ForwardCallError::CallerAudit(error)) = result else {
        panic!("{phase}: a lost answer is recorded by the caller");
    };
    // The broker had read the whole request, so what it did is unknown.
    assert!(
        matches!(error, OrbitError::OutcomeUnknown { .. }),
        "{phase}: {error}"
    );
    assert!(
        error.to_string().contains("read plugin broker response"),
        "{phase}: {error}"
    );
    assert!(
        !error
            .to_string()
            .contains("Review delivery read budget exhausted"),
        "{phase}: {error}"
    );
}

#[test]
fn a_different_server_uid_is_refused() {
    assert!(require_same_uid(1000, 1000).is_ok());
    assert_eq!(
        require_same_uid(1001, 1000)
            .expect_err("foreign uid")
            .kind(),
        ErrorKind::PermissionDenied
    );
}

/// A response that keeps making progress still ends at the shared review
/// deadline. The fake broker writes its frame a byte at a time; every byte
/// lands well inside one idle timeout, so only a deadline over the whole
/// exchange refuses it.
#[test]
fn a_response_still_arriving_at_the_deadline_is_refused() {
    // Keep the Unix socket pathname below SUN_LEN even when CI's configured
    // temporary directory has a long root path.
    let dir = tempfile::Builder::new()
        .prefix("orbit-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = dir.path().join("broker.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let broker = BrokerFixture::spawn(
        &socket,
        listener,
        "read-request",
        |listener, phase_tx, done_tx| {
            let (mut stream, _) = listener.accept().unwrap();
            let total = 4 + RESPONSE.len();
            if read_frame(&mut stream, MAX_REQUEST_BYTES).is_err() {
                let _ = done_tx.send((0, total));
                return;
            }
            let _ = phase_tx.send(());
            let mut frame = u32::try_from(RESPONSE.len())
                .unwrap()
                .to_be_bytes()
                .to_vec();
            frame.extend_from_slice(RESPONSE);
            let mut sent = 0;
            for byte in &frame {
                if stream
                    .write_all(&[*byte])
                    .and_then(|()| stream.flush())
                    .is_err()
                {
                    break;
                }
                sent += 1;
                thread::sleep(Duration::from_millis(20));
            }
            let _ = stream.read(&mut [0u8; 1]);
            let _ = done_tx.send((sent, frame.len()));
        },
    );
    let deadline_ms = u64::try_from(
        (SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + Duration::from_millis(300))
            .as_millis(),
    )
    .unwrap();
    let started = Instant::now();
    let result = forward_call_with_status(
        &socket,
        "github.pr.delivery",
        json!({"number": "1", "deadline_ms": deadline_ms}),
        Path::new("/"),
        None,
        "cli",
    );
    let elapsed = started.elapsed();
    let Err(ForwardCallError::CallerAudit(error)) = result else {
        panic!("a response past the deadline is a caller-audited refusal");
    };
    assert!(
        error
            .to_string()
            .contains("Review delivery read budget exhausted"),
        "{error}"
    );
    assert!(
        error.to_string().contains("plugin_broker_unavailable"),
        "{error}"
    );
    assert!(
        !error.to_string().contains("read plugin broker response"),
        "{error}"
    );
    assert!(elapsed < Duration::from_millis(900), "{elapsed:?}");
    // `finish` first asserts the broker read the request, so the budget
    // error above cannot be a pre-connect refusal that passed by timing.
    let (sent, total) = broker.finish();
    assert!(sent < total, "the caller gave up before the frame finished");
}

#[cfg(target_os = "linux")]
#[test]
fn a_full_listener_queue_expires_the_connect_deadline() {
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;
    // Independent escape for the fixture itself (STD-03 §R22): the call under
    // test must return on its own connect deadline, so this bounds how long
    // the fixture waits. A blocking-connect regression trips this deadline and
    // fails fast instead of hanging a plain `cargo test` past nextest's
    // ten-minute ceiling.
    const FIXTURE_DEADLINE: Duration = Duration::from_secs(10);
    let dir = tempfile::Builder::new()
        .prefix("orbit-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = dir.path().join("broker.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    // SAFETY: listener owns a live listening socket; backlog zero admits one peer on Linux.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
    let _queued = UnixStream::connect(&socket).unwrap();
    let deadline_ms = u64::try_from(
        (SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + Duration::from_millis(250))
            .as_millis(),
    )
    .unwrap();
    let (done_tx, done_rx) = mpsc::channel();
    let call_socket = socket.clone();
    let worker = thread::spawn(move || {
        let started = Instant::now();
        let result = forward_call_with_status(
            &call_socket,
            "github.pr.delivery",
            json!({"number":"1", "deadline_ms":deadline_ms}),
            Path::new("/"),
            None,
            "cli",
        );
        let elapsed = started.elapsed();
        let (kind, detail) = match &result {
            Err(ForwardCallError::CallerAudit(error)) => ("caller-audit", error.to_string()),
            Err(ForwardCallError::BrokerAudit(error)) => ("broker-audit", error.to_string()),
            Ok(value) => ("ok", value.to_string()),
        };
        let _ = done_tx.send((kind, detail, elapsed));
    });
    let (kind, detail, elapsed) = match done_rx.recv_timeout(FIXTURE_DEADLINE) {
        Ok(outcome) => {
            worker.join().expect("broker call worker finished");
            outcome
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => match worker.join() {
            Err(payload) => std::panic::resume_unwind(payload),
            Ok(()) => panic!("queue-fixture worker disconnected without sending an outcome"),
        },
        Err(mpsc::RecvTimeoutError::Timeout) => {
            // The call outlived its own deadline budget by orders of magnitude,
            // so the connect path is blocking. Closing the listener wakes the
            // pending connect with a refusal, then the test fails with a
            // diagnostic instead of hanging.
            drop(listener);
            let late = done_rx.recv_timeout(Duration::from_secs(2)).ok();
            drop(_queued);
            panic!(
                "full-queue fixture exceeded its {FIXTURE_DEADLINE:?} escape deadline \
                (wait: Timeout); the connect path is blocking; listener closed and \
                queue holder dropped for cleanup; late worker outcome: {late:?}"
            );
        }
    };
    assert_eq!(
        kind, "caller-audit",
        "connect deadline must be caller audited: {detail}"
    );
    assert!(
        detail.contains("Review delivery read budget exhausted"),
        "{detail}"
    );
    assert!(detail.contains("plugin_broker_unavailable"), "{detail}");
    assert!(!detail.contains("connect to plugin broker"), "{detail}");
    // A refusal before the connect attempt (an already-elapsed caller
    // deadline) returns without waiting out the connect deadline, so its
    // elapsed time is near zero; a genuine queue expiry elapses the full
    // 250 ms deadline sampled above. The lower bound keeps the budget
    // assertions from passing on that pre-connect refusal.
    assert!(
        elapsed >= Duration::from_millis(100),
        "connect deadline was not waited out: {elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}

/// A caller deadline that is nearly elapsed when the call begins still
/// passes the zero-timeout guard, then expires while the broker is
/// answering. That expiry is the caller's exhausted read budget, not a
/// generic broker read failure. A broker that never reads stalls the
/// write side instead, and its deadline expiry is the same budget
/// exhaustion. The closing-broker phases pin the other side of the
/// attribution: without a caller deadline, and for a non-timeout failure
/// under one, the broker error is reported unchanged.
#[test]
fn a_nearly_elapsed_caller_deadline_is_budget_exhaustion_not_a_broker_failure() {
    let dir = tempfile::Builder::new()
        .prefix("orbit-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = dir.path().join("broker.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let broker = BrokerFixture::spawn(
        &socket,
        listener,
        "read-request",
        |listener, phase_tx, done_tx| {
            let (mut stream, _) = listener.accept().unwrap();
            if read_frame(&mut stream, MAX_REQUEST_BYTES).is_err() {
                let _ = done_tx.send(());
                return;
            }
            let _ = phase_tx.send(());
            thread::sleep(Duration::from_millis(250));
            let mut frame = u32::try_from(RESPONSE.len())
                .unwrap()
                .to_be_bytes()
                .to_vec();
            frame.extend_from_slice(RESPONSE);
            let _ = stream.write_all(&frame).and_then(|()| stream.flush());
            let _ = done_tx.send(());
        },
    );
    let deadline_ms = deadline_ms_from_now(Duration::from_millis(40));
    let started = Instant::now();
    let result = forward_call_with_status(
        &socket,
        "github.pr.delivery",
        json!({"number": "1", "deadline_ms": deadline_ms}),
        Path::new("/"),
        None,
        "cli",
    );
    let elapsed = started.elapsed();
    let Err(ForwardCallError::CallerAudit(error)) = result else {
        panic!("caller deadline expiry is a caller-audited refusal");
    };
    assert!(
        error
            .to_string()
            .contains("Review delivery read budget exhausted"),
        "{error}"
    );
    assert!(
        error.to_string().contains("plugin_broker_unavailable"),
        "{error}"
    );
    assert!(
        !error.to_string().contains("read plugin broker response"),
        "{error}"
    );
    assert!(
        !error.to_string().contains("connect to plugin broker"),
        "{error}"
    );
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    // `finish` first asserts the broker read the request, so the budget
    // error above cannot be a pre-connect refusal that passed by timing.
    broker.finish();
    // Write-side expiry: the broker accepts and never reads, so a request
    // larger than the socket buffer stalls in `write_frame` until the
    // caller deadline expires.
    let write_socket = dir.path().join("broker-write-stall.sock");
    let write_listener = UnixListener::bind(&write_socket).unwrap();
    let stalled_broker = BrokerFixture::spawn(
        &write_socket,
        write_listener,
        "accept",
        |listener, phase_tx, done_tx| {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = phase_tx.send(());
            thread::sleep(Duration::from_millis(600));
            // Count the request bytes the client managed to write into the
            // socket buffer before its deadline expired; zero would mean
            // the exchange never reached the write phase.
            let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
            let mut received = 0;
            let mut buf = [0u8; 8192];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => received += n,
                }
            }
            let _ = done_tx.send(received);
        },
    );
    let write_result = forward_call_with_status(
        &write_socket,
        "github.pr.delivery",
        json!({
            "number": "1",
            // Leave room for the client to serialize the 2 MiB request and
            // begin writing before the broker's non-reading stall expires.
            "deadline_ms": deadline_ms_from_now(Duration::from_millis(500)),
            "pad": "x".repeat(2 * 1024 * 1024),
        }),
        Path::new("/"),
        None,
        "cli",
    );
    // `finish` first asserts the broker accepted the client, and the byte
    // count proves the stalled write began, so a pre-connect or
    // pre-write budget refusal cannot pass as write-side expiry.
    let received = stalled_broker.finish();
    assert!(
        received > 0,
        "write-side expiry: broker received no request bytes"
    );
    let Err(ForwardCallError::CallerAudit(error)) = write_result else {
        panic!("write-side caller deadline expiry is a caller-audited refusal");
    };
    assert!(
        error
            .to_string()
            .contains("Review delivery read budget exhausted"),
        "write-side expiry: {error}"
    );
    assert!(
        !error.to_string().contains("send plugin broker request"),
        "write-side expiry: {error}"
    );
    assert_a_closing_broker_is_not_budget_exhaustion(
        &dir.path().join("broker-no-deadline.sock"),
        json!({"number": "1"}),
        "without a caller deadline",
    );
    assert_a_closing_broker_is_not_budget_exhaustion(
        &dir.path().join("broker-non-timeout.sock"),
        json!({
            "number": "1",
            "deadline_ms": deadline_ms_from_now(Duration::from_secs(10)),
        }),
        "non-timeout failure under a caller deadline",
    );
}

/// Deterministic no-connect probe: an already-elapsed caller deadline makes
/// the client return before opening any socket. The fake broker is still
/// blocked in `accept` at that point and must be released and finish within
/// a bounded wait instead of hanging an unbounded join.
#[test]
fn an_already_elapsed_deadline_releases_the_broker_fixture_without_a_connection() {
    let dir = tempfile::Builder::new()
        .prefix("orbit-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = dir.path().join("broker-expired.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let broker = BrokerFixture::spawn(
        &socket,
        listener,
        "accept",
        |listener, phase_tx, done_tx| {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = phase_tx.send(());
            let _ = read_frame(&mut stream, MAX_REQUEST_BYTES);
            let _ = done_tx.send(());
        },
    );
    let result = forward_call_with_status(
        &socket,
        "github.pr.delivery",
        json!({"number": "1", "deadline_ms": 0}),
        Path::new("/"),
        None,
        "cli",
    );
    let Err(ForwardCallError::CallerAudit(error)) = result else {
        panic!("already-elapsed deadline is a caller-audited refusal");
    };
    assert!(
        error
            .to_string()
            .contains("Review delivery read budget exhausted"),
        "{error}"
    );
    assert!(
        error.to_string().contains("plugin_broker_unavailable"),
        "{error}"
    );
    assert!(
        matches!(broker.phase_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "the client returned before connecting, so the broker cannot have accepted"
    );
    broker.release_and_finish();
}

#[test]
fn resident_drain_read_refusals_are_attributed_to_the_broker() {
    use crate::host::plugin::broker::protocol::write_frame;

    let root = super::broker::short_tempdir();
    let socket = root.path().join("broker.sock");
    for (tool, input) in [
        ("orbit.workflow.auto", json!({"action": "status"})),
        ("orbit.drain.claims", json!({})),
    ] {
        let listener = UnixListener::bind(&socket).unwrap();
        let broker = BrokerFixture::spawn(
            &socket,
            listener,
            "read-request",
            |listener, phase_tx, done_tx| {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(FIXTURE_TIMEOUT)).unwrap();
                read_frame(&mut stream, MAX_REQUEST_BYTES).unwrap();
                phase_tx.send(()).unwrap();
                let response = json!({
                    "schema_version": 1,
                    "ok": false,
                    "error": {"code": "denied", "message": "fixture refusal", "retryable": false},
                });
                write_frame(&mut stream, response.to_string().as_bytes()).unwrap();
                done_tx.send(()).unwrap();
            },
        );
        let result = forward_call_with_status(&socket, tool, input, root.path(), None, "cli");
        broker.finish();
        let Err(ForwardCallError::BrokerAudit(error)) = result else {
            panic!("expected a broker-audited resident observation refusal");
        };
        assert!(
            error
                .to_string()
                .contains(&format!("brokered tool '{tool}'")),
            "{error}"
        );
        std::fs::remove_file(&socket).unwrap();
    }
}

/// A fake broker at `socket` that reads one request, waits `queued`, then
/// writes a long answer a byte every `drip`, until the caller hangs up.
fn slow_broker(socket: &Path, queued: Duration, drip: Duration) -> thread::JoinHandle<()> {
    let listener = UnixListener::bind(socket).unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_frame(&mut stream, MAX_REQUEST_BYTES).unwrap();
        thread::sleep(queued);
        let body = format!(
            r#"{{"schema_version":1,"ok":true,"output":{{"settled":false,"pad":"{}"}}}}"#,
            "x".repeat(400)
        );
        let mut frame = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
        frame.extend_from_slice(body.as_bytes());
        for byte in &frame {
            if stream
                .write_all(&[*byte])
                .and_then(|()| stream.flush())
                .is_err()
            {
                return;
            }
            thread::sleep(drip);
        }
    })
}

/// A wait status check made with no time left still gets its few seconds,
/// and no more: a broker that holds the request in its queue, or answers a
/// byte at a time, cannot keep the caller past that one total deadline.
#[test]
fn a_wait_check_ends_within_its_total_deadline_however_the_broker_stalls() {
    for (queued, drip) in [
        (Duration::from_secs(30), Duration::ZERO),
        (Duration::ZERO, Duration::from_millis(100)),
    ] {
        let dir = tempfile::Builder::new()
            .prefix("orbit-")
            .tempdir_in("/tmp")
            .unwrap();
        let socket = dir.path().join("broker.sock");
        let _broker = slow_broker(&socket, queued, drip);
        let started = Instant::now();
        let result = pipeline_wait_check(
            &socket,
            json!({"run_ids": ["jrun-x"]}),
            Path::new("/"),
            "ws",
            Duration::ZERO,
        );
        let elapsed = started.elapsed();
        // The request was sent whole, so running out of time is not a refusal.
        assert!(
            matches!(result, Err(OrbitError::OutcomeUnknown { .. })),
            "a stalled check's outcome is unknown"
        );
        assert!(
            elapsed >= Duration::from_secs(4) && elapsed < Duration::from_secs(8),
            "queued {queued:?}, drip {drip:?}: ended after {elapsed:?}"
        );
    }
}
