use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::{Display, Formatter};
use std::str::FromStr;

use crate::identity::OrbitId;
use crate::workflow::JobRunStateError;

/// Shipped delivery leaf that publishes a task through a pull request.
pub const TASK_PR_PIPELINE_JOB: &str = "task_pr_pipeline";

/// Shipped delivery leaf that lands a task on the local base branch.
pub const TASK_LOCAL_PIPELINE_JOB: &str = "task_local_pipeline";

/// Claimed delivery leaf a pull drain runs to publish through a pull request.
pub const TASK_CLAIMED_PR_PIPELINE_JOB: &str = "task_claimed_pr_pipeline";

/// Claimed delivery leaf a pull drain runs to land on the local base branch.
pub const TASK_CLAIMED_LOCAL_PIPELINE_JOB: &str = "task_claimed_local_pipeline";

/// Owner-local job that lands an authorized handoff.
pub const TASK_LANDING_PIPELINE_JOB: &str = "task_landing_pipeline";

/// Shipped workspace auto drain job. Run records persist this string.
pub const WORKSPACE_AUTO_PIPELINE_JOB: &str = "workspace_auto_pipeline";

/// Shipped workspace pull drain job. Run records persist this string.
pub const WORKSPACE_PULL_PIPELINE_JOB: &str = "workspace_pull_pipeline";

/// Shipped task auto (ship) pipeline job. Run records persist this string.
pub const TASK_AUTO_PIPELINE_JOB: &str = "task_auto_pipeline";

/// Shipped task gate pipeline job. Run records persist this string.
pub const TASK_GATE_PIPELINE_JOB: &str = "task_gate_pipeline";

/// Shipped task pilot pipeline job. Run records persist this string.
pub const TASK_PILOT_PIPELINE_JOB: &str = "task_pilot_pipeline";

/// Shipped `implement_one` step id. Run records persist this string.
pub const IMPLEMENT_ONE_STEP_ID: &str = "implement_one";

/// Shipped `sync_base` step id. Run records persist this string.
pub const SYNC_BASE_STEP_ID: &str = "sync_base";

/// Shipped `complete_pr` step id. Run records persist this string.
pub const COMPLETE_PR_STEP_ID: &str = "complete_pr";

/// Shipped `complete_reviewed_pr` step id. Run records persist this string.
pub const COMPLETE_REVIEWED_PR_STEP_ID: &str = "complete_reviewed_pr";

/// Step id the shipped delivery jobs give their worktree setup. Run records
/// persist this string.
pub const WORKTREE_STEP_ID: &str = "worktree";

/// Deterministic action that sets up a delivery worktree. It is not a step
/// id: the shipped jobs run it as step [`WORKTREE_STEP_ID`].
pub const WORKTREE_SETUP_ACTION: &str = "worktree_setup";

/// Shipped `agent_implement` activity. Run records persist this string.
pub const AGENT_IMPLEMENT_ACTIVITY: &str = "agent_implement";

/// Internal read-only turn to fill missing PR evidence.
pub const PR_EVIDENCE_ACTIVITY: &str = "pr_evidence_followup";

/// Shipped `agent_review_repair` activity. Run records persist this string.
pub const AGENT_REVIEW_REPAIR_ACTIVITY: &str = "agent_review_repair";

/// Shipped `pr_conflict_recovery` activity. Run records persist this string.
pub const PR_CONFLICT_RECOVERY_ACTIVITY: &str = "pr_conflict_recovery";

/// Shipped `step_failure_recovery` activity. Run records persist this string.
pub const STEP_FAILURE_RECOVERY_ACTIVITY: &str = "step_failure_recovery";

/// Shipped `task_pilot` activity. Run records persist this string.
pub const TASK_PILOT_ACTIVITY: &str = "task_pilot";

/// The drain jobs: the owner's workspace auto drain and a replica's pull drain.
pub const DRAIN_JOBS: &[&str] = &[WORKSPACE_AUTO_PIPELINE_JOB, WORKSPACE_PULL_PIPELINE_JOB];

