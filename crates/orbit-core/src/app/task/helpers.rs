use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::identity::{normalize_attribution_label, normalize_optional_attribution_label};
use orbit_types::task::{
    CREW_ASSIGNED_EVENT, CrewAssignmentState, RecordedCrewAssignment, RecordedFinalRecovery, Task,
    TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus,
};

use crate::app::task::CreationCrewAssignment;
use crate::runtime::context::resolve_write_actor_label;

pub(crate) use orbit_types::identity::is_automation_actor;

pub(crate) const SYSTEM_ACTOR_LABEL: &str = "system";

pub(crate) struct TaskAttributionInput<'a> {
    pub(crate) default_actor_label: &'a str,
    pub(crate) actor_override: Option<&'a str>,
    pub(crate) agent: Option<&'a str>,
    pub(crate) model: Option<&'a str>,
    pub(crate) runtime_model_identity: Option<&'a str>,
    pub(crate) plan_changed: bool,
    pub(crate) target_status: Option<TaskStatus>,
    pub(crate) explicit_planned_by: Option<&'a Option<String>>,
    pub(crate) explicit_implemented_by: Option<&'a Option<String>>,
}

pub(crate) struct TaskAttribution {
    pub(crate) actor: String,
    pub(crate) authored_role_label: String,
    pub(crate) planned_by: Option<Option<String>>,
    pub(crate) implemented_by: Option<Option<String>>,
}

/// Latest typed final-recovery outcome in vector order recorded by Orbit for `run_id`.
pub(crate) fn authoritative_recovery_outcome<'a>(
    history: &'a [TaskHistoryEntry],
    run_id: &str,
) -> Option<&'a RecordedFinalRecovery> {
    history
        .iter()
        .rev()
        .find_map(|entry| match &entry.decision {
            Some(TaskDecision::FinalRecovery {
                run_id: recorded,
                outcome,
                ..
            }) if entry.by == SYSTEM_ACTOR_LABEL && recorded == run_id => Some(outcome),
            _ => None,
        })
}

/// Provenance for the crew a task was assigned when it was created, or when an
/// operator cleared the field and the pools chose again [ORB-12717]. Updates
/// that change the stored crew append their own history entry. `before` is
/// the crew and provenance the write replaces, read under its write lock.
pub(crate) fn crew_assigned_history(
    before: CrewAssignmentState,
    assignment: &CreationCrewAssignment,
) -> TaskHistoryEntry {
    TaskHistoryEntry::new(Utc::now(), SYSTEM_ACTOR_LABEL, CREW_ASSIGNED_EVENT)
        .with_note(Some(format!(
            "assigned crew `{}` from {}",
            assignment.crew, assignment.source
        )))
        .with_decision(Some(TaskDecision::CrewAssignment(
            RecordedCrewAssignment::new(
                before,
                CrewAssignmentState::new(
                    Some(assignment.crew.clone()),
                    Some(assignment.source.clone()),
                ),
            ),
        )))
}

/// Assemble mutation and authored-role attribution for human and automation updates.
///
/// The mutation actor is an explicit override (automation uses `system`) or,
/// otherwise, the shared write-path resolver (canonical family, else the
/// process actor). Explicit authored-role mutations win; inferred role labels
/// use model > agent > runtime model identity > mutation actor, while inferred
/// `implemented_by` preserves an existing value. `implemented_by` inference is
/// applied only while entering review or done.
pub(crate) fn assemble_task_attribution(
    task: &Task,
    input: TaskAttributionInput<'_>,
) -> Result<TaskAttribution, OrbitError> {
    let actor = match input.actor_override {
        Some(label) => normalize_attribution_label(label, None),
        None => effective_actor_label(input.default_actor_label, input.agent, input.model)?,
    };
    let authored_role_label = normalize_optional_attribution_label(input.model, input.model)
        .or_else(|| normalize_optional_attribution_label(input.agent, input.model))
        .or_else(|| normalize_optional_attribution_label(input.runtime_model_identity, None))
        .unwrap_or_else(|| actor.clone());
    let planned_by = input.explicit_planned_by.cloned().or_else(|| {
        input
            .plan_changed
            .then(|| Some(authored_role_label.clone()))
    });
    let implemented_by = input.explicit_implemented_by.cloned().or_else(|| {
        input.target_status.and_then(|status| {
            if matches!(status, TaskStatus::Review | TaskStatus::Done) {
                implementation_label(task, authored_role_label.as_str(), input.model).map(Some)
            } else {
                None
            }
        })
    });

    Ok(TaskAttribution {
        actor,
        authored_role_label,
        planned_by,
        implemented_by,
    })
}

pub(crate) fn build_task_comments(
    message: Option<String>,
    by: &str,
) -> Result<Vec<TaskComment>, OrbitError> {
    let Some(message) = message else {
        return Ok(Vec::new());
    };
    let message = message.trim();
    if message.is_empty() {
        return Err(OrbitError::InvalidInput(
            "task comment must not be empty".to_string(),
        ));
    }
    let by = by.trim();
    if by.is_empty() {
        return Err(OrbitError::InvalidInput(
            "task comment author must not be empty".to_string(),
        ));
    }

    Ok(vec![TaskComment {
        actor: None,
        at: Utc::now(),
        by: by.to_string(),
        message: message.to_string(),
        operation_id: None,
    }])
}

/// Render an optional task field value for a history note, giving unset values a
/// clear textual marker instead of an empty string (ORB-10311).
pub(crate) fn describe_optional_field_value(value: Option<&str>) -> String {
    value
        .map(str::to_string)
        .unwrap_or_else(|| "(none)".to_string())
}

/// Refuse to store an operator's decision or result under a label that names
/// no person: triage, hold replay and the post-deploy reader would all drop it.
/// The label grants nothing; the caller has already shown operator authority.
pub(crate) fn require_person_writer(actor: &str) -> Result<(), OrbitError> {
    if orbit_types::task::is_human_attributed_task_actor(actor) {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(format!(
        "this write records an operator decision, and `{actor}` names no person, so nothing was \
         written; set ORBIT_ACTOR=<your name> for the process and write again"
    )))
}

pub(crate) fn effective_actor_label(
    default_label: &str,
    agent: Option<&str>,
    model: Option<&str>,
) -> Result<String, OrbitError> {
    let actor = super::current_task_write_provenance().and_then(|provenance| provenance.actor);
    let label = actor
        .as_ref()
        .filter(|actor| {
            !orbit_types::identity::is_automation_actor(default_label)
                && actor.actor_kind != orbit_types::identity::RecordActorKind::Human
        })
        .map_or(default_label, |actor| actor.label.as_str());
    resolve_write_actor_label(label, agent, model)
}

pub(crate) fn implementation_label(
    task: &Task,
    actor_label: &str,
    explicit_model: Option<&str>,
) -> Option<String> {
    if let Some(existing) = task.implemented_by.as_deref() {
        return normalize_optional_attribution_label(Some(existing), None);
    }

    normalize_optional_attribution_label(
        explicit_model.or((!actor_label.trim().is_empty()).then_some(actor_label)),
        explicit_model,
    )
}

pub(crate) fn authored_role_value(content: &str, actor_label: &str) -> Option<String> {
    if content.trim().is_empty() {
        None
    } else {
        Some(actor_label.to_string())
    }
}
