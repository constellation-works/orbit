//! The `updated` history entry a task field write appends, and the task
//! documents its typed decision and note name.
//!
//! New `updated` rows record `decision: Some(TaskDecision::FieldsUpdated { documents })`
//! alongside the human-readable note (`task fields updated` when only envelope
//! fields changed, and `task fields updated: description, acceptance_criteria`
//! when body documents changed). Readers call [`TaskHistoryEntry::updated_documents`],
//! which prefers [`TaskDecision::FieldsUpdated`] and falls back to parsing the
//! legacy note only when `entry.decision.is_none()`.

use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::fmt;

use super::{TaskDecision, TaskHistoryEntry};

/// History event of a task field write.
pub const TASK_FIELDS_UPDATED_EVENT: &str = "updated";

const NOTE: &str = "task fields updated";

/// The task description document.
pub const DESCRIPTION_DOCUMENT: &str = "description";

/// The acceptance criteria document.
pub const ACCEPTANCE_CRITERIA_DOCUMENT: &str = "acceptance_criteria";

/// The plan document.
pub const PLAN_DOCUMENT: &str = "plan";

/// The execution summary document.
pub const EXECUTION_SUMMARY_DOCUMENT: &str = "execution_summary";

/// A task body document whose modification is recorded on an `updated`
/// ([`TASK_FIELDS_UPDATED_EVENT`]) history entry.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum TaskDocumentKind {
    /// The task description document (`description`).
    Description,
    /// The acceptance criteria document (`acceptance_criteria`).
    AcceptanceCriteria,
    /// The implementation plan document (`plan`).
    Plan,
    /// The execution summary document (`execution_summary`).
    ExecutionSummary,
}

impl TaskDocumentKind {
    /// Parse a pre-change note token into a [`TaskDocumentKind`], ignoring
    /// unknown legacy tokens without failing deserialization.
    // compat-until: 2027-01-06 (451f06e2a, ORB-33729)
    fn from_legacy_token(token: &str) -> Option<Self> {
        match token {
            DESCRIPTION_DOCUMENT => Some(Self::Description),
            ACCEPTANCE_CRITERIA_DOCUMENT => Some(Self::AcceptanceCriteria),
            PLAN_DOCUMENT => Some(Self::Plan),
            EXECUTION_SUMMARY_DOCUMENT => Some(Self::ExecutionSummary),
            _ => None,
        }
    }

    /// Format the human-readable `updated` note for `documents`, preserving the
    /// `"task fields updated"` / `"task fields updated: ..."` wire format.
    pub fn updated_note(documents: &[Self]) -> String {
        let names: Vec<&str> = documents.iter().map(|document| document.as_str()).collect();
        task_fields_updated_note(&names)
    }

    /// Whether this document is part of the task specification.
    pub const fn is_specification(self) -> bool {
        matches!(self, Self::Description | Self::AcceptanceCriteria)
    }

    /// Canonical `snake_case` document name used in history notes and displays.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Description => DESCRIPTION_DOCUMENT,
            Self::AcceptanceCriteria => ACCEPTANCE_CRITERIA_DOCUMENT,
            Self::Plan => PLAN_DOCUMENT,
            Self::ExecutionSummary => EXECUTION_SUMMARY_DOCUMENT,
        }
    }
}

impl fmt::Display for TaskDocumentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl TaskHistoryEntry {
    /// Whether this entry records an edit to the task specification.
    pub fn specification_edited(&self) -> bool {
        self.updated_documents()
            .is_some_and(|documents| documents.iter().any(|document| document.is_specification()))
    }

    /// The body documents an `updated` ([`TASK_FIELDS_UPDATED_EVENT`]) history
    /// entry changed.
    ///
    /// Returns `None` for any other history event, or when the entry carries a
    /// typed decision of a different kind. When `self.decision` is
    /// [`TaskDecision::FieldsUpdated`], returns its `documents` directly (empty
    /// for envelope-only updates). Falls back to parsing
    /// [`task_fields_updated_documents`] from `self.note` only when
    /// `self.decision.is_none()`, ignoring unknown legacy tokens.
    pub fn updated_documents(&self) -> Option<Cow<'_, [TaskDocumentKind]>> {
        if self.event != TASK_FIELDS_UPDATED_EVENT {
            return None;
        }
        match &self.decision {
            Some(TaskDecision::FieldsUpdated { documents }) => Some(Cow::Borrowed(documents)),
            Some(_) => None,
            None => Some(Cow::Owned(
                self.note
                    .as_deref()
                    .map(task_fields_updated_documents)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(TaskDocumentKind::from_legacy_token)
                    .collect(),
            )),
        }
    }
}

/// The note of an `updated` entry whose write changed `documents`, in the
/// order given.
pub fn task_fields_updated_note(documents: &[&str]) -> String {
    if documents.is_empty() {
        NOTE.to_string()
    } else {
        format!("{NOTE}: {}", documents.join(", "))
    }
}

/// The documents an `updated` entry's note names; empty for an envelope-only
/// write and for a note written before notes named documents.
pub fn task_fields_updated_documents(note: &str) -> Vec<&str> {
    note.strip_prefix(NOTE)
        .and_then(|rest| rest.strip_prefix(':'))
        .map(|list| {
            list.split(',')
                .map(str::trim)
                .filter(|document| !document.is_empty())
                .collect()
        })
        .unwrap_or_default()
}
