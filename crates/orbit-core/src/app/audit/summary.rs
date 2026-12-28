/// A change a test makes while a summary is being read.
#[cfg(feature = "test-support")]
pub(super) mod after_incident_scan_hook {
    use std::cell::Cell;

    type Hook = Box<dyn FnOnce()>;

    thread_local! {
        static AFTER_INCIDENT_SCAN: Cell<Option<Hook>> = const { Cell::new(None) };
    }

    /// Run `operation` with `hook` called once, on this thread, by its first
    /// audit summary: after the incident scan and before the rollups. A write
    /// made there lands mid-summary in a known way, with no second thread. A
    /// hook that never ran is dropped when `operation` ends.
    pub fn with_change_after_incident_scan<T>(
        hook: impl FnOnce() + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Restore(Option<Hook>);
        impl Drop for Restore {
            fn drop(&mut self) {
                AFTER_INCIDENT_SCAN.set(self.0.take());
            }
        }

        let _restore = Restore(AFTER_INCIDENT_SCAN.replace(Some(Box::new(hook))));
        operation()
    }

    pub(super) fn run() {
        if let Some(hook) = AFTER_INCIDENT_SCAN.take() {
            hook();
        }
    }
}

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{
    AuditActorAggregate, AuditAttributionAggregate, AuditToolAggregate, AuditToolModelAggregate,
    FailureIncidentQuery, FailureIncidentReport,
};
use orbit_types::telemetry::FigureCoverage;

use super::event::{self, AuditPolicyDenialStats};
use crate::app::run::JobRunListParams;
use crate::app::run::count_job_runs;
use crate::app::run::list_job_run_durations;
use crate::app::run::list_job_runs;
use crate::{Core, JobRunState};

/// Tools the duration ranking lists.
const DURATION_ROW_LIMIT: usize = 8;

const FAILED_RUN_STATES: [JobRunState; 3] = [
    JobRunState::Failed,
    JobRunState::Timeout,
    JobRunState::Interrupted,
];

/// Top-N slowest named tool summary entry with its p95 duration.
pub struct AuditToolDuration {
    /// Tool name.
    pub tool: String,
    /// Total invocations in the window.
    pub count: i64,
    /// Mean duration in milliseconds.
    pub avg: f64,
    /// 95th-percentile duration in milliseconds.
    pub p95: i64,
}

/// Read model backing `GET /api/audit/summary`.
pub struct AuditSummary {
    /// Uncapped SQL total of audit events in the window.
    pub total: i64,
    /// Reports a run's caller made in the window, kept apart from the audit
    /// rows; no other count here includes them.
    pub caller_reports: i64,
    /// Canonical policy-denial totals.
    pub policy: AuditPolicyDenialStats,
    /// Grouped failure incidents over the window.
    pub incidents: FailureIncidentReport,
    /// Failed, timed-out or interrupted job runs in the window.
    pub failed_runs: i64,
    /// Active running job runs exceeding the window's p95 finished duration.
    pub active_long_runs: i64,
    /// Non-empty hourly event-count buckets.
    pub buckets: Vec<(String, i64)>,
    /// Per-tool aggregates over the window.
    pub tool_aggs: Vec<AuditToolAggregate>,
    /// Per-tool and session-model aggregates over the window.
    pub tool_model_aggs: Vec<AuditToolModelAggregate>,
    /// Per-canonical-actor aggregates over the window.
    pub actor_aggs: Vec<AuditActorAggregate>,
    /// Tool-call counts split by identity attribution.
    pub attribution_aggs: Vec<AuditAttributionAggregate>,
    /// The slowest named tools with their p95 durations.
    pub duration_by_tool: Vec<AuditToolDuration>,
    /// The window's audit events behind `duration_by_tool`, and the tools it
    /// leaves out.
    pub duration_coverage: FigureCoverage,
}

