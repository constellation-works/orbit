//! Audit event listing and summary tile aggregation.

use axum::extract::{Query, State};
use axum::http::HeaderValue;
use axum::response::{IntoResponse, Json, Response};
use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::app::audit::{
    AuditFigure, AuditListingColumns, AuditListingExactIds, AuditListingHttpWindow,
    AuditListingPredicates, AuditListingProfile, AuditSummary, Command, Outcome, exec,
};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::telemetry::incident::{
    FailureClass, JOB_RUN_LIFECYCLE_LABEL, LIFECYCLE_DIAGNOSTIC_LABEL,
};
use orbit_types::tool::{McpCapability, McpTransport};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::str::FromStr;

use super::incidents::{ROLLUP_SCAN_LIMIT, failure_category_summaries};
use super::{
    AuditQuery, AuditSummaryQuery, DEFAULT_SUMMARY_WINDOW, bad_request, blocking,
    map_runtime_error, server_error, truncate_to_hour,
};
use crate::parse::{parse_duration_seconds, parse_since};
use crate::projections::audit_event_to_json;
use crate::runtime_memo::DASHBOARD_POLL_MEMO_TTL;
use crate::state::{CachedWs, DashboardState, WsCore};

/// Default header-tile alert threshold for the denials counter. Surfaced via
/// `?denial_threshold=` and echoed back in the response so the dashboard can
/// switch the tile to alert state without a second round-trip.
const DEFAULT_DENIAL_THRESHOLD: i64 = 10;

/// Longest `GET /audit/summary` window. Dashboard selections are `1h`, `24h`,
/// `7d`, and `30d` (`all` falls back to 24h). A wider `since` is rejected.
const MAX_SUMMARY_WINDOW_DAYS: usize = 30;

/// Inclusive UTC hours in [`MAX_SUMMARY_WINDOW_DAYS`]: 720 elapsed hours plus
/// the truncated start hour. [`build_sparkline`] never emits more than this.
const MAX_SUMMARY_SPARKLINE_BUCKETS: usize = MAX_SUMMARY_WINDOW_DAYS * 24 + 1;

/// Response header carrying the `?before=` value that resumes the listing
/// just past this page. Absent once the window is exhausted. A bare array body
/// cannot say whether a short page is the end or a capped scan, so the server
/// states it.
pub(super) const AUDIT_NEXT_BEFORE_HEADER: &str = "x-audit-next-before";

pub(super) async fn list_audit(WsCore(core): WsCore, Query(q): Query<AuditQuery>) -> Response {
    let exact_ids = match q.ids.as_deref() {
        Some(raw) => match AuditListingExactIds::parse_comma_separated(raw) {
            Ok(ids) => Some(ids),
            Err(message) => return bad_request(message),
        },
        None => None,
    };

    let since = match q.since.as_deref() {
        Some(raw) => match parse_since(raw) {
            Ok(ts) => Some(ts),
            Err(e) => return map_runtime_error(e),
        },
        None => None,
    };

    let raw_status = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let non_success = raw_status == Some("non_success");
    let status = match raw_status {
        Some("non_success") => None,
        Some(raw) => match AuditEventStatus::from_str(raw) {
            Ok(s) => Some(s),
            Err(msg) => return bad_request(msg),
        },
        None => None,
    };

    let window = match AuditListingHttpWindow::from_request(q.limit, q.offset) {
        Ok(window) => window,
        Err(message) => return bad_request(message),
    };
    let tool = q.tool.filter(|s| !s.is_empty());
    let role = q.role.filter(|s| !s.is_empty());
    let transport = match q
        .transport
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => match value.parse::<McpTransport>() {
            Ok(value) => Some(value),
            Err(message) => return bad_request(message),
        },
        None => None,
    };
    let capability = match q
        .capability
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => match value.parse::<McpCapability>() {
            Ok(value) => Some(value),
            Err(message) => return bad_request(message),
        },
        None => None,
    };

    let columns = AuditListingColumns {
        since,
        tool_name: tool,
        status,
        role,
        workspace_id: q.workspace_id.filter(|value| !value.is_empty()),
        caller_machine_id: q.caller_machine.filter(|value| !value.is_empty()),
        process_machine_id: q.process_machine.filter(|value| !value.is_empty()),
        transport,
        capability,
        origin_session_id: q.origin_session.filter(|value| !value.is_empty()),
        mcp_call_id: q.mcp_call.filter(|value| !value.is_empty()),
        job_run_id: q.job_run_id.filter(|value| !value.is_empty()),
        lease_id: q.lease.filter(|value| !value.is_empty()),
    };
    let profile = AuditListingProfile::Http {
        window,
        before_id: q.before,
        exclude_unverified_success: q.hide_unverified.unwrap_or(false),
        predicates: AuditListingPredicates {
            agent_family: q.agent_family,
            non_success,
            execution_id: q.execution_id.or(q.run_id),
            fs_profile: q.profile,
            text: q.q,
        },
        exact_ids,
    };

    match blocking("audit list", move || {
        exec(
            &core,
            Command::List {
                columns: Box::new(columns),
                profile,
            },
        )
    })
    .await
    {
        Ok(Outcome::Listed(page)) => {
            let rows: Vec<Value> = page.events.iter().map(audit_event_to_json).collect();
            let mut response = Json(Value::Array(rows)).into_response();
            if let Some(next_before) = page.next_before {
                response
                    .headers_mut()
                    .insert(AUDIT_NEXT_BEFORE_HEADER, HeaderValue::from(next_before));
            }
            response
        }
        Ok(_) => map_runtime_error(unexpected_outcome("audit list")),
        Err(response) => *response,
    }
}

