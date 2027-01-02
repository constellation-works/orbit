//! The answer every merge needs: no delivered task is held.

use orbit_common::OrbitError;
use orbit_types::task::Task;
use orbit_types::workflow::{DeliveryRefusal, HeldStepCause};
use serde_json::Value;

use crate::context::RunLifecycle;

/// What every refusal for an unread delivery or task says of itself.
const UNREAD_LEAD: &str = "could not be read directly before the merge, so a hold cannot be \
                           ruled out and nothing was merged";

/// Proof that no delivered task carried a hold when it was read. Whatever
/// sends a merge or moves the base branch to a candidate takes one, and only
/// [`clear_merge`] makes one, so nothing merges without asking. A hold set
/// after the read comes too late.
#[must_use]
pub struct MergeClearance(());

/// Whether `message` is the refusal written when a task or delivery could not
/// be read before a merge.
///
/// A failed read and a standing hold share [`DeliveryRefusal::TaskHeld`]. The
/// typed cause is not stored on the run, so a later sentence distinguishes
/// them by this phrase, which only the unread refusals contain.
#[must_use]
pub fn delivery_stop_message_is_unread(message: &str) -> bool {
    message.contains(UNREAD_LEAD)
}

/// The tasks delivery run `run_id` carries: those its input records, and any
/// other task bound to it. A recorded task counts whatever it is bound to now,
/// and a bound one counts although the input leaves it out, as a custom
/// workflow that names its tasks under another key does. A membership that
/// cannot be read, or that is empty, refuses the merge, as a task that cannot
/// be read does.
pub fn delivery_task_ids<H: RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
) -> Result<Vec<String>, OrbitError> {
    let unread = |detail: &str| unread_delivery_refusal(run_id, detail);
    let run = host
        .get_job_run(run_id)
        .map_err(|error| unread(&error.to_string()))?
        .ok_or_else(|| unread("the run has no record on this host"))?;
    let mut ids = Vec::new();
    let mut add = |id: &str| {
        if !ids.iter().any(|existing| existing == id) {
            ids.push(id.to_string());
        }
    };
    let input = run.input.as_ref();
    if let Some(value) = input.and_then(|input| input.get("task_ids")) {
        let entries = value
            .as_array()
            .ok_or_else(|| unread("its recorded task_ids is malformed"))?;
        for entry in entries {
            add(recorded_task_id(entry)
                .ok_or_else(|| unread("its recorded task_ids contains an invalid task"))?);
        }
    }
    if let Some(value) = input.and_then(|input| input.get("task_id")) {
        add(recorded_task_id(value).ok_or_else(|| unread("its recorded task_id is malformed"))?);
    }
    let bound = host
        .list_run_tasks(run_id)
        .map_err(|error| unread(&error.to_string()))?;
    for task in &bound {
        add(&task.id);
    }
    if ids.is_empty() {
        return Err(unread("the run records no task and none is bound to it"));
    }
    Ok(ids)
}

fn recorded_task_id(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|id| !id.is_empty())
}

/// The refusal a merge gets while the tasks of delivery run `run_id` cannot be
/// read.
pub fn unread_delivery_refusal(run_id: &str, detail: &str) -> OrbitError {
    tracing::warn!(%run_id, %detail, "a merge waits: its delivery could not be read");
    OrbitError::DeliveryRefused {
        cause: Some(HeldStepCause::DeliveryUnread),
        refusal: DeliveryRefusal::TaskHeld,
        message: format!("the tasks of delivery run {run_id} {UNREAD_LEAD}: {detail}"),
    }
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
        cause: Some(HeldStepCause::DeliveryUnread),
        refusal: DeliveryRefusal::TaskHeld,
        message: format!("task {id} {UNREAD_LEAD}: {error}"),
    }
}

/// What `error` says could not be read, or `None` when it is not the refusal of
/// an unread task or delivery. Its typed cause decides, never its text.
pub fn unread_merge_refusal(error: &OrbitError) -> Option<&str> {
    match error {
        OrbitError::DeliveryRefused {
            cause: Some(HeldStepCause::DeliveryUnread),
            message,
            ..
        } => Some(message),
        _ => None,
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
