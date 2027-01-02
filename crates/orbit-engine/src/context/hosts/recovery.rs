//! Step and final recovery requests, admission, and decisions.

/// Schema version of the decision file a `step_failure_recovery` invocation
/// writes into its [`StepRecoveryDecisionSlot`].
pub const STEP_RECOVERY_DECISION_SCHEMA_VERSION: u32 = 1;

/// An exact publication whose completion worker is about to wait for checks.
pub struct CompletionPollWait<'a> {
    pub run_id: &'a str,
    pub task_id: &'a str,
    pub pr_number: u64,
    pub url: &'a str,
    pub head_branch: &'a str,
    pub head_sha: &'a str,
    pub base_branch: &'a str,
}

/// What one host-owned preparation or rebase recovery may certify: the
/// checkout, its candidate HEAD before rewriting, and the observed target
/// base. A preparation certifies these observations without rewriting HEAD;
/// conflict recovery fixes them before its provider runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseRecoveryAttemptScope {
    pub workspace_path: String,
    pub head_sha_before: String,
    pub target_base_sha: String,
}

/// The one `step_failure_recovery` invocation a decision slot is allocated
/// for: its run, failed step, failed attempt and assigned worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRecoveryDecisionRequest {
    pub run_id: String,
    pub failed_step_id: String,
    pub attempt: u32,
    pub workspace_path: String,
}

/// A host-allocated, run-local file one recovery invocation may write its
/// decision to [ORB-14152].
///
/// The engine holds the slot in memory between dispatch and read-back, so
/// neither the agent nor any store it can write selects the path or the
/// binding. The nonce is fresh per invocation, so a decision written for any
/// other invocation cannot name this one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRecoveryDecisionSlot {
    pub run_id: String,
    pub failed_step_id: String,
    pub attempt: u32,
    pub nonce: String,
    /// Canonical root of the assigned worktree the slot lives under.
    pub workspace_root: std::path::PathBuf,
    /// Absolute path of the decision file, beneath `workspace_root`.
    pub path: std::path::PathBuf,
}

/// What a verified decision file tells the executor to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepRecoveryVerdict {
    /// Make the single post-recovery attempt of the failed step.
    Retry,
    /// Recovery could not repair the failure; return the original failure.
    NotRecovered,
    /// Something outside the run blocks the step [ORB-14268]. The step fails
    /// as an agent-declared blocker, so final recovery is skipped and the
    /// failure handoff blocks the task with the decision's kind.
    ExternalBlocker,
}

impl StepRecoveryVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::NotRecovered => "not_recovered",
            Self::ExternalBlocker => "external_blocker",
        }
    }
}

/// The host's reading of one decision slot after its invocation completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepRecoveryDecisionRead {
    /// Nothing was written. The executor retries only when it observes a
    /// change since the failure [ORB-14268].
    Absent,
    /// A well-formed decision bound to exactly this invocation.
    Verified {
        verdict: StepRecoveryVerdict,
        reason: Option<String>,
        /// The declared blocker; present exactly when `verdict` is
        /// [`StepRecoveryVerdict::ExternalBlocker`].
        blocker: Option<orbit_types::workflow::AgentBlocker>,
    },
    /// Something is at the slot but it is not a decision for this invocation:
    /// malformed, oversized, a link or non-regular file, or bound to another
    /// run, step, attempt or nonce. It authorizes nothing.
    Invalid { diagnostic: String },
}

/// Who still owns the run whose completion observation failed.
///
/// Process ownership ignores a retry parent. A finished record is
/// [`Stopped`](CompletionOwnerLiveness::Stopped) only when the owner probe
/// confirms the recorded process is gone. A finished record whose owner probes
/// alive or unverifiable is [`ForeignLive`](CompletionOwnerLiveness::ForeignLive)
/// and is refused, even when its pid is this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionOwnerLiveness {
    /// This process is the running owner.
    ProcessOwned,
    /// The run has stopped. Observation may requeue an unchanged publication.
    Stopped,
    /// A live or unverifiable owner still holds the run: another process that
    /// has not finished, or a finished record whose owner is not confirmed
    /// gone. Observation must not rebind it.
    ForeignLive,
}

/// Facts already read from the published completion, before choosing retry,
/// requeue, or refusal. Candidate and validation flags are the caller's
/// checks; this type does not read git or receipts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedCompletionObservation {
    /// Whether this process still runs the record.
    pub liveness: CompletionOwnerLiveness,
    /// Head, branch and checkout still match the publication.
    pub candidate_unchanged: bool,
    /// Native validation receipts and the captured policy still match.
    pub validation_unchanged: bool,
    /// Present when review or completion policy differs from the capture.
    pub policy_change: Option<String>,
}

/// Host authentication of a published completion after a transient read failure.
/// Candidate, validation and captured review evidence must be checked before
/// returning an admitted variant. Refused evidence remains an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionObservationAdmission {
    /// Only observation is lost; retry once within the original deadline.
    Retry,
    /// The publication is intact but today's review obligations differ.
    /// Requeue through current-policy candidate recovery, without reusing gates.
    PolicyChanged { reason: String },
    /// The run has stopped and the publication is unchanged. Requeue it under
    /// current policy. This does not resume the dead worker and does not merge.
    Stopped { reason: String },
    /// This host cannot authenticate a published prefix.
    Unavailable,
}

/// [ORB-13907] What the engine asks a host before dispatching a job's final
/// recovery for a failed run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalRecoveryAdmissionRequest {
    pub task_id: String,
    /// Top-level step whose failure exhausted step recovery.
    pub failed_step_id: String,
    /// Base ref a `complete_no_diff` commit must be reachable from, when the
    /// run's worktree reported one.
    pub base_ref: Option<String>,
}

