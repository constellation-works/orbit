//! The audit summary's grouped figures: which records each one counts, how it
//! ranks its rows, and what its coverage says it leaves out.
//!
//! Pure functions over the aggregates and the incident report that
//! [`super::summary::read`] takes from one store snapshot.

use orbit_store::contract::{
    AuditActorAggregate, AuditAttributionAggregate, AuditToolAggregate, AuditToolModelAggregate,
};
use orbit_types::telemetry::FigureCoverage;
use orbit_types::telemetry::incident::{
    FailureClass, FailureIncidentReport, is_failure_only_diagnostic_surface,
};
use std::cmp::{Ordering, Reverse};
use std::collections::BTreeMap;

/// Tools the duration ranking lists.
const DURATION_ROW_LIMIT: usize = 8;

/// Rows the unexpected-failure rankings list.
const RANKING_ROW_LIMIT: usize = 8;

/// Fewest comparable calls the unexpected-failure rate ranks a tool on.
const MINIMUM_COMPARABLE_CALLS: i64 = 5;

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

/// Coverage reason: the call was denied, so it neither succeeded nor failed.
const DENIED: &str = "denied";

/// Coverage reason: the group has no failed or denied call to list.
const NO_FAILURE: &str = "no_failure";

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

/// One grouped figure: the rows it lists and what they cover.
pub struct AuditFigure<Row> {
    /// The listed rows, in display order.
    pub rows: Vec<Row>,
    /// The records the rows count, and the records and groups left out.
    pub coverage: FigureCoverage,
}

/// One tool's unexpected failures in the window.
pub struct AuditToolUnexpectedFailures {
    /// Tool name.
    pub tool: String,
    /// Failed events the incident classifier calls unexpected.
    pub count: i64,
}

/// One tool's unexpected failures against its comparable calls.
pub struct AuditToolUnexpectedRate {
    /// Tool name.
    pub tool: String,
    /// `failures` over `total`.
    pub rate: f64,
    /// Unexpected failures.
    pub failures: i64,
    /// Successful calls.
    pub successes: i64,
    /// Comparable calls: the successful and the unexpectedly failed ones.
    pub total: i64,
}

/// Outcomes of a group of callable tool calls (`run` and `run-mcp`).
///
/// Every failure counts, expected negatives included. Denied calls stay out
/// of `total` and `rate`.
pub struct AuditCallOutcomes {
    /// Failed calls.
    pub failed: i64,
    /// Successful and failed calls.
    pub total: i64,
    /// `failed` over `total`, or zero when there is no such call.
    pub rate: f64,
    /// Failed calls the incident classifier calls unexpected.
    pub unexpected: i64,
    /// Denied calls.
    pub denied: i64,
}

impl AuditCallOutcomes {
    fn new(failed: i64, total: i64, unexpected: i64, denied: i64) -> Self {
        let rate = if total > 0 {
            failed as f64 / total as f64
        } else {
            0.0
        };
        Self {
            failed,
            total,
            rate,
            unexpected,
            denied,
        }
    }

    /// Whether the callable figures list this group.
    fn has_failure(&self) -> bool {
        self.failed > 0 || self.denied > 0
    }
}

/// One tool's callable calls.
pub struct AuditToolCallFailures {
    /// Tool name.
    pub tool: String,
    /// How its calls ended.
    pub calls: AuditCallOutcomes,
}

/// One tool's callable calls by one session model.
pub struct AuditToolModelCallFailures {
    /// Tool name.
    pub tool: String,
    /// Server-derived session model, with a role-derived fallback.
    pub model: String,
    /// How the model's calls of the tool ended.
    pub calls: AuditCallOutcomes,
}

/// The callable failure rate and its split by tool.
pub(super) struct CallableFailures {
    /// Every callable call on a listable tool.
    pub(super) overall: AuditCallOutcomes,
    /// The tools with a failed or denied call.
    pub(super) by_tool: AuditFigure<AuditToolCallFailures>,
}

/// Callable tool calls the failure figures leave out with their whole tool.
#[derive(Default)]
struct LeftOutCalls {
    unnamed: i64,
    diagnostic: i64,
}

