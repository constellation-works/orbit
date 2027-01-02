//! `/api/on/<host>/<rest>`: another registered host's dashboard API through
//! this one [ORB-14679].
//!
//! A request is forwarded, method, `/api/<rest>`, query string and body
//! unchanged, to the host's own `orbit web serve` over the tunnel
//! [`crate::host_tunnels`] owns. That host stays authoritative and enforces
//! its own gates. Before any process starts, this side runs the router's
//! origin guard, refuses an unsafe method without the operator session
//! (`host.forward`), refuses multi-hop and host-file paths, and resolves the
//! host from the serving host's own host file. The serving host's own name is
//! answered by the local router, with no tunnel.
//!
//! One request is not relayed: a plugin page's document. This side reads the
//! page's parts from the remote's parts route, checks them as a local page's
//! files are checked, and writes the document with its own kit and policy
//! (plugin-pages design §5). Every other response gets the sandbox policy.

use axum::body::{Body, Bytes};
use axum::extract::{Path as UrlPath, Request, State};
use axum::http::{HeaderName, HeaderValue, Method, header};
use axum::response::{IntoResponse, Json, Response};
use futures_core::Stream;
use hyper_util::rt::TokioIo;
use orbit_common::HostRegistryCode;
use orbit_common::governance::authorization::DASHBOARD_HOST_FORWARD;
use orbit_common::observability::trace::{TRACE_ID_HEADER, TraceContext};
use orbit_registry::hosts::ResolvedHost;
use orbit_types::task::inline_safe_artifact_media_type;
use serde::Serialize;
use serde_json::{Value, json};
use std::future::Future;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tower::ServiceExt;

use super::audit::AUDIT_NEXT_BEFORE_HEADER;
use super::authorization_denied;
use super::forward_log::{
    FilteredLogSseBody, ForwardedLogRoute, filter_forwarded_log_snapshot, forwarded_log_route,
};
use super::routines::{action_capability, authorized_caller};
#[cfg(unix)]
use super::write_caller::FORWARDED_SESSION_HEADER;
#[cfg(unix)]
use crate::host_tunnels::PrivateWrite;
use crate::host_tunnels::{ForwardError, HostTarget, Lease, RemoteIdentity};
use crate::request_trace::ForwardedTo;
use crate::ssh_tunnel::TunnelOrigin;
use crate::state::{DashboardState, HostApiErrorCode};

/// Bound on one forwarded request: the response head, and for anything but
/// an event stream, the whole body. A slow host holds only its own request.
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(60);

/// Request headers passed to the remote. Host and Origin are replaced with the
/// remote's own loopback authority; cookies and the rest stay here.
const FORWARDED_REQUEST_HEADERS: [HeaderName; 4] = [
    header::ACCEPT,
    header::ACCEPT_ENCODING,
    header::CONTENT_TYPE,
    HeaderName::from_static("last-event-id"),
];

/// Response headers passed back verbatim: encoding, caching and the audit
/// listing's continuation cursor. Hop-by-hop headers do not survive.
/// `Content-Type`, `Content-Disposition` and `Content-Security-Policy` are not
/// here: [`apply_local_response_policy`] decides them, because the remote's
/// identity proves the destination, not that its bytes are safe to render on
/// this dashboard's origin.
const FORWARDED_RESPONSE_HEADERS: [HeaderName; 4] = [
    header::CONTENT_ENCODING,
    header::VARY,
    header::CACHE_CONTROL,
    HeaderName::from_static(AUDIT_NEXT_BEFORE_HEADER),
];

/// Sandbox policy this dashboard puts on every forwarded response, whatever
/// the remote sent: no script, no framing, no sub-resources, a unique origin.
/// The same policy the local artifact route applies.
pub(super) const FORWARDED_CSP: &str = "sandbox; default-src 'none'";

/// What the dashboard knows about one host's connection.
#[derive(Debug, Serialize)]
struct ConnectionState {
    host: String,
    machine_id: String,
    local: bool,
    reachable: bool,
    /// `local`, `attached` (a dashboard already running there) or `spawned`
    /// (started by this dashboard, stopped with its tunnel).
    origin: Option<&'static str>,
    binary_version: Option<String>,
    protocol_fingerprint: Option<String>,
    /// Version or protocol differs from the serving dashboard. Reported,
    /// never refused.
    skew: bool,
    skew_fields: Vec<&'static str>,
    error: Option<ForwardError>,
    /// Whether this session may forward unsafe methods (`host.forward`), as
    /// `{authorized, reason}`, so a dashboard disables writes it would refuse.
    forward_writes: Value,
}

