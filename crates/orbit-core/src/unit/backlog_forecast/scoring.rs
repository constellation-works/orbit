//! The scoring pass: stored forecasts against what their tasks did.
//!
//! Each stored task is scored on its own (its actual hours, tokens and USD
//! after the forecast against its stored p50 and p90), and a forecast whose
//! tasks have all finished is scored as a whole (time to drain, total USD
//! and tokens). A task since rejected, archived or deleted, or whose
//! complexity changed (re-scoped), is excluded and counted; a forecast with
//! an exclusion is not scored as a whole, since the original cohort lacks
//! comparable actuals. This includes done tasks without measured usage.
//!
//! From model 5 [ORB-18688] a rejected or archived task is a genuine
//! outcome the forecast samples, not an exclusion: it is abandoned, its
//! spend after the forecast counts toward the totals, and a forecast whose
//! other tasks are done is settled without draining (`not_drained`), so
//! its time to drain is never scored from the tasks that happened to
//! finish. A blocked task stays pending. Earlier versions keep their
//! original exclusions.
//!
//! From model 9 [ORB-18691] a forecast's regression rework is matched by
//! `regression_from` links to its original cohort, and its whole totals
//! stay provisional until the 90-day observation cutoff. Earlier versions
//! score without rework.
//!
//! From model 10 [ORB-18859] a stored task's forecast is the work hours,
//! tokens and USD of every attempt the simulation started, failed, blocked
//! and abandoned ones included. Its actual is the same measure: tokens and
//! USD of every invocation after the forecast, and work hours as the slot
//! hold of each attempt that settled without delivering after it, plus the
//! delivery's invocation hours since the last of them. Elapsed time spent
//! waiting to return is not work. Earlier versions stored one delivery draw
//! and keep their original measure (`task_hours_measure`).
//!
//! Each forecast row also carries its `residual`: the median over its scored
//! tasks of `ln(actual / p50)` per metric (hours, tokens, USD) and, when the
//! forecast is scored whole, the same log ratio of its time to drain. Log
//! ratios are signed around zero and comparable across task sizes; a value
//! is absent where the actual or the p50 is not positive.
//!
//! Task-level hit rates count each task once per model version
//! [ORB-21949]: its first stored forecast of that version taken while it
//! had not started ([`TASK_POPULATION`]), among the forecasts that score it.
//! A forecast taken after work started predicts only the rest, and every
//! hourly snapshot of a task would otherwise count as another task. The
//! residual correction trains on the same population. `task_level` holds
//! the version's rates and `task_level_by_complexity` the same rates per
//! complexity bucket. Each forecast row's `residual` still reads every
//! task that forecast scored.
//!
//! Hits are kept per model version: a version's quantiles mean something
//! different from another's, so the top-level hit rates describe the
//! current version alone and `by_model_version` holds every version's own.

use chrono::{DateTime, Duration, Utc};
use orbit_store::contract::StoredBacklogForecast;
use orbit_types::task::{
    Task, TaskRelationType, TaskStatus, complexity_bucket, complexity_bucket_ord,
};
use orbit_types::workflow::RESIDENT_TAG;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::ForecastRun;
use super::history::{CompletionRoute, LoadedForecastHistory};
use super::outcomes::{self, EpisodeOutcome, TaskEpisodes};
use crate::unit::statistics;

/// The forecasts task-level calibration and the residual correction read:
/// per task, the first stored forecast taken while it had not started.
pub(super) const TASK_POPULATION: &str = "first_not_started_forecast_per_task";

const METRICS: [&str; 3] = ["hours", "tokens", "usd"];

/// The first model version that samples abandoned work.
const ABANDONED_OUTCOME_VERSION: u32 = 5;

/// The first model version whose stored task forecast covers every
/// simulated attempt, under `work_hours` rather than `hours`.
pub(super) const ATTEMPT_USAGE_VERSION: u32 = 10;

const TOTALS: [&str; 3] = ["time_to_drain_hours", "tokens", "usd"];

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
const IN_ORIGIN_REPAIR_VERSION: u32 = 21;