pub(super) async fn audit_summary(
    State(state): State<DashboardState>,
    workspace: CachedWs,
    Query(q): Query<AuditSummaryQuery>,
) -> Response {
    let raw_since = q.since.as_deref().unwrap_or(DEFAULT_SUMMARY_WINDOW);
    // One clock for the parsed cutoff and the sparkline, so a 30-day window
    // is exactly [`MAX_SUMMARY_SPARKLINE_BUCKETS`] buckets.
    let now = Utc::now();
    let since = match summary_since(raw_since, now) {
        Ok(ts) => ts,
        Err(e) => return map_runtime_error(e),
    };
    let bucket_count = sparkline_bucket_count(since, now);
    if bucket_count > MAX_SUMMARY_SPARKLINE_BUCKETS {
        return bad_request(format!(
            "audit summary since '{raw_since}' covers {bucket_count} hourly buckets; the maximum is {MAX_SUMMARY_SPARKLINE_BUCKETS} ({MAX_SUMMARY_WINDOW_DAYS} days)"
        ));
    }
    let denial_threshold = q.denial_threshold.unwrap_or(DEFAULT_DENIAL_THRESHOLD);
    let window_json = raw_since.to_string();
    let core = workspace.core.clone();

    let served = match state
        .audit_summary_memo()
        .get_or_compute(
            workspace.runtime(),
            raw_since.to_string(),
            DASHBOARD_POLL_MEMO_TTL,
            move || {
                let Outcome::Summary(summary) = exec(
                    &core,
                    Command::Summary {
                        since,
                        incident_scan_limit: ROLLUP_SCAN_LIMIT,
                    },
                )?
                else {
                    return Err(unexpected_outcome("audit summary"));
                };
                Ok(summary_payload(&summary, since, now, &window_json))
            },
        )
        .await
    {
        Ok(served) => served,
        Err(e) => return server_error(e),
    };

    let mut body = (*served.body).clone();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("denial_threshold".to_string(), json!(denial_threshold));
    }
    (served.age_header(), Json(body)).into_response()
}

/// An app answered one command with another command's outcome.
fn unexpected_outcome(action: &str) -> OrbitError {
    OrbitError::Execution(format!("{action} answered with another command's outcome"))
}

