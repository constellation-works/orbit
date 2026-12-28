use axum::body::{Bytes, to_bytes};
use axum::extract::{FromRequest, Request};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use chrono::{DateTime, Duration, TimeZone, Timelike, Utc};
use orbit_common::governance::authorization::AuthorizationDenial;
use orbit_common::security::redaction::redact_all;
use orbit_common::text::floor_char_boundary;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;

pub(super) const HISTORY_DEFAULT_LIMIT: usize = 50;

pub(super) const HISTORY_MAX_LIMIT: usize = 200;

/// Default time window for header tile counts when `?since=` is omitted.
pub(super) const DEFAULT_SUMMARY_WINDOW: &str = "24h";

/// Most bytes of one message or stderr field in a dashboard list projection:
/// Health › Incidents, the Errors feed and the run friction feed. One failed
/// validation can record a message of a few hundred KB, and these lists copy
/// it into every row, sample and poll [ORB-15527]. A longer field is cut to
/// this many bytes and its object carries `truncated: true`; the full text
/// stays behind the run link or the incident message fetch.
pub(super) const LIST_MESSAGE_MAX_BYTES: usize = 2048;

#[derive(Deserialize, Default)]
pub(super) struct LimitQuery {
    #[serde(default)]
    pub(super) limit: Option<usize>,
}

#[derive(Deserialize)]
pub(super) struct DiagnosticsQuery {
    #[serde(default)]
    pub(super) outcome: Option<String>,
    #[serde(default)]
    pub(super) since: Option<String>,
    #[serde(default)]
    pub(super) month: Option<String>,
    #[serde(default)]
    pub(super) limit: Option<usize>,
}

#[derive(Deserialize, Default)]
pub(super) struct AuditQuery {
    #[serde(default)]
    pub(super) since: Option<String>,
    #[serde(default)]
    pub(super) tool: Option<String>,
    /// A stored status, or `non_success` for failure and denied rows together.
    #[serde(default)]
    pub(super) status: Option<String>,
    #[serde(default)]
    pub(super) role: Option<String>,
    /// Matches recorded roles using the shared agent-family fold.
    #[serde(default)]
    pub(super) agent_family: Option<String>,
    #[serde(default)]
    pub(super) workspace_id: Option<String>,
    #[serde(default)]
    pub(super) caller_machine: Option<String>,
    #[serde(default)]
    pub(super) process_machine: Option<String>,
    #[serde(default)]
    pub(super) transport: Option<String>,
    #[serde(default)]
    pub(super) capability: Option<String>,
    #[serde(default)]
    pub(super) origin_session: Option<String>,
    #[serde(default)]
    pub(super) mcp_call: Option<String>,
    #[serde(default)]
    pub(super) job_run_id: Option<String>,
    #[serde(default)]
    pub(super) lease: Option<String>,
    /// Filters audit events by orbit invocation id. The SQLite `audit_events`
    /// schema has no `run_id` column; `run_id` here is a backward-compat alias
    /// of `execution_id` (T20260427-26). When both are supplied, `execution_id`
    /// takes precedence.
    #[serde(default)]
    pub(super) execution_id: Option<String>,
    #[serde(default)]
    pub(super) run_id: Option<String>,
    #[serde(default)]
    pub(super) q: Option<String>,
    /// fsProfile filter. The SQLite `audit_events` schema has no first-class
    /// `profile` column; matching is best-effort against `arguments_json`. The
    /// canonical denials view (`/api/diagnostics/denials`) reads the v2 envelope
    /// JSONL where `profile` is a typed field.
    #[serde(default)]
    pub(super) profile: Option<String>,
    /// Comma-separated database row IDs for an exact incident-evidence view.
    #[serde(default)]
    pub(super) ids: Option<String>,
    #[serde(default)]
    pub(super) limit: Option<usize>,
    #[serde(default)]
    pub(super) offset: Option<usize>,
    /// Keyset cursor: only rows with an id below this value. Take it from the
    /// previous page's `x-audit-next-before` header.
    #[serde(default)]
    pub(super) before: Option<i64>,
    /// Hide successful calls from the unconfirmed (`unverified`) caller, the
    /// high-frequency probe traffic. Their failures and denials stay listed.
    #[serde(default)]
    pub(super) hide_unverified: Option<bool>,
}