/// One task as a stored forecast recorded it.
#[derive(Deserialize)]
struct StoredTask {
    id: String,
    complexity: String,
    #[serde(default)]
    in_progress: bool,
    #[serde(default)]
    forecast: Value,
    #[serde(default)]
    drain_hold: Option<Value>,
    #[serde(default)]
    unforecastable: Option<String>,
}

/// One task's scored forecast: when it was taken, its complexity, and per
/// metric the actual and the quantiles it was scored against.
struct TaskScore {
    forecast_at: DateTime<Utc>,
    complexity: String,
    scored: [Option<(f64, Value)>; 3],
}

/// How many actuals fell at or under p50 and p90.
#[derive(Default, Clone, Copy)]
struct Hits {
    n: u64,
    under_p50: u64,
    under_p90: u64,
}

impl Hits {
    fn add(&mut self, actual: f64, quantiles: &Value) {
        let (Some(p50), Some(p90)) = (
            quantiles.get("p50").and_then(Value::as_f64),
            quantiles.get("p90").and_then(Value::as_f64),
        ) else {
            return;
        };
        self.n += 1;
        self.under_p50 += u64::from(actual <= p50);
        self.under_p90 += u64::from(actual <= p90);
    }

    fn to_json(self) -> Value {
        let share = |hits: u64| (self.n > 0).then(|| hits as f64 / self.n as f64);
        json!({
            "n": self.n,
            "under_p50": share(self.under_p50),
            "under_p90": share(self.under_p90),
        })
    }
}

#[derive(Default)]
struct NoDeliveryReasons {
    follower_claim: u64,
    resident: u64,
    resolved_outside_drain: u64,
    unknown: u64,
}

impl NoDeliveryReasons {
    fn record(&mut self, task: &Task, route: Option<&CompletionRoute>) {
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

    fn total(&self) -> u64 {
        self.follower_claim + self.resident + self.resolved_outside_drain + self.unknown
    }

    fn add(&mut self, other: &Self) {
        self.follower_claim += other.follower_claim;
        self.resident += other.resident;
        self.resolved_outside_drain += other.resolved_outside_drain;
        self.unknown += other.unknown;
    }
}

#[derive(Default)]
struct Excluded {
    rejected: u64,
    rescoped: u64,
    missing: u64,
    no_delivery: NoDeliveryReasons,
}

impl Excluded {
    fn total(&self) -> u64 {
        self.rejected + self.rescoped + self.missing + self.no_delivery.total()
    }

