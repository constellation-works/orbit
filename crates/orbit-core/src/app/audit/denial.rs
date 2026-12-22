//! Denial evidence and its report across v2 envelopes and SQLite audit events.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{V2AuditEventFilter, V2AuditEventRow};
use orbit_types::telemetry::{AuditEvent, AuditEventStatus};
use orbit_types::workflow::activity_job::{
    V2_DENIAL_EVENT_TYPES, V2_EVENT_TYPE_FS_CALL_DENIED, V2_EVENT_TYPE_STEP_DENIED,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

use super::event;
use crate::Core;

/// Evidence kind accepted by the denials report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenialKind {
    /// Filesystem policy denial.
    Fs,
    /// Tool or step denial.
    Tool,
}

/// Denial evidence, ranked causes, and canonical policy decision counts.
#[derive(Serialize)]
pub struct DenialsReport {
    by_profile: Vec<NamedCount>,
    by_target: Vec<NamedCount>,
    by_run: Vec<RunCount>,
    by_execution: Vec<ExecutionCount>,
    by_agent: Vec<AgentCount>,
    top_causes: Vec<DenialCause>,
    recent_denials: Vec<RecentDenial>,
    total: usize,
    evidence_scan_limit: usize,
    kind: Option<DenialKind>,
    since: Option<String>,
    policy_decisions: PolicyDecisionCounts,
}

#[derive(Serialize)]
struct NamedCount {
    name: String,
    count: i64,
}

#[derive(Serialize)]
struct RunCount {
    run_id: String,
    count: i64,
}

#[derive(Serialize)]
struct ExecutionCount {
    execution_id: String,
    count: i64,
}

#[derive(Serialize)]
struct AgentCount {
    agent: String,
    count: i64,
}

#[derive(Serialize)]
struct DenialCause {
    cause: String,
    target: Option<String>,
    count: i64,
    latest_ts: Option<String>,
}

#[derive(Serialize)]
struct RecentDenial {
    kind: DenialKind,
    profile: String,
    target: String,
    run_id: Option<String>,
    job_run_id: Option<String>,
    execution_id: Option<String>,
    identity_type: &'static str,
    identity_id: Option<String>,
    agent: String,
    timestamp: Option<String>,
    #[serde(flatten)]
    diagnostics: DenialDiagnostics,
}

impl From<DenialRow> for RecentDenial {
    fn from(row: DenialRow) -> Self {
        let (identity_type, identity_id) = if let Some(job_run_id) = row.job_run_id.as_ref() {
            ("job_run", Some(job_run_id.clone()))
        } else if let Some(execution_id) = row.execution_id.as_ref() {
            ("audit_execution", Some(execution_id.clone()))
        } else {
            ("none", None)
        };
        Self {
            kind: row.kind,
            profile: row.profile,
            target: row.target,
            run_id: row.job_run_id.clone(),
            job_run_id: row.job_run_id,
            execution_id: row.execution_id,
            identity_type,
            identity_id,
            agent: row.agent,
            timestamp: row.timestamp.map(|ts| ts.to_rfc3339()),
            diagnostics: row.diagnostics,
        }
    }
}

