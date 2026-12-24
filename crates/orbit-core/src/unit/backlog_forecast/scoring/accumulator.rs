//! Scoring types, hit/exclusion/cohort accumulators, and quantile, residual
//! and series helpers for backlog forecast calibration.

use chrono::{DateTime, Utc};
use orbit_types::task::{Task, complexity_bucket_ord};
use orbit_types::workflow::RESIDENT_TAG;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::ATTEMPT_USAGE_VERSION;
use crate::unit::backlog_forecast::history::CompletionRoute;
use crate::unit::backlog_forecast::usage::ForecastUsage;
use crate::unit::statistics;

pub(super) const METRICS: [&str; 3] = ["hours", "tokens", "usd"];

/// The first model version that samples abandoned work.
pub(super) const ABANDONED_OUTCOME_VERSION: u32 = 5;

pub(super) const TOTALS: [&str; 3] = ["time_to_drain_hours", "tokens", "usd"];

/// The forecast series calibration scores, and what each measures.
/// The baseline and subset series can mature from snapshots whose whole
/// adjusted totals were withheld, so forecast accuracy stays measurable
/// whenever a drain figure was shown.
const FORECAST_SERIES: [(&str, &str); 4] = [
    (
        "adjusted",
        "regression-adjusted drain hours, tokens and USD; a snapshot that withheld them is unscored here",
    ),
    (
        "pre_regression_baseline",
        "drain hours, tokens and USD without simulated regression follow-up, stored whenever adjusted totals are withheld; scored against the same observed outcome, filed fixes included",
    ),
    (
        "schedulable_subset",
        "regression-adjusted drain hours, tokens and USD over the schedulable subset alone when unforecastable tasks withheld full totals; scored against only those subset tasks and their filed regression fixes, settling at the 90-day cutoff",
    ),
    (
        "pre_regression_baseline_schedulable_subset",
        "drain hours, tokens and USD over the schedulable subset without simulated regression follow-up, stored when adjusted subset totals are withheld; scored against only those subset tasks and their filed regression fixes, without substituting for adjusted totals",
    ),
];

/// The first model version that recovers a `defect-record` fix repaired
/// inside its origin's measured delivery instead of counting it as a gap.
pub(super) const IN_ORIGIN_REPAIR_VERSION: u32 = 21;

/// One task as a stored forecast recorded it.
#[derive(Deserialize)]
pub(super) struct StoredTask {
    pub(super) id: String,
    pub(super) complexity: String,
    #[serde(default)]
    pub(super) in_progress: bool,
    #[serde(default)]
    pub(super) forecast: Value,
    #[serde(default)]
    pub(super) drain_hold: Option<Value>,
    #[serde(default)]
    pub(super) unforecastable: Option<String>,
}

/// One task's scored forecast: when it was taken, its complexity, and per
/// metric the actual and the quantiles it was scored against.
pub(super) struct TaskScore {
    pub(super) forecast_at: DateTime<Utc>,
    pub(super) complexity: String,
    pub(super) scored: [Option<(f64, Value)>; 3],
}

/// How many actuals fell at or under p50 and p90. A forecast with a p50 and
/// no p90 (its p90 lay beyond the horizon) is scored on the p50 alone and
/// counted in `without_p90`, outside the p90 rate.
#[derive(Default, Clone, Copy)]
pub(super) struct Hits {
    n: u64,
    under_p50: u64,
    under_p90: u64,
    without_p90: u64,
}

impl Hits {
    pub(super) fn add(&mut self, actual: f64, quantiles: &Value) {
        let Some(p50) = quantiles.get("p50").and_then(Value::as_f64) else {
            return;
        };
        self.n += 1;
        self.under_p50 += u64::from(actual <= p50);
        match quantiles.get("p90").and_then(Value::as_f64) {
            Some(p90) => self.under_p90 += u64::from(actual <= p90),
            None => self.without_p90 += 1,
        }
    }

    pub(super) fn to_json(self) -> Value {
        let share = |hits: u64, of: u64| (of > 0).then(|| hits as f64 / of as f64);
        json!({
            "n": self.n,
            "under_p50": share(self.under_p50, self.n),
            "under_p90": share(self.under_p90, self.n - self.without_p90),
            "without_p90": self.without_p90,
        })
    }
}