/// Leaf definitions that only a claim may run; each claimed leaf is a whole
/// delivery.
pub const CLAIMED_DELIVERY_LEAF_JOBS: &[&str] = &[
    TASK_CLAIMED_LOCAL_PIPELINE_JOB,
    TASK_CLAIMED_PR_PIPELINE_JOB,
];

/// The four shipped delivery leaves: the PR and local leaves, owned or claimed.
pub const DELIVERY_LEAF_JOBS: &[&str] = &[
    TASK_PR_PIPELINE_JOB,
    TASK_LOCAL_PIPELINE_JOB,
    TASK_CLAIMED_PR_PIPELINE_JOB,
    TASK_CLAIMED_LOCAL_PIPELINE_JOB,
];

/// Id prefix shared by claimed delivery leaves. Callers that historically
/// matched claimed leaves by prefix keep doing so through this constant.
pub const CLAIMED_DELIVERY_LEAF_PREFIX: &str = "task_claimed_";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "snake_case")]
pub enum JobTargetType {
    #[default]
    #[cfg_attr(feature = "clap", value(name = "activity", alias = "activity"))]
    Activity,
    #[cfg_attr(feature = "clap", value(name = "job", alias = "job"))]
    Job,
}

impl Display for JobTargetType {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            JobTargetType::Activity => write!(f, "activity"),
            JobTargetType::Job => write!(f, "job"),
        }
    }
}

