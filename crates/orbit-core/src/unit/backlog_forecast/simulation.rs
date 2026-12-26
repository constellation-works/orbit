//! Monte Carlo scenario aggregation, including synthetic follow-up work.

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::correction::{self, Correction};
use super::dependencies::DependencyPlan;
use super::model::Delivery;
use super::model::{self, Draw, FORECAST_SEED, ITERATIONS, Item, Resolved, Script};
use super::outcomes::{Episode, MAX_ATTEMPTS};
use super::rework::{self, ForecastArrivalStream, GenerationLimit, RegressionRework};
use super::schedule::{self, DrainStop, HORIZON_HOURS, Scenario, ScheduleState};
use crate::unit::admission::{ForecastAdmission, ForecastWait};
use crate::unit::statistics::SplitMix64;

/// Milliseconds an isolated test fixture's server substitutes for
/// [`ARRIVALS_COMPUTE_BUDGET`]. Only dev-dependency builds with `test-support`
/// recognize this variable.
#[cfg(feature = "test-support")]
pub use orbit_common::env_vars::ORBIT_TEST_FORECAST_COMPUTE_BUDGET_MS as COMPUTE_BUDGET_ENV;

/// Wall time, from the start of a forecast, that a scenario with arrivals may
/// use before it is cut. The dashboard abandons a read at 30 seconds, and
/// serializing and scoring what follows the simulation need the margin.
pub(super) const ARRIVALS_COMPUTE_BUDGET: Duration = Duration::from_secs(20);

/// Nodes the arrival stream first draws, growing by [`ARRIVAL_BATCH_GROWTH`]
/// each time a drain outruns them.
const FIRST_ARRIVAL_BATCH: usize = 64;

const ARRIVAL_BATCH_GROWTH: usize = 4;

/// Resolved generation and compute bounds for one forecast simulation.
#[derive(Clone, Copy)]
pub(super) struct SimulationBounds {
    pub(super) max_generated: usize,
    pub(super) compute_budget: Duration,
    pub(super) deadline: Instant,
}

/// The forecast evidence one simulation draws from: the items and their
/// resolved bases, delivery history, attempt episodes, regression rework and
/// the cost correction.
pub(super) struct SimulationInputs<'a> {
    pub(super) items: &'a [Item],
    pub(super) resolved: &'a [Resolved],
    pub(super) history: &'a [Delivery],
    pub(super) episodes: &'a [Episode],
    pub(super) rework: &'a RegressionRework,
    pub(super) correction: &'a Correction,
}

/// One scenario as its report serializes it: the scenario, its members,
/// each member's exclusion reason, and whether arrivals were supported.
struct ScenarioReport<'a> {
    scenario: &'a Scenario<'a>,
    members: &'a [usize],
    reasons: &'a [Option<&'static str>],
    arrivals_supported: bool,
}

/// The bound that ended a scenario with arrivals before all its iterations.
#[derive(Clone, Copy)]
enum SimulationCut {
    GeneratedLimit,
    EventLimit,
    ComputeBudget,
}

impl SimulationCut {
    fn key(self) -> &'static str {
        match self {
            Self::GeneratedLimit => "generated_limit",
            Self::EventLimit => "event_limit",
            Self::ComputeBudget => "compute_budget",
        }
    }
}

