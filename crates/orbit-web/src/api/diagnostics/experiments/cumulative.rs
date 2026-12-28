//! The primary metric's cumulative per-arm series: at the end of each bucket
//! of the shared trend ladder, every arm's mean (a rate for a 0/1 metric)
//! over the settled tasks assigned by then. A per-line primary is a ratio
//! of sums: the accumulated numerators over the accumulated reviewable
//! lines, never a mean of per-task ratios. The window opens when the
//! experiment started, or at its first assignment, and closes at the last
//! primary observation or terminal event for ended experiments, or now while
//! the experiment remains active.

use chrono::{DateTime, Utc};
use orbit_core::app::experiment::ExperimentReadout;
use serde_json::{Value, json};

use crate::api::diagnostics::metrics::DiagnosticsRange;
use crate::api::diagnostics::trend::TrendWindow;

pub(super) fn primary_cumulative(readout: &ExperimentReadout) -> Value {
    let observations = &readout.primary_observations;
    let started = readout
        .experiment
        .started_at
        .as_deref()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.with_timezone(&Utc));
    let first = observations
        .first()
        .map(|observation| observation.assigned_at);
    let earliest = match (started, first) {
        (Some(started), Some(first)) => Some(started.min(first)),
        (started, first) => started.or(first),
    };
    let latest_observation = observations
        .iter()
        .map(|observation| observation.assigned_at)
        .max();
    let terminal_at = readout
        .experiment
        .terminal_at
        .as_deref()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.with_timezone(&Utc));
    let until = if matches!(
        readout.experiment.status.as_str(),
        "concluded" | "abandoned"
    ) {
        match (terminal_at, latest_observation) {
            (Some(terminal), Some(observation)) => terminal.max(observation),
            (Some(terminal), None) => terminal,
            (None, Some(observation)) => observation,
            (None, None) => Utc::now(),
        }
    } else {
        Utc::now()
    };
    let range = DiagnosticsRange {
        key: "all".to_string(),
        since: None,
        until,
    };
    let window = TrendWindow::new(&range, earliest);
    let buckets = window.bucket_count();
    let arms: Vec<Value> = readout
        .arms
        .iter()
        .map(|arm| {
            // Per bucket: (task count, value/numerator sum, line sum).
            let mut sums = vec![(0usize, 0.0f64, 0u64); buckets];
            for observation in observations.iter().filter(|o| o.arm == arm.name) {
                // An assignment before the window (clock skew) counts from
                // the first bucket.
                let index = window.bucket_of(observation.assigned_at).unwrap_or(
                    if observation.assigned_at < window.start {
                        0
                    } else {
                        buckets - 1
                    },
                );
                sums[index].0 += 1;
                sums[index].1 += observation.value;
                sums[index].2 += observation.lines.unwrap_or(0);
            }
            let (mut n, mut total, mut lines) = (0usize, 0.0f64, 0u64);
            let points: Vec<Value> = sums
                .iter()
                .enumerate()
                .map(|(index, (count, sum, bucket_lines))| {
                    n += count;
                    total += sum;
                    lines += bucket_lines;
                    json!({
                        "start": window.bucket_start(index).to_rfc3339(),
                        "n": n,
                        // A per-line arm accumulates lines, so its value is
                        // the ratio of sums; other primaries have no lines
                        // and keep the cumulative mean (rate for 0/1).
                        "value": if lines > 0 {
                            Some(total / lines as f64)
                        } else {
                            (n > 0).then(|| total / n as f64)
                        },
                    })
                })
                .collect();
            json!({ "arm": arm.name, "control": arm.control, "points": points })
        })
        .collect();
    json!({
        "metric": readout.experiment.primary_metric,
        "window": window.to_json(),
        "arms": arms,
    })
}