/// Stable JSON fields for a computed summary. `denial_threshold` is request
/// echo, not part of the scan, so the handler stamps it after the memo hit.
fn summary_payload(
    summary: &AuditSummary,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    window: &str,
) -> Value {
    let policy = &summary.policy;
    let incidents = &summary.incidents;
    let failures_by_tool = json_rows(&summary.unexpected_failures_by_tool, |row| {
        json!({
            "tool": row.tool,
            "count": row.count,
            "class": FailureClass::Unexpected.as_str(),
        })
    });
    let duration_by_tool = json_rows(&summary.duration_by_tool, |row| {
        json!({
            "tool": row.tool,
            "count": row.count,
            "avg": row.avg,
            "p95": row.p95,
        })
    });
    let failure_rate_by_tool = json_rows(&summary.unexpected_rate_by_tool, |row| {
        json!({
            "tool": row.tool,
            "rate": row.rate,
            "failures": row.failures,
            "successes": row.successes,
            "total": row.total,
            "denominator": "successful + unexpected failed calls",
        })
    });
    let call_rate = &summary.callable_failure_rate;
    let tool_call_failure_rate = json!({
        "failed": call_rate.failed,
        "total": call_rate.total,
        "rate": call_rate.rate,
        "unexpected": call_rate.unexpected,
        "denied": call_rate.denied,
        "denominator": "successful + failed callable tool calls (run + run-mcp); denied excluded",
    });
    let tool_call_failures_by_tool = json_rows(&summary.callable_failures_by_tool, |row| {
        json!({
            "tool": row.tool,
            "failed": row.calls.failed,
            "total": row.calls.total,
            "rate": row.calls.rate,
            "unexpected": row.calls.unexpected,
            "denied": row.calls.denied,
        })
    });
    let tool_call_failures_by_model = json_rows(&summary.callable_failures_by_model, |row| {
        json!({
            "tool": row.tool,
            "model": row.model,
            "failed": row.calls.failed,
            "total": row.calls.total,
            "rate": row.calls.rate,
            "unexpected": row.calls.unexpected,
            "denied": row.calls.denied,
        })
    });
    // `kind` says whether a row is a real agent at all.
    let actor_split = json_rows(&summary.actor_split, |row| {
        json!({
            "label": row.actor,
            "kind": row.kind,
            "vendor": row.vendor,
            "family": row.family,
            "count": row.total,
            "mcp": row.mcp,
            "cli": row.cli,
        })
    });
    // Every row carries its own `attribution`, so a consumer cannot render a
    // self-reported count as an authenticated one.
    let attribution_split = json_rows(&summary.attribution_split, |row| {
        json!({
            "label": row.actor,
            "attribution": row.attribution,
            // Redundant with `attribution`, but a chart legend that only
            // reads `label` still says which half of the split it is in.
            "verified": row.attribution.is_authenticated(),
            "count": row.total,
            "failed": row.failed,
            "mcp": row.mcp,
            "cli": row.cli,
        })
    });
    // What each grouped figure covers, keyed by its payload field.
    let coverage = json!({
        "actor_split": summary.actor_split.coverage,
        "affected_runs_by_class": summary.affected_run_coverage,
        "attribution_split": summary.attribution_split.coverage,
        "duration_by_tool": summary.duration_by_tool.coverage,
        "failed_events_by_class": summary.failed_event_coverage,
        "failure_rate_by_tool": summary.unexpected_rate_by_tool.coverage,
        "failures_by_tool": summary.unexpected_failures_by_tool.coverage,
        "tool_call_failures_by_model": summary.callable_failures_by_model.coverage,
        "tool_call_failures_by_tool": summary.callable_failures_by_tool.coverage,
    });

    json!({
        "events": summary.total,
        "denials": policy.sql_denied + policy.v2_denied,
        "denials_sql": policy.sql_denied,
        "denials_v2": policy.v2_denied,
        // ORB-10871: raw failed rows and grouped incidents are reported as two
        // separate numbers over the same window, so neither is mistaken for
        // the other. `failed_events` is the forensic count; `failure_incidents`
        // is how many distinct problems those rows represent.
        "failed_events": incidents.raw_failed_events,
        "failure_incidents": incidents.incident_count(),
        // All counts derived from the incident scan share this coverage,
        // while `events` is the uncapped SQL total for the window.
        "failure_incidents_truncated": incidents.truncated,
        "failure_incidents_scan_limit": ROLLUP_SCAN_LIMIT,
        "failure_incidents_by_class": incidents.incidents_by_class,
        "failed_events_by_class": incidents.raw_events_by_class,
        "affected_runs_by_class": incidents.affected_runs_by_class,
        "failure_categories": failure_category_summaries(incidents),
        "affected_run_count": incidents.affected_run_count,
        "job_run_lifecycle_failures": incidents.job_run_lifecycle_events,
        "job_run_lifecycle_incidents": incidents.job_run_lifecycle_incidents,
        "job_run_lifecycle_label": JOB_RUN_LIFECYCLE_LABEL,
        "lifecycle_diagnostic_events": incidents.lifecycle_diagnostic_events,
        "lifecycle_diagnostic_incidents": incidents.lifecycle_diagnostic_incidents,
        "lifecycle_diagnostic_affected_run_count":
            incidents.lifecycle_diagnostic_affected_run_count,
        "lifecycle_diagnostic_label": LIFECYCLE_DIAGNOSTIC_LABEL,
        "failed_runs": summary.failed_runs,
        "active_long_runs": summary.active_long_runs,
        "caller_reports": summary.caller_reports,
        "sparkline": build_sparkline(since, now, &summary.buckets),
        "since": since.to_rfc3339(),
        "window": window,
        "failures_by_tool": failures_by_tool,
        "duration_by_tool": duration_by_tool,
        "failure_rate_by_tool": failure_rate_by_tool,
        "tool_call_failure_rate": tool_call_failure_rate,
        "tool_call_failures_by_tool": tool_call_failures_by_tool,
        "tool_call_failures_by_model": tool_call_failures_by_model,
        "actor_split": actor_split,
        "attribution_split": attribution_split,
        "coverage": coverage,
    })
}

