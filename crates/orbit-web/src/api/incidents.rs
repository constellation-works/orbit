//! `GET /api/audit/incidents` — grouped failure incidents [ORB-10871].
//!
//! The dashboard used to read raw failed audit rows as a failure count, so one
//! repeated refusal burst rendered as hundreds of independent quality
//! failures. This endpoint reports the incident view *alongside* its raw
//! denominators — never instead of them — so a scorecard can say "N incidents
//! collapsed from M failed events of T events in the last 24h" without either
//! number being inferred.
//!
//! Every incident carries all raw row ids in `event_ids`, with a bounded
//! newest-first `events` preview and an exact `events_omitted` count. Root
//! samples and propagation links are retained. The raw Audit view and its
//! exports stay the authority on complete evidence; the preview never changes
//! the grouped population or its denominators.

use axum::extract::{Path, Query};
use axum::response::{IntoResponse, Json, Response};
use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_core::app::audit::{self, Command, Outcome};
use orbit_types::telemetry::incident::{
    FailureClass, FailureIncident, FailureIncidentQuery, FailureIncidentReport, IncidentEventRef,
    JOB_RUN_LIFECYCLE_LABEL, LIFECYCLE_DIAGNOSTIC_LABEL, PropagationLink,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    DEFAULT_SUMMARY_WINDOW, HISTORY_MAX_LIMIT, bad_request, blocking, bounded_limit,
    map_runtime_error, message_excerpt, not_found, server_error,
};
use crate::api::helpers;
use crate::parse::parse_since;
use crate::state::Ws;

/// Default number of incidents returned. Incidents are already a collapsed
/// view, so a page this size covers far more raw evidence than the same number
/// of audit rows would.
const INCIDENTS_DEFAULT_LIMIT: usize = 50;

/// Full references repeated in a polled incident row. The complete ID list
/// keeps exact raw-audit drilldowns independent of this preview bound.
const INCIDENT_EVENT_PREVIEW_LIMIT: usize = 5;

/// Scan cap for the audit-summary rollups, which only need counts. Held
/// well below the store default so a header tile can never become the slowest
/// query on the page.
pub(super) const ROLLUP_SCAN_LIMIT: usize = HISTORY_MAX_LIMIT * 50;

/// `?since=<24h|7d|RFC3339>&class=<deferred|denied|diagnostic|expected|unexpected>&limit=`.
#[derive(Debug, Default, Deserialize)]
pub(super) struct IncidentsQuery {
    #[serde(default)]
    pub(super) since: Option<String>,
    #[serde(default)]
    pub(super) class: Option<String>,
    #[serde(default)]
    pub(super) role: Option<String>,
    #[serde(default)]
    pub(super) limit: Option<usize>,
}

pub(super) async fn list_failure_incidents(
    Ws(runtime): Ws,
    Query(query): Query<IncidentsQuery>,
) -> Response {
    let raw_since = query
        .since
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_SUMMARY_WINDOW)
        .to_string();
    // `all` is the shared dashboard window's lifetime setting; it is a valid
    // scope here (no cutoff), not a malformed duration.
    let since = if raw_since == "all" {
        None
    } else {
        match parse_since(&raw_since) {
            Ok(since) => Some(since),
            Err(e) => return map_runtime_error(e),
        }
    };
    let class_filter = match query
        .class
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => match parse_class(value) {
            Some(class) => Some(class),
            None => {
                return bad_request(format!(
                    "unknown failure class: {value} (expected deferred, denied, diagnostic, expected, or unexpected)"
                ));
            }
        },
        None => None,
    };
    let limit = bounded_limit(query.limit, INCIDENTS_DEFAULT_LIMIT);
    let role = query.role.filter(|role| !role.is_empty());

    let runtime_clone = runtime.clone();
    let incident_query = FailureIncidentQuery {
        since,
        role: role.clone(),
        ..Default::default()
    };
    // The grouping scan and the window's event count are synchronous SQLite
    // reads; keep them off the async executor. The count is only the
    // denominator: `audit_event_stats` would also sort every duration in the
    // window to compute a percentile this payload does not return.
    let bundle = match helpers::blocking_join("failure incident aggregation", move || {
        let Outcome::FailureIncidents {
            report,
            total_events,
        } = audit::exec(&runtime_clone, Command::FailureIncidents(incident_query))?
        else {
            return Err(OrbitError::Execution("expected failure incidents".into()));
        };
        Ok((report, total_events))
    })
    .await
    {
        Ok(Ok(bundle)) => bundle,
        Ok(Err(e)) => return server_error(e),
        Err(response) => return *response,
    };
    let (report, total_events) = bundle;

    Json(incidents_payload(
        &report,
        &raw_since,
        since,
        total_events,
        class_filter,
        limit,
        role.as_deref(),
    ))
    .into_response()
}

