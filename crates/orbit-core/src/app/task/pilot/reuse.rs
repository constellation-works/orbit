//! Reuse the output certified by an atomic pilot apply, across consumers.

use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_types::task::{Task, TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::BTreeSet;

use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::TaskRunReadPort;
use crate::app::task::TaskUpdateParams;
use crate::app::task::legacy_decision;
use crate::app::task::pilot::get_task_pilot_comments;
use crate::runtime::{Run, Stored};

const PILOT_REQUIREMENTS_EDITED_EVENT: &str = "pilot_requirements_edited";

/// History marker of a `context_files` edit by someone other than the pilot or
/// Orbit, naming the pilot receipt it follows. A pilot warning or hold clears
/// automatically when its latest receipt has one; run-time widenings, the
/// pilot's own selector writes, plans, summaries and comments write none.
pub(super) const PILOT_CONTEXT_FILES_EDITED_EVENT: &str = "pilot_context_files_edited";

/// Orbit's own writes, which never ask for a fresh pilot.
const SYSTEM_WRITER: &str = "system";

/// The history entry recording `event`, an edit after the pilot receipt
/// `operation_id`. The note keeps the JSON text history views have always
/// shown; readers take the receipt from the typed decision.
fn pilot_assessment_edit_entry(
    actor: &str,
    event: &'static str,
    operation_id: &str,
) -> TaskHistoryEntry {
    TaskHistoryEntry::new(chrono::Utc::now(), actor.to_string(), event)
        .with_note(Some(
            json!({"pilot_operation_id": operation_id}).to_string(),
        ))
        .with_decision(Some(TaskDecision::PilotAssessmentEdited {
            assessment_operation_id: operation_id.to_string(),
        }))
}

/// The pilot receipt a `event` edit entry followed: its typed decision, or the
/// JSON note of an entry written before the decision existed. A different
/// event, another decision or a malformed note names none.
fn pilot_assessment_edit_operation_id<'a>(
    entry: &'a TaskHistoryEntry,
    event: &str,
) -> Option<Cow<'a, str>> {
    if entry.event != event {
        return None;
    }
    match &entry.decision {
        Some(TaskDecision::PilotAssessmentEdited {
            assessment_operation_id,
        }) => Some(Cow::Borrowed(assessment_operation_id.as_str())),
        Some(_) => None,
        None => legacy_decision::pilot_assessment_edit_note_operation_id(entry).map(Cow::Owned),
    }
}

/// Whether `history` records an `event` edit that followed the pilot receipt
/// `operation_id`.
fn pilot_assessment_edited(history: &[TaskHistoryEntry], event: &str, operation_id: &str) -> bool {
    history.iter().any(|entry| {
        pilot_assessment_edit_operation_id(entry, event).is_some_and(|id| id == operation_id)
    })
}

/// Return the latest applied assessment for automatic scheduling. An
/// assessment remains evidence that a pilot ran even after material edits;
/// it does not certify the edited material for dispatch.
pub(crate) fn task_pilot_scheduling_assessment(
    rt: &Stored,
    task_id: &str,
    resolved_comments: &[TaskComment],
) -> Result<Option<bool>, OrbitError> {
    task_pilot_assessment_from_comments(rt, task_id, resolved_comments, None)
}

/// Reuse applied evidence for preparation unless the task needs another pilot.
/// The preparation host withholds live execution claims before consulting it.
pub(crate) fn task_pilot_preparation_assessment(
    rt: &Run,
    task_id: &str,
) -> Result<Option<bool>, OrbitError> {
    let comments = get_task_pilot_comments(rt.stored(), task_id)?;
    let assessment =
        task_pilot_assessment_from_comments(rt.stored(), task_id, &comments, Some(rt))?;
    if assessment.is_none() {
        return Ok(None);
    }
    let Some((_, receipt)) = super::pilot_receipts(&comments)
        .find(|(_, receipt)| orbit_types::identity::is_sha256_hex(receipt.operation_id))
    else {
        return Ok(assessment);
    };
    let Ok(audit) = serde_json::from_str::<Value>(receipt.body) else {
        return Ok(assessment);
    };
    let history = task::get_task_history(rt.stored(), task_id)?;
    if !pilot_repilot_unresolved(&history)
        && pilot_held_selector_edit(
            rt,
            &task::get_task(rt.stored(), task_id)?,
            &audit,
            receipt.operation_id,
            &history,
        )?
    {
        return Ok(None);
    }
    Ok(assessment)
}

