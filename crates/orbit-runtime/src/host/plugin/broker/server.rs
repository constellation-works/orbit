//! What Orbit does with the connections `cw_sandbox::broker` hands it
//! (design §4.3–§4.4).
//!
//! The crate owns the listener, kernel peer authentication, framing, the
//! admission bounds and teardown. [`RunHandler`] turns one authenticated
//! request body into a call on the run's [`BrokerDispatch`] and the answer
//! into a response body, and logs the connections that were closed without
//! one. A peer that is not accepted gets no reply, so nothing reveals whether
//! the socket belongs to a live run.

use cw_sandbox::broker::{Closed, Handler, Limits, Refusal, Request};
use orbit_common::OrbitError;
use serde_json::Value;
use std::io;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::protocol::{
    BUSY, INVALID_REQUEST, MAX_REQUEST_BYTES, REQUEST_TOO_LARGE, call_error_response,
    error_response, output_response, parse_request,
};
use super::{BrokerDispatch, BrokerRequest, RequestKind};

/// Answers one run's requests through its [`BrokerDispatch`].
pub(super) struct RunHandler {
    dispatch: Arc<dyn BrokerDispatch>,
    run_id: String,
}

impl RunHandler {
    pub(super) fn new(dispatch: Arc<dyn BrokerDispatch>, run_id: &str) -> Self {
        Self {
            dispatch,
            run_id: run_id.to_string(),
        }
    }

    fn dispatch(
        &self,
        kind: RequestKind,
        request: BrokerRequest,
        peer_pid: u32,
        cancelled: Arc<AtomicBool>,
    ) -> (Result<Value, OrbitError>, Option<String>) {
        match kind {
            RequestKind::Call => self
                .dispatch
                .call_with_action_key(request, peer_pid, cancelled),
            RequestKind::PipelineWaitCheck => {
                (self.dispatch.pipeline_wait_check(request, peer_pid), None)
            }
            RequestKind::InvocationReport => {
                (self.dispatch.invocation_report(request, peer_pid), None)
            }
            RequestKind::CallState => (self.dispatch.call_state(request, peer_pid), None),
        }
    }

    fn log_refusal(&self, peer_pid: Option<u32>, reason: &str) {
        tracing::warn!(
            target: "orbit.plugin_broker",
            run_id = %self.run_id,
            peer_pid,
            reason,
            "plugin broker refused a connection"
        );
    }
}

impl Handler for RunHandler {
    fn call(&self, request: Request) -> Vec<u8> {
        let Request {
            body,
            peer_pid,
            cancelled,
            ..
        } = request;
        match parse_request(&body) {
            Ok((kind, request)) => match self.dispatch(kind, request, peer_pid, cancelled) {
                (Ok(output), _) => output_response(output),
                (Err(error), action_key) => call_error_response(&error, action_key.as_deref()),
            },
            Err(message) => error_response(INVALID_REQUEST, &message, false),
        }
    }

    fn refusal(&self, refusal: Refusal) -> Vec<u8> {
        match refusal {
            Refusal::Busy { in_flight, queued } => error_response(
                BUSY,
                &format!(
                    "the plugin broker is running {in_flight} calls and queueing {queued}; \
                     retry shortly"
                ),
                true,
            ),
            Refusal::TooLarge { declared, cap } => error_response(
                REQUEST_TOO_LARGE,
                &format!("request declares {declared} bytes; the broker reads at most {cap}"),
                false,
            ),
        }
    }

    fn closed(&self, closed: Closed) {
        match closed {
            Closed::NoAnchor => self.log_refusal(None, "this run's sandbox is not identified"),
            Closed::Unauthenticated { pid, reason } => self.log_refusal(pid, &reason),
            Closed::PeerChanged { pid, reason } => self.log_refusal(Some(pid), &reason),
            Closed::IncompleteRequest { pid } => tracing::debug!(
                target: "orbit.plugin_broker",
                run_id = %self.run_id,
                peer_pid = pid,
                "plugin broker peer sent no complete request"
            ),
            Closed::HandlerPanicked { pid } => tracing::warn!(
                target: "orbit.plugin_broker",
                run_id = %self.run_id,
                peer_pid = pid,
                "a plugin broker call panicked; its connection was closed without an answer"
            ),
        }
    }

    fn accept_failed(&self, error: io::Error) {
        tracing::warn!(
            target: "orbit.plugin_broker",
            run_id = %self.run_id,
            error = %error,
            "plugin broker accept failed"
        );
    }
}

/// The crate's own bounds (four calls at once, sixteen queued, ten seconds to
/// send a request) with the request size this protocol names.
pub(super) fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.request_cap = MAX_REQUEST_BYTES;
    limits
}