/// The simulated totals and schedules for one scenario.
struct Outcome {
    drain: Vec<Option<f64>>,
    tokens: Vec<Option<f64>>,
    usd: Vec<Option<f64>>,
    critical_path: Vec<Option<f64>>,
    /// The critical path with regression-origin filing lag removed.
    critical_path_unfiled: Vec<Option<f64>>,
    /// Summed task-hours follow-ups waited to be filed.
    detection_waits: Vec<Option<f64>>,
    parallelism: Vec<Option<f64>>,
    /// Per [`ForecastWait::ALL`] reason: summed task wait hours.
    waits: [Vec<Option<f64>>; schedule::WAITS],
    /// Summed task-hours waiting to return after leaving the queue.
    return_waits: Vec<Option<f64>>,
    /// Over available iterations: attempts started that were blocked,
    /// failed or abandoned; tasks left without a return; tasks whose
    /// [`MAX_ATTEMPTS`]-th attempt started.
    setbacks: [u64; 3],
    no_return: u64,
    attempt_limited: u64,
    /// Iterations with hours to schedule; of those, the ones that drained
    /// and the ones that finished every scheduled initial task.
    available: u64,
    drained: u64,
    complete: u64,
    unfinished: u64,
    truncated: u64,
    /// Per task: first start hour and rank per available iteration, and
    /// how many of them it finished in.
    starts: Vec<Vec<Option<f64>>>,
    ranks: Vec<Vec<Option<f64>>>,
    finished: Vec<u64>,
    /// Per task: the slot-hours, tokens and USD its started attempts used,
    /// failed, blocked and abandoned ones included, per iteration.
    usage: Vec<[Vec<Option<f64>>; 3]>,
    /// Per complexity: summed slot-hours, tokens and USD per iteration.
    by_complexity: BTreeMap<String, [Vec<Option<f64>>; 3]>,
    rework: [Vec<Option<f64>>; 3],
    arrival_work: [Vec<Option<f64>>; 3],
    followups: Vec<Option<f64>>,
    outside_horizon: u64,
    cut: Option<SimulationCut>,
}

impl Outcome {
    fn new(tasks: usize) -> Self {
        Self {
            drain: Vec::new(),
            tokens: Vec::new(),
            usd: Vec::new(),
            critical_path: Vec::new(),
            critical_path_unfiled: Vec::new(),
            detection_waits: Vec::new(),
            parallelism: Vec::new(),
            waits: Default::default(),
            return_waits: Vec::new(),
            setbacks: [0; 3],
            no_return: 0,
            attempt_limited: 0,
            available: 0,
            drained: 0,
            complete: 0,
            unfinished: 0,
            truncated: 0,
            starts: vec![Vec::new(); tasks],
            ranks: vec![Vec::new(); tasks],
            finished: vec![0; tasks],
            usage: (0..tasks).map(|_| Default::default()).collect(),
            by_complexity: BTreeMap::new(),
            rework: Default::default(),
            arrival_work: Default::default(),
            followups: Vec::new(),
            outside_horizon: 0,
            cut: None,
        }
    }

    fn record(
        &mut self,
        run: &schedule::Run,
        state: &ScheduleState,
        totals: Draw,
        items: &[Item],
        members: &[usize],
    ) {
        self.drain.push(run.drained);
        for (buffer, draw) in [
            (&mut self.rework, run.rework),
            (&mut self.arrival_work, run.arrivals),
        ] {
            for (values, metric) in buffer.iter_mut().zip([draw.hours, draw.tokens, draw.usd]) {
                values.push(metric);
            }
        }
        self.followups.push(run.waits.map(|_| run.followups as f64));
        self.tokens.push(totals.tokens);
        self.usd.push(totals.usd);
        self.critical_path.push(run.critical_path);
        self.critical_path_unfiled.push(run.critical_path_unfiled);
        self.detection_waits.push(run.detection_wait);
        self.parallelism.push(run.parallelism);
        for (slot, values) in self.waits.iter_mut().enumerate() {
            values.push(run.waits.map(|waits| waits[slot]));
        }
        self.return_waits.push(run.return_wait);
        self.truncated += u64::from(run.truncated);
        for index in members.iter().copied() {
            // Spend is missing wherever the scenario's totals are.
            let used = if run.waits.is_some() {
                state.charged[index]
            } else {
                Draw::MISSING
            };
            for (values, metric) in
                self.usage[index]
                    .iter_mut()
                    .zip([used.hours, used.tokens, used.usd])
            {
                values.push(metric);
            }
        }
        if run.waits.is_none() {
            return;
        }
        self.available += 1;
        // Only complete draws sample the horizon: a draw without waits —
        // including one capped by the regression-generation bound — is
        // excluded from the available denominator, so its partial
        // outside-horizon count must not reach the numerator either.
        self.outside_horizon += run.outside_horizon;
        for (total, count) in self.setbacks.iter_mut().zip(run.setbacks) {
            *total += count;
        }
        self.no_return += run.no_return as u64;
        self.attempt_limited += run.attempt_limited;
        self.drained += u64::from(run.drained.is_some());
        self.complete += u64::from(run.unfinished == 0);
        self.unfinished += run.unfinished as u64;
        for index in members
            .iter()
            .copied()
            .filter(|index| items[*index].drain_hold.is_none())
        {
            self.starts[index].push(state.start[index]);
            self.ranks[index].push(state.rank[index]);
            self.finished[index] += u64::from(state.finished[index]);
        }
    }

