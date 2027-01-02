//! The repairs other open pull requests run, which an auto-fix repair of the
//! same failure waits for instead of starting again.

use orbit_common::OrbitError;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{
    PrAutoFixLead, PrAutoFixLeadState, PrAutoFixLeadingRepair, pr_auto_fix_leads,
};

use crate::app::task;
use crate::runtime::{Run, Stored};

/// Run `op` while no other admission in this workspace can record a repair
/// that leads, so of several pull requests asking at once only one repairs.
pub(super) fn with_lead_lock<T>(
    rt: &Run,
    op: impl FnOnce() -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    let target = rt.base().paths().orbit_dir.join("tasks/pr-auto-fix-leads");
    orbit_common::fs::io::with_exclusive_file_lock(&target, "shared auto-fix repairs", op)
}

/// Every repair that can lead on an open task other than `task_ids`. A
/// task whose history cannot be read is passed over: it withholds a wait,
/// never a repair.
pub(super) fn other_leads(
    rt: &Stored,
    task_ids: &[String],
) -> Result<Vec<PrAutoFixLead>, OrbitError> {
    let mut leads = Vec::new();
    for listed in task::list_task_metadata(rt)? {
        if !matches!(
            listed.status,
            TaskStatus::InProgress | TaskStatus::Review | TaskStatus::Blocked
        ) || task_ids.contains(&listed.id)
        {
            continue;
        }
        match task::get_task_history(rt, &listed.id) {
            Ok(history) => leads.extend(pr_auto_fix_leads(&listed.id, &history)),
            Err(error) => tracing::warn!(
                target: "orbit.core.pr_auto_fix",
                task_id = %listed.id,
                %error,
                "a task's auto-fix repairs could not be read, so none of them is waited for"
            ),
        }
    }
    Ok(leads)
}

/// How far `repair` has come, from its task and run as they are now.
pub(super) fn lead_state(rt: &Stored, repair: &PrAutoFixLeadingRepair) -> PrAutoFixLeadState {
    let status = task::get_task(rt, &repair.task_id)
        .ok()
        .map(|task| task.status);
    let run = rt
        .stores()
        .jobs()
        .get_job_run(&repair.run_id)
        .ok()
        .flatten()
        .map(|run| run.state);
    PrAutoFixLeadState::of(status, run)
}
