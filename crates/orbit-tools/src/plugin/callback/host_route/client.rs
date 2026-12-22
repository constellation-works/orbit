//! The child half of the route: one tool call or recheck sent to the host,
//! and what its answer, or the lack of one, says happened.

use orbit_common::OrbitError;
use orbit_types::workflow::{RunBindingRecheckDecision, RunBindingRecheckReason};
use serde_json::json;
use std::io::{self, Read, Write};
use std::mem::ManuallyDrop;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::time::{Duration, Instant};

use super::transport::{
    FRAME_TIMEOUT, PassedEnd, descriptor_is_datagram_socket, send_descriptor, write_frame,
};
use super::wire::{
    CALL_SCHEMA_VERSION, MAX_RESPONSE_BYTES, PluginHostRouteReply, RECHECK_SCHEMA_VERSION,
    final_reply, is_accepted_frame, is_answered_frame,
};
use super::{HostRouteCall, HostRouteOutcome, PLUGIN_HOST_ROUTE_FD};
use crate::INVOCATION_REPORT_TOOL;
use crate::plugin::callback::recheck::{RUN_BINDING_RECHECK_CALLBACK, decode_decision_output};

/// How long a caller waits for the route to take its connection. A live
/// host drains the route at once and answers `busy` when full, so a route
/// that stays full is stuck, and nothing has been sent.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// One tool call on its way to the host: sent, or already known not to
/// have left.
pub(in crate::plugin) struct SentCall {
    tool: String,
    key: String,
    sent: Result<Sent, HostRouteOutcome>,
}

impl SentCall {
    /// Wait for the host's answer, for what is left of the call's wait.
    pub(in crate::plugin) fn outcome(self) -> HostRouteOutcome {
        match self.sent {
            Ok(sent) => call_outcome(&self.tool, &self.key, sent.answer(Replies::AcceptedFirst)),
            Err(outcome) => outcome,
        }
    }
}

/// What the host writes back on a stream before it closes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::plugin) enum Replies {
    /// A tool call: `accepted`, written before the host runs the call and
    /// never followed by a run when it could not be written, then the
    /// answer.
    AcceptedFirst,
    /// An invocation report or a recheck: the answer alone, written after
    /// the host acted on the request.
    AnswerOnly,
}

/// What one exchange over the route came back with.
pub(in crate::plugin) enum Exchange {
    /// The stream's last frame, and whether `accepted` came before it.
    Final { body: Vec<u8>, accepted: bool },
    /// The host acted on nothing: the request did not fully leave, or the
    /// host ended a tool call's stream cleanly before accepting it.
    NotDispatched(String),
    /// The whole request left and no usable last frame came back, so the
    /// host may have acted on it.
    Unknown(String),
}

/// Why a frame could not be read.
enum FrameFailure {
    /// The stream ended cleanly before any byte of the frame arrived: the
    /// peer wrote nothing more.
    Ended,
    /// The wait ran out before any byte of the frame arrived.
    TimedOut,
    /// A read failed, part of a frame arrived, or one over the bound was
    /// declared: what the peer wrote is not known.
    Failed(io::Error),
}

/// One request on its stream, and whether all of it left.
struct Sent {
    stream: DeadlineStream,
    written: io::Result<()>,
    /// The end the host was passed, until the host is known to hold it.
    passed: PassedEnd,
}

impl Sent {
    /// Read what the host wrote back, as `replies` says it writes.
    fn answer(self, replies: Replies) -> Exchange {
        let Self {
            mut stream,
            written,
            mut passed,
        } = self;
        read_exchange(&mut stream, written.as_ref().err(), replies, || {
            passed.release();
        })
    }
}

/// A call stream whose every read and write is bounded by one exchange
/// deadline, so partial progress cannot restart the clock.
struct DeadlineStream {
    stream: UnixStream,
    deadline: Instant,
}

impl DeadlineStream {
    /// The time left, or a timeout error once the deadline has passed.
    fn remaining(&self) -> io::Result<Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "host route exchange deadline elapsed",
            ));
        }
        Ok(remaining)
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.remaining()?;
        if let Err(error) = self.stream.set_read_timeout(Some(remaining)) {
            if !cfg!(target_os = "macos") || error.raw_os_error() != Some(libc::EINVAL) {
                return Err(error);
            }
            // Darwin rejects SO_RCVTIMEO after the peer closes, even with
            // an answer still queued. Drain only what is already there,
            // so a stale socket timeout cannot extend the deadline.
            self.stream.set_nonblocking(true)?;
        }
        self.stream.read(buf)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let remaining = self.remaining()?;
        self.stream.set_write_timeout(Some(remaining))?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Send `call` to the host that spawned this backend and wait for its
