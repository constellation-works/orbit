use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{
    HOLD_RELEASED_EVENT, HOLD_SET_EVENT, NO_DRAIN_TAG, TASK_ARTIFACT_SCHEMA_VERSION,
    TASK_FIELDS_UPDATED_EVENT, TaskComment, TaskCommentRowV2, TaskDecision, TaskDocumentKind,
    TaskEventRowV2, TaskHistoryEntry, TaskHoldInput, TaskStatus,
};

use super::field::{DocumentOriginals, changed_document_kinds, unrecorded_envelope_changed};
use crate::contract::{TaskDocumentUpdateParams, TaskHistoryUpdateParams};
use crate::repository::task_bundle::{
    TaskBundleV2, event_row, history_entry_row, next_event_id, next_sequence, tags_changed_event,
    task_history_from_events,
};
use crate::task::creation_grant::append_creation_grant;

/// An operator comment write admitted while an execution claim protects the
/// task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OperatorClaimComment {
    /// [ORB-16723] One plain operator comment and nothing else: admitted under
    /// any active execution claim so mid-run steering can read it.
    CommentOnly,
    /// [ORB-40870] One operator comment plus one typed `post_deploy_recorded`
    /// entry: admitted only while the protecting claim is `handed_off` and the
    /// task owes that criterion.
    PostDeployRecord { criterion: usize },
}

/// The status events that begin ordinary work on a task, shared by the write
/// guard and its pre-flight form.
pub(super) fn starts_ordinary_work(status_event: Option<&str>) -> bool {
    matches!(
        status_event,
        Some("started" | "pulled_by" | "resume_readmitted")
    )
}

