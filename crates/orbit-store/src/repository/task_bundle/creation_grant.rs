use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{
    CONTEXT_CREATION_AUTHORIZED_EVENT, ContextCreationState, TASK_ARTIFACT_SCHEMA_VERSION,
    TaskEventRowV2,
};

use super::{TaskBundleV2, next_event_id};

/// The creation grant `bundle`'s history holds for its current scope.
pub(crate) fn creation_state(bundle: &TaskBundleV2) -> ContextCreationState {
    ContextCreationState::resolve(
        &bundle.envelope.id,
        &bundle.envelope.context_files,
        bundle.envelope.updated_at,
        bundle.envelope.context_creation_sealed_at,
        bundle
            .events
            .iter()
            .map(|event| (event.event_type.as_str(), event.note.as_deref())),
    )
}

pub(crate) fn make_creation_grant(
    bundle: &TaskBundleV2,
    pending: &[TaskEventRowV2],
    next_context_files: &[String],
    authorize: &[String],
    actor: &str,
    updated_at: DateTime<Utc>,
    at: DateTime<Utc>,
) -> Result<(Option<DateTime<Utc>>, Option<TaskEventRowV2>), OrbitError> {
    let state = creation_state(bundle);
    let Some(mut grant) = state.next_grant(
        &bundle.envelope.id,
        next_context_files,
        authorize,
        updated_at,
    )?
    else {
        return Ok((
            match state {
                ContextCreationState::Current(_) => Some(updated_at),
                ContextCreationState::Absent | ContextCreationState::Void => None,
            },
            None,
        ));
    };
    let mut events = bundle.events.clone();
    events.extend_from_slice(pending);
    let event_id = next_event_id(&events);
    if grant.generation.is_none() {
        grant.generation = Some(event_id.clone());
    }
    let event = TaskEventRowV2 {
        actor: None,
        schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
        event_id,
        at,
        by: actor.to_string(),
        event_type: CONTEXT_CREATION_AUTHORIZED_EVENT.to_string(),
        note: Some(grant.to_note()),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    };
    Ok((Some(updated_at), Some(event)))
}
