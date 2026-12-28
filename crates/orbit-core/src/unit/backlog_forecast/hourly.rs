//! The owner clock's hourly forecast: the scheduler pass decides whether a
//! workspace is due and submits one detached run; the run computes and stores
//! the forecast, so a pass never does.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_engine::DispatchError;
use orbit_store::contract::JobRunQuery;
use orbit_types::workflow::JobRunTrigger;
use serde_json::{Value, json};

use super::persistence::STORE_INTERVAL_MINUTES;
use super::runtime::{has_open_work, hourly_slot_unfilled, record_scheduled_backlog_forecast};
use crate::app::run::{
    ROUTINE_DISPATCH_ORBIT_DIR_FIELD, job_live_on_host, submit_pipeline_run_with_trigger,
};
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::runtime::Run;

/// The one-step job that computes and stores one workspace's forecast.
pub(super) const BACKLOG_FORECAST_JOB: &str = "backlog_forecast_pipeline";

/// Trigger recorded on each forecast run the pass submits.
const TRIGGER_NAME: &str = "backlog-forecast";

const TRIGGER_CONSUMER: &str = "clock-sweep";

/// Submit this workspace's forecast run when it is due and no forecast run is
/// live on the host, returning its run id. A workspace is due when it has open
/// work and, in the hour before `now`, neither stored a forecast nor submitted
/// a run: the run history is what retries a failing forecast hourly.
///
/// The caller stops asking once a call submits, so one pass starts at most one.
pub(crate) fn submit_due_backlog_forecast(
    rt: &Run,
    now: DateTime<Utc>,
) -> Result<Option<String>, OrbitError> {
    if !hourly_slot_unfilled(rt, now)?
        || submitted_since(rt, now - Duration::minutes(STORE_INTERVAL_MINUTES))?
        || job_live_on_host(rt.stored(), BACKLOG_FORECAST_JOB)?
        || !has_open_work(rt)?
    {
        return Ok(None);
    }
    let mut input = json!({});
    input[ROUTINE_DISPATCH_ORBIT_DIR_FIELD] = json!(rt.base().shared_root().to_string_lossy());
    let invoked = submit_pipeline_run_with_trigger(
        rt,
        BACKLOG_FORECAST_JOB,
        input,
        None,
        Some(SYSTEM_ACTOR_LABEL),
        JobRunTrigger::state_routine(TRIGGER_NAME, TRIGGER_CONSUMER),
    )?;
    Ok(Some(invoked.run_id))
}

/// Whether this workspace has a forecast run created at or after `since`,
/// whatever became of it.
fn submitted_since(rt: &Run, since: DateTime<Utc>) -> Result<bool, OrbitError> {
    Ok(!rt
        .stored()
        .stores()
        .jobs()
        .list_job_runs_filtered(&JobRunQuery {
            job_id: Some(BACKLOG_FORECAST_JOB.to_string()),
            created_since: Some(since),
            limit: Some(1),
            include_steps: false,
            ..JobRunQuery::default()
        })?
        .is_empty())
}

/// `record_backlog_forecast`: the only step of [`BACKLOG_FORECAST_JOB`].
pub(crate) fn record_backlog_forecast_step(rt: &Run, action: &str) -> Result<Value, DispatchError> {
    let recorded = record_scheduled_backlog_forecast(rt, Utc::now())
        .map_err(|error| DispatchError::action_failed(action, error.to_string()))?;
    Ok(json!({ "recorded": recorded }))
}

/// The step's work at `now` rather than the wall clock, for a test that drives
/// the scheduler pass and then stands in for the run's worker. `true` when it
/// stored a forecast.
#[cfg(feature = "test-support")]
pub fn record_backlog_forecast_step_at(rt: &Run, now: DateTime<Utc>) -> Result<bool, OrbitError> {
    record_scheduled_backlog_forecast(rt, now)
}
