//! Owner repair of references omitted by older follower handoffs.

use orbit_common::OrbitError;
use orbit_types::task::TaskStatus;

use crate::OrbitRuntime;
use crate::application::job::JobDrainPort;

/// Restore missing PR references on this owner's review tasks from accepted
/// follower handoffs, without changing claim or landing authority.
pub fn repair_missing_handoff_pr_refs(rt: &OrbitRuntime) -> Result<Vec<String>, OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    let boundary = crate::app::port::JobDrain(rt).owner_commit_boundary()?;
    let mut repaired = Vec::new();
    for task in rt.list_tasks_filtered(Some(TaskStatus::Review), None, None, None, None, None)? {
        if boundary.repair_missing_handoff_pr_ref(&task.id)? {
            repaired.push(task.id);
        }
    }
    Ok(repaired)
}