#[derive(Deserialize, Default)]
pub(super) struct AuditSummaryQuery {
    #[serde(default)]
    pub(super) since: Option<String>,
    #[serde(default)]
    pub(super) denial_threshold: Option<i64>,
}

#[derive(Deserialize, Default)]
pub(super) struct DenialsQuery {
    #[serde(default)]
    pub(super) since: Option<String>,
    /// `fs`, `tool`, or omitted (combined).
    #[serde(default)]
    pub(super) kind: Option<String>,
    #[serde(default)]
    pub(super) profile: Option<String>,
    #[serde(default)]
    pub(super) agent: Option<String>,
}

#[derive(Deserialize, Default)]
pub(super) struct RunEventsQuery {
    /// Opt into a counted page from the end of the run, in chronological order.
    #[serde(default)]
    pub(super) tail: bool,
    #[serde(default)]
    pub(super) kind: Option<String>,
    #[serde(default)]
    pub(super) limit: Option<usize>,
    #[serde(default)]
    pub(super) offset: Option<usize>,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub(super) struct LogQuery {
    #[serde(default)]
    pub(super) limit: Option<usize>,
    #[serde(default)]
    pub(super) target: Option<String>,
    #[serde(default)]
    pub(super) level: Option<String>,
    #[serde(default)]
    pub(super) since: Option<String>,
    /// Opaque generation-bearing snapshot/SSE cursor. Last-Event-ID takes precedence.
    #[serde(default)]
    pub(super) cursor: Option<String>,
    /// Byte offset to resume `/log/stream` from. Ignored by `/log` snapshot.
    /// Overridden by `Last-Event-ID` when both are present.
    #[serde(default)]
    pub(super) from: Option<u64>,
    /// Companion agent-feed byte cursor from the snapshot or SSE event ID.
    #[serde(default)]
    pub(super) agent_from: Option<u64>,
}

/// JSON body that is optional only when it is absent or empty.
///
/// `Option<Json<T>>` yields `None` only when the request has no `Content-Type`
/// and rejects an empty body that does carry one, so it cannot express "empty
/// body means the default" on its own. On these routes `T::default()` is a real action: an empty ship selection
/// discovers the whole backlog, and a missing `force` is a graceful cancel.
/// A zero-length body still becomes [`Default`]. Any non-empty body is parsed
/// as JSON, and a wrong content type, syntax error, unknown field, or type
/// mismatch is a 400 whose `error` is the parser's own text.
pub(super) struct OptionalJson<T>(
    /// Parsed value, or `T::default()` when the body had no bytes.
    pub T,
);

impl<T, S> FromRequest<S> for OptionalJson<T>
where
    T: DeserializeOwned + Default,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let (parts, body) = req.into_parts();
        let bytes = Bytes::from_request(Request::from_parts(parts.clone(), body), state)
            .await
            .map_err(|rejection| bad_request(rejection.body_text()))?;
        if bytes.is_empty() {
            return Ok(OptionalJson(T::default()));
        }
        let parsed = axum::Json::<T>::from_request(
            Request::from_parts(parts, axum::body::Body::from(bytes)),
            state,
        )
        .await
        .map_err(|rejection| bad_request(rejection.body_text()))?;
        Ok(OptionalJson(parsed.0))
    }
}

/// A message bounded to [`LIST_MESSAGE_MAX_BYTES`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Excerpt {
    pub(super) text: String,
    pub(super) truncated: bool,
}

pub(super) fn current_year_month_utc() -> String {
    Utc::now().format("%Y-%m").to_string()
}

/// Validates a `YYYY-MM` string with month range 01..=12.
pub(super) fn validate_year_month(raw: &str) -> Result<(), orbit_common::OrbitError> {
    let bytes = raw.as_bytes();
    let format_ok = bytes.len() == 7
        && bytes[4] == b'-'
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[5..].iter().all(u8::is_ascii_digit);
    if !format_ok {
        return Err(orbit_common::OrbitError::InvalidInput(format!(
            "month must be in YYYY-MM format, got '{raw}'"
        )));
    }
    let month: u32 = raw[5..].parse().unwrap_or(0);
    if !(1..=12).contains(&month) {
        return Err(orbit_common::OrbitError::InvalidInput(format!(
            "month component must be 01-12, got '{raw}'"
        )));
    }
    Ok(())
}

