//! Audit event listing and summary tile aggregation.

use axum::extract::{Query, State};
use axum::http::HeaderValue;
use axum::response::{IntoResponse, Json, Response};
use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::app::audit::{
    AuditListingColumns, AuditListingExactIds, AuditListingHttpWindow, AuditListingPredicates,
    AuditListingProfile, AuditSummary, Command, Outcome, exec,
};
use orbit_core::app::audit::{AuditToolAggregate, AuditToolModelAggregate};
use orbit_types::telemetry::incident::{
    FailureClass, FailureIncidentReport, JOB_RUN_LIFECYCLE_LABEL, LIFECYCLE_DIAGNOSTIC_LABEL,
    is_failure_only_diagnostic_surface,
};
use orbit_types::telemetry::{AuditEventStatus, FigureCoverage};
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

/// Rows the unexpected-failure rankings list.
const RANKING_ROW_LIMIT: usize = 8;

/// Coverage reason: the record names no tool.
const NO_TOOL_NAME: &str = "no_tool_name";

/// Coverage reason: the surface only ever records failures, so it has no rate.
const DIAGNOSTIC_SURFACE: &str = "diagnostic_surface";

/// Coverage reason: the group falls past the ranking's row limit.
const ROW_LIMIT_CUT: &str = "row_limit";

/// Coverage reason: a failed or denied event the capped incident scan did not
/// read, so nothing classified it.
const NOT_SCANNED: &str = "not_scanned";

/// Coverage reason: the incident scan left some of the tool's events unread,
/// and the ones it read do not settle why the tool would be left out.
const TOOL_NOT_SCANNED: &str = "tool_not_scanned";

/// Coverage reason: the tool has no callable calls.
const NOT_CALLABLE: &str = "not_callable";

/// Coverage reason: the tool has no unexpected failure to rank.
const NO_UNEXPECTED_FAILURE: &str = "no_unexpected_failure";

/// Coverage reason: the tool has no successful call to compare against.
const NO_SUCCESS: &str = "no_success";

/// Coverage reason: the tool has too few comparable calls to rank.
const BELOW_MINIMUM_CALLS: &str = "below_minimum_calls";

/// Coverage reason: a ranked tool's event that is not a comparable call.
const OTHER_OUTCOME: &str = "other_outcome";

/// Every reason the unexpected-failure rate coverage states, even at zero.
const RATE_EXCLUSIONS: [&str; 9] = [
    NO_TOOL_NAME,
    DIAGNOSTIC_SURFACE,
    NOT_CALLABLE,
    NO_UNEXPECTED_FAILURE,
    NO_SUCCESS,
    BELOW_MINIMUM_CALLS,
    OTHER_OUTCOME,
    NOT_SCANNED,
    TOOL_NOT_SCANNED,
];

struct AuditSummaryBundle {
    total: i64,
    sql_denied: i64,
    v2_denials: i64,
    failed_events: u64,
    failure_incidents: u64,
    failure_incidents_truncated: bool,
    failure_incidents_by_class: BTreeMap<String, u64>,
    failed_events_by_class: BTreeMap<String, u64>,
    affected_runs_by_class: BTreeMap<String, u64>,
    failure_categories: Value,
    affected_run_count: u64,
    job_run_lifecycle_failures: u64,
    job_run_lifecycle_incidents: u64,
    lifecycle_diagnostic_events: u64,
    lifecycle_diagnostic_incidents: u64,
    lifecycle_diagnostic_affected_run_count: u64,
    failed_runs: i64,
    active_long_runs: i64,
    /// Reports a run's caller made, kept apart from the audit rows; no other
    /// count in the bundle includes them.
    caller_reports: i64,
    buckets: Vec<(String, i64)>,
    failures_by_tool: Vec<Value>,
    duration_by_tool: Vec<Value>,
    failure_rate_by_tool: Vec<Value>,
    /// Raw `status=failure` over callable tool calls (`run` + `run-mcp`).
    /// Distinct from `failure_rate_by_tool`, which is unexpected-only with a
    /// successful + unexpected-failed denominator and a sample-size floor.
    tool_call_failure_rate: Value,
    tool_call_failures_by_tool: Vec<Value>,
    /// Same callable population as `tool_call_failures_by_tool`, split by the
    /// server-derived session model (with a role-derived fallback).
    tool_call_failures_by_model: Vec<Value>,
    /// Canonical per-actor split [ORB-10888]. One agent appears once
    /// regardless of the granularity its label was recorded at, and `kind`
    /// says whether a row is a real agent at all.
    actor_split: Vec<Value>,
    /// Tool calls split by how each row's identity was established
    /// [ORB-10890]. Every row carries its own `attribution`, so a consumer
    /// cannot render a self-reported count as an authenticated one; the
    /// buckets are disjoint, so summing them is the combined denominator.
    attribution_split: Vec<Value>,
    /// What each grouped figure above covers, keyed by its payload field.
    coverage: BTreeMap<&'static str, FigureCoverage>,
}

