//! The answer every merge needs: no delivered task is held.

use orbit_common::OrbitError;
use orbit_types::task::Task;
use orbit_types::workflow::DeliveryRefusal;

use crate::context::RunLifecycle;

/// Proof that no delivered task carried a hold when it was read. Whatever
/// sends a merge or moves the base branch to a candidate takes one, and only
/// [`clear_merge`] makes one, so nothing merges without asking. A hold set
/// after the read comes too late.
#[must_use]
pub struct MergeClearance(());

/// The tasks delivery run `run_id` carries: those its input records, and any
/// other task bound to it. A recorded task counts whatever it is bound to now,
/// and a bound one counts although the input leaves it out. A membership that
/// cannot be read refuses the merge, as a task that cannot be read does.
pub fn delivery_task_ids<H: RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
) -> Result<Vec<String>, OrbitError> {
    let unread = |detail: String| {
        tracing::warn!(%run_id, %detail, "a merge waits: its delivery could not be read");
        OrbitError::DeliveryRefused {
            cause: None,
            refusal: DeliveryRefusal::TaskHeld,
            message: format!(
                "the tasks of delivery run {run_id} could not be read directly before the merge, \
                 so a hold cannot be ruled out and nothing was merged: {detail}"
            ),
        }
    };
    let run = host
        .get_job_run(run_id)
        .map_err(|error| unread(error.to_string()))?
        .ok_or_else(|| unread("delivery run is unavailable".into()))?;
    let input = run
        .input
        .as_ref()
        .ok_or_else(|| unread("delivery input is unavailable".into()))?;
    let mut ids = Vec::new();
    if let Some(value) = input.get("task_ids") {
        let entries = value
            .as_array()
            .ok_or_else(|| unread("delivery task_ids is malformed".into()))?;
        for entry in entries {
            let id = entry
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| unread("delivery task_ids contains an invalid task".into()))?;
            if !ids.iter().any(|existing| existing == id) {
                ids.push(id.to_string());
            }
        }
    }
    if let Some(value) = input.get("task_id") {
        let id = value
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| unread("delivery task_id is malformed".into()))?;
        if !ids.iter().any(|existing| existing == id) {
            ids.push(id.to_string());
        }
    }
    if ids.is_empty() {
        return Err(unread("delivery has no recorded task membership".into()));
    }
    let bound = host
        .list_run_tasks(run_id)
        .map_err(|error| unread(error.to_string()))?;
    for task in bound {
        if !ids.contains(&task.id) {
            ids.push(task.id);
        }
    }
    Ok(ids)
}

/// Read each task again and clear the merge that delivers them, or refuse it
/// with the first hold found. Ask directly before the send, after every other
/// preparation. A task that cannot be read counts as held: nothing shows that
/// it is free, and the delivery goes on once a read shows that.
///
/// This is not a `completion.hold` rule: it records nothing, and releasing the
/// hold leaves every such rule in force.
pub fn clear_merge<H: RunLifecycle + ?Sized>(
    host: &H,
    task_ids: &[String],
) -> Result<MergeClearance, OrbitError> {
    if task_ids.is_empty() {
        return Err(OrbitError::InvalidInput(
            "a merge must name the tasks it delivers".into(),
        ));
    }
    for id in task_ids {
        let task = host
            .get_task(id)
            .map_err(|error| unread_task_refusal(id, &error))?;
        if let Some(refusal) = held_merge_refusal(&task) {
            return Err(refusal);
        }
    }
    Ok(MergeClearance(()))
}

/// The refusal a merge gets while task `id` cannot be read.
pub fn unread_task_refusal(id: &str, error: &OrbitError) -> OrbitError {
    tracing::warn!(task_id = %id, %error, "a merge waits: its task could not be read");
    OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::TaskHeld,
        message: format!(
            "task {id} could not be read directly before the merge, so a hold cannot be ruled \
             out and nothing was merged: {error}"
        ),
    }
}

/// The refusal a held task's merge gets, or `None` when it carries no hold.
pub fn held_merge_refusal(task: &Task) -> Option<OrbitError> {
    let hold = task.hold.as_ref()?;
    let id = &task.id;
    Some(OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::TaskHeld,
        message: format!(
            "task {id} is held, so nothing was merged: {} (until: {}; set by {}). Release the \
             hold with `orbit task update {id} --release-hold`",
            hold.reason, hold.until, hold.set_by
        ),
    })
}