pub(super) fn month_bounds_utc(
    raw: &str,
) -> Result<(DateTime<Utc>, DateTime<Utc>), orbit_common::OrbitError> {
    validate_year_month(raw)?;
    let year = raw[..4].parse::<i32>().map_err(|_| {
        orbit_common::OrbitError::InvalidInput(format!("invalid year component in '{raw}'"))
    })?;
    let month = raw[5..].parse::<u32>().map_err(|_| {
        orbit_common::OrbitError::InvalidInput(format!("invalid month component in '{raw}'"))
    })?;
    let start = Utc
        .with_ymd_and_hms(year, month, 1, 0, 0, 0)
        .single()
        .ok_or_else(|| {
            orbit_common::OrbitError::InvalidInput(format!("invalid month boundary for '{raw}'"))
        })?;
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let next_start = Utc
        .with_ymd_and_hms(next_year, next_month, 1, 0, 0, 0)
        .single()
        .ok_or_else(|| {
            orbit_common::OrbitError::InvalidInput(format!("invalid month boundary for '{raw}'"))
        })?;
    Ok((start, next_start - Duration::nanoseconds(1)))
}

pub(super) fn truncate_to_hour(ts: DateTime<Utc>) -> DateTime<Utc> {
    ts.with_minute(0)
        .and_then(|t| t.with_second(0))
        .and_then(|t| t.with_nanosecond(0))
        .unwrap_or(ts)
}

pub(super) fn bounded_limit(requested: Option<usize>, default: usize) -> usize {
    requested.unwrap_or(default).min(HISTORY_MAX_LIMIT)
}

pub(super) fn validate_id(id: &str) -> Result<&str, String> {
    let valid = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if valid {
        Ok(id)
    } else {
        Err("id must contain only ASCII letters, digits, '-' or '_'".to_string())
    }
}

pub(super) fn non_empty_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub(super) fn authorization_denied(denial: AuthorizationDenial) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "error": denial.to_string(),
            "code": "authorization_denied",
            "operation": denial.operation.id,
            "provenance": denial.provenance.to_string(),
        })),
    )
        .into_response()
}