pub(super) fn read(
    core: &Core,
    since: DateTime<Utc>,
    incident_scan_limit: usize,
) -> Result<AuditSummary, OrbitError> {
    let runtime = core.stored()?;
    // Every audit figure comes from this one snapshot, so a write that lands
    // mid-summary is in all of them or in none. Nothing else may read the host
    // store until it is dropped.
    let snapshot = runtime.stores().host_store().read()?;
    let stats = event::audit_event_stats_in(&snapshot, Some(&since), None)?;
    let sql_denials = event::audit_denials_by_operation_in(&snapshot, Some(&since))?;
    let incidents = event::audit_failure_incidents_in(
        &snapshot,
        &FailureIncidentQuery {
            since: Some(since),
            max_events: incident_scan_limit,
            ..Default::default()
        },
    )?;
    #[cfg(feature = "test-support")]
    after_incident_scan_hook::run();
    let audit = snapshot.audit_event();
    let buckets = audit.hourly_buckets(&since)?;
    let tool_aggs = audit.aggregates_by_tool(&since)?;
    let tool_model_aggs = audit.aggregates_by_tool_model(&since)?;
    let actor_aggs = audit.aggregates_by_actor(&since)?;
    let attribution_aggs = audit.tool_call_counts_by_attribution(Some(&since))?;

    let mut by_avg: Vec<&AuditToolAggregate> = tool_aggs
        .iter()
        .filter(|tool| is_named_tool(&tool.tool_name))
        .collect();
    by_avg.sort_by(|left, right| {
        right
            .avg_duration_ms
            .partial_cmp(&left.avg_duration_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let named_events: i64 = by_avg.iter().map(|tool| tool.total).sum();
    let all_events: i64 = tool_aggs.iter().map(|tool| tool.total).sum();
    let duration_coverage = FigureCoverage::new(
        "audit_event",
        event_count(named_events),
        by_avg.len() as u64,
    )
    .excluding("no_tool_name", event_count(all_events - named_events))
    .omitting(
        "row_limit",
        by_avg.len().saturating_sub(DURATION_ROW_LIMIT) as u64,
    );
    let mut duration_by_tool = Vec::with_capacity(DURATION_ROW_LIMIT);
    for tool in by_avg.iter().take(DURATION_ROW_LIMIT) {
        let durations = audit.durations(Some(&since), Some(&tool.tool_name))?;
        duration_by_tool.push(AuditToolDuration {
            tool: tool.tool_name.clone(),
            count: tool.total,
            avg: tool.avg_duration_ms,
            p95: event::compute_p95(&durations),
        });
    }

    drop(snapshot);

    // Both read the host store again: v2 denial envelopes and job runs are
    // separate records from the audit rows above.
    let policy =
        event::audit_policy_denial_stats_with_v2(runtime, Some(&since), None, sql_denials)?;
    let failed_runs = count_failed_runs(core, since)?;
    let active_long_runs = count_active_long_runs(core, since)?;

    Ok(AuditSummary {
        total: stats.total,
        caller_reports: stats.caller_reports,
        policy,
        incidents,
        failed_runs,
        active_long_runs,
        buckets,
        tool_aggs,
        tool_model_aggs,
        actor_aggs,
        attribution_aggs,
        duration_by_tool,
        duration_coverage,
    })
}

/// A SQL `COUNT` or a sum of them, which is never negative.
fn event_count(count: i64) -> u64 {
    u64::try_from(count).unwrap_or(0)
}

fn count_failed_runs(core: &Core, since: DateTime<Utc>) -> Result<i64, OrbitError> {
    let runtime = core.run()?;
    let mut total: u64 = 0;
    for state in FAILED_RUN_STATES {
        total = total.saturating_add(count_job_runs(
            runtime,
            JobRunListParams {
                job_id: None,
                state: Some(state),
                terminal_only: false,
                since: Some(since),
                limit: None,
                ..Default::default()
            },
        )?);
    }
    Ok(i64::try_from(total).unwrap_or(i64::MAX))
}

fn count_active_long_runs(core: &Core, since: DateTime<Utc>) -> Result<i64, OrbitError> {
    let runtime = core.run()?;
    let mut finished_durations: Vec<i64> = list_job_run_durations(
        runtime,
        JobRunListParams {
            job_id: None,
            state: None,
            terminal_only: true,
            since: Some(since),
            limit: None,
            ..Default::default()
        },
    )?
    .into_iter()
    .map(|duration| i64::try_from(duration).unwrap_or(i64::MAX))
    .collect();

    if finished_durations.is_empty() {
        return Ok(0);
    }
    finished_durations.sort_unstable();
    let idx = ((finished_durations.len() as f64) * 0.95).ceil() as usize;
    let idx = idx.min(finished_durations.len()).saturating_sub(1);
    let p95_ms = finished_durations[idx];

    let running = list_job_runs(
        runtime,
        JobRunListParams {
            job_id: None,
            state: Some(JobRunState::Running),
            terminal_only: false,
            since: None,
            limit: None,
            ..Default::default()
        },
    )?;

    let now = Utc::now();
    let mut count: i64 = 0;
    for run in running {
        let started = run.started_at.unwrap_or(run.created_at);
        let elapsed = now.signed_duration_since(started).num_milliseconds().max(0);
        if elapsed > p95_ms {
            count += 1;
        }
    }
    Ok(count)
}

fn is_named_tool(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty() && trimmed != "unknown"
}
