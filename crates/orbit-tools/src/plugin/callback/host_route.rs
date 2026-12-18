//! The host route: the few callbacks a backend child cannot run itself,
//! carried back to the host process that spawned it.
//!
//! A decision channel's digest and submission read core's channel store,
//! which holds every channel's token key and is denied to every plugin
//! child (`docs/design/human-decision-channel/2_design.md` §3.2). A confined
//! backend's nested `orbit` can therefore never answer them. The host that
//! spawned the backend can: it already holds the child's callback session,
//! and it runs outside the plugin sandbox.
//!
//! When a session's ceiling admits a tool [`routes_on_host`] sends, the
//! host creates a datagram socket pair, keeps one end and hands the child the
//! other at [`PLUGIN_HOST_ROUTE_FD`], beside the callback credential. Like the
//! credential it survives a cleared environment, `exec` and `setsid`, and a
//! descendant inherits it. A call is one stream connection: the nested
//! `orbit` creates a stream pair, passes one end over the route as
//! `SCM_RIGHTS`, writes one request frame and reads one response frame, so
//! concurrent descendants never share a stream.
//!
//! **The route carries no identity of its own.** The host answers every
//! request under the session it minted for this child, never one a request
//! names, by resolving that session for the duration of the call
//! ([`routed_callback_record`]). The dispatch then derives the caller, checks
//! the callback allowlist and the session ceiling, and audits the call
//! exactly as it would for a callback the child ran itself. Possession of the
//! route proves only that the caller descends from this backend, which is
//! what the credential descriptor already proves.
//!
//! **The route has a closed tool list.** Only decision-channel callbacks (when
//! admitted by the session's `effective_tools` ceiling) and the bound
//! invocation's pre-commit authorization recheck (`orbit.run_binding.recheck`,
//! requiring no `orbit_tools` grant and accepting no caller-supplied lookup
//! IDs) run here.

#[cfg(unix)]
mod unix {
    use std::io::{self, Read, Write};
    use std::mem::ManuallyDrop;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::net::{UnixDatagram, UnixStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use orbit_types::workflow::{RunBindingRecheckDecision, RunBindingRecheckReason};
    use serde_json::json;

    use super::*;
    use crate::OrbitToolHost;
    use crate::plugin::callback::recheck::{
        BoundInvocationSlot, RUN_BINDING_RECHECK_CALLBACK, RecheckClaim, decision_output,
        decode_decision_output, parse_recheck_input,
    };

    /// How often the server looks at its stop flag while no call arrives.
    const POLL: Duration = Duration::from_millis(100);

    /// How long the host waits for a connected caller's request frame, and
    /// for a caller to take its response.
    const FRAME_TIMEOUT: Duration = Duration::from_secs(30);

    /// The host half of one session's route. Dropping it stops the server,
    /// after the call it may be answering.
    pub(in crate::plugin::callback) struct HostRoute {
        child_end: OwnedFd,
        bound_invocation: Arc<Mutex<BoundInvocationSlot>>,
        stop: Arc<AtomicBool>,
        server: Option<JoinHandle<()>>,
    }

    impl HostRoute {
        /// Start answering calls for `record` through `host`.
        pub(in crate::plugin::callback) fn start(
            record: SessionRecord,
            bound_invocation: Arc<Mutex<BoundInvocationSlot>>,
            host: Arc<dyn OrbitToolHost>,
        ) -> Result<Self, OrbitError> {
            let io =
                |error: io::Error| OrbitError::Io(format!("open the plugin host route: {error}"));
            let (host_end, child_end) = UnixDatagram::pair().map_err(io)?;
            // Clear of both inherited numbers, so mapping the credential onto
            // its number never overwrites this source before it is mapped.
            let child_end =
                lift_above(OwnedFd::from(child_end), PLUGIN_HOST_ROUTE_FD).map_err(io)?;
            host_end.set_read_timeout(Some(POLL)).map_err(io)?;
            let stop = Arc::new(AtomicBool::new(false));
            let routed = RoutedCallback { record };
            let server = std::thread::Builder::new()
                .name("orbit-plugin-host-route".to_string())
                .spawn({
                    let stop = Arc::clone(&stop);
                    let bound = Arc::clone(&bound_invocation);
                    move || serve(&host_end, &routed, &bound, host.as_ref(), &stop)
                })
                .map_err(io)?;
            Ok(Self {
                child_end,
                bound_invocation,
                stop,
                server: Some(server),
            })
        }

        /// The descriptor the child must receive as [`PLUGIN_HOST_ROUTE_FD`].
        /// Borrowed: the route owns it and outlives the spawn.
        pub(in crate::plugin::callback) fn child_fd(&self) -> RawFd {
            self.child_end.as_raw_fd()
        }
    }

    impl std::fmt::Debug for HostRoute {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("HostRoute")
                .field("child_end", &self.child_end.as_raw_fd())
                .finish_non_exhaustive()
        }
    }