    fn into_json(
        mut self,
        report: ScenarioReport<'_>,
        items: &[Item],
        resolved: &[Resolved],
        rework: &RegressionRework,
        bases: &[Value],
        bounds: SimulationBounds,
    ) -> Value {
        let ScenarioReport {
            scenario,
            members,
            reasons,
            arrivals_supported,
        } = report;
        // A cut scenario's finished iterations are not a sample of all of
        // them, so nothing below may be computed from them.
        let cut = self.cut;
        let completed = self.drain.len();
        if cut.is_some() {
            self = Self {
                truncated: self.truncated,
                ..Self::new(self.starts.len())
            };
        }
        let included: Vec<usize> = members
            .iter()
            .copied()
            .filter(|index| scenario.included[*index] || items[*index].drain_hold.is_some())
            .collect();
        let full = included.len() == members.len();
        let mut counts: BTreeMap<&str, (u64, BTreeMap<&str, u64>)> = BTreeMap::new();
        for index in &included {
            let entry = counts.entry(items[*index].complexity.as_str()).or_default();
            entry.0 += 1;
            *entry.1.entry(resolved[*index].basis.key()).or_default() += 1;
        }
        let mut by_complexity: Vec<(String, [Vec<Option<f64>>; 3])> =
            std::mem::take(&mut self.by_complexity)
                .into_iter()
                .collect();
        by_complexity.sort_by(|(left, _), (right, _)| {
            orbit_types::task::complexity_bucket_ord(left)
                .cmp(&orbit_types::task::complexity_bucket_ord(right))
        });
        let by_complexity: Vec<Value> = by_complexity
            .into_iter()
            .map(|(complexity, [mut hours, mut tokens, mut usd])| {
                let (tasks, basis) = counts.remove(complexity.as_str()).unwrap_or_default();
                json!({
                    "complexity": complexity,
                    "tasks": tasks,
                    "basis": basis,
                    "work_hours": model::forecast_quantiles(&mut hours),
                    "tokens": model::forecast_quantiles(&mut tokens),
                    "usd": model::forecast_quantiles(&mut usd),
                })
            })
            .collect();
        let drain = model::forecast_quantiles(&mut self.drain);
        let tokens = model::forecast_quantiles(&mut self.tokens);
        let usd = model::forecast_quantiles(&mut self.usd);
        let unknown = json!({ "p50": null, "p90": null });
        let mut waits = serde_json::Map::new();
        waits.insert("basis".into(), json!("summed_task_hours"));
        for (wait, values) in ForecastWait::ALL.iter().zip(self.waits.iter_mut()) {
            waits.insert(wait.key().into(), model::forecast_quantiles(values));
        }
        waits.insert(
            "return".into(),
            model::forecast_quantiles(&mut self.return_waits),
        );
        waits.insert(
            "regression_detection".into(),
            model::forecast_quantiles(&mut self.detection_waits),
        );
        let available = self.available;
        let mean = |count: u64| {
            (available > 0).then(|| (count as f64 / available as f64 * 100.0).round() / 100.0)
        };
        // Probabilities describe the whole scenario, so they are unknown
        // while any task cannot be scheduled.
        let whole = |count: u64| full.then(|| probability(count, available)).flatten();
        let mut predicted: Vec<usize> = members
            .iter()
            .copied()
            .filter(|index| items[*index].in_progress)
            .collect();
        predicted.extend(
            scenario
                .admission
                .dispatch_order()
                .iter()
                .copied()
                .filter(|index| members.contains(index) && !items[*index].in_progress),
        );
        let task_predictions: Vec<Value> = predicted
            .into_iter()
            .map(|index| {
                let item = &items[index];
                let scheduled = scenario.included[index];
                let started = self.starts[index].iter().filter(|at| at.is_some()).count() as u64;
                let [hours, tokens, usd] = &mut self.usage[index];
                json!({
                    "id": item.task_id,
                    "title": item.title,
                    "complexity": item.complexity,
                    "status": if item.in_progress {
                        "in-progress"
                    } else if item.proposed {
                        "proposed"
                    } else if item.blocked {
                        "blocked"
                    } else {
                        "backlog"
                    },
                    "basis": resolved[index].basis.key(),
                    "outcome_basis": resolved[index].outcome_basis.key(),
                    "return_basis": resolved[index].return_basis.key(),
                    "return_support": {
                        "waits": resolved[index].returns.support,
                        "censored": resolved[index].returns.censored,
                        "tail_unsupported": resolved[index].returns.tail_unsupported,
                    },
                    "review_mode": item.review_mode,
                    "review_mode_source": item.review_mode_source,
                    "review_mode_fallback": resolved[index].review_mode_fallback,
                    "cell_samples": resolved[index].cell_samples,
                    "token_samples": resolved[index].token_sample_count(),
                    "cost_samples": resolved[index].cost_sample_count(),
                    "thin_tokens": resolved[index].thin_tokens(),
                    "thin_cost": resolved[index].thin_cost(),
                    "unforecastable": if item.drain_hold.is_some() { None } else { reasons[index] },
                    "drain_hold": item.drain_hold.as_ref().map(model::DrainHold::to_json),
                    "profile_source": scenario
                        .admission
                        .profile_source(index)
                        .map(|source| source.as_str()),
                    "predicted_start_hours": model::forecast_quantiles(&mut self.starts[index]),
                    "predicted_start_rank": model::forecast_quantiles(&mut self.ranks[index]),
                    "started_probability": scheduled
                        .then(|| probability(started, available))
                        .flatten(),
                    "completion_probability": scheduled
                        .then(|| probability(self.finished[index], available))
                        .flatten(),
                    // Every attempt it starts by the horizon, as the
                    // scenario totals charge them: stored for scoring.
                    "work_hours": model::forecast_quantiles(hours),
                    "tokens": model::forecast_quantiles(tokens),
                    "usd": model::forecast_quantiles(usd),
                    // Uncorrected full-script spend, recorded before the
                    // residual correction. Scoring keeps the quantiles above.
                    "base": bases[index].clone(),
                })
            })
            .collect();
        let rework_supported = rework.regression_inputs_supported(&scenario.included);
        let expected = (self.available > 0)
            .then(|| self.followups.iter().flatten().sum::<f64>() / self.available as f64);
        let mut result = json!({
            "tasks": members.len(),
            "drain_tasks": members
                .iter()
                .filter(|index| items[**index].drain_hold.is_none())
                .count(),
            "time_to_drain_hours": if full { drain.clone() } else { unknown.clone() },
            "tokens": if full { tokens.clone() } else { unknown.clone() },
            "usd": if full { usd.clone() } else { unknown },
            "schedulable_subset": (!full).then(|| json!({
                "tasks": included.len(),
                "of": members.len(),
                "time_to_drain_hours": drain,
                "tokens": tokens,
                "usd": usd,
            })),
            "effective_parallelism": model::forecast_quantiles(&mut self.parallelism),
            "critical_path_hours": model::forecast_quantiles(&mut self.critical_path),
            "critical_path_without_filing_hours":
                model::forecast_quantiles(&mut self.critical_path_unfiled),
            "wait_hours": waits,
            "completion_probability": whole(self.complete),
            "drain_probability": whole(self.drained),
            "not_expected_to_drain": full.then(|| mean(self.unfinished)).flatten(),
            // Means per simulated drain, over the scheduled tasks.
            // `attempt_limited` is how many tasks started their 25th
            // attempt, not how many pre-generated scripts hold 25 steps.
            "outcomes": {
                "blocked_attempts": mean(self.setbacks[0]),
                "failed_attempts": mean(self.setbacks[1]),
                "abandoned_attempts": mean(self.setbacks[2]),
                "no_return": mean(self.no_return),
                "attempt_limited": mean(self.attempt_limited),
                "max_attempts": MAX_ATTEMPTS,
            },
            "horizon_hours": HORIZON_HOURS,
            "simulation_truncated": self.truncated,
            "by_complexity": by_complexity,
            "task_predictions": task_predictions,
            "regression_rework": {
                "available": rework_supported,
                "generation_limit": 1,
                "expected_followups": if rework_supported { expected } else { None },
                "followups": model::forecast_quantiles(&mut self.followups),
                "work_hours": model::forecast_quantiles(&mut self.rework[0]),
                "tokens": model::forecast_quantiles(&mut self.rework[1]),
                "usd": model::forecast_quantiles(&mut self.rework[2]),
                "detection_outside_horizon": mean(self.outside_horizon),
                "support": rework.regression_history_report(),
                // Gaps that remain in the sampled pools of reported totals.
                "bounded_gap": if rework_supported {
                    rework.member_bounded_gap(
                        &members
                            .iter()
                            .copied()
                            .filter(|index| scenario.included[*index])
                            .collect::<Vec<_>>()
                    )
                } else {
                    Value::Null
                },
            },
            "arrival_work": {
                "work_hours": model::forecast_quantiles(&mut self.arrival_work[0]),
                "tokens": model::forecast_quantiles(&mut self.arrival_work[1]),
                "usd": model::forecast_quantiles(&mut self.arrival_work[2]),
            },
        });
        if !rework_supported || !arrivals_supported || cut.is_some() {
            // Filing lag is a regression figure, so it is withheld with the
            // others: absent evidence is unknown, not a measured zero.
            result["wait_hours"]["regression_detection"] = json!({"p50": null, "p90": null});
            if cut.is_none() {
                let mut baseline = result.clone();
                if let Some(object) = baseline.as_object_mut() {
                    object.remove("regression_rework");
                    object.remove("task_predictions");
                }
                result["pre_regression_baseline"] = baseline;
            }
            result["unavailable"] = json!({
                "risk_unestimated": members
                    .iter()
                    .any(|index| scenario.included[*index]
                        && rework.probabilities[*index].is_none()),
                "regression_history_missing": members
                    .iter()
                    .any(|index| scenario.included[*index]
                        && !rework.history_supported(*index)),
                "regression_history_gaps": rework.member_gaps(
                    &members
                        .iter()
                        .copied()
                        .filter(|index| scenario.included[*index])
                        .collect::<Vec<_>>()
                ),
                "arrival_conflict_unknown": !arrivals_supported,
            });
            for metric in ["time_to_drain_hours", "tokens", "usd"] {
                result[metric] = json!({"p50": null, "p90": null});
            }
            for metric in [
                "drain_probability",
                "completion_probability",
                "not_expected_to_drain",
            ] {
                result[metric] = Value::Null;
            }
            result["regression_rework"]["detection_outside_horizon"] = Value::Null;
            for metric in ["followups", "work_hours", "tokens", "usd"] {
                result["regression_rework"][metric] = json!({"p50": null, "p90": null});
            }
            // Subset quantiles were drawn with no regression bundles. The
            // baseline cloned above keeps them, except when the run was cut
            // and no baseline is retained. The adjusted scenario must not
            // present that draw as follow-up-inclusive.
            if !rework_supported
                && let Some(subset) = result
                    .get_mut("schedulable_subset")
                    .filter(|value| value.is_object())
            {
                for metric in ["time_to_drain_hours", "tokens", "usd"] {
                    subset[metric] = json!({"p50": null, "p90": null});
                }
            }
        }
        if let Some(cut) = cut {
            result["unavailable"]["simulation_cut"] = json!(true);
            result["simulation_cut"] = json!({
                "reason": cut.key(),
                "iterations": ITERATIONS,
                "iterations_completed": completed,
                "generated_limit": bounds.max_generated,
                "compute_budget_seconds": bounds.compute_budget.as_secs(),
            });
        }
        result
    }
}