#[derive(Default)]
pub(super) struct NoDeliveryReasons {
    follower_claim: u64,
    resident: u64,
    resolved_outside_drain: u64,
    unknown: u64,
}

impl NoDeliveryReasons {
    fn total(&self) -> u64 {
        self.follower_claim + self.resident + self.resolved_outside_drain + self.unknown
    }

    pub(super) fn record(&mut self, task: &Task, route: Option<&CompletionRoute>) {
        if task.tags.iter().any(|tag| tag == RESIDENT_TAG) {
            self.resident += 1;
            return;
        }
        match route {
            Some(CompletionRoute::FollowerClaim) => self.follower_claim += 1,
            Some(CompletionRoute::OutsideDrain) => self.resolved_outside_drain += 1,
            None => self.unknown += 1,
        }
    }

    pub(super) fn add(&mut self, other: &Self) {
        self.follower_claim += other.follower_claim;
        self.resident += other.resident;
        self.resolved_outside_drain += other.resolved_outside_drain;
        self.unknown += other.unknown;
    }
}

#[derive(Default)]
pub(super) struct Excluded {
    pub(super) rejected: u64,
    pub(super) rescoped: u64,
    pub(super) missing: u64,
    pub(super) no_delivery: NoDeliveryReasons,
}

impl Excluded {
    pub(super) fn total(&self) -> u64 {
        self.rejected + self.rescoped + self.missing + self.no_delivery.total()
    }

    pub(super) fn to_json(&self) -> Value {
        json!({
            "rejected": self.rejected,
            "rescoped": self.rescoped,
            "missing": self.missing,
            "no_delivery": self.no_delivery.total(),
            "no_delivery_reasons": {
                "follower_claim": self.no_delivery.follower_claim,
                "resident": self.no_delivery.resident,
                "resolved_outside_drain": self.no_delivery.resolved_outside_drain,
                "unknown": self.no_delivery.unknown,
            },
        })
    }
}

/// One model version's hit rates.
#[derive(Default)]
pub(super) struct VersionHits {
    pub(super) forecasts: u64,
    task: [Hits; 3],
    task_by_complexity: BTreeMap<String, [Hits; 3]>,
    pub(super) adjusted_total: [Hits; 3],
    pub(super) baseline_total: [Hits; 3],
    pub(super) subset_total: [Hits; 3],
    pub(super) baseline_subset_total: [Hits; 3],
    /// Settled whole forecasts, and those of them that never drained.
    pub(super) settled: u64,
    pub(super) not_drained: u64,
    /// Settled schedulable-subset forecasts, and those that never drained.
    pub(super) subset_settled: u64,
    pub(super) subset_not_drained: u64,
    /// Stored snapshots carrying no scorable series at all, by reason.
    pub(super) unscorable_forecasts: u64,
    pub(super) unscorable_reasons: BTreeMap<&'static str, u64>,
    pub(super) rework: [Hits; 4],
}

impl VersionHits {
    pub(super) fn task_level(&self) -> Value {
        json!({
            "hours": self.task[0].to_json(),
            "tokens": self.task[1].to_json(),
            "usd": self.task[2].to_json(),
        })
    }

    pub(super) fn task_level_by_complexity(&self) -> Value {
        let mut rows: Vec<(&String, &[Hits; 3])> = self.task_by_complexity.iter().collect();
        rows.sort_by(|left, right| {
            complexity_bucket_ord(left.0).cmp(&complexity_bucket_ord(right.0))
        });
        Value::Array(
            rows.into_iter()
                .map(|(complexity, hits)| {
                    json!({
                        "complexity": complexity,
                        "hours": hits[0].to_json(),
                        "tokens": hits[1].to_json(),
                        "usd": hits[2].to_json(),
                    })
                })
                .collect(),
        )
    }

