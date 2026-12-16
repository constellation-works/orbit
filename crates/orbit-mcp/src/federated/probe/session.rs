//! Bounded MCP session I/O, request deadlines, and lost-answer classification.

use orbit_common::process::OwnedChild;
use orbit_common::{LOCK_BUSY_ERROR_CODE, OrbitError, RemoteToolCode};
use orbit_types::tool::mcp_advertised_tool_name;
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStderr, ExitStatus};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

use super::contracts::DestinationSnapshot;
use super::diagnostics::{OversizedContext, known_version};
use super::discovery::{remote_tool_error, snapshot_from_discovery_content, unreachable};
use crate::federated::config::Destination;
use crate::remote::SshConnection;

/// Lines the probe reader may queue ahead of the consumer before it blocks.
const PROBE_LINE_QUEUE: usize = 64;

/// Longest line the reader accepts while the session is only probing: the
/// `initialize` answer, workspace discovery, and `tools/list`. Those replies are
/// small by construction (the whole advertised tool surface is a few hundred
/// KiB), so a destination that streams megabytes without a newline is not
/// answering, and buffering up to the tool-result ceiling first would let a
/// hostile host pin that much memory per probe.
const MAX_PROBE_LINE_BYTES: u64 = 4 * 1024 * 1024;

/// Longest line the reader accepts once a routed `tools/call` is in flight.
/// Tool results can legitimately be large, so delivery keeps the ceiling the
/// reader had before probes were tightened.
const MAX_TOOL_RESULT_LINE_BYTES: u64 = 64 * 1024 * 1024;

/// How long a write that outlived its budget gets to settle once the session
/// is killed. Killing the child closes the pipe, so the blocked write fails at
/// once; this only bounds a transport whose pipe some other process still
/// holds open.
const WRITE_SETTLE_GRACE: Duration = Duration::from_secs(1);

/// A dedicated readiness connection gets a short TERM grace before its
/// process group is killed and the SSH leader is reaped.
const OWNER_PROBE_TERM_GRACE: Duration = Duration::from_millis(100);

/// Ceiling on the `ping` a parked session must answer before it is reused.
/// A live remote server answers at once; the bound exists so a wedged one
/// costs the call seconds, not a whole probe budget, before it is replaced.
const REUSE_HEALTH_TIMEOUT: Duration = Duration::from_secs(10);

/// Bytes of the session's stderr kept for a failure message. The stream is
/// drained to its end so the destination never blocks on a full pipe, but
/// only this much of its end is held.
const STDERR_TAIL_BYTES: usize = 4096;

/// Lines of that tail a failure message quotes, and their total length.
const STDERR_TAIL_LINES: usize = 3;

const STDERR_TAIL_CHARS: usize = 400;

/// How long a session whose output ended waits for its stderr to close too.
/// ssh writes its reason and exits, so this only bounds a stream some other
/// process still holds open.
const STDERR_SETTLE_GRACE: Duration = Duration::from_millis(500);

/// The MCP protocol revision this client negotiates. Pinned to the revision
/// Orbit's own server answers with, so a probe fails loudly on a real protocol
/// change rather than silently degrading.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// ssh's exit status for its own failure — a refused or dropped connection,
/// an authentication failure — as opposed to the remote command's.
const SSH_FAILURE_EXIT: i32 = 255;

/// How a failed `orbit` command reports its error on stderr, as its last line.
const ORBIT_ERROR_PREFIX: &str = "error: ";

/// Upstream client and write provenance carried in `_meta.orbit` on `initialize`.
#[derive(Clone, Copy, Default)]
pub(super) struct HandshakeProvenance<'a> {
    pub(super) origin_session_id: Option<&'a str>,
    pub(super) origin_client_name: Option<&'a str>,
    pub(super) self_reported_actor: Option<&'a str>,
    pub(super) agent_session: Option<&'a orbit_types::tool::AgentSessionMetadata>,
    pub(super) write_surface: Option<orbit_types::task::TaskWriteSurface>,
    pub(super) write_caller: Option<&'a str>,
}

/// How to name a request whose answer never arrived, once its bytes are on
/// the wire.
///
/// Losing the answer is not the same fact for every request. The phases that
/// decide a route are read-only and repeatable, so silence there means the
/// host did not answer. An unreadable answer has the same uncertainty as a
/// missing one. A routed `tools/call` may already have run and
/// committed on the destination, and killing the SSH child does not undo it,
/// so silence there is genuine ambiguity: reporting it as a delivery miss
/// invites the retry that duplicates the write [ORB-11023].
#[derive(Clone, Copy)]
enum LostAnswer<'a> {
    Unreachable,
    OutcomeUnknown { tool: &'a str },
}

