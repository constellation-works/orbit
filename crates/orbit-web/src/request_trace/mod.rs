//! One trace ID for each request, from the press to the audit record.
//!
//! [`trace_request`] runs outside every layer that can answer. It takes the
//! page's ID or draws one, runs the request in a [`TraceContext`] so that its
//! log lines and audit rows carry the ID, puts the ID on the answer, and
//! writes the request's one log line ([`record`]).

mod action;
mod record;
mod write_route;

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{MatchedPath, Request};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Response};
use orbit_common::observability::trace::{LogSource, TRACE_ID_HEADER, TraceContext, TraceId};
use serde_json::{Map, Value, json};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use self::action::{Action, Target, target};
use self::record::{Code, RequestRecord, method_name};
use self::write_route::OTHER_WRITE;

/// The largest body read to tell two buttons on one route apart. A button's
/// own word stands in a small body; a larger one keeps the route's name.
const MAX_ACTION_BODY_BYTES: usize = 64 * 1024;

/// The largest refusal that is read to add the ID to it.
const MAX_REFUSAL_BYTES: usize = 1024 * 1024;

/// Where the forwarder names the host it sends a request on to.
#[derive(Clone, Debug, Default)]
pub(crate) struct ForwardedTo(Arc<OnceLock<String>>);

impl ForwardedTo {
    /// Name the host, as registered here.
    pub(crate) fn note(&self, host: &str) {
        let _ = self.0.set(host.to_string());
    }
}

/// A request that has no answer yet. Dropped in that state, its client left.
struct Pending {
    context: TraceContext,
    method: &'static str,
    route: Option<String>,
    action: Option<Action>,
    started: Instant,
    forwarded_to: ForwardedTo,
    open: bool,
}

impl Pending {
    fn write(&mut self, status: Option<StatusCode>, code: Option<Code>) {
        let record = RequestRecord {
            method: self.method,
            route: self.route.take(),
            action: self.action,
            status,
            code,
            duration: self.started.elapsed(),
            forward_host: self.forwarded_to.0.get().cloned(),
        };
        self.context
            .in_scope(|| record.write(self.context.task_id(), self.context.run_id()));
    }

    fn answered(mut self, status: StatusCode, code: Option<Code>, streams: bool) {
        self.open = false;
        if !streams {
            self.write(Some(status), code);
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if self.open {
            self.write(None, None);
        }
    }
}

/// Middleware, outermost: see the module's description.
pub(crate) async fn trace_request(mut request: Request, next: Next) -> Response {
    let started = Instant::now();
    let trace_id = sent_trace_id(request.headers()).unwrap_or_else(TraceId::mint);
    // Downstream there is one ID only, and never the text that was refused.
    request.headers_mut().remove(TRACE_ID_HEADER);
    let context = TraceContext::new(trace_id, LogSource::Dashboard);
    let method = request.method().clone();
    let target = target(
        &method,
        request
            .extensions()
            .get::<MatchedPath>()
            .map(MatchedPath::as_str),
        request.uri().path(),
    );
    if let Some(id) = &target.task_id {
        context.note_task(id);
    }
    if let Some(id) = &target.run_id {
        context.note_run(id);
    }
    let forwarded_to = ForwardedTo::default();
    request.extensions_mut().insert(forwarded_to.clone());
    let is_api = request.uri().path().starts_with("/api/");

    let Target { route, write, .. } = target;
    let mut pending = Pending {
        context: context.clone(),
        method: method_name(&method),
        route,
        action: match write {
            Some(write) if write.reads => None,
            Some(write) => Some(write.action(None)),
            None => is_write(&method).then_some(OTHER_WRITE),
        },
        started,
        forwarded_to,
        open: true,
    };
    let response = context
        .wrap(async {
            if let Some(write) = write.filter(|write| write.reads_body())
                && small_body(request.headers())
            {
                let (parts, body) = request.into_parts();
                let bytes = match to_bytes(body, MAX_ACTION_BODY_BYTES).await {
                    Ok(bytes) => bytes,
                    Err(_) => return unreadable_body(),
                };
                let sent = serde_json::from_slice::<Value>(&bytes).ok();
                pending.action = Some(write.action(sent.as_ref()));
                request = Request::from_parts(parts, Body::from(bytes));
            }
            next.run(request).await
        })
        .await;
    let (mut response, code) = with_trace_id(response, &method, is_api, &context).await;
    if let Ok(value) = HeaderValue::from_str(context.trace_id().as_str()) {
        response.headers_mut().insert(TRACE_ID_HEADER, value);
    }
    let streams = response.status().is_success() && is_event_stream(response.headers());
    pending.answered(response.status(), code, streams);
    response
}

/// The page's ID, when it sent exactly one of the right form.
fn sent_trace_id(headers: &HeaderMap) -> Option<TraceId> {
    let mut sent = headers.get_all(TRACE_ID_HEADER).iter();
    let (Some(id), None) = (sent.next(), sent.next()) else {
        return None;
    };
    TraceId::parse(id.to_str().ok()?)
}

fn is_write(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

fn small_body(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok()?.parse::<usize>().ok())
        .is_some_and(|length| length <= MAX_ACTION_BODY_BYTES)
}

fn unreadable_body() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": "the request body did not arrive whole",
            "code": "unreadable_body",
        })),
    )
        .into_response()
}

