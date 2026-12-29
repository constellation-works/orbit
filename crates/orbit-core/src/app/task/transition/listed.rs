//! One answer the operator gives to several tasks with one press.
//!
//! Each entry is a decision request, answered by the press that answers one
//! alone, so it is checked and recorded the same way. A list shows only names,
//! so it admits less: the task must be exactly as the operator saw it, and
//! whatever needs a look of its own is refused and left for a single answer.

use chrono::{DateTime, Utc};
use orbit_types::task::{DecisionGate, DecisionRequest, DecisionRequestState};
use serde::{Deserialize, Serialize};

use super::*;
use crate::app::task;
use crate::app::task::pilot::listed_start_refusal;
use crate::runtime::Run;

/// The answers several tasks may share. An answer that cannot be taken back is
/// not among them.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ListedAnswer {
    /// Start a proposal whose checks passed.
    StartProposal,
}

impl ListedAnswer {
    /// The answer of each entry's request that this one gives.
    pub fn answer_id(self) -> &'static str {
        match self {
            Self::StartProposal => "approve",
        }
    }
}

/// One task of a list, as the operator saw it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListedTask {
    /// The task.
    pub id: String,
    /// The `updated_at` of the task that was shown. Every write moves it.
    pub version: DateTime<Utc>,
    /// The open request that asked the operator about the task.
    pub request: String,
}

/// Whether a list may start `task` by answering `request`, judged as the list
/// itself judges it. A failed read is no.
pub(crate) fn may_start_in_a_list(rt: &Run, task: &Task, request: &DecisionRequest) -> bool {
    let entry = ListedTask {
        id: task.id.clone(),
        version: task.updated_at,
        request: request.id.clone(),
    };
    request.state == DecisionRequestState::Open
        && request.gate == DecisionGate::ProposedApproval
        && admit_listed(rt, &entry, ListedAnswer::StartProposal, request).is_ok()
}

/// Refuse `entry` when it needs an answer of its own. `request` is the one the
/// entry names, as it is read now.
pub(in crate::app::task) fn admit_listed(
    rt: &Run,
    entry: &ListedTask,
    answer: ListedAnswer,
    request: &DecisionRequest,
) -> Result<(), OrbitError> {
    let refused = |reason: &str| {
        Err(OrbitError::InvalidInput(format!(
            "Task {} needs an answer of its own: {reason}. Nothing was changed.",
            entry.id
        )))
    };
    if request.task_id != entry.id {
        return refused("the request belongs to another task");
    }
    let task = task::get_task(rt.stored(), &entry.id)?;
    if task.updated_at != entry.version {
        return Err(OrbitError::InvalidInput(format!(
            "Task {} changed since it was shown. Nothing was changed. Refresh to see it.",
            entry.id
        )));
    }
    if request.state != DecisionRequestState::Open {
        // The answer itself refuses a closed request, and says what closed it.
        return Ok(());
    }
    match answer {
        ListedAnswer::StartProposal => {
            if task.status != TaskStatus::Proposed || request.gate != DecisionGate::ProposedApproval
            {
                return refused("it does not ask whether a proposal may start");
            }
        }
    }
    let answer_id = answer.answer_id();
    let plain = request
        .answer(answer_id)
        .is_some_and(|answer| answer.option.is_none() && answer.acts.is_empty());
    let advised_otherwise = request
        .recommended
        .as_deref()
        .is_some_and(|recommended| recommended != answer_id);
    if !plain || advised_otherwise {
        return refused("its request offers more than a plain approval");
    }
    let another_open = task::local_task_decision_requests(rt, &entry.id)?
        .requests
        .iter()
        .any(|other| other.state == DecisionRequestState::Open && other.id != request.id);
    if another_open {
        return refused("more than one question about it is open");
    }
    match listed_start_refusal(rt, &task)? {
        Some(reason) => refused(&reason),
        None => Ok(()),
    }
}