impl LostAnswer<'_> {
    fn classify(self, destination: &Destination, request_id: i64, reason: String) -> OrbitError {
        match self {
            Self::Unreachable => unreachable(destination, reason),
            Self::OutcomeUnknown { tool } => OrbitError::OutcomeUnknown {
                // The destination-facing request identity, which is what an
                // operator can correlate against that host's audit log.
                mcp_call_id: format!("{}/{tool}#{request_id}", destination.machine_id),
                message: format!("{reason}; the destination may have completed the call"),
            },
        }
    }
}

/// What a session's cleanup path may signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CleanupTarget {
    /// The child has already been reaped; send no signals and do not wait.
    NoneAlreadyReaped,
    /// Shared SSH (or test fixture): kill and reap only the direct child.
    DirectChildOnly,
    /// Dedicated owner readiness session (`process_group(0)`): terminate and
    /// drain the owned process group.
    OwnedProcessGroup,
}

enum SessionChildKind {
    Direct { child: Child, reaped: bool },
    Group(OwnedChild),
}

/// Child process ownership guard matching how the SSH transport spawned it.
struct SessionChild {
    machine_id: String,
    kind: SessionChildKind,
}

impl SessionChild {
    fn from_connection(child: Child, connection: SshConnection, machine_id: String) -> Self {
        let kind = match connection {
            SshConnection::Shared => SessionChildKind::Direct {
                child,
                reaped: false,
            },
            SshConnection::Dedicated => SessionChildKind::Group(OwnedChild::from_spawned(child)),
        };
        Self { machine_id, kind }
    }

    fn cleanup_target(&self) -> CleanupTarget {
        match &self.kind {
            SessionChildKind::Direct { reaped: true, .. } => CleanupTarget::NoneAlreadyReaped,
            SessionChildKind::Direct { reaped: false, .. } => CleanupTarget::DirectChildOnly,
            SessionChildKind::Group(owned) if owned.is_reaped() => CleanupTarget::NoneAlreadyReaped,
            SessionChildKind::Group(_) => CleanupTarget::OwnedProcessGroup,
        }
    }

    fn child_mut(&mut self) -> &mut Child {
        match &mut self.kind {
            SessionChildKind::Direct { child, .. } => child,
            SessionChildKind::Group(owned) => owned.child_mut(),
        }
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match &mut self.kind {
            SessionChildKind::Direct { child, reaped } => {
                let status = child.try_wait()?;
                if status.is_some() {
                    *reaped = true;
                }
                Ok(status)
            }
            SessionChildKind::Group(owned) => owned.try_wait(),
        }
    }

    fn kill_on_write_timeout(&mut self) {
        match self.cleanup_target() {
            CleanupTarget::NoneAlreadyReaped => {}
            CleanupTarget::DirectChildOnly => {
                if let SessionChildKind::Direct { child, .. } = &mut self.kind
                    && let Err(error) = child.kill()
                {
                    tracing::debug!(
                        machine_id = %self.machine_id,
                        %error,
                        "federated probe session was already gone"
                    );
                }
            }
            CleanupTarget::OwnedProcessGroup => self.close_group(),
        }
    }

    fn close_group(&mut self) {
        if let SessionChildKind::Group(owned) = &mut self.kind
            && let Err(error) =
                owned.terminate_with_signal(15, OWNER_PROBE_TERM_GRACE, Duration::from_millis(10))
        {
            tracing::debug!(%error, "could not wait for the readiness SSH session");
            owned.kill_and_reap();
        }
    }

    fn close(&mut self) {
        match self.cleanup_target() {
            CleanupTarget::NoneAlreadyReaped => {}
            CleanupTarget::DirectChildOnly => {
                if let SessionChildKind::Direct { child, reaped } = &mut self.kind {
                    if let Err(error) = child.kill() {
                        tracing::debug!(
                            machine_id = %self.machine_id,
                            %error,
                            "federated probe session was already gone"
                        );
                    }
                    // Reap it: an unwaited SSH child would linger as a zombie for
                    // the life of this long-running server process, once per
                    // destination per call.
                    let _ = child.wait();
                    *reaped = true;
                }
            }
            CleanupTarget::OwnedProcessGroup => self.close_group(),
        }
    }
}

impl Drop for SessionChild {
    fn drop(&mut self) {
        self.close();
    }
}

