use orbit_common::OrbitError;
use orbit_store::contract::KeptClaimCandidate;
use std::path::Path;

use crate::context::hosts::{
    ClaimExecutionContext, HandoffLandingContext, HandoffLandingUpdate, PrAutoFixAdmission,
    PrAutoFixRequest, ReviewLandingRequest, ReviewReleaseRequest, ReviewReportCorrectionRequest,
    ReviewerInvocationRequest, StepRecoveryDecisionRead, StepRecoveryDecisionRequest,
    StepRecoveryDecisionSlot,
};

/// Review and delivery gates: step-recovery decisions, source repair
/// and pull-request admissions, review landings, handoff landings, and claim
/// handoff records.
pub trait ReviewGate: Send + Sync {
    // ── Step-recovery hooks [ORB-11332] ────────────────────────────────

    /// Allocate the run-local file one `step_failure_recovery` invocation
    /// writes its decision to, beneath the assigned worktree's scratch
    /// directory [ORB-14152]. Hosts without the capability return `Ok(None)`:
    /// the invocation runs without a slot and keeps the legacy admission, one
    /// post-recovery attempt whenever recovery completes. An error refuses
    /// the recovery before its provider launches.
    fn allocate_step_recovery_decision(
        &self,
        request: &StepRecoveryDecisionRequest,
    ) -> Result<Option<StepRecoveryDecisionSlot>, OrbitError>;
    /// Read back and verify the decision a completed invocation left in
    /// `slot`. An error means the slot could not be read and authorizes no
    /// post-recovery attempt.
    fn read_step_recovery_decision(
        &self,
        slot: &StepRecoveryDecisionSlot,
    ) -> Result<StepRecoveryDecisionRead, OrbitError>;
    /// Revalidate the live owner immediately before a recovery hook asks the
    /// host process to mutate Git metadata. Agent subprocesses cannot confer
    /// this authority through their response payload.
    fn validate_step_recovery_mutation(
        &self,
        run_id: &str,
        step_id: &str,
        task_ids: &[String],
        workspace_path: &Path,
    ) -> Result<(), OrbitError>;
    /// The immutable source-repair admission on this run, if any. Hosts that
    /// cannot admit this recovery return none without requiring run storage.
    fn source_repair_admission(
        &self,
        run_id: &str,
    ) -> Result<Option<orbit_types::workflow::SourceRepairAdmission>, OrbitError>;
    /// Authenticate an owner-local publication preserved by final recovery.
    fn owner_published_candidate(
        &self,
        task_id: &str,
        source_run_id: Option<&str>,
    ) -> Result<Option<orbit_types::workflow::SourceRepairBinding>, OrbitError>;
    /// Read publication authority from this run's successful host adoption.
    fn owner_publication_binding(
        &self,
        run_id: &str,
    ) -> Result<Option<orbit_types::workflow::SourceRepairBinding>, OrbitError>;
    /// Recheck the durable operator admission and exact source/scope before
    /// applying a cancelled owner's published candidate. Other hosts refuse.
    fn validate_source_repair(&self, run_id: &str) -> Result<(), OrbitError>;
    /// The exact retained final-recovery edits the run's admission binds,
    /// reread from the source's checkout and checked against the bound
    /// digest after revalidating the admission. `None` when it binds none.
    fn source_repair_retained_patch(&self, run_id: &str) -> Result<Option<Vec<u8>>, OrbitError>;
    /// Admit one `--auto-fix` repair of a pull request's failed required
    /// checks or merge conflict before any agent runs. The host draws the
    /// run's repair crew from `workflow.purpose_crews.auto_fix` (the low
    /// complexity pool while that purpose is unset) and decides the
    /// request against the pull request's durable ledger under the primary
    /// task's lock, recording an admitted attempt in the same critical
    /// section. A failure outside its candidate that another pull request on
    /// the same base is already repairing is answered with that repair
    /// instead, decided under one lock for the workspace so a repair other
    /// pull requests may wait for is recorded before any of them asks.
    fn admit_pr_auto_fix(
        &self,
        request: &PrAutoFixRequest,
    ) -> Result<PrAutoFixAdmission, OrbitError>;

    /// Atomically reserve one authenticated unchanged-head CI retry.
    /// A handoff also rechecks its current claim and landing authority.
    fn admit_ci_rerun(
        &self,
        task_ids: &[String],
        handoff_id: Option<&str>,
        plan: &orbit_types::workflow::CiRerunPlan,
        now_ms: u64,
    ) -> Result<orbit_types::workflow::CiRerunAdmission, OrbitError>;

