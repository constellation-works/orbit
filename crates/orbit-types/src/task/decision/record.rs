//! The [`TaskDecision`] record and the history events that carry its
//! final-recovery and pilot-admission variants.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use super::{
    CandidateResumeDecision, CiFailureIdentity, ClaimCandidateKept, CodeScanningAlertEvidence,
    CodeScanningGroupEvidence, DesktopMutationReceipt, FindingVerification, LandingRepairEvidence,
    PilotAdmissionVerdict, PublicationSettlingObservation, RecordedCrewAssignment,
    RecordedFinalRecovery, RecordedReviewVerdict, RunFailureBlock,
};
use crate::plugin::is_sha1_commit_id;
use crate::task::{
    ContextCreationGrant, ContextFilesWidening, RegressionRiskMarks, TagsChanged, TaskDocumentKind,
    TaskHistoryEntry, TaskStatus,
};
use crate::workflow::handoff::ExternalMergeSettlementEvidence;
use crate::workflow::{
    BaselineHoldVerdict, BaselineRedHold, FlakyValidation, HeldCandidate,
    HeldReviewEvidenceDecision, KnownRedValidation, MergeQuotaRecoveryRecord, PostDeployOwed,
    PostDeployResult, PrAutoFixAttempt, PrAutoFixNoEditRerun, PrAutoFixOutOfRunStart,
    PrBaseUpdateReservation, PrChecksRetrigger, PrInfrastructureReservation, PreservedPublication,
    SourceRepairAdmission, SourceRepairLink, SourceRepairReconciliation, TransientInfraBlock,
    TransientInfraRequeue,
};

