//! Task flow analytics: inflow-versus-outflow rates for a task population.
//!
//! A non-blocking review model files findings instead of blocking merges, so
//! the question that decides whether it is working cannot be answered from a
//! snapshot: are findings closing as fast as they are filed? An open count
//! alone cannot tell the two apart — a steady forty open tasks is healthy when
//! forty close a week and terminal when none do. This bucketizes both rates
//! over the same windows so the trend is visible.
//!
//! Terminal transitions come from task status history, so a task that is
//! rejected and later reopened remains closed for the intervening windows and
//! still contributes its dropped event. Legacy terminal tasks without status
//! history retain the previous `updated_at` approximation. A terminal status
//! reclassified into another terminal status without an intervening reopen
//! (for example `Done` later `Archived`) contributes only its first outflow
//! event — the later one is a relabeling, not a second departure.

use chrono::{DateTime, Duration, Utc};
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};

/// The task creation time and status changes the report reads. Reducing to
/// them keeps the arithmetic testable without constructing whole tasks.
#[derive(Clone)]
pub(super) struct FlowPoint {
    pub(super) created_at: DateTime<Utc>,
    pub(super) status_changes: Vec<StatusChange>,
}

impl FlowPoint {
    pub(super) fn from_task(task: &Task, history: &[TaskHistoryEntry]) -> Self {
        let mut status_changes: Vec<StatusChange> = history
            .iter()
            .filter_map(|entry| {
                entry.to_status.map(|status| StatusChange {
                    at: entry.at,
                    status,
                })
            })
            .collect();
        status_changes.sort_by_key(|change| change.at);

        // Older task records may predate status history. Preserve their
        // terminal outflow approximation rather than silently removing them
        // from the report.
        if status_changes.is_empty() && TerminalKind::of(task.status).is_some() {
            status_changes.push(StatusChange {
                at: task.updated_at,
                status: task.status,
            });
        }

        Self {
            created_at: task.created_at,
            status_changes,
        }
    }

    /// Whether the task was still open at `instant`: created by then and not
    /// in a terminal status at that time. A later reopen restores it to the
    /// historical backlog population.
    fn open_at(&self, instant: DateTime<Utc>) -> bool {
        self.created_at <= instant
            && self
                .status_changes
                .iter()
                .rev()
                .find(|change| change.at <= instant)
                .is_none_or(|change| TerminalKind::of(change.status).is_none())
    }

    /// Nonterminal entries immediately following a terminal status. These
    /// restore a task to the live backlog and therefore offset the earlier
    /// terminal outflow in rate arithmetic.
    fn reopen_times(&self) -> impl Iterator<Item = DateTime<Utc>> + '_ {
        self.status_changes.windows(2).filter_map(|changes| {
            (TerminalKind::of(changes[0].status).is_some()
                && TerminalKind::of(changes[1].status).is_none())
            .then_some(changes[1].at)
        })
    }

    /// Terminal transitions that are genuine departures from the backlog.
    ///
    /// A terminal status immediately following another terminal status (for
    /// example `Done` reclassified as `Archived`) never passed back through
    /// the live backlog, so it is not a second outflow — only the first
    /// terminal transition in a contiguous run counts.
    fn outflow_events(&self) -> impl Iterator<Item = (DateTime<Utc>, TerminalKind)> + '_ {
        self.status_changes
            .iter()
            .enumerate()
            .filter_map(|(index, change)| {
                let kind = TerminalKind::of(change.status)?;
                let follows_terminal =
                    index > 0 && TerminalKind::of(self.status_changes[index - 1].status).is_some();
                (!follows_terminal).then_some((change.at, kind))
            })
    }
}

/// A transition into a task status at a known instant.
#[derive(Clone, Copy)]
pub(super) struct StatusChange {
    pub(super) at: DateTime<Utc>,
    pub(super) status: TaskStatus,
}

/// A task leaves the live backlog on `done`, `rejected`, or `archived`. The
/// first is delivery; the other two clear the queue without it, which is why
/// they are counted apart rather than summed into one "closed" number.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TerminalKind {
    Closed,
    Dropped,
}

impl TerminalKind {
    fn of(status: TaskStatus) -> Option<Self> {
        match status {
            TaskStatus::Done => Some(Self::Closed),
            TaskStatus::Rejected | TaskStatus::Archived => Some(Self::Dropped),
            _ => None,
        }
    }
}

/// One bucket's inflow and outflow, plus the population still open at its end.
pub struct Bucket {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub filed: usize,
    pub reopened: usize,
    pub closed: usize,
    pub dropped: usize,
    pub open_at_end: usize,
}

impl Bucket {
    pub fn net(&self) -> i64 {
        self.filed as i64 + self.reopened as i64 - self.closed as i64 - self.dropped as i64
    }
}

pub struct FlowReport {
    pub buckets: Vec<Bucket>,
    pub filed: usize,
    pub reopened: usize,
    pub closed: usize,
    pub dropped: usize,
    pub open_now: usize,
}

impl FlowReport {
    pub fn net(&self) -> i64 {
        self.filed as i64 + self.reopened as i64 - self.closed as i64 - self.dropped as i64
    }

    /// Inflow against outflow across the whole reported span, worded as the
    /// answer to the question the command exists to ask.
    ///
    /// An empty population reports that it has no data rather than "flat":
    /// zero equals zero is arithmetically a match and substantively nothing,
    /// and a caller who filtered down to no tasks must not read it as health.
    pub fn verdict(&self) -> &'static str {
        if self.filed == 0
            && self.reopened == 0
            && self.closed == 0
            && self.dropped == 0
            && self.open_now == 0
        {
            return "no data — no tasks matched in the reported span";
        }
        match self.net() {
            net if net > 0 => "growing — filed faster than cleared",
            0 => "flat — inflow and outflow match",
            _ => "draining — cleared faster than filed",
        }
    }
}

/// Bucket the population into `count` windows of `width`, oldest first, ending
/// at `now`. `now` is a parameter rather than read inside so the arithmetic is
/// deterministic under test.
pub(super) fn compute_flow(
    points: &[FlowPoint],
    now: DateTime<Utc>,
    width: Duration,
    count: usize,
) -> FlowReport {
    let mut buckets: Vec<Bucket> = (0..count)
        .rev()
        .map(|index| {
            let end = now - width * (index as i32);
            Bucket {
                start: end - width,
                end,
                filed: 0,
                reopened: 0,
                closed: 0,
                dropped: 0,
                open_at_end: 0,
            }
        })
        .collect();

    for bucket in &mut buckets {
        for point in points {
            if point.created_at >= bucket.start && point.created_at < bucket.end {
                bucket.filed += 1;
            }
            bucket.reopened += point
                .reopen_times()
                .filter(|at| *at >= bucket.start && *at < bucket.end)
                .count();
            for (at, kind) in point.outflow_events() {
                if at >= bucket.start && at < bucket.end {
                    match kind {
                        TerminalKind::Closed => bucket.closed += 1,
                        TerminalKind::Dropped => bucket.dropped += 1,
                    }
                }
            }
            if point.open_at(bucket.end) {
                bucket.open_at_end += 1;
            }
        }
    }

    let filed = buckets.iter().map(|bucket| bucket.filed).sum();
    let reopened = buckets.iter().map(|bucket| bucket.reopened).sum();
    let closed = buckets.iter().map(|bucket| bucket.closed).sum();
    let dropped = buckets.iter().map(|bucket| bucket.dropped).sum();
    let open_now = points.iter().filter(|point| point.open_at(now)).count();
    FlowReport {
        buckets,
        filed,
        reopened,
        closed,
        dropped,
        open_now,
    }
}