/// answer, at most `call.wait` in all.
///
/// Only a backend descendant forwards, and only what
/// [`super::CallbackHolder::forwards`] says it hands its host. The call is
/// never run in this process instead: a route that is missing, closed or
/// unusable refuses it, and an accepted call whose answer is lost is
/// reported as an unknown outcome, named by the call's key, and never sent
/// again.
pub fn forward_host_routed_callback(call: HostRouteCall<'_>) -> HostRouteOutcome {
    send_call(PLUGIN_HOST_ROUTE_FD, &call).outcome()
}

/// Send `call` over the route this process holds at `route`, without
/// waiting for anything the host writes back.
pub(in crate::plugin) fn send_call(route: RawFd, call: &HostRouteCall<'_>) -> SentCall {
    let tool = call.tool.to_string();
    let key = call.key.to_string();
    if !descriptor_is_datagram_socket(route) {
        let refusal = OrbitError::PolicyDenied(format!(
            "'{tool}' runs only on the host that started this plugin backend, and this process \
             holds no route to it (descriptor {route} is closed or is not the host route); the \
             call is refused and is never run here"
        ));
        return SentCall {
            tool,
            key,
            sent: Err(HostRouteOutcome::Unanswered(refusal)),
        };
    }
    let request = json!({
        "schema_version": CALL_SCHEMA_VERSION,
        "tool": call.tool,
        "input": call.input,
        "workspace": call.workspace,
        "entry_point": call.entry_point.wire_name(),
        "key": call.key,
    });
    let sent = send(route, request.to_string().as_bytes(), call.wait)
        .map_err(|cause| not_taken(&tool, &cause));
    SentCall { tool, key, sent }
}

/// What the caller of `tool`, sent under `key`, is told `exchange` means.
pub(in crate::plugin) fn call_outcome(
    tool: &str,
    key: &str,
    exchange: Exchange,
) -> HostRouteOutcome {
    let unknown = |cause: String| {
        HostRouteOutcome::OutcomeUnknown(OrbitError::OutcomeUnknown {
            // The key this call was sent under: the host's audit row for
            // the call carries it as its call id.
            mcp_call_id: key.to_string(),
            message: format!(
                "the request for '{tool}' reached the host that started this plugin \
                 backend but its answer was lost or unusable ({cause}); if this call \
                 changes anything, the host may already have made the change, so check \
                 its effect before calling again: the host's audit row for the call \
                 carries this call id"
            ),
        })
    };
    let body = match exchange {
        Exchange::NotDispatched(cause) => return not_taken(tool, &cause),
        Exchange::Unknown(cause) => return unknown(cause),
        Exchange::Final { body, accepted } => {
            // After `accepted` only an answer says what happened.
            if accepted && !is_answered_frame(&body) {
                return unknown("the host accepted the call and sent no answer".to_string());
            }
            body
        }
    };
    match final_reply(&body) {
        Some(reply) => reply.into(),
        // The whole request left and what came back is no frame of
        // this route, so nothing says whether the call ran.
        None => unknown("the host answered with an unreadable frame".to_string()),
    }
}

/// Deliver `report`, one invocation that ran or was refused in this
/// process, to the host that started this plugin backend, which keeps it
/// apart from the audit rows it records itself, once per key. `wait` bounds
/// the whole exchange.
///
/// The error says which way it failed: [`OrbitError::OutcomeUnknown`] when
/// the report was sent and its answer lost (the host may hold it), any other
/// error when it was not delivered or the host refused it. Nothing is
/// written in this process instead.
pub fn report_on_host_route(report: &serde_json::Value, wait: Duration) -> Result<(), OrbitError> {
    send_report(PLUGIN_HOST_ROUTE_FD, report, wait)
}

/// Deliver `report` over the route this process holds at `route`.
pub(in crate::plugin) fn send_report(
    route: RawFd,
    report: &serde_json::Value,
    wait: Duration,
) -> Result<(), OrbitError> {
    if !descriptor_is_datagram_socket(route) {
        return Err(report_undelivered("this process holds no route to it"));
    }
    let request = json!({
        "schema_version": CALL_SCHEMA_VERSION,
        "tool": INVOCATION_REPORT_TOOL,
        "input": report,
    });
    let sent = send(route, request.to_string().as_bytes(), wait)
        .map_err(|cause| report_undelivered(&cause))?;
    report_outcome(report, sent.answer(Replies::AnswerOnly))
}

