//! Acceptance criteria an implementer hands off unmet or only partly met.
//!
//! An implementer that delivers without meeting every criterion names each
//! shortfall in its `unmet_criteria` output. The implement step records the
//! list as the task's current report, and a completion-authorized run then
//! leaves the task in `review` for a person to decide instead of moving it to
//! `done`. A later handoff that reports every criterion met clears the
//! report.
//!
//! A resident holding the `accept_shortfall` right may complete a landed
//! task held this way when every held criterion is only partly met: it
//! names, per held criterion, why it accepts the shortfall and the follow-up
//! task or `none` with a reason ([`ShortfallAcceptance`]), and the
//! completion records them as a [`SHORTFALL_ACCEPTED_EVENT`].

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

/// Task history event recording a resident's acceptance of the partly met
/// criteria that held a landed task in review, written with the move to
/// `done`. Its note is a [`ShortfallAcceptedNote`].
pub const SHORTFALL_ACCEPTED_EVENT: &str = "shortfall_accepted";

/// The `follow_up` value of a [`ShortfallAcceptance`] that files no
/// follow-up task.
pub const NO_FOLLOW_UP: &str = "none";

/// Longest acceptance or no-follow-up reason, in characters.
const MAX_ACCEPTANCE_REASON_CHARS: usize = 1000;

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

    /// The current report when a completion held the task on it: an
    /// automation-written [`UNMET_CRITERIA_HELD_EVENT`] follows the report's
    /// entry. `Ok(None)` when there is no current report or nothing held the
    /// task on it; an unreadable newest report is an error, as in
    /// [`Self::current`].
    pub fn current_hold(history: &[TaskHistoryEntry]) -> Result<Option<Self>, String> {
        let Some(report) = Self::current(history)? else {
            return Ok(None);
        };
        let reported = history
            .iter()
            .rposition(|entry| {
                entry.event == UNMET_CRITERIA_REPORTED_EVENT && is_automation_actor(&entry.by)
            })
            .unwrap_or_default();
        let held = history[reported..].iter().any(|entry| {
            entry.event == UNMET_CRITERIA_HELD_EVENT && is_automation_actor(&entry.by)
        });
        Ok(held.then_some(report))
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

/// A resident's acceptance of one partly met criterion that holds a landed
/// task in review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShortfallAcceptance {
    /// 1-based index of the held acceptance criterion.
    pub criterion: usize,
    /// Why the resident accepts the shortfall.
    pub reason: String,
    /// The follow-up task's ID, or [`NO_FOLLOW_UP`].
    pub follow_up: String,
    /// Why no follow-up is needed; required when `follow_up` is
    /// [`NO_FOLLOW_UP`], refused otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_reason: Option<String>,
}

impl ShortfallAcceptance {
    /// The acceptances a call's `value` carries, refused when malformed.
    pub fn from_input(value: &Value) -> Result<Vec<Self>, String> {
        serde_json::from_value(value.clone()).map_err(|error| {
            format!(
                "`accept_shortfall` must be `[{{\"criterion\": N, \"reason\": ..., \
                 \"follow_up\": \"<task ID>\"|\"none\", \"follow_up_reason\": ...}}]`: {error}"
            )
        })
    }

    /// Why `acceptances` do not accept exactly the criteria `report` holds,
    /// or `Ok` when they do: every held criterion must be `partial` (an
    /// `unmet` one stays with the operator) and accepted once, with a reason
    /// and a follow-up task or [`NO_FOLLOW_UP`] with a reason, and no
    /// criterion the report does not hold may be accepted.
    pub fn check_against(report: &UnmetCriteriaReport, acceptances: &[Self]) -> Result<(), String> {
        if let Some(unmet) = report
            .criteria
            .iter()
            .find(|entry| entry.status != CriterionShortfall::Partial)
        {
            return Err(format!(
                "criterion {} is held {}, not partial; only the operator waives it",
                unmet.criterion,
                unmet.status.as_str()
            ));
        }
        let mut seen = Vec::new();
        for acceptance in acceptances {
            let criterion = acceptance.criterion;
            if seen.contains(&criterion) {
                return Err(format!("criterion {criterion} is accepted twice"));
            }
            seen.push(criterion);
            if !report
                .criteria
                .iter()
                .any(|held| held.criterion == criterion)
            {
                return Err(format!("criterion {criterion} is not held"));
            }
            check_reason(&acceptance.reason, criterion, "reason")?;
            match (acceptance.follow_up_task(), &acceptance.follow_up_reason) {
                (Some(""), _) => {
                    return Err(format!(
                        "criterion {criterion} needs a `follow_up` task ID or `{NO_FOLLOW_UP}`"
                    ));
                }
                (Some(_), Some(_)) => {
                    return Err(format!(
                        "criterion {criterion} names a follow-up task, so it takes no \
                         `follow_up_reason`"
                    ));
                }
                (Some(_), None) => {}
                (None, reason) => check_reason(
                    reason.as_deref().unwrap_or_default(),
                    criterion,
                    "follow_up_reason",
                )?,
            }
        }
        if let Some(missing) = report
            .criteria
            .iter()
            .find(|held| !seen.contains(&held.criterion))
        {
            return Err(format!(
                "held criterion {} has no acceptance reason",
                missing.criterion
            ));
        }
        Ok(())
    }

    /// The follow-up task's ID, or `None` for [`NO_FOLLOW_UP`].
    pub fn follow_up_task(&self) -> Option<&str> {
        let follow_up = self.follow_up.trim();
        (follow_up != NO_FOLLOW_UP).then_some(follow_up)
    }
}

/// The note of a [`SHORTFALL_ACCEPTED_EVENT`]: the resident action that
/// accepted the shortfall, the report and landed commit it judged, and each
/// acceptance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShortfallAcceptedNote {
    /// The cycle's `resident:<mandate>:<cycle>:<n>` ledger key.
    pub action_key: String,
    /// The run whose implementer's report held the task.
    pub report_run_id: String,
    /// The commit the task's delivery landed as.
    pub landed_commit: String,
    /// One acceptance per held criterion.
    pub criteria: Vec<ShortfallAcceptance>,
}

impl ShortfallAcceptedNote {
    /// The task comment beside the event: one line per criterion.
    pub fn comment(&self) -> String {
        let lines = self
            .criteria
            .iter()
            .map(|acceptance| {
                let follow_up = match acceptance.follow_up_task() {
                    Some(task) => format!("follow-up {task}"),
                    None => format!(
                        "no follow-up: {}",
                        acceptance
                            .follow_up_reason
                            .as_deref()
                            .unwrap_or_default()
                            .trim()
                    ),
                };
                format!(
                    "- criterion {} (partial): {}; {follow_up}",
                    acceptance.criterion,
                    acceptance.reason.trim()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "Shortfall accepted by resident action {} on landed commit {}, completing the task \
             held on the report of run {}:\n{lines}",
            self.action_key, self.landed_commit, self.report_run_id
        )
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

fn check_reason(reason: &str, criterion: usize, field: &str) -> Result<(), String> {
    if reason.trim().is_empty() {
        return Err(format!("criterion {criterion} needs a non-empty `{field}`"));
    }
    if reason.chars().count() > MAX_ACCEPTANCE_REASON_CHARS {
        return Err(format!(
            "criterion {criterion} `{field}` is longer than {MAX_ACCEPTANCE_REASON_CHARS} characters"
        ));
    }
    Ok(())
}