    impl Drop for HostRoute {
        fn drop(&mut self) {
            self.bound_invocation
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .end_active();
            self.stop.store(true, Ordering::Relaxed);
            if let Some(server) = self.server.take()
                && server.join().is_err()
            {
                tracing::warn!(
                    target: "orbit.tools.plugin",
                    "the plugin host route server panicked"
                );
            }
        }
    }

    /// Room for a handful of descriptors, aligned for `cmsghdr`.
    type ControlBuffer = [u64; 8];

    /// Duplicate `fd` above `floor`, close-on-exec, when it sits at or below it.
    fn lift_above(fd: OwnedFd, floor: RawFd) -> io::Result<OwnedFd> {
        if fd.as_raw_fd() > floor {
            return Ok(fd);
        }
        // SAFETY: `fd` is open and owned here; `F_DUPFD_CLOEXEC` returns a new
        // descriptor at or above `floor + 1`, which this scope then owns.
        let lifted = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, floor + 1) };
        if lifted < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `lifted` is a fresh descriptor nothing else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(lifted) })
    }

    fn serve(
        socket: &UnixDatagram,
        routed: &RoutedCallback,
        bound_invocation: &Mutex<BoundInvocationSlot>,
        host: &dyn OrbitToolHost,
        stop: &AtomicBool,
    ) {
        while !stop.load(Ordering::Relaxed) {
            match receive_connection(socket) {
                Ok(Some(stream)) => answer(stream, routed, bound_invocation, host),
                Ok(None) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => {
                    tracing::warn!(
                        target: "orbit.tools.plugin",
                        plugin = %routed.record.plugin,
                        "the plugin host route stopped: {error}"
                    );
                    return;
                }
            }
        }
    }

    /// Answer one call. Every request is decided under `routed`, the session
    /// the host minted for this child; nothing in the request names one.
    fn answer(
        mut stream: UnixStream,
        routed: &RoutedCallback,
        bound_invocation: &Mutex<BoundInvocationSlot>,
        host: &dyn OrbitToolHost,
    ) {
        let record = &routed.record;
        let _ = stream.set_read_timeout(Some(FRAME_TIMEOUT));
        let _ = stream.set_write_timeout(Some(FRAME_TIMEOUT));
        let reply = match read_frame(&mut stream, MAX_REQUEST_BYTES)
            .map_err(|error| {
                OrbitError::InvalidInput(format!("read plugin host route request: {error}"))
            })
            .and_then(|body| parse_request(&body))
        {
            Err(error) => PluginHostRouteReply::unanswered(&error),
            Ok((tool, input)) if tool == RUN_BINDING_RECHECK_CALLBACK => {
                answer_run_binding_recheck(input, record, bound_invocation, host)
            }
            Ok((tool, _)) if !routes_on_host(&tool) => {
                PluginHostRouteReply::unanswered(&OrbitError::PolicyDenied(format!(
                    "the plugin host route admits only {} and {RUN_BINDING_RECHECK_CALLBACK}; \
                     '{tool}' is refused",
                    DECISION_CALLBACK_TOOLS.join(", ")
                )))
            }
            Ok((tool, _))
                if !orbit_types::workflow::tool_allowed(&tool, &record.effective_tools) =>
            {
                PluginHostRouteReply::unanswered(&OrbitError::PolicyDenied(format!(
                    "tool '{tool}' is not in plugin '{}''s callback session ceiling",
                    record.plugin
                )))
            }
            Ok((tool, input)) => {
                let result = run_as(routed, || host.execute_host_routed_callback(&tool, input));
                PluginHostRouteReply::answered(result)
            }
        };
        if let Err(error) = write_frame(&mut stream, &reply.encode()) {
            tracing::warn!(
                target: "orbit.tools.plugin",
                plugin = %record.plugin,
                "the plugin host route could not deliver a response: {error}"
            );
        }
    }

    fn answer_run_binding_recheck(
        input: Value,
        record: &SessionRecord,
        bound_invocation: &Mutex<BoundInvocationSlot>,
        host: &dyn OrbitToolHost,
    ) -> PluginHostRouteReply {
        let invocation_id = match parse_recheck_input(input) {
            Ok(id) => id,
            Err(error) => return PluginHostRouteReply::unanswered(&error),
        };
        let claim = bound_invocation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .claim(&invocation_id, &record.plugin);
        let decision = match claim {
            RecheckClaim::Evaluate(invocation) => host.recheck_run_binding(&invocation),
            RecheckClaim::Refuse(reason) => RunBindingRecheckDecision::refuse(reason),
        };
        PluginHostRouteReply::answered(Ok(decision_output(decision)))
    }

    /// Run `call` with this thread resolving `routed` as its callback session,
    /// and clear it again however `call` ends.
    fn run_as<T>(routed: &RoutedCallback, call: impl FnOnce() -> T) -> T {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                ROUTED_CALLBACK.with(|routed| routed.borrow_mut().take());
            }
        }
        ROUTED_CALLBACK.with(|slot| *slot.borrow_mut() = Some(routed.clone()));
        let _clear = Clear;
        call()
    }

    /// Forward `tool` to the host that spawned this backend, when this process
    /// is a backend descendant holding both its callback credential and the
    /// host route. `None` means the caller answers the call itself: the tool
    /// is not host-routed, this process holds no route, or it is the host
    /// answering a routed call already.
    pub fn forward_host_routed_callback(
        env: &orbit_common::Env,
        global_root: &Path,
        tool: &str,
        input: &Value,
    ) -> Option<HostRouteOutcome> {
        if !is_host_routed_callback_tool(tool) || routed_callback_record().is_some() {
            return None;
        }
        if !descriptor_is_datagram_socket(PLUGIN_HOST_ROUTE_FD) {
            return None;
        }
        // Only a process holding a credential the host wrote forwards: an
        // ordinary caller may have any socket on the number.
        crate::plugin::callback::resolution::credential_from_descriptor(
            env,
            &crate::plugin::callback::resolution::callback_dir(global_root),
        )?;
        if !super::routes_on_host(tool) {
            return None;
        }
        Some(match call_host(tool, input) {
            Ok(body) => PluginHostRouteReply::decode(&body).into(),
            Err(error) => HostRouteOutcome::Unanswered(OrbitError::Execution(format!(
                "the plugin host route did not answer '{tool}': {error}"
            ))),
        })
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
        let input = json!({ "invocation_id": invocation_id });
        let Ok(body) = call_host(RUN_BINDING_RECHECK_CALLBACK, &input) else {
            return RunBindingRecheckDecision::refuse(RunBindingRecheckReason::Unreachable);
        };
        match PluginHostRouteReply::decode(&body) {
            PluginHostRouteReply::AnsweredOk { output } => decode_decision_output(output),
            PluginHostRouteReply::AnsweredRefused { .. }
            | PluginHostRouteReply::Unanswered { .. } => {
                RunBindingRecheckDecision::refuse(RunBindingRecheckReason::Unreachable)
            }
        }
    }

    fn call_host(tool: &str, input: &Value) -> io::Result<Vec<u8>> {
        // SAFETY: borrowed only; `ManuallyDrop` keeps the wrapper from closing
        // a number this process inherited, and the caller checked it is a
        // datagram socket.
        let route = ManuallyDrop::new(unsafe { UnixDatagram::from_raw_fd(PLUGIN_HOST_ROUTE_FD) });
        let (mut mine, theirs) = UnixStream::pair()?;
        let _ = mine.set_read_timeout(Some(FRAME_TIMEOUT));
        let _ = mine.set_write_timeout(Some(FRAME_TIMEOUT));
        send_descriptor(&route, theirs.as_raw_fd())?;
        drop(theirs);
        let request = json!({ "schema_version": SCHEMA_VERSION, "tool": tool, "input": input });
        write_frame(&mut mine, request.to_string().as_bytes())?;
        read_frame(&mut mine, MAX_RESPONSE_BYTES)
    }

    fn descriptor_is_datagram_socket(fd: RawFd) -> bool {
        let mut kind: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: `kind` and `len` are valid for writes of the sizes passed; a
        // closed number or one that is not a socket fails with `EBADF` or
        // `ENOTSOCK`.
        let status = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&raw mut kind).cast(),
                &raw mut len,
            )
        };
        status == 0 && kind == libc::SOCK_DGRAM
    }

    fn send_descriptor(route: &UnixDatagram, fd: RawFd) -> io::Result<()> {
        let mut byte = [0u8; 1];
        let mut iov = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: byte.len(),
        };
        let mut control: ControlBuffer = [0; 8];
        let fd_len = std::mem::size_of::<libc::c_int>() as libc::c_uint;
        // SAFETY: the header, iovec and control buffer outlive the call; the
        // control buffer is aligned for `cmsghdr` and larger than
        // `CMSG_SPACE(sizeof(int))`, so the one header written fits.
        let sent = unsafe {
            let mut message: libc::msghdr = std::mem::zeroed();
            message.msg_iov = &raw mut iov;
            message.msg_iovlen = 1;
            message.msg_control = control.as_mut_ptr().cast();
            message.msg_controllen = libc::CMSG_SPACE(fd_len) as _;
            let header = libc::CMSG_FIRSTHDR(&raw const message);
            if header.is_null() {
                return Err(io::Error::other("no room for the descriptor header"));
            }
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(fd_len) as _;
            libc::CMSG_DATA(header)
                .cast::<libc::c_int>()
                .write_unaligned(fd);
            libc::sendmsg(route.as_raw_fd(), &raw const message, 0)
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// One message off the route: the stream the caller passed, if it passed
    /// exactly what a caller passes. Any other descriptor is closed.
    fn receive_connection(socket: &UnixDatagram) -> io::Result<Option<UnixStream>> {
        let mut byte = [0u8; 1];
        let mut iov = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: byte.len(),
        };
        let mut control: ControlBuffer = [0; 8];
        #[cfg(target_os = "linux")]
        let flags = libc::MSG_CMSG_CLOEXEC;
        #[cfg(not(target_os = "linux"))]
        let flags = 0;
        let mut received = Vec::new();
        // SAFETY: the header, iovec and control buffer outlive the call, and
        // every descriptor the kernel installed is taken into an `OwnedFd`
        // exactly once, so none is leaked or closed twice.
        unsafe {
            let mut message: libc::msghdr = std::mem::zeroed();
            message.msg_iov = &raw mut iov;
            message.msg_iovlen = 1;
            message.msg_control = control.as_mut_ptr().cast();
            message.msg_controllen = std::mem::size_of::<ControlBuffer>() as _;
            if libc::recvmsg(socket.as_raw_fd(), &raw mut message, flags) < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut header = libc::CMSG_FIRSTHDR(&raw const message);
            while !header.is_null() {
                if (*header).cmsg_level == libc::SOL_SOCKET
                    && (*header).cmsg_type == libc::SCM_RIGHTS
                {
                    let data = libc::CMSG_DATA(header).cast::<libc::c_int>();
                    let payload = (*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                    for index in 0..payload / std::mem::size_of::<libc::c_int>() {
                        received.push(OwnedFd::from_raw_fd(data.add(index).read_unaligned()));
                    }
                }
                header = libc::CMSG_NXTHDR(&raw const message, header);
            }
        }
        if received.len() != 1 {
            return Ok(None);
        }
        let fd = received.remove(0);
        #[cfg(not(target_os = "linux"))]
        {
            // SAFETY: `fd` is open and owned here.
            if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        if !descriptor_is_stream_socket(fd.as_raw_fd()) {
            return Ok(None);
        }
        Ok(Some(UnixStream::from(fd)))
    }

    fn descriptor_is_stream_socket(fd: RawFd) -> bool {
        let mut kind: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: as in `descriptor_is_datagram_socket`.
        let status = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&raw mut kind).cast(),
                &raw mut len,
            )
        };
        status == 0 && kind == libc::SOCK_STREAM
    }

    fn read_frame(reader: &mut impl Read, limit: u32) -> io::Result<Vec<u8>> {
        let mut header = [0u8; 4];
        reader.read_exact(&mut header)?;
        let declared = u32::from_be_bytes(header);
        if declared > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("frame of {declared} bytes is over the {limit}-byte bound"),
            ));
        }
        let mut body = vec![0u8; declared as usize];
        reader.read_exact(&mut body)?;
        Ok(body)
    }

    fn write_frame(writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
        let declared = u32::try_from(body.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame body too large"))?;
        writer.write_all(&declared.to_be_bytes())?;
        writer.write_all(body)?;
        writer.flush()
    }
}