impl FromStr for JobTargetType {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "activity" => Ok(JobTargetType::Activity),
            "job" => Ok(JobTargetType::Job),
            other => Err(format!("unknown job target type: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "snake_case")]
pub enum JobScheduleState {
    Enabled,
    Disabled,
}

impl Display for JobScheduleState {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            JobScheduleState::Enabled => write!(f, "enabled"),
            JobScheduleState::Disabled => write!(f, "disabled"),
        }
    }
}

impl FromStr for JobScheduleState {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "enabled" | "active" => Ok(JobScheduleState::Enabled),
            "disabled" | "deleted" | "paused" => Ok(JobScheduleState::Disabled),
            other => Err(format!("unknown job state: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "snake_case")]
pub enum JobRunState {
    Pending,
    Running,
    Success,
    Failed,
    Timeout,
    /// Execution was skipped; terminal like other completed outcomes.
    Skipped,
    /// Transient state emitted while the engine is sleeping between retry attempts.
    Retrying,
    /// Run was explicitly cancelled by the user before it completed.
    Cancelled,
    /// Run was orphaned: its owner process died (crash, SIGKILL, host reboot)
    /// without finalizing the run. Terminal for finalization purposes, but the
    /// run's persisted step checkpoints can seed a resumed follow-up run
    /// (ORB-10002).
    Interrupted,
    /// Delivery ended awaiting external review evidence. Receipt starts a
    /// fresh review; this run is terminal and must not trigger failure recovery.
    /// A host-manager stop (`operator_stopped`) is also this state: it is not
    /// a product failure, and it can be resumed.
    Held,
}

impl JobRunState {
    /// Returns true if this state cannot be overwritten by a later finalization.
    pub fn is_terminal(self) -> bool {
        match self {
            Self::Success
            | Self::Failed
            | Self::Timeout
            | Self::Skipped
            | Self::Cancelled
            | Self::Interrupted
            | Self::Held => true,
            Self::Pending | Self::Running | Self::Retrying => false,
        }
    }

    /// Validate and compute the next state for a given event.
    pub fn try_transition(self, event: RunEvent) -> Result<JobRunState, JobRunStateError> {
        // Terminal states reject all events
        if self.is_terminal() {
            return Err(JobRunStateError::Terminal { state: self, event });
        }

        match (self, event) {
            (Self::Pending, RunEvent::Start) => Ok(Self::Running),
            (Self::Pending, RunEvent::Cancel) => Ok(Self::Cancelled),
            // [ORB-10070] A queued run whose worker process died (or was never
            // claimed after a host reboot) is orphaned exactly like a running
            // run with a dead owner; reconcile finalizes both as interrupted.
            (Self::Pending, RunEvent::Interrupt) => Ok(Self::Interrupted),
            // Persisted runs sleeping between attempts still have an owner and
            // must accept operator cancellation and orphan reconciliation.
            (Self::Retrying, RunEvent::Cancel) => Ok(Self::Cancelled),
            (Self::Retrying, RunEvent::Interrupt) => Ok(Self::Interrupted),
            (Self::Running, RunEvent::Complete) => Ok(Self::Success),
            (Self::Running, RunEvent::Fail) => Ok(Self::Failed),
            (Self::Running, RunEvent::Timeout) => Ok(Self::Timeout),
            (Self::Running, RunEvent::Cancel) => Ok(Self::Cancelled),
            (Self::Running, RunEvent::Abandon) => Ok(Self::Failed),
            (Self::Running, RunEvent::Interrupt) => Ok(Self::Interrupted),
            (Self::Running, RunEvent::Hold) => Ok(Self::Held),
            _ => Err(JobRunStateError::Transition { state: self, event }),
        }
    }

    /// Validates that a step result state is one of the allowed write-once values.
    pub fn validate_step_state(self) -> Result<(), JobRunStateError> {
        match self {
            Self::Success
            | Self::Failed
            | Self::Timeout
            | Self::Skipped
            | Self::Cancelled
            | Self::Interrupted
            | Self::Held => Ok(()),
            state => Err(JobRunStateError::StepState { state }),
        }
    }
}

impl Display for JobRunState {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            JobRunState::Pending => write!(f, "pending"),
            JobRunState::Running => write!(f, "running"),
            JobRunState::Success => write!(f, "success"),
            JobRunState::Failed => write!(f, "failed"),
            JobRunState::Timeout => write!(f, "timeout"),
            JobRunState::Skipped => write!(f, "skipped"),
            JobRunState::Retrying => write!(f, "retrying"),
            JobRunState::Cancelled => write!(f, "cancelled"),
            JobRunState::Interrupted => write!(f, "interrupted"),
            JobRunState::Held => write!(f, "held"),
        }
    }
}

impl FromStr for JobRunState {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "pending" => Ok(JobRunState::Pending),
            "running" => Ok(JobRunState::Running),
            "success" => Ok(JobRunState::Success),
            "failed" => Ok(JobRunState::Failed),
            "timeout" => Ok(JobRunState::Timeout),
            "skipped" => Ok(JobRunState::Skipped),
            "retrying" => Ok(JobRunState::Retrying),
            "cancelled" => Ok(JobRunState::Cancelled),
            "interrupted" => Ok(JobRunState::Interrupted),
            "held" => Ok(JobRunState::Held),
            other => Err(format!("unknown job run state: {other}")),
        }
    }
}

/// [ORB-10965] Outcome of applying a `Start` event to a job run.
///
/// Scheduling is at-least-once, so the same queued run can be delivered to two
/// workers, or redelivered to the worker that already owns it. Start is
/// therefore idempotent *per owner*: exactly one caller is granted execution
/// authority, and a duplicate delivery from that same owner is a no-op rather
/// than a state-machine violation. A duplicate from a *different* owner is a
/// conflict — the incumbent keeps authority — and is reported separately so
/// the caller can distinguish it from a genuinely illegal transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobRunStartOutcome {
    /// This caller won the transition into `running` and owns execution.
    Started,
    /// The run had already been started by an equivalent owner. Nothing was
    /// written; the first Start still owns execution.
    AlreadyStarted,
    /// No run with the requested id exists.
    NotFound,
}

impl JobRunStartOutcome {
    /// True only for the single caller that won the transition. Every other
    /// outcome — including a same-owner redelivery — must not execute the run.
    pub fn owns_execution(self) -> bool {
        matches!(self, Self::Started)
    }
}

