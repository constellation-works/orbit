//! Decisions automation acts on, recorded as typed data on the task history
//! event that carries them.
//!
//! The note and any comment written beside a decision are for people; the
//! readers that act on a decision read [`TaskHistoryEntry::decision`] only.
//! Records written before the field existed carry the decision in text; each
//! reader keeps its own isolated legacy reader for them.
//!
//! A record a reader acts on through more than one consumer has one
//! `from_entry` reader beside its type, which reads the decision and consults
//! the record's legacy note reader only for an entry with no decision.
//!
//! [`TaskHistoryEntry::decision`]: super::TaskHistoryEntry::decision

mod agent_request;
mod ci_evidence;
mod code_scanning;
mod crew_assignment;
mod desktop;
mod finding_verification;
mod landing_repair;
mod publication;
mod record;
mod recovery;
mod request;
mod review_settlement;
mod review_verdict;
mod run_transition;

pub use agent_request::{
    AGENT_DECISION_MAX_OPTIONS, AGENT_DECISION_MIN_OPTIONS, AgentDecisionOptionInput,
    AgentDecisionRequestError, agent_decision_answers, agent_decision_options_in_answer_order,
    decision_answer_line, normalize_agent_decision_topic,
};
pub use ci_evidence::{
    CiFailureCheck, CiFailureExcerptSignature, CiFailureIdentity, CiFailureIdentityError,
    CiFailureSource,
};
pub use code_scanning::{
    CODE_SCANNING_DISPOSITIONS_ARTIFACT, CODE_SCANNING_DISPOSITIONS_SCHEMA_VERSION,
    CodeScanningAlertDisposition, CodeScanningAlertEvidence, CodeScanningAlertEvidenceError,
    CodeScanningDispositionEntry, CodeScanningDispositionReport, CodeScanningGroupEvidence,
    CodeScanningGroupEvidenceError,
};
pub use crew_assignment::{
    CREW_ASSIGNED_EVENT, CREW_REDRAWN_EVENT, CrewAssignmentCause, CrewAssignmentField,
    CrewAssignmentState, RecordedCrewAssignment,
};
pub use desktop::{DesktopMutationReceipt, DesktopMutationReceiptError};
pub use finding_verification::{
    FINDING_VERIFICATION_ACTOR, FINDING_VERIFICATION_SCHEMA_VERSION, FINDING_VERIFIED_EVENT,
    FindingEvidence, FindingRejection, FindingVerdict, FindingVerification, RejectionReason,
    VerdictConfidence, VerdictSource, VerifierVerdict,
};
pub use landing_repair::{
    CandidateResumeDecision, CandidateResumeOutcome, CandidateResumeTrigger, ClaimCandidateKept,
    LandingRepairEvidence, LandingRepairLink, LandingRepairLinkStatus,
    MAX_LANDING_REPAIR_CAUSE_CHARS, bounded_landing_repair_cause, correlate_landing_repairs,
};
pub use publication::{
    PublicationHistoryError, PublicationProofContainer, PublicationProofValue,
    PublicationPushCheckpoint, PublicationPushDecision, PublicationPushPerformed,
    PublicationPushProof, PublicationSettlingDecision, PublicationSettlingObservation,
};
pub use record::{
    FINAL_RECOVERY_DECIDED_EVENT, JobStepInvocation, PILOT_ADMISSION_DECIDED_EVENT,
    PullRequestDeliveryEvidence, TaskDecision, UnknownTaskDecision,
};
pub use recovery::{
    FINAL_RECOVERY_COMPLETED_EVENT, PilotAdmissionOperatorRecord, PilotAdmissionRecordRefusal,
    PilotAdmissionVerdict, RecordedEscalation, RecordedFinalRecovery, paired_final_recovery_entry,
};
pub use request::{
    ACCEPT_FINDINGS_ANSWER_ID, ACT_ALLOW_ACTOR, ACT_COUNCIL_ACTOR, ACT_COUNCIL_APPROVE,
    ACT_COUNCIL_BALLOT_EVENT, ACT_COUNCIL_DECLINE, ACT_COUNCIL_JOB, ACT_COUNCIL_PASS_UP,
    ACT_COUNCIL_SEATED_EVENT, ACT_COUNCIL_VERDICTS, ActAllowCitation, ActApproval, ActCouncil,
    ActCouncilBallot, ActCouncilMember, ActCouncilState, BallotCheck, CONSENSUS_CALL_APPROVE,
    CONSENSUS_CALL_DECLINE, ConsensusResolutionSource, CouncilBallot, CouncilPanel, CouncilRuns,
    DECISION_ANSWERED_EVENT, DECISION_APPLIED_EVENT, DECISION_APPLY_UNKNOWN_GRACE_SECS,
    DECISION_DIGEST_EXPIRY_WINDOW_HOURS, DECISION_MODEL_CONFIRMED_EVENT, DECISION_REOPENED_EVENT,
    DECISION_REQUESTED_EVENT, DECISION_SUPERSEDED_EVENT, DECISION_TOKEN_CONSUMED_EVENT,
    DECISION_WITHDRAWN_EVENT, DEFAULT_DECISION_REQUEST_TTL_HOURS, DecisionAct, DecisionActApply,
    DecisionActBinding, DecisionActInput, DecisionActRow, DecisionActState, DecisionAction,
    DecisionAnswer, DecisionApplied, DecisionApplyOutcome, DecisionApplyProvenance,
    DecisionApplyRecord, DecisionApplyState, DecisionBinding, DecisionGate,
    DecisionHistoryProjection, DecisionMarks, DecisionOption, DecisionOptionError,
    DecisionOptionInput, DecisionRecommendation, DecisionRecommendationSource, DecisionRequest,
    DecisionRequestState, DecisionResolution, DecisionRewrite, DecisionRiskTier,
    DecisionSummaryAnswer, DecisionSummaryRow, DecisionUndo, DecisionUndoState, FREE_FORM_ACT_KIND,
    FREE_FORM_COMMAND_MAX_CHARS, FREE_FORM_DEFAULT_TIMEOUT_SECONDS, FREE_FORM_MAX_TIMEOUT_SECONDS,
    FreeFormAct, MAX_DECISION_ACTS, MODEL_ANSWER_ACTOR, MODEL_ANSWER_CONFIRM, MODEL_ANSWER_VETO,
    MachineApproval, ModelAnswerCitation, ModelAnswerConfirmation, ModelAnswerEnablement,
    ModelCitedPrecedent, ORBIT_ACT_KIND, ORBIT_REQUEST_MECHANISM, OrbitAct, PRECEDENT_ACTOR,
    PRECEDENT_BOOKKEEPING_NOTE, PluginApply, PrecedentCitation, PrecedentSource,
    RESIDENT_AUTHORITY_GRANT, RESIDENT_AUTHORITY_REJECT, SCRIPT_ACT_KIND, SCRIPT_GRANT_GRANT,
    SCRIPT_GRANT_REJECT, ScriptAct, current_candidate_identity, decision_option_answers,
    decision_requests_from_history, is_precedent_bookkeeping,
};
pub use review_settlement::{
    REVIEW_SETTLED_EVENT, RecordedReviewFinding, RecordedReviewSettlement, ReviewSettlementGate,
    recorded_review_settlements,
};
pub use review_verdict::{REVIEW_VERDICT_RECORDED_EVENT, RecordedReviewVerdict};
pub use run_transition::{
    MissingLauncher, RunFailureBlock, missing_launcher_in, missing_launcher_message,
};
