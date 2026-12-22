//! Client used by the nested CLI and MCP server before their local audit
//! boundary. The broker owns authorization, backend execution, and dispatched
//! audit rows; the caller records listener refusals and unusable responses,
//! without reserving: only the process that executes a call reserves for it.

use orbit_common::{OrbitError, RemoteToolCode};
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use super::protocol::{
    BUSY, FrameError, MAX_REQUEST_BYTES, RequestKind, SCHEMA_VERSION, is_listener_code, read_frame,
    write_frame,
};
use crate::base::policy::is_resident_drain_observation_call;
use crate::host::plugin::HOST_CALL_WAIT;
use crate::stored::ReportConnect;

const UNAVAILABLE: &str = RemoteToolCode::PluginBrokerUnavailable.as_str();

const RESPONSE_BYTES: u32 = 4 * 1024 * 1024;

/// How long a forwarded call may take in all, connect, send, queue and
/// answer: [`HOST_CALL_WAIT`](crate::host::plugin::HOST_CALL_WAIT), the wait
/// a plugin backend's host route shares. A delivery read keeps its own
/// shorter budget.
const RESPONSE_TIMEOUT: Duration = HOST_CALL_WAIT;

/// How long an invocation report may take in all, connect to answer. A
/// report that cannot be delivered in time is a delivery failure the caller
/// warns about; the call it reports has already ended.
const REPORT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a call waits to connect. A live broker accepts at once and
/// answers `busy` when full; a queue that stays full (Linux blocks a connect
/// to it) means the broker is stuck, and nothing has been sent.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a brief report waits to connect: one sent when the invocation it
/// reports, or an earlier send of the report, already found the broker
/// unavailable or lost its answer. Long enough for a broker that recovered to
/// accept, short enough that a stuck one does not double the caller's wait.
const BRIEF_REPORT_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

/// How long a brief report may take in all, connect to answer.
const BRIEF_REPORT_TIMEOUT: Duration = Duration::from_secs(2);

/// The least a wait status check is given in all, however little of the
/// wait is left, so a check made at its deadline can still be answered.
const WAIT_CHECK_MIN_TIMEOUT: Duration = Duration::from_secs(5);

const BUDGET_EXHAUSTED: &str = "Review delivery read budget exhausted";

/// Structured cause carried inside `io::Error` when this client's own
/// exchange deadline expires during connect, write, or read.
#[derive(Debug)]
struct ExchangeDeadlineElapsed(&'static str);

impl std::fmt::Display for ExchangeDeadlineElapsed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ExchangeDeadlineElapsed {}

/// How long one [`exchange`] may wait: to connect, and in all, connect, send,
/// queue and answer together.
#[derive(Clone, Copy)]
struct Budget {
    connect: Duration,
    total: Duration,
}

impl Budget {
    /// A forwarded call's: the standard connect limit, the longest call.
    fn call() -> Self {
        Self {
            connect: CONNECT_TIMEOUT,
            total: RESPONSE_TIMEOUT,
        }
    }

    /// A wait status check's: what is left of the wait, but never less than
    /// [`WAIT_CHECK_MIN_TIMEOUT`].
    fn wait_check(remaining: Duration) -> Self {
        Self {
            connect: CONNECT_TIMEOUT,
            total: remaining.max(WAIT_CHECK_MIN_TIMEOUT),
        }
    }
}

/// One request as [`exchange`] sends it.
struct Outgoing<'a> {
    kind: RequestKind,
    tool: &'a str,
    input: Value,
    cwd: &'a Path,
    workspace: Option<&'a str>,
    entry_point: &'a str,
    /// A call's key, minted for this one invocation.
    call_key: Option<&'a str>,
}