    fn to_json(&self) -> Value {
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
struct VersionHits {
    forecasts: u64,
    task: [Hits; 3],
    task_by_complexity: BTreeMap<String, [Hits; 3]>,
    adjusted_total: [Hits; 3],
    baseline_total: [Hits; 3],
    subset_total: [Hits; 3],
    baseline_subset_total: [Hits; 3],
    /// Settled whole forecasts, and those of them that never drained.
    settled: u64,
    not_drained: u64,
    /// Settled schedulable-subset forecasts, and those that never drained.
    subset_settled: u64,
    subset_not_drained: u64,
    /// Stored snapshots carrying no scorable series at all, by reason.
    unscorable_forecasts: u64,
    unscorable_reasons: BTreeMap<&'static str, u64>,
    rework: [Hits; 4],
}

impl VersionHits {
    fn task_level(&self) -> Value {
        json!({
            "hours": self.task[0].to_json(),
            "tokens": self.task[1].to_json(),
            "usd": self.task[2].to_json(),
        })
    }

    fn task_level_by_complexity(&self) -> Value {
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

    fn add_task(&mut self, score: &TaskScore) {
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

    fn forecast_level(&self) -> Value {
        let total_hits = |hits: &[Hits; 3]| {
            json!({
                "time_to_drain_hours": hits[0].to_json(),
                "tokens": hits[1].to_json(),
                "usd": hits[2].to_json(),
            })
        };
        let adjusted = total_hits(&self.adjusted_total);
        json!({
            // Preserve the existing API fields as adjusted-only aliases.
            "time_to_drain_hours": adjusted["time_to_drain_hours"],
            "tokens": adjusted["tokens"],
            "usd": adjusted["usd"],
            "adjusted": adjusted,
            "pre_regression_baseline": total_hits(&self.baseline_total),
            "schedulable_subset": total_hits(&self.subset_total),
            "pre_regression_baseline_schedulable_subset": total_hits(&self.baseline_subset_total),
            "series": FORECAST_SERIES.iter().map(|(key, scores)| json!({"key": key, "scores": scores})).collect::<Vec<_>>(),
            "settled": self.settled,
            "not_drained": self.not_drained,
            "subset_settled": self.subset_settled,
            "subset_not_drained": self.subset_not_drained,
            "unscorable_forecasts": self.unscorable_forecasts,
            "unscorable_reasons": self.unscorable_reasons,
        })
    }
}

/// Pre-model-9 settlement state accumulated while walking a cohort's tasks.
struct LegacyCohort {
    excluded: Excluded,
    pending: u64,
    done: u64,
    abandoned: u64,
    last_done: Option<DateTime<Utc>>,
    tokens_total: Option<f64>,
    usd_total: Option<f64>,
}

impl LegacyCohort {
    fn settle(&self, forecast_at: DateTime<Utc>) -> (bool, bool, bool, Option<Value>) {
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
fn stored_quantiles(result_json: &str) -> Value {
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
fn task_hours_measure(version: u32) -> &'static str {
    if version >= ATTEMPT_USAGE_VERSION {
        "attempt_work_hours"
    } else {
        "delivery_hours"
    }
}

/// A done task's slot work after `after`, as model 10 simulates it: each
/// attempt that settled without delivering holds its slot from admission
/// (or `after`) to settlement, and the delivery counts its invocation hours
/// since the last such settlement. Without readable status history every
/// post-forecast invocation counts as the delivery.
pub(super) fn attempt_work_hours(
    runs: &[ForecastRun],
    episodes: Option<&TaskEpisodes>,
    after: DateTime<Utc>,
    done: Option<DateTime<Utc>>,
) -> f64 {
    let Some(episodes) = episodes else {
        return super::forecast_usage(runs, Some(after)).hours;
    };
    let setbacks: f64 = episodes
        .settled
        .iter()
        .filter(|(_, settled, outcome)| {
            *outcome != EpisodeOutcome::Delivered
                && *settled > after
                && done.is_none_or(|done| *settled <= done)
        })
        .map(|(admitted, settled, _)| outcomes::hours_between((*admitted).max(after), *settled))
        .sum();
    let since = episodes
        .last_setback(done)
        .map_or(after, |setback| setback.max(after));
    setbacks + super::forecast_usage(runs, Some(since)).hours
}

/// `ln(actual / p50)` for one scored actual: positive when the work took
/// longer or cost more than the forecast's median, negative when less. Not
/// defined (so not plotted) when either side is not positive.
fn log_residual(actual: f64, quantiles: &Value) -> Option<f64> {
    let p50 = quantiles.get("p50").and_then(Value::as_f64)?;
    (actual > 0.0 && p50 > 0.0).then(|| (actual / p50).ln())
}

/// The median of `values`, rounded to three places; `None` when empty.
fn median_residual(values: &mut [f64]) -> Option<f64> {
    statistics::median(values).map(|median| (median * 1000.0).round() / 1000.0)
}

fn round(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// Whether `quantiles` carries both numeric p50 and p90 for at least one metric.
fn carries_series(quantiles: &Value) -> bool {
    TOTALS
        .iter()
        .any(|key| quantiles[*key]["p50"].is_number() && quantiles[*key]["p90"].is_number())
}

/// The subset tasks recorded without an `unforecastable` marker when they form
/// a strict non-empty subset matching any stored subset counts.
fn valid_subset_tasks<'a>(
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
fn scorable_forecast_series(result: &Value, has_valid_subset: bool) -> Vec<&'static str> {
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

fn subset_quantiles_json(value: &Value) -> Option<Value> {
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
fn unscorable_snapshot_reason(result: &Value, stored_tasks: &[StoredTask]) -> &'static str {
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

/// Score `stored` (newest first) against the tasks' current records, their
/// done times and their invocations. The top-level hit rates are
/// `current_version`'s.
pub(super) fn score_backlog_forecasts(
    stored: &[StoredBacklogForecast],
    loaded: &LoadedForecastHistory,
    runs: &HashMap<String, Vec<ForecastRun>>,
    current_version: u32,
    now: DateTime<Utc>,
) -> Value {
    let tasks = &loaded.tasks;
    let done_at = &loaded.done_at;
    let mut versions: BTreeMap<u32, VersionHits> = BTreeMap::new();
    let mut all_excluded = Excluded::default();
    let mut forecasts = Vec::new();
    let mut mature_forecasts = 0usize;
    // Task-level population: per (version, task), the first not-started
    // forecast that scores it.
    let mut task_scores: BTreeMap<(u32, String), TaskScore> = BTreeMap::new();
    for forecast in stored {
        let hits = versions.entry(forecast.model_version).or_default();
        hits.forecasts += 1;
        let stored_tasks: Vec<StoredTask> =
            serde_json::from_str(&forecast.tasks_json).unwrap_or_default();
        let result = stored_quantiles(&forecast.result_json);
        let subset_tasks = valid_subset_tasks(&stored_tasks, &result);
        let has_valid_subset = subset_tasks.is_some();
        let scorable_series = scorable_forecast_series(&result, has_valid_subset);
        let unscorable_reason = if scorable_series.is_empty() {
            let reason = unscorable_snapshot_reason(&result, &stored_tasks);
            hits.unscorable_forecasts += 1;
            *hits.unscorable_reasons.entry(reason).or_default() += 1;
            Some(reason)
        } else {
            None
        };
        let mut whole_cohort = LegacyCohort::default();
        let mut subset_cohort = LegacyCohort::default();
        let samples_abandoned = forecast.model_version >= ABANDONED_OUTCOME_VERSION;
        let attempt_usage = forecast.model_version >= ATTEMPT_USAGE_VERSION;
        // Each scored task's `ln(actual / p50)` per metric, for the residual
        // series; the same actuals and quantiles the hit rates read.
        let mut task_residuals: [Vec<f64>; 3] = Default::default();
        for stored_task in &stored_tasks {
            let in_subset = has_valid_subset && stored_task.unforecastable.is_none();
            let Some(task) = tasks.get(&stored_task.id) else {
                whole_cohort.excluded.missing += 1;
                if in_subset {
                    subset_cohort.excluded.missing += 1;
                }
                continue;
            };
            let ended_unfinished =
                matches!(task.status, TaskStatus::Rejected | TaskStatus::Archived);
            if ended_unfinished && !samples_abandoned {
                whole_cohort.excluded.rejected += 1;
                if in_subset {
                    subset_cohort.excluded.rejected += 1;
                }
                continue;
            }
            if complexity_bucket(task.complexity.map(|c| c.as_str())) != stored_task.complexity {
                whole_cohort.excluded.rescoped += 1;
                if in_subset {
                    subset_cohort.excluded.rescoped += 1;
                }
                continue;
            }
            if ended_unfinished {
                // What it spent before ending counts; it never delivered,
                // so its own hours are not scored.
                whole_cohort.abandoned += 1;
                let used = super::forecast_usage(
                    runs.get(&stored_task.id).map_or(&[][..], Vec::as_slice),
                    Some(forecast.forecast_at),
                );
                whole_cohort.tokens_total = whole_cohort
                    .tokens_total
                    .zip(used.tokens)
                    .map(|(sum, one)| sum + one);
                whole_cohort.usd_total = whole_cohort
                    .usd_total
                    .zip(used.usd)
                    .map(|(sum, one)| sum + one);
                if in_subset {
                    subset_cohort.abandoned += 1;
                    subset_cohort.tokens_total = subset_cohort
                        .tokens_total
                        .zip(used.tokens)
                        .map(|(sum, one)| sum + one);
                    subset_cohort.usd_total = subset_cohort
                        .usd_total
                        .zip(used.usd)
                        .map(|(sum, one)| sum + one);
                }
                continue;
            }
            if task.status != TaskStatus::Done
                || (forecast.model_version >= 9
                    && !done_at
                        .get(&stored_task.id)
                        .is_some_and(|at| *at <= forecast.forecast_at + Duration::days(90)))
            {
                whole_cohort.pending += 1;
                if in_subset {
                    subset_cohort.pending += 1;
                }
                continue;
            }
            let task_runs = runs.get(&stored_task.id).map_or(&[][..], Vec::as_slice);
            let used = super::forecast_usage(task_runs, Some(forecast.forecast_at));
            let finished = done_at.get(&stored_task.id).copied().or(used.last_end);
            whole_cohort.last_done = whole_cohort.last_done.max(finished);
            if in_subset {
                subset_cohort.last_done = subset_cohort.last_done.max(finished);
            }
            if used.invocations == 0 {
                let route = loaded.completion_routes.get(&stored_task.id);
                whole_cohort.excluded.no_delivery.record(task, route);
                whole_cohort.tokens_total = None;
                whole_cohort.usd_total = None;
                if in_subset {
                    subset_cohort.excluded.no_delivery.record(task, route);
                    subset_cohort.tokens_total = None;
                    subset_cohort.usd_total = None;
                }
                continue;
            }
            whole_cohort.done += 1;
            whole_cohort.tokens_total = whole_cohort
                .tokens_total
                .zip(used.tokens)
                .map(|(sum, one)| sum + one);
            whole_cohort.usd_total = whole_cohort
                .usd_total
                .zip(used.usd)
                .map(|(sum, one)| sum + one);
            if in_subset {
                subset_cohort.done += 1;
                subset_cohort.tokens_total = subset_cohort
                    .tokens_total
                    .zip(used.tokens)
                    .map(|(sum, one)| sum + one);
                subset_cohort.usd_total = subset_cohort
                    .usd_total
                    .zip(used.usd)
                    .map(|(sum, one)| sum + one);
            }
            let (hours, hours_key) = if attempt_usage {
                let work = attempt_work_hours(
                    task_runs,
                    loaded.task_episodes.get(&stored_task.id),
                    forecast.forecast_at,
                    done_at.get(&stored_task.id).copied(),
                );
                (work, "work_hours")
            } else {
                (used.hours, "hours")
            };
            let actuals = [Some(hours), used.tokens, used.usd];
            let keys = [hours_key, METRICS[1], METRICS[2]];
            let mut scored: [Option<(f64, Value)>; 3] = [None, None, None];
            for (index, key) in keys.iter().enumerate() {
                if let Some(actual) = actuals[index] {
                    scored[index] = Some((actual, stored_task.forecast[*key].clone()));
                    task_residuals[index].extend(log_residual(actual, &stored_task.forecast[*key]));
                }
            }
            let not_started = !stored_task.in_progress
                && done_at
                    .get(&stored_task.id)
                    .is_none_or(|at| *at > forecast.forecast_at);
            let key = (forecast.model_version, stored_task.id.clone());
            if not_started
                && task_scores
                    .get(&key)
                    .is_none_or(|kept| forecast.forecast_at < kept.forecast_at)
            {
                task_scores.insert(
                    key,
                    TaskScore {
                        forecast_at: forecast.forecast_at,
                        complexity: stored_task.complexity.clone(),
                        scored,
                    },
                );
            }
        }
        let cutoff = forecast.forecast_at + Duration::days(90);
        let is_unscorable = unscorable_reason.is_some();
        let has_observation_cutoff = forecast.model_version >= 9 && !is_unscorable;
        let provisional = has_observation_cutoff && now < cutoff;
        if has_observation_cutoff && now >= cutoff {
            mature_forecasts += 1;
        }
        let all_initial_ids: BTreeSet<&str> =
            stored_tasks.iter().map(|task| task.id.as_str()).collect();
        let (mut settled, mut whole, mut drained, mut actual) =
            whole_cohort.settle(forecast.forecast_at);
        let (mut scored_subset, mut subset_drained, mut subset_actual) = if has_valid_subset {
            let (_, scored, drained, actual) = subset_cohort.settle(forecast.forecast_at);
            (scored, drained, actual)
        } else {
            (false, false, None)
        };
        if is_unscorable {
            settled = false;
            whole = false;
            drained = false;
            actual = None;
            scored_subset = false;
            subset_drained = false;
            subset_actual = None;
        } else if forecast.model_version >= 9 {
            settled = !provisional;
            whole = settled && whole_cohort.excluded.total() == 0 && !stored_tasks.is_empty();
            let all_refs: Vec<&StoredTask> = stored_tasks.iter().collect();
            actual = settled.then(|| {
                rework_actuals(forecast, &all_refs, &all_initial_ids, tasks, done_at, runs)
            });
            drained = actual
                .as_ref()
                .is_some_and(|value| value["drained"] == true);
            if whole && let Some(actual) = &actual {
                for (index, metric) in ["followups", "work_hours", "tokens", "usd"]
                    .iter()
                    .enumerate()
                {
                    if let Some(value) = actual["regression_rework"][metric].as_f64() {
                        hits.rework[index].add(value, &result["regression_rework"][metric]);
                    }
                }
            }
            if let Some(subset_refs) = &subset_tasks {
                let subset_settled = !provisional;
                scored_subset = subset_settled && subset_cohort.excluded.total() == 0;
                subset_actual = subset_settled.then(|| {
                    let mut value = rework_actuals(
                        forecast,
                        subset_refs,
                        &all_initial_ids,
                        tasks,
                        done_at,
                        runs,
                    );
                    value["tasks"] = json!(subset_refs.len());
                    value["of"] = json!(stored_tasks.len());
                    value
                });
                subset_drained = subset_actual
                    .as_ref()
                    .is_some_and(|value| value["drained"] == true);
            }
        } else if let Some(subset_refs) = &subset_tasks
            && let Some(value) = subset_actual.as_mut()
        {
            value["tasks"] = json!(subset_refs.len());
            value["of"] = json!(stored_tasks.len());
        }
        if whole {
            hits.settled += 1;
            hits.not_drained += u64::from(!drained);
        }
        if scored_subset {
            hits.subset_settled += 1;
            hits.subset_not_drained += u64::from(!subset_drained);
        }
        let mut drain_residual = None;
        if whole && let Some(actual) = &actual {
            for (index, key) in TOTALS.iter().enumerate() {
                if let Some(value) = actual[*key].as_f64() {
                    hits.adjusted_total[index].add(value, &result[*key]);
                    // Compare the displayed baseline against the same observed
                    // whole outcome, without filling withheld adjusted totals.
                    hits.baseline_total[index].add(value, &result["pre_regression_baseline"][*key]);
                    if index == 0 {
                        drain_residual = log_residual(value, &result[*key]);
                    }
                }
            }
        }
        let mut subset_drain_residual = None;
        if scored_subset && let Some(actual) = &subset_actual {
            for (index, key) in TOTALS.iter().enumerate() {
                if let Some(value) = actual[*key].as_f64() {
                    hits.subset_total[index].add(value, &result["schedulable_subset"][*key]);
                    // Score the baseline subset independently, without
                    // substituting baseline values for adjusted ones.
                    hits.baseline_subset_total[index].add(
                        value,
                        &result["pre_regression_baseline"]["schedulable_subset"][*key],
                    );
                    if index == 0 {
                        subset_drain_residual =
                            log_residual(value, &result["schedulable_subset"][*key]);
                    }
                }
            }
        }
        let [hours_residuals, tokens_residuals, usd_residuals] = &mut task_residuals;
        let residual = json!({
            "hours": {"n": hours_residuals.len(), "median": median_residual(hours_residuals)},
            "tokens": {"n": tokens_residuals.len(), "median": median_residual(tokens_residuals)},
            "usd": {"n": usd_residuals.len(), "median": median_residual(usd_residuals)},
            "time_to_drain_hours": drain_residual.map(|value| (value * 1000.0).round() / 1000.0),
            "schedulable_subset_time_to_drain_hours": subset_drain_residual
                .map(|value| (value * 1000.0).round() / 1000.0),
        });
        let excluded = &whole_cohort.excluded;
        all_excluded.rejected += excluded.rejected;
        all_excluded.rescoped += excluded.rescoped;
        all_excluded.missing += excluded.missing;
        all_excluded.no_delivery.add(&excluded.no_delivery);
        forecasts.push(json!({
            "forecast_at": forecast.forecast_at.to_rfc3339(),
            "model_version": forecast.model_version,
            "tasks": stored_tasks.len(),
            "done": whole_cohort.done,
            "pending": whole_cohort.pending,
            "abandoned": whole_cohort.abandoned,
            "excluded": excluded.to_json(),
            "settled": settled,
            "provisional": provisional,
            "observation_cutoff": has_observation_cutoff.then(|| cutoff.to_rfc3339()),
            "scored_whole": whole,
            "scored_subset": scored_subset,
            "forecast": {
                "time_to_drain_hours": result["time_to_drain_hours"],
                "tokens": result["tokens"],
                "usd": result["usd"],
            },
            "pre_regression_baseline": result.get("pre_regression_baseline").map(|baseline| json!({
                "time_to_drain_hours": baseline["time_to_drain_hours"],
                "tokens": baseline["tokens"],
                "usd": baseline["usd"],
            })),
            "schedulable_subset": subset_quantiles_json(&result["schedulable_subset"]),
            "pre_regression_baseline_schedulable_subset": subset_quantiles_json(
                &result["pre_regression_baseline"]["schedulable_subset"],
            ),
            "scorable_series": scorable_series,
            "unscorable_reason": unscorable_reason,
            "actual": actual,
            "subset_actual": subset_actual,
            "residual": residual,
        }));
    }
    for ((version, _), score) in &task_scores {
        versions.entry(*version).or_default().add_task(score);
    }
    let current = versions.remove(&current_version).unwrap_or_default();
    let mut by_model_version: Vec<Value> = versions
        .iter()
        .map(|(version, hits)| (*version, hits))
        .chain(std::iter::once((current_version, &current)))
        .filter(|(_, hits)| hits.forecasts > 0)
        .map(|(version, hits)| {
            json!({
                "model_version": version,
                "forecasts": hits.forecasts,
                "task_hours_measure": task_hours_measure(version),
                "task_population": TASK_POPULATION,
                "task_level": hits.task_level(),
                "task_level_by_complexity": hits.task_level_by_complexity(),
                "forecast_level": hits.forecast_level(),
                "regression_rework": {"followups": hits.rework[0].to_json(), "work_hours": hits.rework[1].to_json(), "tokens": hits.rework[2].to_json(), "usd": hits.rework[3].to_json()},
            })
        })
        .collect();
    by_model_version.sort_by_key(|row| std::cmp::Reverse(row["model_version"].as_u64()));
    json!({
        "model_version": current_version,
        "horizon_days": 90,
        "mature_forecasts": mature_forecasts,
        "unscorable_forecasts": current.unscorable_forecasts,
        "unscorable_reasons": current.unscorable_reasons,
        "forecasts": forecasts,
        "task_hours_measure": task_hours_measure(current_version),
        "task_population": TASK_POPULATION,
        "task_level": current.task_level(),
        "task_level_by_complexity": current.task_level_by_complexity(),
        "forecast_level": current.forecast_level(),
        "by_model_version": by_model_version,
        "excluded": all_excluded.to_json(),
    })
}

/// Whether `fix_id` is a `defect-record` fix spawned from every origin it
/// regresses, each of which has measured invocations after the forecast.
/// Hand repairs (no `defect-record` tag or no `spawned_from` link) and
/// forecasts of earlier models keep their missing spend.
fn repaired_in_measured_origin(
    forecast: &StoredBacklogForecast,
    fix_id: &str,
    tasks: &HashMap<String, Task>,
    runs: &HashMap<String, Vec<ForecastRun>>,
) -> bool {
    let Some(fix) = tasks.get(fix_id) else {
        return false;
    };
    if forecast.model_version < IN_ORIGIN_REPAIR_VERSION
        || !fix
            .tags
            .iter()
            .any(|tag| tag == super::rework::DEFECT_RECORD_TAG)
    {
        return false;
    }
    let mut origins = fix
        .relations
        .iter()
        .filter(|link| link.relation_type == TaskRelationType::RegressionFrom)
        .peekable();
    origins.peek().is_some()
        && origins.all(|origin| {
            let target = origin.target.as_str();
            fix.relations.iter().any(|link| {
                link.relation_type == TaskRelationType::SpawnedFrom
                    && link.target.as_str() == target
            }) && super::forecast_usage(
                runs.get(target).map_or(&[][..], Vec::as_slice),
                Some(forecast.forecast_at),
            )
            .invocations
                > 0
        })
}

/// One generation of actually filed fixes, including filings after the
/// original queue went empty. Initial fixes are never charged twice.
fn rework_actuals(
    forecast: &StoredBacklogForecast,
    initial: &[&StoredTask],
    all_initial_ids: &BTreeSet<&str>,
    tasks: &HashMap<String, Task>,
    done_at: &HashMap<String, DateTime<Utc>>,
    runs: &HashMap<String, Vec<ForecastRun>>,
) -> Value {
    let cutoff = forecast.forecast_at + Duration::days(90);
    // Models before 19 omit drain_hold and retain their original population.
    let drain_ids: BTreeSet<&str> = initial
        .iter()
        .filter(|task| task.drain_hold.is_none())
        .map(|task| task.id.as_str())
        .collect();
    let fixes: Vec<&Task> = tasks
        .values()
        .filter(|task| {
            !all_initial_ids.contains(task.id.as_str())
                && task.created_at >= forecast.forecast_at
                && task.created_at <= cutoff
                && task.relations.iter().any(|link| {
                    link.relation_type == TaskRelationType::RegressionFrom
                        && drain_ids.contains(link.target.as_str())
                })
        })
        .collect();
    let mut total = super::model::Draw::ZERO;
    let mut rework = super::model::Draw::ZERO;
    let mut drained = true;
    let mut last = forecast.forecast_at;
    for (id, is_fix, in_drain) in initial
        .iter()
        .map(|task| (task.id.as_str(), false, task.drain_hold.is_none()))
        .chain(fixes.iter().map(|task| (task.id.as_str(), true, true)))
    {
        if in_drain {
            if let Some(done) = done_at.get(id).filter(|done| **done <= cutoff) {
                last = last.max(*done);
            } else {
                drained = false;
            }
        }
        let bounded: Vec<ForecastRun> = runs
            .get(id)
            .into_iter()
            .flatten()
            .filter(|run| run.start < cutoff)
            .map(|run| ForecastRun {
                start: run.start,
                end: run.end.min(cutoff),
                tokens: (run.end <= cutoff).then_some(run.tokens).flatten(),
                usd: (run.end <= cutoff).then_some(run.usd).flatten(),
            })
            .collect();
        let used = super::forecast_usage(&bounded, Some(forecast.forecast_at));
        let unmeasured_done = used.invocations == 0
            && tasks
                .get(id)
                .is_some_and(|task| task.status == TaskStatus::Done);
        let draw = if unmeasured_done
            && is_fix
            && repaired_in_measured_origin(forecast, id, tasks, runs)
        {
            // Model 21 recognises this repair as inside its origin's
            // measured delivery: that spend is already in the origin's draw,
            // so it adds nothing and erases nothing.
            super::model::Draw::ZERO
        } else if unmeasured_done {
            super::model::Draw::MISSING
        } else {
            super::model::Draw {
                hours: Some(used.hours),
                tokens: used.tokens,
                usd: used.usd,
            }
        };
        total.add(&draw);
        if is_fix {
            rework.add(&draw);
        }
    }
    json!({
        "drained": drained,
        "time_to_drain_hours": drained.then(|| round((last - forecast.forecast_at).num_seconds().max(0) as f64 / 3600.0)),
        "tokens": total.tokens.map(round), "usd": total.usd.map(round),
        "regression_rework": {"followups": fixes.len(), "work_hours": rework.hours.map(round), "tokens": rework.tokens.map(round), "usd": rework.usd.map(round)},
    })
}