#[derive(Serialize)]
struct PolicyDecisionCounts {
    total: i64,
    sql: i64,
    v2: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum DenialClassification {
    FsPolicy,
    ToolPolicy,
    TaskLockReserve,
    ClaimSettlementRefusal,
}

/// Denial evidence projected from a v2 envelope or a SQLite audit row.
struct DenialRow {
    kind: DenialKind,
    profile: String,
    target: String,
    job_run_id: Option<String>,
    execution_id: Option<String>,
    agent: String,
    timestamp: Option<DateTime<Utc>>,
    diagnostics: DenialDiagnostics,
}

#[derive(Serialize)]
struct DenialDiagnostics {
    denial_kind: DenialClassification,
    cause: String,
    actor: Option<String>,
    requested_task_ids: Vec<String>,
    requested_files: Vec<String>,
    conflicts: Vec<Value>,
}

impl DenialDiagnostics {
    fn new(denial_kind: DenialClassification, cause: String) -> Self {
        Self {
            denial_kind,
            cause,
            actor: None,
            requested_task_ids: Vec::new(),
            requested_files: Vec::new(),
            conflicts: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
struct CauseAggregate {
    count: i64,
    latest: Option<DateTime<Utc>>,
    targets: BTreeMap<String, i64>,
}

pub(super) fn read(
    core: &Core,
    since: Option<DateTime<Utc>>,
    kind: Option<DenialKind>,
    profile_filter: Option<&str>,
    agent_filter: Option<String>,
    scan_limit: usize,
) -> Result<DenialsReport, OrbitError> {
    let runtime = core.stored()?;
    let mut v2_events = Vec::new();
    for event_type in V2_DENIAL_EVENT_TYPES {
        v2_events.extend(crate::runtime::list_v2_audit_events(
            runtime,
            V2AuditEventFilter {
                since,
                event_type: Some((*event_type).to_string()),
                limit: Some(scan_limit),
                ..Default::default()
            },
        )?);
    }
    // Preserve the v2 scan limit before applying the agent filter. SQLite
    // filters by role in the store query.
    if let Some(agent) = agent_filter.as_deref().filter(|agent| !agent.is_empty()) {
        v2_events.retain(|event| event.agent_identity == agent);
    }
    let sqlite_events = event::list_audit_events(
        runtime,
        since,
        None,
        Some(AuditEventStatus::Denied),
        agent_filter,
        scan_limit,
    )?;
    // Decision counts use only the time window. Evidence filters do not
    // change the population shared with the audit summary and CLI.
    let decisions = event::audit_policy_denial_stats(runtime, since.as_ref())?;
    let rows = v2_events
        .iter()
        .filter_map(project_v2_loop_denial)
        .chain(sqlite_events.iter().map(sqlite_denial_row))
        .filter(|row| {
            kind.is_none_or(|want| row.kind == want)
                && profile_filter.is_none_or(|want| want.is_empty() || row.profile == want)
        })
        .collect();

    Ok(denials_report(
        rows,
        kind,
        since,
        scan_limit,
        PolicyDecisionCounts {
            total: decisions.sql_denied + decisions.v2_denied,
            sql: decisions.sql_denied,
            v2: decisions.v2_denied,
        },
    ))
}

fn denials_report(
    mut rows: Vec<DenialRow>,
    kind: Option<DenialKind>,
    since: Option<DateTime<Utc>>,
    scan_limit: usize,
    policy_decisions: PolicyDecisionCounts,
) -> DenialsReport {
    let by_profile = aggregate_by(&rows, |row| Some(&row.profile))
        .map(|(name, count)| NamedCount { name, count })
        .collect();
    let by_target = aggregate_by(&rows, |row| Some(&row.target))
        .map(|(name, count)| NamedCount { name, count })
        .collect();
    let by_run = aggregate_by(&rows, |row| row.job_run_id.as_deref())
        .map(|(run_id, count)| RunCount { run_id, count })
        .collect();
    let by_execution = aggregate_by(&rows, |row| {
        if row.job_run_id.is_none() {
            row.execution_id.as_deref()
        } else {
            None
        }
    })
    .map(|(execution_id, count)| ExecutionCount {
        execution_id,
        count,
    })
    .collect();
    let by_agent = aggregate_by(&rows, |row| Some(&row.agent))
        .map(|(agent, count)| AgentCount { agent, count })
        .collect();
    let top_causes = top_causes(&rows);
    let total = rows.len();

    rows.sort_by(|left, right| {
        right
            .timestamp
            .cmp(&left.timestamp)
            .then_with(|| left.target.cmp(&right.target))
    });
    let recent_denials = rows.into_iter().take(12).map(RecentDenial::from).collect();

    DenialsReport {
        by_profile,
        by_target,
        by_run,
        by_execution,
        by_agent,
        top_causes,
        recent_denials,
        total,
        evidence_scan_limit: scan_limit,
        kind,
        since: since.map(|ts| ts.to_rfc3339()),
        policy_decisions,
    }
}

fn aggregate_by(
    rows: &[DenialRow],
    key: impl Fn(&DenialRow) -> Option<&str>,
) -> impl Iterator<Item = (String, i64)> {
    let mut counts: BTreeMap<&str, i64> = BTreeMap::new();
    for row in rows {
        if let Some(name) = key(row).filter(|name| !name.is_empty()) {
            *counts.entry(name).or_insert(0) += 1;
        }
    }
    let mut counts: Vec<_> = counts.into_iter().collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    counts
        .into_iter()
        .map(|(name, count)| (name.to_owned(), count))
}

fn top_causes(rows: &[DenialRow]) -> Vec<DenialCause> {
    let mut by_cause: BTreeMap<&str, CauseAggregate> = BTreeMap::new();
    for row in rows {
        let cause = &row.diagnostics.cause;
        if cause.is_empty() {
            continue;
        }
        let entry = by_cause.entry(cause).or_default();
        entry.count += 1;
        if row.timestamp > entry.latest {
            entry.latest = row.timestamp;
        }
        if !row.target.is_empty() {
            *entry.targets.entry(row.target.clone()).or_insert(0) += 1;
        }
    }

    let mut causes: Vec<_> = by_cause.into_iter().collect();
    causes.sort_by(|(left_cause, left), (right_cause, right)| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| right.latest.cmp(&left.latest))
            .then_with(|| left_cause.cmp(right_cause))
    });
    causes
        .into_iter()
        .take(8)
        .map(|(cause, aggregate)| {
            let target = aggregate
                .targets
                .into_iter()
                .max_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(&left.0)))
                .map(|(target, _count)| target);
            DenialCause {
                cause: cause.to_owned(),
                target,
                count: aggregate.count,
                latest_ts: aggregate.latest.map(|ts| ts.to_rfc3339()),
            }
        })
        .collect()
}