/// One MCP client session against a destination, bounded by one deadline at a
/// time.
///
/// The deadline is a budget for the request in flight, not for the session:
/// [`DestinationSession::restart_budget`] re-stamps it when a phase with its
/// own budget begins. It covers writing the request as well as reading the
/// answer.
pub(in crate::federated) struct DestinationSession {
    destination: Destination,
    child: SessionChild,
    /// `None` once a write failed or outlived its budget: the destination may
    /// hold a partial line, so nothing more can be framed after it.
    writer: Option<RequestWriter>,
    lines: Receiver<Result<String, LineTooLong>>,
    /// Ceiling the reader thread applies to the line it is assembling. Raised
    /// before a routed `tools/call` is written, so it is never lower than the
    /// phase in flight even while the reader is already blocked mid-line.
    line_cap: Arc<AtomicU64>,
    probe_line_cap: u64,
    tool_result_line_cap: u64,
    /// Whether the last request's answer arrived as one well-framed JSON-RPC
    /// response. Only then is nothing of it left on the wire, so the session
    /// may carry a later call.
    answered: bool,
    peer_version: Option<String>,
    deadline: Instant,
    /// These one-shot sessions own their SSH process group. The cap is
    /// shared by the route probe and the dispatched owner probe.
    owner_probe_deadline: Option<Instant>,
    next_id: i64,
    pub(super) worker_invocation: Option<orbit_types::tool::WorkerInvocation>,
    stderr: StderrTail,
}

impl DestinationSession {
    #[cfg(test)]
    pub(in crate::federated) fn start(
        destination: Destination,
        child: Child,
        timeout: Duration,
    ) -> Result<Self, OrbitError> {
        Self::start_for_connection(destination, child, timeout, SshConnection::Shared)
    }

    pub(in crate::federated) fn start_for_connection(
        destination: Destination,
        child: Child,
        timeout: Duration,
        connection: SshConnection,
    ) -> Result<Self, OrbitError> {
        Self::start_bounded(
            destination,
            child,
            timeout,
            MAX_PROBE_LINE_BYTES,
            MAX_TOOL_RESULT_LINE_BYTES,
            connection,
        )
    }

    #[cfg(feature = "test-support")]
    pub(super) fn start_with_test_line_cap(
        destination: Destination,
        child: Child,
        timeout: Duration,
        cap: u64,
        connection: SshConnection,
    ) -> Result<Self, OrbitError> {
        let cap = cap.clamp(1, MAX_PROBE_LINE_BYTES);
        Self::start_bounded(destination, child, timeout, cap, cap, connection)
    }