/// `GET /api/audit/events/:id/message`: one audit row's full failure
/// message, redacted like the incidents feed. The feed bounds each message to
/// `LIST_MESSAGE_MAX_BYTES`; the detail panel fetches this for a
/// `truncated` one. The lookup reads the same store, unscoped, as the
/// incident grouping it serves.
pub(super) async fn incident_event_message(Ws(runtime): Ws, Path(id): Path<i64>) -> Response {
    if id <= 0 {
        return bad_request("id must be a positive audit row ID".to_string());
    }
    match blocking("audit event message", move || {
        let Outcome::Events(events) = audit::exec(&runtime, Command::EventById(id))? else {
            return Err(OrbitError::Execution("expected audit events".into()));
        };
        Ok(events)
    })
    .await
    {
        Ok(events) => match events.into_iter().next() {
            Some(event) => Json(json!({
                "id": event.id,
                "message": event.error_message.as_deref().map(redact_all),
            }))
            .into_response(),
            None => not_found(format!("audit event not found: {id}")),
        },
        Err(response) => *response,
    }
}

fn parse_class(raw: &str) -> Option<FailureClass> {
    FailureClass::ALL
        .into_iter()
        .find(|class| class.as_str() == raw)
}

/// Projects a report into the dashboard payload.
///
fn incidents_payload(
    report: &FailureIncidentReport,
    window: &str,
    since: Option<DateTime<Utc>>,
    total_events: i64,
    class_filter: Option<FailureClass>,
    limit: usize,
    role: Option<&str>,
) -> Value {
    let selected: Vec<&FailureIncident> = report
        .incidents
        .iter()
        .filter(|incident| class_filter.is_none_or(|class| incident.class == class))
        .collect();
    let shown: Vec<Value> = selected
        .iter()
        .take(limit)
        .map(|incident| incident_to_json(incident))
        .collect();
    let selected_class = class_filter.map(FailureClass::as_str);
    let matching_raw_event_count = selected_class.map_or(report.raw_failed_events, |class| {
        report.raw_events_by_class.get(class).copied().unwrap_or(0)
    });
    let matching_affected_run_count = selected_class.map_or(report.affected_run_count, |class| {
        report
            .affected_runs_by_class
            .get(class)
            .copied()
            .unwrap_or(0)
    });

    json!({
        "window": window,
        "since": since.map(|since| since.to_rfc3339()),
        "role": role,
        "class": class_filter.map(FailureClass::as_str),
        // Denominators. Every count the UI renders states what it is out of:
        // incidents collapse failed events, failed events sit inside all
        // events, and all of it is scoped to `window`.
        "total_events": total_events,
        "raw_failed_events": report.raw_failed_events,
        "incident_count": report.incident_count(),
        "affected_run_count": report.affected_run_count,
        "job_run_lifecycle_events": report.job_run_lifecycle_events,
        "job_run_lifecycle_incidents": report.job_run_lifecycle_incidents,
        "job_run_lifecycle_label": JOB_RUN_LIFECYCLE_LABEL,
        "lifecycle_diagnostic_events": report.lifecycle_diagnostic_events,
        "lifecycle_diagnostic_incidents": report.lifecycle_diagnostic_incidents,
        "lifecycle_diagnostic_affected_run_count": report.lifecycle_diagnostic_affected_run_count,
        "lifecycle_diagnostic_label": LIFECYCLE_DIAGNOSTIC_LABEL,
        "matching_incident_count": selected.len(),
        "matching_raw_event_count": matching_raw_event_count,
        "matching_affected_run_count": matching_affected_run_count,
        "shown_incident_count": shown.len(),
        "limit": limit,
        "raw_events_by_class": report.raw_events_by_class,
        "incidents_by_class": report.incidents_by_class,
        "affected_runs_by_class": report.affected_runs_by_class,
        "failure_categories": failure_category_summaries(report),
        "class_labels": FailureClass::ALL
            .into_iter()
            .map(|class| (class.as_str().to_string(), json!(class.label())))
            .collect::<serde_json::Map<_, _>>(),
        "truncated": report.truncated,
        "incidents": shown,
    })
}

/// One canonical projection for the mutually exclusive failure classes.
/// Both summary endpoints use it so their labels and denominators cannot
/// drift apart.
pub(super) fn failure_category_summaries(report: &FailureIncidentReport) -> Value {
    let mut categories = serde_json::Map::new();
    for class in FailureClass::ALL {
        let key = class.as_str();
        categories.insert(
            key.to_string(),
            json!({
                "label": class.label(),
                "incidents": report.incidents_by_class.get(key).copied().unwrap_or(0),
                "raw_events": report.raw_events_by_class.get(key).copied().unwrap_or(0),
                "affected_runs": report.affected_runs_by_class.get(key).copied().unwrap_or(0),
            }),
        );
    }
    Value::Object(categories)
}