    pub(super) fn forecast_level(&self) -> Value {
        let total_hits = |hits: &[Hits; 3]| {
            json!({
                "time_to_drain_hours": hits[0].to_json(),
                "tokens": hits[1].to_json(),
                "usd": hits[2].to_json(),
            })
        };
        let adjusted = total_hits(&self.adjusted_total);
        let series: Vec<Value> = FORECAST_SERIES
            .iter()
            .map(|(key, scores)| json!({"key": key, "scores": scores}))
            .collect();
        json!({
            // Preserve the existing API fields as adjusted-only aliases.
            "time_to_drain_hours": adjusted["time_to_drain_hours"],
            "tokens": adjusted["tokens"],
            "usd": adjusted["usd"],
            "adjusted": adjusted,
            "pre_regression_baseline": total_hits(&self.baseline_total),
            "schedulable_subset": total_hits(&self.subset_total),
            "pre_regression_baseline_schedulable_subset": total_hits(&self.baseline_subset_total),
            "series": series,
            "settled": self.settled,
            "not_drained": self.not_drained,
            "subset_settled": self.subset_settled,
            "subset_not_drained": self.subset_not_drained,
            "unscorable_forecasts": self.unscorable_forecasts,
            "unscorable_reasons": self.unscorable_reasons,
        })
    }

    pub(super) fn add_task(&mut self, score: &TaskScore) {
        let by_complexity = self
            .task_by_complexity
            .entry(score.complexity.clone())
            .or_default();
        for (index, scored) in score.scored.iter().enumerate() {
            if let Some((actual, quantiles)) = scored {
                self.task[index].add(*actual, quantiles);
                by_complexity[index].add(*actual, quantiles);
            }
        }
    }
}

/// Pre-model-9 settlement state accumulated while walking a cohort's tasks.
pub(super) struct LegacyCohort {
    pub(super) excluded: Excluded,
    pub(super) pending: u64,
    pub(super) done: u64,
    pub(super) abandoned: u64,
    pub(super) last_done: Option<DateTime<Utc>>,
    pub(super) tokens_total: Option<f64>,
    pub(super) usd_total: Option<f64>,
}

impl LegacyCohort {
    // compat-until: 2026-11-25 (72d532c51f, ORB-18691)
    pub(super) fn settle(&self, forecast_at: DateTime<Utc>) -> (bool, bool, bool, Option<Value>) {
        let settled = self.pending == 0 && self.done + self.abandoned > 0;
        let scored = settled && self.excluded.total() == 0;
        let drained = self.abandoned == 0;
        let actual = settled.then(|| {
            let drain = self
                .last_done
                .filter(|_| drained)
                .map(|at| round((at - forecast_at).num_seconds().max(0) as f64 / 3600.0));
            json!({
                "drained": drained,
                "time_to_drain_hours": drain,
                "tokens": self.tokens_total.map(round),
                "usd": self.usd_total.map(round),
            })
        });
        (settled, scored, drained, actual)
    }

    /// Add one task's tokens and USD to the totals; an unknown side makes
    /// that total unknown.
    pub(super) fn add_usage(&mut self, used: &ForecastUsage) {
        self.tokens_total = self
            .tokens_total
            .zip(used.tokens)
            .map(|(sum, one)| sum + one);
        self.usd_total = self.usd_total.zip(used.usd).map(|(sum, one)| sum + one);
    }
}

impl Default for LegacyCohort {
    fn default() -> Self {
        Self {
            excluded: Excluded::default(),
            pending: 0,
            done: 0,
            abandoned: 0,
            last_done: None,
            tokens_total: Some(0.0),
            usd_total: Some(0.0),
        }
    }
}

/// A stored row's `result_json` without the served response snapshot beside
/// its quantiles, which scoring never reads; skipping it keeps scoring 60+
/// rows from materializing every snapshot. Unreadable JSON scores as null.
pub(super) fn stored_quantiles(result_json: &str) -> Value {
    #[derive(Deserialize)]
    struct StoredResult {
        #[serde(default, rename = "snapshot")]
        _snapshot: serde::de::IgnoredAny,
        #[serde(flatten)]
        quantiles: serde_json::Map<String, Value>,
    }
    serde_json::from_str::<StoredResult>(result_json)
        .map_or(Value::Null, |result| Value::Object(result.quantiles))
}

/// What a stored task's hour quantiles measure in `version`.
pub(super) fn task_hours_measure(version: u32) -> &'static str {
    if version >= ATTEMPT_USAGE_VERSION {
        "attempt_work_hours"
    } else {
        "delivery_hours"
    }
}

/// `ln(actual / p50)` for one scored actual: positive when the work took
/// longer or cost more than the forecast's median, negative when less. Not
/// defined (so not plotted) when either side is not positive.
pub(super) fn log_residual(actual: f64, quantiles: &Value) -> Option<f64> {
    let p50 = quantiles.get("p50").and_then(Value::as_f64)?;
    (actual > 0.0 && p50 > 0.0).then(|| (actual / p50).ln())
}

