use super::{
    Destination, DestinationSession, DestinationSnapshot, Duration, Instant, LOCK_BUSY_ERROR_CODE,
    LineTooLong, ORBIT_ERROR_PREFIX, OrbitError, Ordering, OversizedContext, RecvTimeoutError,
    RemoteToolCode, SSH_FAILURE_EXIT, STDERR_SETTLE_GRACE, Value, WRITE_SETTLE_GRACE, json,
    known_version, mcp_advertised_tool_name, remote_tool_error, snapshot_from_discovery_content,
    unreachable,
};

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
pub(super) enum LostAnswer<'a> {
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

impl DestinationSession {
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

    /// Call the destination's private federated discovery path and return its
    /// envelope. The public v1 list intentionally filters Invalid workspaces.
    pub(in crate::federated::probe) fn discover_workspaces(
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

    pub(in crate::federated::probe) fn list_tool_definitions(
        &mut self,
    ) -> Result<Vec<Value>, OrbitError> {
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

    /// Deliver one routed tool call. A worker's call carries its key in the
    /// request's `_meta`, for the owner to claim; a destination that predates
    /// keys ignores it.
    ///
    /// Unlike every other request here this one can commit work on the
    /// destination, so a lost answer after the request is written is
    /// [`LostAnswer::OutcomeUnknown`] rather than an unreachable host.
    pub(in crate::federated::probe) fn call_tool(
        &mut self,
        name: &str,
        arguments: Value,
        call_key: Option<&str>,
    ) -> Result<Value, OrbitError> {
        // Before the request is written, so the reader cannot be holding the
        // probe ceiling when the (possibly large) result starts arriving.
        self.line_cap
            .store(self.tool_result_line_cap, Ordering::Release);
        // A worker's owner route carries the operation it resolved; the
        // destination's server takes the family call a client makes.
        let (family_name, arguments) = orbit_types::tool::tool_family_call(name, arguments);
        let mut params = json!({
            "name": mcp_advertised_tool_name(&family_name),
            "arguments": arguments,
        });
        if let Some(key) = call_key {
            params["_meta"] = json!({ "orbit": { "call_key": key } });
        }
        let response = self.request(
            "tools/call",
            params,
            LostAnswer::OutcomeUnknown { tool: name },
            false,
        )?;
        self.dispatched_content(&response, name)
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
            json!({
                "protocol": crate::INTERNAL_DRAIN_PROTOCOL, "name": name, "arguments": arguments
            }),
            LostAnswer::OutcomeUnknown { tool: name },
            false,
        )?;
        self.dispatched_content(&response, name)
    }

    /// A request whose loss tells the caller nothing was delivered.
    pub(in crate::federated::probe) fn request_probe(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Value, OrbitError> {
        self.request(method, params, LostAnswer::Unreachable, false)
    }

    pub(super) fn request(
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

    pub(super) fn notify(&mut self, method: &str) -> Result<(), OrbitError> {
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
        match self
            .child
            .wait_exit(STDERR_SETTLE_GRACE, Duration::from_millis(10))
        {
            Ok(Some(status)) => status.code(),
            Ok(None) | Err(_) => None,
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
