//! Pilot-warning candidacy and assessment settlement.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{Task, TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus};
use serde_json::Value;

use super::PILOT_WARNING_TRIAGED_EVENT;
use crate::app::task;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::TaskRow;
use crate::app::task::pilot::get_task_pilot_comments;
use crate::app::task::pilot::is_no_diff_task;
use crate::app::task::pilot::observe_held_pilot_warnings;
use crate::app::task::pilot::observe_task_pilot_comments;
use crate::app::task::pilot::pilot_dependency_closure;
use crate::app::task::pilot::{HeldPilotWarnings, held_pilot_warnings};
use crate::runtime::Stored;

/// Whether a task's pilot warning hold awaits triage, and why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PilotWarningCandidacy {
    /// The assessment holds and awaits triage.
    Qualifies(HeldPilotWarnings),
    /// The task is not `proposed`, or its latest assessment holds nothing on
    /// warnings.
    NotHeld,
    /// An operator recorded a task-pilot admission decision on the assessment.
    OperatorDecided {
        /// Who decided.
        by: String,
    },
    /// The lane already recorded a decision on the assessment.
    Triaged {
        /// When it did.
        at: DateTime<Utc>,
    },
}

impl PilotWarningCandidacy {
    /// Stable token for the candidacy.
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Qualifies(_) => "qualifies",
            Self::NotHeld => "not_held",
            Self::OperatorDecided { .. } => "operator_decided",
            Self::Triaged { .. } => "triaged",
        }
    }

    /// Human-readable detail for the candidacy, naming the assessment,
    /// decision or triage marker behind it.
    pub(crate) fn detail(&self) -> String {
        match self {
            Self::Qualifies(held) => format!(
                "assessment {} holds on {} warning finding(s)",
                held.operation_id,
                held.findings.len()
            ),
            Self::NotHeld => {
                "the task is not proposed, or its latest task-pilot assessment holds nothing on \
                 warnings"
                    .to_string()
            }
            Self::OperatorDecided { by } => {
                format!("{by} recorded a task-pilot admission decision on the latest assessment")
            }
            Self::Triaged { at } => format!(
                "the latest assessment was already triaged at {}",
                at.to_rfc3339()
            ),
        }
    }
}

/// `task`'s pilot-warning candidacy, from its current comments and history.
pub(crate) fn pilot_warning_candidacy_of(
    rt: &Stored,
    task: &Task,
) -> Result<PilotWarningCandidacy, OrbitError> {
    let comments = get_task_pilot_comments(rt, &task.id)?;
    let history = task::get_task_history(rt, &task.id)?;
    let dependencies = if task.status == TaskStatus::Proposed {
        pilot_dependency_closure(rt, task)?
    } else {
        Vec::new()
    };
    Ok(pilot_warning_candidacy(
        task,
        &comments,
        &history,
        &dependencies,
        &|id| task::warning_prerequisite_is_done(rt, id),
    ))
}

pub(crate) fn observe_pilot_warning_candidacy(
    rt: &Stored,
    row: &TaskRow,
) -> Result<PilotWarningCandidacy, OrbitError> {
    let comments = observe_task_pilot_comments(rt, &row.task.id, &row.comments)?;
    let held = observe_held_pilot_warnings(rt, &row.task, &comments)?;
    Ok(classify_pilot_warning_candidacy(held, &row.history))
}

/// Classify `task`'s latest pilot assessment for triage. It qualifies while
/// [`held_pilot_warnings`] reports holding findings, no trusted operator
/// decision answers that assessment, and no marker records it triaged.
pub(crate) fn pilot_warning_candidacy(
    task: &Task,
    comments: &[TaskComment],
    history: &[TaskHistoryEntry],
    dependencies: &[String],
    is_done: &dyn Fn(&str) -> bool,
) -> PilotWarningCandidacy {
    // A no-diff task's pilot assessment no longer applies.
    let held = if is_no_diff_task(&task.tags) {
        None
    } else {
        held_pilot_warnings(task.status, comments, dependencies, is_done)
    };
    classify_pilot_warning_candidacy(held, history)
}

fn classify_pilot_warning_candidacy(
    held: Option<HeldPilotWarnings>,
    history: &[TaskHistoryEntry],
) -> PilotWarningCandidacy {
    let Some(held) = held else {
        return PilotWarningCandidacy::NotHeld;
    };
    if let Some(at) = triaged_at(history, &held.operation_id) {
        return PilotWarningCandidacy::Triaged { at };
    }
    // Only a person decides admission: an agent-authored decision, like an
    // agent's `task-pilot-admission:` comment, is never one.
    if let Some(entry) = history.iter().find(|entry| {
        !entry.by.trim().is_empty()
            && !is_automation_actor(&entry.by)
            && matches!(
                &entry.decision,
                Some(TaskDecision::PilotAdmission { operation_id, .. })
                    if *operation_id == held.operation_id
            )
    }) {
        return PilotWarningCandidacy::OperatorDecided {
            by: entry.by.clone(),
        };
    }
    PilotWarningCandidacy::Qualifies(held)
}

/// When the lane's marker for the assessment `operation_id` was recorded.
pub(crate) fn triaged_at(
    history: &[TaskHistoryEntry],
    operation_id: &str,
) -> Option<DateTime<Utc>> {
    history
        .iter()
        .find(|entry| {
            entry.event == PILOT_WARNING_TRIAGED_EVENT
                && entry.by == SYSTEM_ACTOR_LABEL
                && entry
                    .note
                    .as_deref()
                    .and_then(|note| serde_json::from_str::<Value>(note).ok())
                    .is_some_and(|note| note["operation_id"] == operation_id)
        })
        .map(|entry| entry.at)
}