    fn start_bounded(
        destination: Destination,
        child: Child,
        timeout: Duration,
        probe_line_cap: u64,
        tool_result_line_cap: u64,
        connection: SshConnection,
    ) -> Result<Self, OrbitError> {
        // Own the child before anything can fail, so an early return tears it
        // down instead of leaking the process.
        let mut child =
            SessionChild::from_connection(child, connection, destination.machine_id.clone());
        let stdin = child
            .child_mut()
            .stdin
            .take()
            .ok_or_else(|| unreachable(&destination, "SSH session has no stdin".to_string()))?;
        let stdout =
            child.child_mut().stdout.take().ok_or_else(|| {
                unreachable(&destination, "SSH session has no stdout".to_string())
            })?;
        let stderr = StderrTail::spawn(child.child_mut().stderr.take());
        let writer = RequestWriter::spawn(stdin);
        // A reader thread is what makes the deadline real: a blocking read on
        // an unresponsive host cannot otherwise be abandoned, and the thread
        // ends on its own when the killed child closes the pipe. It is also
        // bounded in both directions: the queue applies backpressure instead
        // of buffering whatever the destination streams while the caller
        // waits, and a line longer than any MCP message ends the session
        // instead of growing a string until this process is killed.
        let (sender, lines) = sync_channel(PROBE_LINE_QUEUE);
        let line_cap = Arc::new(AtomicU64::new(probe_line_cap));
        let reader_cap = Arc::clone(&line_cap);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let event = match read_bounded_line(&mut reader, &reader_cap) {
                    Ok(BoundedLine::Line(line)) => Ok(line),
                    Ok(BoundedLine::TooLong {
                        limit,
                        observed_bytes_lower_bound,
                    }) => Err(LineTooLong {
                        limit,
                        observed_bytes_lower_bound,
                    }),
                    Ok(BoundedLine::Eof) | Err(_) => break,
                };
                let refused = event.is_err();
                if sender.send(event).is_err() || refused {
                    break;
                }
            }
        });
        Ok(Self {
            destination,
            child,
            writer: Some(writer),
            lines,
            line_cap,
            probe_line_cap,
            tool_result_line_cap,
            answered: false,
            peer_version: None,
            deadline: Instant::now() + timeout,
            owner_probe_deadline: None,
            next_id: 0,
            worker_invocation: None,
            stderr,
        })
    }

    /// Start a fresh budget for the next phase, discarding whatever the
    /// previous phases left of the old one.
    pub(super) fn restart_budget(&mut self, timeout: Duration) {
        let phase_deadline = Instant::now() + timeout;
        self.deadline = self
            .owner_probe_deadline
            .map_or(phase_deadline, |deadline| deadline.min(phase_deadline));
    }

    /// Bound a dedicated, process-group-owned SSH connection.
    pub(super) fn bound_owner_probe(&mut self, deadline: Instant) {
        self.owner_probe_deadline = Some(deadline);
        self.deadline = self.deadline.min(deadline);
    }

    /// Prepare an idle pooled session for the next call: a fresh probe
    /// budget, and the probe line ceiling the last `tools/call` raised.
    pub(super) fn rearm_for_reuse(&mut self, probe_timeout: Duration) {
        self.line_cap.store(self.probe_line_cap, Ordering::Release);
        self.restart_budget(probe_timeout);
    }

    /// Whether this session may be parked for a later call: its framing is
    /// intact (every write completed, the last request was answered, and
    /// nothing the destination sent is still unread) and its process still
    /// runs. Any unread line means the stream no longer lines up with the
    /// next request, so the session is discarded instead.
    pub(super) fn reusable(&mut self) -> bool {
        self.writer.is_some() && self.answered && !self.has_exited() && !self.has_pending_line()
    }

    /// Whether a parked session is fit to carry the next call. Liveness
    /// alone is not enough — a process can be alive yet desynchronised or
    /// wedged — so this also requires an empty inbound queue and an exact
    /// answer to a bounded MCP `ping`. `ping` is read-only, so failing it
    /// costs nothing dispatched: the caller discards the session and opens
    /// a fresh one.
    pub(super) fn health_check_for_reuse(&mut self, probe_timeout: Duration) -> bool {
        if self.writer.is_none() || self.has_exited() || self.has_pending_line() {
            return false;
        }
        self.line_cap.store(self.probe_line_cap, Ordering::Release);
        self.restart_budget(probe_timeout.min(REUSE_HEALTH_TIMEOUT));
        match self.request("ping", json!({}), LostAnswer::Unreachable, true) {
            Ok(_) => !self.has_pending_line(),
            Err(error) => {
                tracing::debug!(
                    machine_id = %self.destination.machine_id,
                    %error,
                    "parked federated session failed its reuse health check"
                );
                false
            }
        }
    }

    /// Whether the destination has sent a line nobody is awaiting, or its
    /// stream has ended. Consumes one queued line when there is one; a
    /// session this reports on is discarded either way.
    fn has_pending_line(&self) -> bool {
        !matches!(self.lines.try_recv(), Err(TryRecvError::Empty))
    }

    /// Whether the session's process has ended. Never waits.
    pub(super) fn has_exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    #[cfg(test)]
    pub(in crate::federated) fn handshake(&mut self) -> Result<(), OrbitError> {
        self.handshake_with_worker(None)
    }

    #[cfg(test)]
    pub(super) fn handshake_with_worker(
        &mut self,
        binding: Option<&orbit_types::tool::WorkerInvocation>,
    ) -> Result<(), OrbitError> {
        self.handshake_with_provenance(binding, HandshakeProvenance::default())
    }

    pub(super) fn handshake_with_provenance(
        &mut self,
        binding: Option<&orbit_types::tool::WorkerInvocation>,
        provenance: HandshakeProvenance<'_>,
    ) -> Result<(), OrbitError> {
        if let Some(binding) = binding {
            binding.validate()?;
        }
        self.worker_invocation = binding.cloned();
        let mut orbit_meta = serde_json::Map::new();
        orbit_meta.insert("worker_invocation".to_string(), json!(binding));
        if let Some(session_id) = provenance
            .origin_session_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            orbit_meta.insert("origin_session_id".to_string(), json!(session_id));
        }
        if let Some(actor) = provenance
            .self_reported_actor
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            orbit_meta.insert("actor".to_string(), json!(actor));
        }
        if let Some(agent) = provenance.agent_session {
            for (key, value) in [
                ("formation_room", &agent.formation_room),
                ("seat", &agent.seat),
                ("provider", &agent.provider),
                ("model", &agent.model),
            ] {
                if let Some(value) = value {
                    orbit_meta.insert(key.into(), json!(value));
                }
            }
        }
        if let Some(surface) = provenance.write_surface {
            orbit_meta.insert("write_surface".to_string(), json!(surface));
        }
        if let Some(caller) = provenance
            .write_caller
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            orbit_meta.insert("write_caller".to_string(), json!(caller));
        }
        let client_name = provenance
            .origin_client_name
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("orbit-federated-mux");
        let response = self.request_probe(
            "initialize",
            json!({
                "_meta": {"orbit": Value::Object(orbit_meta)},
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": client_name,
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
        )?;
        let negotiated = response["result"]["protocolVersion"].as_str();
        if negotiated != Some(PROTOCOL_VERSION) {
            return Err(unreachable(
                &self.destination,
                format!("destination negotiated MCP protocol {negotiated:?}"),
            ));
        }
        self.peer_version = known_version(response["result"]["serverInfo"]["version"].as_str());
        self.notify("notifications/initialized")
    }

    /// Call the destination's private federated discovery path and return its
    /// envelope. The public v1 list intentionally filters Invalid workspaces.
    pub(super) fn discover_workspaces(
        &mut self,
        arguments: Value,
    ) -> Result<DestinationSnapshot, OrbitError> {
        let response = self.request_probe(
            "tools/call",
            json!({
                "name": crate::FEDERATED_DESTINATION_WORKSPACE_LIST_TOOL,
                "arguments": arguments,
            }),
        )?;
        let result = &response["result"];
        let content = &result["structuredContent"];
        if result["isError"].as_bool().unwrap_or(false) {
            // The destination's named code survives: wrapping it in a fresh
            // message here would leave the caller matching on prose.
            return Err(remote_tool_error(&self.destination, content));
        }
        let snapshot = snapshot_from_discovery_content(&self.destination, content)?;
        if let Some(version) = known_version(snapshot.host.binary_version.as_deref()) {
            self.peer_version = Some(version);
        }
        Ok(snapshot)
    }

    pub(super) fn list_tool_definitions(&mut self) -> Result<Vec<Value>, OrbitError> {
        let response = self.request_probe("tools/list", json!({}))?;
        response["result"]["tools"]
            .as_array()
            .cloned()
            .ok_or_else(|| {
                unreachable(
                    &self.destination,
                    "tools/list answer carried no tools array".to_string(),
                )
            })
    }

    /// Deliver one routed tool call.
    ///
    /// Unlike every other request here this one can commit work on the
    /// destination, so a lost answer after the request is written is
    /// [`LostAnswer::OutcomeUnknown`] rather than an unreachable host.
    pub(super) fn call_tool(&mut self, name: &str, arguments: Value) -> Result<Value, OrbitError> {
        // Before the request is written, so the reader cannot be holding the
        // probe ceiling when the (possibly large) result starts arriving.
        self.line_cap
            .store(self.tool_result_line_cap, Ordering::Release);
        // A worker's owner route carries the operation it resolved; the
        // destination's server takes the family call a client makes.
        let (family_name, arguments) = orbit_types::tool::tool_family_call(name, arguments);
        let response = self.request(
            "tools/call",
            json!({
                "name": mcp_advertised_tool_name(&family_name),
                "arguments": arguments,
            }),
            LostAnswer::OutcomeUnknown { tool: name },
            false,
        )?;
        self.dispatched_content(&response, name)
    }

    /// The `structuredContent` of a dispatched call's answer.
    ///
    /// Orbit's server sets it on every result, so an answer without it is
    /// malformed. The destination may still have committed the call, so it is
    /// an unknown outcome rather than a success with no data.
    fn dispatched_content(&self, response: &Value, tool: &str) -> Result<Value, OrbitError> {
        let result = &response["result"];
        let content = &result["structuredContent"];
        if result.is_object() && result["isError"].as_bool().unwrap_or(false) {
            // Named destination codes such as `capability_refused` must survive
            // as `RemoteTool`, not be wrapped into `execution_failed`.
            return Err(remote_tool_error(&self.destination, content));
        }
        if !result.is_object() || content.is_null() {
            return Err(LostAnswer::OutcomeUnknown { tool }.classify(
                &self.destination,
                self.next_id,
                "answered with a result lacking structuredContent".to_string(),
            ));
        }
        Ok(content.clone())
    }

    /// Deliver without a public tool schema. The original arguments, including
    /// the durable admission request ID, are forwarded unchanged.
    pub(in crate::federated) fn call_internal_drain(
        &mut self,
        name: &str,
        arguments: Value,
    ) -> Result<Value, OrbitError> {
        self.line_cap
            .store(self.tool_result_line_cap, Ordering::Release);
        let response = self.request(
            crate::internal_drain::CALL_METHOD,
            json!({"protocol": crate::INTERNAL_DRAIN_PROTOCOL, "name": name, "arguments": arguments}),
            LostAnswer::OutcomeUnknown { tool: name },
            false,
        )?;
        self.dispatched_content(&response, name)
    }

    /// A request whose loss tells the caller nothing was delivered.
    pub(super) fn request_probe(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Value, OrbitError> {
        self.request(method, params, LostAnswer::Unreachable, false)
    }

    fn request(
        &mut self,
        method: &str,
        params: Value,
        lost: LostAnswer<'_>,
        reject_unexpected_response_id: bool,
    ) -> Result<Value, OrbitError> {
        let context = OversizedContext::pending(
            method,
            &params,
            matches!(lost, LostAnswer::OutcomeUnknown { .. }),
        );
        self.answered = false;
        self.next_id += 1;
        let id = self.next_id;
        self.send(
            method,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            }),
            |destination, reason| lost.classify(destination, id, reason),
        )?;
        self.await_response(method, id, lost, context, reject_unexpected_response_id)
    }

    fn notify(&mut self, method: &str) -> Result<(), OrbitError> {
        self.send(
            method,
            &json!({ "jsonrpc": "2.0", "method": method }),
            unreachable,
        )
    }

    /// Write one message line within the current deadline.
    ///
    /// A failed write is pre-dispatch by construction: the destination never
    /// saw a whole request, so it stays an unreachable host even for a
    /// delivery. A write still blocked at the deadline — a destination that
    /// stopped reading, or a stalled transport — kills the session so the
    /// write can end, and `landed` names the loss only if the whole line may
    /// have reached the destination before that.
    fn send(
        &mut self,
        method: &str,
        message: &Value,
        landed: impl FnOnce(&Destination, String) -> OrbitError,
    ) -> Result<(), OrbitError> {
        let mut line = serde_json::to_vec(message).map_err(|error| {
            OrbitError::Execution(format!("serialize federated probe request: {error}"))
        })?;
        line.push(b'\n');
        if Instant::now() >= self.deadline {
            return Err(unreachable(
                &self.destination,
                format!("budget spent before '{method}' was written"),
            ));
        }
        let writer = self.writer.take().ok_or_else(|| {
            unreachable(
                &self.destination,
                "session closed after an earlier write failed".to_string(),
            )
        })?;
        if writer.outbox.send(line).is_err() {
            return Err(self.ended_unanswered("write failed: session input closed".to_string()));
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        match writer.acks.recv_timeout(remaining) {
            Ok(Ok(())) => {
                self.writer = Some(writer);
                Ok(())
            }
            Ok(Err(error)) => Err(self.ended_unanswered(format!("write failed: {error}"))),
            Err(RecvTimeoutError::Disconnected) => {
                Err(self.ended_unanswered("write failed: session input closed".to_string()))
            }
            Err(RecvTimeoutError::Timeout) => {
                // Killing the child closes its end of the pipe, which is the
                // only way to end a write the destination is not draining.
                self.child.kill_on_write_timeout();
                let reason = format!("timed out writing '{method}'");
                match writer.acks.recv_timeout(WRITE_SETTLE_GRACE) {
                    // The line never fully left, so nothing ran.
                    Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => {
                        Err(unreachable(&self.destination, reason))
                    }
                    // Finished at the deadline, or unconfirmed either way.
                    Ok(Ok(())) | Err(RecvTimeoutError::Timeout) => {
                        Err(landed(&self.destination, reason))
                    }
                }
            }
        }
    }

    /// Read until a response with this id arrives or the deadline passes.
    /// Peer requests have their own ID namespace and must be answered before
    /// correlating responses, including when their ID equals ours.
    fn await_response(
        &mut self,
        method: &str,
        id: i64,
        lost: LostAnswer<'_>,
        context: OversizedContext,
        reject_unexpected_response_id: bool,
    ) -> Result<Value, OrbitError> {
        loop {
            // Checked before every read: a zero-length wait still returns a
            // line that is already queued, so a destination streaming
            // unrelated messages would otherwise outlast any deadline.
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            let received = if remaining.is_zero() {
                Err(RecvTimeoutError::Timeout)
            } else {
                self.lines.recv_timeout(remaining)
            };
            let line = match received {
                Ok(Ok(line)) => line,
                Ok(Err(LineTooLong {
                    limit,
                    observed_bytes_lower_bound,
                })) => {
                    return Err(lost.classify(
                        &self.destination,
                        id,
                        context.refusal(
                            &self.destination,
                            self.peer_version.as_deref(),
                            id,
                            limit,
                            observed_bytes_lower_bound,
                        ),
                    ));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(lost.classify(
                        &self.destination,
                        id,
                        format!("timed out waiting for '{method}'"),
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let reason = format!("session ended before answering '{method}'");
                    return Err(match lost {
                        LostAnswer::Unreachable => self.ended_unanswered(reason),
                        LostAnswer::OutcomeUnknown { .. } => {
                            let reason = self.ended(reason);
                            lost.classify(&self.destination, id, reason)
                        }
                    });
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            let message: Value = match serde_json::from_str(line.trim()) {
                Ok(message) => message,
                Err(error) => {
                    return Err(lost.classify(
                        &self.destination,
                        id,
                        format!("emitted invalid JSON while awaiting '{method}': {error}"),
                    ));
                }
            };
            if let Some(peer_method) = message.get("method") {
                // Notifications do not require a reply. Preserve JSON-RPC
                // request IDs verbatim; none belongs to our counter.
                if let Some(peer_id) = message
                    .get("id")
                    .filter(|id| id.is_string() || id.is_number() || id.is_null())
                {
                    self.answer_peer(peer_id, peer_method).map_err(|error| {
                        // The outgoing call is already dispatched. A failed
                        // peer reply cannot reclassify it as a delivery miss.
                        lost.classify(
                            &self.destination,
                            id,
                            format!("could not answer peer while awaiting '{method}': {error}"),
                        )
                    })?;
                }
                continue;
            }
            if reject_unexpected_response_id
                && let Some(response_id) = message.get("id")
                && response_id.as_i64() != Some(id)
            {
                return Err(lost.classify(
                    &self.destination,
                    id,
                    format!("emitted a response with an unexpected id while awaiting '{method}'"),
                ));
            }
            if message.get("id").and_then(Value::as_i64) == Some(id) {
                if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
                    || message.get("result").is_some() == message.get("error").is_some()
                {
                    return Err(lost.classify(
                        &self.destination,
                        id,
                        format!("emitted an invalid JSON-RPC response while awaiting '{method}'"),
                    ));
                }
                self.answered = true;
                if let Some(error) = message.get("error") {
                    // Preserve the JSON-RPC error's structured code and
                    // message; the formatted text is only diagnostic detail.
                    return Err(OrbitError::json_rpc_refusal(
                        &self.destination.machine_id,
                        method,
                        error,
                    ));
                }
                return Ok(message);
            }
        }
    }

    /// `reason` for a session that ended, with the tail of its stderr when it
    /// left one: ssh's own diagnostic, such as an unresolvable hostname.
    fn ended(&mut self, reason: String) -> String {
        match self.stderr.settled() {
            "" => reason,
            tail => format!("{reason}; ssh stderr: {tail}"),
        }
    }

    /// The failure of a session that ended before a request with no effect
    /// was answered — nothing on the destination ran.
    ///
    /// It is an unreachable host, unless Orbit on that host exited on its
    /// own locked store: ssh carried the remote command's exit (not its own
    /// 255), and the remote `orbit`'s final error — the last stderr line,
    /// which `orbit` writes as `error: <error>` when a command fails — is a
    /// lock-wait failure ([`orbit_common::is_lock_busy_message`]). That is
    /// how a busy owner fails a fresh session. Warnings `orbit` traced
    /// earlier on the stream, and ssh's own diagnostics, are not read. That
    /// host was reached and decided nothing, so the failure is typed as the
    /// destination's `lock_busy` answer. A caller may retry it briefly, and a
    /// follower drain does not hold the busy owner against the executing
    /// host as it would an owner it cannot reach.
    fn ended_unanswered(&mut self, reason: String) -> OrbitError {
        let exit = self.exit_code();
        let busy = exit.is_some_and(|code| code != SSH_FAILURE_EXIT)
            && self
                .stderr
                .last_line()
                .strip_prefix(ORBIT_ERROR_PREFIX)
                .is_some_and(orbit_common::is_lock_busy_message);
        let reason = self.ended(reason);
        if !busy {
            return unreachable(&self.destination, reason);
        }
        OrbitError::RemoteTool {
            code: RemoteToolCode::LockBusy,
            message: format!("{}: {reason}", self.destination.machine_id),
            payload: json!({ "code": LOCK_BUSY_ERROR_CODE, "message": reason }),
        }
    }

    /// The session process's exit code once it has ended, waiting briefly;
    /// `None` while it still runs or when a signal ended it.
    fn exit_code(&mut self) -> Option<i32> {
        let deadline = Instant::now() + STDERR_SETTLE_GRACE;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return status.code(),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) | Err(_) => return None,
            }
        }
    }

    /// This client advertises no optional capabilities. Ping is required;
    /// other peer methods are explicitly refused. Sending uses the current
    /// absolute deadline, so servicing requests never renews the call budget.
    fn answer_peer(&mut self, id: &Value, method: &Value) -> Result<(), OrbitError> {
        let response = match method.as_str() {
            Some("ping") => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
            Some(_) => json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": "Method not found"},
            }),
            None => json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32600, "message": "Invalid request"},
            }),
        };
        self.send("peer response", &response, unreachable)
    }
}

