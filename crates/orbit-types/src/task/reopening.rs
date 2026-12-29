//! Taking back a close made on the dashboard.
//!
//! The operator may take back a close to `done` while nothing was built on it.
//! The task returns to `review` with its delivery merged, which is just what
//! settlement, landing and an agent's update act on. So the reopening holds
//! the task: until the operator moves it again, no other writer changes its
//! status. The hold is the newest status change itself; it needs no record of
//! its own and ends with the next one.

use super::{TaskEventRowV2, TaskHistoryEntry, TaskStatus};

/// Recorded beside the status change of a close from the dashboard.
pub const OPERATOR_TASK_CLOSED_EVENT: &str = "operator_task_closed";

/// The status change that takes such a close back.
pub const OPERATOR_TASK_REOPENED_EVENT: &str = "operator_task_reopened";

/// The status change claim recovery records when it ends a worker's claim.
pub const CLAIM_REVOKED_EVENT: &str = "claim_revoked";

/// What a reopened task's hold reads of one history record.
pub trait StatusChange {
    /// The event name and the status it led to, when it changed the status.
    fn status_change(&self) -> Option<(&str, TaskStatus)>;
}

impl StatusChange for TaskHistoryEntry {
    fn status_change(&self) -> Option<(&str, TaskStatus)> {
        self.to_status
            .filter(|to| self.from_status != Some(*to))
            .map(|to| (self.event.as_str(), to))
    }
}

impl StatusChange for TaskEventRowV2 {
    fn status_change(&self) -> Option<(&str, TaskStatus)> {
        self.to_status
            .filter(|to| self.from_status != Some(*to))
            .map(|to| (self.event_type.as_str(), to))
    }
}

/// Whether the operator reopened the task and has not moved it since, so only
/// the operator may change its status.
pub fn reopening_holds<T: StatusChange>(history: &[T]) -> bool {
    history
        .iter()
        .rev()
        .find_map(StatusChange::status_change)
        .is_some_and(|(event, _)| event == OPERATOR_TASK_REOPENED_EVENT)
}

/// The close to `done` made on the dashboard that is `history`'s newest status
/// change, or `None` when another writer closed the task or it moved since.
pub fn standing_dashboard_close(history: &[TaskHistoryEntry]) -> Option<&TaskHistoryEntry> {
    let changed = |entry: &TaskHistoryEntry| entry.status_change().is_some();
    let closed = history.iter().rposition(changed)?;
    let before = history[..closed].iter().rposition(changed);
    let records = &history[before.map_or(0, |before| before + 1)..closed];
    (history[closed].to_status == Some(TaskStatus::Done)
        && records
            .iter()
            .any(|entry| entry.event == OPERATOR_TASK_CLOSED_EVENT))
    .then(|| &history[closed])
}

/// Why a writer other than the operator may not move reopened task `id`.
pub fn reopening_hold_reason(id: &str) -> String {
    format!(
        "the operator reopened task '{id}' after closing it, so only the operator can close or \
         restart it; the operator's next close on the dashboard ends this hold"
    )
}