/// Whether an answer is an event stream, which stays open and is not logged.
fn is_event_stream(headers: &HeaderMap) -> bool {
    media_type(headers).is_some_and(|media| media.eq_ignore_ascii_case("text/event-stream"))
}

fn media_type(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::CONTENT_TYPE)?
        .to_str()
        .ok()?
        .split(';')
        .next()
        .map(str::trim)
}

/// Put the trace ID in the body of a refusal and read its code. A plain or
/// empty refusal of the API becomes the dashboard's JSON form; a page and any
/// other document stay as they are and carry the ID in the header only.
async fn with_trace_id(
    response: Response,
    method: &Method,
    is_api: bool,
    context: &TraceContext,
) -> (Response, Option<Code>) {
    let status = response.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return (response, None);
    }
    let media = media_type(response.headers());
    let json = media.is_some_and(|media| media.eq_ignore_ascii_case("application/json"));
    let plain = media.is_none_or(|media| media.eq_ignore_ascii_case("text/plain"));
    if *method == Method::HEAD
        || response.headers().contains_key(header::CONTENT_ENCODING)
        || !(json || (is_api && plain))
    {
        return (response, Some(Code::of(status, None)));
    }
    let (mut parts, body) = response.into_parts();
    let (mut answer, code) = match to_bytes(body, MAX_REFUSAL_BYTES).await {
        Ok(bytes) => match refusal(&bytes, json) {
            Some(answer) => {
                let code = Code::of(status, answer.get("code").and_then(Value::as_str));
                (answer, code)
            }
            // JSON that is no object has no place for the ID.
            None => {
                let response = Response::from_parts(parts, Body::from(bytes));
                return (response, Some(Code::of(status, None)));
            }
        },
        Err(_) => {
            let mut answer = Map::new();
            answer.insert("error".into(), "the answer did not arrive whole".into());
            (answer, Code::of(status, None))
        }
    };
    answer.insert("trace_id".into(), context.trace_id().as_str().into());
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.remove(header::TRANSFER_ENCODING);
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let body = Body::from(Value::Object(answer).to_string());
    (Response::from_parts(parts, body), Some(code))
}

fn refusal(bytes: &Bytes, json: bool) -> Option<Map<String, Value>> {
    if json {
        return serde_json::from_slice(bytes).ok();
    }
    let mut answer = Map::new();
    answer.insert(
        "error".into(),
        String::from_utf8_lossy(bytes).into_owned().into(),
    );
    Some(answer)
}