/// Which side owns the failure audit row for a broker call. The caller
/// records its row without a reservation, since it does not execute the call.
pub enum ForwardCallError {
    /// The caller records the row. Either nothing ran (the request was not
    /// fully sent, or the listener refused it before dispatch), or the full
    /// request was sent and no usable answer came back, which is
    /// [`OrbitError::OutcomeUnknown`]: the host may have made the change.
    CallerAudit(OrbitError),
    /// The broker dispatched the call and recorded its row.
    BrokerAudit(OrbitError),
}

/// The host's answer to one status check of an `orbit.pipeline.wait`.
pub enum PipelineWaitCheck {
    /// The host's answer, as its dispatch returned it.
    Answer(Value),
    /// The broker was too busy to take the check, with its error; the next
    /// poll retries.
    Busy(OrbitError),
}

/// A broker socket whose every read and write is bounded by one exchange
/// deadline, so partial progress cannot restart the clock. Without a deadline
/// it defers to the socket timeouts set once up front.
struct ExchangeStream {
    stream: UnixStream,
    deadline: Instant,
}

impl ExchangeStream {
    /// The time left, or a timeout error once the deadline has passed.
    fn remaining(&self) -> io::Result<Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(deadline_elapsed("broker exchange deadline elapsed"));
        }
        Ok(remaining)
    }

    /// Report a socket timeout under a deadline as the deadline elapsing.
    fn bounded<T>(&self, result: io::Result<T>) -> io::Result<T> {
        match result {
            Ok(value) => {
                self.remaining()?;
                Ok(value)
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Err(deadline_elapsed("broker exchange deadline elapsed"))
            }
            Err(error) => Err(error),
        }
    }
}

impl Read for ExchangeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.remaining()?;
        if let Err(error) = self.stream.set_read_timeout(Some(remaining)) {
            if !cfg!(target_os = "macos") || error.raw_os_error() != Some(libc::EINVAL) {
                return Err(error);
            }
            // Darwin rejects SO_RCVTIMEO after the peer closes, even with
            // a reply still queued. Drain only immediately available bytes
            // so a stale socket timeout cannot extend the shared deadline.
            self.stream.set_nonblocking(true)?;
        }
        let result = self.stream.read(buf);
        self.bounded(result)
    }
}

impl Write for ExchangeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let remaining = self.remaining()?;
        self.stream.set_write_timeout(Some(remaining))?;
        let result = self.stream.write(buf);
        self.bounded(result)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// A sent request whose answer was lost or unusable. The client cannot tell
/// a read from a write: if the call changes anything, the host may already
/// have made the change, so the error says to check before calling again and
/// names no retry. A keyed call's id is its key, which `orbit tool call-state`
/// looks up on the host; an unkeyed request's id names the tool and this
/// pid, which the host's row for the call records as its brokered peer.
fn outcome_unknown(
    tool: &str,
    call_key: Option<&str>,
    cause: impl std::fmt::Display,
) -> ForwardCallError {
    if tool == super::INVOCATION_REPORT_TOOL {
        return ForwardCallError::CallerAudit(OrbitError::OutcomeUnknown {
            mcp_call_id: format!("broker:{tool}:peer-pid-{}", std::process::id()),
            message: format!(
                "the report reached this run's plugin broker but its answer did not come back \
                 ({cause}); the host may have stored it"
            ),
        });
    }
    if let Some(key) = call_key {
        return ForwardCallError::CallerAudit(OrbitError::OutcomeUnknown {
            mcp_call_id: format!("broker:{tool}:key-{key}"),
            message: format!(
                "the request reached this run's plugin broker but its answer was lost or \
                 unusable ({cause}); if this call changes anything, the host may already have \
                 made the change, so check its effect before calling again: `orbit tool call-state \
                 --key {key}` shows what the host recorded for this call"
            ),
        });
    }
    ForwardCallError::CallerAudit(OrbitError::OutcomeUnknown {
        mcp_call_id: format!("broker:{tool}:peer-pid-{}", std::process::id()),
        message: format!(
            "the request reached this run's plugin broker but its answer was lost or unusable \
             ({cause}); if this call changes anything, the host may already have made the \
             change, so check its effect before calling again"
        ),
    })
}

