use super::rpc::LostAnswer;
use super::{
    Arc, AtomicU64, BoundedLine, BufReader, Child, Destination, Duration, Instant, LineTooLong,
    MAX_PROBE_LINE_BYTES, MAX_TOOL_RESULT_LINE_BYTES, OrbitError, Ordering, PROBE_LINE_QUEUE,
    PROTOCOL_VERSION, REUSE_HEALTH_TIMEOUT, Receiver, RequestWriter, SessionChild, SshConnection,
    StderrTail, TryRecvError, Value, json, known_version, read_bounded_line, sync_channel,
    unreachable,
};

/// Upstream client and write provenance carried in `_meta.orbit` on `initialize`.
#[derive(Clone, Copy, Default)]
pub(in crate::federated::probe) struct HandshakeProvenance<'a> {
    pub(in crate::federated::probe) origin_session_id: Option<&'a str>,
    pub(in crate::federated::probe) origin_client_name: Option<&'a str>,
    pub(in crate::federated::probe) self_reported_actor: Option<&'a str>,
    pub(in crate::federated::probe) agent_session:
        Option<&'a orbit_types::tool::AgentSessionMetadata>,
    pub(in crate::federated::probe) write_surface: Option<orbit_types::task::TaskWriteSurface>,
    pub(in crate::federated::probe) write_caller: Option<&'a str>,
}

/// One MCP client session against a destination, bounded by one deadline at a
/// time.
///
/// The deadline is a budget for the request in flight, not for the session:
/// [`DestinationSession::restart_budget`] re-stamps it when a phase with its
/// own budget begins. It covers writing the request as well as reading the
/// answer.
pub(in crate::federated) struct DestinationSession {
    pub(super) destination: Destination,
    pub(super) child: SessionChild,
    /// `None` once a write failed or outlived its budget: the destination may
    /// hold a partial line, so nothing more can be framed after it.
    pub(super) writer: Option<RequestWriter>,
    pub(super) lines: Receiver<Result<String, LineTooLong>>,
    /// Ceiling the reader thread applies to the line it is assembling. Raised
    /// before a routed `tools/call` is written, so it is never lower than the
    /// phase in flight even while the reader is already blocked mid-line.
    pub(super) line_cap: Arc<AtomicU64>,
    pub(super) probe_line_cap: u64,
    pub(super) tool_result_line_cap: u64,
    /// Whether the last request's answer arrived as one well-framed JSON-RPC
    /// response. Only then is nothing of it left on the wire, so the session
    /// may carry a later call.
    pub(super) answered: bool,
    pub(super) peer_version: Option<String>,
    pub(super) deadline: Instant,
    /// These one-shot sessions own their SSH process group. The cap is
    /// shared by the route probe and the dispatched owner probe.
    pub(super) owner_probe_deadline: Option<Instant>,
    pub(super) next_id: i64,
    pub(in crate::federated::probe) worker_invocation: Option<orbit_types::tool::WorkerInvocation>,
    pub(super) stderr: StderrTail,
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
    pub(in crate::federated::probe) fn start_with_test_line_cap(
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

    /// Whether the destination has sent a line nobody is awaiting, or its
    /// stream has ended. Consumes one queued line when there is one; a
    /// session this reports on is discarded either way.
    fn has_pending_line(&self) -> bool {
        !matches!(self.lines.try_recv(), Err(TryRecvError::Empty))
    }

    /// Start a fresh budget for the next phase, discarding whatever the
    /// previous phases left of the old one.
    pub(in crate::federated::probe) fn restart_budget(&mut self, timeout: Duration) {
        let phase_deadline = Instant::now() + timeout;
        self.deadline = self
            .owner_probe_deadline
            .map_or(phase_deadline, |deadline| deadline.min(phase_deadline));
    }

    /// Bound a dedicated, process-group-owned SSH connection.
    pub(in crate::federated::probe) fn bound_owner_probe(&mut self, deadline: Instant) {
        self.owner_probe_deadline = Some(deadline);
        self.deadline = self.deadline.min(deadline);
    }

    /// Prepare an idle pooled session for the next call: a fresh probe
    /// budget, and the probe line ceiling the last `tools/call` raised.
    pub(in crate::federated::probe) fn rearm_for_reuse(&mut self, probe_timeout: Duration) {
        self.line_cap.store(self.probe_line_cap, Ordering::Release);
        self.restart_budget(probe_timeout);
    }

    /// Whether this session may be parked for a later call: its framing is
    /// intact (every write completed, the last request was answered, and
    /// nothing the destination sent is still unread) and its process still
    /// runs. Any unread line means the stream no longer lines up with the
    /// next request, so the session is discarded instead.
    pub(in crate::federated::probe) fn reusable(&mut self) -> bool {
        self.writer.is_some() && self.answered && !self.has_exited() && !self.has_pending_line()
    }

    /// Whether a parked session is fit to carry the next call. Liveness
    /// alone is not enough — a process can be alive yet desynchronised or
    /// wedged — so this also requires an empty inbound queue and an exact
    /// answer to a bounded MCP `ping`. `ping` is read-only, so failing it
    /// costs nothing dispatched: the caller discards the session and opens
    /// a fresh one.
    pub(in crate::federated::probe) fn health_check_for_reuse(
        &mut self,
        probe_timeout: Duration,
    ) -> bool {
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

    /// Whether the session's process has ended. Never waits.
    pub(in crate::federated::probe) fn has_exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    #[cfg(test)]
    pub(in crate::federated) fn handshake(&mut self) -> Result<(), OrbitError> {
        self.handshake_with_worker(None)
    }

    #[cfg(test)]
    pub(in crate::federated::probe) fn handshake_with_worker(
        &mut self,
        binding: Option<&orbit_types::tool::WorkerInvocation>,
    ) -> Result<(), OrbitError> {
        self.handshake_with_provenance(binding, HandshakeProvenance::default())
    }

    pub(in crate::federated::probe) fn handshake_with_provenance(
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
}

impl Drop for DestinationSession {
    fn drop(&mut self) {
        self.child.close();
    }
}