    /// Atomically claim the one second send under the same owner authority as
    /// the reservation. Hosts without a durable admission lock refuse it.
    fn claim_ci_rerun_second_send(
        &self,
        _task_ids: &[String],
        _handoff_id: Option<&str>,
        _plan: &orbit_types::workflow::CiRerunPlan,
        _now_ms: u64,
    ) -> Result<bool, OrbitError> {
        Ok(false)
    }

    /// Reserve the cumulative infrastructure rerun before mutation, under the
    /// owner task lock. Hosts without a durable ledger refuse by default.
    fn admit_pr_infrastructure(
        &self,
        _execution: &str,
        _task_ids: &[String],
        _evidence: &orbit_types::workflow::PrInfrastructureEvidence,
    ) -> Result<orbit_types::workflow::PrInfrastructureAdmission, OrbitError>;

    /// Recheck current accepted handoff authority/native evidence and reserve
    /// its base update under the same owner lock. Generic hosts refuse.
    fn admit_handoff_base_update(
        &self,
        _handoff_id: &str,
        _request: &orbit_types::workflow::PrBaseUpdateReservation,
    ) -> Result<orbit_types::workflow::PrBaseUpdateAdmission, OrbitError>;

    /// Reserve the one cumulative provider base update under the owning task
    /// lock. A host without durable owner admission cannot mutate.
    fn admit_pr_base_update(
        &self,
        _task_ids: &[String],
        _request: &orbit_types::workflow::PrBaseUpdateReservation,
    ) -> Result<orbit_types::workflow::PrBaseUpdateAdmission, OrbitError>;

    /// [ORB-26860] Merge the base branch tip into this run's own open
    /// delivery pull request as one conflict-free merge commit, through
    /// the host's one refresh operation (the one behind `orbit.workflow`
    /// action `refresh`). Called only after the run reserved the PR's
    /// base update. A conflict answers its paths; every refusal changes
    /// nothing. Hosts without the operation refuse.
    fn refresh_delivery_pull_request(
        &self,
        _request: &orbit_types::workflow::DeliveryRefreshRequest,
    ) -> Result<orbit_types::workflow::PullRequestRefreshOutcome, OrbitError>;

    /// Read the successful refresh heads linking the reported head back
    /// to the publication for this task and PR, newest first. An empty
    /// vector provides no authority to move the delivery pin.
    fn audited_delivery_refreshes(
        &self,
        task_id: &str,
        pr_number: &str,
        head_branch: &str,
        base_branch: &str,
        published: &str,
        reported: &str,
    ) -> Result<Vec<String>, OrbitError>;

    // ── Before-PR review coverage [ORB-11333] ───────────────────────────

    /// Check the authenticated passing review on the exact head for a task
    /// that requires security-state review. Hosts with no evidence refuse it.
    fn security_state_review_ready(
        &self,
        _task: &orbit_types::task::Task,
        _head: &str,
    ) -> Result<bool, OrbitError> {
        Ok(false)
    }

    /// Record how a reviewed candidate actually landed after a managed
    /// merge. Hosts without review evidence keep the pre-existing behavior.
    fn record_review_landing(&self, request: &ReviewLandingRequest) -> Result<(), OrbitError>;

    /// Close a review attempt that ended without a verdict, charging the
    /// reviewer runtime spent, so a failed or terminated reviewer step never
    /// leaves its attempt open. Hosts without review evidence have nothing
    /// to close.
    fn release_review_attempt(&self, request: &ReviewReleaseRequest) -> Result<(), OrbitError>;

    /// Record a reviewer invocation starting or ending for its attempt.
    /// For a start, returns the seconds the invocation may run, which become
    /// the reviewer process's wall clock whatever the activity declares
    /// [ORB-13992]. Hosts without review evidence have nothing to charge or
    /// bound, and the activity's own wall clock applies.
    fn record_reviewer_invocation(
        &self,
        request: &ReviewerInvocationRequest,
    ) -> Result<Option<u64>, OrbitError>;

    /// The defect settlement would find in the report of a reviewer that
    /// just returned, when the reviewer can correct it without rerunning a
    /// check [ORB-14616]. The engine then asks that reviewer, once, to
    /// correct the report before settlement. Hosts without review evidence
    /// have nothing to judge.
    fn review_report_correction(
        &self,
        request: &ReviewReportCorrectionRequest,
    ) -> Result<Option<String>, OrbitError>;

    /// [ORB-25667] For a reviewer whose envelope declared failure: the
    /// external checks its persisted report names, when that report is a
    /// valid incomplete verdict for the open attempt on the admitted
    /// candidate, with no open finding, whose records would establish the
    /// candidate once only those checks pass. The engine then hands the
    /// attempt to the gate's settlement, which decides the evidence hold
    /// as for any report; `None` keeps the reviewer step failed. Hosts
    /// without review evidence have nothing to settle.
    fn review_report_evidence_hold(
        &self,
        request: &ReviewReportCorrectionRequest,
    ) -> Result<Option<String>, OrbitError>;