/// `comments` must carry resolved pilot audits.
fn task_pilot_assessment_from_comments(
    rt: &Stored,
    task_id: &str,
    comments: &[TaskComment],
    reassessment: Option<&Run>,
) -> Result<Option<bool>, OrbitError> {
    for (_, receipt) in super::pilot_receipts(comments) {
        if !orbit_types::identity::is_sha256_hex(receipt.operation_id) {
            continue;
        }
        // Only the latest accepted receipt is relevant. In particular,
        // never fall back to an older ready verdict after a new finding.
        // An unreadable body fails closed rather than skipping to an
        // older receipt, unlike blocker warnings.
        let Ok(audit) = serde_json::from_str::<Value>(receipt.body) else {
            return Ok(None);
        };
        let Some(assessment) = audit.get("assessment").filter(|value| value.is_object()) else {
            return Ok(None);
        };
        if let Some(run) = reassessment {
            let task = task::get_task(rt, task_id)?;
            let feasibility_stale = if super::feasibility::feasibility_rules_current(&audit) {
                false
            } else if task.status == TaskStatus::Backlog && task.job_run_id.is_some() {
                match TaskJob(run).has_published_resume(&task) {
                    Ok(true) => false,
                    Ok(false) => true,
                    Err(error) => {
                        tracing::warn!(
                            target: "orbit_core::app::task::pilot::reuse",
                            task_id,
                            %error,
                            "could not read preserved publication; withholding automatic feasibility repilot"
                        );
                        false
                    }
                }
            } else {
                true
            };
            if feasibility_stale
                || pilot_requirements_stale(&task, &audit, receipt.operation_id, &|| {
                    task::get_task_history(rt, task_id)
                })?
            {
                let history = task::get_task_history(rt, task_id)?;
                let latest_applied = history
                    .iter()
                    .rev()
                    .find(|entry| entry.event == "task_pilot_applied")
                    .map(|entry| entry.at);
                let unresolved = history.iter().any(|entry| {
                    entry.event == "task_pilot_unresolved"
                        && latest_applied.is_none_or(|applied| entry.at > applied)
                });
                if !unresolved {
                    return Ok(None);
                }
            }
        }
        return Ok(Some(super::member_ready(assessment)));
    }
    Ok(None)
}

/// A failed automatic pilot holds until an applicable edit or a newer apply.
pub(super) fn pilot_repilot_unresolved(history: &[TaskHistoryEntry]) -> bool {
    let latest_applied = history
        .iter()
        .rev()
        .find(|entry| entry.event == "task_pilot_applied")
        .map(|entry| entry.at);
    let latest_edit = history
        .iter()
        .rev()
        .find(|entry| {
            entry.event == PILOT_CONTEXT_FILES_EDITED_EVENT || entry.specification_edited()
        })
        .map(|entry| entry.at);
    history.iter().any(|entry| {
        entry.event == "task_pilot_unresolved"
            && latest_applied.is_none_or(|applied| entry.at > applied)
            && latest_edit.is_none_or(|edited| entry.at >= edited)
    })
}

/// An ordinary selector edit reopens only a holding latest receipt.
pub(super) fn pilot_held_selector_edit(
    rt: &Run,
    task: &Task,
    audit: &Value,
    operation_id: &str,
    history: &[TaskHistoryEntry],
) -> Result<bool, OrbitError> {
    if !pilot_context_files_edited(history, operation_id) {
        return Ok(false);
    }
    let dependencies = super::pilot_dependency_closure(rt.stored(), task)?;
    let warned = audit.get("assessment").is_some_and(|assessment| {
        !super::warning_hold_findings(assessment, &dependencies, &|id| {
            task::warning_prerequisite_is_done(rt.stored(), id)
        })
        .is_empty()
    });
    Ok(warned || super::pilot_admission_hold(rt, &task.id)?.is_some())
}