impl LeftOutCalls {
    /// `compared` successful and failed calls in `groups` groups, of which
    /// `listed` had a failure or a denial.
    fn coverage(&self, compared: i64, denied: i64, groups: u64, listed: usize) -> FigureCoverage {
        FigureCoverage::new("tool_call", record_count(compared), groups)
            .excluding(NO_TOOL_NAME, record_count(self.unnamed))
            .excluding(DIAGNOSTIC_SURFACE, record_count(self.diagnostic))
            .excluding(DENIED, record_count(denied))
            .omitting(NO_FAILURE, groups.saturating_sub(listed as u64))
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

/// The window's incident scan, reconciled with the per-tool aggregates. The
/// scan is capped; the aggregates are not.
pub(super) struct IncidentScan<'a> {
    tools: &'a [AuditToolAggregate],
    report: &'a FailureIncidentReport,
    /// Unexpected failures of each listable tool.
    unexpected_by_tool: BTreeMap<&'a str, i64>,
    /// Unexpected failures that name no tool.
    unnamed: u64,
    /// Unexpected failures on diagnostic surfaces.
    diagnostic: u64,
    /// Failed and denied events the scan did not read.
    unread_events: u64,
}

impl<'a> IncidentScan<'a> {
    pub(super) fn new(tools: &'a [AuditToolAggregate], report: &'a FailureIncidentReport) -> Self {
        let unread_events = tools
            .iter()
            .map(|tool| record_count(tool.failures + tool.denials))
            .sum::<u64>()
            .saturating_sub(report.raw_failed_events);
        let mut scan = Self {
            tools,
            report,
            unexpected_by_tool: BTreeMap::new(),
            unnamed: 0,
            diagnostic: 0,
            unread_events,
        };

        // The incident classifier says what is unexpected, so no second list
        // of expected or diagnostic messages is kept here.
        for event in report
            .incidents
            .iter()
            .filter(|incident| incident.class == FailureClass::Unexpected)
            .flat_map(|incident| &incident.events)
        {
            match event
                .tool_name
                .as_deref()
                .filter(|tool| is_named_tool(tool))
            {
                None => scan.unnamed += 1,
                Some(tool) if is_failure_only_diagnostic_surface(tool) => scan.diagnostic += 1,
                Some(tool) => *scan.unexpected_by_tool.entry(tool).or_default() += 1,
            }
        }
        scan
    }

    /// The tools with the most unexpected failures.
    pub(super) fn unexpected_failures_by_tool(&self) -> AuditFigure<AuditToolUnexpectedFailures> {
        let counts = &self.unexpected_by_tool;
        let coverage = FigureCoverage::new(
            "unexpected_failure",
            counts.values().copied().map(record_count).sum(),
            counts.len() as u64,
        )
        .excluding(NO_TOOL_NAME, self.unnamed)
        .excluding(DIAGNOSTIC_SURFACE, self.diagnostic)
        .omitting(ROW_LIMIT_CUT, past_limit(counts.len(), RANKING_ROW_LIMIT))
        .partial_if(self.unread_events > 0);

        let mut rows: Vec<_> = counts
            .iter()
            .map(|(tool, count)| AuditToolUnexpectedFailures {
                tool: (*tool).to_string(),
                count: *count,
            })
            .collect();
        rows.sort_by_key(|row| Reverse(row.count));
        rows.truncate(RANKING_ROW_LIMIT);
        AuditFigure { rows, coverage }
    }

