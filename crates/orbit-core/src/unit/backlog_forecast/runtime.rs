use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::StoredBacklogForecast;
use orbit_types::task::TaskStatus;
use serde_json::Value;

use super::options;
use super::options::BacklogForecastHistory;
use super::persistence::STORE_INTERVAL_MINUTES;
use crate::OrbitRuntime;
use crate::app::task;
use crate::runtime::Stored;

/// Forecast this workspace's backlog and score earlier stored forecasts.
///
/// Defaults use 30 days of history, reaching back to at least the newest
/// 50 completions, the live drain ceiling and no arrivals. Canonical
/// reads may record a snapshot when the hourly slot is free. Lookbacks
/// outside 7–180 days, history counts outside 1–5000, both together,
/// concurrency outside 1–64 and arrivals other than `on` or `off` are
/// invalid inputs.
#[cfg(feature = "test-support")]
pub fn backlog_forecast(
    rt: &OrbitRuntime,
    history: BacklogForecastHistory,
    concurrency: Option<u32>,
    arrivals: Option<&str>,
) -> Result<Value, OrbitError> {
    let options = options::parse_options(history, concurrency, arrivals)?;
    super::calculate::calculate_backlog_forecast(rt, &options, Utc::now())
}

/// Forecast this workspace's backlog, or serve its newest stored snapshot.
///
/// `history` either takes the completions of the last `lookback_days`
/// (7–180, default 30), reaching back to at least the newest 50, or the
/// newest `history_tasks` (1–5000) whatever their age; giving both is
/// invalid input. `concurrency` (1–64) defaults to the drain concurrency
/// ceiling, and `arrivals` is `on` or `off` (default `off`). Any other
/// arrivals value, or a limit outside its range, is invalid input.
///
/// The canonical query has the default lookback and no `history_tasks`,
/// `concurrency` or arrivals; only the canonical forecast is stored. For it,
/// when `refresh` is false and the newest stored forecast is complete (it
/// carries its snapshot), from the current model and less than two store
/// intervals (120 minutes) old, that snapshot is served with
/// `served_from: "stored"`, and its calibration is the one scored at store
/// time. Otherwise the forecast is computed live. A live canonical read
/// stores its forecast only when no stored forecast is newer than one store
/// interval (60 minutes).
pub fn serve_backlog_forecast(
    rt: &OrbitRuntime,
    history: BacklogForecastHistory,
    concurrency: Option<u32>,
    arrivals: Option<&str>,
    refresh: bool,
) -> Result<Value, OrbitError> {
    let options = options::parse_options(history, concurrency, arrivals)?;
    let now = Utc::now();
    if options.canonical()
        && !refresh
        && let Some(response) = super::persistence::stored_forecast_response(rt.stored(), now)?
    {
        return Ok(response);
    }
    super::calculate::calculate_backlog_forecast(rt, &options, now)
}

/// Fill the canonical hourly slot on the owner clock, without requiring
/// an endpoint read. The transaction remains the authority if a read races
/// this early check. Recent slots skip history reads and simulation.
pub(crate) fn record_scheduled_backlog_forecast(
    rt: &OrbitRuntime,
    now: DateTime<Utc>,
) -> Result<(), OrbitError> {
    if rt.stored().task().writer().is_err() {
        return Ok(());
    }
    if backlog_forecasts(rt.stored(), 1)?
        .first()
        .is_some_and(|latest| latest.forecast_at > now - Duration::minutes(STORE_INTERVAL_MINUTES))
    {
        return Ok(());
    }
    // The canonical store keeps every non-proposed forecast item, so the
    // scheduled admission must match that base cohort: proposed-only
    // work stores nothing and stays skipped here, as before.
    if !task::list_task_metadata(rt.stored())?.iter().any(|task| {
        matches!(
            task.status,
            TaskStatus::Backlog | TaskStatus::InProgress | TaskStatus::Blocked
        )
    }) {
        return Ok(());
    }
    let options = options::parse_options(BacklogForecastHistory::default(), None, None)?;
    super::calculate::calculate_backlog_forecast(rt, &options, now)?;
    Ok(())
}

/// Store `forecast` for this workspace unless one newer than
/// `forecast.forecast_at - min_interval` is already stored. `true` when
/// this call wrote it. The workspace id on `forecast` is replaced by this
/// runtime's.
pub fn record_backlog_forecast(
    rt: &Stored,
    mut forecast: StoredBacklogForecast,
    min_interval: Duration,
) -> Result<bool, OrbitError> {
    forecast.workspace_id = rt.base().workspace_id()?;
    // The check and the insert share one immediate transaction, so two
    // concurrent readers cannot both store a forecast for the same hour.
    rt.sqlite_store()?.write(|tx| {
        let repo = tx.backlog_forecast();
        if repo.has_after(&forecast.workspace_id, forecast.forecast_at - min_interval)? {
            return Ok(false);
        }
        repo.put(&forecast)
    })
}

/// This workspace's newest `limit` stored forecasts, newest first.
pub fn backlog_forecasts(
    rt: &Stored,
    limit: usize,
) -> Result<Vec<StoredBacklogForecast>, OrbitError> {
    rt.sqlite_store()?
        .read()?
        .backlog_forecast()
        .list(&rt.base().workspace_id()?, limit)
}