/// Classify an unscoped history write for the narrow active-claim exceptions
/// [ORB-16723, ORB-40870]. Any other effect, history entry or writer class
/// returns `None` and keeps the ordinary claim fence.
pub(super) fn classify_operator_claim_comment(
    fields: &TaskHistoryUpdateParams,
) -> Option<OperatorClaimComment> {
    if !fields.operator_comment
        || fields.append_comments.len() != 1
        || fields.append_comments[0].message.trim().is_empty()
        || fields.status.is_some()
        || fields.status_event.is_some()
        || fields.status_note.is_some()
        || fields.status_decision.is_some()
        || fields.expected_status.is_some()
        || fields.planned_by.is_some()
        || fields.implemented_by.is_some()
    {
        return None;
    }
    match fields.append_history.as_slice() {
        [] => Some(OperatorClaimComment::CommentOnly),
        [entry]
            if entry.event == orbit_types::workflow::POST_DEPLOY_RECORDED_EVENT
                && orbit_types::task::is_human_attributed_task_actor(&entry.by)
                && !orbit_types::identity::is_automation_actor(&fields.actor) =>
        {
            match &entry.decision {
                Some(TaskDecision::PostDeployResult(result))
                    if result.criterion > 0 && !result.evidence.trim().is_empty() =>
                {
                    Some(OperatorClaimComment::PostDeployRecord {
                        criterion: result.criterion,
                    })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// [ORB-40870] Confirm under the task's exclusive bundle lock that a claimed
/// post-deploy record targets a criterion the task currently owes.
pub(super) fn guard_claimed_post_deploy_owed(
    id: &str,
    bundle: &TaskBundleV2,
    criterion: usize,
) -> Result<(), OrbitError> {
    let history = task_history_from_events(bundle.events.clone());
    let owes = orbit_types::workflow::PostDeployRecord::read(&history)?.is_some_and(|owed| {
        owed.owed
            .criteria
            .iter()
            .any(|owed| owed.criterion == criterion)
    });
    if !owes {
        return Err(OrbitError::InvalidInput(format!(
            "task {id} owes no criterion {criterion} after deploy"
        )));
    }
    Ok(())
}

/// [ORB-11305] Compare-and-set, evaluated against the bundle just re-read
/// under the exclusive lock. A caller that decided this write was allowed
/// from an earlier read loses here rather than silently overwriting whatever
/// landed in between.
pub(super) fn guard_expected_status(
    id: &str,
    expected: Option<&[TaskStatus]>,
    current: TaskStatus,
) -> Result<(), OrbitError> {
    match expected {
        Some(expected) if !expected.contains(&current) => Err(OrbitError::InvalidInput(format!(
            "task '{id}' status changed to '{current}' before this write; \
             expected one of [{}]",
            expected
                .iter()
                .map(TaskStatus::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ))),
        _ => Ok(()),
    }
}

/// Apply `planned_by` / `implemented_by` and record the edit, returning the
/// grant seal when this call carried the grant (`None` when it did not).
pub(super) fn record_agent_attribution(
    bundle: &mut TaskBundleV2,
    fields: &TaskHistoryUpdateParams,
    claimed: bool,
    now: chrono::DateTime<Utc>,
    pending_events: &mut Vec<TaskEventRowV2>,
) -> Result<Option<Option<chrono::DateTime<Utc>>>, OrbitError> {
    if fields.planned_by.is_none() && fields.implemented_by.is_none() {
        return Ok(None);
    }
    let previous = bundle.envelope.clone();
    if let Some(value) = &fields.planned_by {
        bundle.envelope.planned_by = value.clone();
    }
    if let Some(value) = &fields.implemented_by {
        bundle.envelope.implemented_by = value.clone();
    }
    if bundle.envelope != previous {
        let event = TaskEventRowV2 {
            decision: Some(TaskDecision::FieldsUpdated {
                documents: Vec::new(),
            }),
            ..event_row(
                next_event_id(&bundle.events),
                now,
                &fields.actor,
                TASK_FIELDS_UPDATED_EVENT,
                Some(TaskDocumentKind::updated_note(&[])),
            )
        };
        record_event(bundle, pending_events, event);
    }
    // The document write this replaces sealed any due grant here,
    // ahead of the status event; keep that history order.
    if claimed {
        return Ok(None);
    }
    let context_files = bundle.envelope.context_files.clone();
    Ok(Some(append_creation_grant(
        bundle,
        &context_files,
        &[],
        &fields.actor,
        now,
        pending_events,
    )?))
}

/// Append caller-supplied history entries verbatim, in order.
pub(super) fn append_history_entries<'a>(
    bundle: &mut TaskBundleV2,
    entries: impl Iterator<Item = &'a TaskHistoryEntry>,
    pending_events: &mut Vec<TaskEventRowV2>,
) {
    for entry in entries {
        let event = history_entry_row(next_event_id(&bundle.events), entry, &entry.by);
        record_event(bundle, pending_events, event);
    }
}

/// Append each comment except a replay of a nonblank operation id this task's
/// comment log already holds; see [`TaskV2Store::update_task_history`].
pub(super) fn append_comment_rows(
    bundle: &mut TaskBundleV2,
    comments: &[TaskComment],
    pending_comments: &mut Vec<TaskCommentRowV2>,
    write_provenance: Option<&orbit_types::task::TaskWriteProvenance>,
    status_operation_id: Option<&str>,
) {
    for comment in comments {
        if comment.operation_id.as_ref().is_some_and(|operation_id| {
            !operation_id.trim().is_empty()
                && bundle
                    .comments
                    .iter()
                    .any(|row| row.operation_id.as_ref() == Some(operation_id))
        }) {
            continue;
        }
        let actor = write_provenance
            .and_then(|write| write.actor.as_deref())
            .map(|actor| {
                let mut actor = actor.clone();
                if let Some(surface) = write_provenance.and_then(|write| write.surface) {
                    actor.write_surface = Some(surface);
                }
                if let Some(write) = write_provenance
                    && write.caller.is_some()
                {
                    actor.write_caller.clone_from(&write.caller);
                }
                Box::new(actor)
            });
        let row = TaskCommentRowV2 {
            actor,
            schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
            comment_id: format!("C-{:04}", next_sequence(&bundle.comments, "C-")),
            at: comment.at,
            by: comment.by.clone(),
            body: comment.message.clone(),
            operation_id: status_operation_id
                .map(ToOwned::to_owned)
                .or_else(|| comment.operation_id.clone()),
        };
        pending_comments.push(row.clone());
        bundle.comments.push(row);
    }
}

/// The status event for an explicit `status_event` or a status transition.
pub(super) fn append_status_event(
    bundle: &mut TaskBundleV2,
    fields: &TaskHistoryUpdateParams,
    status_transition: Option<(TaskStatus, TaskStatus)>,
    now: chrono::DateTime<Utc>,
    pending_events: &mut Vec<TaskEventRowV2>,
    operation_id: Option<String>,
) {
    let Some(event_type) = fields
        .status_event
        .clone()
        .or_else(|| status_transition.map(|_| "status_changed".to_string()))
    else {
        return;
    };
    let event = TaskEventRowV2 {
        from_status: status_transition.map(|(from, _)| from),
        to_status: status_transition.map(|(_, to)| to),
        decision: fields.status_decision.clone(),
        operation_id,
        ..event_row(
            next_event_id(&bundle.events),
            now,
            &fields.actor,
            event_type,
            fields.status_note.clone(),
        )
    };
    record_event(bundle, pending_events, event);
}

/// Queue `event` for the pending append and keep the in-memory bundle in step.
pub(super) fn record_event(
    bundle: &mut TaskBundleV2,
    pending_events: &mut Vec<TaskEventRowV2>,
    event: TaskEventRowV2,
) {
    pending_events.push(event.clone());
    bundle.events.push(event);
}

/// Record document edits, with any hold event after its tag change.
pub(super) fn record_document_events(
    bundle: &mut TaskBundleV2,
    fields: &TaskDocumentUpdateParams,
    originals: &DocumentOriginals,
    previous_title: Option<String>,
    updated_at: chrono::DateTime<Utc>,
    pending_events: &mut Vec<TaskEventRowV2>,
) {
    if let Some(previous) = previous_title {
        // ORB-10311: capture both titles so the rename is auditable from
        // history alone rather than an empty `renamed` marker.
        let note = format!("\"{previous}\" → \"{}\"", bundle.envelope.title);
        let event = event_row(
            next_event_id(&bundle.events),
            updated_at,
            &fields.actor,
            "renamed",
            Some(note),
        );
        record_event(bundle, pending_events, event);
    }

    if bundle.envelope.tags != originals.envelope.tags {
        let event = tags_changed_event(
            bundle,
            &fields.actor,
            updated_at,
            originals.envelope.tags.clone(),
            bundle.envelope.tags.clone(),
        );
        record_event(bundle, pending_events, event);
    }

    let hold_event = if let Some(TaskHoldInput::Set(hold)) = &fields.hold {
        Some((HOLD_SET_EVENT, Some(hold.event_note())))
    } else if originals
        .envelope
        .tags
        .iter()
        .any(|tag| tag == NO_DRAIN_TAG)
        && !bundle.envelope.tags.iter().any(|tag| tag == NO_DRAIN_TAG)
    {
        Some((HOLD_RELEASED_EVENT, None))
    } else {
        None
    };
    if let Some((event, note)) = hold_event {
        let event = event_row(
            next_event_id(&bundle.events),
            updated_at,
            &fields.actor,
            event,
            note,
        );
        record_event(bundle, pending_events, event);
    }

    // The typed decision and note name each changed document, so an edit to
    // what the task asks reads apart from run bookkeeping.
    let changed_documents = changed_document_kinds(fields, originals);
    if unrecorded_envelope_changed(bundle, fields, originals)
        || !changed_documents.is_empty()
        || !fields.context_creation.is_empty()
    {
        let note = TaskDocumentKind::updated_note(&changed_documents);
        let event = TaskEventRowV2 {
            decision: Some(TaskDecision::FieldsUpdated {
                documents: changed_documents,
            }),
            ..event_row(
                next_event_id(&bundle.events),
                Utc::now(),
                &fields.actor,
                TASK_FIELDS_UPDATED_EVENT,
                Some(note),
            )
        };
        record_event(bundle, pending_events, event);
    }
}
