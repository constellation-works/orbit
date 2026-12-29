use orbit_types::task::TaskHistoryEntry;

use super::*;
use crate::app::port::TaskNotice;
use crate::app::task;
use crate::app::task::TaskNoticePort;
use crate::app::task::update::{
    force_update_task_with_identity_and_note_applied, update_task_internal_with_identity,
};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

/// The inputs `reject_task_recording` writes: the operator's note and optional
/// comment, the acting identity, whether a `blocked` task may be rejected, and
/// the answered triage history appended in the same store update.
struct RejectionRecord {
    note: String,
    comment: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    allow_blocked: bool,
    answers_reopening: bool,
    append_history: Vec<TaskHistoryEntry>,
}

pub fn reject_task(
    rt: &Host,
    id: &str,
    note: String,
    comment: Option<String>,
) -> Result<Task, OrbitError> {
    reject_task_with_identity(rt, id, note, comment, task::TaskUpdateIdentity::default())
}

/// Reject a task on the operator's answer to a decision request (`blocked` when
/// `allow_blocked` is true, otherwise `proposed`, `review`, `backlog`, or
/// `in-progress`). The answer holds the task's write lock from its status check
/// through this write, so the status written here is the one validated.
///
/// `answered` is written in the same store update as the status, so an
/// interruption leaves either neither or both. The returned effects close
/// the task's pull requests and must run after the caller releases the
/// task lock; a forge call is not part of the answer's atomic write.
pub(crate) fn reject_task_for_decision(
    rt: &Stored,
    id: &str,
    note: String,
    comment: Option<String>,
    allow_blocked: bool,
    answers_reopening: bool,
    answered: Vec<TaskHistoryEntry>,
) -> Result<DeferredApprovalEffects, OrbitError> {
    let (task, previous_status, reason) = reject_task_recording(
        rt,
        id,
        RejectionRecord {
            note,
            comment,
            agent: None,
            model: None,
            allow_blocked,
            answers_reopening,
            append_history: answered,
        },
    )?;
    Ok(DeferredApprovalEffects::after_rejection(
        previous_status,
        task,
        reason,
    ))
}

pub(crate) fn reject_task_with_identity(
    rt: &Host,
    id: &str,
    note: String,
    comment: Option<String>,
    identity: task::TaskUpdateIdentity,
) -> Result<Task, OrbitError> {
    reject_task_in_status(rt, id, note, comment, identity, false)
}

fn reject_task_in_status(
    rt: &Host,
    id: &str,
    note: String,
    comment: Option<String>,
    identity: task::TaskUpdateIdentity,
    allow_blocked: bool,
) -> Result<Task, OrbitError> {
    let answers_reopening = identity.is_operator();
    let (result, previous_status, reason) = reject_task_recording(
        rt.stored(),
        id,
        RejectionRecord {
            note,
            comment,
            agent: identity.agent,
            model: identity.model,
            allow_blocked,
            answers_reopening,
            append_history: Vec::new(),
        },
    )?;
    TaskNotice(rt.stored()).close_resident_status_line_for_ended_mandate(result.id.as_str());
    task::close_task_prs_after_transition(rt, previous_status, &result, Some(&reason));

    Ok(result)
}

/// Write the rejection with `record.append_history` in the same store
/// update and return the rejected task, the status it left and the
/// redacted reason. Pull-request closure is the caller's.
fn reject_task_recording(
    rt: &Stored,
    id: &str,
    record: RejectionRecord,
) -> Result<(Task, TaskStatus, String), OrbitError> {
    let RejectionRecord {
        note,
        comment,
        agent,
        model,
        allow_blocked,
        answers_reopening,
        append_history,
    } = record;
    rt.ensure_coordination_task_write_permitted()?;
    let (canonical_agent, canonical_model) = rt
        .base()
        .try_canonical_agent_model_identity(agent.as_deref(), model.as_deref())?;
    let actor = rt.base().actor().clone();
    let effective_label = effective_actor_label(
        &actor.label,
        canonical_agent.as_deref(),
        canonical_model.as_deref(),
    )?;
    let reason = note.trim();
    if reason.is_empty() {
        return Err(OrbitError::InvalidInput(
            "rejection note must not be empty".to_string(),
        ));
    }
    let reason = redact_all(reason);
    if comment
        .as_deref()
        .is_some_and(orbit_types::workflow::ResidentComment::is_resident_comment)
    {
        return Err(OrbitError::InvalidInput(
            "append resident records using a comment-only task update, \
                separately from lifecycle transitions"
                .into(),
        ));
    }
    let comment = comment.map(|value| redact_all(&value));
    let append_comments = build_task_comments(comment, effective_label.as_str())?;

    let answers_reopening = answers_reopening
        && !rt.base().decision_process_confined()
        && canonical_agent.is_none()
        && canonical_model.is_none()
        && !task::is_automation_actor(&effective_label);

    let (result, previous_status) = task::with_task_write_locked(rt, id, || {
        let task = task::get_task(rt, id)?;
        #[cfg(test)]
        apply_transition_read_hook(rt, id)?;
        if allow_blocked {
            let recovery = run_ownership_recovery_for_identity(
                rt.base().actor().kind,
                canonical_agent.as_deref(),
                canonical_model.as_deref(),
                actor.label.as_str(),
            );
            ensure_status_change_not_run_owned(rt, id, recovery)?;
        }
        let previous_status = task.status;
        let status_event = match task.status {
            TaskStatus::Proposed => "proposal_rejected",
            TaskStatus::Review => "review_rejected",
            TaskStatus::Backlog => "backlog_rejected",
            TaskStatus::InProgress => "in_progress_rejected",
            TaskStatus::Blocked if allow_blocked => "blocked_rejected",
            other => {
                return Err(OrbitError::InvalidInput(format!(
                    "task '{id}' is in status '{other}'; reject requires 'proposed', 'review', 'backlog', or 'in-progress'"
                )));
            }
        };
        let updated = rt.stores().task_records().update(
            id,
            StoreTaskUpdateParams {
                actor: effective_label.clone(),
                status: Some(TaskStatus::Rejected),
                status_event: Some(status_event.to_string()),
                status_note: Some(reason.clone()),
                append_history: append_history.clone(),
                append_comments: append_comments.clone(),
                expected_status: Some(vec![task.status]),
                answers_reopening,
                ..Default::default()
            },
        )?;
        Ok((updated, previous_status))
    })?;
    Ok((result, previous_status, reason))
}

