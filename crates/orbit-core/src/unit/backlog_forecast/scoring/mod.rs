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
//! Each forecast row also carries its `residual`: for `hours`, `tokens` and
//! `usd`, the median of `ln(actual / p50)` over the tasks whose first
//! not-started forecast for that model version is this snapshot (matching
//! `task_level` and excluding `in_progress` and repeated snapshots), and,
//! when the forecast is scored whole, the same log ratio of its time to
//! drain. Log ratios are signed around zero and comparable across task
//! sizes; a value is absent where the actual or the p50 is not positive.
//!
//! Task-level hit rates count each task once per model version
//! [ORB-21949]: its first stored forecast of that version taken while it
//! had not started ([`TASK_POPULATION`]), among the forecasts that score it.
//! A forecast taken after work started predicts only the rest, and every
//! hourly snapshot of a task would otherwise count as another task. The
//! residual correction trains on the same population. `task_level` holds
//! the version's rates, `task_level_by_complexity` the same rates per
//! complexity bucket, and each forecast row's per-task `residual` series
//! reads the same deduplicated population so the snapshot trend agrees with
//! `task_level` instead of double-counting waiting or in-progress tasks.
//!
//! A series is scored by each quantile it has. A p90 beyond the horizon is
//! stored as absent: the p50 is still scored, and the sample is counted in
//! `without_p90` and left out of the p90 rate. Settlement does not change:
//! no whole or subset result is reported before its cutoff, because a drain
//! inside the p50 can still be undone by a regression fix filed later, and
//! reporting the certain misses alone would bias the rate.
//!
//! Hits are kept per model version: a version's quantiles mean something
//! different from another's, so the top-level hit rates describe the
//! current version alone and `by_model_version` holds every version's own.

mod accumulator;
mod evaluate;

pub(super) use evaluate::{attempt_work_hours, score_backlog_forecasts};

/// The forecasts task-level calibration and the residual correction read:
/// per task, the first stored forecast taken while it had not started.
pub(super) const TASK_POPULATION: &str = "first_not_started_forecast_per_task";

/// The first model version whose stored task forecast covers every
/// simulated attempt, under `work_hours` rather than `hours`.
pub(super) const ATTEMPT_USAGE_VERSION: u32 = 10;
