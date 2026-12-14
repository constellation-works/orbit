//! Lock wait episodes: how long each task waited for a context lock on a path.
//!
//! No record stores a wait's duration. Every refused `orbit.task.locks.reserve`
//! is kept as a lock denial with the tasks it named, outside audit retention;
//! every grant is in the reservation history, and every status change is in
//! task history; a wait is read off those. It starts at a backlog task's first denial
//! on a path and ends at its
//! admission (its next reservation grant) or at the end of its eligibility
//! (its next status change away from `backlog`). Retries in between are the
//! same wait. Each denial names the tasks holding the conflicting files, so
//! an episode also knows whom it waited on.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::fact::CodebaseFacts;
use super::section::Params;

/// How a wait episode ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaitEnd {
    /// The task was granted its reservation.
    Admitted,
    /// The task left the backlog without one: done, archived, rejected,
    /// blocked or otherwise no longer waiting to be admitted.
    LeftBacklog,
    /// Neither yet: the wait is measured to the scan.
    Waiting,
}

impl WaitEnd {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Admitted => "admitted",
            Self::LeftBacklog => "left_backlog",
            Self::Waiting => "waiting",
        }
    }
}

/// One task's wait for a lock on one path: from its first denial to its
/// admission or its leaving the backlog. Retries in between add denials, not
/// episodes.
#[derive(Debug, Clone)]
pub(super) struct WaitEpisode {
    pub(super) task_id: String,
    pub(super) started_at: DateTime<Utc>,
    /// When the wait ended; the scan time while it is still waiting.
    pub(super) ended_at: DateTime<Utc>,
    pub(super) end: WaitEnd,
    pub(super) denials: usize,
    /// The tasks holding the path at any of the episode's denials.
    pub(super) holders: BTreeSet<String>,
}

impl WaitEpisode {
    pub(super) fn wait_ms(&self) -> i64 {
        (self.ended_at - self.started_at).num_milliseconds().max(0)
    }
}

/// A row's waits: how many, how many still waiting, and their median,
/// longest and summed durations. `null` when no task waited on the path, as
/// when every denial came from a file-only request.
pub(super) fn wait_summary(waits: &[WaitEpisode]) -> Value {
    if waits.is_empty() {
        return Value::Null;
    }
    let mut durations: Vec<i64> = waits.iter().map(WaitEpisode::wait_ms).collect();
    durations.sort_unstable();
    let middle = durations.len() / 2;
    let median = if durations.len().is_multiple_of(2) {
        (durations[middle - 1] + durations[middle]) / 2
    } else {
        durations[middle]
    };
    json!({
        "episodes": waits.len(),
        "waiting": waits.iter().filter(|wait| wait.end == WaitEnd::Waiting).count(),
        "median_ms": median,
        "max_ms": durations.last().copied().unwrap_or_default(),
        "total_ms": durations.iter().sum::<i64>(),
    })
}

/// Every task's wait episodes, by rolled-up path, that have a denial in the
/// window. Denials are read in time order: the first for a task and path
/// opens an episode, which ends at the task's first reservation grant or
/// status change away from `backlog` at or after it. A denial before that end
/// is a retry of the same wait; one after it opens a new episode.
///
/// A wait is measured whole even when it began before the window, so the
/// figure a row shows does not depend on where the window cuts it.
pub(super) fn wait_episodes(facts: &CodebaseFacts, params: &Params) -> Vec<(String, WaitEpisode)> {
    let tasks: BTreeMap<_, _> = facts
        .tasks
        .iter()
        .map(|task| (task.id.as_str(), task))
        .collect();
    let mut denials: Vec<_> = facts
        .lock_denials
        .iter()
        .filter(|denial| denial.at <= facts.computed_at && !denial.task_ids.is_empty())
        .collect();
    denials.sort_by_key(|denial| denial.at);

    // (task, path) -> (episode, whether a denial of it falls in the window).
    let mut open: BTreeMap<(&str, String), usize> = BTreeMap::new();
    let mut episodes: Vec<(String, WaitEpisode, bool)> = Vec::new();
    for denial in denials {
        let within = params.within(denial.at);
        for task_id in &denial.task_ids {
            let Some(task) = tasks.get(task_id.as_str()) else {
                continue;
            };
            // Look up eligibility at the refusal, not just the next exit. A stale
            // refusal after closure must not attach to a later backlog interval.
            let changes = &task.backlog_changes;
            let next = changes.partition_point(|&(at, _)| at <= denial.at);
            if next == 0 || !changes[next - 1].1 {
                continue;
            }
            let left = changes
                .get(next)
                .map(|&(at, _)| at)
                .filter(|at| *at <= facts.computed_at);
            let admitted = facts
                .admissions
                .get(task_id)
                .and_then(|times| {
                    times
                        .get(times.partition_point(|at| *at < denial.at))
                        .copied()
                })
                .filter(|at| *at <= facts.computed_at);
            let (ended_at, end) = match (admitted, left) {
                (Some(admitted), Some(left)) if left < admitted => (left, WaitEnd::LeftBacklog),
                (Some(admitted), _) => (admitted, WaitEnd::Admitted),
                (None, Some(left)) => (left, WaitEnd::LeftBacklog),
                (None, None) if task.status == orbit_types::task::TaskStatus::Backlog => {
                    (facts.computed_at, WaitEnd::Waiting)
                }
                // Incomplete history cannot prove a continuing wait.
                (None, None) => continue,
            };
            for key in params.rollup.keys(&denial.files) {
                let holders = denial
                    .holders
                    .iter()
                    .filter(|(file, holder)| {
                        holder != task_id && params.rollup.keys([file]).contains(&key)
                    })
                    .map(|(_, holder)| holder.clone())
                    .collect::<Vec<_>>();
                if let Some(&index) = open.get(&(task_id.as_str(), key.clone())) {
                    let (_, episode, in_window) = &mut episodes[index];
                    if episode.end == WaitEnd::Waiting || denial.at < episode.ended_at {
                        episode.denials += 1;
                        episode.holders.extend(holders);
                        *in_window |= within;
                        continue;
                    }
                }
                open.insert((task_id.as_str(), key.clone()), episodes.len());
                episodes.push((
                    key,
                    WaitEpisode {
                        task_id: task_id.clone(),
                        started_at: denial.at,
                        ended_at,
                        end,
                        denials: 1,
                        holders: holders.into_iter().collect(),
                    },
                    within,
                ));
            }
        }
    }
    episodes
        .into_iter()
        .filter(|(_, _, in_window)| *in_window)
        .map(|(key, episode, _)| (key, episode))
        .collect()
}
