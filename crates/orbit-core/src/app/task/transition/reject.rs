use orbit_types::task::TaskHistoryEntry;

use super::*;
use crate::app::task;
use crate::application::task::TaskNoticePort;

/// The inputs `reject_task_recording` writes: the operator's note and optional
/// comment, the acting identity, whether a `blocked` task may be rejected, and
/// the answered triage history appended in the same store update.
struct RejectionRecord {
    note: String,
    comment: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    allow_blocked: bool,
    append_history: Vec<TaskHistoryEntry>,
    /// The triage decision was answered through an application consent.
    application_consent: bool,
}

pub fn reject_task(
    rt: &OrbitRuntime,
    id: &str,
    note: String,
    comment: Option<String>,
) -> Result<Task, OrbitError> {
    reject_task_with_identity(rt, id, note, comment, None, None)
}

/// Reject a `blocked` task on the operator's answer to its block-triage
/// decision. The public reject refuses `blocked`, but that request is
/// bound to the blocked status, so an offered reject option would never
/// settle. The answer holds the task's write lock from its status check
/// through this write, so the status written here is the one validated.
/// A live local run that still owns the task refuses the reject, as it
/// refuses the archive and requeue answers on the same request.
///
/// `answered` is written in the same store update as the status, so an
/// interruption leaves either neither or both. The returned effects close
/// the task's pull requests and must run after the caller releases the
/// task lock; a forge call is not part of the answer's atomic write.
pub(crate) fn reject_blocked_task_for_triage_decision(
    rt: &OrbitRuntime,
    id: &str,
    note: String,
    comment: Option<String>,
    answered: Vec<TaskHistoryEntry>,
    application_consent: bool,
) -> Result<DeferredApprovalEffects, OrbitError> {
    let (task, previous_status, reason) = reject_task_recording(
        rt,
        id,
        RejectionRecord {
            note,
            comment,
            agent: None,
            model: None,
            allow_blocked: true,
            append_history: answered,
            application_consent,
        },
    )?;
    Ok(DeferredApprovalEffects::after_rejection(
        previous_status,
        task,
        reason,
    ))
}

pub(crate) fn reject_task_with_identity(
    rt: &OrbitRuntime,
    id: &str,
    note: String,
    comment: Option<String>,
    agent: Option<String>,
    model: Option<String>,
) -> Result<Task, OrbitError> {
    reject_task_in_status(rt, id, note, comment, agent, model, false)
}

fn reject_task_in_status(
    rt: &OrbitRuntime,
    id: &str,
    note: String,
    comment: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    allow_blocked: bool,
) -> Result<Task, OrbitError> {
    let (result, previous_status, reason) = reject_task_recording(
        rt,
        id,
        RejectionRecord {
            note,
            comment,
            agent,
            model,
            allow_blocked,
            append_history: Vec::new(),
            application_consent: false,
        },
    )?;
    crate::app::port::TaskNotice(rt)
        .close_resident_status_line_for_ended_mandate(result.id.as_str());
    rt.close_task_prs_after_transition(previous_status, &result, Some(&reason));

    Ok(result)
}

/// Write the rejection with `record.append_history` in the same store
/// update and return the rejected task, the status it left and the
/// redacted reason. Pull-request closure is the caller's.
fn reject_task_recording(
    rt: &OrbitRuntime,
    id: &str,
    record: RejectionRecord,
) -> Result<(Task, TaskStatus, String), OrbitError> {
    let RejectionRecord {
        note,
        comment,
        agent,
        model,
        allow_blocked,
        append_history,
        application_consent,
    } = record;
    rt.ensure_coordination_task_write_permitted()?;
    let (canonical_agent, canonical_model) =
        rt.try_canonical_agent_model_identity(agent.as_deref(), model.as_deref())?;
    let actor = rt.actor().clone();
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

    let (result, previous_status) = rt.with_task_write_locked(id, || {
            let task = rt.get_task(id)?;
            #[cfg(test)]
            apply_transition_read_hook(rt, id)?;
            if allow_blocked {
                let recovery = run_ownership_recovery_for_identity(
                    rt.actor().kind,
                    canonical_agent.as_deref(),
                    canonical_model.as_deref(),
                    effective_label.as_str(),
                    application_consent,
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
                    ..Default::default()
                },
            )?;
            Ok((updated, previous_status))
        })?;
    Ok((result, previous_status, reason))
}

pub(crate) fn archive_task(rt: &OrbitRuntime, id: &str) -> Result<(), OrbitError> {
    task::update_task(
        rt,
        id,
        TaskUpdateParams {
            status: Some(TaskStatus::Archived),
            ..Default::default()
        },
    )
    .map(|_| ())
}

/// Archive a task in any status. A live local run must release the task
/// first unless the operator requests `force`, which records a forced archive.
pub fn archive_task_as_operator(
    rt: &OrbitRuntime,
    id: &str,
    force: bool,
) -> Result<(), OrbitError> {
    if force {
        return task::force_update_task_with_identity(
            rt,
            id,
            TaskUpdateParams {
                status: Some(TaskStatus::Archived),
                ..Default::default()
            },
            None,
            None,
        )
        .map(|_| ());
    }
    let recovery = run_ownership_recovery_for_identity(
        rt.actor().kind,
        None,
        None,
        rt.actor().label.as_str(),
        false,
    );
    ensure_status_change_not_run_owned(rt, id, recovery)?;
    // The preflight can go stale while a local run starts owning the
    // task. Re-read ownership under the task write lock and hold it
    // through the archive write, like `delete_task_guarded` does.
    rt.with_task_write_locked(id, || {
        #[cfg(test)]
        apply_transition_read_hook(rt, id)?;
        #[cfg(any(test, feature = "test-support"))]
        apply_transition_run_hook(rt, id)?;
        ensure_status_change_not_run_owned(rt, id, recovery)?;
        archive_task(rt, id)
    })
}

pub fn delete_task(rt: &OrbitRuntime, id: &str) -> Result<(), OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    let deleted = rt.stores().task_records().delete(id)?;
    if !deleted {
        return Err(OrbitError::not_found(NotFoundKind::Task, id.to_string()));
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn apply_transition_read_hook(rt: &OrbitRuntime, id: &str) -> Result<(), OrbitError> {
    if let Some((hook_id, status)) = rt.transition_read_hook_status()
        && hook_id == id
    {
        task::update_task(
            rt,
            id,
            TaskUpdateParams {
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
pub(super) fn apply_transition_run_hook(rt: &OrbitRuntime, id: &str) -> Result<(), OrbitError> {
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

pub fn delete_task_guarded(rt: &OrbitRuntime, id: &str, force: bool) -> Result<(), OrbitError> {
    let task = rt.get_task(id)?;
    ensure_task_delete_allowed(&task.id, task.status, force)?;
    #[cfg(test)]
    apply_transition_read_hook(rt, id)?;
    // The preflight can go stale while a transition owns the task lock.
    // Re-read eligibility under that lock and hold it through deletion.
    rt.with_task_write_locked(id, || {
        let task = rt.get_task(id)?;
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