use orbit_common::{DecisionRefusalCode, OrbitError};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::cell::RefCell;
use std::path::Path;

use super::SessionRecord;

#[cfg(unix)]
pub(super) use self::unix::HostRoute;
#[cfg(unix)]
pub use self::unix::{forward_host_routed_callback, recheck_run_binding_on_host_route};

/// The descriptor the host maps the route socket onto in a backend child.
///
/// Fixed, like [`super::PLUGIN_CALLBACK_FD`], so a descendant finds it without
/// being told. A backend that closes it loses only the host route: its digest
/// and submit callbacks are then answered by the child itself, which a
/// confined child cannot do.
pub(crate) const PLUGIN_HOST_ROUTE_FD: i32 = 4;

/// Decision callbacks run on the host, which owns channel and task state.
const DECISION_CALLBACK_TOOLS: [&str; 3] = [
    "orbit.decision.digest",
    "orbit.decision.submit",
    orbit_common::governance::decision::PLUGIN_RAISE_TOOL,
];

/// Largest request frame the host reads. A submission's raw message is
/// bounded at 256 KiB before JSON escaping.
const MAX_REQUEST_BYTES: u32 = 4 * 1024 * 1024;

/// Largest response frame a caller reads: a digest lists every open request.
const MAX_RESPONSE_BYTES: u32 = 64 * 1024 * 1024;

