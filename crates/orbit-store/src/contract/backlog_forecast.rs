//! Stored backlog forecasts: the Analytics › Forecast panel writes at most
//! one per workspace per hour and scores the stored ones against what their
//! tasks did.

use chrono::{DateTime, Utc};

/// The first model version in the mature cohort. From this version on,
/// whole-forecast totals score only once the forecast is 90 days old, and
/// calibration reads, and retention keeps, each version's newest such rows.
/// Earlier versions sit outside the cohort: they score whole-forecast totals
/// as soon as their tasks settle, with no 90-day wait.
pub const MATURE_MIN_MODEL_VERSION: u32 = 9;

/// One stored forecast. The JSON documents are owned by the forecast model,
/// which versions them with `model_version`; the store keeps them opaque.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBacklogForecast {
    pub workspace_id: String,
    pub forecast_at: DateTime<Utc>,
    pub model_version: u32,
    /// The inputs summary: lookback, concurrency and its source, sample counts.
    pub inputs_json: String,
    /// The quantiles the forecast reported.
    pub result_json: String,
    /// The tasks the forecast covered, each with what it was forecast as.
    pub tasks_json: String,
}

/// What backlog forecast retention keeps whatever its age. Rows past the age
/// cutoff go only when they are outside both protections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BacklogForecastKeep {
    /// The newest rows of each workspace, so a long idle stretch never
    /// empties what scoring reads.
    pub newest: usize,
    /// The newest rows of each workspace and model version at or after
    /// [`MATURE_MIN_MODEL_VERSION`] that are at least as old as the cutoff:
    /// the mature cohorts live calibration reads per model version.
    pub mature_per_version: usize,
}