    // ── Owner landing consumer [ORB-12499] ─────────────────────────────

    /// Read the owner's authorized handoff for a landing attempt. Hosts without
    /// an owner coordination store have no landing work.
    fn handoff_landing_context(
        &self,
        handoff_id: &str,
    ) -> Result<HandoffLandingContext, OrbitError>;

    /// Record a landing step durably. The host rechecks current authority, the
    /// exact candidate and the pinned validation evidence inside its own
    /// transaction; an error refuses the step.
    fn record_handoff_landing(&self, update: &HandoffLandingUpdate) -> Result<(), OrbitError>;

    /// Record in task history that a live landing attempt waits for its
    /// base with `reason`, through the claim the landing holds. Its
    /// attempt, authority and deadline are unchanged; an error refuses it.
    fn record_handoff_landing_wait(&self, handoff_id: &str, reason: &str)
    -> Result<(), OrbitError>;

    /// Append a permitted CI observation owned by a live landing
    /// attempt. `event` is restricted by the owner store to
    /// `ci_check_rerun`, `ci_check_rerun_send_failed`, `ci_base_suspect`,
    /// `ci_check_rerun_reserved`, `ci_infrastructure_retry_backoff`,
    /// `ci_infrastructure_retry_exhausted`, `ci_failure_recorded`,
    /// `ci_failure_reclassified` or `ci_base_suspect_reclassified`.
    fn record_handoff_landing_history(
        &self,
        handoff_id: &str,
        event: &str,
        note: &str,
    ) -> Result<(), OrbitError>;

    /// [ORB-24233] Record a completion hold on the task of a live landing
    /// attempt: `history` (a `completion_held` entry) and the system
    /// `comment`, written through that attempt's claim. The owner store
    /// admits this only while the claim is handed off to the live attempt.
    fn record_handoff_landing_completion_hold(
        &self,
        handoff_id: &str,
        history: &orbit_types::task::TaskHistoryEntry,
        comment: &str,
    ) -> Result<(), OrbitError>;

    // ── Claimed distributed leaf execution [ORB-12616] ─────────────────

    /// The machine this runtime executes on, as the
    /// [`orbit_types::task::ExecutionLocation`] of its own runs names it. Run
    /// ids are unique only per machine [ORB-13649], so a task bound to a run
    /// on any other machine — or on any machine, when this host has no
    /// identity — names a run this store does not hold.
    fn local_machine_id(&self) -> Option<String>;

    /// [ORB-14603] The candidate the task's latest claim settlement kept, as
    /// offered to this machine's own run of the task, or why that run
    /// implements afresh. Hosts that keep no claims kept none.
    fn kept_claim_candidate(&self, task_id: &str)
    -> Result<Option<KeptClaimCandidate>, OrbitError>;

    /// The trusted claim this process is executing under. Hosts with no worker
    /// binding have no claimed execution and refuse: a claimed leaf activity
    /// must never fall back to an unauthenticated local identity.
    fn claim_execution_context(&self) -> Result<ClaimExecutionContext, OrbitError>;

    /// Attach captured validation or required task evidence to the claimed
    /// task on the owner, using the path's media type. The evidence the owner
    /// later re-reads lives in its coordination store, not on the executor's disk.
    fn attach_claim_validation_log(&self, path: &str, content: Vec<u8>) -> Result<(), OrbitError>;

    /// Record the typed handoff as this claim's durable pending settlement.
    /// It commits locally before any owner call, so a disconnect leaves
    /// exactly one immutable settlement for an idempotent retry.
    fn record_claim_handoff(
        &self,
        handoff: &orbit_types::workflow::handoff::TaskHandoff,
    ) -> Result<(), OrbitError>;

    /// Attach one captured required-validation log to a task the calling run
    /// owns, as owner-side evidence of the candidate it validated
    /// [ORB-13915]. The host refuses a task this run does not own.
    fn attach_task_validation_log(
        &self,
        task_id: &str,
        run_id: &str,
        path: &str,
        content: Vec<u8>,
    ) -> Result<(), OrbitError>;

    /// Record a passing isolated candidate replay in task history and file
    /// each flaky signature once in the owner's workspace.
    fn record_flaky_validation(
        &self,
        task_id: &str,
        record: &orbit_types::workflow::FlakyValidation,
    ) -> Result<(), OrbitError>;
}