/// The forecast for `items` (backlog, then `if_approved` with proposed).
pub(super) struct Forecast {
    pub(super) backlog: Value,
    pub(super) if_approved: Option<Value>,
}

/// The wall-time budget of a scenario with arrivals: [`ARRIVALS_COMPUTE_BUDGET`]
/// unless a test fixture substituted another through [`COMPUTE_BUDGET_ENV`].
pub(super) fn arrivals_compute_budget(override_value: Option<Duration>) -> Duration {
    if cfg!(feature = "test-support") {
        return override_value.unwrap_or(ARRIVALS_COMPUTE_BUDGET);
    }
    ARRIVALS_COMPUTE_BUDGET
}

fn probability(count: u64, of: u64) -> Option<f64> {
    (of > 0).then(|| (count as f64 / of as f64 * 1000.0).round() / 1000.0)
}

/// Simulate [`ITERATIONS`] drains of `items` on `slots`, each admitted as
/// the drain would admit it under `admission`, whose task `i` is
/// `items[i]`. Proposed items count only toward `if_approved`; tasks
/// `plan` cannot schedule are left out of each scenario's simulation. With
/// arrivals, a scenario that passes `deadline` or a generation or event bound
/// stops and reports the cut instead of its totals.
pub(super) fn simulate_backlog_forecast(
    inputs: SimulationInputs<'_>,
    admission: &ForecastAdmission,
    plan: &DependencyPlan,
    slots: usize,
    arrivals: Option<&BTreeMap<&'static str, f64>>,
    bounds: SimulationBounds,
) -> Forecast {
    let SimulationInputs {
        items,
        resolved,
        history,
        episodes,
        rework,
        correction,
    } = inputs;
    let frozen = admission;
    let initial_admission =
        frozen.with_forecast_generated_nodes(&(0..items.len()).collect::<Vec<_>>(), items.len());
    let admission = &initial_admission;
    let mut rng = SplitMix64::seeded(FORECAST_SEED);
    let has_proposed = items.iter().any(|item| item.proposed);
    let in_progress: Vec<bool> = items.iter().map(|item| item.in_progress).collect();
    let age_hours: Vec<f64> = items.iter().map(|item| item.age_hours).collect();
    let members = |include_proposed: bool| -> Vec<usize> {
        (0..items.len())
            .filter(|index| include_proposed || !items[*index].proposed)
            .collect()
    };
    let scenario = |include_proposed: bool, reasons: &[Option<&'static str>]| {
        let included = (0..items.len())
            .map(|index| (include_proposed || !items[index].proposed) && reasons[index].is_none())
            .collect();
        Scenario::new(
            admission,
            &plan.edges,
            included,
            &in_progress,
            &age_hours,
            slots,
        )
    };
    let backlog_scenario = scenario(false, &plan.backlog);
    let approved_scenario = has_proposed.then(|| scenario(true, &plan.approved));
    // Spending includes held work; scheduling never does. Freeze both
    // scenario populations once rather than rebuilding them every iteration.
    let spending_members = [false, true].map(|proposed| {
        let scenario = if proposed {
            approved_scenario.as_ref().unwrap_or(&backlog_scenario)
        } else {
            &backlog_scenario
        };
        members(proposed)
            .into_iter()
            .filter(|index| scenario.included[*index] || items[*index].drain_hold.is_some())
            .collect::<Vec<_>>()
    });
    let mut outcomes = [Outcome::new(items.len()), Outcome::new(items.len())];
    let mut state = ScheduleState::new(admission);
    let mut hours = vec![None; items.len()];
    let mut scripts: Vec<Script> = (0..items.len()).map(|_| Script::default()).collect();
    let mut base_usage: Vec<[Vec<Option<f64>>; 3]> =
        (0..items.len()).map(|_| Default::default()).collect();
    let arrival_pools = rework::forecast_arrival_pools(rework);
    let arrivals_active = arrivals
        .is_some_and(|rates| rates.values().sum::<f64>() > 0.0 && !rework.donors.is_empty());
    let deadline = arrivals_active.then_some(bounds.deadline);
    let max_generated = bounds.max_generated;
    let expired = || deadline.is_some_and(|deadline| Instant::now() >= deadline);
    // Give each task a replayable stream. This makes its correction
    // anchors exact for the sampled scripts without retaining every script.
    let mut item_seeds = SplitMix64::seeded(FORECAST_SEED.wrapping_add(1));
    let draw_script = |index, rng: &mut SplitMix64, script: &mut Script| {
        let delivery = model::draw_forecast_delivery(rng, &resolved[index], history);
        model::draw_forecast_attempts(
            rng,
            &items[index],
            &resolved[index],
            episodes,
            delivery,
            script,
        );
        delivery.hours
    };
    let mut item_draws: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let seed = item_seeds.next_u64();
            let adjustment = if expired() {
                Default::default()
            } else {
                correction.prepare_script_correction(&item.complexity, seed, |rng, script| {
                    draw_script(index, rng, script);
                })
            };
            (SplitMix64::seeded(seed), adjustment)
        })
        .collect();
    for _ in 0..ITERATIONS {
        if expired() {
            for outcome in &mut outcomes {
                outcome.cut.get_or_insert(SimulationCut::ComputeBudget);
            }
        }
        if outcomes[0].cut.is_some() && (approved_scenario.is_none() || outcomes[1].cut.is_some()) {
            break;
        }
        // Both scenarios replay the same attempts.
        for (index, (rng, adjustment)) in item_draws.iter_mut().enumerate() {
            let script = &mut scripts[index];
            hours[index] = draw_script(index, rng, script);
            let base = correction::script_spend(script);
            base_usage[index][0].push(base.hours);
            base_usage[index][1].push(base.tokens);
            base_usage[index][2].push(base.usd);
            correction::apply_script_correction(adjustment, script);
        }
        let scenarios = [Some(&backlog_scenario), approved_scenario.as_ref()];
        'scenarios: for (scenario_index, (scenario, outcome)) in
            scenarios.into_iter().zip(outcomes.iter_mut()).enumerate()
        {
            let Some(scenario) = scenario else {
                continue;
            };
            if outcome.cut.is_some() {
                continue;
            }
            let supported = rework.regression_inputs_supported(&scenario.included);
            let (mut generated, truncated) = if supported {
                rework::draw_regression_bundles(
                    rework,
                    items,
                    &scenario.included,
                    episodes,
                    &mut rng,
                    correction,
                    GenerationLimit {
                        deadline,
                        max_generated,
                    },
                )
            } else {
                (Vec::new(), false)
            };
            let mut stream = arrivals.and_then(|rates| {
                ForecastArrivalStream::start(rework, items.len(), rates, &arrival_pools, &mut rng)
            });
            if truncated && stream.is_some() {
                outcome.cut = Some(SimulationCut::GeneratedLimit);
                outcome.truncated += 1;
                continue;
            }
            let mut batch = FIRST_ARRIVAL_BATCH;
            let (mut run, mut totals, mut expanded_state) = loop {
                if expired() {
                    outcome.cut = Some(SimulationCut::ComputeBudget);
                    continue 'scenarios;
                }
                if let Some(stream) = &mut stream {
                    stream.extend_forecast_arrivals(
                        (generated.len() + batch).min(max_generated),
                        episodes,
                        &mut rng,
                        correction,
                        &mut generated,
                        deadline,
                    );
                    if expired() {
                        outcome.cut = Some(SimulationCut::ComputeBudget);
                        continue 'scenarios;
                    }
                }
                let templates: Vec<usize> = (0..items.len())
                    .chain(generated.iter().map(|node| node.template))
                    .collect();
                let expanded = (!generated.is_empty())
                    .then(|| frozen.with_forecast_generated_nodes(&templates, items.len()));
                let mut edges = plan.edges.clone();
                edges.extend(
                    generated
                        .iter()
                        .map(|node| node.origin.into_iter().collect::<Vec<_>>()),
                );
                let mut included = scenario.included.clone();
                included.extend(
                    generated
                        .iter()
                        .map(|node| node.origin.is_none_or(|origin| scenario.included[origin])),
                );
                let mut running = in_progress.clone();
                running.resize(templates.len(), false);
                let mut ages = age_hours.clone();
                ages.resize(templates.len(), 0.0);
                let mut expanded_scenario = Scenario::new(
                    expanded.as_ref().unwrap_or(admission),
                    &edges,
                    included,
                    &running,
                    &ages,
                    slots,
                );
                expanded_scenario.initial = items.len();
                expanded_scenario.generated = &generated;
                expanded_scenario.known_until = stream
                    .as_ref()
                    .map_or(f64::INFINITY, ForecastArrivalStream::known_until);
                expanded_scenario.deadline = deadline;
                let mut expanded_state = expanded.as_ref().map(ScheduleState::new);
                let attempt_state = expanded_state.as_mut().unwrap_or(&mut state);
                let mut scripts_all = scripts.clone();
                scripts_all.extend(generated.iter().map(|node| node.script.clone()));
                let mut hours_all = hours.clone();
                hours_all.extend(generated.iter().map(|node| Some(node.hours)));
                let mut totals = Draw::ZERO;
                let run = schedule::simulate_drain(
                    &expanded_scenario,
                    &hours_all,
                    &scripts_all,
                    &mut totals,
                    attempt_state,
                );
                if run.stop == Some(DrainStop::ArrivalsOutrun) && generated.len() < max_generated {
                    batch *= ARRIVAL_BATCH_GROWTH;
                    continue;
                }
                break (run, totals, expanded_state);
            };
            let cut = match run.stop {
                Some(DrainStop::ArrivalsOutrun) => Some(SimulationCut::GeneratedLimit),
                Some(DrainStop::Deadline) => Some(SimulationCut::ComputeBudget),
                None if run.truncated && stream.is_some() => Some(SimulationCut::EventLimit),
                None => None,
            };
            if let Some(cut) = cut {
                outcome.cut = Some(cut);
                if !matches!(cut, SimulationCut::ComputeBudget) {
                    outcome.truncated += 1;
                }
                continue;
            }
            let state = expanded_state.as_mut().unwrap_or(&mut state);
            if truncated {
                run.truncated = true;
                run.waits = None;
                run.drained = None;
                run.outside_horizon = 0;
                // The capped bundle set is partial, so every schedule sample
                // it shaped is withheld, as the scheduler withholds its own
                // truncated runs.
                run.critical_path = None;
                run.critical_path_unfiled = None;
                run.detection_wait = None;
                run.parallelism = None;
                run.return_wait = None;
                run.rework = Draw::MISSING;
                run.arrivals = Draw::MISSING;
            }
            // Held tasks retain standalone full-script estimates, without
            // occupying drain slots or extending its completion time.
            let scenario_members = &spending_members[scenario_index];
            for index in scenario_members {
                if items[*index].drain_hold.is_some() {
                    state.charged[*index] = correction::script_spend(&scripts[*index]);
                    totals.add(&state.charged[*index]);
                }
            }
            // Spend is what the attempts started by the horizon used, plus
            // the separately estimated held work.
            let mut complexity: BTreeMap<&str, Draw> = BTreeMap::new();
            for index in scenario_members.iter().copied() {
                let cell = complexity
                    .entry(items[index].complexity.as_str())
                    .or_insert(Draw::ZERO);
                if run.waits.is_some() {
                    cell.add(&state.charged[index]);
                } else {
                    *cell = Draw::MISSING;
                }
            }
            if run.waits.is_none() {
                totals = Draw::MISSING;
            }
            outcome.record(&run, state, totals, items, scenario_members);
            for (key, cell) in complexity {
                let entry = outcome.by_complexity.entry(key.to_string()).or_default();
                entry[0].push(cell.hours);
                entry[1].push(cell.tokens);
                entry[2].push(cell.usd);
            }
        }
    }
    let bases: Vec<Value> = base_usage
        .iter_mut()
        .map(|metrics| {
            json!({
                "work_hours": model::forecast_quantiles(&mut metrics[0]),
                "tokens": model::forecast_quantiles(&mut metrics[1]),
                "usd": model::forecast_quantiles(&mut metrics[2]),
            })
        })
        .collect();
    let [backlog_outcome, approved_outcome] = outcomes;
    let backlog = backlog_outcome.into_json(
        ScenarioReport {
            scenario: &backlog_scenario,
            members: &members(false),
            reasons: &plan.backlog,
            arrivals_supported: arrivals.is_none_or(|rates| {
                rates.values().sum::<f64>() <= 0.0 || !rework.donors.is_empty()
            }),
        },
        items,
        resolved,
        rework,
        &bases,
        bounds,
    );
    let if_approved = approved_scenario.as_ref().map(|scenario| {
        approved_outcome.into_json(
            ScenarioReport {
                scenario,
                members: &members(true),
                reasons: &plan.approved,
                arrivals_supported: arrivals.is_none_or(|rates| {
                    rates.values().sum::<f64>() <= 0.0 || !rework.donors.is_empty()
                }),
            },
            items,
            resolved,
            rework,
            &bases,
            bounds,
        )
    });
    Forecast {
        backlog,
        if_approved,
    }
}