fn unavailable(message: impl Into<String>) -> OrbitError {
    let message = message.into();
    OrbitError::RemoteTool {
        code: RemoteToolCode::PluginBrokerUnavailable,
        payload: json!({"code": UNAVAILABLE, "message": message, "retryable": false}),
        message,
    }
}

/// The exchange ran out of time before the call was made; `spent` says whose
/// budget it was.
fn budget_exhausted(spent: &str) -> ForwardCallError {
    ForwardCallError::CallerAudit(unavailable(spent))
}

/// This client's own deadline passed; `what` names the one that did.
fn deadline_elapsed(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, ExchangeDeadlineElapsed(what))
}

fn is_deadline_elapsed(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::TimedOut
        && error
            .get_ref()
            .is_some_and(|source| source.is::<ExchangeDeadlineElapsed>())
}

/// Refuse a plugin call that has no broker to go to from inside a masked agent
/// sandbox (design §6.3). The mask hides the backend's state and the secret
/// store reads as unavailable, so the nested process never runs the call
/// itself; it is refused before anything is spawned.
pub fn refuse_unbrokered_call(global_root: &Path, tool: &str) -> Result<(), OrbitError> {
    if crate::host::plugin::sandbox_mask::plugin_trees_masked(global_root) {
        return Err(unavailable(format!(
            "plugin tool '{tool}' runs only through this run's plugin broker: the agent sandbox \
             hides plugin state and secrets, and ORBIT_PLUGIN_BROKER is not set"
        )));
    }
    Ok(())
}

/// Refuse a host-credentialed read (`github.*`) that has no broker to go to
/// from inside an agent sandbox. The sandbox masks the host's `gh`
/// credentials, so running `gh` here could only fail with its login prompt;
/// the refusal names the cause instead. The plugin-tree mask is the signal:
/// every sandbox that masks credentials lays it.
pub fn refuse_unbrokered_host_read(global_root: &Path, tool: &str) -> Result<(), OrbitError> {
    if crate::host::plugin::sandbox_mask::plugin_trees_masked(global_root) {
        return Err(OrbitError::CapabilityDenied(format!(
            "'{tool}' needs the host's GitHub CLI credentials, which the agent sandbox masks \
             (~/.config/gh is hidden); it runs only through this run's plugin broker, and \
             ORBIT_PLUGIN_BROKER is not set"
        )));
    }
    Ok(())
}

/// Send a broker call while retaining which side owns its failure audit row.
/// Listener refusals and missing/unusable responses are recorded by the
/// nested caller; dispatched calls are recorded by the broker.
/// A failed connection never falls back to execution in the nested process:
/// its sandbox cannot read plugin secrets or the host's `gh` credentials, and
/// any other forwarded call is decided for the run only on the host.
pub fn forward_call_with_status(
    socket: &Path,
    tool: &str,
    input: Value,
    cwd: &Path,
    workspace: Option<&str>,
    entry_point: &str,
) -> Result<Value, ForwardCallError> {
    // One key per invocation, never sent twice. Without a random source the
    // call is not sent: nothing has run.
    let call_key =
        orbit_common::security::token::random_hex(16).map_err(ForwardCallError::CallerAudit)?;
    exchange(
        socket,
        Outgoing {
            kind: RequestKind::Call,
            tool,
            input,
            cwd,
            workspace,
            entry_point,
            call_key: Some(&call_key),
        },
        Budget::call(),
    )
}

