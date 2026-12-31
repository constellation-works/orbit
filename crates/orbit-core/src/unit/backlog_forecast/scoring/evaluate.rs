//! Forecast scoring pass and actuals/rework helpers.

use chrono::{DateTime, Duration, Utc};
use orbit_store::contract::StoredBacklogForecast;
use orbit_types::task::{Task, TaskRelationType, TaskStatus, complexity_bucket};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::accumulator::{
    ABANDONED_OUTCOME_VERSION, Excluded, Hits, IN_ORIGIN_REPAIR_VERSION, LegacyCohort, METRICS,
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

/// One stored forecast, parsed for the scoring phases.
struct Snapshot<'a> {
    forecast: &'a StoredBacklogForecast,
    stored_tasks: &'a [StoredTask],
    /// Its stored quantiles.
    result: &'a Value,
    /// The schedulable subset, when the stored tasks form a valid one.
    subset_tasks: Option<Vec<&'a StoredTask>>,
    is_unscorable: bool,
}

/// One forecast's tasks, tallied against what they did.
#[derive(Default)]
struct TaskTally {
    whole_cohort: LegacyCohort,
    subset_cohort: LegacyCohort,
}

/// What one forecast as a whole, and its schedulable subset, came to. The
/// default is an unscorable forecast's: nothing settled, scored or observed.
#[derive(Default)]
struct Settlement {
    /// The 90-day observation cutoff, for a scorable model-9 or later forecast.
    observation_cutoff: Option<DateTime<Utc>>,
    provisional: bool,
    settled: bool,
    whole: bool,
    drained: bool,
    actual: Option<Value>,
    scored_subset: bool,
    subset_drained: bool,
    subset_actual: Option<Value>,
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
    let mut versions: BTreeMap<u32, VersionHits> = BTreeMap::new();
    let mut all_excluded = Excluded::default();
    let mut forecasts = Vec::new();
    let mut mature_forecasts = 0usize;
    // Task-level population: per (version, task), the first not-started
    // forecast that scores it, paired with that snapshot's index in `stored`
    // and `forecasts`.
    let mut task_scores: BTreeMap<(u32, String), (usize, TaskScore)> = BTreeMap::new();
    for (forecast_index, forecast) in stored.iter().enumerate() {
        let hits = versions.entry(forecast.model_version).or_default();
        hits.forecasts += 1;
        let stored_tasks: Vec<StoredTask> =
            serde_json::from_str(&forecast.tasks_json).unwrap_or_default();
        let result = stored_quantiles(&forecast.result_json);
        let subset_tasks = valid_subset_tasks(&stored_tasks, &result);
        let scorable_series = scorable_forecast_series(&result, subset_tasks.is_some());
        let unscorable_reason = if scorable_series.is_empty() {
            let reason = unscorable_snapshot_reason(&result, &stored_tasks);
            hits.unscorable_forecasts += 1;
            *hits.unscorable_reasons.entry(reason).or_default() += 1;
            Some(reason)
        } else {
            None
        };
        let snapshot = Snapshot {
            forecast,
            stored_tasks: &stored_tasks,
            result: &result,
            subset_tasks,
            is_unscorable: unscorable_reason.is_some(),
        };
        let tally = tally_tasks(&snapshot, loaded, runs, forecast_index, &mut task_scores);
        let settlement = settle_forecast(&snapshot, &tally, loaded, runs, now, hits);
        if settlement
            .observation_cutoff
            .is_some_and(|cutoff| now >= cutoff)
        {
            mature_forecasts += 1;
        }
        let (drain_residual, subset_drain_residual) = score_totals(&settlement, &result, hits);
        let residual = json!({
            "hours": {"n": 0, "median": null},
            "tokens": {"n": 0, "median": null},
            "usd": {"n": 0, "median": null},
            "time_to_drain_hours": drain_residual.map(|value| (value * 1000.0).round() / 1000.0),
            "schedulable_subset_time_to_drain_hours": subset_drain_residual
                .map(|value| (value * 1000.0).round() / 1000.0),
        });
        let excluded = &tally.whole_cohort.excluded;
        all_excluded.rejected += excluded.rejected;
        all_excluded.rescoped += excluded.rescoped;
        all_excluded.missing += excluded.missing;
        all_excluded.no_delivery.add(&excluded.no_delivery);
        forecasts.push(json!({
            "forecast_at": forecast.forecast_at.to_rfc3339(),
            "model_version": forecast.model_version,
            "tasks": stored_tasks.len(),
            "done": tally.whole_cohort.done,
            "pending": tally.whole_cohort.pending,
            "abandoned": tally.whole_cohort.abandoned,
            "excluded": excluded.to_json(),
            "settled": settlement.settled,
            "provisional": settlement.provisional,
            "observation_cutoff": settlement.observation_cutoff.map(|cutoff| cutoff.to_rfc3339()),
            "scored_whole": settlement.whole,
            "scored_subset": settlement.scored_subset,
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
            "actual": settlement.actual,
            "subset_actual": settlement.subset_actual,
            "residual": residual,
        }));
    }
    let mut snapshot_residuals: Vec<[Vec<f64>; 3]> =
        (0..stored.len()).map(|_| Default::default()).collect();
    for ((version, _), (forecast_index, score)) in &task_scores {
        versions.entry(*version).or_default().add_task(score);
        for (index, scored) in score.scored.iter().enumerate() {
            if let Some((actual, quantiles)) = scored {
                snapshot_residuals[*forecast_index][index].extend(log_residual(*actual, quantiles));
            }
        }
    }
    for (forecast, residuals) in forecasts.iter_mut().zip(&mut snapshot_residuals) {
        for (index, metric) in METRICS.iter().enumerate() {
            let values = &mut residuals[index];
            forecast["residual"][*metric] =
                json!({"n": values.len(), "median": median_residual(values)});
        }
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

/// Tally each stored task into the forecast's cohorts, and keep its score in
/// `task_scores` when this is the earliest not-started forecast of it.
fn tally_tasks(
    snapshot: &Snapshot<'_>,
    loaded: &LoadedForecastHistory,
    runs: &HashMap<String, Vec<ForecastRun>>,
    forecast_index: usize,
    task_scores: &mut BTreeMap<(u32, String), (usize, TaskScore)>,
) -> TaskTally {
    let forecast = snapshot.forecast;
    let tasks = &loaded.tasks;
    let done_at = &loaded.done_at;
    let mut tally = TaskTally::default();
    let samples_abandoned = forecast.model_version >= ABANDONED_OUTCOME_VERSION;
    let attempt_usage = forecast.model_version >= ATTEMPT_USAGE_VERSION;
    for stored_task in snapshot.stored_tasks {
        let in_subset = snapshot.subset_tasks.is_some() && stored_task.unforecastable.is_none();
        let Some(task) = tasks.get(&stored_task.id) else {
            tally.whole_cohort.excluded.missing += 1;
            if in_subset {
                tally.subset_cohort.excluded.missing += 1;
            }
            continue;
        };
        let ended_unfinished = matches!(task.status, TaskStatus::Rejected | TaskStatus::Archived);
        if ended_unfinished && !samples_abandoned {
            tally.whole_cohort.excluded.rejected += 1;
            if in_subset {
                tally.subset_cohort.excluded.rejected += 1;
            }
            continue;
        }
        if complexity_bucket(task.complexity.map(|c| c.as_str())) != stored_task.complexity {
            tally.whole_cohort.excluded.rescoped += 1;
            if in_subset {
                tally.subset_cohort.excluded.rescoped += 1;
            }
            continue;
        }
        if ended_unfinished {
            // What it spent before ending counts; it never delivered,
            // so its own hours are not scored.
            tally.whole_cohort.abandoned += 1;
            let used = forecast_usage(
                runs.get(&stored_task.id).map_or(&[][..], Vec::as_slice),
                Some(forecast.forecast_at),
            );
            tally.whole_cohort.add_usage(&used);
            if in_subset {
                tally.subset_cohort.abandoned += 1;
                tally.subset_cohort.add_usage(&used);
            }
            continue;
        }
        if task.status != TaskStatus::Done
            || (forecast.model_version >= 9
                && !done_at
                    .get(&stored_task.id)
                    .is_some_and(|at| *at <= forecast.forecast_at + Duration::days(90)))
        {
            tally.whole_cohort.pending += 1;
            if in_subset {
                tally.subset_cohort.pending += 1;
            }
            continue;
        }
        let task_runs = runs.get(&stored_task.id).map_or(&[][..], Vec::as_slice);
        let used = forecast_usage(task_runs, Some(forecast.forecast_at));
        let finished = done_at.get(&stored_task.id).copied().or(used.last_end);
        tally.whole_cohort.last_done = tally.whole_cohort.last_done.max(finished);
        if in_subset {
            tally.subset_cohort.last_done = tally.subset_cohort.last_done.max(finished);
        }
        if used.invocations == 0 {
            let route = loaded.completion_routes.get(&stored_task.id);
            tally.whole_cohort.excluded.no_delivery.record(task, route);
            tally.whole_cohort.tokens_total = None;
            tally.whole_cohort.usd_total = None;
            if in_subset {
                tally.subset_cohort.excluded.no_delivery.record(task, route);
                tally.subset_cohort.tokens_total = None;
                tally.subset_cohort.usd_total = None;
            }
            continue;
        }
        tally.whole_cohort.done += 1;
        tally.whole_cohort.add_usage(&used);
        if in_subset {
            tally.subset_cohort.done += 1;
            tally.subset_cohort.add_usage(&used);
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
                .is_none_or(|(_, kept)| forecast.forecast_at < kept.forecast_at)
        {
            task_scores.insert(
                key,
                (
                    forecast_index,
                    TaskScore {
                        forecast_at: forecast.forecast_at,
                        complexity: stored_task.complexity.clone(),
                        scored,
                    },
                ),
            );
        }
    }
    tally
}

/// Settle the tallied forecast by its model version's rules, scoring the
/// regression rework of a whole one.
fn settle_forecast(
    snapshot: &Snapshot<'_>,
    tally: &TaskTally,
    loaded: &LoadedForecastHistory,
    runs: &HashMap<String, Vec<ForecastRun>>,
    now: DateTime<Utc>,
    hits: &mut VersionHits,
) -> Settlement {
    if snapshot.is_unscorable {
        Settlement::default()
    } else if snapshot.forecast.model_version >= 9 {
        settle_observed(snapshot, tally, loaded, runs, now, hits)
    } else {
        settle_legacy(snapshot, tally)
    }
}

/// Models before 9 settle once no task is pending, without rework.
fn settle_legacy(snapshot: &Snapshot<'_>, tally: &TaskTally) -> Settlement {
    let forecast_at = snapshot.forecast.forecast_at;
    let (settled, whole, drained, actual) = tally.whole_cohort.settle(forecast_at);
    let subset = snapshot.subset_tasks.as_ref().map(|subset_refs| {
        let (_, scored, drained, actual) = tally.subset_cohort.settle(forecast_at);
        let actual =
            actual.map(|value| count_subset(value, subset_refs.len(), snapshot.stored_tasks.len()));
        (scored, drained, actual)
    });
    let (scored_subset, subset_drained, subset_actual) = subset.unwrap_or_default();
    Settlement {
        observation_cutoff: None,
        provisional: false,
        settled,
        whole,
        drained,
        actual,
        scored_subset,
        subset_drained,
        subset_actual,
    }
}

/// From model 9 a forecast settles at its observation cutoff, with the fixes
/// filed against it.
fn settle_observed(
    snapshot: &Snapshot<'_>,
    tally: &TaskTally,
    loaded: &LoadedForecastHistory,
    runs: &HashMap<String, Vec<ForecastRun>>,
    now: DateTime<Utc>,
    hits: &mut VersionHits,
) -> Settlement {
    let forecast = snapshot.forecast;
    let stored_tasks = snapshot.stored_tasks;
    let cutoff = forecast.forecast_at + Duration::days(90);
    let provisional = now < cutoff;
    let settled = !provisional;
    let all_initial_ids: BTreeSet<&str> =
        stored_tasks.iter().map(|task| task.id.as_str()).collect();
    let observe = |initial: &[&StoredTask]| {
        rework_actuals(
            forecast,
            initial,
            &all_initial_ids,
            &loaded.tasks,
            &loaded.done_at,
            runs,
        )
    };
    let has_drained = |actual: &Option<Value>| {
        actual
            .as_ref()
            .is_some_and(|value| value["drained"] == true)
    };
    let whole = settled && tally.whole_cohort.excluded.total() == 0 && !stored_tasks.is_empty();
    let all_refs: Vec<&StoredTask> = stored_tasks.iter().collect();
    let actual = settled.then(|| observe(&all_refs));
    let drained = has_drained(&actual);
    if whole && let Some(actual) = &actual {
        for (index, metric) in ["followups", "work_hours", "tokens", "usd"]
            .iter()
            .enumerate()
        {
            if let Some(value) = actual["regression_rework"][metric].as_f64() {
                hits.rework[index].add(value, &snapshot.result["regression_rework"][metric]);
            }
        }
    }
    let subset_refs = snapshot.subset_tasks.as_ref();
    let scored_subset =
        subset_refs.is_some() && settled && tally.subset_cohort.excluded.total() == 0;
    let subset_actual = subset_refs
        .filter(|_| settled)
        .map(|refs| count_subset(observe(refs), refs.len(), stored_tasks.len()));
    let subset_drained = has_drained(&subset_actual);
    Settlement {
        observation_cutoff: Some(cutoff),
        provisional,
        settled,
        whole,
        drained,
        actual,
        scored_subset,
        subset_drained,
        subset_actual,
    }
}

/// Record on a subset's `actual` how many of the forecast's tasks it covers.
fn count_subset(mut actual: Value, tasks: usize, of: usize) -> Value {
    actual["tasks"] = json!(tasks);
    actual["of"] = json!(of);
    actual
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

/// Count the settlement and score its whole and subset totals, returning the
/// log residual of each one's time to drain.
fn score_totals(
    settlement: &Settlement,
    result: &Value,
    hits: &mut VersionHits,
) -> (Option<f64>, Option<f64>) {
    if settlement.whole {
        hits.settled += 1;
        hits.not_drained += u64::from(!settlement.drained);
    }
    if settlement.scored_subset {
        hits.subset_settled += 1;
        hits.subset_not_drained += u64::from(!settlement.subset_drained);
    }
    let whole_residual = settlement
        .actual
        .as_ref()
        .filter(|_| settlement.whole)
        .and_then(|actual| {
            score_series(
                actual,
                result,
                &result["pre_regression_baseline"],
                &mut hits.adjusted_total,
                &mut hits.baseline_total,
            )
        });
    let subset_residual = settlement
        .subset_actual
        .as_ref()
        .filter(|_| settlement.scored_subset)
        .and_then(|actual| {
            score_series(
                actual,
                &result["schedulable_subset"],
                &result["pre_regression_baseline"]["schedulable_subset"],
                &mut hits.subset_total,
                &mut hits.baseline_subset_total,
            )
        });
    (whole_residual, subset_residual)
}

/// Score one observed outcome against its adjusted and baseline quantiles,
/// returning the adjusted time-to-drain log residual.
fn score_series(
    actual: &Value,
    adjusted: &Value,
    baseline: &Value,
    adjusted_hits: &mut [Hits; 3],
    baseline_hits: &mut [Hits; 3],
) -> Option<f64> {
    let mut residual = None;
    for (index, key) in TOTALS.iter().enumerate() {
        if let Some(value) = actual[*key].as_f64() {
            adjusted_hits[index].add(value, &adjusted[*key]);
            // Compare the displayed baseline against the same observed
            // outcome, without substituting it for withheld adjusted totals.
            baseline_hits[index].add(value, &baseline[*key]);
            if index == 0 {
                residual = log_residual(value, &adjusted[*key]);
            }
        }
    }
    residual
}