/// What the sender of `report` is told `exchange` means.
pub(in crate::plugin) fn report_outcome(
    report: &serde_json::Value,
    exchange: Exchange,
) -> Result<(), OrbitError> {
    let unknown = |cause: String| OrbitError::OutcomeUnknown {
        mcp_call_id: report
            .get("key")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        message: format!(
            "the invocation report was sent to the host that started this plugin backend and \
             its answer was lost ({cause}); the host may hold it"
        ),
    };
    let body = match exchange {
        Exchange::NotDispatched(cause) => return Err(report_undelivered(&cause)),
        Exchange::Unknown(cause) => return Err(unknown(cause)),
        Exchange::Final { body, .. } => body,
    };
    match final_reply(&body) {
        Some(PluginHostRouteReply::AnsweredOk { .. }) => Ok(()),
        Some(
            PluginHostRouteReply::AnsweredRefused { error }
            | PluginHostRouteReply::Unanswered { error },
        ) => Err(error.into()),
        None => Err(unknown(
            "the host answered with an unreadable frame".to_string(),
        )),
    }
}

/// The error of a report the host never took.
fn report_undelivered(cause: &str) -> OrbitError {
    OrbitError::Execution(format!(
        "the invocation report did not reach the host that started this plugin backend \
         ({cause})"
    ))
}

/// The refusal of a call the host never took.
fn not_taken(tool: &str, cause: &str) -> HostRouteOutcome {
    HostRouteOutcome::Unanswered(OrbitError::Execution(format!(
        "the plugin host route did not take '{tool}' ({cause}); nothing ran, and the call \
         is never run here instead"
    )))
}

/// Send one pre-commit run-binding authorization recheck for
/// `invocation_id` over the inherited authenticated host route
/// (`PLUGIN_HOST_ROUTE_FD`).
///
/// Requires no filesystem reads, environment variables or `orbit_tools`
/// grant. Any absent route, transport failure, timeout or malformed reply
/// fails closed as `RunBindingRecheckDecision::refuse(RunBindingRecheckReason::Unreachable)`.
pub fn recheck_run_binding_on_host_route(invocation_id: &str) -> RunBindingRecheckDecision {
    if !descriptor_is_datagram_socket(PLUGIN_HOST_ROUTE_FD) {
        return RunBindingRecheckDecision::refuse(RunBindingRecheckReason::Unreachable);
    }
    let request = json!({
        "schema_version": RECHECK_SCHEMA_VERSION,
        "tool": RUN_BINDING_RECHECK_CALLBACK,
        "input": { "invocation_id": invocation_id },
    });
    let answer = send(
        PLUGIN_HOST_ROUTE_FD,
        request.to_string().as_bytes(),
        FRAME_TIMEOUT,
    )
    .map(|sent| sent.answer(Replies::AnswerOnly));
    let Ok(Exchange::Final { body, .. }) = answer else {
        return RunBindingRecheckDecision::refuse(RunBindingRecheckReason::Unreachable);
    };
    match PluginHostRouteReply::decode(&body) {
        PluginHostRouteReply::AnsweredOk { output } => decode_decision_output(output),
        PluginHostRouteReply::AnsweredRefused { .. } | PluginHostRouteReply::Unanswered { .. } => {
            RunBindingRecheckDecision::refuse(RunBindingRecheckReason::Unreachable)
        }
    }
}

/// Pass a call stream to the host over `route` and write `request` on
/// it. One deadline, `wait` from now, bounds this and the answer, so
/// neither a queue nor an answer that trickles in can hold the caller
/// past it. An error is why the host cannot have taken the call.
fn send(route: RawFd, request: &[u8], wait: Duration) -> Result<Sent, String> {
    let deadline = Instant::now() + wait;
    // SAFETY: borrowed only; `ManuallyDrop` keeps the wrapper from closing
    // a number this process inherited, and the caller checked it is a
    // datagram socket.
    let route = ManuallyDrop::new(unsafe { UnixDatagram::from_raw_fd(route) });
    let (mine, theirs) =
        UnixStream::pair().map_err(|error| format!("open a call stream: {error}"))?;
    let connect_deadline = deadline.min(Instant::now() + CONNECT_TIMEOUT);
    send_descriptor(&route, theirs.as_raw_fd(), connect_deadline)
        .map_err(|error| format!("pass the call to the host: {error}"))?;
    let passed = PassedEnd::sent(theirs);
    let mut stream = DeadlineStream {
        stream: mine,
        deadline,
    };
    // A full route answers `busy` and closes without reading the request,
    // so a failed write may still have an answer queued: the answer is
    // read before deciding.
    let written = write_frame(&mut stream, request);
    Ok(Sent {
        stream,
        written,
        passed,
    })
}