/// Preserve unchanged pre-seal receipts, while recording future edits to
/// requirements they did not seal. The task update persists this marker
/// atomically with its edit; a later assessment has its own receipt id.
pub(crate) fn pilot_requirement_edit_history(
    rt: &Stored,
    task: &Task,
    params: &TaskUpdateParams,
    actor: &str,
) -> Result<Option<TaskHistoryEntry>, OrbitError> {
    let description_changed = params
        .description
        .as_ref()
        .is_some_and(|value| value.trim() != task.description.trim());
    let criteria_changed = params
        .acceptance_criteria
        .as_ref()
        .is_some_and(|value| *value != task.acceptance_criteria);
    if !description_changed && !criteria_changed {
        return Ok(None);
    }
    let comments = get_task_pilot_comments(rt, &task.id)?;
    let Some((_, receipt)) = super::pilot_receipts(&comments).next() else {
        return Ok(None);
    };
    let audit = serde_json::from_str::<Value>(receipt.body).unwrap_or_default();
    if audit["assessed_requirements"].is_string() {
        return Ok(None);
    }
    let unknown_description = description_changed
        && audit["applied_material"]["material_components"]["description"]
            .as_str()
            .is_none();
    let unknown_criteria = criteria_changed
        && audit["applied_material"]["material_components"]["criteria"]
            .as_str()
            .is_none();
    if !unknown_description && !unknown_criteria {
        return Ok(None);
    }
    Ok(Some(pilot_assessment_edit_entry(
        actor,
        PILOT_REQUIREMENTS_EDITED_EVENT,
        receipt.operation_id,
    )))
}

/// Record an ordinary writer's change to `context_files` against the
/// task's latest pilot receipt, so the next preparation pass re-pilots a
/// held task. The pilot's and Orbit's own writes, and writes that leave the
/// selector set unchanged, record nothing. Persisted atomically with the
/// task update.
pub(crate) fn pilot_context_files_edit_history(
    rt: &Stored,
    task: &Task,
    params: &TaskUpdateParams,
    actor: &str,
) -> Result<Option<TaskHistoryEntry>, OrbitError> {
    let Some(next) = params.context_files.as_ref() else {
        return Ok(None);
    };
    let actor = actor.trim();
    if actor == super::PILOT_ACTOR || actor == SYSTEM_WRITER {
        return Ok(None);
    }
    let current: BTreeSet<&String> = task.context_files.iter().collect();
    if next.iter().collect::<BTreeSet<_>>() == current {
        return Ok(None);
    }
    let comments = task::get_task_comments(rt, &task.id)?;
    let Some((_, receipt)) = super::pilot_receipts(&comments).next() else {
        return Ok(None);
    };
    Ok(Some(pilot_assessment_edit_entry(
        actor,
        PILOT_CONTEXT_FILES_EDITED_EVENT,
        receipt.operation_id,
    )))
}

pub(super) fn pilot_requirements_stale(
    task: &Task,
    audit: &Value,
    operation_id: &str,
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
) -> Result<bool, OrbitError> {
    if let Some(sealed) = audit["assessed_requirements"].as_str() {
        return Ok(sealed != pilot_requirements_material(task));
    }
    // Pre-seal atomic receipts carry the same per-field hashes. Compare only
    // recorded requirements, preserving historical receipt compatibility.
    for (key, current) in [
        ("description", json!(task.description.trim())),
        ("criteria", json!(task.acceptance_criteria)),
    ] {
        if let Some(sealed) = audit["applied_material"]["material_components"][key].as_str() {
            let digest = orbit_automation::delivery::definition_epoch(&current)
                .map_err(orbit_automation::automation_error_to_orbit)?;
            if sealed != digest {
                return Ok(true);
            }
        }
    }
    if ["description", "criteria"].iter().any(|key| {
        audit["applied_material"]["material_components"][key]
            .as_str()
            .is_none()
    }) {
        return Ok(pilot_assessment_edited(
            &history()?,
            PILOT_REQUIREMENTS_EDITED_EVENT,
            operation_id,
        ));
    }
    Ok(false)
}

/// Whether `history` records a `context_files` edit that followed the pilot
/// receipt `operation_id`.
pub(super) fn pilot_context_files_edited(history: &[TaskHistoryEntry], operation_id: &str) -> bool {
    pilot_assessment_edited(history, PILOT_CONTEXT_FILES_EDITED_EVENT, operation_id)
}

pub(super) fn pilot_requirements_material(task: &Task) -> String {
    sha256_hex(
        json!([task.description.trim(), task.acceptance_criteria])
            .to_string()
            .as_bytes(),
    )
}
