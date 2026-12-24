//! When scheduler passes started, whether or not they got any further.
//!
//! The pass history in the scheduler store holds what a pass saw, so it has
//! nothing for one that failed before looking. This log is written first, in a
//! file of its own, so a pass that cannot even open the store is still one that
//! started.

use chrono::{DateTime, Duration, Utc};
use orbit_common::fs::io::atomic_write_text;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

/// Log file name under the global state directory.
const PASS_STARTS_FILE: &str = "routine-pass-starts.json";

/// How long a span is kept after its last start: as long as the pass history.
const PASS_STARTS_DAYS: i64 = 90;

/// Passes that started, none further apart than the natural-slot grace.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct StartSpan {
    first_at: DateTime<Utc>,
    last_at: DateTime<Utc>,
}

/// Starts of this host's scheduler passes, as spans in the order recorded.
#[derive(Debug, Clone, Default)]
pub struct PassStartLog(Vec<StartSpan>);

impl PassStartLog {
    /// The log under `state_dir`. A log that cannot be read says nothing about
    /// any instant, so every one of them counts as possibly having a start.
    #[must_use]
    pub fn load(state_dir: &Path) -> Self {
        Self::read(state_dir).unwrap_or_else(|error| Self::unreadable(state_dir, &error))
    }

    /// Add a pass that started at `at` and return the log with it. The caller
    /// holds the sweep lock. An unreadable log is left as it is, and a failed
    /// write is only logged: this log never stops a pass.
    #[must_use]
    pub fn record(state_dir: &Path, at: DateTime<Utc>, max_gap: Duration) -> Self {
        let mut starts = match Self::read(state_dir) {
            Ok(starts) => starts,
            Err(error) => return Self::unreadable(state_dir, &error),
        };
        match starts.0.last_mut() {
            Some(span) if span.last_at <= at && at - span.last_at <= max_gap => span.last_at = at,
            _ => starts.0.push(StartSpan {
                first_at: at,
                last_at: at,
            }),
        }
        let oldest = at - Duration::days(PASS_STARTS_DAYS);
        starts.0.retain(|span| span.last_at >= oldest);
        let written = serde_json::to_string(&starts.0)
            .map_err(io::Error::from)
            .and_then(|json| atomic_write_text(&state_dir.join(PASS_STARTS_FILE), &json));
        if let Err(error) = written {
            tracing::warn!(
                target: "orbit.core.sweep",
                %error,
                "sweep.pass_start_not_recorded"
            );
        }
        starts
    }

    fn read(state_dir: &Path) -> io::Result<Self> {
        match std::fs::read_to_string(state_dir.join(PASS_STARTS_FILE)) {
            Ok(json) => Ok(Self(serde_json::from_str(&json)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    fn unreadable(state_dir: &Path, error: &io::Error) -> Self {
        tracing::warn!(
            target: "orbit.core.sweep",
            path = %state_dir.join(PASS_STARTS_FILE).display(),
            %error,
            "sweep.pass_starts_unreadable: missed slots read `reason not known` until the file is removed"
        );
        Self(vec![StartSpan {
            first_at: DateTime::<Utc>::MIN_UTC,
            last_at: DateTime::<Utc>::MAX_UTC,
        }])
    }

    /// Whether a pass started in `from..=through`. A span has no gap longer
    /// than the natural-slot grace, so for a window that long, overlapping a
    /// span means holding one of its starts.
    pub(super) fn any_within(&self, from: DateTime<Utc>, through: DateTime<Utc>) -> bool {
        self.0
            .iter()
            .any(|span| span.first_at <= through && span.last_at >= from)
    }
}
