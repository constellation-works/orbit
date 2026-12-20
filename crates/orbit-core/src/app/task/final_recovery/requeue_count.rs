//! The shared requeue bound's count, read by the planners that apply the bound.

use chrono::{Duration, Utc};
use orbit_common::OrbitError;

use super::{FINAL_RECOVERY_REQUEUED_EVENT, FINAL_RECOVERY_RESUMED_EVENT};
use crate::app::task;
use crate::app::task::blocked_recovery::BLOCKED_TASK_TRIAGE_RESUMED_EVENT;
use crate::runtime::Stored;

#[cfg(test)]
thread_local! {
    pub(in crate::app::task) static FAIL_REQUEUE_COUNT_READ: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Final-recovery requeues and resumes (and the retired blocked-task triage's) recorded in
/// the trailing `window`: the one count the requeue bound reads, shared
/// by every final-recovery planner. A caller that cannot
/// read it must not requeue or resume.
pub(crate) fn recent_requeues(
    rt: &Stored,
    task_id: &str,
    window: Duration,
) -> Result<usize, OrbitError> {
    #[cfg(test)]
    if FAIL_REQUEUE_COUNT_READ.with(|fail| fail.replace(false)) {
        return Err(OrbitError::Store(
            "injected requeue count read failure".to_string(),
        ));
    }
    let since = Utc::now() - window;
    Ok(task::get_task_history(rt, task_id)?
        .iter()
        .filter(|entry| {
            matches!(
                entry.event.as_str(),
                FINAL_RECOVERY_REQUEUED_EVENT
                    | FINAL_RECOVERY_RESUMED_EVENT
                    | BLOCKED_TASK_TRIAGE_RESUMED_EVENT
            ) && entry.at >= since
        })
        .count())
}
