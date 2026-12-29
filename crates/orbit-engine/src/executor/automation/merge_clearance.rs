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
/// with the first hold found. A task that cannot be read clears nothing.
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
        let task = host.get_task(id)?;
        if let Some(refusal) = held_merge_refusal(&task) {
            return Err(refusal);
        }
    }
    Ok(MergeClearance(()))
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
