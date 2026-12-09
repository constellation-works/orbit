//! Carry the preceding shift's records forward without moving its decisions.

use chrono::{DateTime, Utc};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{
    DecisionRequestState, Task, TaskComment, TaskHistoryEntry, TaskStatus, validate_orb_task_id,
};
use orbit_types::workflow::{ResidentCheckpoint, ResidentCheckpointRequest, ResidentComment};
use serde_json::{Value, json};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use crate::OrbitRuntime;
use crate::app::task;

pub(super) struct ShiftHandoff {
    pub(super) assignment: Task,
    pub(super) at: DateTime<Utc>,
    pub(super) checkpoints: Vec<ResidentCheckpoint>,
    pub(super) requests: Vec<ShiftRequest>,
}

impl ShiftHandoff {
    pub(super) fn checkpoint(&self) -> Option<&ResidentCheckpoint> {
        self.checkpoints.iter().rev().find(|checkpoint| {
            checkpoint.outcome != "unchanged" && checkpoint.outcome != "incomplete"
        })
    }

    pub(super) fn acted_on(&self) -> Vec<&str> {
        let mut seen = BTreeSet::new();
        self.checkpoints
            .iter()
            .rev()
            .flat_map(|checkpoint| &checkpoint.actions)
            .map(|action| action.subject.as_str())
            .filter(|subject| seen.insert(*subject))
            .collect()
    }
}

pub(super) struct ShiftRequest {
    pub(super) reference: ResidentCheckpointRequest,
    pub(super) answer: Option<(DateTime<Utc>, String)>,
    pub(super) brief: Value,
}

impl ShiftRequest {
    pub(super) fn is_open_blocker(&self) -> bool {
        self.reference.blocking && self.answer.is_none()
    }
}

pub(super) struct ShiftHandoffs<'a>(pub(super) &'a OrbitRuntime);

impl ShiftHandoffs<'_> {
    pub(super) fn previous_shift(
        &self,
        assignment: &Task,
        seat: Option<&str>,
    ) -> Result<Option<ShiftHandoff>, OrbitError> {
        let rt = self.0;
        let Some(seat) = seat else {
            return Ok(None);
        };
        let mut earlier = super::read::list_resident_task_metadata(rt.stored())?;
        earlier
            .retain(|task| (task.created_at, &task.id) < (assignment.created_at, &assignment.id));
        earlier.sort_unstable_by(|left, right| {
            (right.created_at, &right.id).cmp(&(left.created_at, &left.id))
        });
        for task in earlier {
            let Ok(Ok(mandate)) = super::resident_mandate_from_artifact(rt, &task.id) else {
                continue;
            };
            if mandate.seat.as_deref().map(str::trim) != Some(seat.trim()) {
                continue;
            }
            let row = task::get_task_row(rt.stored(), &task.id)?;
            let Some(settled) = settlement(&row.history) else {
                return Ok(None);
            };
            let checkpoints = super::due::checkpoints(&row.task.id, &row.comments);
            let requests = self
                .requests(&row.task.id, &row.comments)?
                .into_iter()
                .filter(|request| {
                    request
                        .answer
                        .as_ref()
                        .is_none_or(|(at, _)| *at >= settled.at)
                })
                .collect();
            return Ok(Some(ShiftHandoff {
                assignment: row.task,
                at: settled.at,
                checkpoints,
                requests,
            }));
        }
        Ok(None)
    }

    /// A checkpoint can index a decision even if the resident left no separate
    /// request comment. Read the decision from its actual holder task.
    pub(super) fn requests(
        &self,
        task_id: &str,
        comments: &[TaskComment],
    ) -> Result<Vec<ShiftRequest>, OrbitError> {
        let rt = self.0;
        let mut references = BTreeMap::new();
        let mut descriptions = BTreeMap::new();
        let mut answers = BTreeMap::new();
        for comment in comments {
            match ResidentComment::parse(&comment.message) {
                Ok(ResidentComment::Checkpoint(checkpoint)) if checkpoint.mandate == task_id => {
                    for request in checkpoint.requests {
                        references.insert(
                            (request.task.clone(), request.decision_request.clone()),
                            request,
                        );
                    }
                }
                Ok(ResidentComment::Request(request)) if request.mandate == task_id => {
                    let key = (request.task.clone(), request.decision_request.clone());
                    references.insert(
                        key.clone(),
                        ResidentCheckpointRequest {
                            id: request.id.clone(),
                            decision_request: request.decision_request.clone(),
                            task: request.task,
                            blocking: request.blocking,
                        },
                    );
                    descriptions.insert(key, request.question);
                }
                Ok(ResidentComment::Answer(answer)) if answer.mandate == task_id => {
                    if let Some(id) = answer.request_id {
                        answers.insert(id, (comment.at, answer.quote));
                    }
                }
                _ => {}
            }
        }

        let mut entries = Vec::new();
        let mut requests = BTreeMap::new();
        for ((holder, decision_id), reference) in references {
            if let Entry::Vacant(entry) = requests.entry(holder.clone()) {
                let decisions = if validate_orb_task_id(&holder).is_ok() {
                    match task::get_task_decision_requests(rt, &holder) {
                        Ok(decisions) => decisions,
                        Err(OrbitError::NotFound {
                            kind: NotFoundKind::Task,
                            ..
                        }) => Vec::new(),
                        Err(error) => return Err(error),
                    }
                } else {
                    Vec::new()
                };
                entry.insert(decisions);
            }
            let decision = requests[&holder]
                .iter()
                .find(|request| request.id == decision_id);
            if decision.is_some_and(|request| {
                !matches!(
                    request.state,
                    DecisionRequestState::Open | DecisionRequestState::Answered
                )
            }) {
                continue;
            }
            let mut brief = decision.map_or_else(
                || json!({"id": decision_id, "state": "open"}),
                task::decision_request_json,
            );
            brief["task"] = json!(holder);
            brief["request_id"] = json!(reference.id);
            brief["decision_request"] = json!(decision_id);
            brief["blocking"] = json!(reference.blocking);
            if let Some(question) = descriptions.get(&(holder, decision_id.clone())) {
                brief["question"] = json!(question);
            }
            let answer = if let Some(resolution) =
                decision.and_then(|request| request.resolution.as_ref())
            {
                brief["answer_id"] = json!(resolution.answer_id);
                Some((resolution.answered_at, resolution.answer_id.clone()))
            } else if decision.is_none() {
                answers
                    .get(&decision_id)
                    .or_else(|| answers.get(&reference.id))
                    .cloned()
            } else {
                None
            };
            if let Some((at, answer)) = &answer {
                let label = decision
                    .and_then(|request| request.answers.iter().find(|option| option.id == *answer))
                    .map_or(answer.as_str(), |option| option.label.as_str());
                brief["state"] = json!("answered");
                brief["answered_at"] = json!(at);
                brief["answer"] = json!(label);
            }
            entries.push(ShiftRequest {
                reference,
                answer,
                brief,
            });
        }
        Ok(entries)
    }
}

/// The stop can precede a live cycle's final checkpoint. Use the status
/// transition that settles the handoff as its boundary.
pub(super) fn settlement(history: &[TaskHistoryEntry]) -> Option<&TaskHistoryEntry> {
    let deadline_stop = super::control::resident_control_from_history(history)
        .ok()
        .and_then(|control| control.last)
        .is_some_and(|(entry, _)| super::seat::is_deadline_stop(&entry));
    history.iter().rev().find(|entry| {
        entry.to_status == Some(TaskStatus::Review)
            || (entry.to_status == Some(TaskStatus::Archived)
                && entry.by == "system"
                && deadline_stop)
    })
}
