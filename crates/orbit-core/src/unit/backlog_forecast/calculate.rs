use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use serde_json::{Value, json};

use super::correction::CorrectionInputs;
use super::options::Options;
use super::{assembly, cohorts, correction, history, persistence, projection, rework, simulation};
use crate::runtime::Run;

pub(super) fn calculate_backlog_forecast(
    runtime: &Run,
    options: &Options,
    now: DateTime<Utc>,
) -> Result<Value, OrbitError> {
    let preparation_started = std::time::Instant::now();
    let mut loaded = history::load_forecast_history(runtime, options, now)?;
    let cohorts = cohorts::prepare_forecast_cohorts(runtime, &loaded, now)?;
    let prepared =
        assembly::assemble_forecast_simulation(runtime, options, &loaded, &cohorts, now)?;
    let preparation_ms = preparation_started.elapsed().as_secs_f64() * 1000.0;
    let correction = correction::fit_correction(&CorrectionInputs {
        stored: &loaded.stored,
        tasks: &loaded.tasks,
        done_at: &loaded.done_at,
        runs: &cohorts.runs,
        episodes: &loaded.task_episodes,
        items: &prepared.items,
        now,
    });
    let settings = runtime.base().environment();
    let compute_budget = simulation::arrivals_compute_budget(settings.forecast_compute_budget);
    let bounds = simulation::SimulationBounds {
        max_generated: rework::max_generated(settings.forecast_max_generated),
        compute_budget,
        deadline: preparation_started + compute_budget,
    };
    let simulation_started = std::time::Instant::now();
    let mut forecast = simulation::simulate_backlog_forecast(
        simulation::SimulationInputs {
            items: &prepared.items,
            resolved: &prepared.resolved,
            history: &cohorts.history,
            episodes: &cohorts.episodes,
            rework: &prepared.rework,
            correction: &correction,
        },
        &prepared.admission,
        &prepared.plan,
        prepared.slots,
        options.arrivals.then_some(&prepared.arrival_rates),
        bounds,
    );
    let simulation_ms = simulation_started.elapsed().as_secs_f64() * 1000.0;
    let items = &prepared.items;
    let rework = &prepared.rework;
    for scenario in std::iter::once(&mut forecast.backlog).chain(forecast.if_approved.iter_mut()) {
        if let Some(predictions) = scenario["task_predictions"].as_array_mut() {
            for prediction in predictions {
                if let Some(index) = items
                    .iter()
                    .position(|item| prediction["id"] == item.task_id)
                {
                    prediction["riskiness"] = rework.risks[index].clone();
                    prediction["regression_probability"] = json!(rework.probabilities[index]);
                    prediction["regression_probability_basis"] = json!(rework.prior_basis[index]);
                    prediction["regression_bundle_samples"] = json!(rework.pools[index].len());
                    prediction["regression_bundle_basis"] = json!(rework.pool_basis[index]);
                    prediction["regression_history_gaps"] = json!(rework.pool_gaps[index].len());
                }
            }
        }
    }
    let stored = std::mem::take(&mut loaded.stored);
    let context = projection::ForecastProjection {
        runtime: runtime.host(),
        options,
        loaded: &loaded,
        cohorts: &cohorts,
        prepared: &prepared,
        forecast: &forecast,
        correction: &correction,
        now,
    };
    let inputs = projection::forecast_inputs(&context);
    persistence::persist_forecast(&context, inputs, stored, preparation_ms, simulation_ms)
}