/// [ORB-11253] Outcome of a transactional pipeline-state mutation.
///
/// A run's state is one document that several writers touch: the engine
/// checkpoints steps and records child dispatches, and an operator sets run
/// controls. "Read it, change it, write it" loses whichever change landed in
/// between, and a run terminalizes on its own worker's schedule, so both the
/// decision and the write have to happen in one transaction. This is what that
/// combined operation answers; the two refusals write nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStateUpdate {
    /// The state was mutated and persisted.
    Updated,
    /// No run with the requested id exists in this workspace.
    NotFound,
    /// The run exists but has no persisted pipeline state yet.
    NoState,
}

/// Events that drive job run state transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEvent {
    Start,
    Complete,
    Fail,
    Timeout,
    Cancel,
    Abandon,
    /// Owner process died without finalizing the run (orphan reconciliation).
    Interrupt,
    /// A settled review is awaiting named external evidence.
    Hold,
}

impl Display for RunEvent {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            RunEvent::Start => write!(f, "start"),
            RunEvent::Complete => write!(f, "complete"),
            RunEvent::Fail => write!(f, "fail"),
            RunEvent::Timeout => write!(f, "timeout"),
            RunEvent::Cancel => write!(f, "cancel"),
            RunEvent::Abandon => write!(f, "abandon"),
            RunEvent::Interrupt => write!(f, "interrupt"),
            RunEvent::Hold => write!(f, "hold"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentRunError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub details: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentResponseEnvelope {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub status: String,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<AgentRunError>,
    #[serde(default)]
    #[serde(rename = "durationMs")]
    pub duration_ms: Option<u64>,
}

/// How a job run was submitted [ORB-12255].
///
/// Stored on the run's pipeline document and projected on every operator-facing
/// run JSON so MCP, CLI, and audit agree on provenance. Older runs have none.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobRunTriggerKind {
    Routine,
    Cli,
    Mcp,
    Child,
    /// Submitted from the `orbit web serve` dashboard [ORB-13016].
    Dashboard,
}

impl JobRunTriggerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Routine => "routine",
            Self::Cli => "cli",
            Self::Mcp => "mcp",
            Self::Child => "child",
            Self::Dashboard => "dashboard",
        }
    }
}

impl Display for JobRunTriggerKind {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JobRunTrigger {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Box<crate::identity::RecordActor>>,
    pub kind: JobRunTriggerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine: Option<String>,
    /// Cron slot of a scheduled routine fire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    /// Automation consumer that admitted a state-triggered routine run
    /// [ORB-13016].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumer: Option<String>,
    /// The condition fire that admitted a condition-triggered routine run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fire_id: Option<String>,
}

impl JobRunTrigger {
    pub fn cli() -> Self {
        Self::of_kind(JobRunTriggerKind::Cli)
    }

    pub fn mcp() -> Self {
        Self::of_kind(JobRunTriggerKind::Mcp)
    }

    pub fn child() -> Self {
        Self::of_kind(JobRunTriggerKind::Child)
    }

    pub fn dashboard() -> Self {
        Self::of_kind(JobRunTriggerKind::Dashboard)
    }

    /// A scheduled (cron) routine fire for `slot`.
    pub fn routine(name: impl Into<String>, slot: impl Into<String>) -> Self {
        Self {
            routine: Some(name.into()),
            slot: Some(slot.into()),
            ..Self::of_kind(JobRunTriggerKind::Routine)
        }
    }

    /// A run admitted by a state-triggered routine's automation `consumer`
    /// [ORB-13016]. It has no cron slot.
    pub fn state_routine(name: impl Into<String>, consumer: impl Into<String>) -> Self {
        Self {
            routine: Some(name.into()),
            consumer: Some(consumer.into()),
            ..Self::of_kind(JobRunTriggerKind::Routine)
        }
    }

    /// A run admitted by a condition routine's fire: its consumer and the
    /// fire's durable identity.
    pub fn condition_routine(
        name: impl Into<String>,
        consumer: impl Into<String>,
        fire_id: impl Into<String>,
    ) -> Self {
        Self {
            routine: Some(name.into()),
            consumer: Some(consumer.into()),
            fire_id: Some(fire_id.into()),
            ..Self::of_kind(JobRunTriggerKind::Routine)
        }
    }