pub(super) fn map_runtime_error(e: orbit_common::OrbitError) -> Response {
    match e {
        orbit_common::OrbitError::AuthorizationDenied(denial) => {
            authorization_denied(*denial)
        }
        // The caller is not allowed to ask for this; the server did not fail.
        error @ (orbit_common::OrbitError::CapabilityDenied(_)
        | orbit_common::OrbitError::PolicyDenied(_)) => (
            StatusCode::FORBIDDEN,
            Json(json!({"error": error.to_string(), "code": error.wire_code()})),
        )
            .into_response(),
        orbit_common::OrbitError::DecisionRefused { code, message } => {
            let status = if code == orbit_common::DecisionRefusalCode::RequestNotFound {
                StatusCode::NOT_FOUND
            } else if code.is_retryable() {
                StatusCode::SERVICE_UNAVAILABLE
            } else if code.is_policy_denial() {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({"error": message, "code": code.as_str()}))).into_response()
        }
        orbit_common::OrbitError::NoticeRefused { code, message } => {
            let status = if code == orbit_common::NoticeRefusalCode::NotFound {
                StatusCode::NOT_FOUND
            } else if code.is_policy_denial() {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({"error": message, "code": code.as_str()}))).into_response()
        }
        // A read only a replica answers, asked of another checkout: the body
        // names the checkout's role.
        orbit_common::OrbitError::NotReplicaCheckout { role } => {
            let error = orbit_common::OrbitError::NotReplicaCheckout { role: role.clone() };
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": error.to_string(),
                    "code": error.wire_code(),
                    "role": role,
                })),
            )
                .into_response()
        }
        orbit_common::OrbitError::TaskPilotRefused { code, message } => (
            StatusCode::CONFLICT,
            Json(json!({"error": message, "code": code.as_str()})),
        )
            .into_response(),
        error @ orbit_common::OrbitError::ForceOverridable(_) => {
            force_overridable_response(error)
        }
        orbit_common::OrbitError::RequeueReasonRequired => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": orbit_common::REQUEUE_REASON_REQUIRED_MESSAGE,
                "code": "requeue_reason_required"
            })),
        )
            .into_response(),
        orbit_common::OrbitError::InvalidInput(msg)
        | orbit_common::OrbitError::ClaimRefused { message: msg, .. } => bad_request_shown(msg),
        orbit_common::OrbitError::ResidentCheckpointRefused(refusal) => {
            bad_request_shown(refusal.message)
        }
        orbit_common::OrbitError::UnknownWorkspaceSelector(unknown) => {
            bad_request_shown(unknown.message())
        }
        orbit_common::OrbitError::InvalidInputDiagnostic { message, .. } => {
            bad_request_shown(message)
        }
        orbit_common::OrbitError::TaskCompletionLiveRun { task_id, run_id } => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": format!("task '{task_id}' cannot move to done while linked run '{run_id}' has a verified-live owner"),
                "code": "task_completion_live_run",
                "task_id": task_id,
                "run_id": run_id,
            })),
        )
            .into_response(),
        orbit_common::OrbitError::NotFound {
            kind: orbit_common::NotFoundKind::Task,
            id,
            guidance,
        } => not_found(format!(
            "task not found: {id}{}",
            guidance.as_deref().unwrap_or_default()
        )),
        orbit_common::OrbitError::NotFound {
            kind: orbit_common::NotFoundKind::Friction,
            id,
            ..
        } => not_found(format!("friction record not found: {id}")),
        orbit_common::OrbitError::NotFound {
            kind: orbit_common::NotFoundKind::Job,
            id,
            ..
        } => not_found(format!("job not found: {id}")),
        orbit_common::OrbitError::NotFound {
            kind: orbit_common::NotFoundKind::JobRun,
            id,
            ..
        } => not_found(format!("run not found: {id}")),
        error @ orbit_common::OrbitError::RemoteArtifactUnavailable { .. } => {
            artifact_conflict(error, "remote_artifact_unavailable")
        }
        error @ orbit_common::OrbitError::ArtifactNotLocal { .. } => {
            artifact_conflict(error, "artifact_not_local")
        }
        error @ orbit_common::OrbitError::FrictionNotLocal(_) => friction_not_local_conflict(error),
        error @ orbit_common::OrbitError::ShipRunInFlight { .. } => {
            ship_run_in_flight_conflict(error)
        }
        error @ orbit_common::OrbitError::ResumeRunInFlight { .. } => {
            resume_run_in_flight_conflict(error)
        }
        // A well-formed ship the workspace's remotes cannot deliver as a PR:
        // the caller rebinds the ship mode or tags the task, then retries.
        error @ orbit_common::OrbitError::PrForgeRemoteMissing { .. } => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": error.to_string(),
                "code": "pr_forge_remote_missing",
            })),
        )
            .into_response(),
        // A scheduled task waits for its time; the dashboard has no override.
        error @ orbit_common::OrbitError::TaskScheduled { .. } => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": error.to_string(),
                "code": "task_scheduled",
            })),
        )
            .into_response(),
        // [ORB-10709] Another operator holds this workspace's claim. A 409 for
        // the same reason a duplicate dispatch is one: the request is
        // well-formed, and the caller can retry once the claim lapses or is
        // released.
        error @ orbit_common::OrbitError::WorkspaceClaimHeld(_) => {
            workspace_claim_held_conflict(error)
        }
        // [ORB-10965] A duplicate run start that lost to the incumbent owner is
        // a conflict, not a server fault: the request was well-formed and
        // another worker simply got there first.
        orbit_common::OrbitError::JobRunStartConflict(message) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": message,
                "code": "job_run_start_conflict",
            })),
        )
            .into_response(),
        other => server_error(other),
    }
}

