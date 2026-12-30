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
             hold if it still applies with `orbit task update {id} --release-hold` on the operator command line",
            hold.reason, hold.until, hold.set_by
        ),
    })
}