const SCHEMA_VERSION: u64 = 1;

/// The message a refusal carries when the frame names none a caller can read.
const UNREADABLE_ERROR_MESSAGE: &str = "the host route answered with an unreadable error";

/// The session a host-route call runs under.
#[derive(Clone)]
#[cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "non-unix builds have no host route, so no RoutedCallback is ever built"
    )
)]
struct RoutedCallback {
    record: SessionRecord,
}

thread_local! {
    /// The session a host-route call runs under, set only by the route's own
    /// server thread for the length of one call.
    static ROUTED_CALLBACK: RefCell<Option<RoutedCallback>> = const { RefCell::new(None) };
}

/// What a forwarded call came back with.
#[derive(Debug)]
pub enum HostRouteOutcome {
    /// The host dispatched the call and wrote its audit row.
    Answered(Result<Value, OrbitError>),
    /// The call never reached the host's dispatch: the route was unusable or
    /// the host refused the request first. The caller audits it.
    Unanswered(OrbitError),
}

impl From<PluginHostRouteReply> for HostRouteOutcome {
    fn from(reply: PluginHostRouteReply) -> Self {
        match reply {
            PluginHostRouteReply::AnsweredOk { output } => Self::Answered(Ok(output)),
            PluginHostRouteReply::AnsweredRefused { error } => Self::Answered(Err(error.into())),
            PluginHostRouteReply::Unanswered { error } => Self::Unanswered(error.into()),
        }
    }
}