/// [ORB-10544] The stable 409 the ship endpoint has always returned for a
/// duplicate dispatch, now projected from the shared submission path's typed
/// conflict rather than from an endpoint-local policy.
fn ship_run_in_flight_conflict(error: orbit_common::OrbitError) -> Response {
    let (task_id, run_id) = error
        .ship_run_in_flight()
        .map_or_else(Default::default, |(task_id, run_id)| {
            (task_id.to_string(), run_id.to_string())
        });
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": error.to_string(),
            "code": "ship_run_in_flight",
            "run_id": run_id,
            "task_id": task_id,
        })),
    )
        .into_response()
}

fn resume_run_in_flight_conflict(error: orbit_common::OrbitError) -> Response {
    let (source_run_id, run_id) = error
        .resume_run_in_flight()
        .map_or_else(Default::default, |(source_run_id, run_id)| {
            (source_run_id.to_string(), run_id.to_string())
        });
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": error.to_string(),
            "code": "resume_run_in_flight",
            "run_id": run_id,
            "source_run_id": source_run_id,
        })),
    )
        .into_response()
}

/// [ORB-10709] Another operator holds this workspace's claim. A 409 for the
/// same reason a duplicate dispatch is one: the request is well-formed, and the
/// caller can retry once the claim lapses or is released. The body names the
/// holder and the expiry — never the holder's token.
fn workspace_claim_held_conflict(error: orbit_common::OrbitError) -> Response {
    let claim = error.workspace_claim_held();
    let body = json!({
        "error": error.to_string(),
        "code": "workspace_claim_held",
        "operation": claim.map(|claim| claim.operation.as_str()),
        "holder": claim.map(|claim| claim.holder.as_str()),
        "claim_id": claim.map(|claim| claim.claim_id.as_str()),
        "expires_at": claim.map(|claim| claim.expires_at.as_str()),
    });
    (StatusCode::CONFLICT, Json(body)).into_response()
}

fn friction_not_local_conflict(error: orbit_common::OrbitError) -> Response {
    let details = error.friction_not_local_details();
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": error.to_string(),
            "code": "friction_not_local",
            "friction_id": details.map(|details| details.friction_id.as_str()),
            "task_id": details.map(|details| details.task_id.as_str()),
            "workspace_id": details.map(|details| details.workspace_id.as_str()),
            "found_in": details.map(|details| details.found_in.as_slice()),
        })),
    )
        .into_response()
}

fn artifact_conflict(error: orbit_common::OrbitError, code: &'static str) -> Response {
    let artifact_origin = error.artifact_origin().cloned();
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": error.to_string(),
            "code": code,
            "artifact_origin": artifact_origin,
        })),
    )
        .into_response()
}

/// A refusal `--force` overrides: the dashboard matches on `code` (never
/// the message) and names the guard from `guard` plus its facts.
fn force_overridable_response(error: orbit_common::OrbitError) -> Response {
    let refusal = error.force_overridable();
    let mut body = json!({
        "error": refusal.map_or_else(|| error.to_string(), |refusal| refusal.message.clone()),
        "code": "force_overridable",
        "guard": refusal.map(|refusal| refusal.kind.as_str()),
    });
    if let Some(refusal) = refusal
        && let Some(object) = body.as_object_mut()
    {
        if let Some(run_id) = &refusal.run_id {
            object.insert("run_id".to_string(), json!(run_id));
        }
        if let Some(run_state) = &refusal.run_state {
            object.insert("run_state".to_string(), json!(run_state));
        }
        if let Some(task_status) = &refusal.task_status {
            object.insert("task_status".to_string(), json!(task_status));
        }
    }
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

pub(super) fn bad_request(message: String) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response()
}

/// A 400 whose `error` is one line when `message` is a source-repair refusal.
///
/// The previous `error` text moves to `detail`. Other messages stay a single
/// `error` field.
fn bad_request_shown(message: String) -> Response {
    match source_repair_body(&message) {
        Some(body) => (StatusCode::BAD_REQUEST, Json(body)).into_response(),
        None => bad_request(message),
    }
}

/// `error` plus `detail` when `message` is a source-repair refusal whose line
/// is shorter than the stored text. `None` leaves the caller on its old body.
fn source_repair_body(message: &str) -> Option<serde_json::Value> {
    let text = orbit_common::source_repair_reader_text(message)?;
    (text.line != text.detail).then(|| json!({ "error": text.line, "detail": text.detail }))
}

