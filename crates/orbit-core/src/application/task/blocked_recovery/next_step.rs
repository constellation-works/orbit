//! The next step for a task a failed run left `blocked`.
//!
//! `blocked` is a dead end for automation: the auto drain and `orbit run ship`
//! skip it until an operator acts. The history note names the failed run but
//! not what to do about it, so the task readout states the command.

use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::JobRunState;
use serde::Serialize;

use crate::OrbitRuntime;
use crate::application::task::TaskJobPort;

use super::readout::{blocking_run_id, current_block, is_escalation};

/// The status events a run failure records when it blocks a task.
const RUN_BLOCK_EVENTS: [&str; 2] = ["workflow_run_failed", "workflow_run_interrupted"];

/// What an operator can do about a task blocked by a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BlockedNextStep {
    /// The run that blocked the task.
    pub run_id: String,
    /// Set when that run can be resumed, so the failed work retries in place.
    pub resume_command: Option<String>,
    /// Returns the task to the queue for a fresh run.
    pub requeue_command: String,
}

impl OrbitRuntime {
    /// Guidance for a `blocked` task, or `None` for any other status or a
    /// block no run failure or final-recovery escalation caused. Reads the run without reconciling it: a
    /// task read must not change state.
    pub fn blocked_next_step(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Option<BlockedNextStep> {
        if task.status != TaskStatus::Blocked {
            return None;
        }
        let entry = current_block(history)?;
        if !RUN_BLOCK_EVENTS.contains(&entry.event.as_str()) && !is_escalation(entry) {
            return None;
        }
        let run_id = blocking_run_id(entry)
            .map(str::to_string)
            .or_else(|| task.job_run_id.clone())?;
        let requeue_override = self.backlog_return_refused_locally(task);
        let live_cancel = requeue_override
            .as_deref()
            .is_some_and(|cmd| cmd.starts_with("orbit run cancel "));
        // A delivery held on a read-only forge observation resumes the run
        // that held, which may be a resume of the blocking run.
        let held_resume = if live_cancel {
            None
        } else {
            crate::app::port::TaskJob(self)
                .held_forge_observation_resume(task)
                .ok()
                .flatten()
        };
        let resumable = !live_cancel
            && self.task_run_is_local(task)
            && crate::app::port::TaskJob(self)
                .observed_job_run(&run_id)
                .is_ok_and(|run| is_resumable(&run));
        let resume_command = held_resume
            .map(|held| format!("orbit job resume {held}"))
            .or_else(|| resumable.then(|| format!("orbit job resume {run_id}")));
        Some(BlockedNextStep {
            run_id,
            resume_command,
            requeue_command: requeue_override
                .unwrap_or_else(|| format!("orbit task update {} --status backlog", task.id)),
        })
    }
}

fn is_resumable(run: &orbit_types::workflow::JobRun) -> bool {
    matches!(
        run.state,
        JobRunState::Failed | JobRunState::Timeout | JobRunState::Interrupted
    ) || orbit_types::workflow::is_operator_stopped(
        run.state,
        run.steps.last().and_then(|step| step.error_code.as_deref()),
    )
}
