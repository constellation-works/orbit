use serde_json::json;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::host::plugin::broker::client::{
    ForwardCallError, forward_call_with_status, require_same_uid,
};
use crate::host::plugin::broker::protocol::{MAX_REQUEST_BYTES, read_frame};

const RESPONSE: &[u8] = br#"{"schema_version":1,"ok":true,"output":{"stalled":false}}"#;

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
    let broker = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_frame(&mut stream, MAX_REQUEST_BYTES).unwrap();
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
        (sent, frame.len())
    });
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
    assert!(error.to_string().contains("deadline elapsed"), "{error}");
    assert!(elapsed < Duration::from_millis(900), "{elapsed:?}");
    let (sent, total) = broker.join().unwrap();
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
    assert!(detail.contains("deadline elapsed"), "{detail}");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}