/// Redacts `raw`, then bounds it. Redaction runs over the whole text before
/// the cut, so a secret that straddles the cut cannot survive as an
/// unredacted fragment.
pub(super) fn message_excerpt(raw: &str) -> Excerpt {
    redacted_excerpt(redact_all(raw))
}

/// Bounds text that is already redacted, cutting on a `char` boundary.
pub(super) fn redacted_excerpt(mut text: String) -> Excerpt {
    let truncated = text.len() > LIST_MESSAGE_MAX_BYTES;
    if truncated {
        text.truncate(floor_char_boundary(&text, LIST_MESSAGE_MAX_BYTES));
    }
    Excerpt { text, truncated }
}

pub(super) fn not_found(message: String) -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "error": message }))).into_response()
}

pub(super) fn server_error(e: orbit_common::OrbitError) -> Response {
    if let Some(response) = crate::request_load::shortage_response(&e) {
        return response;
    }
    let stored = e.to_string();
    let body = match source_repair_body(&stored) {
        Some(body) => body,
        None => json!({ "error": stored }),
    };
    (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
}

/// Normalize framework-generated client errors to the dashboard's JSON error
/// contract. Extractor rejections occur before handlers run, so this boundary
/// covers every route without repeating rejection handling in each handler.
pub(super) async fn json_client_error(response: Response) -> Response {
    if !response.status().is_client_error()
        || response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|value| value.as_bytes().starts_with(b"application/json"))
    {
        return response;
    }

    let (parts, body) = response.into_parts();
    let message = match to_bytes(body, 64 * 1024).await {
        Ok(body) => String::from_utf8_lossy(&body).into_owned(),
        Err(error) => format!("failed to read error response: {error}"),
    };
    let mut json_response = (parts.status, Json(json!({ "error": message }))).into_response();

    for (name, value) in &parts.headers {
        if ![
            header::CONTENT_TYPE,
            header::CONTENT_LENGTH,
            header::CONTENT_ENCODING,
            header::TRANSFER_ENCODING,
        ]
        .contains(name)
        {
            json_response.headers_mut().append(name, value.clone());
        }
    }

    json_response
}

/// Run a blocking runtime call on the blocking pool instead of the async
/// worker that is serving the request.
///
/// Every `Core` task mutation descends into an exclusive `flock` with
/// no timeout. Calling one straight from a handler parks a tokio worker for
/// the whole wait, so a burst of concurrent writes parks every worker and the
/// server stops answering — the `ReadTimeout`-then-`ConnectError` shape of
/// F2026-07-119. A read's work also stops at its next wait once the client has
/// left ([`crate::request_load::spawn_blocking`]). `label` names the operation in
/// the panic-propagation error.
pub(super) async fn blocking<T, F>(label: &str, op: F) -> Result<T, Box<Response>>
where
    F: FnOnce() -> Result<T, orbit_common::OrbitError> + Send + 'static,
    T: Send + 'static,
{
    blocking_join(label, op)
        .await?
        .map_err(|error| Box::new(map_runtime_error(error)))
}

/// Run an operation on the blocking pool, mapping only join failures to HTTP.
///
/// The operation's result stays intact so callers can audit typed failures or
/// apply their own HTTP mapping. `label` names the operation in the panic error.
pub(super) async fn blocking_join<T, F>(label: &str, op: F) -> Result<T, Box<Response>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    crate::request_load::spawn_blocking(op)
        .await
        .map_err(|join_err| {
            Box::new(server_error(orbit_common::OrbitError::Execution(format!(
                "{label} panicked: {join_err}"
            ))))
        })
}

/// Send from a polling thread without holding it through shutdown.
pub(super) fn send_sse_frame(
    tx: &tokio::sync::mpsc::Sender<String>,
    mut frame: String,
    shutting_down: &std::sync::atomic::AtomicBool,
) -> bool {
    loop {
        if shutting_down.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        match tx.try_send(frame) {
            Ok(()) => return true,
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return false,
            Err(tokio::sync::mpsc::error::TrySendError::Full(pending)) => {
                frame = pending;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}
