//! Mixed-host filtering for forwarded `/api/on/<host>/log` and
//! `/api/on/<host>/log/stream` responses from older remotes that still emit
//! `agent_stdout: true` or supervisor agent-output relay rows.

use axum::body::{Body, Bytes};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use futures_core::Stream;
use orbit_cmd::log_format::AGENT_OUTPUT_TARGET;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use super::forward::{FORWARDED_CSP, apply_local_response_policy};
use super::log::LOG_STREAM_MAX_RECORD_BYTES;

/// Bound on a buffered forwarded `/api/log` JSON snapshot (at most 500 rendered
/// operational events).
const FORWARDED_LOG_SNAPSHOT_LIMIT_BYTES: usize = 16 << 20;

/// Bound on one buffered forwarded SSE frame before it is discarded through the
/// next blank-line delimiter.
const FORWARDED_SSE_FRAME_LIMIT_BYTES: usize = LOG_STREAM_MAX_RECORD_BYTES + (16 << 10);

/// Forwarded log endpoint shape that must strip legacy agent-output rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ForwardedLogRoute {
    Snapshot,
    Stream,
}

/// Stream wrapper that filters complete SSE frames from a forwarded `/api/log/stream`.
pub(super) struct FilteredLogSseBody<S> {
    inner: S,
    buffer: Vec<u8>,
    discarding: bool,
    ready: VecDeque<Bytes>,
    eof: bool,
}

impl<S> FilteredLogSseBody<S> {
    pub(super) fn new(inner: S) -> Self {
        Self {
            inner,
            buffer: Vec::new(),
            discarding: false,
            ready: VecDeque::new(),
            eof: false,
        }
    }

    fn push_bytes(&mut self, chunk: &[u8]) {
        if self.discarding {
            self.buffer.extend_from_slice(chunk);
            if let Some(end) = find_sse_delimiter(&self.buffer) {
                self.buffer.drain(..end);
                self.discarding = false;
            } else {
                // Retain only the last 3 bytes so a split `\r\n\r\n` across chunks still matches.
                let keep = self.buffer.len().min(3);
                let drop_len = self.buffer.len() - keep;
                self.buffer.drain(..drop_len);
                return;
            }
        } else {
            self.buffer.extend_from_slice(chunk);
        }

        while let Some(end) = find_sse_delimiter(&self.buffer) {
            let frame: Vec<u8> = self.buffer.drain(..end).collect();
            if should_emit_sse_frame(&frame) {
                self.ready.push_back(Bytes::from(frame));
            }
        }

        if self.buffer.len() > FORWARDED_SSE_FRAME_LIMIT_BYTES {
            let keep = self.buffer.len().min(3);
            let drop_len = self.buffer.len() - keep;
            self.buffer.drain(..drop_len);
            self.discarding = true;
        }
    }
}

impl<S> Stream for FilteredLogSseBody<S>
where
    S: Stream<Item = Result<Bytes, std::io::Error>> + Unpin,
{
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(frame) = this.ready.pop_front() {
                return Poll::Ready(Some(Ok(frame)));
            }
            if this.eof {
                return Poll::Ready(None);
            }
            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => this.push_bytes(&chunk),
                Poll::Ready(Some(Err(err))) => return Poll::Ready(Some(Err(err))),
                Poll::Ready(None) => {
                    this.eof = true;
                    return Poll::Ready(None);
                }
            }
        }
    }
}

/// Classify forwarded `GET log` and `GET log/stream` routes.
pub(super) fn forwarded_log_route(method: &Method, rest: &str) -> Option<ForwardedLogRoute> {
    if method != Method::GET {
        return None;
    }
    match rest {
        "log" => Some(ForwardedLogRoute::Snapshot),
        "log/stream" => Some(ForwardedLogRoute::Stream),
        _ => None,
    }
}

/// Whether a rendered web log event came from a legacy agent-output relay on an
/// older host (`agent_stdout: true` or supervisor relay target).
pub(super) fn is_legacy_agent_rendered_event(event: &Value) -> bool {
    event.get("agent_stdout").and_then(Value::as_bool) == Some(true)
        || event.get("target").and_then(Value::as_str) == Some(AGENT_OUTPUT_TARGET)
}

/// Buffer and filter a forwarded `200 OK` `/api/log` snapshot from a remote host,
/// stripping any legacy agent-output rows while keeping `offset` and `cursor`.
pub(super) async fn filter_forwarded_log_snapshot(
    response: axum::http::Response<hyper::body::Incoming>,
    deadline: tokio::time::Instant,
    host: &str,
) -> Response {
    let (parts, incoming) = response.into_parts();
    let body = match tokio::time::timeout_at(
        deadline,
        axum::body::to_bytes(Body::new(incoming), FORWARDED_LOG_SNAPSHOT_LIMIT_BYTES),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(error)) => {
            return filtered_log_bad_gateway(
                host,
                &format!("forwarded log snapshot could not be read: {error}"),
            );
        }
        Err(_) => {
            return filtered_log_bad_gateway(host, "forwarded log snapshot timed out");
        }
    };

    let mut payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return filtered_log_bad_gateway(
                host,
                &format!("forwarded log snapshot was not valid JSON: {error}"),
            );
        }
    };
    let Some(events) = payload.get_mut("events").and_then(Value::as_array_mut) else {
        return filtered_log_bad_gateway(host, "forwarded log snapshot omitted events array");
    };
    events.retain(|event| !is_legacy_agent_rendered_event(event));

    let encoded = match serde_json::to_vec(&payload) {
        Ok(bytes) => bytes,
        Err(error) => {
            return filtered_log_bad_gateway(
                host,
                &format!("encode filtered log snapshot: {error}"),
            );
        }
    };

    let mut forwarded = Response::new(Body::from(encoded));
    *forwarded.status_mut() = parts.status;
    if let Some(cache_control) = parts.headers.get(header::CACHE_CONTROL) {
        forwarded
            .headers_mut()
            .insert(header::CACHE_CONTROL, cache_control.clone());
    }
    apply_local_response_policy(forwarded.headers_mut(), &parts.headers);
    forwarded.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    forwarded
}

fn filtered_log_bad_gateway(host: &str, message: &str) -> Response {
    let mut response = (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "code": "unreachable_destination",
            "error": message,
            "host": host,
        })),
    )
        .into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(FORWARDED_CSP),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn find_sse_delimiter(buf: &[u8]) -> Option<usize> {
    let lf = buf.windows(2).position(|w| w == b"\n\n").map(|idx| idx + 2);
    let crlf = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|idx| idx + 4);
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn should_emit_sse_frame(frame: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(frame) else {
        return true;
    };
    let mut data_lines = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if data_lines.is_empty() {
        return true;
    }
    let payload = data_lines.join("\n");
    let Ok(value) = serde_json::from_str::<Value>(&payload) else {
        return true;
    };
    !is_legacy_agent_rendered_event(&value)
}