    fn of_kind(kind: JobRunTriggerKind) -> Self {
        Self {
            actor: None,
            kind,
            routine: None,
            slot: None,
            consumer: None,
            fire_id: None,
        }
    }

    /// Value written on the v2 `run.started` audit event's `job_name`.
    pub fn audit_job_name(&self, job_name: &str) -> String {
        match self.kind {
            JobRunTriggerKind::Routine => {
                let name = self
                    .routine
                    .as_deref()
                    .filter(|name| !name.is_empty())
                    .unwrap_or(job_name);
                format!("routine:{name}")
            }
            JobRunTriggerKind::Mcp => format!("mcp:{job_name}"),
            JobRunTriggerKind::Child => format!("child:{job_name}"),
            JobRunTriggerKind::Cli => format!("cli:{job_name}"),
            JobRunTriggerKind::Dashboard => format!("dashboard:{job_name}"),
        }
    }
}

/// Per-step execution record stored in a step file inside the run bundle directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JobRunStep {
    /// Lock acquisition wait in the step; unknown for historical records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_wait_ms: Option<u64>,

    pub step_index: u32,
    pub target_type: JobTargetType,
    pub target_id: OrbitId,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<u64>,
    pub exit_code: Option<i32>,
    pub agent_response_json: Option<Value>,
    pub state: JobRunState,
    pub error_code: Option<String>,
    /// The typed step-failure code, parsed once where the step failure was
    /// ingested. Absent on records written before the typed code existed;
    /// those classify through the legacy marker fallback in
    /// `is_owner_route_unavailable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_code: Option<crate::workflow::StepFailureCode>,
    /// Additional delivery hold detail, absent on older steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_cause: Option<crate::workflow::HeldStepCause>,
    pub error_message: Option<String>,
}

impl JobRunStep {
    /// The step's typed failure code: the recorded
    /// [`StepFailureCode`](crate::workflow::StepFailureCode), or the
    /// legacy string `error_code` parsed at this read boundary for a
    /// record written before the typed field existed.
    #[must_use]
    pub fn typed_failure_code(&self) -> Option<crate::workflow::StepFailureCode> {
        self.failure_code.clone().or_else(|| {
            self.error_code
                .as_deref()
                .map(crate::workflow::StepFailureCode::parse)
        })
    }