impl ConnectionState {
    fn reached(
        host: String,
        identity: RemoteIdentity,
        local: bool,
        origin: &'static str,
        serving: &RemoteIdentity,
    ) -> Self {
        let mut skew_fields = Vec::new();
        if identity.binary_version.is_some() && identity.binary_version != serving.binary_version {
            skew_fields.push("binary_version");
        }
        if identity.protocol_fingerprint.is_some()
            && identity.protocol_fingerprint != serving.protocol_fingerprint
        {
            skew_fields.push("protocol_fingerprint");
        }
        Self {
            host,
            machine_id: identity.machine_id,
            local,
            reachable: true,
            origin: Some(origin),
            binary_version: identity.binary_version,
            protocol_fingerprint: identity.protocol_fingerprint,
            skew: !skew_fields.is_empty(),
            skew_fields,
            error: None,
            forward_writes: Value::Null,
        }
    }

    fn failed(target: HostTarget, error: ForwardError) -> Self {
        Self {
            host: target.name,
            machine_id: target.machine_id,
            local: false,
            reachable: false,
            origin: None,
            binary_version: None,
            protocol_fingerprint: None,
            skew: false,
            skew_fields: Vec::new(),
            error: Some(error),
            forward_writes: Value::Null,
        }
    }
}

struct ForwardedBody {
    inner: axum::body::BodyDataStream,
    deadline: Option<Pin<Box<tokio::time::Sleep>>>,
    closing: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    _lease: Lease,
}

impl Stream for ForwardedBody {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Some(closing) = this.closing.as_mut()
            && closing.as_mut().poll(cx).is_ready()
        {
            return Poll::Ready(None);
        }
        if let Some(deadline) = this.deadline.as_mut()
            && deadline.as_mut().poll(cx).is_ready()
        {
            return Poll::Ready(Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the forwarded response did not finish in time",
            ))));
        }
        Pin::new(&mut this.inner)
            .poll_next(cx)
            .map(|item| item.map(|chunk| chunk.map_err(std::io::Error::other)))
    }
}

/// The host a request names: one of the serving host's registered remotes,
/// or the serving host itself.
enum Addressed {
    Local { name: String, machine_id: String },
    Remote(HostTarget),
}

enum ForwardSendError {
    Refused {
        code: HostApiErrorCode,
        message: String,
    },
    Transport(String),
}

