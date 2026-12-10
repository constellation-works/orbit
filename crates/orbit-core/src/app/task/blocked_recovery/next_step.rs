//! The next step for a task a failed run left `blocked`.
//!
//! `blocked` is a dead end for automation: the auto drain and `orbit run ship`
//! skip it until an operator acts. The history note names the failed run but
//! not what to do about it, so the task readout states the command.

use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::JobRunState;
use serde::Serialize;
use serde_json::{Value, json};

use super::readout::{blocking_run_id, current_block, is_escalation};
use crate::OrbitRuntime;
use crate::app::task::requeue::{BacklogReturnOverride, backlog_return_refused_locally};
use crate::app::task::{TaskPublicationPort, TaskRunReadPort};

/// The status events a run failure records when it blocks a task.
const RUN_BLOCK_EVENTS: [&str; 2] = ["workflow_run_failed", "workflow_run_interrupted"];

/// One registered tool call for a blocked-task next step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BlockedNextCall {
    /// Registered tool name (family name for family actions).
    pub tool: String,
    /// Complete known input; arguments needing operator judgment are omitted.
    pub input: Value,
    /// Arguments the operator must provide before calling the tool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String>,
}

/// What an operator can do about a task blocked by a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BlockedNextStep {
    /// The run that blocked the task.
    pub run_id: String,
    /// Set when that run can be resumed, so the failed work retries in place.
    pub resume_command: Option<String>,
    /// Registered tool call for `resume_command`, when that run can be resumed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume: Option<BlockedNextCall>,
    /// Returns the task to the queue for a fresh run.
    pub requeue_command: String,
    /// Registered tool call for `requeue_command`.
    pub requeue: BlockedNextCall,
}

/// Guidance for a `blocked` task, or `None` for any other status or a
/// block no run failure or final-recovery escalation caused. Reads the run
/// without reconciling it: a task read must not change state.
pub fn blocked_next_step(
    rt: &OrbitRuntime,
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
    let requeue_override = backlog_return_refused_locally(rt, task);
    let live_cancel = matches!(
        requeue_override,
        Some(BacklogReturnOverride::CancelLiveRun(_))
    );
    // A delivery held on a read-only forge observation resumes the run
    // that held, which may be a resume of the blocking run.
    let held_resume = if live_cancel {
        None
    } else {
        crate::app::port::TaskJob(rt)
            .held_forge_observation_resume(task)
            .ok()
            .flatten()
    };
    let resumable = !live_cancel
        && rt.task_run_is_local(task)
        && crate::app::port::TaskJob(rt)
            .observed_job_run(&run_id)
            .is_ok_and(|run| is_resumable(&run));
    let resume_run_id = held_resume.or_else(|| resumable.then(|| run_id.clone()));
    let resume_command = resume_run_id
        .as_ref()
        .map(|target| format!("orbit job resume {target}"));
    let resume = resume_run_id.map(|target| BlockedNextCall {
        tool: "orbit.run".into(),
        input: json!({"action": "resume", "id": target}),
        needs: Vec::new(),
    });
    let (requeue_command, requeue) = match requeue_override {
        Some(ref override_kind @ BacklogReturnOverride::CancelLiveRun(ref live_run_id)) => (
            override_kind.command(&task.id),
            BlockedNextCall {
                tool: "orbit.pipeline.cancel".into(),
                input: json!({"run_id": live_run_id, "confirm": true}),
                needs: Vec::new(),
            },
        ),
        Some(ref override_kind @ BacklogReturnOverride::DiscardCandidate) => (
            override_kind.command(&task.id),
            BlockedNextCall {
                tool: "orbit.task.recover".into(),
                input: json!({
                    "action": "requeue",
                    "id": task.id,
                    "discard_candidate": true,
                }),
                needs: vec!["reason".into()],
            },
        ),
        None => (
            format!("orbit task update {} --status backlog", task.id),
            BlockedNextCall {
                tool: "orbit.task.update".into(),
                input: json!({"id": task.id, "status": "backlog"}),
                needs: Vec::new(),
            },
        ),
    };
    Some(BlockedNextStep {
        run_id,
        resume_command,
        resume,
        requeue_command,
        requeue,
    })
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
