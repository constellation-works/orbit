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
    AuditActorAggregate, AuditAttributionAggregate, FailureIncidentQuery, FailureIncidentReport,
};
use orbit_types::telemetry::FigureCoverage;

use super::event::{self, AuditPolicyDenialStats};
use super::figure::{
    self, AuditCallOutcomes, AuditFigure, AuditToolCallFailures, AuditToolModelCallFailures,
    AuditToolUnexpectedFailures, AuditToolUnexpectedRate, CallableFailures, IncidentScan,
};
use crate::app::run::JobRunListParams;
use crate::app::run::count_job_runs;
use crate::app::run::list_job_run_durations;
use crate::app::run::list_job_runs;
use crate::{Core, JobRunState};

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
    /// The slowest named tools with their p95 durations.
    pub duration_by_tool: AuditFigure<AuditToolDuration>,
    /// The callable tools with the most unexpected failures.
    pub unexpected_failures_by_tool: AuditFigure<AuditToolUnexpectedFailures>,
    /// The callable tools with the highest share of unexpected failures among
    /// their successful and unexpectedly failed calls, above a minimum of them.
    pub unexpected_rate_by_tool: AuditFigure<AuditToolUnexpectedRate>,
    /// Raw failures over every callable tool call. Distinct from
    /// `unexpected_rate_by_tool`, which counts unexpected failures only.
    pub callable_failure_rate: AuditCallOutcomes,
    /// The calls of `callable_failure_rate` by tool.
    pub callable_failures_by_tool: AuditFigure<AuditToolCallFailures>,
    /// The calls of `callable_failure_rate` by tool and session model.
    pub callable_failures_by_model: AuditFigure<AuditToolModelCallFailures>,
    /// Audit events by canonical actor. One agent appears once whatever the
    /// granularity its label was recorded at.
    pub actor_split: AuditFigure<AuditActorAggregate>,
    /// Tool calls by how each row's identity was established. The groups are
    /// disjoint, so their sum is the combined denominator.
    pub attribution_split: AuditFigure<AuditAttributionAggregate>,
    /// What `incidents.raw_events_by_class` covers.
    pub failed_event_coverage: FigureCoverage,
    /// What `incidents.affected_runs_by_class` covers.
    pub affected_run_coverage: FigureCoverage,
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

    let slowest = figure::slowest_tools(&tool_aggs);
    let mut durations = Vec::with_capacity(slowest.rows.len());
    for tool in slowest.rows {
        let samples = audit.durations(Some(&since), Some(&tool.tool_name))?;
        durations.push(AuditToolDuration {
            tool: tool.tool_name.clone(),
            count: tool.total,
            avg: tool.avg_duration_ms,
            p95: event::compute_p95(&samples),
        });
    }

    drop(snapshot);

    // Both read the host store again: v2 denial envelopes and job runs are
    // separate records from the audit rows above.
    let policy =
        event::audit_policy_denial_stats_with_v2(runtime, Some(&since), None, sql_denials)?;
    let failed_runs = count_failed_runs(core, since)?;
    let active_long_runs = count_active_long_runs(core, since)?;

    let scan = IncidentScan::new(&tool_aggs, &incidents);
    let unexpected_failures_by_tool = scan.unexpected_failures_by_tool();
    let unexpected_rate_by_tool = scan.unexpected_rate_by_tool();
    let failed_event_coverage = scan.failed_event_coverage();
    let affected_run_coverage = scan.affected_run_coverage();
    let CallableFailures { overall, by_tool } = figure::callable_failures(&tool_aggs);

    Ok(AuditSummary {
        total: stats.total,
        caller_reports: stats.caller_reports,
        policy,
        incidents,
        failed_runs,
        active_long_runs,
        buckets,
        duration_by_tool: AuditFigure {
            rows: durations,
            coverage: slowest.coverage,
        },
        unexpected_failures_by_tool,
        unexpected_rate_by_tool,
        callable_failure_rate: overall,
        callable_failures_by_tool: by_tool,
        callable_failures_by_model: figure::callable_failures_by_model(&tool_model_aggs),
        actor_split: figure::actor_split(actor_aggs),
        attribution_split: figure::attribution_split(attribution_aggs),
        failed_event_coverage,
        affected_run_coverage,
    })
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