/// `GET|POST|PUT|PATCH|DELETE /api/on/:host/*rest`.
pub(super) async fn forward(
    State(state): State<DashboardState>,
    UrlPath((host, rest)): UrlPath<(String, String)>,
    request: Request,
) -> Response {
    let unsafe_method = !matches!(*request.method(), Method::GET | Method::HEAD);
    let operator = authorized_caller(&DASHBOARD_HOST_FORWARD, state.operator_session());
    if unsafe_method && let Err(denial) = operator {
        return authorization_denied(denial);
    }
    if let Err(message) = validate_rest(&rest) {
        return failure(&host, HostApiErrorCode::InvalidInput, message);
    }
    let Some(raw_rest) = raw_rest(request.uri().path()) else {
        return failure(
            &host,
            HostApiErrorCode::InvalidInput,
            "missing forwarded path".to_string(),
        );
    };
    let query = request
        .uri()
        .query()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let path = request.uri().path();
    let id_only = path
        .strip_prefix("/api")
        .unwrap_or(path)
        .starts_with("/on-id/");
    let target = match resolve_selector(&state, &host, id_only).await {
        Ok(Addressed::Local { name, .. }) => {
            return answer_locally(state, request, &name, &raw_rest, &query).await;
        }
        Ok(Addressed::Remote(target)) => target,
        Err(error) => return failure(&host, error.code, error.message),
    };
    if let Some(forwarded_to) = request.extensions().get::<ForwardedTo>() {
        forwarded_to.note(&target.name);
    }
    // A page document is never relayed: the remote gives its parts as data
    // and this dashboard writes the document (plugin-pages design §5).
    let page = page_document_route(request.method(), &rest);
    if page.is_some()
        && let Err(reason) =
            crate::plugin_page::require_dashboard_frame_navigation(request.headers())
    {
        return super::plugins::frame_required(reason);
    }
    let tunnels = std::sync::Arc::clone(state.host_tunnels());
    let operator = operator.is_ok();
    let leased = {
        let target = target.clone();
        crate::request_load::spawn_unlimited(move || tunnels.acquire(&target, operator)).await
    };
    let lease = match leased {
        Ok(Ok(lease)) => lease,
        Ok(Err(error)) => return failure(&target.name, error.code, error.message),
        Err(join) => {
            return failure(
                &target.name,
                HostApiErrorCode::InternalError,
                format!("host tunnel establish panicked: {join}"),
            );
        }
    };
    let remote_port = state.host_tunnels().remote_port();
    let log_route = forwarded_log_route(request.method(), &rest);
    let (request, raw_rest) = match &page {
        Some((namespace, page)) => (
            parts_request(),
            format!("plugins/{namespace}/pages/{page}/parts"),
        ),
        None => (request, raw_rest),
    };
    let upstream = match upstream_request(
        request,
        &raw_rest,
        &query,
        remote_port,
        // This side reads these answers, a refusal to find its code.
        log_route.is_some() || unsafe_method,
    ) {
        Ok(upstream) => upstream,
        Err(message) => return failure(&target.name, HostApiErrorCode::InvalidInput, message),
    };
    let started = tokio::time::Instant::now();
    let response = match tokio::time::timeout(
        UPSTREAM_TIMEOUT,
        send_forwarded(&state, &target, &lease, upstream, unsafe_method),
    )
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(ForwardSendError::Refused { code, message })) => {
            return failure(&target.name, code, message);
        }
        Ok(Err(ForwardSendError::Transport(error))) => {
            return failure(
                &target.name,
                HostApiErrorCode::UnreachableDestination,
                format!("the forward to host '{}' failed: {error}", target.name),
            );
        }
        Err(_) => {
            return failure(
                &target.name,
                HostApiErrorCode::ProcessTimeout,
                format!(
                    "host '{}' did not answer within {}s",
                    target.name,
                    UPSTREAM_TIMEOUT.as_secs()
                ),
            );
        }
    };
    let deadline = started + UPSTREAM_TIMEOUT;
    let closing = state.host_tunnels().closing();
    if let Some((namespace, page)) = page
        && response.status() == axum::http::StatusCode::OK
    {
        return remote_page_document(response, deadline, &target.name, &namespace, &page).await;
    }
    if log_route == Some(ForwardedLogRoute::Snapshot)
        && response.status() == axum::http::StatusCode::OK
    {
        let _lease = lease;
        return filter_forwarded_log_snapshot(response, deadline, &target.name).await;
    }
    forwarded_response(
        response,
        lease,
        deadline,
        closing,
        log_route == Some(ForwardedLogRoute::Stream),
    )
}

/// `(namespace, page)` when a forwarded request is a page's document,
/// `GET plugins/<ns>/pages/<page>/`, with both ids well formed. Any other
/// request, including a malformed id, is forwarded as it is.
fn page_document_route(method: &Method, rest: &str) -> Option<(String, String)> {
    if method != Method::GET {
        return None;
    }
    let mut segments = rest.split('/');
    let (Some("plugins"), Some(namespace), Some("pages"), Some(page), Some(""), None) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return None;
    };
    (super::validate_id(namespace).is_ok() && super::validate_id(page).is_ok())
        .then(|| (namespace.to_string(), page.to_string()))
}

/// The remote parts read that stands in for a page document request; none
/// of the browser's navigation headers travel.
fn parts_request() -> Request {
    let mut request = Request::new(Body::empty());
    request
        .headers_mut()
        .insert(header::ACCEPT, HeaderValue::from_static("application/json"));
    request
}

