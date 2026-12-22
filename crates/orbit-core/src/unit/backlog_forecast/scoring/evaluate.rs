//! Forecast scoring pass and actuals/rework helpers.

use chrono::{DateTime, Duration, Utc};
use orbit_store::contract::StoredBacklogForecast;
use orbit_types::task::{Task, TaskRelationType, TaskStatus, complexity_bucket};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::accumulator::{
    ABANDONED_OUTCOME_VERSION, Excluded, IN_ORIGIN_REPAIR_VERSION, LegacyCohort, METRICS,
    StoredTask, TOTALS, TaskScore, VersionHits, log_residual, median_residual, round,
    scorable_forecast_series, stored_quantiles, subset_quantiles_json, task_hours_measure,
    unscorable_snapshot_reason, valid_subset_tasks,
};
use super::{ATTEMPT_USAGE_VERSION, TASK_POPULATION};
use crate::unit::backlog_forecast::history::LoadedForecastHistory;
use crate::unit::backlog_forecast::model::Draw;
use crate::unit::backlog_forecast::outcomes::{self, EpisodeOutcome, TaskEpisodes};
use crate::unit::backlog_forecast::rework::DEFECT_RECORD_TAG;
use crate::unit::backlog_forecast::{ForecastRun, forecast_usage};

/// A done task's slot work after `after`, as model 10 simulates it: each
/// attempt that settled without delivering holds its slot from admission
/// (or `after`) to settlement, and the delivery counts its invocation hours
/// since the last such settlement. Without readable status history every
/// post-forecast invocation counts as the delivery.
pub(in crate::unit::backlog_forecast) fn attempt_work_hours(
    runs: &[ForecastRun],
    episodes: Option<&TaskEpisodes>,
    after: DateTime<Utc>,
    done: Option<DateTime<Utc>>,
) -> f64 {
    let Some(episodes) = episodes else {
        return forecast_usage(runs, Some(after)).hours;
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
    setbacks + forecast_usage(runs, Some(since)).hours
}

/// Score `stored` (newest first) against the tasks' current records, their
/// done times and their invocations. The top-level hit rates are
/// `current_version`'s.
pub(in crate::unit::backlog_forecast) fn score_backlog_forecasts(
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
                let used = forecast_usage(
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
            let used = forecast_usage(task_runs, Some(forecast.forecast_at));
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
                "regression_rework": {
                    "followups": hits.rework[0].to_json(),
                    "work_hours": hits.rework[1].to_json(),
                    "tokens": hits.rework[2].to_json(),
                    "usd": hits.rework[3].to_json(),
                },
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
        || !fix.tags.iter().any(|tag| tag == DEFECT_RECORD_TAG)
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
            }) && forecast_usage(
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
    let mut total = Draw::ZERO;
    let mut rework = Draw::ZERO;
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
        let used = forecast_usage(&bounded, Some(forecast.forecast_at));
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
            Draw::ZERO
        } else if unmeasured_done {
            Draw::MISSING
        } else {
            Draw {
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
    let time_to_drain_hours =
        drained.then(|| round((last - forecast.forecast_at).num_seconds().max(0) as f64 / 3600.0));
    json!({
        "drained": drained,
        "time_to_drain_hours": time_to_drain_hours,
        "tokens": total.tokens.map(round),
        "usd": total.usd.map(round),
        "regression_rework": {
            "followups": fixes.len(),
            "work_hours": rework.hours.map(round),
            "tokens": rework.tokens.map(round),
            "usd": rework.usd.map(round),
        },
    })
}
