//! The explicit task-pilot request and its surface response.

use orbit_common::{OrbitError, TaskPilotRefusalCode};
use orbit_types::task::TaskStatus;
use serde::Serialize;
use std::fmt;

/// Why an explicit pilot submission was refused before any run was created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskPilotRefusal {
    /// The task is not `proposed` or `backlog`: it is admitted, in flight,
    /// finished or retired.
    UnsupportedStatus { task_id: String, status: TaskStatus },
    /// The task is assigned to a human crew: operator work no pilot assesses.
    HumanCrew { task_id: String, crew: String },
    /// A live pilot run already holds the task.
    PilotRunning { task_id: String, run_id: String },
    /// A live delivery run carries the task, so it is admitted or claimed.
    DeliveryRunning { task_id: String, run_id: String },
    /// This checkout is a replica (follower); the owner machine pilots.
    ReplicaCheckout { owner: String },
    /// The task carries `no-pilot`: an operator skipped its pilot, so only a
    /// forced request pilots it. (`no-diff-expected` / `no-diff-needed` are
    /// excluded only by the `task_pilot` routine, not explicit requests.)
    NoDiffTask { task_id: String, tag: String },
}

impl TaskPilotRefusal {
    /// The typed refusal code every surface reports.
    pub fn refusal_code(&self) -> TaskPilotRefusalCode {
        match self {
            Self::UnsupportedStatus { .. } => TaskPilotRefusalCode::UnsupportedStatus,
            Self::HumanCrew { .. } => TaskPilotRefusalCode::HumanCrew,
            Self::PilotRunning { .. } => TaskPilotRefusalCode::AlreadyRunning,
            Self::DeliveryRunning { .. } => TaskPilotRefusalCode::DeliveryRunning,
            Self::ReplicaCheckout { .. } => TaskPilotRefusalCode::ReplicaCheckout,
            Self::NoDiffTask { .. } => TaskPilotRefusalCode::NoDiffTask,
        }
    }

    /// Stable machine-readable token for the refusal.
    pub fn code(&self) -> &'static str {
        self.refusal_code().as_str()
    }
}

impl fmt::Display for TaskPilotRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedStatus { task_id, status } => write!(
                f,
                "task {task_id} has status `{status}`; only proposed, backlog, and review tasks may be repiloted. An operator can run `orbit task repilot {task_id}` on the owner once the task is in one of those statuses."
            ),
            Self::HumanCrew { task_id, crew } => write!(
                f,
                "task {task_id} is assigned to human crew {crew}: operator work the task pilot never assesses; reassign it to an agent crew first"
            ),
            Self::PilotRunning { task_id, run_id } => write!(
                f,
                "task {task_id} is already held by pilot run {run_id}; wait for it to finish or cancel it"
            ),
            Self::DeliveryRunning { task_id, run_id } => write!(
                f,
                "task {task_id} is admitted to delivery run {run_id}; wait for it to finish or cancel it"
            ),
            Self::NoDiffTask { task_id, tag } => write!(
                f,
                "task {task_id} is tagged `{tag}`: no pilot assesses it. An operator can pilot it anyway with `orbit task repilot {task_id} --force`"
            ),
            Self::ReplicaCheckout { owner } => write!(
                f,
                "this checkout is a replica of owner machine {owner}; run the pilot on the owner"
            ),
        }
    }
}

/// How an explicit pilot request differs from the ordinary one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PilotRequestMode {
    /// Force a full assessment even when the latest one could be re-checked.
    pub(crate) full: bool,
    /// Pilot a task tagged `no-pilot`, which an ordinary explicit request refuses
    /// (and in `task_pilot` routine runs, also `no-diff-expected` or its
    /// `no-diff-needed` alias). Only an operator surface sets it.
    pub(crate) force: bool,
}

/// A failed explicit pilot submission.
#[derive(Debug)]
pub enum TaskPilotSubmitError {
    /// The preflight refused the request; nothing was submitted.
    Refused(TaskPilotRefusal),
    /// Lookup or submission failed (an unknown task is `NotFound`).
    Runtime(OrbitError),
}

impl fmt::Display for TaskPilotSubmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refusal) => refusal.fmt(f),
            Self::Runtime(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for TaskPilotSubmitError {}

impl From<OrbitError> for TaskPilotSubmitError {
    fn from(error: OrbitError) -> Self {
        Self::Runtime(error)
    }
}

/// The one error mapping every surface uses: a refusal becomes
/// [`OrbitError::TaskPilotRefused`] carrying its stable code, and a runtime
/// error keeps its own kind (an unknown task stays `NotFound`).
impl From<TaskPilotSubmitError> for OrbitError {
    fn from(error: TaskPilotSubmitError) -> Self {
        match error {
            TaskPilotSubmitError::Refused(refusal) => {
                Self::task_pilot_refused(refusal.refusal_code(), refusal.to_string())
            }
            TaskPilotSubmitError::Runtime(error) => error,
        }
    }
}

/// The result of one explicit pilot submission, rendered by every surface.
///
/// `orbit.task.repilot` (CLI, MCP, remote) serializes it as is. The
/// dashboard's `POST /api/tasks/<id>/pilot` renders [`Self::dashboard_view`],
/// which publishes the same values under its own established names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskPilotSubmission {
    pub task_id: String,
    pub run_id: String,
    /// The submitted job. Published as `job_name` by the tool and as its
    /// alias `job_id` by the dashboard; both names are public contract.
    pub job_name: String,
    pub submitted_at: String,
    /// Whether the run waits for a concurrency slot. The dashboard publishes
    /// it as `state` (`queued` or `submitted`).
    pub queued: bool,
    /// One-based position among runs waiting for a concurrency slot.
    pub queue_position: Option<usize>,
}

impl TaskPilotSubmission {
    /// The dashboard's field names for this result.
    pub fn dashboard_view(&self) -> TaskPilotSubmissionDashboardView<'_> {
        TaskPilotSubmissionDashboardView {
            task_id: &self.task_id,
            job_id: &self.job_name,
            run_id: &self.run_id,
            state: if self.queued { "queued" } else { "submitted" },
            submitted_at: &self.submitted_at,
            queue_position: self.queue_position,
        }
    }
}

/// The dashboard's rendering of a [`TaskPilotSubmission`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskPilotSubmissionDashboardView<'a> {
    pub task_id: &'a str,
    /// Alias of [`TaskPilotSubmission::job_name`].
    pub job_id: &'a str,
    pub run_id: &'a str,
    /// `queued` or `submitted`, from [`TaskPilotSubmission::queued`].
    pub state: &'static str,
    pub submitted_at: &'a str,
    pub queue_position: Option<usize>,
}
