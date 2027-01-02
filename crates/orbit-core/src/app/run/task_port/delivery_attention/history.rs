use chrono::{DateTime, Utc};
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus, is_valid_orb_task_id};
use orbit_types::workflow::{
    JobRun, JobRunState, PR_AUTO_FIX_PUSHED_EVENT, PrAutoFixAttempt, PrAutoFixPush,
};

use crate::runtime::run_input::carried_task_ids;

pub(super) fn eligible(task: &Task) -> bool {
    task.status == TaskStatus::Review
        || (task.status == TaskStatus::Blocked && task.github_pr_number().is_some())
}

pub(super) fn latest_attempt(
    history: &[TaskHistoryEntry],
    pr_number: Option<&str>,
) -> Option<(PrAutoFixAttempt, DateTime<Utc>)> {
    let pr_number = pr_number?;
    history
        .iter()
        .filter_map(|entry| {
            let attempt = PrAutoFixAttempt::from_entry(entry)?;
            (attempt.pr_number == pr_number).then_some((attempt, entry.at))
        })
        .next_back()
}

pub(super) fn latest_push_at(
    history: &[TaskHistoryEntry],
    pr_number: Option<&str>,
) -> Option<DateTime<Utc>> {
    let pr_number = pr_number?;
    history
        .iter()
        .filter(|entry| entry.event == PR_AUTO_FIX_PUSHED_EVENT)
        .filter_map(|entry| {
            let push: PrAutoFixPush = serde_json::from_str(entry.note.as_deref()?).ok()?;
            (push.pr_number == pr_number).then_some(entry.at)
        })
        .max()
}

pub(super) fn single_task(run: &JobRun, task_id: &str) -> bool {
    let carried = run.input.as_ref().map(carried_task_ids).unwrap_or_default();
    // A nonempty string that is not a task id is malformed membership, not a
    // second task. Counting it here kept the merge classifier from naming it.
    let tasks = carried
        .iter()
        .filter(|id| is_valid_orb_task_id(id))
        .collect::<Vec<_>>();
    tasks.len() == 1 && tasks.iter().any(|id| *id == task_id)
}

pub(super) fn run_failed(run: &JobRun) -> bool {
    matches!(
        run.state,
        JobRunState::Failed | JobRunState::Timeout | JobRunState::Interrupted
    )
}
