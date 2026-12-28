//! The listener end to end over its real socket. Clients are this test
//! process, anchored by ancestry so the checks run without a sandbox; the
//! sandboxed paths are covered in `sandbox.rs`.

use orbit_engine::PluginBrokerHandle;
use serde_json::{Value, json};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

use super::broker::{EchoDispatch, read_frame, write_frame};
use crate::host::plugin::broker::PluginBroker;
use crate::host::plugin::broker::server::limits;

const REQUEST_TIMEOUT: Duration = Duration::from_millis(250);

const READ_TIMEOUT: Duration = Duration::from_secs(20);

struct Running {
    broker: PluginBroker,
    dispatch: Arc<EchoDispatch>,
    _root: TempDir,
}

/// A broker whose peers have `request_timeout` to send a whole request.
fn start(request_timeout: Duration) -> Running {
    let root = super::broker::short_tempdir();
    orbit_common::test_env::harden_dir_chain(root.path(), "state");
    let global = root.path().canonicalize().expect("canonical global root");
    let dispatch = EchoDispatch::shared();
    let mut limits = limits();
    limits.request = request_timeout;
    let broker = PluginBroker::start_within(&global, "run-under-test", dispatch.clone(), limits)
        .expect("start broker");
    broker.bind_own_process().expect("anchor this process");
    Running {
        broker,
        dispatch,
        _root: root,
    }
}

fn connect(running: &Running) -> UnixStream {
    let stream = UnixStream::connect(running.broker.socket_path()).expect("connect");
    stream
        .set_read_timeout(Some(READ_TIMEOUT))
        .expect("read timeout");
    stream
}

fn call(running: &Running, request: &[u8]) -> Value {
    let mut stream = connect(running);
    write_frame(&mut stream, request).expect("send request");
    reply(&mut stream)
}

fn reply(stream: &mut UnixStream) -> Value {
    let body = read_frame(stream).expect("broker reply");
    serde_json::from_slice(&body).expect("reply is JSON")
}

fn tool_request() -> Vec<u8> {
    request_for("pulsar.post")
}

fn request_for(tool: &str) -> Vec<u8> {
    json!({"schema_version": 1, "tool": tool, "input": {"text": "hi"}, "cwd": "/work"})
        .to_string()
        .into_bytes()
}

/// True when the broker closed the connection without writing anything.
fn closed_without_reply(stream: &mut UnixStream) -> bool {
    let mut buf = [0u8; 1];
    match stream.read(&mut buf) {
        Ok(0) => true,
        Ok(_) => false,
        Err(error) => matches!(
            error.kind(),
            ErrorKind::InvalidInput
                | ErrorKind::NotConnected
                | ErrorKind::ConnectionReset
                | ErrorKind::BrokenPipe
        ),
    }
}

/// Keep making progress until the server closes, with a bounded writer lifetime
/// even if the assertion fails. All bytes belong to a valid request frame.
fn assert_trickle_expires(interval: Duration) {
    let running = start(REQUEST_TIMEOUT);
    // The worker can start its deadline as soon as the connection is accepted.
    let started = Instant::now();
    let mut stream = connect(&running);
    stream
        .set_read_timeout(Some(REQUEST_TIMEOUT + Duration::from_secs(3)))
        .expect("bounded regression wait");
    let body = tool_request();
    let mut wire = Vec::new();
    write_frame(&mut wire, &body).expect("encode request");
    let mut writer = stream.try_clone().expect("clone peer");
    let closed = std::thread::scope(|scope| {
        let (stop, stopped) = std::sync::mpsc::sync_channel::<()>(1);
        scope.spawn(move || {
            for byte in wire {
                if writer.write_all(&[byte]).is_err() {
                    break;
                }
                if stopped.recv_timeout(interval) != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                {
                    break;
                }
            }
        });
        let closed = closed_without_reply(&mut stream);
        drop(stop);
        closed
    });
    assert!(closed, "a progressing incomplete frame must expire");
    assert!(
        started.elapsed() >= REQUEST_TIMEOUT - Duration::from_millis(25),
        "short polling waits must not expire the request"
    );
    assert!(started.elapsed() < REQUEST_TIMEOUT + Duration::from_secs(3));
    assert!(
        running.dispatch.calls().is_empty(),
        "incomplete requests never dispatch"
    );
    assert_eq!(call(&running, &tool_request())["ok"], true);
}

#[test]
fn a_trickling_header_cannot_extend_the_request_deadline() {
    assert_trickle_expires(REQUEST_TIMEOUT * 2 / 5);
}