/// The median of `values`, rounded to three places; `None` when empty.
pub(super) fn median_residual(values: &mut [f64]) -> Option<f64> {
    statistics::median(values).map(|median| (median * 1000.0).round() / 1000.0)
}

pub(super) fn round(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// Whether `quantiles` carries a numeric p50 for at least one metric. A p90
/// is never required: it is absent when it lies beyond the horizon.
fn carries_series(quantiles: &Value) -> bool {
    TOTALS.iter().any(|key| quantiles[*key]["p50"].is_number())
}

/// The subset tasks recorded without an `unforecastable` marker when they form
/// a strict non-empty subset matching any stored subset counts.
pub(super) fn valid_subset_tasks<'a>(
    stored_tasks: &'a [StoredTask],
    result: &Value,
) -> Option<Vec<&'a StoredTask>> {
    let subset_tasks: Vec<&StoredTask> = stored_tasks
        .iter()
        .filter(|task| task.unforecastable.is_none())
        .collect();
    if subset_tasks.is_empty() || subset_tasks.len() >= stored_tasks.len() {
        return None;
    }
    for meta in [
        &result["schedulable_subset"],
        &result["pre_regression_baseline"]["schedulable_subset"],
    ] {
        if !meta.is_object() {
            continue;
        }
        if let Some(expected) = meta["tasks"].as_u64()
            && expected != subset_tasks.len() as u64
        {
            return None;
        }
        if let Some(expected_of) = meta["of"].as_u64()
            && expected_of != stored_tasks.len() as u64
        {
            return None;
        }
    }
    Some(subset_tasks)
}

/// The series whose stored quantiles `result` carries for at least one metric.
/// Subset series require matching stored `unforecastable` markers so a subset
/// is never scored against the wrong task cohort.
pub(super) fn scorable_forecast_series(
    result: &Value,
    has_valid_subset: bool,
) -> Vec<&'static str> {
    FORECAST_SERIES
        .iter()
        .map(|(key, _)| *key)
        .filter(|key| match *key {
            "adjusted" => carries_series(result),
            "pre_regression_baseline" => carries_series(&result["pre_regression_baseline"]),
            "schedulable_subset" => {
                has_valid_subset && carries_series(&result["schedulable_subset"])
            }
            "pre_regression_baseline_schedulable_subset" => {
                has_valid_subset
                    && carries_series(&result["pre_regression_baseline"]["schedulable_subset"])
            }
            _ => false,
        })
        .collect()
}

pub(super) fn subset_quantiles_json(value: &Value) -> Option<Value> {
    value.is_object().then(|| {
        json!({
            "tasks": value["tasks"],
            "of": value["of"],
            "time_to_drain_hours": value["time_to_drain_hours"],
            "tokens": value["tokens"],
            "usd": value["usd"],
        })
    })
}

/// Why a stored snapshot carries no scorable series at all.
pub(super) fn unscorable_snapshot_reason(
    result: &Value,
    stored_tasks: &[StoredTask],
) -> &'static str {
    if result["unavailable"]["simulation_cut"] == true {
        "simulation_cut"
    } else if result["unavailable"]["arrival_conflict_unknown"] == true {
        "arrival_conflict_unknown"
    } else if stored_tasks.is_empty() || result["tasks"].as_u64() == Some(0) {
        "no_tasks"
    } else if stored_tasks.iter().all(|t| t.unforecastable.is_some())
        || result["schedulable_subset"]["tasks"].as_u64() == Some(0)
    {
        "all_tasks_unforecastable"
    } else if result["unavailable"]["regression_history_missing"] == true {
        "regression_history_missing"
    } else if result["unavailable"]["risk_unestimated"] == true {
        "risk_unestimated"
    } else if result["simulation_truncated"]
        .as_u64()
        .is_some_and(|n| n > 0)
    {
        "simulation_truncated"
    } else if result["drain_probability"].as_f64() == Some(0.0)
        || result["not_expected_to_drain"]
            .as_f64()
            .is_some_and(|n| n > 0.0)
    {
        "not_drained_within_horizon"
    } else if stored_tasks.iter().any(|t| t.unforecastable.is_some())
        || result["schedulable_subset"].is_object()
    {
        "no_schedulable_quantiles"
    } else {
        "no_quantiles_stored"
    }
}
