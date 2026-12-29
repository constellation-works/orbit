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
    task::with_task_write_locked(rt.stored(), id, || {
        super::ensure_task_not_closing(rt.stored(), id)?;
        let current = task::get_task(rt.stored(), id)?;
        let history = task::get_task_history(rt.stored(), id)?;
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
        if let Some(dependent) = started_dependent(rt.stored(), id, closed.at)? {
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

/// Whether the newest status change also ended a worker's claim.
fn ended_claim(history: &[TaskHistoryEntry]) -> bool {
    history
        .iter()
        .rev()
        .find_map(StatusChange::status_change)
        .is_some_and(|(event, _)| event == CLAIM_REVOKED_EVENT)
}

/// A task in any workspace registered on this machine that depends on `id`
/// and entered work after `closed`. Fails closed if a dependent's workspace
/// bundle cannot be read.
fn started_dependent(
    rt: &Stored,
    id: &str,
    closed: DateTime<Utc>,
) -> Result<Option<String>, OrbitError> {
    let tasks = rt.stores().tasks();
    for dependent in tasks.registered_dependent_ids(id)? {
        if let Some(history) = tasks.registered_task_history(&dependent)?
            && history.iter().any(|entry| starts_work_after(entry, closed))
        {
            return Ok(Some(dependent));
        }
    }
    Ok(None)
}

fn starts_work_after(entry: &TaskHistoryEntry, closed: DateTime<Utc>) -> bool {
    entry.at >= closed
        && entry
            .status_change()
            .is_some_and(|(_, status)| status == TaskStatus::InProgress)
}
