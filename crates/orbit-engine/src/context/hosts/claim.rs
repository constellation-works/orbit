//! Trusted claim execution and owner-side handoff landing types.

/// The claim a claimed worker process executes, resolved once from the
/// process's role. An operator or drain-owner process has none.
///
/// It names only what the engine decides from: which run the worker is bound
/// to and which task its claim names. The worker invocation itself stays with
/// the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerClaim {
    /// The one run this worker executes.
    pub run_id: String,
    /// The task the claim names.
    pub task_id: String,
}

/// Trusted execution facts for one claimed distributed leaf [ORB-12616].
///
/// The runtime resolves every field from its own process worker binding and
/// the durable pull admission that created this run. Nothing here may come
/// from job input, activity payload or environment: an activity compares a
/// payload against this context, it never adopts one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimExecutionContext {
    /// Original owner-admitted selectors from the local durable receipt.
    pub footprint: Vec<String>,
    pub workspace_id: String,
    pub task_id: String,
    pub claim_id: String,
    /// Trusted execution machine, as the owner recorded it on the claim.
    pub machine_id: String,
    /// The one leaf run bound to this claim.
    pub run_id: String,
    /// Owner-resolved ship mode: `local` or `pr`.
    pub ship_mode: String,
    pub base_branch: String,
    pub landing_branch: String,
    /// Commands the owner requires this candidate to pass. Empty means no
    /// required check: the activity runs nothing and records that it did not.
    pub required_commands: Vec<String>,
}

/// What the owner store knows about one authorized handoff, handed to the
/// landing activity so it can observe the real world and decide [ORB-12499].
///
/// Everything here is owner-held state. The activity may not treat any of it as
/// proof that a merge happened; it exists so the activity knows exactly which
/// candidate to look for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffLandingContext {
    /// The current candidate-scoped landing authorization is an operator approval.
    pub operator_approved: bool,
    /// A dashboard approval answers only this hold, never other operator gates.
    pub approved_hold: Option<orbit_types::workflow::CompletionHold>,
    pub handoff_id: String,
    pub task_id: String,
    pub claim_id: String,
    /// The run that produced the handed-off candidate, which a required-check
    /// failure on its head is recorded against. Empty when unknown.
    pub producing_run_id: String,
    /// The accepted candidate: repository, branches, candidate/base revisions
    /// and delivery variant.
    pub candidate: orbit_types::workflow::handoff::HandoffCandidate,
    /// Whether the owner requires review of the exact handoff head even
    /// when landing could otherwise adopt a verified base-only update.
    pub security_state_review_required: bool,
    /// An external merge request this owner sent but never confirmed. It must
    /// be reconciled against real state before anything else happens.
    pub unresolved_merge_intent: Option<String>,
    /// The owner checkout the landing runs against. Never a follower path.
    pub workspace_path: std::path::PathBuf,
    /// [ORB-15677] The pull request's hosted checks the accepted review
    /// owed to the owner instead of running them. The landing merges only
    /// once each has passed on the pinned head.
    pub owed_hosted_checks: Vec<String>,
    /// [ORB-15956] This claim already is the one automatic repair of an
    /// earlier landing stop, or [ORB-16890] the task already returned to
    /// the backlog for a landing repair. A hosted check its candidate fails
    /// then stops for that requeue instead of asking for another repair.
    pub automatic_repair_spent: bool,
    /// The owner sweep opens no further automatic attempt for this handoff,
    /// so a stop that would wait behind a gate needs an operator's retry.
    pub automatic_retries_spent: bool,
    /// [ORB-23365] The owner's standing policy completes claimed handoffs
    /// (`workflow.distributed_completion = "done"`) right now, so the
    /// landing may reach `done` with nobody looking. `completion.hold`
    /// rules are evaluated before anything merges or lands only then:
    /// under the `review` policy every landing already had a person
    /// approve it, so nothing is held.
    pub owner_distributed_completion_done: bool,
    /// Other delivery pull requests Orbit recorded for this task (from task
    /// external refs, released claims, or earlier accepted handoffs), excluding
    /// this handoff's own pull request. Landing stops when any of these has
    /// already merged into `candidate.landing_branch`.
    pub earlier_recorded_pull_requests: Vec<u64>,
}

/// One durable step of a landing attempt, recorded by the owner store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffLandingStep {
    /// Persisted before the external merge call, so a lost reply is uncertainty
    /// the next attempt must reconcile rather than silently retry.
    PublishIntent { intent_id: String },
    /// The external state was read back: `merged` says what it actually shows.
    ResolveIntent { intent_id: String, merged: bool },
    /// Verified merge evidence permits the guarded `review -> done` transition.
    Complete,
    /// Durable evidence for a landing that must not proceed. `repairable`
    /// marks a candidate that conflicts with, or is stale against, the base
    /// it lands on [ORB-14261], or whose pull request fails a hosted check
    /// the candidate caused [ORB-15956]: the owner hands it to one automatic
    /// repair rather than leaving it in review. A check the candidate caused
    /// no longer takes this route; it requeues.
    Stop { repairable: bool },
    /// [ORB-16890] Durable evidence for a landing whose pull request fails a
    /// required check the candidate itself caused, whether or not an
    /// automatic repair was spent. The owner ends the claim and returns the
    /// task to the backlog with the candidate and this evidence, so the
    /// task's next run repairs that candidate, until its landing repair budget
    /// is spent and the task blocks.
    StopForRequeue,
}

/// A landing transition with the owner observation that justifies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffLandingUpdate {
    pub handoff_id: String,
    pub step: HandoffLandingStep,
    /// Read from the provider and the owner checkout by this activity, never
    /// copied from the worker's handoff payload. `None` where no candidate
    /// observation was possible, which the host refuses for any step that
    /// records a landing authority decision.
    pub observed: Option<orbit_types::workflow::handoff::HandoffCandidate>,
    /// What was observed, in the operator's words, recorded durably.
    pub evidence: String,
}