/// A host error as the route carries it. The kinds a caller branches on keep
/// their variant, decision refusals their stable code; everything else keeps
/// its rendered message.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PluginHostRouteError {
    DecisionRefused {
        code: DecisionRefusalCode,
        message: String,
    },
    PolicyDenied {
        message: String,
    },
    CapabilityDenied {
        message: String,
    },
    InvalidInput {
        message: String,
    },
    Execution {
        message: String,
    },
}

impl From<&OrbitError> for PluginHostRouteError {
    fn from(error: &OrbitError) -> Self {
        match error {
            OrbitError::DecisionRefused { code, message } => Self::DecisionRefused {
                code: *code,
                message: message.clone(),
            },
            OrbitError::PolicyDenied(message) => Self::PolicyDenied {
                message: message.clone(),
            },
            OrbitError::CapabilityDenied(message) => Self::CapabilityDenied {
                message: message.clone(),
            },
            OrbitError::InvalidInput(message) => Self::InvalidInput {
                message: message.clone(),
            },
            OrbitError::Execution(message) => Self::Execution {
                message: message.clone(),
            },
            other => Self::Execution {
                message: other.to_string(),
            },
        }
    }
}

impl From<PluginHostRouteError> for OrbitError {
    fn from(error: PluginHostRouteError) -> Self {
        match error {
            PluginHostRouteError::DecisionRefused { code, message } => {
                Self::DecisionRefused { code, message }
            }
            PluginHostRouteError::PolicyDenied { message } => Self::PolicyDenied(message),
            PluginHostRouteError::CapabilityDenied { message } => Self::CapabilityDenied(message),
            PluginHostRouteError::InvalidInput { message } => Self::InvalidInput(message),
            PluginHostRouteError::Execution { message } => Self::Execution(message),
        }
    }
}

