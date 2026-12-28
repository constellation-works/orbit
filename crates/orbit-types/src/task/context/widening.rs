//! Provenance for selectors Orbit appends when an agent changes a path its
//! task's selectors did not cover.
//!
//! Implementers, recovery agents and reviewers may change any path the work
//! requires. Footprint locks stay a scheduling hint; delivery widens the
//! task's `context_files` instead of refusing, and each widening appends one
//! [`CONTEXT_FILES_WIDENED_EVENT`] history entry whose decision is a
//! [`ContextFilesWidening`] naming the step that introduced the paths. Its note
//! is the same record as JSON, for people and older binaries.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::task::{TaskDecision, TaskHistoryEntry};

/// History event recording selectors appended for agent-changed paths.
pub const CONTEXT_FILES_WIDENED_EVENT: &str = "context_files_widened";

/// History event recording that admission took recovery-added selectors off a
/// task because its published candidate does not need them.
pub const RECOVERY_CONTEXT_RECONCILED_EVENT: &str = "recovery_context_reconciled";

/// The kind of agent step whose change a widening covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextWideningStep {
    /// The task's implementer.
    Implement,
    /// A step-failure, conflict or final recovery agent.
    Recovery,
    /// The before-PR reviewer.
    Review,
}

impl ContextWideningStep {
    /// The agent step whose changed paths widen its task's selectors as the
    /// agent exits, or `None`. The reviewer's changes widen at review
    /// settlement, and a conflict recovery's when the host continues its
    /// rebase; both own the commit their changes land in.
    pub fn for_activity(activity: &str) -> Option<Self> {
        match activity {
            "agent_implement" => Some(Self::Implement),
            "step_failure_recovery" | "final_recovery" => Some(Self::Recovery),
            _ => None,
        }
    }

    /// The stable name recorded in history notes.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Implement => "implement",
            Self::Recovery => "recovery",
            Self::Review => "review",
        }
    }
}

/// The decision of one [`CONTEXT_FILES_WIDENED_EVENT`] history entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextFilesWidening {
    /// The run whose agent changed the paths.
    pub run_id: String,
    /// The agent step that introduced them.
    pub step: ContextWideningStep,
    /// The activity (or delivery step) that observed them.
    pub activity: String,
    /// The exact `file:` selectors appended, one per path.
    pub selectors: Vec<String>,
}

impl ContextFilesWidening {
    /// The widening a history entry records: its decision, or for an entry
    /// written before typed decisions, its note.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        match &entry.decision {
            Some(TaskDecision::ContextFilesWidened(widening)) => Some(widening.clone()),
            Some(_) => None,
            None => Self::from_legacy_note(entry.note.as_deref()?),
        }
    }

    /// Legacy reader: a note written before typed decisions is the widening's
    /// JSON; `None` for a note of another shape.
    // compat-until: 2026-11-17 (2852d56a4, ORB-16742)
    fn from_legacy_note(note: &str) -> Option<Self> {
        serde_json::from_str(note).ok()
    }
}

/// The selectors a [`RECOVERY_CONTEXT_RECONCILED_EVENT`] entry released, or
/// `None` for another event or an unreadable note.
#[must_use]
pub fn released_recovery_selectors(entry: &TaskHistoryEntry) -> Option<Vec<String>> {
    if entry.event != RECOVERY_CONTEXT_RECONCILED_EVENT {
        return None;
    }
    let note: serde_json::Value = serde_json::from_str(entry.note.as_deref()?).ok()?;
    note.get("selectors")?
        .as_array()?
        .iter()
        .map(|selector| selector.as_str().map(str::to_string))
        .collect()
}

/// The selectors a failed step's recovery added that no later entry of
/// `history` took over or released, each with the run and the time of its
/// last addition. Only Orbit's own entries count. `None` when one of them
/// cannot be read, since it could name any selector.
#[must_use]
pub fn outstanding_recovery_selectors(
    history: &[TaskHistoryEntry],
) -> Option<BTreeMap<String, (String, DateTime<Utc>)>> {
    let mut outstanding = BTreeMap::new();
    for entry in history.iter().filter(|entry| entry.by == "system") {
        if entry.event == CONTEXT_FILES_WIDENED_EVENT {
            let widening = ContextFilesWidening::from_entry(entry)?;
            let recovery = widening.step == ContextWideningStep::Recovery
                && widening.activity == "step_failure_recovery";
            for selector in widening.selectors {
                if recovery {
                    outstanding.insert(selector, (widening.run_id.clone(), entry.at));
                } else {
                    outstanding.remove(&selector);
                }
            }
        } else if entry.event == RECOVERY_CONTEXT_RECONCILED_EVENT {
            for selector in released_recovery_selectors(entry)? {
                outstanding.remove(&selector);
            }
        }
    }
    Some(outstanding)
}