impl Drop for DestinationSession {
    fn drop(&mut self) {
        self.child.close();
    }
}

/// The reader refused a line that outgrew the cap of the phase in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LineTooLong {
    limit: u64,
    observed_bytes_lower_bound: u64,
}

/// What one bounded read produced.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum BoundedLine {
    /// One line, including its trailing newline when the stream had one.
    Line(String),
    /// The line exceeded the cap before its newline arrived.
    TooLong {
        limit: u64,
        observed_bytes_lower_bound: u64,
    },
    /// The stream ended with nothing pending.
    Eof,
}

/// The end of the session's stderr, drained by a thread so the destination
/// never blocks writing it, and read only once the session has ended.
struct StderrTail {
    /// The kept bytes, delivered once the stream closes.
    pending: Option<Receiver<Vec<u8>>>,
    tail: String,
    /// The stream's last non-empty line, whole.
    last_line: String,
}

impl StderrTail {
    fn spawn(stderr: Option<ChildStderr>) -> Self {
        let Some(mut stderr) = stderr else {
            return Self {
                pending: None,
                tail: String::new(),
                last_line: String::new(),
            };
        };
        let (sender, pending) = sync_channel(1);
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let mut chunk = [0_u8; 1024];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        kept.extend_from_slice(&chunk[..read]);
                        let excess = kept.len().saturating_sub(STDERR_TAIL_BYTES);
                        kept.drain(..excess);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = sender.send(kept);
        });
        Self {
            pending: Some(pending),
            tail: String::new(),
            last_line: String::new(),
        }
    }

    /// The last lines the stream carried, waiting briefly for it to close;
    /// empty when there were none or it stayed open. Control characters are
    /// dropped, because the text came from another host and ends up on a
    /// terminal.
    fn settled(&mut self) -> &str {
        if let Some(pending) = self.pending.take()
            && let Ok(bytes) = pending.recv_timeout(STDERR_SETTLE_GRACE)
        {
            self.tail = quote_tail(&bytes);
            self.last_line = stderr_lines(&bytes).pop().unwrap_or_default();
        }
        &self.tail
    }

    /// The stream's last non-empty line, control characters dropped; empty
    /// when it carried none or stayed open.
    fn last_line(&mut self) -> &str {
        self.settled();
        &self.last_line
    }
}