macro_rules! emit_public_task_decision {
    (@v [$($enum_meta:tt)*] [$($acc:tt)*]) => {
        $($enum_meta)*
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum TaskDecision {
            $($acc)*
            /// A decision whose `kind` this build does not recognise, preserved
            /// verbatim so reading and rewriting a task never loses it.
            /// Constructed only by deserialization.
            Unknown(UnknownTaskDecision),
        }
    };
    (
        @v [$($enum_meta:tt)*] [$($acc:tt)*]
        $(#[$m1:meta])* $v1:ident ($t1:ty),
        $(#[$m2:meta])* $v2:ident ($t2:ty),
        $(#[$m3:meta])* $v3:ident ($t3:ty),
        $(#[$m4:meta])* $v4:ident ($t4:ty),
        $($rest:tt)*
    ) => {
        emit_public_task_decision!(
            @v [$($enum_meta)*] [
                $($acc)*
                $(#[$m1])* $v1($t1),
                $(#[$m2])* $v2($t2),
                $(#[$m3])* $v3($t3),
                $(#[$m4])* $v4($t4),
            ] $($rest)*
        );
    };
    (
        @v [$($enum_meta:tt)*] [$($acc:tt)*]
        $(#[$var_meta:meta])* $variant:ident ($ty:ty), $($rest:tt)*
    ) => {
        emit_public_task_decision!(
            @v [$($enum_meta)*] [$($acc)* $(#[$var_meta])* $variant($ty),] $($rest)*
        );
    };
    (
        @v [$($enum_meta:tt)*] [$($acc:tt)*]
        $(#[$var_meta:meta])* $variant:ident { $($fields:tt)* }, $($rest:tt)*
    ) => {
        emit_public_task_decision!(
            @f [$($enum_meta)*] [$($acc)*] [$(#[$var_meta])* $variant] [] [] [$($rest)*] $($fields)*
        );
    };
    (@f [$($enum_meta:tt)*] [$($acc:tt)*] [$($var_head:tt)*] [$($facc:tt)*] [] [$($rest:tt)*]) => {
        emit_public_task_decision!(
            @v [$($enum_meta)*] [$($acc)* $($var_head)* { $($facc)* },] $($rest)*
        );
    };
    (
        @f [$($enum_meta:tt)*] [$($acc:tt)*] [$($var_head:tt)*] [$($facc:tt)*]
        [$($cur:tt)*] [$($rest:tt)*]
        #[doc = $d1:expr] #[doc = $d2:expr] #[doc = $d3:expr] $($more:tt)*
    ) => {
        emit_public_task_decision!(
            @f [$($enum_meta)*] [$($acc)*] [$($var_head)*] [$($facc)*]
            [$($cur)* #[doc = $d1] #[doc = $d2] #[doc = $d3]] [$($rest)*] $($more)*
        );
    };
    (
        @f [$($enum_meta:tt)*] [$($acc:tt)*] [$($var_head:tt)*] [$($facc:tt)*]
        [$($cur:tt)*] [$($rest:tt)*]
        #[doc = $d1:expr] #[doc = $d2:expr] $($more:tt)*
    ) => {
        emit_public_task_decision!(
            @f [$($enum_meta)*] [$($acc)*] [$($var_head)*] [$($facc)*]
            [$($cur)* #[doc = $d1] #[doc = $d2]] [$($rest)*] $($more)*
        );
    };
    (
        @f [$($enum_meta:tt)*] [$($acc:tt)*] [$($var_head:tt)*] [$($facc:tt)*]
        [$($cur:tt)*] [$($rest:tt)*] #[serde($($_s:tt)*)] $field:ident : $ty:ty, $($more:tt)*
    ) => {
        emit_public_task_decision!(
            @f [$($enum_meta)*] [$($acc)*] [$($var_head)*]
            [$($facc)* $($cur)* $field: $ty,] [] [$($rest)*] $($more)*
        );
    };
    (
        @f [$($enum_meta:tt)*] [$($acc:tt)*] [$($var_head:tt)*] [$($facc:tt)*]
        [$($cur:tt)*] [$($rest:tt)*] #[serde($($_s:tt)*)] $field:ident : $ty:ty
    ) => {
        emit_public_task_decision!(
            @f [$($enum_meta)*] [$($acc)*] [$($var_head)*]
            [$($facc)* $($cur)* $field: $ty,] [] [$($rest)*]
        );
    };
    (
        @f [$($enum_meta:tt)*] [$($acc:tt)*] [$($var_head:tt)*] [$($facc:tt)*]
        [$($cur:tt)*] [$($rest:tt)*] #[serde($($_s:tt)*)] $($more:tt)*
    ) => {
        emit_public_task_decision!(
            @f [$($enum_meta)*] [$($acc)*] [$($var_head)*] [$($facc)*]
            [$($cur)*] [$($rest)*] $($more)*
        );
    };
    (
        @f [$($enum_meta:tt)*] [$($acc:tt)*] [$($var_head:tt)*] [$($facc:tt)*]
        [$($cur:tt)*] [$($rest:tt)*] #[$meta:meta] $($more:tt)*
    ) => {
        emit_public_task_decision!(
            @f [$($enum_meta)*] [$($acc)*] [$($var_head)*] [$($facc)*]
            [$($cur)* #[$meta]] [$($rest)*] $($more)*
        );
    };
    (
        @f [$($enum_meta:tt)*] [$($acc:tt)*] [$($var_head:tt)*] [$($facc:tt)*]
        [$($cur:tt)*] [$($rest:tt)*] $field:ident : $ty:ty, $($more:tt)*
    ) => {
        emit_public_task_decision!(
            @f [$($enum_meta)*] [$($acc)*] [$($var_head)*]
            [$($facc)* $($cur)* $field: $ty,] [] [$($rest)*] $($more)*
        );
    };
    (
        @f [$($enum_meta:tt)*] [$($acc:tt)*] [$($var_head:tt)*] [$($facc:tt)*]
        [$($cur:tt)*] [$($rest:tt)*] $field:ident : $ty:ty
    ) => {
        emit_public_task_decision!(
            @f [$($enum_meta)*] [$($acc)*] [$($var_head)*]
            [$($facc)* $($cur)* $field: $ty,] [] [$($rest)*]
        );
    };
}

macro_rules! define_task_decision {
    (
        $(#[$enum_meta:meta])*
        pub enum TaskDecision {
            $($body:tt)*
        }
    ) => {
        emit_public_task_decision!(@v [$(#[$enum_meta])*] [] $($body)*);

        #[derive(Serialize, Deserialize)]
        #[serde(remote = "TaskDecision", tag = "kind", rename_all = "snake_case")]
        enum KnownTaskDecision {
            $($body)*
            #[serde(skip)]
            Unknown(UnknownTaskDecision),
        }
    };
}

/// History event the final-recovery applier records its decision on.
pub const FINAL_RECOVERY_DECIDED_EVENT: &str = "final_recovery_decided";

/// History event an operator's task-pilot admission decision is recorded on
/// when no typed hold has its own resolution event.
pub const PILOT_ADMISSION_DECIDED_EVENT: &str = "pilot_admission_decided";

/// Opaque JSON payload of a [`TaskDecision`] whose `kind` this build does not
/// recognise. Constructed only by deserialization so callers can preserve and
/// re-serialize records written by newer builds without forging unknown kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownTaskDecision(Value);

define_task_decision! {
/// A decision recorded on a task history event.
pub enum TaskDecision {
    /// Review outcome published atomically with its display comment.
    ReviewSettlement(super::RecordedReviewSettlement),
    /// Idempotency receipt for a desktop mutation or its completed PR closure pass.
    DesktopMutation(DesktopMutationReceipt),
    /// What final recovery decided for one run, and what its applier did.
    FinalRecovery {
        /// The run the decision belongs to.
        run_id: String,
        /// The decision kind the agent proposed.
        decision: String,
        /// What the applier did with it.
        outcome: RecordedFinalRecovery,
        /// Whose fault the failure was; `unknown` on a decision recorded
        /// before faults were.
        #[serde(default)]
        fault: crate::workflow::RecoveryFault,
        /// One line citing the run, check or file the fault rests on.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        fault_evidence: String,
        /// The model or provider of the recovery agent that judged the
        /// fault, when Orbit observed one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fault_judged_by: Option<String>,
    },
    /// Infrastructure failure that blocked a run during final recovery.
    TransientInfraBlock(TransientInfraBlock),
    /// Automatic retry charged to a publication or an unpublished task.
    TransientInfraRequeue(TransientInfraRequeue),
    /// An operator's decision on the task-pilot assessment a receipt sealed.
    PilotAdmission {
        /// Operation id of the pilot receipt the decision answers.
        operation_id: String,
        /// What the operator decided.
        verdict: PilotAdmissionVerdict,
        /// The typed hold admission reported when the operator decided, when
        /// it reported one; its scope bounds what the decision resolves.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hold: Option<Value>,
    },
    /// The operator handoff admission recorded for a typed pilot hold, on
    /// its `host_operational_held` or `operator_validation_held` event. It
    /// names the hold once per pilot receipt, so the handoff is not re-posted.
    PilotOperatorHandoff {
        /// Operation id of the pilot receipt whose hold was handed off.
        operation_id: String,
        /// The typed hold handed off; the event names its kind.
        hold: Value,
    },
    /// An ordinary writer's edit to requirements or `context_files` that
    /// followed a pilot assessment, recorded on the `pilot_requirements_edited`
    /// or `pilot_context_files_edited` event. The event names the edited
    /// field; freshness and re-pilot selection match the receipt id.
    PilotAssessmentEdited {
        /// Operation id of the pilot receipt the edit followed.
        assessment_operation_id: String,
    },
    /// A task-pilot run finished without deciding about the task, recorded
    /// on the `task_pilot_unresolved` event. It holds the task until the
    /// task changes, and keys replays of the same run's settlement.
    PilotUnresolved {
        /// The task-pilot run that left the task undecided.
        pilot_run_id: String,
    },
    /// An auto drain approved the proposed task, recorded on its
    /// `proposal_approved` event.
    DrainApproved {
        /// The drain run that approved the task.
        drain_run_id: String,
        /// Operation id of the task-pilot receipt the drain reused, when it
        /// approved on an explicit pilot's assessment rather than its own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation_id: Option<String>,
    },
    /// The run whose automation wrote this status transition: a delivery or
    /// final-recovery run shelving the task in `blocked` or `backlog`, or
    /// final recovery settling it. Read it through
    /// [`TaskHistoryEntry::transition_run_id`]; the note beside it keeps
    /// naming the run in text for older readers.
    ///
    /// [`TaskHistoryEntry::transition_run_id`]: crate::task::TaskHistoryEntry::transition_run_id
    RunTransition {
        /// The run that wrote the transition.
        run_id: String,
        /// Structured failure metadata for workflow-failure, owner-signoff,
        /// and interruption blocks; absent for other transitions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<RunFailureBlock>,
    },
    /// The scheduled instant an operator explicitly chose to start early.
    ScheduleOverride(crate::task::RecordedScheduleOverride),
    /// A workflow admitted the task, recorded on the `started` event that
    /// workflow admission writes with the status transition.
    WorkflowAdmission {
        /// The workflow that admitted the task.
        workflow: String,
    },
    /// An auto drain withheld approval of the task its pilot assessed.
    DrainApprovalHeld {
        /// Why the drain held it.
        classification: String,
    },
    /// Where a candidate an owner-local run held is, recorded on the
    /// `candidate_held` event.
    CandidateHeld(HeldCandidate),
    /// Selectors appended for paths an agent changed, recorded on the
    /// `context_files_widened` event.
    ContextFilesWidened(ContextFilesWidening),
    /// A required command that failed only with tests its base fails too,
    /// recorded on the `known_red_validation` event.
    KnownRedValidation(KnownRedValidation),
    /// Tests a candidate failed and then passed in one isolated replay,
    /// recorded on the `flaky_validation` event.
    FlakyValidation(FlakyValidation),
    /// The red-base hold a task was moved to `backlog` under, recorded on
    /// the `baseline_red_hold` event.
    BaselineRedHold(BaselineRedHold),
    /// The latest check of a standing red-base hold, recorded on the
    /// `baseline_red_hold_verdict` event.
    BaselineHoldVerdict(BaselineHoldVerdict),
    /// Context files a prompt marked as regression-prone, recorded on the
    /// `regression_risk_marked` event until prompt marks were removed
    /// [ORB-22806]; kept so earlier history entries still load.
    RegressionRiskMarked(RegressionRiskMarks),
    /// A verified source-repair publication read and its durable wait reservation.
    SourceRepairPublication(PublicationSettlingObservation),
    /// The required pull request sections a delivery had no content for,
    /// recorded on `pr_section_gap`.
    PrSectionGap(crate::workflow::PrSectionGap),
    /// A reserved implementer follow-up or its checked evidence.
    PrEvidenceFollowup(crate::workflow::PrEvidenceFollowup),
    /// The reason a reused PR stayed draft or became ready for review.
    PrDraftRecovery(crate::workflow::PrDraftRecovery),
    /// One bounded wait for a throttled pull-request log read, recorded on
    /// `pr_auto_fix_read_deferred`.
    PrAutoFixReadDeferred(crate::workflow::PrAutoFixReadDeferral),
    /// A failed head held for an inherited base failure, recorded on
    /// `pr_auto_fix_base_red`.
    PrAutoFixBaseRed(crate::workflow::PrAutoFixBaseRed),
    /// The failed checks, with signatures, an admitted check repair was
    /// handed on one head, recorded on `pr_auto_fix_head_failure`.
    PrAutoFixHeadFailure(crate::workflow::PrAutoFixHeadFailure),
    /// A failed head held for another pull request's repair of the same
    /// diagnostic, recorded on `pr_auto_fix_shared_repair`.
    PrAutoFixSharedRepair(crate::workflow::PrAutoFixSharedRepairHold),
    /// Code scanning alert evidence a per-alert sweep task was filed from,
    /// recorded on its `created` event.
    CodeScanningAlert(CodeScanningAlertEvidence),
    /// The identity of a grouped Code scanning task — repository, ref,
    /// cause key and the alerts it owns — recorded on its `created` event.
    CodeScanningGroup(CodeScanningGroupEvidence),
    /// CI failure dedupe identity, recorded on the sweep task's `created` event.
    CiFailureIdentity(CiFailureIdentity),
    /// The tag lists before and after a write that changed them, recorded
    /// on the `tags_changed` event.
    TagsChanged(TagsChanged),
    /// The keyed job-step invocation a task was minted for, recorded on its
    /// `created` event. It resolves a lost creation reply to this task.
    JobStepInvocation(JobStepInvocation),
    /// The blocker an agent declared, recorded on the
    /// `task_blocked_by_agent` event that blocks the task or the
    /// `upgrade_pending_requeued` event that returns it to the backlog.
    /// Read its kind through
    /// [`TaskHistoryEntry::agent_blocker_kind`](crate::task::TaskHistoryEntry::agent_blocker_kind).
    /// The blocker sits under its own key because its `kind` field would
    /// collide with this enum's tag.
    AgentBlocked {
        /// The declared blocker.
        blocker: crate::workflow::AgentBlocker,
    },
    /// The `completion.hold` rule that kept a completion-authorized run's
    /// task in `review`, recorded on the `completion_held` event.
    CompletionHeld(crate::workflow::CompletionHold),
    /// Durable pending completion-hold gate recorded on
    /// `completion_hold_pending` before a reviewer publication advances a held
    /// repair pull request head.
    CompletionHoldPending(crate::workflow::CompletionHoldPublicationGate),
    /// Reconciliation recorded on `completion_hold_reconciled` after verified
    /// publication evidence or explicit operator disposition against an
    /// observed publication proved the head matches no `completion.hold` rule.
    CompletionHoldReconciled {
        /// The run whose pending reviewer-publication gate was reconciled.
        run_id: String,
        /// Pull request number reconciled.
        pr_number: String,
        /// Head SHA reconciled.
        head_sha: String,
        /// How publication evidence was established before reconciling the gate.
        #[serde(default)]
        provenance: crate::workflow::CompletionHoldReconciliationProvenance,
        /// Operator who recorded an explicit disposition when reconciled from
        /// an observed publication without a `pr_auto_fix_pushed` receipt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reconciled_by: Option<String>,
    },
    /// The crew and provenance before and after a crew change, recorded on
    /// the `crew_assigned` or `crew_redrawn` event. Read it through
    /// [`RecordedCrewAssignment::from_entry`], which decodes entries written
    /// before it from their note.
    CrewAssignment(RecordedCrewAssignment),
    /// The complete failed-jobs retry plan a CI rerun reservation admitted,
    /// recorded on the `ci_check_rerun_reserved` event; its note is one line
    /// for people. Read it through
    /// [`CiRerunPlan::from_reservation_entry`](crate::workflow::CiRerunPlan::from_reservation_entry),
    /// which decodes entries written before it from their note.
    CiRerunReserved(Box<crate::workflow::CiRerunPlan>),
    /// Verified merge evidence recorded on the `external_merge_settled` event
    /// when a task settles to `done` from a merged pull request. Read it
    /// through [`ExternalMergeSettlementEvidence::from_history_entry`], which
    /// decodes legacy notes only when no decision is recorded.
    ExternalMergeSettled(ExternalMergeSettlementEvidence),
    /// The body documents changed by an `updated`
    /// ([`TASK_FIELDS_UPDATED_EVENT`]) task field write; empty when only
    /// envelope fields changed. Read it through
    /// [`TaskHistoryEntry::updated_documents`], which decodes legacy notes only
    /// when no decision is recorded.
    ///
    /// [`TASK_FIELDS_UPDATED_EVENT`]: crate::task::TASK_FIELDS_UPDATED_EVENT
    /// [`TaskHistoryEntry::updated_documents`]: crate::task::TaskHistoryEntry::updated_documents
    FieldsUpdated {
        /// The changed body documents, in canonical order.
        #[serde(default)]
        documents: Vec<TaskDocumentKind>,
    },
    /// Context creation selectors authorized for a task, recorded on the
    /// [`CONTEXT_CREATION_AUTHORIZED_EVENT`](crate::task::CONTEXT_CREATION_AUTHORIZED_EVENT)
    /// history event. Read it through
    /// [`ContextCreationState::resolve`](crate::task::ContextCreationState::resolve),
    /// which decodes legacy notes only when no decision is recorded.
    ContextCreationAuthorized(ContextCreationGrant),
    /// Acceptance criteria a delivery owes after deploy, recorded on the
    /// [`POST_DEPLOY_OWED_EVENT`](crate::workflow::POST_DEPLOY_OWED_EVENT)
    /// history event. Read it through
    /// [`PostDeployRecord::read`](crate::workflow::PostDeployRecord::read) or
    /// [`PostDeployOwed::from_entry`](crate::workflow::PostDeployOwed::from_entry),
    /// which decodes legacy notes only when no decision is recorded.
    PostDeployOwed(PostDeployOwed),
    /// An operator's recorded measurement for an owed post-deploy criterion,
    /// recorded on the
    /// [`POST_DEPLOY_RECORDED_EVENT`](crate::workflow::POST_DEPLOY_RECORDED_EVENT)
    /// history event. Read it through
    /// [`PostDeployRecord::read`](crate::workflow::PostDeployRecord::read) or
    /// [`PostDeployResult::from_entry`](crate::workflow::PostDeployResult::from_entry),
    /// which decodes legacy notes only when no decision is recorded.
    PostDeployResult(PostDeployResult),
    /// Cleanup ownership coupling a task's current batch binding to a resumed
    /// run, recorded on `resume_readmitted` and `resume_review_restored`
    /// history events.
    ResumeCoupling {
        /// The batch run id stored on the task that this resume coupling binds
        /// to.
        owner_run_id: String,
        /// The resumed run that owns cleanup while the task's batch binding
        /// still matches `owner_run_id`.
        resumed_run_id: String,
    },
    /// A finding-verification verdict recorded on the
    /// [`FINDING_VERIFIED_EVENT`](super::FINDING_VERIFIED_EVENT) history event.
    /// Read it through [`FindingVerification::latest`] or
    /// [`FindingVerification::from_entry`], which decode legacy notes only
    /// when no decision is recorded.
    FindingVerification(FindingVerification),
    /// Candidate-check landing stop that ended the claim, kept its candidate,
    /// and returned the task to `backlog`, recorded on
    /// `landing_repair_requeued`.
    LandingRepairRequeued(LandingRepairEvidence),
    /// Candidate-check landing stop that exhausted the task's landing repair
    /// budget and blocked it, recorded on `landing_repair_exhausted`.
    LandingRepairExhausted(LandingRepairEvidence),
    /// Structured identity of the candidate preserved by a claim settlement,
    /// recorded on `claim_candidate_kept`.
    ClaimCandidateKept(ClaimCandidateKept),
    /// Structured outcome and candidate association recorded on
    /// `candidate_resume` when a run actually evaluates or resumes a kept
    /// candidate, or when claim admission refuses one as `fresh`.
    CandidateResume(CandidateResumeDecision),
    /// A stopped run's publication preserved across a requeue, recorded on
    /// [`PUBLISHED_OWNER_REQUEUED_EVENT`](crate::workflow::PUBLISHED_OWNER_REQUEUED_EVENT).
    /// Read it through
    /// [`PreservedPublication::from_history_entry`], which decodes legacy
    /// notes only when no decision is recorded.
    PreservedPublication(PreservedPublication),
    /// Durable operator or resident reservation of a source-repair attempt,
    /// recorded on
    /// [`SOURCE_REPAIR_RESERVED`](crate::workflow::SOURCE_REPAIR_RESERVED).
    /// Read it through
    /// [`source_repair_reservations`](crate::workflow::source_repair_reservations)
    /// or
    /// [`source_repair_authorizations`](crate::workflow::source_repair_authorizations),
    /// which decode legacy notes only when no decision is recorded.
    SourceRepairReserved(Box<SourceRepairAdmission>),
    /// Fresh authorization reconciling an unbound source-repair reservation
    /// after a plan correction, recorded on
    /// [`SOURCE_REPAIR_RECONCILED`](crate::workflow::SOURCE_REPAIR_RECONCILED).
    /// Read it through
    /// [`source_repair_authorizations`](crate::workflow::source_repair_authorizations),
    /// which decodes legacy notes only when no decision is recorded.
    SourceRepairReconciled(Box<SourceRepairReconciliation>),
    /// Durable link between a source-repair reservation and its one admitted
    /// repair run, recorded on
    /// [`SOURCE_REPAIR_LINKED`](crate::workflow::SOURCE_REPAIR_LINKED).
    /// Read it through [`SourceRepairLink::from_history_entry`], which decodes
    /// legacy notes only when no decision is recorded.
    SourceRepairLinked(SourceRepairLink),
    /// A drain's resume of a completion the merge quota guard held, recorded
    /// on
    /// [`MERGE_QUOTA_RECOVERY_EVENT`](crate::workflow::MERGE_QUOTA_RECOVERY_EVENT).
    /// Read it through [`MergeQuotaRecoveryRecord::from_ledger_entry`], which
    /// decodes legacy notes only when no decision is recorded.
    MergeQuotaRecovery(MergeQuotaRecoveryRecord),
    /// An auto-fix a drain or the dashboard started outside the delivery run,
    /// recorded on
    /// [`PR_AUTO_FIX_OUT_OF_RUN_EVENT`](crate::workflow::PR_AUTO_FIX_OUT_OF_RUN_EVENT).
    /// Read it through [`PrAutoFixOutOfRunStart::from_entry`], which decodes
    /// legacy notes only when no decision is recorded.
    PrAutoFixOutOfRunStart(PrAutoFixOutOfRunStart),
    /// One admitted auto-fix repair dispatch, spent from the pull request's
    /// budget, recorded on
    /// [`PR_AUTO_FIX_ADMITTED_EVENT`](crate::workflow::PR_AUTO_FIX_ADMITTED_EVENT).
    /// Read it through [`PrAutoFixAttempt::from_entry`], which decodes legacy
    /// notes only when no decision is recorded.
    PrAutoFixAdmitted(PrAutoFixAttempt),
    /// One no-edit auto-fix check repair that triggers a single rerun on the
    /// unchanged head, recorded on
    /// [`PR_AUTO_FIX_NO_EDIT_RERUN_EVENT`](crate::workflow::PR_AUTO_FIX_NO_EDIT_RERUN_EVENT).
    /// Read it through [`PrAutoFixNoEditRerun::from_ledger_entry`], which
    /// decodes legacy notes only when no decision is recorded.
    PrAutoFixNoEditRerun(PrAutoFixNoEditRerun),
    /// One check re-trigger requested for a pull request head, recorded on
    /// [`PR_CHECKS_RETRIGGER_EVENT`](crate::workflow::PR_CHECKS_RETRIGGER_EVENT).
    /// Read it through [`PrChecksRetrigger::from_ledger_entry`], which decodes
    /// legacy notes only when no decision is recorded.
    PrChecksRetrigger(PrChecksRetrigger),
    /// A pull request merged by Orbit's delivery completion path, recorded on
    /// the status transition into `done`. Read it through
    /// [`PullRequestDeliveryEvidence::from_history_entry`], which decodes
    /// legacy notes only when no decision is recorded.
    PullRequestDelivered(PullRequestDeliveryEvidence),
    /// A review verdict Orbit accepted on a pull request head, recorded on
    /// [`REVIEW_VERDICT_RECORDED_EVENT`](super::REVIEW_VERDICT_RECORDED_EVENT).
    /// Read it through [`RecordedReviewVerdict::from_entry`].
    ReviewVerdict(RecordedReviewVerdict),
    /// Cumulative owner reservation for a provider pull-request base update,
    /// recorded on
    /// [`PR_BASE_UPDATE_RESERVED_EVENT`](crate::workflow::PR_BASE_UPDATE_RESERVED_EVENT).
    /// Read it through
    /// [`pr_base_update_reservations`](crate::workflow::pr_base_update_reservations),
    /// which decodes legacy notes only when no decision is recorded.
    PrBaseUpdateReserved(PrBaseUpdateReservation),
    /// Cumulative owner reservation for evidenced workflow infrastructure
    /// recovery, recorded on
    /// [`PR_INFRASTRUCTURE_RESERVED_EVENT`](crate::workflow::PR_INFRASTRUCTURE_RESERVED_EVENT).
    /// Read it through
    /// [`pr_infrastructure_reservations`](crate::workflow::pr_infrastructure_reservations),
    /// which decodes legacy notes only when no decision is recorded.
    PrInfrastructureReserved(Box<PrInfrastructureReservation>),
    /// How a held review's external evidence resolved and which held run that
    /// released, recorded on the status transition of
    /// [`REVIEW_EVIDENCE_RECEIVED_EVENT`](crate::workflow::REVIEW_EVIDENCE_RECEIVED_EVENT)
    /// or
    /// [`REVIEW_EVIDENCE_FINDINGS_EVENT`](crate::workflow::REVIEW_EVIDENCE_FINDINGS_EVENT).
    /// Read it through [`HeldReviewEvidenceDecision::from_entry`], which
    /// decodes legacy notes only when no decision is recorded.
    HeldReviewEvidence(HeldReviewEvidenceDecision),
}
}

/// Verified pull request delivery recorded on a `done` transition by Orbit's
/// delivery completion path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestDeliveryEvidence {
    /// Pull request number that landed the task.
    pub pr_number: u64,
    /// Commit created by the merge, when reported by the forge.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub merge_commit: String,
}

impl PullRequestDeliveryEvidence {
    /// Read verified pull-request delivery evidence from one history entry.
    ///
    /// Requires a transition into [`TaskStatus::Done`]. A
    /// [`TaskDecision::PullRequestDelivered`] decision is authoritative even
    /// when the note disagrees or is absent; an entry with any other decision
    /// returns `None` without consulting the note. Only entries written without
    /// a decision fall back to parsing the legacy completion note.
    pub fn from_history_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.to_status != Some(TaskStatus::Done) {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::PullRequestDelivered(evidence)) => {
                (evidence.pr_number > 0).then(|| evidence.clone())
            }
            Some(_) => None,
            None => parse_legacy_pr_delivery_note(entry.note.as_deref()?),
        }
    }

    /// The merge commit when it is a full 40-hex SHA-1 object id.
    ///
    /// Returns `None` when the forge did not report a commit, or when the
    /// stored value is empty, abbreviated, or malformed.
    pub fn verified_merge_commit(&self) -> Option<&str> {
        is_sha1_commit_id(&self.merge_commit).then_some(self.merge_commit.as_str())
    }
}

impl Serialize for TaskDecision {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Unknown(raw) => raw.0.serialize(serializer),
            known => KnownTaskDecision::serialize(known, serializer),
        }
    }
}

impl<'de> Deserialize<'de> for TaskDecision {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        match KnownTaskDecision::deserialize(&value) {
            Ok(known) => Ok(known),
            Err(err) => {
                if is_unknown_decision_kind(&value) {
                    Ok(Self::Unknown(UnknownTaskDecision(value)))
                } else {
                    Err(serde::de::Error::custom(err))
                }
            }
        }
    }
}

/// Creation receipt of a task an auto-task job step minted.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JobStepInvocation {
    /// `(run lineage, step id)` reservation key.
    pub action_key: String,
    /// Digest of the definition and inputs the step requested.
    pub input_digest: String,
    /// The auto-task definition the task was minted from.
    pub auto_task: String,
    /// The job execution and step that minted it.
    pub run_id: String,
    pub step_id: String,
}

/// Returns `true` only when `value` is a JSON object whose string `kind` tag is
/// not a variant of [`KnownTaskDecision`]. Probing a single-field object avoids
/// mistaking an unknown nested enum value on a known variant for an unknown
/// decision kind, and derives the known tag set directly from
/// [`KnownTaskDecision`] so adding a variant cannot drift.
fn is_unknown_decision_kind(value: &Value) -> bool {
    let Some(kind) = value
        .as_object()
        .and_then(|object| object.get("kind"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    let mut probe = serde_json::Map::with_capacity(1);
    probe.insert("kind".to_string(), Value::String(kind.to_string()));
    match KnownTaskDecision::deserialize(Value::Object(probe)) {
        Ok(_) => false,
        Err(err) => err
            .to_string()
            .starts_with(&format!("unknown variant `{kind}`, expected ")),
    }
}

/// Parse one legacy completion note written before
/// [`TaskDecision::PullRequestDelivered`] existed:
/// `…; delivered by pull request #<n> merged as <40-hex>`.
// compat-until: 2027-01-23 (ORB-40898)
fn parse_legacy_pr_delivery_note(note: &str) -> Option<PullRequestDeliveryEvidence> {
    let (_, delivery) = note.rsplit_once("; delivered by pull request #")?;
    let (pr, commit) = delivery.split_once(" merged as ")?;
    if !is_sha1_commit_id(commit) || !pr.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let pr_number = pr.parse::<u64>().ok().filter(|&number| number > 0)?;
    Some(PullRequestDeliveryEvidence {
        pr_number,
        merge_commit: commit.to_string(),
    })
}
