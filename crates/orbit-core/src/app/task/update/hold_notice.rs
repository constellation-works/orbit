//! What a hold means for work that already moves, told to whoever sets it.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskStatus};

use crate::app::task;
use crate::runtime::Stored;

/// The notice a write that sets a hold answers with, or `None` when nothing of
/// the task runs or waits to merge.
pub(crate) fn task_hold_notice(rt: &Stored, task: &Task) -> Result<Option<String>, OrbitError> {
    let live_run = match task
        .job_run_id
        .as_deref()
        .filter(|_| rt.task_run_is_local(task))
    {
        Some(run_id) => rt
            .stores()
            .jobs()
            .get_job_run(run_id)?
            .filter(|run| !run.state.is_terminal()),
        None => None,
    };
    let moving = if let Some(run) = live_run {
        format!("run {} goes on until its merge and waits there", run.run_id)
    } else if let Some(claim) = task::inspect_task_execution_claims(rt, &task.id)?
        .into_iter()
        .find(|claim| claim.claim.phase.protects_footprint())
    {
        format!(
            "claim {} goes on until its merge and waits there",
            claim.claim.claim_id
        )
    } else if task.status == TaskStatus::Review {
        "its delivery is not merged while the hold stands".to_string()
    } else {
        return Ok(None);
    };
    Ok(Some(format!(
        "task '{}' is held: {moving}. Orbit reads the hold one last time directly before it \
         sends a merge, so a hold set after that read comes too late. It stops no merge that \
         someone makes on the forge, such as GitHub's automatic merge",
        task.id
    )))
}

/// `error`, with who can change the hold when an execution claim protects the
/// task: under a claim that is the operator alone.
pub(crate) fn claimed_hold_refusal(rt: &Stored, id: &str, error: OrbitError) -> OrbitError {
    let claimed = task::inspect_task_execution_claims(rt, id).is_ok_and(|claims| {
        claims
            .iter()
            .any(|claim| claim.claim.phase.protects_footprint())
    });
    match error {
        OrbitError::InvalidInput(reason) if claimed => OrbitError::InvalidInput(format!(
            "{reason}. Under an execution claim only the operator can set or release the hold, \
             with nothing else in the same command; ask the operator"
        )),
        error => error,
    }
}
