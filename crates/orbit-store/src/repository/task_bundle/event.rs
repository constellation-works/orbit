use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{
    TAGS_CHANGED_EVENT, TASK_ARTIFACT_SCHEMA_VERSION, TagsChanged, TaskDecision, TaskEventRowV2,
    TaskHistoryEntry, TaskStatus, pending_resolves_entries,
};

use super::{TaskBundleV2, next_event_id};

/// What a write does to a task's status. No write begins without saying it, so
/// none can pass over the operator's reopening of a task.
pub(crate) enum StatusWrite<'a> {
    /// The status stays as it is.
    Kept,
    /// The status becomes `to`, over what `stored` holds now.
    To {
        /// The bundle as it is stored.
        stored: &'a TaskBundleV2,
        /// The status after the write; the stored one is no change.
        to: TaskStatus,
        /// Whether the operator answers a reopening with this write.
        answers_reopening: bool,
    },
}

/// A history row with no status transition, receipt, decision or write
/// surface; callers set the few fields their event carries.
pub(crate) fn event_row(
    event_id: String,
    at: chrono::DateTime<Utc>,
    by: &str,
    event_type: impl Into<String>,
    note: Option<String>,
) -> TaskEventRowV2 {
    TaskEventRowV2 {
        actor: None,
        schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
        event_id,
        at,
        by: by.to_string(),
        event_type: event_type.into(),
        note,
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    }
}

/// The row a caller-supplied history entry persists as, attributed to `by`.
/// It carries the entry's timestamp, type, note, status pair, decision and
/// provenance; callers clear what their write leaves out.
pub(crate) fn history_entry_row(
    event_id: String,
    entry: &TaskHistoryEntry,
    by: &str,
) -> TaskEventRowV2 {
    TaskEventRowV2 {
        actor: entry.actor.clone(),
        from_status: entry.from_status,
        to_status: entry.to_status,
        decision: entry.decision.clone(),
        surface: entry.surface,
        caller: entry.caller.clone(),
        ..event_row(
            event_id,
            entry.at,
            by,
            entry.event.clone(),
            entry.note.clone(),
        )
    }
}

/// The `tags_changed` event a write appends when it leaves different tags
/// than it found, carrying both lists so a reader can replay the tags in
/// force at any earlier time.
pub(crate) fn tags_changed_event(
    bundle: &TaskBundleV2,
    actor: &str,
    at: chrono::DateTime<Utc>,
    previous: Vec<String>,
    tags: Vec<String>,
) -> TaskEventRowV2 {
    let render = |list: &[String]| {
        if list.is_empty() {
            "(none)".to_string()
        } else {
            list.join(", ")
        }
    };
    TaskEventRowV2 {
        decision: Some(TaskDecision::TagsChanged(TagsChanged {
            previous: previous.clone(),
            tags: tags.clone(),
        })),
        ..event_row(
            next_event_id(&bundle.events),
            at,
            actor,
            TAGS_CHANGED_EVENT,
            Some(format!(
                "tags changed: {} → {}",
                render(&previous),
                render(&tags)
            )),
        )
    }
}

/// The retry-resolution entries owed by a transition into done.
pub(crate) fn pending_done_resolves(
    bundle: &TaskBundleV2,
    actor: &str,
    now: chrono::DateTime<Utc>,
    status_transition: Option<(TaskStatus, TaskStatus)>,
) -> Vec<TaskHistoryEntry> {
    if !status_transition.is_some_and(|(_, to)| to == TaskStatus::Done) {
        return Vec::new();
    }
    pending_resolves_entries(&bundle.envelope.relations, actor, now)
}

/// Refuse a status change that is not the operator's while the operator's
/// reopening of the task stands.
pub(crate) fn guard_reopened(
    id: &str,
    events: &[TaskEventRowV2],
    changes_status: bool,
    answers_reopening: bool,
) -> Result<(), OrbitError> {
    if changes_status && !answers_reopening && orbit_types::task::reopening_holds(events) {
        return Err(OrbitError::PolicyDenied(
            orbit_types::task::reopening_hold_reason(id),
        ));
    }
    Ok(())
}