    /// The tools with the highest share of unexpected failures.
    ///
    /// The coverage places every audit event of the window under a ranked tool
    /// as a comparable call or leaves it out: with its whole tool, or as
    /// another outcome of a ranked tool, or as one the scan did not read.
    pub(super) fn unexpected_rate_by_tool(&self) -> AuditFigure<AuditToolUnexpectedRate> {
        let scanned_by_tool = self.scanned_events_by_tool();
        let mut rows = Vec::new();
        let mut comparable = 0;
        let mut excluded = BTreeMap::from(RATE_EXCLUSIONS.map(|reason| (reason, 0)));
        for tool in self.tools {
            let name = tool.tool_name.as_str();
            let failures = self.unexpected_by_tool.get(name).copied().unwrap_or(0);
            let unread = record_count(tool.failures + tool.denials)
                .saturating_sub(scanned_by_tool.get(name).copied().unwrap_or(0));
            match unexpected_rate_exclusion(tool, failures) {
                // An unread event could change either answer.
                Some(NO_UNEXPECTED_FAILURE | BELOW_MINIMUM_CALLS) if unread > 0 => {
                    *excluded.entry(TOOL_NOT_SCANNED).or_default() += record_count(tool.total);
                }
                Some(reason) => *excluded.entry(reason).or_default() += record_count(tool.total),
                None => {
                    let total = tool.successes + failures;
                    comparable += record_count(total);
                    *excluded.entry(NOT_SCANNED).or_default() += unread;
                    *excluded.entry(OTHER_OUTCOME).or_default() +=
                        record_count(tool.total - total).saturating_sub(unread);
                    rows.push(AuditToolUnexpectedRate {
                        tool: tool.tool_name.clone(),
                        rate: failures as f64 / total as f64,
                        failures,
                        successes: tool.successes,
                        total,
                    });
                }
            }
        }

        let coverage = FigureCoverage::new("audit_event", comparable, rows.len() as u64)
            .omitting(ROW_LIMIT_CUT, past_limit(rows.len(), RANKING_ROW_LIMIT));
        let coverage = excluded
            .into_iter()
            .fold(coverage, |coverage, (reason, count)| {
                coverage.excluding(reason, count)
            });

        rows.sort_by(|left, right| descending(left.rate, right.rate));
        rows.truncate(RANKING_ROW_LIMIT);
        AuditFigure { rows, coverage }
    }

    /// What the split of failed events by failure class covers.
    pub(super) fn failed_event_coverage(&self) -> FigureCoverage {
        FigureCoverage::new(
            "failed_event",
            self.report.raw_failed_events,
            self.report.raw_events_by_class.len() as u64,
        )
        .excluding(NOT_SCANNED, self.unread_events)
    }

    /// What the split of affected runs by failure class covers. A run whose
    /// failures fall in several classes counts in each.
    pub(super) fn affected_run_coverage(&self) -> FigureCoverage {
        FigureCoverage::new(
            "run",
            self.report.affected_run_count,
            self.report.affected_runs_by_class.len() as u64,
        )
        .overlapping()
        .partial_if(self.unread_events > 0)
    }

    /// Failed and denied events the scan read, by the tool they name.
    fn scanned_events_by_tool(&self) -> BTreeMap<&'a str, u64> {
        let mut counts = BTreeMap::new();
        for tool in self
            .report
            .incidents
            .iter()
            .flat_map(|incident| &incident.events)
            .filter_map(|event| event.tool_name.as_deref())
        {
            *counts.entry(tool).or_default() += 1;
        }
        counts
    }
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
    } else if tool.successes + unexpected_failures < MINIMUM_COMPARABLE_CALLS {
        Some(BELOW_MINIMUM_CALLS)
    } else {
        None
    }
}

/// The slowest named tools by mean duration.
pub(super) fn slowest_tools(tools: &[AuditToolAggregate]) -> AuditFigure<&AuditToolAggregate> {
    let mut rows: Vec<_> = tools
        .iter()
        .filter(|tool| is_named_tool(&tool.tool_name))
        .collect();
    let named_events: i64 = rows.iter().map(|tool| tool.total).sum();
    let all_events: i64 = tools.iter().map(|tool| tool.total).sum();
    let coverage =
        FigureCoverage::new("audit_event", record_count(named_events), rows.len() as u64)
            .excluding(NO_TOOL_NAME, record_count(all_events - named_events))
            .omitting(ROW_LIMIT_CUT, past_limit(rows.len(), DURATION_ROW_LIMIT));

    rows.sort_by(|left, right| descending(left.avg_duration_ms, right.avg_duration_ms));
    rows.truncate(DURATION_ROW_LIMIT);
    AuditFigure { rows, coverage }
}

