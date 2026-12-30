//! Why a published source is not an exact owner-local single-task execution.
//!
//! `job` decides it (source repair's identity check); `task` reads it when a
//! final-recovery requeue would preserve a publication the next run's
//! candidate resume then refuses.

/// The one owner-source identity predicate a published source failed, in the
/// order source repair checks them. Each refusal names its predicate, so an
/// operator can tell machine identity, input shape, pull and claim failures
/// apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnerSourceIdentityRefusal {
    /// This host has no automation machine identity to compare against.
    LocalIdentityMissing,
    /// The source is not a `task_pr_pipeline` delivery.
    JobKind,
    /// The source run records no executing machine, or another one.
    SourceMachine,
    /// The task's run binding names no machine, or another one.
    TaskMachine,
    /// The source ran a follower's claimed input.
    ClaimedInput,
    /// The source input is missing or does not carry exactly this task.
    TaskSet,
    /// The source run was admitted through a local pull.
    LocalPull,
    /// The task holds an execution claim.
    ExecutionClaim,
    /// The source pushed but recorded no authenticated `pr_open` checkpoint,
    /// so the next run's adoption has no pull request to resume. Not an
    /// identity predicate: only a requeue checks it.
    PrCheckpointMissing,
    /// Admission would look up another run or find conflicting preservation evidence.
    PublicationBinding,
}

impl OwnerSourceIdentityRefusal {
    /// Stable code recorded with a refused requeue. Persisted: never reword.
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::LocalIdentityMissing => "local_identity_missing",
            Self::JobKind => "job_kind",
            Self::SourceMachine => "source_machine",
            Self::TaskMachine => "task_machine",
            Self::ClaimedInput => "claimed_input",
            Self::TaskSet => "task_set",
            Self::LocalPull => "local_pull",
            Self::ExecutionClaim => "execution_claim",
            Self::PrCheckpointMissing => "pr_checkpoint_missing",
            Self::PublicationBinding => "publication_binding",
        }
    }

    /// What the failed predicate means, for refusal text.
    pub(crate) fn detail(self) -> &'static str {
        match self {
            Self::LocalIdentityMissing => "this host has no machine identity",
            Self::JobKind => "the source run is not a task PR pipeline delivery",
            Self::SourceMachine => "the source run did not execute on this machine",
            Self::TaskMachine => "the task's run binding names another machine",
            Self::ClaimedInput => "the source run executed a claimed follower input",
            Self::TaskSet => "the source run input does not carry exactly this task",
            Self::LocalPull => "the source run was admitted through a local pull",
            Self::ExecutionClaim => "the task holds an execution claim",
            Self::PrCheckpointMissing => "the source run pushed but opened no pull request",
            Self::PublicationBinding => "the source is not the unique current publication owner",
        }
    }
}

impl std::fmt::Display for OwnerSourceIdentityRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.code(), self.detail())
    }
}

/// What moves a task on when a requeue of its published run is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PublicationAct {
    /// The act in plain words, for a reader who has the task's buttons.
    pub(crate) act: &'static str,
    /// The same with the run, the refusal and the commands.
    pub(crate) route: String,
    /// When true, Orbit could not verify resumability without side effects,
    /// so the raised request should leave `recommended` unset instead of
    /// guessing.
    pub(crate) clear_recommendation: bool,
}

/// Side-effect-free verdict on whether `orbit job resume <run_id>` would be
/// admitted right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RunResumableCheck {
    /// Resume planning, lineage ownership and reused worktree checks pass.
    Resumable,
    /// Resume would be refused for this concrete reason.
    NotResumable(String),
    /// Resumability could not be checked without side effects (for example,
    /// a pending coordination commit or an unreadable store/definition).
    Unavailable(String),
}

/// How a task's bound run published through its own pipeline, for wait review.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipelineWaitPublication {
    /// The bound run is an exact owner-local single-task `task_pr_pipeline` run
    /// with an authenticated `pr_open` checkpoint.
    AuthenticatedPr { number: Option<u64> },
    /// The bound run recorded pipeline publication output (such as `push`),
    /// without an authenticated pipeline PR that a requeue can resume.
    Unresumable(Option<OwnerSourceIdentityRefusal>),
}