/// Project structured v2 payload fields. Historical envelopes can omit fields.
fn project_v2_loop_denial(event: &V2AuditEventRow) -> Option<DenialRow> {
    let payload: Value = serde_json::from_str(&event.payload_json).ok()?;
    let (kind, profile, target) = match event.event_type.as_str() {
        V2_EVENT_TYPE_FS_CALL_DENIED => (
            DenialKind::Fs,
            string_field(Some(&payload), "profile").unwrap_or_default(),
            string_field(Some(&payload), "path").unwrap_or_default(),
        ),
        V2_EVENT_TYPE_STEP_DENIED => (
            DenialKind::Tool,
            "tool".to_string(),
            string_field(Some(&payload), "step_id").unwrap_or_default(),
        ),
        _ => (
            DenialKind::Tool,
            "tool".to_string(),
            string_field(Some(&payload), "tool_name").unwrap_or_default(),
        ),
    };
    let diagnostics = v2_denial_diagnostics(kind, &profile, &target);
    Some(DenialRow {
        kind,
        profile,
        target,
        job_run_id: Some(event.run_id.clone()).filter(|value| !value.is_empty()),
        execution_id: None,
        agent: event.agent_identity.clone(),
        timestamp: Some(event.ts),
        diagnostics,
    })
}

fn v2_denial_diagnostics(kind: DenialKind, profile: &str, target: &str) -> DenialDiagnostics {
    match kind {
        DenialKind::Fs => DenialDiagnostics {
            requested_files: (!target.is_empty())
                .then(|| target.to_string())
                .into_iter()
                .collect(),
            ..DenialDiagnostics::new(
                DenialClassification::FsPolicy,
                if profile.is_empty() {
                    "fs_denied"
                } else {
                    profile
                }
                .to_string(),
            )
        },
        DenialKind::Tool => DenialDiagnostics::new(
            DenialClassification::ToolPolicy,
            if target.is_empty() {
                "tool_denied"
            } else {
                target
            }
            .to_string(),
        ),
    }
}

fn sqlite_denial_row(event: &AuditEvent) -> DenialRow {
    let kind = sqlite_denial_kind(event);
    let arguments: Option<Value> = event
        .arguments_json
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok());
    let arguments = arguments.as_ref();
    let profile = sqlite_denial_profile(event, kind, arguments);
    // Historical SQLite filesystem rows may only record the denied path in
    // the error. The generic target ID can also identify a tool or operation.
    let fs_path = if kind == DenialKind::Fs {
        extract_fs_path_from_policy_message(event.error_message.as_deref())
    } else {
        None
    };
    let diagnostics =
        sqlite_denial_diagnostics(event, kind, arguments, &profile, fs_path.as_deref());
    DenialRow {
        kind,
        profile,
        target: sqlite_denial_target(event, fs_path, &diagnostics),
        job_run_id: event.job_run_id.clone().filter(|value| !value.is_empty()),
        execution_id: Some(event.execution_id.clone()).filter(|value| !value.is_empty()),
        agent: event.role.clone(),
        timestamp: Some(event.timestamp),
        diagnostics,
    }
}

fn sqlite_denial_kind(event: &AuditEvent) -> DenialKind {
    if event
        .tool_name
        .as_deref()
        .is_some_and(|name| name.starts_with("fs."))
    {
        DenialKind::Fs
    } else {
        DenialKind::Tool
    }
}

fn sqlite_denial_profile(
    event: &AuditEvent,
    kind: DenialKind,
    arguments: Option<&Value>,
) -> String {
    match kind {
        DenialKind::Fs => arguments_json_profile(arguments)
            .or_else(|| extract_fs_profile_from_policy_message(event.error_message.as_deref()))
            .unwrap_or_else(|| "workspace-boundary".to_string()),
        DenialKind::Tool => "tool".to_string(),
    }
}

fn sqlite_denial_target(
    event: &AuditEvent,
    fs_path: Option<String>,
    diagnostics: &DenialDiagnostics,
) -> String {
    if let Some(path) = fs_path {
        return path;
    }
    if matches!(
        diagnostics.denial_kind,
        DenialClassification::TaskLockReserve
    ) {
        if let Some(file) = diagnostics.requested_files.first() {
            return file.clone();
        }
        if !diagnostics.requested_task_ids.is_empty() {
            return diagnostics.requested_task_ids.join(", ");
        }
    }
    event
        .target_id
        .clone()
        .or_else(|| event.tool_name.clone())
        .or_else(|| event.subcommand.clone())
        .unwrap_or_else(|| event.command.clone())
}

