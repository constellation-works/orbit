//! Taking back a close the operator made on the dashboard.

use chrono::{DateTime, Utc};
use orbit_types::task::{
    CLAIM_REVOKED_EVENT, OPERATOR_TASK_REOPENED_EVENT, StatusChange, TaskHistoryEntry,
    standing_dashboard_close,
};
use serde_json::{Value, json};

use super::*;
use crate::app::task;
use crate::runtime::{Run, Stored};

/// Return task `id` from `done` to `review` when its newest status change is a
/// close from the dashboard and nothing was built on it since. The frictions,
/// notices and runs that close settled stay settled. Until the operator moves
/// the task again, no other writer changes its status.
pub(in crate::app::task) fn reopen_from_dashboard(
    rt: &Run,
    id: &str,
    actor: &str,
) -> Result<Value, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    dashboard_close_at(rt.stored(), id)?;
    let tasks = rt.stored().stores().tasks();
    tasks.with_registered_dependent_write_lock(id, |dependents| {
        super::ensure_task_not_closing(rt.stored(), id)?;
        let closed_at = dashboard_close_at(rt.stored(), id)?;
        if let Some(dependent) = started_dependent(dependents, closed_at) {
            return Err(OrbitError::InvalidInput(format!(
                "Task {id} cannot be reopened: task {dependent} depends on it and has started \
                 since. File a new task for what is still missing."
            )));
        }
        let updated = rt.stored().stores().task_records().update(
            id,
            StoreTaskUpdateParams {
                actor: actor.to_string(),
                status: Some(TaskStatus::Review),
                status_event: Some(OPERATOR_TASK_REOPENED_EVENT.to_string()),
                expected_status: Some(vec![TaskStatus::Done]),
                ..Default::default()
            },
        )?;
        Ok(json!({ "status": updated.status }))
    })
}

/// Check the close before scanning and again under the task write lock.
fn dashboard_close_at(rt: &Stored, id: &str) -> Result<DateTime<Utc>, OrbitError> {
    let current = task::get_task(rt, id)?;
    let history = task::get_task_history(rt, id)?;
    let Some(closed) =
        standing_dashboard_close(&history).filter(|_| current.status == TaskStatus::Done)
    else {
        return Err(OrbitError::InvalidInput(
            if current.status == TaskStatus::Done && ended_claim(&history) {
                format!(
                    "Task {id} cannot be reopened: its close also ended a worker's claim, and \
                     that cannot be taken back. File a new task for what is still missing."
                )
            } else {
                format!(
                    "Task {id} cannot be reopened: only the operator's own close on the \
                     dashboard can be taken back, while it is the task's latest change."
                )
            },
        ));
    };
    Ok(closed.at)
}

/// Whether the newest status change also ended a worker's claim.
fn ended_claim(history: &[TaskHistoryEntry]) -> bool {
    history
        .iter()
        .rev()
        .find_map(StatusChange::status_change)
        .is_some_and(|(event, _)| event == CLAIM_REVOKED_EVENT)
}

/// The first dependent whose canonical history records a start since the close.
fn started_dependent(
    dependents: Vec<(String, Vec<TaskHistoryEntry>)>,
    closed: DateTime<Utc>,
) -> Option<String> {
    dependents.into_iter().find_map(|(id, history)| {
        history
            .iter()
            .any(|entry| starts_work_after(entry, closed))
            .then_some(id)
    })
}

fn starts_work_after(entry: &TaskHistoryEntry, closed: DateTime<Utc>) -> bool {
    entry.at >= closed
        && entry
            .status_change()
            .is_some_and(|(_, status)| status == TaskStatus::InProgress)
}