/// Read the host's side of one exchange from `reader`, for a request that
/// left whole unless `unsent` says why it did not. `first_read_over` runs
/// once the first frame's read has ended, however it ended.
///
/// A request that did not fully leave cannot be acted on: the host reads
/// the whole frame before it parses it. A stream delivers what was written
/// before it reports a clean end, so a clean end before any frame means the
/// host wrote nothing. For a tool call that proves nothing ran, because the
/// host writes `accepted` before it runs a call and runs none it could not
/// write it for. A report or recheck has no `accepted`: the host acts and
/// then answers, so a clean end before the answer says nothing about
/// whether it acted. A read that fails, rather than ends, proves nothing
/// about what the host wrote, and neither does a wait that ran out or a
/// frame cut short.
pub(in crate::plugin) fn read_exchange(
    reader: &mut impl Read,
    unsent: Option<&io::Error>,
    replies: Replies,
    first_read_over: impl FnOnce(),
) -> Exchange {
    let undelivered = |cause: String| match unsent {
        None => Exchange::Unknown(cause),
        Some(send_error) => {
            Exchange::NotDispatched(format!("send the request: {send_error}; {cause}"))
        }
    };
    let first = read_frame_from_start(reader, MAX_RESPONSE_BYTES);
    first_read_over();
    let first = match first {
        Ok(body) => body,
        Err(FrameFailure::Ended) => {
            return match (unsent, replies) {
                (Some(send_error), _) => {
                    Exchange::NotDispatched(format!("send the request: {send_error}"))
                }
                (None, Replies::AcceptedFirst) => Exchange::NotDispatched(
                    "the host closed the call before accepting it".to_string(),
                ),
                (None, Replies::AnswerOnly) => Exchange::Unknown(
                    "the host closed the stream after taking the request and before \
                     answering it"
                        .to_string(),
                ),
            };
        }
        Err(FrameFailure::TimedOut) => {
            return undelivered("no answer came before the call's wait ran out".to_string());
        }
        Err(FrameFailure::Failed(error)) => {
            return undelivered(format!("read the host's answer: {error}"));
        }
    };
    if !is_accepted_frame(&first) {
        return Exchange::Final {
            body: first,
            accepted: false,
        };
    }
    match read_frame_from_start(reader, MAX_RESPONSE_BYTES) {
        Ok(body) => Exchange::Final {
            body,
            accepted: true,
        },
        Err(FrameFailure::TimedOut) => Exchange::Unknown(
            "the host accepted the call and no answer came before its wait ran out".to_string(),
        ),
        Err(FrameFailure::Ended) => Exchange::Unknown(
            "the host accepted the call and closed the stream without answering".to_string(),
        ),
        Err(FrameFailure::Failed(error)) => Exchange::Unknown(format!(
            "the host accepted the call and its answer did not come back: {error}"
        )),
    }
}

/// Read one frame, telling a stream that ended cleanly before giving
/// anything from one whose read failed or that gave part of a frame: only
/// the clean end proves the peer wrote none.
fn read_frame_from_start(reader: &mut impl Read, limit: u32) -> Result<Vec<u8>, FrameFailure> {
    let timed_out = |error: &io::Error| {
        matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        )
    };
    let mut header = [0u8; 4];
    let mut filled = 0;
    while filled < header.len() {
        match reader.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Err(FrameFailure::Ended),
            Ok(0) => return Err(FrameFailure::Failed(io::ErrorKind::UnexpectedEof.into())),
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if filled == 0 && timed_out(&error) => {
                return Err(FrameFailure::TimedOut);
            }
            Err(error) => return Err(FrameFailure::Failed(error)),
        }
    }
    let declared = u32::from_be_bytes(header);
    if declared > limit {
        return Err(FrameFailure::Failed(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame of {declared} bytes is over the {limit}-byte bound"),
        )));
    }
    let mut body = vec![0u8; declared as usize];
    reader.read_exact(&mut body).map_err(FrameFailure::Failed)?;
    Ok(body)
}