/// The raw failure rate of callable tool calls, overall and by tool.
///
/// Unlike [`IncidentScan::unexpected_rate_by_tool`], this needs no minimum of
/// calls and lists every tool with a failed or denied call.
pub(super) fn callable_failures(tools: &[AuditToolAggregate]) -> CallableFailures {
    let mut left_out = LeftOutCalls::default();
    let mut groups = 0;
    let mut failed = 0;
    let mut total = 0;
    let mut unexpected = 0;
    let mut denied = 0;
    let mut rows = Vec::new();
    for tool in tools {
        let callable = tool.mcp_total + tool.cli_total;
        if left_out.take(&tool.tool_name, callable) {
            continue;
        }

        let calls = AuditCallOutcomes::new(
            tool.mcp_failures + tool.cli_failures,
            callable - tool.callable_denials,
            tool.callable_unexpected_failures,
            tool.callable_denials,
        );
        groups += u64::from(callable > 0);
        failed += calls.failed;
        total += calls.total;
        unexpected += calls.unexpected;
        denied += calls.denied;
        if calls.has_failure() {
            rows.push(AuditToolCallFailures {
                tool: tool.tool_name.clone(),
                calls,
            });
        }
    }

    rows.sort_by(|left, right| {
        (right.calls.failed.cmp(&left.calls.failed)).then_with(|| left.tool.cmp(&right.tool))
    });
    let coverage = left_out.coverage(total, denied, groups, rows.len());
    CallableFailures {
        overall: AuditCallOutcomes::new(failed, total, unexpected, denied),
        by_tool: AuditFigure { rows, coverage },
    }
}

/// The calls [`callable_failures`] counts, split by tool and session model.
pub(super) fn callable_failures_by_model(
    aggregates: &[AuditToolModelAggregate],
) -> AuditFigure<AuditToolModelCallFailures> {
    let mut left_out = LeftOutCalls::default();
    let mut groups = 0;
    let mut compared = 0;
    let mut denied = 0;
    let mut rows = Vec::new();
    for aggregate in aggregates {
        let total = aggregate.successes + aggregate.failures;
        if left_out.take(&aggregate.tool_name, total + aggregate.denials) {
            continue;
        }

        let calls = AuditCallOutcomes::new(
            aggregate.failures,
            total,
            aggregate.unexpected_failures,
            aggregate.denials,
        );
        groups += 1;
        compared += calls.total;
        denied += calls.denied;
        if calls.has_failure() {
            rows.push(AuditToolModelCallFailures {
                tool: aggregate.tool_name.clone(),
                model: aggregate.model.clone(),
                calls,
            });
        }
    }

    rows.sort_by(|left, right| {
        (right.calls.failed.cmp(&left.calls.failed))
            .then_with(|| left.model.cmp(&right.model))
            .then_with(|| left.tool.cmp(&right.tool))
    });
    let coverage = left_out.coverage(compared, denied, groups, rows.len());
    AuditFigure { rows, coverage }
}

/// The window's audit events by canonical actor.
pub(super) fn actor_split(rows: Vec<AuditActorAggregate>) -> AuditFigure<AuditActorAggregate> {
    let coverage = FigureCoverage::new(
        "audit_event",
        rows.iter().map(|row| record_count(row.total)).sum(),
        rows.len() as u64,
    );
    AuditFigure { rows, coverage }
}

/// The window's tool calls by how each caller's identity was established.
pub(super) fn attribution_split(
    rows: Vec<AuditAttributionAggregate>,
) -> AuditFigure<AuditAttributionAggregate> {
    let coverage = FigureCoverage::new(
        "tool_call",
        rows.iter().map(|row| row.total).sum(),
        rows.len() as u64,
    );
    AuditFigure { rows, coverage }
}

/// SQL aggregates fold NULL `tool_name` into `"unknown"`. That bucket is not
/// a tool: those rows are job-run lifecycle events and must not enter tool
/// denominators or rates.
fn is_named_tool(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty() && trimmed != "unknown"
}

/// A SQL `COUNT` or a sum of them, which is never negative.
fn record_count(count: i64) -> u64 {
    u64::try_from(count).unwrap_or(0)
}

fn past_limit(groups: usize, limit: usize) -> u64 {
    groups.saturating_sub(limit) as u64
}

fn descending(left: f64, right: f64) -> Ordering {
    right.partial_cmp(&left).unwrap_or(Ordering::Equal)
}
