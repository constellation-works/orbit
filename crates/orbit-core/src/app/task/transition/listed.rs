//! One answer the operator gives to several tasks with one press.
//!
//! Each task is answered through the path a single answer takes, so it is
//! checked and recorded the same way. A list shows only names, so it admits
//! less: the task must be exactly as the operator saw it, and whatever needs a
//! look of its own is refused and left for a single answer.

use chrono::{DateTime, Utc};
use orbit_types::task::reopening_holds;
use orbit_types::workflow::UnmetCriteriaReport;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::*;
use crate::app::port::TaskJob;
use crate::app::task::pilot::listed_start_refusal;
use crate::app::task::what_landed::TaskLanding;
use crate::app::task::{self, TaskRunReadPort, TaskUpdateIdentity};
use crate::runtime::Run;

/// The answers several tasks may share. An answer that cannot be taken back is
/// not among them.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ListedAnswer {
    /// Close a task in review whose change is merged and that has no open
    /// criterion.
    CloseMerged,
    /// Start a proposal whose checks passed.
    StartProposal,
}

/// One task of a list, as the operator saw it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListedTask {
    /// The task.
    pub id: String,
    /// The `updated_at` of the task that was shown. Every write moves it.
    pub version: DateTime<Utc>,
}

/// Give `entry` the answer, or refuse it and leave the task as it is.
pub(in crate::app::task) fn answer_listed(
    rt: &Run,
    entry: &ListedTask,
    answer: ListedAnswer,
    actor: &str,
    identity: TaskUpdateIdentity,
) -> Result<Value, OrbitError> {
    // Read before the forge is asked, so a list sent twice asks it nothing.
    ensure_as_shown(&task::get_task(rt.stored(), &entry.id)?, entry)?;
    match answer {
        ListedAnswer::CloseMerged => {
            let request = DashboardClose {
                expected_status: TaskStatus::Review,
                status: TaskStatus::Done,
                force: false,
                review_approval: true,
                note: None,
                execution_summary: None,
                confirmed_runs: Some(Vec::new()),
                confirmed_landing: None,
            };
            close::close_admitted(rt, &entry.id, request, actor, &|task, landing| {
                ensure_as_shown(task, entry)?;
                match merged_close_refusal(rt, task, landing)? {
                    None => Ok(()),
                    Some(reason) => Err(refused(&task.id, &reason)),
                }
            })
        }
        ListedAnswer::StartProposal => {
            let started = task::with_task_write_locked(rt.stored(), &entry.id, || {
                let task = task::get_task(rt.stored(), &entry.id)?;
                ensure_as_shown(&task, entry)?;
                if task.status != TaskStatus::Proposed {
                    return Err(refused(&task.id, "it is not a proposal"));
                }
                if let Some(reason) = listed_start_refusal(rt, &task)? {
                    return Err(refused(&task.id, &reason));
                }
                approve_task_for_dashboard(rt, &task.id, None, None, None, identity)
            })?;
            Ok(json!({ "status": started.status }))
        }
    }
}

fn refused(id: &str, reason: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "Task {id} needs an answer of its own: {reason}. Nothing was changed."
    ))
}

fn ensure_as_shown(task: &Task, entry: &ListedTask) -> Result<(), OrbitError> {
    if task.updated_at == entry.version {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(format!(
        "Task {} changed since it was shown. Nothing was changed. Refresh to see it.",
        task.id
    )))
}

/// Why closing `task` needs a look of its own, or `None` when its change is
/// merged and nothing about it is open.
fn merged_close_refusal(
    rt: &Run,
    task: &Task,
    landing: Option<&TaskLanding>,
) -> Result<Option<String>, OrbitError> {
    match landing {
        Some(TaskLanding::Landed(_)) => {}
        Some(TaskLanding::Nothing(detail) | TaskLanding::Unknown(detail)) => {
            return Ok(Some(format!("no merge is known for it ({detail})")));
        }
        Some(TaskLanding::NotExpected) | None => {
            return Ok(Some("no merge is known for it".into()));
        }
    }
    let history = task::get_task_history(rt.stored(), &task.id)?;
    if reopening_holds(&history) {
        return Ok(Some("you reopened it after closing it".into()));
    }
    if let Some((_, refusal)) = task::current_merge_settlement_refusal(task, &history) {
        return Ok(Some(refusal.reason));
    }
    if let Some(hold) = &task.hold {
        return Ok(Some(format!("it is on hold: {}", hold.reason)));
    }
    // What Attention shows as held for the operator is not closed by its name.
    if let Some(reason) = TaskJob(rt).review_hold_reason(task, &history)? {
        return Ok(Some(format!("it is held in review ({reason})")));
    }
    match UnmetCriteriaReport::current_unmet(&history) {
        Ok(None) => {}
        Ok(Some(report)) => {
            return Ok(Some(format!("it was handed off with {}", report.summary())));
        }
        Err(reason) => return Ok(Some(reason)),
    }
    // Ending a worker's claim cannot be taken back.
    let claimed = task::inspect_task_execution_claims(rt.stored(), &task.id)?
        .iter()
        .any(|entry| entry.claim.phase.protects_footprint());
    Ok(claimed.then(|| "a worker still has a claim on it".into()))
}
