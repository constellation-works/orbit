use super::{
    AuditActorAggregate, AuditAttributionAggregate, AuditStats, AuditToolAggregate,
    AuditToolModelAggregate, BTreeMap, DateTime, FailureIncidentQuery, FailureIncidentReport,
    OrbitError, Stored, Utc, incident, infer_agent_family_from_model, normalize_attribution_label,
};

/// Decision counts shared by the audit CLI and dashboard KPI.
pub struct AuditPolicyDenialStats {
    /// Canonical SQLite capability and policy decisions.
    pub sql_denied: i64,
    /// Policy decisions in the workspace's v2 audit envelope.
    pub v2_denied: i64,
    /// Combined decisions by operation.
    pub by_operation: Vec<(String, i64)>,
}

pub fn audit_event_stats(
    rt: &Stored,
    since: Option<DateTime<Utc>>,
    tool: Option<String>,
) -> Result<AuditStats, OrbitError> {
    let snapshot = rt.stores().host_store().read()?;
    let audit = snapshot.audit_event();
    let (total, success_count, failure_count, denied_count, avg_duration_ms, max_duration_ms) =
        audit.stats(since.as_ref(), tool.as_deref())?;

    let durations = audit.durations(since.as_ref(), tool.as_deref())?;

    let p95_duration_ms = compute_p95(&durations);
    let caller_reports = snapshot
        .caller_report()
        .count(since.as_ref(), tool.as_deref())?;

    Ok(AuditStats {
        total,
        success_count,
        failure_count,
        denied_count,
        avg_duration_ms,
        p95_duration_ms,
        max_duration_ms,
        caller_reports,
    })
}

/// Audit events in `since`'s window, or every stored event when `since`
/// is `None`.
///
/// This is [`AuditStats::total`] without the duration samples
/// [`audit_event_stats`] reads and sorts to compute a percentile.
pub fn audit_event_count(rt: &Stored, since: Option<DateTime<Utc>>) -> Result<i64, OrbitError> {
    rt.stores()
        .host_store()
        .read()?
        .audit_event()
        .count(since.as_ref())
}

/// Hourly count buckets `(rfc3339_hour_start, count)` for audit events at or
/// after `since`. Empty hours are NOT in the result; callers must zero-fill
/// when rendering a sparkline that needs every bucket.
pub fn audit_event_hourly_buckets(
    rt: &Stored,
    since: &DateTime<Utc>,
) -> Result<Vec<(String, i64)>, OrbitError> {
    rt.stores()
        .host_store()
        .read()?
        .audit_event()
        .hourly_buckets(since)
}

/// Canonical SQLite capability/policy decisions by operation, excluding
/// coordination and settlement refusals and duplicate invocation evidence.
pub fn audit_denials_by_operation(
    rt: &Stored,
    since: Option<&DateTime<Utc>>,
) -> Result<Vec<(String, i64)>, OrbitError> {
    const EXCLUDED_TOOLS: &[&str] = &[
        "orbit.task.locks.reserve",
        "orbit.workspace.claim.acquire",
        "orbit.workspace.claim.release",
        "orbit.drain.claim.settle",
        "orbit.drain.claim.effort",
        "orbit.drain.claim.observe",
    ];
    rt.stores()
        .host_store()
        .read()?
        .audit_event()
        .denials_by_operation(since, EXCLUDED_TOOLS)
}

/// Shared policy-denial population for the dashboard and audit CLI.
/// `AuditStats::denied_count` also counts coordination and protocol refusals.
pub fn audit_policy_denial_stats(
    rt: &Stored,
    since: Option<&DateTime<Utc>>,
) -> Result<AuditPolicyDenialStats, OrbitError> {
    audit_policy_denial_stats_for_tool(rt, since, None)
}

/// Shared policy-denial population, optionally narrowed to one stored
/// operation name so `Command::Stats --tool` describes the same population
/// as the totals above it.
///
/// The authorization row names its operation in `target_id` on every surface,
/// and a governed tool's operation ID *is* its tool name, so an exact match on
/// the normalized filter selects that operation's denials. Without the filter
/// the whole store is in scope.
pub fn audit_policy_denial_stats_for_tool(
    rt: &Stored,
    since: Option<&DateTime<Utc>>,
    tool: Option<&str>,
) -> Result<AuditPolicyDenialStats, OrbitError> {
    use orbit_store::contract::V2AuditEventFilter;
    use orbit_types::workflow::activity_job::{
        V2_DENIAL_EVENT_TYPES, V2_EVENT_TYPE_FS_CALL_DENIED, V2_EVENT_TYPE_STEP_DENIED,
    };

    let mut operations: BTreeMap<String, i64> = audit_denials_by_operation(rt, since)?
        .into_iter()
        .filter(|(operation, _)| tool.is_none_or(|target| operation == target))
        .collect();
    let sql_denied = operations.values().sum();
    let mut v2_denied = 0;
    const PAGE: usize = 1000;
    for event_type in V2_DENIAL_EVENT_TYPES {
        let mut offset = 0;
        loop {
            let events = crate::runtime::list_v2_audit_events(
                rt,
                V2AuditEventFilter {
                    since: since.copied(),
                    event_type: Some((*event_type).to_string()),
                    limit: Some(PAGE),
                    offset: Some(offset),
                    ..Default::default()
                },
            )?;
            let fetched = events.len();
            for event in events {
                let Ok(payload) = serde_json::from_str::<serde_json::Value>(&event.payload_json)
                else {
                    continue;
                };
                let operation = if *event_type == V2_EVENT_TYPE_FS_CALL_DENIED {
                    format!("fs.{}", payload["op"].as_str().unwrap_or("unknown"))
                } else if *event_type == V2_EVENT_TYPE_STEP_DENIED {
                    payload["step_id"].as_str().unwrap_or("step").to_string()
                } else {
                    payload["tool_name"]
                        .as_str()
                        .unwrap_or("unknown")
                        .to_string()
                };
                if tool.is_some_and(|target| operation != target) {
                    continue;
                }
                *operations.entry(operation).or_default() += 1;
                v2_denied += 1;
            }
            if fetched < PAGE {
                break;
            }
            offset += fetched;
        }
    }
    let mut by_operation: Vec<_> = operations.into_iter().collect();
    by_operation.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(AuditPolicyDenialStats {
        sql_denied,
        v2_denied,
        by_operation,
    })
}

