//! Client used by the nested CLI and MCP server before their local audit
//! boundary. The broker owns authorization, backend execution, and dispatched
//! audit rows; the caller audits listener refusals and unusable responses.

use orbit_common::{OrbitError, RemoteToolCode};
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use super::protocol::{
    FrameError, MAX_REQUEST_BYTES, SCHEMA_VERSION, is_listener_code, read_frame, write_frame,
};

const UNAVAILABLE: &str = RemoteToolCode::PluginBrokerUnavailable.as_str();

const RESPONSE_BYTES: u32 = 4 * 1024 * 1024;

const RESPONSE_TIMEOUT: Duration = Duration::from_secs(310);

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

/// Which side owns the failure audit row for a broker call.
pub enum ForwardCallError {
    CallerAudit(OrbitError),
    BrokerAudit(OrbitError),
}

/// A broker socket whose every read and write is bounded by one exchange
/// deadline, so partial progress cannot restart the clock. Without a deadline
/// it defers to the socket timeouts set once up front.
pub(super) struct ExchangeStream {
    stream: UnixStream,
    deadline: Option<Instant>,
}

impl ExchangeStream {
    #[cfg(test)]
    pub(super) fn new(stream: UnixStream, deadline: Option<Instant>) -> Self {
        Self { stream, deadline }
    }

    /// The time left, or a timeout error once the deadline has passed.
    pub(super) fn remaining(&self) -> io::Result<Option<Duration>> {
        let Some(deadline) = self.deadline else {
            return Ok(None);
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(exchange_deadline_elapsed());
        }
        Ok(Some(remaining))
    }

    /// Report a socket timeout under a deadline as the deadline elapsing.
    pub(super) fn bounded<T>(&self, result: io::Result<T>) -> io::Result<T> {
        match result {
            Ok(value) => {
                self.remaining()?;
                Ok(value)
            }
            Err(error)
                if self.deadline.is_some()
                    && matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
            {
                Err(exchange_deadline_elapsed())
            }
            Err(error) => Err(error),
        }
    }
}

impl Read for ExchangeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(remaining) = self.remaining()?
            && let Err(error) = self.stream.set_read_timeout(Some(remaining))
        {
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
        if let Some(remaining) = self.remaining()? {
            self.stream.set_write_timeout(Some(remaining))?;
        }
        let result = self.stream.write(buf);
        self.bounded(result)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

fn unavailable(message: impl Into<String>) -> OrbitError {
    let message = message.into();
    OrbitError::RemoteTool {
        code: RemoteToolCode::PluginBrokerUnavailable,
        payload: json!({"code": UNAVAILABLE, "message": message, "retryable": false}),
        message,
    }
}

fn budget_exhausted() -> ForwardCallError {
    ForwardCallError::CallerAudit(unavailable(BUDGET_EXHAUSTED))
}

fn exchange_deadline_elapsed() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        ExchangeDeadlineElapsed("broker exchange deadline elapsed"),
    )
}

#[cfg(test)]
pub(super) fn exchange_deadline_elapsed_with_message(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, ExchangeDeadlineElapsed(message))
}