/// Ask the run's broker for one status check of an `orbit.pipeline.wait`
/// whose loop runs in this process. `workspace` names the workspace the wait
/// was opened in, so the broker refuses one that is not the run's. Nothing is
/// decided here: a broker that is gone or answers with anything but a check's
/// answer is an error, never a settled wait.
///
/// `remaining` is what is left of the wait: the whole exchange may take that
/// long, or a few seconds when less is left.
pub fn pipeline_wait_check(
    socket: &Path,
    input: Value,
    cwd: &Path,
    workspace: &str,
    remaining: Duration,
) -> Result<PipelineWaitCheck, OrbitError> {
    match exchange(
        socket,
        Outgoing {
            kind: RequestKind::PipelineWaitCheck,
            tool: "orbit.pipeline.wait",
            input,
            cwd,
            workspace: Some(workspace),
            entry_point: "cli",
            call_key: None,
        },
        Budget::wait_check(remaining),
    ) {
        Ok(answer) => Ok(PipelineWaitCheck::Answer(answer)),
        Err(ForwardCallError::CallerAudit(error @ OrbitError::RemoteTool { .. }))
            if matches!(&error, OrbitError::RemoteTool { payload, .. }
            if payload.get("code").and_then(Value::as_str) == Some(BUSY)) =>
        {
            Ok(PipelineWaitCheck::Busy(error))
        }
        Err(ForwardCallError::CallerAudit(error) | ForwardCallError::BrokerAudit(error)) => {
            Err(error)
        }
    }
}

/// Deliver `report`, one invocation that ran in this process, to the run's
/// broker, which keeps it apart from the audit rows, one per run and key. The
/// whole exchange is bounded by a short budget, shorter still for a brief
/// report. The error says which way it failed: [`OrbitError::OutcomeUnknown`]
/// when the report was sent and its answer lost (the host may hold it), any
/// other error when it was not delivered or was refused. The caller shows
/// either as an audit warning; a failed report is never itself reported.
pub fn report_invocation(
    socket: &Path,
    report: &super::InvocationReport,
    cwd: &Path,
    connect: ReportConnect,
) -> Result<(), OrbitError> {
    let input = serde_json::to_value(report)
        .map_err(|error| OrbitError::InvalidInput(format!("serialize report: {error}")))?;
    exchange(
        socket,
        Outgoing {
            kind: RequestKind::InvocationReport,
            tool: super::INVOCATION_REPORT_TOOL,
            input,
            cwd,
            workspace: None,
            entry_point: "cli",
            call_key: None,
        },
        match connect {
            ReportConnect::Full => Budget {
                connect: CONNECT_TIMEOUT,
                total: REPORT_TIMEOUT,
            },
            ReportConnect::Brief => Budget {
                connect: BRIEF_REPORT_CONNECT_TIMEOUT,
                total: BRIEF_REPORT_TIMEOUT,
            },
        },
    )
    .map(drop)
    .map_err(|(ForwardCallError::CallerAudit(error) | ForwardCallError::BrokerAudit(error))| error)
}

/// Ask the run's broker what the host recorded for this run's keyed calls:
/// the one `key` names, or the newest when it names none. Only the run's own
/// claims are read. A broker that is gone, or an answer that is lost, is an
/// error: it never means the call did not run.
pub fn call_state(socket: &Path, key: Option<&str>, cwd: &Path) -> Result<Value, OrbitError> {
    exchange(
        socket,
        Outgoing {
            kind: RequestKind::CallState,
            tool: super::CALL_STATE_TOOL,
            input: json!({ "key": key }),
            cwd,
            workspace: None,
            entry_point: "cli",
            call_key: None,
        },
        // A read by key may ask a claimed worker's owner, over SSH for a
        // remote one, so it is given what a call is given.
        Budget::call(),
    )
    .map_err(|(ForwardCallError::CallerAudit(error) | ForwardCallError::BrokerAudit(error))| error)
}