fn arguments_json_profile(value: Option<&Value>) -> Option<String> {
    ["fsProfile", "fs_profile", "profile"]
        .into_iter()
        .find_map(|key| string_field(value, key))
}

fn sqlite_denial_diagnostics(
    event: &AuditEvent,
    kind: DenialKind,
    arguments: Option<&Value>,
    profile: &str,
    fs_path: Option<&str>,
) -> DenialDiagnostics {
    if is_task_lock_reserve_denial(event) {
        let conflicts = value_array_field(arguments, "conflicts");
        let cause = if conflicts.is_empty() {
            "task_lock_denied"
        } else {
            "task_lock_conflict"
        };
        return DenialDiagnostics {
            denial_kind: DenialClassification::TaskLockReserve,
            cause: cause.to_string(),
            actor: string_field(arguments, "actor"),
            requested_task_ids: string_array_field(arguments, "task_ids"),
            requested_files: string_array_field(arguments, "files"),
            conflicts,
        };
    }

    // Authorization decisions about this surface still count as capability
    // denials; a refused authorized settlement is a protocol outcome.
    if matches!(
        event.tool_name.as_deref(),
        Some("orbit.drain.claim.settle" | "orbit.drain.claim.effort" | "orbit.drain.claim.observe")
    ) && !is_capability_denial_evidence(event)
    {
        return DenialDiagnostics::new(
            DenialClassification::ClaimSettlementRefusal,
            "claim settlement protocol refusal".to_string(),
        );
    }

    match kind {
        DenialKind::Fs => DenialDiagnostics {
            requested_files: fs_path.into_iter().map(str::to_string).collect(),
            ..DenialDiagnostics::new(DenialClassification::FsPolicy, profile.to_string())
        },
        DenialKind::Tool => DenialDiagnostics::new(
            DenialClassification::ToolPolicy,
            event
                .tool_name
                .clone()
                .or_else(|| event.subcommand.clone())
                .unwrap_or_else(|| "tool_denied".to_string()),
        ),
    }
}

fn is_task_lock_reserve_denial(event: &AuditEvent) -> bool {
    (event.tool_name.as_deref() == Some("orbit.task.locks.reserve")
        || event.command == "task.locks.reserve.denied")
        && !is_capability_denial_evidence(event)
}

// Canonical authorization rows carry a command tag. Legacy wrappers only
// repeat the decision message, even when the tool also reports contention.
fn is_capability_denial_evidence(event: &AuditEvent) -> bool {
    event.command == "authorization"
        || event.error_message.as_deref().is_some_and(|message| {
            message.starts_with("operation '")
                && message.contains(" requires the `")
                && message.contains(" capability (")
        })
}

fn string_field(value: Option<&Value>, key: &str) -> Option<String> {
    value?
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn string_array_field(value: Option<&Value>, key: &str) -> Vec<String> {
    value
        .and_then(|value| value.get(key))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn value_array_field(value: Option<&Value>, key: &str) -> Vec<Value> {
    value
        .and_then(|value| value.get(key))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn extract_fs_profile_from_policy_message(message: Option<&str>) -> Option<String> {
    extract_between(message?, "under fsProfile `", "`")
}

fn extract_fs_path_from_policy_message(message: Option<&str>) -> Option<String> {
    let message = message?;
    if let Some(path) = extract_denied_for_path(message) {
        return Some(path);
    }
    extract_after_prefix(message, "path is outside workspace: ")
}

fn extract_denied_for_path(message: &str) -> Option<String> {
    let marker = " denied for `";
    let marker_idx = message.find(marker)?;
    let prefix = &message[..marker_idx];
    // Historical policy messages used `fs.<op> denied for \`...\``. Match any
    // `fs.*` prefix so stored traces from retired builtins still parse.
    let (head, op) = prefix.rsplit_once('.')?;
    if !head.ends_with("fs") || op.is_empty() {
        return None;
    }
    let rest = &message[marker_idx + marker.len()..];
    let end = rest.find('`')?;
    let path = rest[..end].trim();
    if path.is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}

fn extract_between(message: &str, start: &str, end: &str) -> Option<String> {
    let start_idx = message.find(start)? + start.len();
    let rest = &message[start_idx..];
    let end_idx = rest.find(end)?;
    let value = rest[..end_idx].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn extract_after_prefix(message: &str, prefix: &str) -> Option<String> {
    let start_idx = message.find(prefix)? + prefix.len();
    let value = message[start_idx..]
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .trim_end_matches('.');
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}