/// Callable tool calls the failure tables leave out with their whole tool.
#[derive(Default)]
struct LeftOutCalls {
    unnamed: i64,
    diagnostic: i64,
}

impl LeftOutCalls {
    /// `compared` successful and failed calls in `groups` groups, of which
    /// `listed` had a failure or a denial.
    fn coverage(&self, compared: i64, denied: i64, groups: u64, listed: usize) -> FigureCoverage {
        FigureCoverage::new("tool_call", records(compared), groups)
            .excluding(NO_TOOL_NAME, records(self.unnamed))
            .excluding(DIAGNOSTIC_SURFACE, records(self.diagnostic))
            .excluding("denied", records(denied))
            .omitting("no_failure", groups.saturating_sub(listed as u64))
    }

    /// Count `calls` as left out when `tool` cannot be listed.
    fn take(&mut self, tool: &str, calls: i64) -> bool {
        if !is_named_tool(tool) {
            self.unnamed += calls;
        } else if is_failure_only_diagnostic_surface(tool) {
            self.diagnostic += calls;
        } else {
            return false;
        }
        true
    }
}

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
                let bundle = build_audit_summary_bundle(*summary);
                Ok(summary_payload(&bundle, since, now, &window_json))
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

/// Stable JSON fields for a computed bundle. `denial_threshold` is request
/// echo, not part of the scan, so the handler stamps it after the memo hit.
fn summary_payload(
    bundle: &AuditSummaryBundle,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    window: &str,
) -> Value {
    let sparkline = build_sparkline(since, now, &bundle.buckets);
    let denials = bundle.sql_denied + bundle.v2_denials;
    json!({
        "events": bundle.total,
        "denials": denials,
        "denials_sql": bundle.sql_denied,
        "denials_v2": bundle.v2_denials,
        // ORB-10871: raw failed rows and grouped incidents are reported as two
        // separate numbers over the same window, so neither is mistaken for
        // the other. `failed_events` is the forensic count; `failure_incidents`
        // is how many distinct problems those rows represent.
        "failed_events": bundle.failed_events,
        "failure_incidents": bundle.failure_incidents,
        // All counts derived from the incident scan share this coverage,
        // while `events` is the uncapped SQL total for the window.
        "failure_incidents_truncated": bundle.failure_incidents_truncated,
        "failure_incidents_scan_limit": ROLLUP_SCAN_LIMIT,
        "failure_incidents_by_class": bundle.failure_incidents_by_class,
        "failed_events_by_class": bundle.failed_events_by_class,
        "affected_runs_by_class": bundle.affected_runs_by_class,
        "failure_categories": bundle.failure_categories,
        "affected_run_count": bundle.affected_run_count,
        "job_run_lifecycle_failures": bundle.job_run_lifecycle_failures,
        "job_run_lifecycle_incidents": bundle.job_run_lifecycle_incidents,
        "job_run_lifecycle_label": JOB_RUN_LIFECYCLE_LABEL,
        "lifecycle_diagnostic_events": bundle.lifecycle_diagnostic_events,
        "lifecycle_diagnostic_incidents": bundle.lifecycle_diagnostic_incidents,
        "lifecycle_diagnostic_affected_run_count": bundle.lifecycle_diagnostic_affected_run_count,
        "lifecycle_diagnostic_label": LIFECYCLE_DIAGNOSTIC_LABEL,
        "failed_runs": bundle.failed_runs,
        "active_long_runs": bundle.active_long_runs,
        "caller_reports": bundle.caller_reports,
        "sparkline": sparkline,
        "since": since.to_rfc3339(),
        "window": window,
        "failures_by_tool": bundle.failures_by_tool,
        "duration_by_tool": bundle.duration_by_tool,
        "failure_rate_by_tool": bundle.failure_rate_by_tool,
        "tool_call_failure_rate": bundle.tool_call_failure_rate,
        "tool_call_failures_by_tool": bundle.tool_call_failures_by_tool,
        "tool_call_failures_by_model": bundle.tool_call_failures_by_model,
        "actor_split": bundle.actor_split,
        "attribution_split": bundle.attribution_split,
        "coverage": bundle.coverage,
    })
}