    /// [`Self::typed_failure_code`], with a code-less record written before
    /// the typed canary code existed normalized from its historical
    /// `[image_not_seen]` message marker to
    /// [`StepFailureCode::ImageNotSeen`](crate::workflow::StepFailureCode::ImageNotSeen).
    /// A record carrying any code keeps that code.
    #[must_use]
    pub fn failure_code_with_legacy_markers(&self) -> Option<crate::workflow::StepFailureCode> {
        self.typed_failure_code().or_else(|| {
            crate::workflow::is_image_not_seen(None, self.error_message.as_deref())
                .then_some(crate::workflow::StepFailureCode::ImageNotSeen)
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct KnowledgeRunMetrics {
    pub raw_read_token_baseline: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_pack_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression_ratio: Option<f64>,
    /// Historical read-token counter. New traces no longer increment this
    /// (ORB-10828); the field remains so stored job runs keep deserializing.
    pub actual_fs_read_tokens_during_run: u64,
    /// Historical gauge. New traces leave this unset (ORB-10828).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub double_read_rate: Option<f64>,
    pub knowledge_pack_used: bool,
    #[serde(default)]
    pub knowledge_pack_unresolved_count: u32,
    pub total_llm_input_tokens: u64,
}

/// Build of the Orbit process that admitted or started a job run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrbitBuild {
    /// Package version embedded at compilation.
    pub version: String,
    /// Full source commit embedded at compilation; absent for source archives without Git.
    pub source_commit: Option<String>,
    /// Source checkout had uncommitted changes when compiled; ancestry is inconclusive.
    pub dirty: bool,
}

impl OrbitBuild {
    /// The commit this build came from, for people: the full commit, flagged
    /// when the build was dirty, or stated as unknown.
    #[must_use]
    pub fn source_label(&self) -> String {
        match (self.source_commit.as_deref(), self.dirty) {
            (Some(commit), false) => format!("commit {commit}"),
            (Some(commit), true) => format!(
                "commit {commit} (dirty build: uncommitted changes, so the binary may not match this commit)"
            ),
            (None, _) => "commit unknown (not built from a Git checkout)".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JobRun {
    /// Build at admission, replaced by the executing process on first start.
    /// Historical rows remain unknown; ordinary updates never rewrite this identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<OrbitBuild>,
    /// Immutable runtime identity at insertion; pre-existing rows remain unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executed_on: Option<crate::task::ExecutionLocation>,
    pub run_id: OrbitId,
    pub job_id: OrbitId,
    pub attempt: u32,
    pub state: JobRunState,
    pub scheduled_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<u64>,
    pub created_at: DateTime<Utc>,
    /// OS PID of the process that owns this run; set when the run transitions to `running`.
    /// Used to detect abandoned runs when the owning process has died.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Process start-time token captured alongside `pid` so reused PIDs are not
    /// mistaken for the original run owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_start_time: Option<String>,
    /// The original input passed to this run, persisted so retries can reconstruct state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// When this run is a retry, links back to the source run ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_source_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_metrics: Option<KnowledgeRunMetrics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_crew: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew_model: Option<String>,
    /// Step execution results; populated in-memory from step files and never serialized.
    #[serde(skip)]
    pub steps: Vec<JobRunStep>,
}

impl JobRun {
    /// [ORB-10965] Whether `pid` — paired with its process start-time identity
    /// token, so a reused PID is not mistaken for the original — is the owner
    /// already recorded on this run.
    ///
    /// Owner identity is the equivalence key for a duplicate `Start`. The
    /// `started_at` instant deliberately is not: every redelivery carries a
    /// fresh timestamp, and the incumbent's value stays authoritative.
    pub fn is_owned_by(&self, pid: u32, pid_start_time: Option<&str>) -> bool {
        self.pid == Some(pid) && self.pid_start_time.as_deref() == pid_start_time
    }

    /// When this run last moved: its finish, else its start, else its row's
    /// creation. The Rust counterpart of the store's recency order.
    pub fn recency_at(&self) -> DateTime<Utc> {
        self.finished_at
            .or(self.started_at)
            .unwrap_or(self.created_at)
    }
}

/// Whether `job` is one of the drain jobs ([`DRAIN_JOBS`]).
pub fn is_drain_job(job: &str) -> bool {
    DRAIN_JOBS.contains(&job)
}

/// Whether `job` is one of the owner's delivery leaves (PR or local).
pub fn is_owner_delivery_leaf_job(job: &str) -> bool {
    job == TASK_PR_PIPELINE_JOB || job == TASK_LOCAL_PIPELINE_JOB
}

/// Whether `job` is exactly one of the claimed delivery leaves.
pub fn is_claimed_delivery_leaf_job(job: &str) -> bool {
    CLAIMED_DELIVERY_LEAF_JOBS.contains(&job)
}

/// Whether `job` is exactly one of the four shipped delivery leaves.
pub fn is_delivery_leaf_job(job: &str) -> bool {
    DELIVERY_LEAF_JOBS.contains(&job)
}

/// Whether `job` is an owner delivery leaf or carries the claimed-leaf id
/// prefix ([`CLAIMED_DELIVERY_LEAF_PREFIX`]). Unlike [`is_delivery_leaf_job`]
/// this admits any `task_claimed_*` id, which the source-repair paths rely on.
pub fn is_delivery_leaf_job_by_claimed_prefix(job: &str) -> bool {
    is_owner_delivery_leaf_job(job) || job.starts_with(CLAIMED_DELIVERY_LEAF_PREFIX)
}