impl From<ErrorFrame> for PluginHostRouteError {
    fn from(frame: ErrorFrame) -> Self {
        let message = frame
            .message
            .unwrap_or_else(|| UNREADABLE_ERROR_MESSAGE.to_string());
        match (frame.kind, frame.code) {
            (Some(ErrorFrameKind::DecisionRefused), Some(code)) => {
                Self::DecisionRefused { code, message }
            }
            (Some(ErrorFrameKind::PolicyDenied), _) => Self::PolicyDenied { message },
            (Some(ErrorFrameKind::CapabilityDenied), _) => Self::CapabilityDenied { message },
            (Some(ErrorFrameKind::InvalidInput), _) => Self::InvalidInput { message },
            _ => Self::Execution { message },
        }
    }
}

/// The error kinds a frame may name; any other kind reads as an execution
/// failure, as an unrecognized kind always has.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ErrorFrameKind {
    DecisionRefused,
    PolicyDenied,
    CapabilityDenied,
    InvalidInput,
    #[serde(other)]
    Execution,
}

/// An error as a response frame spells it, read leniently: a field that is
/// missing or of another type is absent, so an old or foreign frame still
/// decodes to the same typed error it always did.
#[derive(Debug, Default, Deserialize)]
struct ErrorFrame {
    #[serde(default, deserialize_with = "lenient")]
    kind: Option<ErrorFrameKind>,
    #[serde(default, deserialize_with = "lenient")]
    code: Option<DecisionRefusalCode>,
    #[serde(default, deserialize_with = "lenient")]
    message: Option<String>,
}

/// A frame section that is a JSON object of the expected shape, else its
/// default: any other JSON value reads as an empty section.
#[derive(Debug, Default)]
struct Section<T>(T);

impl<'de, T: DeserializeOwned + Default> Deserialize<'de> for Section<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self(match Value::deserialize(deserializer)? {
            object @ Value::Object(_) => serde_json::from_value(object).unwrap_or_default(),
            _ => T::default(),
        }))
    }
}

/// A response frame as it arrives, before it is read as a reply.
#[derive(Debug, Default, Deserialize)]
struct ReplyFrame {
    #[serde(default, deserialize_with = "lenient")]
    answered: Option<bool>,
    #[serde(default, deserialize_with = "lenient")]
    ok: Option<bool>,
    #[serde(default)]
    output: Option<Value>,
    #[serde(default)]
    error: Section<ErrorFrame>,
}

/// One response frame of the v1 route: the host answered and the call
/// succeeded, the host answered and refused, or the call never reached the
/// host's dispatch. An answered refusal was dispatched and audited by the
/// host; an unanswered one was not, so the caller audits it.
#[derive(Debug)]
enum PluginHostRouteReply {
    AnsweredOk { output: Value },
    AnsweredRefused { error: PluginHostRouteError },
    Unanswered { error: PluginHostRouteError },
}

impl PluginHostRouteReply {
    /// The reply to a call the host dispatched.
    fn answered(result: Result<Value, OrbitError>) -> Self {
        match result {
            Ok(output) => Self::AnsweredOk { output },
            Err(error) => Self::AnsweredRefused {
                error: PluginHostRouteError::from(&error),
            },
        }
    }

    /// The reply to a call the host refused before it reached dispatch.
    fn unanswered(error: &OrbitError) -> Self {
        Self::Unanswered {
            error: PluginHostRouteError::from(error),
        }
    }