/// Project the `app::audit` summary read model into the dashboard bundle.
fn build_audit_summary_bundle(summary: AuditSummary) -> AuditSummaryBundle {
    let AuditSummary {
        total,
        policy,
        incidents,
        failed_runs,
        active_long_runs,
        caller_reports,
        buckets,
        tool_aggs,
        tool_model_aggs,
        actor_aggs,
        attribution_aggs,
        duration_by_tool,
        duration_coverage,
    } = summary;
    let sql_denied = policy.sql_denied;
    let v2_denials = policy.v2_denied;

    // The incident scan is capped; the per-tool aggregates are not.
    let unscanned_events = tool_aggs
        .iter()
        .map(|tool| records(tool.failures + tool.denials))
        .sum::<u64>()
        .saturating_sub(incidents.raw_failed_events);
    let (unexpected_by_tool, failures_coverage) =
        raw_failure_counts_by_tool(&incidents, FailureClass::Unexpected);
    let failures_coverage = failures_coverage.partial_if(unscanned_events > 0);
    let mut failures_vec: Vec<_> = unexpected_by_tool
        .iter()
        .map(|(tool, count)| {
            json!({
                "tool": tool,
                "count": count,
                "class": FailureClass::Unexpected.as_str(),
            })
        })
        .collect();
    failures_vec.sort_by_key(|v| std::cmp::Reverse(v["count"].as_i64().unwrap_or(0)));
    failures_vec.truncate(RANKING_ROW_LIMIT);

    let duration_vec = duration_by_tool
        .into_iter()
        .map(|entry| {
            json!({
                "tool": entry.tool,
                "count": entry.count,
                "avg": entry.avg,
                "p95": entry.p95,
            })
        })
        .collect();

    let rate_coverage = unexpected_rate_coverage(
        &tool_aggs,
        &unexpected_by_tool,
        &scanned_events_by_tool(&incidents),
    );
    let mut rate_vec: Vec<_> = tool_aggs
        .iter()
        .filter_map(|t| {
            let unexpected_failures = unexpected_by_tool.get(&t.tool_name).copied().unwrap_or(0);
            let comparison_population = t.successes + unexpected_failures;
            if unexpected_rate_exclusion(t, unexpected_failures).is_some() {
                return None;
            }
            let rate = unexpected_failures as f64 / comparison_population as f64;
            Some(json!({
                "tool": t.tool_name,
                "rate": rate,
                "failures": unexpected_failures,
                "successes": t.successes,
                "total": comparison_population,
                "denominator": "successful + unexpected failed calls",
            }))
        })
        .collect();
    rate_vec.sort_by(|a, b| {
        b["rate"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&a["rate"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    rate_vec.truncate(RANKING_ROW_LIMIT);

    let (tool_call_failure_rate, tool_call_failures_by_tool, by_tool_coverage) =
        callable_tool_call_failure_stats(&tool_aggs);
    let (tool_call_failures_by_model, by_model_coverage) =
        callable_tool_call_failures_by_model(&tool_model_aggs);

    let actor_vec: Vec<_> = actor_aggs
        .iter()
        .map(|a| {
            json!({
                "label": a.actor,
                "kind": a.kind,
                "vendor": a.vendor,
                "family": a.family,
                "count": a.total,
                "mcp": a.mcp,
                "cli": a.cli,
            })
        })
        .collect();

    let attribution_vec: Vec<_> = attribution_aggs
        .iter()
        .map(|a| {
            json!({
                "label": a.actor,
                "attribution": a.attribution,
                // Redundant with `attribution`, but a chart legend that only
                // reads `label` still says which half of the split it is in.
                "verified": a.attribution.is_authenticated(),
                "count": a.total,
                "failed": a.failed,
                "mcp": a.mcp,
                "cli": a.cli,
            })
        })
        .collect();

    let failure_categories = failure_category_summaries(&incidents);

    let coverage = BTreeMap::from([
        ("failures_by_tool", failures_coverage),
        ("duration_by_tool", duration_coverage),
        ("failure_rate_by_tool", rate_coverage),
        ("tool_call_failures_by_tool", by_tool_coverage),
        ("tool_call_failures_by_model", by_model_coverage),
        (
            "actor_split",
            FigureCoverage::new(
                "audit_event",
                actor_aggs.iter().map(|row| records(row.total)).sum(),
                actor_aggs.len() as u64,
            ),
        ),
        (
            "attribution_split",
            FigureCoverage::new(
                "tool_call",
                attribution_aggs.iter().map(|row| row.total).sum(),
                attribution_aggs.len() as u64,
            ),
        ),
        (
            "failed_events_by_class",
            FigureCoverage::new(
                "failed_event",
                incidents.raw_failed_events,
                incidents.raw_events_by_class.len() as u64,
            )
            .excluding(NOT_SCANNED, unscanned_events),
        ),
        // A run whose failures fall in several classes counts in each.
        (
            "affected_runs_by_class",
            FigureCoverage::new(
                "run",
                incidents.affected_run_count,
                incidents.affected_runs_by_class.len() as u64,
            )
            .overlapping()
            .partial_if(unscanned_events > 0),
        ),
    ]);

    AuditSummaryBundle {
        total,
        sql_denied,
        v2_denials,
        failed_events: incidents.raw_failed_events,
        failure_incidents: incidents.incident_count(),
        failure_incidents_truncated: incidents.truncated,
        failure_incidents_by_class: incidents.incidents_by_class,
        failed_events_by_class: incidents.raw_events_by_class,
        affected_runs_by_class: incidents.affected_runs_by_class,
        failure_categories,
        affected_run_count: incidents.affected_run_count,
        job_run_lifecycle_failures: incidents.job_run_lifecycle_events,
        job_run_lifecycle_incidents: incidents.job_run_lifecycle_incidents,
        lifecycle_diagnostic_events: incidents.lifecycle_diagnostic_events,
        lifecycle_diagnostic_incidents: incidents.lifecycle_diagnostic_incidents,
        lifecycle_diagnostic_affected_run_count: incidents.lifecycle_diagnostic_affected_run_count,
        failed_runs,
        active_long_runs,
        caller_reports,
        buckets,
        failures_by_tool: failures_vec,
        duration_by_tool: duration_vec,
        failure_rate_by_tool: rate_vec,
        tool_call_failure_rate,
        tool_call_failures_by_tool,
        tool_call_failures_by_model,
        actor_split: actor_vec,
        attribution_split: attribution_vec,
        coverage,
    }
}

/// Counts raw incident evidence by tool for one class. This deliberately uses
/// the existing incident classifier instead of maintaining a second list of
/// expected/diagnostic message rules in the dashboard API. The coverage counts
/// the class's events that name no callable tool.
fn raw_failure_counts_by_tool(
    report: &FailureIncidentReport,
    class: FailureClass,
) -> (BTreeMap<String, i64>, FigureCoverage) {
    let mut counts = BTreeMap::new();
    let mut unnamed = 0;
    let mut diagnostic = 0;
    for event in report
        .incidents
        .iter()
        .filter(|incident| incident.class == class)
        .flat_map(|incident| &incident.events)
    {
        let Some(tool) = event
            .tool_name
            .as_deref()
            .filter(|tool| is_named_tool(tool))
        else {
            unnamed += 1;
            continue;
        };
        if is_failure_only_diagnostic_surface(tool) {
            diagnostic += 1;
            continue;
        }
        *counts.entry(tool.to_string()).or_insert(0) += 1;
    }
    let coverage = FigureCoverage::new(
        "unexpected_failure",
        counts.values().copied().map(records).sum(),
        counts.len() as u64,
    )
    .excluding(NO_TOOL_NAME, unnamed)
    .excluding(DIAGNOSTIC_SURFACE, diagnostic)
    .omitting(ROW_LIMIT_CUT, past_limit(counts.len()));
    (counts, coverage)
}

/// A SQL count, which is never negative, as a record count.
fn records(count: i64) -> u64 {
    u64::try_from(count).unwrap_or(0)
}

fn past_limit(groups: usize) -> u64 {
    groups.saturating_sub(RANKING_ROW_LIMIT) as u64
}

/// Why the unexpected-failure rate ranking leaves a tool out, or `None` when
/// it ranks the tool. A tool left out takes the first reason that applies.
fn unexpected_rate_exclusion(
    tool: &AuditToolAggregate,
    unexpected_failures: i64,
) -> Option<&'static str> {
    if !is_named_tool(&tool.tool_name) {
        Some(NO_TOOL_NAME)
    } else if is_failure_only_diagnostic_surface(&tool.tool_name) {
        Some(DIAGNOSTIC_SURFACE)
    } else if tool.mcp_total + tool.cli_total == 0 {
        Some(NOT_CALLABLE)
    } else if unexpected_failures == 0 {
        Some(NO_UNEXPECTED_FAILURE)
    } else if tool.successes == 0 {
        Some(NO_SUCCESS)
    } else if tool.successes + unexpected_failures < 5 {
        Some(BELOW_MINIMUM_CALLS)
    } else {
        None
    }
}

/// Failed and denied events the incident scan read, by the tool they name.
fn scanned_events_by_tool(report: &FailureIncidentReport) -> BTreeMap<&str, u64> {
    let mut counts = BTreeMap::new();
    for tool in report
        .incidents
        .iter()
        .flat_map(|incident| &incident.events)
        .filter_map(|event| event.tool_name.as_deref())
    {
        *counts.entry(tool).or_insert(0) += 1;
    }
    counts
}

/// Every audit event of the window, placed under a ranked tool as a
/// comparable call or left out: with its whole tool, or as another outcome of
/// a ranked tool, or as one the incident scan did not read.
fn unexpected_rate_coverage(
    tools: &[AuditToolAggregate],
    unexpected_by_tool: &BTreeMap<String, i64>,
    scanned_by_tool: &BTreeMap<&str, u64>,
) -> FigureCoverage {
    let mut comparable = 0;
    let mut ranked = 0;
    let mut excluded = BTreeMap::from(RATE_EXCLUSIONS.map(|reason| (reason, 0)));
    for tool in tools {
        let unexpected = unexpected_by_tool
            .get(&tool.tool_name)
            .copied()
            .unwrap_or(0);
        let unscanned = records(tool.failures + tool.denials).saturating_sub(
            scanned_by_tool
                .get(tool.tool_name.as_str())
                .copied()
                .unwrap_or(0),
        );
        match unexpected_rate_exclusion(tool, unexpected) {
            // An unread event could change either answer.
            Some(NO_UNEXPECTED_FAILURE | BELOW_MINIMUM_CALLS) if unscanned > 0 => {
                *excluded.entry(TOOL_NOT_SCANNED).or_default() += records(tool.total);
            }
            Some(reason) => *excluded.entry(reason).or_default() += records(tool.total),
            None => {
                let calls = tool.successes + unexpected;
                ranked += 1;
                comparable += records(calls);
                *excluded.entry(NOT_SCANNED).or_default() += unscanned;
                *excluded.entry(OTHER_OUTCOME).or_default() +=
                    records(tool.total - calls).saturating_sub(unscanned);
            }
        }
    }
    let coverage = FigureCoverage::new("audit_event", comparable, ranked as u64)
        .omitting(ROW_LIMIT_CUT, past_limit(ranked));
    excluded
        .into_iter()
        .fold(coverage, |coverage, (reason, count)| {
            coverage.excluding(reason, count)
        })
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

/// SQL aggregates fold NULL `tool_name` into `"unknown"`. That bucket is not
/// a tool: those rows are job-run lifecycle events and must not enter tool
/// denominators or rates.
fn is_named_tool(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty() && trimmed != "unknown"
}

/// Raw callable-tool failure rate for the audit-summary pane.
///
/// Counts `command = tool`, `subcommand IN ('run', 'run-mcp')` rows on named, non-diagnostic
/// surfaces. The numerator is `status = failure` (expected negatives included);
/// the denominator is success + failure, with denied rows reported separately.
/// Unexpected counts use the same classifier as the incident card. Every tool
/// with at least one failure or denial is listed — unlike unexpected
/// `failure_rate_by_tool`, this is not
/// sample-size gated and is not truncated.
fn callable_tool_call_failure_stats(
    tool_aggs: &[AuditToolAggregate],
) -> (Value, Vec<Value>, FigureCoverage) {
    let mut failed: i64 = 0;
    let mut total: i64 = 0;
    let mut unexpected: i64 = 0;
    let mut denied: i64 = 0;
    let mut by_tool = Vec::new();
    let mut left_out = LeftOutCalls::default();
    let mut tools: u64 = 0;
    for tool in tool_aggs {
        let calls = tool.mcp_total + tool.cli_total;
        if left_out.take(&tool.tool_name, calls) {
            continue;
        }
        tools += u64::from(calls > 0);
        let tool_total = tool.mcp_total + tool.cli_total - tool.callable_denials;
        let tool_failed = tool.mcp_failures + tool.cli_failures;
        failed += tool_failed;
        total += tool_total;
        unexpected += tool.callable_unexpected_failures;
        denied += tool.callable_denials;
        if tool_failed > 0 || tool.callable_denials > 0 {
            let rate = if tool_total > 0 {
                tool_failed as f64 / tool_total as f64
            } else {
                0.0
            };
            by_tool.push(json!({
                "tool": tool.tool_name,
                "failed": tool_failed,
                "total": tool_total,
                "rate": rate,
                "unexpected": tool.callable_unexpected_failures,
                "denied": tool.callable_denials,
            }));
        }
    }
    by_tool.sort_by(|a, b| {
        b["failed"]
            .as_i64()
            .unwrap_or(0)
            .cmp(&a["failed"].as_i64().unwrap_or(0))
            .then_with(|| {
                a["tool"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["tool"].as_str().unwrap_or(""))
            })
    });
    let rate = if total > 0 {
        failed as f64 / total as f64
    } else {
        0.0
    };
    let coverage = left_out.coverage(total, denied, tools, by_tool.len());
    (
        json!({
            "failed": failed,
            "total": total,
            "rate": rate,
            "unexpected": unexpected,
            "denied": denied,
            "denominator": "successful + failed callable tool calls (run + run-mcp); denied excluded",
        }),
        by_tool,
        coverage,
    )
}

/// Callable failures split by server-derived model. Denied rows stay out of
/// `total` and `rate`, matching [`callable_tool_call_failure_stats`]. Rows
/// with neither a failure nor a denial are omitted. The per-tool card is
/// unchanged.
fn callable_tool_call_failures_by_model(
    rows: &[AuditToolModelAggregate],
) -> (Vec<Value>, FigureCoverage) {
    let mut by_model = Vec::new();
    let mut left_out = LeftOutCalls::default();
    let mut compared = 0;
    let mut denied = 0;
    let mut groups = 0;
    for row in rows {
        if left_out.take(&row.tool_name, row.successes + row.failures + row.denials) {
            continue;
        }
        groups += 1;
        compared += row.successes + row.failures;
        denied += row.denials;
        if row.failures == 0 && row.denials == 0 {
            continue;
        }
        let total = row.successes + row.failures;
        let rate = if total > 0 {
            row.failures as f64 / total as f64
        } else {
            0.0
        };
        by_model.push(json!({
            "tool": row.tool_name,
            "model": row.model,
            "failed": row.failures,
            "total": total,
            "rate": rate,
            "unexpected": row.unexpected_failures,
            "denied": row.denials,
        }));
    }
    by_model.sort_by(|left, right| {
        right["failed"]
            .as_i64()
            .unwrap_or(0)
            .cmp(&left["failed"].as_i64().unwrap_or(0))
            .then_with(|| {
                left["model"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(right["model"].as_str().unwrap_or(""))
            })
            .then_with(|| {
                left["tool"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(right["tool"].as_str().unwrap_or(""))
            })
    });
    let coverage = left_out.coverage(compared, denied, groups, by_model.len());
    (by_model, coverage)
}
