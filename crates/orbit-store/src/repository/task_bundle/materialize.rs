use orbit_types::task::{Task, TaskComment, TaskCommentRowV2, TaskEventRowV2, TaskHistoryEntry};

use super::{TaskBundleV2, parse_acceptance};

pub(crate) fn task_from_bundle(bundle: TaskBundleV2) -> Task {
    task_and_events_from_bundle(bundle).0
}

pub(crate) fn task_and_events_from_bundle(bundle: TaskBundleV2) -> (Task, Vec<TaskEventRowV2>) {
    let _span = orbit_common::tracing::trace_span!(
        target: "orbit.store.task_query",
        "task_bundle_materialization",
        task_id = %bundle.envelope.id,
    )
    .entered();
    let hold = orbit_types::task::TaskHold::from_events(&bundle.envelope.tags, &bundle.events);
    let mut task = Task::from_envelope_parts(
        bundle.envelope,
        bundle.description,
        parse_acceptance(&bundle.acceptance),
        bundle.plan,
        bundle.execution_summary,
    );
    task.hold = hold;
    (task, bundle.events)
}

/// Project a bundle's event rows as the task history read surface.
pub(crate) fn task_history_from_events(events: Vec<TaskEventRowV2>) -> Vec<TaskHistoryEntry> {
    events
        .into_iter()
        .map(|event| {
            let mut entry = TaskHistoryEntry::new(event.at, event.by, event.event_type)
                .with_note(event.note)
                .with_status_change(event.from_status, event.to_status)
                .with_operation_id(event.operation_id)
                .with_decision(event.decision)
                .with_provenance(event.surface, event.caller);
            entry.actor = event.actor;
            entry
        })
        .collect()
}

/// Project a bundle's comment row as the task comment read surface.
pub(crate) fn task_comment_from_row(comment: TaskCommentRowV2) -> TaskComment {
    TaskComment {
        actor: comment.actor,
        at: comment.at,
        by: comment.by,
        message: comment.body,
        operation_id: comment.operation_id,
    }
}
