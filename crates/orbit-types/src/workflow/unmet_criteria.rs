//! Acceptance criteria an implementer hands off unmet or only partly met.
//!
//! An implementer that delivers without meeting every criterion names each
//! shortfall in its `unmet_criteria` output. The implement step records the
//! list as the task's current report, and a completion-authorized run then
//! leaves the task in `review` for a person to decide instead of moving it to
//! `done`. A later handoff that reports every criterion met clears the
//! report.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::identity::is_automation_actor;
use crate::task::TaskHistoryEntry;

/// The implementer output field that carries the unmet criteria.
pub const UNMET_CRITERIA_FIELD: &str = "unmet_criteria";

/// Task history event recording an implementer's current unmet-criteria
/// report. Its note is an [`UnmetCriteriaReport`]; an empty list clears an
/// earlier report.
pub const UNMET_CRITERIA_REPORTED_EVENT: &str = "unmet_criteria_reported";

/// Task history event recording that a completion-authorized run left the
/// task in `review` because its current report names an unmet criterion.
pub const UNMET_CRITERIA_HELD_EVENT: &str = "unmet_criteria_held";

/// How far short of an acceptance criterion a handoff falls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CriterionShortfall {
    /// Nothing the criterion asks for is delivered.
    Unmet,
    /// Some of it is delivered, not all.
    Partial,
}

impl CriterionShortfall {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unmet => "unmet",
            Self::Partial => "partial",
        }
    }
}

/// One acceptance criterion a handoff does not fully meet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnmetCriterion {
    /// 1-based index of the task's acceptance criteria.
    pub criterion: usize,
    /// Whether the criterion is unmet or partly met.
    pub status: CriterionShortfall,
    /// What is missing and why.
    pub reason: String,
}

impl UnmetCriterion {
    /// The unmet criteria in an implementer's `output`: empty when it names
    /// none, refused when the field is malformed or names a criterion twice.
    pub fn from_output(output: &Value) -> Result<Vec<Self>, String> {
        let value = match output.get(UNMET_CRITERIA_FIELD) {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(value) => value,
        };
        let unmet: Vec<Self> = serde_json::from_value(value.clone()).map_err(|error| {
            format!(
                "`{UNMET_CRITERIA_FIELD}` must be `[{{\"criterion\": N, \"status\": \
                 \"unmet\"|\"partial\", \"reason\": ...}}]`: {error}"
            )
        })?;
        Self::check_all(&unmet)?;
        Ok(unmet)
    }

    /// Refuse a list that names a criterion twice, names criterion 0 or
    /// leaves a reason empty.
    pub fn check_all(unmet: &[Self]) -> Result<(), String> {
        let mut seen = Vec::new();
        for entry in unmet {
            if entry.criterion == 0 {
                return Err(format!(
                    "`{UNMET_CRITERIA_FIELD}` criterion must be a 1-based acceptance criterion index"
                ));
            }
            if entry.reason.trim().is_empty() {
                return Err(format!(
                    "`{UNMET_CRITERIA_FIELD}` criterion {} needs a non-empty reason",
                    entry.criterion
                ));
            }
            if seen.contains(&entry.criterion) {
                return Err(format!(
                    "`{UNMET_CRITERIA_FIELD}` names criterion {} twice",
                    entry.criterion
                ));
            }
            seen.push(entry.criterion);
        }
        Ok(())
    }
}

/// The note of an [`UNMET_CRITERIA_REPORTED_EVENT`]: the run whose
/// implementer handed off and the criteria it left unmet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnmetCriteriaReport {
    pub run_id: String,
    pub criteria: Vec<UnmetCriterion>,
}

impl UnmetCriteriaReport {
    /// The task's current report: the newest automation-written
    /// [`UNMET_CRITERIA_REPORTED_EVENT`]. `Ok(None)` when there is none or it
    /// names no criterion. An unreadable newest report is an error, so
    /// completion fails closed rather than reuse an older one. Entries from a
    /// non-automation writer are ignored: only the pipeline records a
    /// handoff's report.
    pub fn current(history: &[TaskHistoryEntry]) -> Result<Option<Self>, String> {
        let Some(entry) = history.iter().rev().find(|entry| {
            entry.event == UNMET_CRITERIA_REPORTED_EVENT && is_automation_actor(&entry.by)
        }) else {
            return Ok(None);
        };
        let unreadable = |reason: String| {
            format!(
                "unmet-criteria report at {} is unreadable: {reason}",
                entry.at
            )
        };
        let note = entry
            .note
            .as_deref()
            .ok_or_else(|| unreadable("missing note".to_string()))?;
        let report: Self =
            serde_json::from_str(note).map_err(|error| unreadable(error.to_string()))?;
        UnmetCriterion::check_all(&report.criteria).map_err(unreadable)?;
        Ok((!report.criteria.is_empty()).then_some(report))
    }

    /// Why a completion-authorized run must keep the task in `review`, or
    /// `None` when its current report names no criterion. An unreadable
    /// report holds too.
    pub fn hold_reason(history: &[TaskHistoryEntry]) -> Option<String> {
        match Self::current(history) {
            Ok(None) => None,
            Ok(Some(report)) => Some(format!(
                "held for review: the implementer of run {} handed off {}",
                report.run_id,
                report.summary()
            )),
            Err(reason) => Some(format!("held for review: {reason}")),
        }
    }

    /// One line naming each criterion and its shortfall, such as
    /// `criterion 1 partial, criterion 4 unmet`.
    pub fn summary(&self) -> String {
        self.criteria
            .iter()
            .map(|entry| format!("criterion {} {}", entry.criterion, entry.status.as_str()))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The note of an [`UNMET_CRITERIA_HELD_EVENT`]: the hold's `reason` and the
/// completion run it held.
pub fn unmet_criteria_hold_note(reason: &str, run_id: &str) -> String {
    format!("{reason}; completion run {run_id}")
}

/// The task comment beside an [`UNMET_CRITERIA_HELD_EVENT`].
pub fn unmet_criteria_hold_comment(reason: &str, run_id: &str) -> String {
    format!(
        "{reason}. Run {run_id} was authorized to complete this task; it stays in review for a \
         person to accept the shortfall or follow it up."
    )
}