/// [ORB-13907] The host's answer to [`FinalRecoveryAdmissionRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalRecoveryAdmission {
    /// Recorded durably for the run; the hook may run, and never again.
    Admitted,
    /// The hook does not run; today's failure path does.
    Skipped { reason: String },
}

/// [ORB-13907] A final-recovery decision for the host to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalRecoveryApplication {
    pub task_id: String,
    pub failed_step_id: String,
    /// The decision as the engine will act on it: a `resume` here already
    /// names a valid step, and an invalid one arrives as `escalate`.
    pub decision: orbit_types::workflow::FinalRecoveryDecision,
    /// Whose fault the failure was: the agent's attribution, or the engine's
    /// from the triggering evidence for a decision it made itself.
    pub fault: orbit_types::workflow::FaultAttribution,
    /// Top-level index a `resume` reruns from. Durable step checkpoints at and
    /// after it are stale once the run goes back there.
    pub resume_step_index: Option<u32>,
    /// Successful host history checkpoints retained as provenance. These are
    /// engine-selected indices, never activity response fields; replay still
    /// reruns their actions and all validation/review after the resume point.
    pub preserved_steps: Vec<u32>,
    /// Engine-observed HEAD advance during this recovery dispatch. Never read
    /// from the recovery activity's response.
    pub repair_commit: Option<orbit_types::workflow::FinalRecoveryRepairCommit>,
    /// Refusal and instructions handed to a resumed step, persisted with the decision.
    pub resume_context: Option<orbit_types::workflow::FinalRecoveryResume>,
    /// The run's assigned worktree, where a `complete_no_diff` commit is
    /// resolved.
    pub workspace_path: std::path::PathBuf,
    /// Whether the run held `completion: done` authority.
    pub completion_done: bool,
    /// Set when the engine, not an agent, classified the failed step as
    /// transient infrastructure. The decision is then an `escalate` the host
    /// records as an infra block that a passing probe requeues.
    pub infrastructure: Option<orbit_types::workflow::TransientInfrastructure>,
    /// Set when the failed step was a read-only completion observation of a
    /// published candidate. A park the host applies for it ends the run
    /// `held` as `delivery_forge_observation_unavailable`, not `failed`, so
    /// the host must not offer a requeue that refuses a held source.
    pub completion_observation: bool,
}

/// [ORB-13907] What applying a final-recovery decision did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalRecoveryApplied {
    /// Recorded; the engine reruns from the decision's step.
    Resume,
    /// The task was settled (completed, rejected, archived, requeued, or
    /// handed to the claim settlement); the run ends without its
    /// `failure_activity`.
    Settled { outcome: String },
    /// The task is parked for a human — by the decision, by the applier's
    /// override, or because the applier refused it; the run's
    /// `failure_activity` follows.
    Escalated { outcome: String },
}

/// A pull-request repair the completion watcher asks to dispatch under
/// `--auto-fix`: the run, the bundle, and the exact head and blocker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrAutoFixRequest {
    pub run_id: String,
    pub task_ids: Vec<String>,
    pub pr_number: String,
    pub head_sha: String,
    pub blocker: orbit_types::workflow::PrAutoFixBlocker,
    /// The run's `allowed_crews`, which the repair crew's draw honours.
    pub allowed_crews: serde_json::Value,
    /// The failure the repair would be handed, when its log was read. The
    /// host records it with an admitted attempt, and compares it with the
    /// repairs other pull requests run.
    pub failure: Option<orbit_types::workflow::PrAutoFixHeadFailure>,
    /// The head cannot be refreshed onto a landed shared repair: it already
    /// contains the base, or its base update is spent.
    pub landed_repair_applied: bool,
}

/// What the host decided for a [`PrAutoFixRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrAutoFixAdmission {
    /// The ledger's decision, recorded under the primary task's lock when it
    /// admits.
    Decided {
        /// The watcher ledger decision.
        decision: orbit_types::workflow::PrAutoFixDecision,
        /// Source-repair reservations charged to the same PR budget.
        source_repairs: u32,
    },
    /// Another pull request's repair covers this failure. Nothing was
    /// admitted or recorded, and no budget was spent.
    Shared(orbit_types::workflow::PrAutoFixSharedRepair),
    /// No repair may run here, for this reason: no usable crew, or a host
    /// that does not own the task's record.
    Refused(String),
}

/// Choose the observation admission from evidence the caller has already read.
///
/// A stopped run with an unchanged candidate, validation and policy is
/// requeued. That is not a policy change and it does not grant a merge.
/// A process-owned run, including a retry descendant, retries once in the
/// worker. A changed candidate, changed validation, or a foreign live owner
/// is refused. A policy change keeps the current-policy requeue.
pub fn admit_published_completion_observation(
    facts: PublishedCompletionObservation,
) -> Result<CompletionObservationAdmission, &'static str> {
    if !facts.candidate_unchanged {
        return Err("completion candidate or checkout changed");
    }
    if !facts.validation_unchanged {
        return Err("native validation candidate or effective policy changed");
    }
    if let Some(reason) = facts.policy_change {
        return Ok(CompletionObservationAdmission::PolicyChanged { reason });
    }
    match facts.liveness {
        CompletionOwnerLiveness::ProcessOwned => Ok(CompletionObservationAdmission::Retry),
        CompletionOwnerLiveness::Stopped => Ok(CompletionObservationAdmission::Stopped {
            reason: "the published candidate, policy and validation are unchanged".to_string(),
        }),
        CompletionOwnerLiveness::ForeignLive => {
            Err("completion no longer belongs to this active owner")
        }
    }
}