/// Write a remote page's document from the parts its host returned, with
/// this dashboard's kit, policy and hashes; the remote's headers are
/// ignored. Parts that fail a refusal a local page's files get are answered
/// with a diagnostic and no document.
async fn remote_page_document(
    response: axum::http::Response<hyper::body::Incoming>,
    deadline: tokio::time::Instant,
    host: &str,
    namespace: &str,
    page: &str,
) -> Response {
    let limit = crate::plugin_page::REMOTE_PARTS_LIMIT_BYTES;
    let body = match tokio::time::timeout_at(
        deadline,
        axum::body::to_bytes(Body::new(response.into_body()), limit),
    )
    .await
    {
        Ok(Ok(body)) => body,
        Ok(Err(error)) => {
            return page_refused(
                host,
                namespace,
                page,
                &format!("its page parts could not be read whole within {limit} bytes: {error}"),
            );
        }
        Err(_) => {
            return failure(
                host,
                HostApiErrorCode::ProcessTimeout,
                format!(
                    "host '{host}' did not finish sending its page parts within {}s",
                    UPSTREAM_TIMEOUT.as_secs()
                ),
            );
        }
    };
    match crate::plugin_page::check_remote_parts(&body) {
        Ok(parts) => super::plugins::page_document_response(&crate::plugin_page::write_document(
            &parts.parts(),
        )),
        Err(reason) => page_refused(host, namespace, page, &reason),
    }
}