pub(super) fn is_exchange_deadline_elapsed(error: &io::Error) -> bool {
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
/// A failed connection never falls back to execution in the nested process,
/// whose sandbox cannot read plugin secrets or the host's `gh` credentials.
pub fn forward_call_with_status(
    socket: &Path,
    tool: &str,
    input: Value,
    cwd: &Path,
    workspace: Option<&str>,
    entry_point: &str,
) -> Result<Value, ForwardCallError> {
    // A review-delivery read carries the caller's shared source deadline. It
    // bounds the whole exchange, connect to last response byte, not each
    // socket operation, so a response that makes progress cannot outlive it.
    let deadline_ms = (tool == "github.pr.delivery")
        .then(|| input.get("deadline_ms").and_then(Value::as_u64))
        .flatten();
    let remaining = deadline_ms.map(|deadline| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Duration::from_millis(deadline.saturating_sub(u64::try_from(now).unwrap_or(u64::MAX)))
    });
    // The caller's deadline is the bound that elapsed only when it, not the
    // shared response timeout, caps the exchange. A stall past
    // `RESPONSE_TIMEOUT` under a farther caller deadline stays a broker
    // failure rather than the caller's exhausted budget.
    let caller_deadline_binding = remaining.is_some_and(|remaining| remaining <= RESPONSE_TIMEOUT);
    let timeout = remaining
        .map(|remaining| remaining.min(RESPONSE_TIMEOUT))
        .unwrap_or(RESPONSE_TIMEOUT);
    if timeout.is_zero() {
        return Err(budget_exhausted());
    }
    let deadline = deadline_ms.map(|_| Instant::now() + timeout);
    let stream = connect(socket, deadline).map_err(|error| {
        if caller_deadline_binding && is_exchange_deadline_elapsed(&error) {
            budget_exhausted()
        } else {
            ForwardCallError::CallerAudit(unavailable(format!("connect to plugin broker: {error}")))
        }
    })?;
    verify_server_uid(&stream).map_err(|error| {
        ForwardCallError::CallerAudit(unavailable(format!(
            "verify plugin broker server uid: {error}"
        )))
    })?;
    if caller_deadline_binding && deadline.is_some_and(|deadline| deadline <= Instant::now()) {
        return Err(budget_exhausted());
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

    let request = json!({
        "schema_version": SCHEMA_VERSION,
        "tool": tool,
        "input": input,
        "cwd": cwd,
        "workspace": workspace,
        "entry_point": entry_point,
        "dry_run": false,
    });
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
    let sent = write_frame(&mut stream, &body);
    let send_deadline_elapsed = caller_deadline_binding
        && matches!(&sent, Err(error) if is_exchange_deadline_elapsed(error));
    let body = read_frame(&mut stream, RESPONSE_BYTES).map_err(|error| match error {
        FrameError::TooLarge { declared } => ForwardCallError::CallerAudit(unavailable(format!(
            "plugin broker response declares {declared} bytes, over {RESPONSE_BYTES}"
        ))),
        FrameError::Io(error)
            if send_deadline_elapsed
                || (caller_deadline_binding && is_exchange_deadline_elapsed(&error)) =>
        {
            budget_exhausted()
        }
        FrameError::Io(error) => match sent {
            Ok(()) => ForwardCallError::CallerAudit(unavailable(format!(
                "read plugin broker response: {error}"
            ))),
            Err(send_error) => ForwardCallError::CallerAudit(unavailable(format!(
                "send plugin broker request: {send_error}; read response: {error}"
            ))),
        },
    })?;
    let response: Value = serde_json::from_slice(&body).map_err(|error| {
        ForwardCallError::CallerAudit(unavailable(format!(
            "invalid plugin broker response: {error}"
        )))
    })?;
    if response["schema_version"].as_u64() != Some(SCHEMA_VERSION) {
        return Err(ForwardCallError::CallerAudit(unavailable(
            "unsupported plugin broker response version",
        )));
    }
    match response["ok"].as_bool() {
        Some(true) => response.get("output").cloned().ok_or_else(|| {
            ForwardCallError::CallerAudit(unavailable("plugin broker response omitted output"))
        }),
        Some(false) => {
            let error = &response["error"];
            let code = error["code"]
                .as_str()
                .filter(|code| !code.is_empty())
                .ok_or_else(|| {
                    ForwardCallError::CallerAudit(unavailable(
                        "plugin broker response omitted error code",
                    ))
                })?;
            let message = error["message"]
                .as_str()
                .filter(|message| !message.is_empty())
                .ok_or_else(|| {
                    ForwardCallError::CallerAudit(unavailable(
                        "plugin broker response omitted error message",
                    ))
                })?;
            let retryable = error["retryable"].as_bool().ok_or_else(|| {
                ForwardCallError::CallerAudit(unavailable(
                    "plugin broker response omitted retryability",
                ))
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
            let kind = if super::is_host_credentialed_read(tool)
                || orbit_types::tool::is_claimed_owner_tool(tool)
                || super::is_brokered_resident_tool(tool)
                || tool == super::BROKERED_RESIDENT_TASK_UPDATE_TOOL
            {
                "brokered tool"
            } else {
                "plugin tool"
            };
            let error = OrbitError::RemoteTool {
                code: code.into(),
                message: format!("{kind} '{tool}' failed: {message}"),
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
        None => Err(ForwardCallError::CallerAudit(unavailable(
            "plugin broker response omitted status",
        ))),
    }
}

// Linux returns EAGAIN when a Unix listener's queue is full, without a
// pending connection to poll. Retry with fresh nonblocking sockets until the
// shared deadline; other platforms may report EINPROGRESS instead.
pub(super) fn connect(path: &Path, deadline: Option<Instant>) -> io::Result<UnixStream> {
    let Some(deadline) = deadline else {
        return UnixStream::connect(path);
    };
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
            return Err(exchange_deadline_elapsed());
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
                return Err(exchange_deadline_elapsed());
            }
            stream.set_nonblocking(false)?;
            return Ok(stream);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EINPROGRESS) {
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(exchange_deadline_elapsed());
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
                    return Err(exchange_deadline_elapsed());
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