fn exchange(
    socket: &Path,
    outgoing: Outgoing<'_>,
    budget: Budget,
) -> Result<Value, ForwardCallError> {
    let Outgoing {
        kind,
        tool,
        input,
        cwd,
        workspace,
        entry_point,
        call_key,
    } = outgoing;
    let resident_observation = is_resident_drain_observation_call(tool, &input);
    // One deadline bounds the whole exchange, connect to last answer byte,
    // not each socket operation, so a queue or an answer that trickles in
    // cannot outlive it. A review-delivery read carries the caller's shared
    // source deadline, which can only shorten it.
    let deadline_ms = (tool == "github.pr.delivery")
        .then(|| input.get("deadline_ms").and_then(Value::as_u64))
        .flatten();
    let report = kind == RequestKind::InvocationReport;
    let remaining = deadline_ms.map(|deadline| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Duration::from_millis(deadline.saturating_sub(u64::try_from(now).unwrap_or(u64::MAX)))
    });
    // The caller's deadline is the bound that elapsed only when it, not the
    // exchange's own budget, caps the exchange. A stall past that budget
    // under a farther caller deadline stays a broker failure rather than the
    // caller's exhausted budget.
    let caller_deadline_binding = remaining.is_some_and(|remaining| remaining <= budget.total);
    let timeout = remaining.map_or(budget.total, |remaining| remaining.min(budget.total));
    let spent = if report {
        "the invocation report's time budget ran out"
    } else if caller_deadline_binding {
        BUDGET_EXHAUSTED
    } else {
        "the call's time budget ran out before it was sent"
    };
    if timeout.is_zero() {
        return Err(budget_exhausted(spent));
    }
    let deadline = Instant::now() + timeout;
    let connect_deadline = deadline.min(Instant::now() + budget.connect);
    let stream = connect(socket, connect_deadline).map_err(|error| {
        if caller_deadline_binding && is_deadline_elapsed(&error) && deadline <= Instant::now() {
            budget_exhausted(spent)
        } else {
            ForwardCallError::CallerAudit(unavailable(format!("connect to plugin broker: {error}")))
        }
    })?;
    verify_server_uid(&stream).map_err(|error| {
        ForwardCallError::CallerAudit(unavailable(format!(
            "verify plugin broker server uid: {error}"
        )))
    })?;
    if deadline <= Instant::now() {
        return Err(budget_exhausted(spent));
    }
    stream
        .set_read_timeout(Some(timeout))
        .and_then(|()| stream.set_write_timeout(Some(timeout)))
        .map_err(|error| {
            ForwardCallError::CallerAudit(unavailable(format!(
                "set plugin broker timeout: {error}"
            )))
        })?;
    let mut stream = ExchangeStream { stream, deadline };

    let mut request = json!({
        "schema_version": SCHEMA_VERSION,
        "tool": tool,
        "input": input,
        "cwd": cwd,
        "workspace": workspace,
        "entry_point": entry_point,
        "dry_run": false,
    });
    if let Some(kind) = kind.wire_name() {
        request["kind"] = json!(kind);
    }
    if let Some(key) = call_key {
        request["call_key"] = json!(key);
    }
    let body = serde_json::to_vec(&request).map_err(|error| {
        ForwardCallError::CallerAudit(OrbitError::InvalidInput(format!(
            "serialize broker request: {error}"
        )))
    })?;
    if body.len() > MAX_REQUEST_BYTES as usize {
        return Err(ForwardCallError::CallerAudit(OrbitError::InvalidInput(
            format!("plugin broker request exceeds {MAX_REQUEST_BYTES} bytes"),
        )));
    }
    // A full broker can answer `busy` and close without reading our request.
    // A concurrent write may see EPIPE after that answer is already queued;
    // read it before treating the connection as unavailable.
    //
    // What the caller knows depends on whether the whole request left: a
    // send that failed part-way leaves the broker a truncated frame it
    // cannot dispatch, so nothing ran. Once the full frame is sent, only a
    // well-formed answer says what happened; a listener refusal (`busy`
    // included) is one, and anything else leaves the outcome unknown.
    let sent = write_frame(&mut stream, &body);
    let unanswered = |cause: String| match &sent {
        Ok(()) => outcome_unknown(tool, call_key, cause),
        Err(send_error) => ForwardCallError::CallerAudit(unavailable(format!(
            "send plugin broker request: {send_error}; {cause}"
        ))),
    };
    let send_deadline_elapsed = matches!(&sent, Err(error) if is_deadline_elapsed(error));
    let body = read_frame(&mut stream, RESPONSE_BYTES).map_err(|error| match error {
        FrameError::TooLarge { declared } => unanswered(format!(
            "plugin broker response declares {declared} bytes, over {RESPONSE_BYTES}"
        )),
        // Only a review-delivery read carries a caller deadline, and it
        // changes nothing, so a lost answer to it is a spent budget and never
        // an unknown change.
        FrameError::Io(error)
            if caller_deadline_binding
                && (send_deadline_elapsed || is_deadline_elapsed(&error)) =>
        {
            budget_exhausted(spent)
        }
        FrameError::Io(error) => unanswered(format!("read plugin broker response: {error}")),
    })?;
    let response: Value = serde_json::from_slice(&body)
        .map_err(|error| unanswered(format!("invalid plugin broker response: {error}")))?;
    if response["schema_version"].as_u64() != Some(SCHEMA_VERSION) {
        return Err(unanswered(
            "unsupported plugin broker response version".to_string(),
        ));
    }
    match response["ok"].as_bool() {
        Some(true) => response
            .get("output")
            .cloned()
            .ok_or_else(|| unanswered("plugin broker response omitted output".to_string())),
        Some(false) => {
            let error = &response["error"];
            let code = error["code"]
                .as_str()
                .filter(|code| !code.is_empty())
                .ok_or_else(|| {
                    unanswered("plugin broker response omitted error code".to_string())
                })?;
            let message = error["message"]
                .as_str()
                .filter(|message| !message.is_empty())
                .ok_or_else(|| {
                    unanswered("plugin broker response omitted error message".to_string())
                })?;
            let retryable = error["retryable"].as_bool().ok_or_else(|| {
                unanswered("plugin broker response omitted retryability".to_string())
            })?;
            let mut payload = json!({"code": code, "message": message, "retryable": retryable});
            if let Some(detail) = error.get("detail").filter(|detail| !detail.is_null()) {
                payload["detail"] = detail.clone();
            }
            // The broker envelope's top-level `action_key` (mirrored in
            // `error`) carries a ledgered resident write's key on failed
            // and refused replies; keep it on the reconstructed error.
            let action_key = response
                .get("action_key")
                .and_then(Value::as_str)
                .filter(|key| !key.is_empty())
                .or_else(|| {
                    error
                        .get("action_key")
                        .and_then(Value::as_str)
                        .filter(|key| !key.is_empty())
                });
            if let Some(key) = action_key {
                payload["action_key"] = json!(key);
            }
            // The host's own delivery lost its answer, as a claimed worker's
            // call to its owner can: the call's key is how its caller asks
            // what became of it.
            let mut message = message.to_string();
            if let Some(key) = call_key.filter(|_| code == orbit_common::OUTCOME_UNKNOWN_ERROR_CODE)
            {
                payload["call_key"] = json!(key);
                message.push_str(&format!(
                    "; `orbit tool call-state --key {key}` shows what the host recorded for this call"
                ));
            }
            let label = if kind == RequestKind::PipelineWaitCheck {
                "status check of"
            } else if super::is_host_credentialed_read(tool)
                || orbit_types::tool::is_claimed_owner_tool(tool)
                || resident_observation
                || super::is_brokered_resident_tool(tool)
                || tool == super::BROKERED_RESIDENT_TASK_UPDATE_TOOL
            {
                "brokered tool"
            } else {
                "plugin tool"
            };
            let error = OrbitError::RemoteTool {
                code: code.into(),
                message: format!("{label} '{tool}' failed: {message}"),
                payload,
            };
            if is_listener_code(code) {
                // These are rejected by the listener before dispatch enters
                // the broker's audit boundary, so the nested caller owns the
                // only durable failure row. The broker rewrites a dispatched
                // call's colliding code, so a backend cannot answer with one.
                Err(ForwardCallError::CallerAudit(error))
            } else {
                Err(ForwardCallError::BrokerAudit(error))
            }
        }
        None => Err(unanswered(
            "plugin broker response omitted status".to_string(),
        )),
    }
}

