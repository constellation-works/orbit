//! Recover a native worker that died after it started watching its
//! publication. Reuse ordinary orphan finalization and reservation cleanup,
//! then settle only from the authenticated publication and exact-head gates.

use orbit_common::OrbitError;
use orbit_common::fs::io::try_with_exclusive_file_lock;
use orbit_types::task::{
    DecisionGate, DecisionRequest, DecisionRequestState, Task, TaskHistoryEntry, TaskStatus,
    decision_requests_from_history,
};
use orbit_types::workflow::{JobRun, JobRunState, current_completion_hold};

use super::waiting::{native_completion, wait_path};
use crate::app::port::TaskJob;
use crate::app::task::{TaskPublicationPort, TaskRunReadPort};
use crate::runtime::Run;

/// A published native delivery at least entered completion. A matching
/// completion deadline comes from that step's own host checkpoint.
fn reached_completion(rt: &Run, run: &JobRun, task: &Task) -> Result<bool, OrbitError> {
    let Some(number) = task.github_pr_number() else {
        return Ok(false);
    };
    Ok(TaskJob(rt)
        .stored_run_state(&run.run_id)?
        .is_some_and(|state| {
            state.run_id == run.run_id
                && state.job_id == run.job_id
                && state.completion_deadlines.contains_key(number)
                && state.pipeline.get("pr_open").is_some_and(|output| {
                    output["pr_number"].as_str() == Some(number)
                        || output["pr_number"]
                            .as_u64()
                            .is_some_and(|recorded| number.parse() == Ok(recorded))
                })
        }))
}

pub(super) fn reconcile_completion_owner(rt: &Run, task: &Task) -> Result<bool, OrbitError> {
    let Some(run) = native_completion(rt, task)? else {
        return Ok(false);
    };
    let jobs = TaskJob(rt);
    if run.state != JobRunState::Running
        || !jobs.run_owner_stopped(&run)
        || !reached_completion(rt, &run, task)?
    {
        return Ok(false);
    }
    // An operator may still be in the forge call when the worker dies.
    // Orphan reconciliation repeats the process and provider checks.
    Ok(try_with_exclusive_file_lock(
        &wait_path(rt, &run.run_id),
        "recover delivery completion",
        || jobs.reconcile_delivery_owner(&run),
    )?
    .unwrap_or(false))
}

pub(super) fn interrupted_completion(rt: &Run, task: &Task) -> Result<bool, OrbitError> {
    let Some(run) = native_completion(rt, task)? else {
        return Ok(false);
    };
    Ok(
        matches!(run.state, JobRunState::Interrupted | JobRunState::Held)
            && reached_completion(rt, &run, task)?,
    )
}

/// The recorded completion hold or open operator decision that keeps `task`
/// from completing, whatever its merge proves.
pub(super) fn standing_hold(task: &Task, history: &[TaskHistoryEntry]) -> Option<String> {
    if let Some(hold) = current_completion_hold(task.status, history) {
        return Some(hold.summary());
    }
    open_decision(task, history)
}

/// The refusal an unanswered operator decision on `task` gives.
pub(super) fn open_decision(task: &Task, history: &[TaskHistoryEntry]) -> Option<String> {
    open_decision_where(task, history, |_| true)
}

/// [`standing_hold`] as the write that settles without a handoff asks it. A
/// blocked task's triage question does not count there: it asks how to get the
/// task going again, which its merged delivery answers.
pub(super) fn write_hold(task: &Task, history: &[TaskHistoryEntry]) -> Option<String> {
    if let Some(hold) = current_completion_hold(task.status, history) {
        return Some(hold.summary());
    }
    open_settlement_decision(task, history)
}

/// The operator decisions a merge leaves unanswered. An automatic triage
/// request asks how a blocked task should proceed, which its merge answers.
pub(super) fn open_settlement_decision(
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Option<String> {
    open_decision_where(task, history, |request| {
        task.status != TaskStatus::Blocked || request.gate != DecisionGate::BlockTriage
    })
}

fn open_decision_where(
    task: &Task,
    history: &[TaskHistoryEntry],
    counts: impl Fn(&DecisionRequest) -> bool,
) -> Option<String> {
    decision_requests_from_history(task, history, None, chrono::Utc::now())
        .iter()
        .any(|request| request.state == DecisionRequestState::Open && counts(request))
        .then(|| "an operator decision is still open".to_string())
}