fn json_rows<Row>(figure: &AuditFigure<Row>, project: impl Fn(&Row) -> Value) -> Vec<Value> {
    figure.rows.iter().map(project).collect()
}

/// `parse_since`, with relative durations measured from `now`.
///
/// Absolute timestamps still go through `parse_since`, so their error text
/// is unchanged. Sharing `now` with the sparkline keeps a `30d` window on
/// one bucket count instead of drifting when the two clocks cross an hour.
fn summary_since(raw: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, OrbitError> {
    match parse_duration_seconds(raw) {
        Ok(seconds) => {
            let too_large = || {
                OrbitError::InvalidInput(format!(
                    "duration '{raw}' is too large to convert into a timestamp"
                ))
            };
            let seconds = i64::try_from(seconds).map_err(|_| too_large())?;
            let duration = Duration::try_seconds(seconds).ok_or_else(too_large)?;
            now.checked_sub_signed(duration).ok_or_else(too_large)
        }
        Err(_) => parse_since(raw),
    }
}

/// Inclusive UTC hours from the truncated `since` through `now`.
///
/// This is arithmetic only. A year-0001 cutoff becomes a large integer and
/// fails the maximum-bucket check; it does not allocate a row per hour. A
/// span that does not fit in `usize` saturates so it cannot wrap into a
/// small accepted window.
fn sparkline_bucket_count(since: DateTime<Utc>, now: DateTime<Utc>) -> usize {
    let start = truncate_to_hour(since.min(now));
    let end = truncate_to_hour(now);
    let hours = end.signed_duration_since(start).num_hours();
    usize::try_from(hours.saturating_add(1)).unwrap_or(usize::MAX)
}

/// Builds a contiguous hourly sparkline covering `[truncate_to_hour(since), now]`,
/// zero-filling hours not present in `buckets`. Always returns at least 24
/// buckets so the UI can render a stable baseline width even on a fresh
/// workspace.
///
/// The loop runs at most [`MAX_SUMMARY_SPARKLINE_BUCKETS`] times.
/// `audit_summary` rejects a wider window with 400 before calling this.
fn build_sparkline(
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    buckets: &[(String, i64)],
) -> Vec<Value> {
    let mut by_bucket: BTreeMap<String, i64> = BTreeMap::new();
    for (ts, count) in buckets {
        by_bucket.insert(ts.clone(), *count);
    }
    let start = truncate_to_hour(since.min(now));
    let end = truncate_to_hour(now);
    let hours = sparkline_bucket_count(since, now).min(MAX_SUMMARY_SPARKLINE_BUCKETS);
    let mut out = Vec::with_capacity(hours.max(24));
    let mut cursor = start;
    for _ in 0..hours {
        let key = cursor.format("%Y-%m-%dT%H:00:00Z").to_string();
        let count = by_bucket.get(&key).copied().unwrap_or(0);
        out.push(json!({ "ts": key, "count": count }));
        cursor += Duration::hours(1);
    }
    while out.len() < 24 {
        let earliest = out
            .first()
            .and_then(|v| v.get("ts").and_then(Value::as_str))
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or(end);
        let prev = earliest - Duration::hours(1);
        let key = prev.format("%Y-%m-%dT%H:00:00Z").to_string();
        out.insert(0, json!({ "ts": key, "count": 0 }));
    }
    out
}