/// A fixture's archive, as the operator.
#[cfg(feature = "test-support")]
pub fn archive_task_as_operator(rt: &Run, id: &str, force: bool) -> Result<(), OrbitError> {
    let identity = task::TaskUpdateIdentity {
        operator: true,
        ..Default::default()
    };
    archive_task_with_identity(rt, id, force, identity)
}

/// Archive a task in any status. A live local run must release the task
/// first unless an operator requests `force`, which records a forced archive.
pub(in crate::app::task) fn archive_task_with_identity(
    rt: &Run,
    id: &str,
    force: bool,
    identity: task::TaskUpdateIdentity,
) -> Result<(), OrbitError> {
    if force {
        return force_update_task_with_identity_and_note_applied(
            rt,
            id,
            TaskUpdateParams {
                status: Some(TaskStatus::Archived),
                ..Default::default()
            },
            identity,
            None,
        )
        .map(|_| ());
    }
    let recovery = run_ownership_recovery_for_identity(
        rt.base().actor().kind,
        None,
        None,
        rt.base().actor().label.as_str(),
    );
    ensure_status_change_not_run_owned(rt.stored(), id, recovery)?;
    // The preflight can go stale while a local run starts owning the
    // task. Re-read ownership under the task write lock and hold it
    // through the archive write, like `delete_task_guarded` does.
    task::with_task_write_locked(rt.stored(), id, || {
        #[cfg(test)]
        apply_transition_read_hook(rt.stored(), id)?;
        #[cfg(any(test, feature = "test-support"))]
        apply_transition_run_hook(rt.stored(), id)?;
        ensure_status_change_not_run_owned(rt.stored(), id, recovery)?;
        update_task_internal_with_identity(
            rt,
            id,
            TaskUpdateParams {
                status: Some(TaskStatus::Archived),
                ..Default::default()
            },
            identity,
        )
        .map(|_| ())
    })
}

pub fn delete_task(rt: &Stored, id: &str) -> Result<(), OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    let deleted = rt.stores().task_records().delete(id)?;
    if !deleted {
        return Err(OrbitError::not_found(NotFoundKind::Task, id.to_string()));
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn apply_transition_read_hook(rt: &Stored, id: &str) -> Result<(), OrbitError> {
    if let Some((hook_id, status)) = rt.transition_read_hook_status()
        && hook_id == id
    {
        rt.stores().task_records().update(
            id,
            StoreTaskUpdateParams {
                actor: rt.base().actor().label.clone(),
                status: Some(status),
                ..Default::default()
            },
        )?;
    }

    Ok(())
}

/// Test seam for the dashboard-archive ownership race: when the run hook
/// names `id`, insert a non-terminal local run owning it. The archive
/// path calls this after its outer pre-check and before its under-lock
/// recheck, so the recheck observes the lost race.
#[cfg(any(test, feature = "test-support"))]
pub(super) fn apply_transition_run_hook(rt: &Stored, id: &str) -> Result<(), OrbitError> {
    if let Some(hook_id) = rt.transition_run_hook_task()
        && hook_id == id
    {
        rt.stores().jobs().insert_job_run(
            "fixture",
            1,
            chrono::Utc::now(),
            Some(serde_json::json!({ "task_ids": [id] })),
            None,
        )?;
    }

    Ok(())
}

pub fn delete_task_guarded(rt: &Stored, id: &str, force: bool) -> Result<(), OrbitError> {
    let task = task::get_task(rt, id)?;
    ensure_task_delete_allowed(&task.id, task.status, force)?;
    #[cfg(test)]
    apply_transition_read_hook(rt, id)?;
    // The preflight can go stale while a transition owns the task lock.
    // Re-read eligibility under that lock and hold it through deletion.
    task::with_task_write_locked(rt, id, || {
        let task = task::get_task(rt, id)?;
        ensure_task_delete_allowed(&task.id, task.status, force)?;
        delete_task(rt, id)
    })
}

fn ensure_task_delete_allowed(id: &str, status: TaskStatus, force: bool) -> Result<(), OrbitError> {
    if force || matches!(status, TaskStatus::Proposed | TaskStatus::Rejected) {
        return Ok(());
    }

    Err(OrbitError::force_overridable_delete(
        status.to_string(),
        format!(
            "task '{id}' is in status '{status}'; use --force to delete tasks not in proposed or rejected status"
        ),
    ))
}