// Linux returns EAGAIN when a Unix listener's queue is full, without a
// pending connection to poll. Retry with fresh nonblocking sockets until the
// connect deadline; other platforms may report EINPROGRESS instead.
fn connect(path: &Path, deadline: Instant) -> io::Result<UnixStream> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: zero is a valid initial representation of sockaddr_un.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.contains(&0) || bytes.len() >= address.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid broker socket path",
        ));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    #[cfg(target_os = "macos")]
    {
        address.sun_len = std::mem::size_of_val(&address) as u8;
    }
    for (dst, src) in address.sun_path.iter_mut().zip(bytes) {
        *dst = *src as libc::c_char;
    }
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(deadline_elapsed("broker connect deadline elapsed"));
        }
        // Linux sets close-on-exec atomically to avoid leaking the socket into children.
        #[cfg(target_os = "linux")]
        let socket_type = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
        #[cfg(target_os = "macos")]
        let socket_type = libc::SOCK_STREAM;
        // SAFETY: socket returns a new owned descriptor or -1.
        let fd = unsafe { libc::socket(libc::AF_UNIX, socket_type, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd is newly owned and is transferred exactly once.
        let stream = unsafe { UnixStream::from_raw_fd(fd) };
        #[cfg(target_os = "macos")]
        {
            // SAFETY: fd is live, and F_SETFD takes an integer flag.
            if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        stream.set_nonblocking(true)?;
        // SAFETY: address is initialized and its full size is valid for AF_UNIX.
        let rc = unsafe {
            libc::connect(
                fd,
                (&raw const address).cast(),
                std::mem::size_of_val(&address) as libc::socklen_t,
            )
        };
        if rc == 0 {
            if Instant::now() >= deadline {
                return Err(deadline_elapsed("broker connect deadline elapsed"));
            }
            stream.set_nonblocking(false)?;
            return Ok(stream);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EINPROGRESS) {
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(deadline_elapsed("broker connect deadline elapsed"));
                }
                let mut pollfd = libc::pollfd {
                    fd,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                let ms = remaining
                    .as_millis()
                    .saturating_add(1)
                    .min(i32::MAX as u128) as i32;
                // SAFETY: pollfd is a valid single-element poll array.
                let ready = unsafe { libc::poll(&raw mut pollfd, 1, ms) };
                if ready < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                }
                if ready == 0 {
                    continue;
                }
                if let Some(error) = stream.take_error()? {
                    return Err(error);
                }
                if Instant::now() >= deadline {
                    return Err(deadline_elapsed("broker connect deadline elapsed"));
                }
                stream.set_nonblocking(false)?;
                return Ok(stream);
            }
        }
        if error.kind() != io::ErrorKind::WouldBlock && error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
        std::thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(10)),
        );
    }
}

#[cfg(target_os = "linux")]
fn verify_server_uid(stream: &UnixStream) -> io::Result<()> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: both pointers address a live `ucred` and its length for this call.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut size,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if size as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid server credentials",
        ));
    }
    // SAFETY: `geteuid` reads only this process's credentials.
    require_same_uid(credentials.uid, unsafe { libc::geteuid() })
}

#[cfg(target_os = "macos")]
fn verify_server_uid(stream: &UnixStream) -> io::Result<()> {
    let mut uid = 0;
    let mut gid = 0;
    // SAFETY: `getpeereid` fills the two live output integers.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `geteuid` reads only this process's credentials.
    require_same_uid(uid, unsafe { libc::geteuid() })
}

pub(super) fn require_same_uid(server: libc::uid_t, caller: libc::uid_t) -> io::Result<()> {
    if server == caller {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "server UID differs from caller",
        ))
    }
}
