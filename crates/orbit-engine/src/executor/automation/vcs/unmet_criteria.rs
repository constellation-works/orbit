//! An implementer's acceptance criteria handed off unmet or partly met.
//!
//! The implement step records the handoff's `unmet_criteria` as the task's
//! current report, and `complete_tasks` keeps a completion-authorized task in
//! `review` while that report names any criterion, so a person decides
//! instead of the run. A later handoff that reports every criterion met
//! clears an earlier report.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{TaskComment, TaskHistoryEntry};
use orbit_types::workflow::{
    CONTRACT_REFUSAL_MARKER, UNMET_CRITERIA_FIELD, UNMET_CRITERIA_HELD_EVENT,
    UNMET_CRITERIA_REPORTED_EVENT, UnmetCriteriaReport, UnmetCriterion,
};
use serde_json::Value;

use crate::context::{RunLifecycle, TaskAutomationUpdate};

const SYSTEM_ACTOR: &str = "system";

/// Record a successful implementer step's unmet criteria as the task's
/// current report. `Ok(Some)` is the recorded, non-empty list, which replaces
/// the field in the step's output; `Ok(None)` means the handoff reports every
/// criterion met; `Err` is the step's failure message.
///
/// A claimed leaf cannot write its owner's task history, so it only checks
/// the list; its owner's own completion path decides the claimed delivery.
pub(crate) fn record_implementer_unmet_criteria<H: RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
    input: &Value,
    output: &Value,
) -> Result<Option<Vec<UnmetCriterion>>, String> {
    let unmet = UnmetCriterion::from_output(output).map_err(refusal)?;
    if input.get("claimed").and_then(Value::as_bool) == Some(true) {
        return Ok((!unmet.is_empty()).then_some(unmet));
    }
    let Some(task_id) = input.get("task_id").and_then(Value::as_str) else {
        if unmet.is_empty() {
            return Ok(None);
        }
        return Err(refusal(format!(
            "`{UNMET_CRITERIA_FIELD}` needs the step's `task_id`"
        )));
    };
    if unmet.is_empty() {
        // Clear only an outstanding report. Failing to read one leaves any
        // earlier report standing, which keeps the task in review: the safe
        // direction, so it never fails the step.
        match host.get_task_history(task_id) {
            Ok(history) if !matches!(UnmetCriteriaReport::current(&history), Ok(None)) => {}
            Ok(_) => return Ok(None),
            Err(error) => {
                tracing::warn!(
                    task_id,
                    %error,
                    "unmet criteria: history unreadable; report not cleared"
                );
                return Ok(None);
            }
        }
    }
    let report = UnmetCriteriaReport {
        run_id: run_id.to_string(),
        criteria: unmet.clone(),
    };
    let note = serde_json::to_string(&report)
        .map_err(|error| format!("encode `{UNMET_CRITERIA_FIELD}`: {error}"))?;
    host.apply_task_automation_update(
        task_id,
        TaskAutomationUpdate {
            append_history: vec![
                TaskHistoryEntry::new(Utc::now(), SYSTEM_ACTOR, UNMET_CRITERIA_REPORTED_EVENT)
                    .with_note(Some(note)),
            ],
            ..TaskAutomationUpdate::default()
        },
    )
    .map_err(|error| format!("record `{UNMET_CRITERIA_FIELD}` on task {task_id}: {error}"))?;
    Ok((!unmet.is_empty()).then_some(unmet))
}

/// Why `task_id` must stay in `review` despite a completion authorization,
/// or `None` when its current handoff reports every criterion met. An
/// unreadable report holds too.
pub(crate) fn unmet_criteria_hold<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
) -> Result<Option<String>, OrbitError> {
    let history = host.get_task_history(task_id)?;
    Ok(match UnmetCriteriaReport::current(&history) {
        Ok(None) => None,
        Ok(Some(report)) => Some(format!(
            "held for review: the implementer of run {} handed off {}",
            report.run_id,
            report.summary()
        )),
        Err(reason) => Some(format!("held for review: {reason}")),
    })
}

/// Record the hold on `task_id`: a comment and an
/// [`UNMET_CRITERIA_HELD_EVENT`] history entry. A resumed run that already
/// recorded the same reason records nothing again.
pub(crate) fn record_unmet_criteria_hold<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    run_id: &str,
    reason: &str,
) -> Result<(), OrbitError> {
    let note = format!("{reason}; completion run {run_id}");
    let history = host.get_task_history(task_id)?;
    if history
        .iter()
        .rev()
        .find(|entry| entry.event == UNMET_CRITERIA_HELD_EVENT)
        .is_some_and(|entry| entry.note.as_deref() == Some(note.as_str()))
    {
        return Ok(());
    }
    let now = Utc::now();
    host.apply_task_automation_update(
        task_id,
        TaskAutomationUpdate {
            append_comments: vec![TaskComment {
                at: now,
                by: SYSTEM_ACTOR.to_string(),
                message: format!(
                    "{reason}. Run {run_id} was authorized to complete this task; it stays in \
                     review for a person to accept the shortfall or follow it up."
                ),
                operation_id: None,
            }],
            append_history: vec![
                TaskHistoryEntry::new(now, SYSTEM_ACTOR, UNMET_CRITERIA_HELD_EVENT)
                    .with_note(Some(note)),
            ],
            ..TaskAutomationUpdate::default()
        },
    )
}

fn refusal(reason: String) -> String {
    format!(
        "{CONTRACT_REFUSAL_MARKER}: {reason}. List each acceptance criterion the handoff does \
         not fully meet as `{{\"criterion\": N, \"status\": \"unmet\"|\"partial\", \"reason\": ...}}`."
    )
}