    /// The response frame body.
    fn encode(&self) -> Vec<u8> {
        let envelope = match self {
            Self::AnsweredOk { output } => ReplyEnvelope {
                schema_version: SCHEMA_VERSION,
                answered: true,
                ok: Some(true),
                output: Some(output),
                error: None,
            },
            Self::AnsweredRefused { error } => ReplyEnvelope {
                schema_version: SCHEMA_VERSION,
                answered: true,
                ok: Some(false),
                output: None,
                error: Some(error),
            },
            Self::Unanswered { error } => ReplyEnvelope {
                schema_version: SCHEMA_VERSION,
                answered: false,
                ok: None,
                output: None,
                error: Some(error),
            },
        };
        serde_json::to_vec(&envelope).unwrap_or_else(|error| {
            tracing::warn!(
                target: "orbit.tools.plugin",
                "the plugin host route could not encode a response: {error}"
            );
            Vec::new()
        })
    }

    /// Read one complete response frame body. Anything that is not JSON is an
    /// unanswered refusal; JSON of another shape decodes field by field with
    /// a missing `output` as null and an unreadable error as an execution
    /// failure, and only `answered: true` makes the reply an answer.
    fn decode(body: &[u8]) -> Self {
        let Ok(frame) = serde_json::from_slice::<Section<ReplyFrame>>(body) else {
            return Self::Unanswered {
                error: PluginHostRouteError::Execution {
                    message: "the plugin host route answered with something other than JSON"
                        .to_string(),
                },
            };
        };
        let ReplyFrame {
            answered,
            ok,
            output,
            error: Section(error),
        } = frame.0;
        let error = PluginHostRouteError::from(error);
        match (answered, ok) {
            (Some(true), Some(true)) => Self::AnsweredOk {
                output: output.unwrap_or(Value::Null),
            },
            (Some(true), _) => Self::AnsweredRefused { error },
            _ => Self::Unanswered { error },
        }
    }
}

/// The wire shape of a reply: `answered`, then `ok` with `output` or `error`
/// for an answered call, or `error` alone for an unanswered one.
#[derive(Serialize)]
struct ReplyEnvelope<'a> {
    schema_version: u64,
    answered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ok: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a PluginHostRouteError>,
}

/// Whether `tool` is a callback the host route may run on the host: a
/// decision callback.
pub fn is_host_routed_callback_tool(tool: &str) -> bool {
    DECISION_CALLBACK_TOOLS.contains(&tool)
}

/// Whether a child sends `tool` over the host route.
pub(super) fn routes_on_host(tool: &str) -> bool {
    is_host_routed_callback_tool(tool)
}

/// The session the current thread is answering a host-route call for.
pub(super) fn routed_callback_record() -> Option<SessionRecord> {
    ROUTED_CALLBACK.with(|routed| routed.borrow().as_ref().map(|routed| routed.record.clone()))
}

/// No other platform inherits descriptors, so no call is forwarded.
#[cfg(not(unix))]
pub fn forward_host_routed_callback(
    _env: &orbit_common::Env,
    _global_root: &Path,
    _tool: &str,
    _input: &Value,
) -> Option<HostRouteOutcome> {
    None
}

/// No other platform inherits descriptors, so the host route is unreachable.
#[cfg(not(unix))]
pub fn recheck_run_binding_on_host_route(
    _invocation_id: &str,
) -> orbit_types::workflow::RunBindingRecheckDecision {
    orbit_types::workflow::RunBindingRecheckDecision::refuse(
        orbit_types::workflow::RunBindingRecheckReason::Unreachable,
    )
}

/// A value of `T` when the JSON has that shape, else absent.
fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    Ok(serde_json::from_value(Value::deserialize(deserializer)?).ok())
}

fn parse_request(body: &[u8]) -> Result<(String, Value), OrbitError> {
    let request: Value = serde_json::from_slice(body).map_err(|error| {
        OrbitError::InvalidInput(format!("plugin host route request is not JSON: {error}"))
    })?;
    if request.get("schema_version").and_then(Value::as_u64) != Some(SCHEMA_VERSION) {
        return Err(OrbitError::InvalidInput(format!(
            "plugin host route request must carry schema_version {SCHEMA_VERSION}"
        )));
    }
    let tool = request
        .get("tool")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            OrbitError::InvalidInput("plugin host route request must name a `tool`".to_string())
        })?
        .to_string();
    let input = request
        .get("input")
        .filter(|input| input.is_object())
        .cloned()
        .ok_or_else(|| {
            OrbitError::InvalidInput(
                "plugin host route request `input` must be a JSON object".to_string(),
            )
        })?;
    Ok((tool, input))
}