/// Audited tool invocations (`failed` counts every non-success run),
/// split by how each row's identity was established [ORB-10890].
///
/// Authenticated, self-reported, and anonymous traffic are disjoint
/// buckets carrying their own `total`/`failed`, so a per-agent fail rate
/// can name the denominator it was computed over instead of quietly
/// dropping the ~92% of MCP calls Orbit cannot authenticate.
pub fn audit_tool_call_counts_by_attribution(
    rt: &Stored,
    since: Option<&DateTime<Utc>>,
) -> Result<Vec<AuditAttributionAggregate>, OrbitError> {
    rt.stores()
        .host_store()
        .read()?
        .audit_event()
        .tool_call_counts_by_attribution(since)
}

/// Per-tool aggregate of audit events at or after `since`. One row per
/// distinct `tool_name` (NULL folded into `"unknown"`), each carrying
/// `total`, `failures`, MCP/CLI surface counts, and `avg_duration_ms`.
/// Backs the audit-summary side panel.
pub fn audit_event_aggregates_by_tool(
    rt: &Stored,
    since: &DateTime<Utc>,
) -> Result<Vec<AuditToolAggregate>, OrbitError> {
    rt.stores()
        .host_store()
        .read()?
        .audit_event()
        .aggregates_by_tool(since)
}

/// Callable tool calls at or after `since`, one row per tool and
/// server-derived model. The per-tool aggregate is unchanged.
pub fn audit_event_aggregates_by_tool_model(
    rt: &Stored,
    since: &DateTime<Utc>,
) -> Result<Vec<AuditToolModelAggregate>, OrbitError> {
    rt.stores()
        .host_store()
        .read()?
        .audit_event()
        .aggregates_by_tool_model(since)
}

/// Per-canonical-actor aggregate of audit events at or after `since`
/// [ORB-10888].
///
/// Same window and same MCP-vs-CLI surface split as the raw role aggregate,
/// but grouped on the canonical actor: one agent recorded as `claude`,
/// `opus`, and `claude-opus-5` is a single row, and `kind` separates
/// synthetic and human actors from real agents without matching on the label.
pub fn audit_event_aggregates_by_actor(
    rt: &Stored,
    since: &DateTime<Utc>,
) -> Result<Vec<AuditActorAggregate>, OrbitError> {
    rt.stores()
        .host_store()
        .read()?
        .audit_event()
        .aggregates_by_actor(since)
}

/// Failure incidents grouped from the raw failed/denied audit rows in
/// `query`'s window [ORB-10871]. The report carries both the incident
/// list and the raw event denominators it was derived from, so a caller
/// never has to infer one count from the other. Raw rows are neither
/// mutated nor withheld — `list_audit_events_filtered` remains the
/// authority on evidence.
pub fn audit_failure_incidents(
    rt: &Stored,
    query: &FailureIncidentQuery,
) -> Result<FailureIncidentReport, OrbitError> {
    let (failures, truncated) = rt.sqlite_store()?.read()?.incident().failures(query)?;
    Ok(incident::build_report(&failures, truncated))
}

/// Maps a free-form audit `role` onto a canonical agent family.
pub(super) fn audit_agent_family_key(role: &str) -> String {
    let normalized = normalize_attribution_label(role, None);
    infer_agent_family_from_model(&normalized).unwrap_or(normalized)
}

/// Nearest-rank p95 over a slice of `duration_ms` values that the caller has
/// already sorted ascending. Returns 0 for an empty slice.
pub fn compute_p95(sorted_durations: &[i64]) -> i64 {
    if sorted_durations.is_empty() {
        return 0;
    }
    let idx = ((sorted_durations.len() as f64) * 0.95).ceil() as usize;
    let idx = idx.min(sorted_durations.len()) - 1;
    sorted_durations[idx]
}