/// Every `message` below is bounded to `LIST_MESSAGE_MAX_BYTES`: one long
/// failure was copied into the incident, each of its events and samples, and
/// every propagation link [ORB-15527]. An object whose message was cut
/// carries `truncated: true`, and an incident names in `message_event_id` the
/// audit row its message came from, for [`incident_event_message`].
/// A stored ellipsis-cut root is recovered from a complete matching audit
/// message across all event references before the message and preview caps.
/// Only the newest [`INCIDENT_EVENT_PREVIEW_LIMIT`] full event references are
/// repeated; `event_ids` preserves every row for explicit raw-audit access.
fn incident_to_json(incident: &FailureIncident) -> Value {
    let mut message_text = incident.message.as_deref();
    let mut message_event_id = message_text.and_then(|message| {
        incident
            .events
            .iter()
            .find(|event| event.message.as_deref() == Some(message))
            .map(|event| event.id)
    });
    if let Some(stem) = message_text.and_then(ellipsis_cut_message_stem)
        && let Some(event) = incident.events.iter().find(|event| {
            event.message.as_deref().is_some_and(|message| {
                let message = message.trim();
                message.len() > stem.len()
                    && message.starts_with(stem)
                    && ellipsis_cut_message_stem(message).is_none()
            })
        })
    {
        message_text = event.message.as_deref();
        message_event_id = Some(event.id);
    }
    let message = message_text.map(message_excerpt);
    json!({
        "incident_id": incident.incident_id,
        "signature": redact_all(&incident.signature),
        "class": incident.class.as_str(),
        "class_label": incident.class.label(),
        "actor": incident.role,
        "surface": incident.surface,
        "activity_id": incident.activity_id,
        "message": message.as_ref().map(|message| &message.text),
        "truncated": message.as_ref().is_some_and(|message| message.truncated),
        "message_event_id": message_event_id,
        "event_count": incident.event_count,
        "root_event_count": incident.root_event_count,
        "propagated_event_count": incident.propagated_event_count(),
        "first_ts": incident.first_ts.to_rfc3339(),
        "last_ts": incident.last_ts.to_rfc3339(),
        "run_ids": incident.run_ids,
        "task_ids": incident.task_ids,
        "has_tool_identity": incident.has_tool_identity,
        "sample_events": incident
            .sample_events
            .iter()
            .map(event_ref_to_json)
            .collect::<Vec<_>>(),
        "events": incident
            .events
            .iter()
            .take(INCIDENT_EVENT_PREVIEW_LIMIT)
            .map(event_ref_to_json)
            .collect::<Vec<_>>(),
        "events_omitted": incident.events.len().saturating_sub(INCIDENT_EVENT_PREVIEW_LIMIT),
        "event_ids": incident.events.iter().map(|event| event.id).collect::<Vec<_>>(),
        "propagation": incident
            .propagation
            .iter()
            .map(propagation_to_json)
            .collect::<Vec<_>>(),
        // [ORB-15434] Incidents sharing `cause.key` are one problem seen at
        // several surfaces; `basis` names the evidence that grouped them.
        "cause": {
            "key": incident.cause.key,
            "label": redact_all(&incident.cause.label),
            "basis": incident.cause.basis.as_str(),
        },
    })
}

fn ellipsis_cut_message_stem(message: &str) -> Option<&str> {
    let message = message.trim();
    message
        .strip_suffix('…')
        .or_else(|| message.strip_suffix("..."))
}

fn event_ref_to_json(event: &IncidentEventRef) -> Value {
    let message = event.message.as_deref().map(message_excerpt);
    json!({
        "id": event.id,
        "ts": event.ts.to_rfc3339(),
        "execution_id": event.execution_id,
        "status": event.status,
        "actor": event.role,
        "surface": event.surface,
        "run_id": event.run_id,
        "task_id": event.task_id,
        "tool": event.tool_name,
        "activity_id": event.activity_id,
        "message": message.as_ref().map(|message| &message.text),
        "truncated": message.as_ref().is_some_and(|message| message.truncated),
    })
}

fn propagation_to_json(link: &PropagationLink) -> Value {
    let message = link.message.as_deref().map(message_excerpt);
    json!({
        "signature": redact_all(&link.signature),
        "surface": link.surface,
        "activity_id": link.activity_id,
        "event_count": link.event_count,
        "first_ts": link.first_ts.to_rfc3339(),
        "last_ts": link.last_ts.to_rfc3339(),
        "message": message.as_ref().map(|message| &message.text),
        "truncated": message.as_ref().is_some_and(|message| message.truncated),
        "sample_events": link
            .sample_events
            .iter()
            .map(event_ref_to_json)
            .collect::<Vec<_>>(),
    })
}