/// The diagnostic a remote page gets in its place when its parts are
/// refused: JSON under the forwarder's own sandbox policy, never a document.
fn page_refused(host: &str, namespace: &str, page: &str, reason: &str) -> Response {
    let mut response = (
        axum::http::StatusCode::BAD_GATEWAY,
        Json(json!({
            "code": "page_refused",
            "error": format!(
                "page '{page}' of plugin '{namespace}' on host '{host}' was not shown: {reason}"
            ),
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

/// `GET /api/hosts/:host/connection`: the selected host's tunnel, opened on
/// demand, as the identity read through it reported. Never a second probe.
pub(super) async fn connection(
    State(state): State<DashboardState>,
    UrlPath(host): UrlPath<String>,
) -> Response {
    let operator = authorized_caller(&DASHBOARD_HOST_FORWARD, state.operator_session()).is_ok();
    let forward_writes = action_capability(&DASHBOARD_HOST_FORWARD, state.operator_session());
    let addressed = match resolve(&state, &host).await {
        Ok(addressed) => addressed,
        Err(error) => return failure(&host, error.code, error.message),
    };
    let global_root = state.global_root().to_path_buf();
    let tunnels = std::sync::Arc::clone(state.host_tunnels());
    let report = crate::request_load::spawn_unlimited(move || {
        let local = orbit_cmd::hosts::local_host_facts(&global_root, "");
        let local_identity = RemoteIdentity {
            machine_id: String::new(),
            binary_version: local.binary_version,
            protocol_fingerprint: local.protocol_fingerprint,
            #[cfg(unix)]
            write_socket: None,
            #[cfg(unix)]
            rejected_write_socket: false,
        };
        match addressed {
            Addressed::Local { name, machine_id } => ConnectionState::reached(
                name,
                RemoteIdentity {
                    machine_id,
                    ..local_identity.clone()
                },
                true,
                "local",
                &local_identity,
            ),
            Addressed::Remote(target) => match tunnels.acquire(&target, operator) {
                Ok(lease) => ConnectionState::reached(
                    target.name,
                    lease.identity.clone(),
                    false,
                    origin_label(lease.origin),
                    &local_identity,
                ),
                Err(error) => ConnectionState::failed(target, error),
            },
        }
    })
    .await;
    match report {
        Ok(mut report) => {
            report.forward_writes = forward_writes;
            Json(report).into_response()
        }
        Err(join) => failure(
            &host,
            HostApiErrorCode::InternalError,
            format!("host connection report panicked: {join}"),
        ),
    }
}

fn origin_label(origin: TunnelOrigin) -> &'static str {
    match origin {
        TunnelOrigin::Attached => "attached",
        TunnelOrigin::Spawned => "spawned",
    }
}

/// Refuse what is never forwarded: an empty path, a dot segment, another
/// `on/<host>` hop, and the host-file routes, which stay on the serving host.
/// `rest` is the percent-decoded capture, so an encoded spelling is refused
/// too.
fn validate_rest(rest: &str) -> Result<(), String> {
    let mut segments = rest.split('/');
    let first = segments.next().unwrap_or_default();
    if first.is_empty() {
        return Err("name the API path to forward: /api/on/<host>/<path>".to_string());
    }
    if first.eq_ignore_ascii_case("on") || first.eq_ignore_ascii_case("on-id") {
        return Err("forwards do not chain: /api/on/<host>/on/… is refused".to_string());
    }
    if first.eq_ignore_ascii_case("hosts") {
        return Err(
            "the host file is managed on the serving host: use /api/hosts, not /api/on/<host>/hosts"
                .to_string(),
        );
    }
    if std::iter::once(first)
        .chain(segments)
        .any(|segment| segment == "." || segment == "..")
    {
        return Err("forwarded paths may not contain '.' or '..' segments".to_string());
    }
    Ok(())
}

/// The still-encoded path after `/on/<host>/`, as the client sent it.
fn raw_rest(path: &str) -> Option<String> {
    let path = path.strip_prefix("/api").unwrap_or(path);
    let after_on = path
        .strip_prefix("/on/")
        .or_else(|| path.strip_prefix("/on-id/"))?;
    let (_, rest) = after_on.split_once('/')?;
    (!rest.is_empty()).then(|| rest.to_string())
}

/// Resolve `:host` like CLI `<host>` against the last valid host file.
async fn resolve(state: &DashboardState, host: &str) -> Result<Addressed, ForwardError> {
    resolve_selector(state, host, false).await
}

async fn resolve_selector(
    state: &DashboardState,
    host: &str,
    id_only: bool,
) -> Result<Addressed, ForwardError> {
    let state = state.clone();
    let host = host.to_string();
    let resolved = crate::request_load::spawn_unlimited(move || {
        let pinned = state.hosts();
        let Some(snapshot) = pinned.snapshot else {
            let (code, message) = pinned.load_error.map_or_else(
                || {
                    (
                        HostApiErrorCode::InternalError,
                        "host file not loaded".to_string(),
                    )
                },
                |error| (error.code, error.message),
            );
            return Err((code, message));
        };
        let resolved = if id_only {
            snapshot.registry.resolve_machine_id(&host).ok_or_else(|| {
                (
                    HostApiErrorCode::Registry(HostRegistryCode::UnknownHost),
                    format!("no host has machine_id '{host}'"),
                )
            })
        } else {
            snapshot.registry.resolve(&host).map_err(|error| {
                (
                    HostApiErrorCode::from_orbit_error(&error),
                    error.to_string(),
                )
            })
        };
        match resolved {
            Ok(ResolvedHost::Local(identity)) => Ok(Addressed::Local {
                name: identity.name.clone(),
                machine_id: identity.id.clone(),
            }),
            Ok(ResolvedHost::Entry(entry)) => Ok(Addressed::Remote(HostTarget {
                name: entry.name.clone(),
                machine_id: entry.machine_id.clone(),
                ssh: entry.ssh.clone(),
            })),
            Err(error) => Err(error),
        }
    })
    .await;
    match resolved {
        Ok(Ok(addressed)) => Ok(addressed),
        Ok(Err((code, message))) => Err(ForwardError { code, message }),
        Err(join) => Err(ForwardError {
            code: HostApiErrorCode::InternalError,
            message: format!("host resolution panicked: {join}"),
        }),
    }
}

/// The serving host itself: `/api/<rest>` through this dashboard's own
/// router, as if the client had asked for it directly.
async fn answer_locally(
    state: DashboardState,
    request: Request,
    host: &str,
    raw_rest: &str,
    query: &str,
) -> Response {
    let (mut parts, body) = request.into_parts();
    // The outer `/on/{host}/{*rest}` captures live in the request extensions
    // as axum's private `UrlParams` (plus `MatchedPath`). The inner router
    // would extend, not replace, those params, so an inner `Path<_>` would
    // see the outer host/rest alongside its own capture. Rebuild with a
    // clean extension set; method, headers, query and body stay untouched
    // and the inner router's origin guard still runs. The outer gate already
    // recorded this request for Remote access, so the inner one does not.
    parts.extensions = Default::default();
    parts.extensions.insert(crate::state::AlreadyRecorded);
    match format!("/{raw_rest}{query}").parse() {
        Ok(uri) => parts.uri = uri,
        Err(error) => {
            return failure(
                host,
                HostApiErrorCode::InvalidInput,
                format!("invalid path: {error}"),
            );
        }
    }
    let request = Request::from_parts(parts, body);
    match super::router(state.clone())
        .with_state(state)
        .oneshot(request)
        .await
    {
        Ok(response) => response,
        Err(infallible) => match infallible {},
    }
}

/// The request as the remote receives it: its own loopback Host and Origin,
/// so its origin guard sees a same-origin call, and only the allowlisted
/// request headers.
fn upstream_request(
    request: Request,
    raw_rest: &str,
    query: &str,
    remote_port: u16,
    omit_accept_encoding: bool,
) -> Result<Request, String> {
    let (parts, body) = request.into_parts();
    let authority = format!("localhost:{remote_port}");
    let mut builder = Request::builder()
        .method(parts.method)
        .uri(format!("/api/{raw_rest}{query}"))
        .header(header::HOST, &authority)
        .header(header::ORIGIN, format!("http://{authority}"));
    for name in FORWARDED_REQUEST_HEADERS {
        if omit_accept_encoding && name == header::ACCEPT_ENCODING {
            continue;
        }
        for value in parts.headers.get_all(&name) {
            builder = builder.header(&name, value);
        }
    }
    // The ID this dashboard runs the request under, so both hosts' records
    // name the same press. The client's own header never travels.
    if let Some(context) = TraceContext::current() {
        builder = builder.header(TRACE_ID_HEADER, context.trace_id().as_str());
    }
    builder
        .body(body)
        .map_err(|error| format!("invalid forwarded request: {error}"))
}

async fn send_forwarded(
    state: &DashboardState,
    target: &HostTarget,
    lease: &Lease,
    request: Request,
    unsafe_method: bool,
) -> Result<axum::http::Response<hyper::body::Incoming>, ForwardSendError> {
    if !unsafe_method {
        return send(lease.local_port, request)
            .await
            .map_err(ForwardSendError::Transport);
    }
    #[cfg(unix)]
    {
        let Some(caller) = state.operator_session_id() else {
            return Err(ForwardSendError::Refused {
                code: HostApiErrorCode::ForwardSocketUnavailable,
                message: format!(
                    "refusing to forward a write to host '{}': this dashboard has no operator \
                     session",
                    target.name
                ),
            });
        };
        let (stream, tunnel) = match state
            .host_tunnels()
            .private_write(state.env(), target, lease)
            .await
            .map_err(ForwardSendError::Transport)?
        {
            PrivateWrite::Connected(stream, tunnel) => (stream, tunnel),
            PrivateWrite::Unavailable => {
                return Err(ForwardSendError::Refused {
                    code: HostApiErrorCode::ForwardSocketUnavailable,
                    message: format!(
                        "refusing to forward a write to host '{}': its dashboard advertises no \
                         private forward socket (start it with `orbit web serve --operator` on a \
                         current build; if it is already running as an operator, check its logs for a \
                         private socket path error and restart it with a shorter HOME)",
                        target.name
                    ),
                });
            }
            PrivateWrite::LegacyOrInvalidSocket => {
                return Err(ForwardSendError::Refused {
                    code: HostApiErrorCode::ForwardSocketUnavailable,
                    message: format!(
                        "refusing to forward a write to host '{}': its dashboard advertises no \
                         `~/.orbit/run` forward socket (upgrade Orbit on that host and restart \
                         `orbit web serve --operator`)",
                        target.name
                    ),
                });
            }
        };
        let mut request = request;
        request.headers_mut().insert(
            FORWARDED_SESSION_HEADER,
            HeaderValue::from_str(caller)
                .map_err(|error| ForwardSendError::Transport(error.to_string()))?,
        );
        request
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
        exchange(stream, request, tunnel)
            .await
            .map_err(ForwardSendError::Transport)
    }
    #[cfg(not(unix))]
    {
        let _ = (state, lease, request);
        Err(ForwardSendError::Refused {
            code: HostApiErrorCode::ForwardSocketUnavailable,
            message: format!(
                "refusing to forward a write to host '{}': private forward sockets require a \
                 Unix host",
                target.name
            ),
        })
    }
}

/// One HTTP/1.1 exchange over a fresh loopback connection to the forward.
async fn send(
    local_port: u16,
    request: Request,
) -> Result<axum::http::Response<hyper::body::Incoming>, String> {
    let stream = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, local_port))
        .await
        .map_err(|error| format!("connect to the local forward: {error}"))?;
    exchange(stream, request, ()).await
}

async fn exchange(
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    request: Request,
    transport: impl Send + 'static,
) -> Result<axum::http::Response<hyper::body::Incoming>, String> {
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|error| format!("HTTP handshake: {error}"))?;
    tokio::spawn(async move {
        let _transport = transport;
        if let Err(error) = connection.await {
            tracing::debug!(%error, "forwarded host connection closed with an error");
        }
    });
    sender
        .send_request(request)
        .await
        .map_err(|error| error.to_string())
}

/// The remote's status, allowlisted headers and streamed body. The body holds
/// the lease, so the tunnel counts as in use until the client has it all or
/// goes away. An event stream has no deadline but ends when shutdown begins;
/// any other body must finish by `deadline`.
fn forwarded_response(
    response: axum::http::Response<hyper::body::Incoming>,
    lease: Lease,
    deadline: tokio::time::Instant,
    mut closing: tokio::sync::watch::Receiver<bool>,
    filter_log_sse: bool,
) -> Response {
    let (parts, incoming) = response.into_parts();
    let event_stream = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_event_stream);
    let body = ForwardedBody {
        inner: Body::new(incoming).into_data_stream(),
        deadline: (!event_stream).then(|| Box::pin(tokio::time::sleep_until(deadline))),
        closing: event_stream.then(|| {
            let closed: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move {
                let _ = closing.wait_for(|closing| *closing).await;
            });
            closed
        }),
        _lease: lease,
    };
    let response_body =
        if filter_log_sse && event_stream && parts.status == axum::http::StatusCode::OK {
            Body::from_stream(FilteredLogSseBody::new(body))
        } else {
            Body::from_stream(body)
        };
    let mut forwarded = Response::new(response_body);
    *forwarded.status_mut() = parts.status;
    for name in FORWARDED_RESPONSE_HEADERS {
        for value in parts.headers.get_all(&name) {
            forwarded.headers_mut().append(&name, value.clone());
        }
    }
    apply_local_response_policy(forwarded.headers_mut(), &parts.headers);
    forwarded
}