/// The session's stdin, owned by a thread so a write the destination never
/// drains cannot hold the caller past its deadline.
///
/// Each line is acknowledged once fully written and flushed; the thread ends
/// after the first failed write or when the session drops its sender, and a
/// write blocked on a killed child fails as soon as the pipe closes.
struct RequestWriter {
    outbox: SyncSender<Vec<u8>>,
    acks: Receiver<std::io::Result<()>>,
}

impl RequestWriter {
    fn spawn(mut stdin: std::process::ChildStdin) -> Self {
        let (outbox, pending) = sync_channel::<Vec<u8>>(1);
        let (acknowledge, acks) = sync_channel(1);
        std::thread::spawn(move || {
            for line in pending {
                let written = stdin.write_all(&line).and_then(|()| stdin.flush());
                let failed = written.is_err();
                if acknowledge.send(written).is_err() || failed {
                    break;
                }
            }
        });
        Self { outbox, acks }
    }
}

/// Read one line without ever holding more than the current cap.
///
/// The cap is re-read on every buffer refill rather than fixed per line, so a
/// phase change that raises it takes effect for a line the reader is already
/// blocked on. Invalid UTF-8 is an error, as it was for `read_line`.
pub(super) fn read_bounded_line(
    reader: &mut impl BufRead,
    cap: &AtomicU64,
) -> std::io::Result<BoundedLine> {
    let mut line: Vec<u8> = Vec::new();
    loop {
        let limit = cap.load(Ordering::Acquire);
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if chunk.is_empty() {
            if line.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            break;
        }
        let (take, complete) = match chunk.iter().position(|byte| *byte == b'\n') {
            Some(newline) => (newline + 1, true),
            None => (chunk.len(), false),
        };
        if (line.len() + take) as u64 > limit {
            // Count only the current line bytes already visible in the fixed-size
            // read buffer. Never consume/drain further to find its end.
            return Ok(BoundedLine::TooLong {
                limit,
                observed_bytes_lower_bound: line.len() as u64 + take as u64,
            });
        }
        line.extend_from_slice(&chunk[..take]);
        reader.consume(take);
        if complete {
            break;
        }
    }
    String::from_utf8(line)
        .map(BoundedLine::Line)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

/// A stderr stream's non-empty lines, trimmed and with control characters
/// dropped, because the text came from another host and ends up on a
/// terminal.
fn stderr_lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(|line| {
            line.chars()
                .filter(|character| !character.is_control())
                .collect::<String>()
                .trim()
                .to_string()
        })
        .filter(|line| !line.is_empty())
        .collect()
}

fn quote_tail(bytes: &[u8]) -> String {
    let lines = stderr_lines(bytes);
    let quoted = lines[lines.len().saturating_sub(STDERR_TAIL_LINES)..].join(" | ");
    let skip = quoted.chars().count().saturating_sub(STDERR_TAIL_CHARS);
    quoted.chars().skip(skip).collect()
}