fn is_event_stream(value: &str) -> bool {
    value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .eq_ignore_ascii_case("text/event-stream")
}

/// Whether a forwarded response of this `Content-Type` may be rendered inline:
/// the dashboard's JSON and event streams, and the shared inline-safe artifact
/// allowlist. A missing or unrecognized type, and any script host (HTML, SVG,
/// XML), is not.
fn inline_safe_content_type(content_type: Option<&str>) -> bool {
    let Some(content_type) = content_type else {
        return false;
    };
    let base = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    base == "text/event-stream" || inline_safe_artifact_media_type(&base).is_some()
}

/// Local enforcement on a forwarded response, independent of the upstream's
/// headers. The sandbox CSP always replaces the remote's. A response whose
/// media type is not inline-safe is relabelled `application/octet-stream` and
/// sent as an attachment, so a compromised remote cannot run browser-active
/// content on this origin. Safe types keep the remote's `Content-Type` and
/// `Content-Disposition`.
pub(super) fn apply_local_response_policy(
    headers: &mut axum::http::HeaderMap,
    upstream: &axum::http::HeaderMap,
) {
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(FORWARDED_CSP),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // Only the first `Content-Type` counts, so a duplicate cannot disagree
    // with the one that was judged.
    let content_type = upstream.get(header::CONTENT_TYPE);
    if inline_safe_content_type(content_type.and_then(|value| value.to_str().ok()))
        && let Some(content_type) = content_type
    {
        headers.insert(header::CONTENT_TYPE, content_type.clone());
        if let Some(disposition) = upstream.get(header::CONTENT_DISPOSITION) {
            headers.insert(header::CONTENT_DISPOSITION, disposition.clone());
        }
    } else {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
}

/// `{error, code, host}` with the status the host registry gives `code`.
fn failure(host: &str, code: HostApiErrorCode, message: String) -> Response {
    let message = crate::file_limit::plain(message);
    (
        code.http_status(),
        Json(json!({ "error": message, "code": code.as_str(), "host": host })),
    )
        .into_response()
}
