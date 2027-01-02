//! Durable ledgers for delivery PR recovery.

mod auto_fix;
mod base_suspect_reclassified;
mod base_update;
mod ci_failure;
mod ci_rerun;
mod completion;
mod delivery_refresh;
mod failure_handoff;
mod infrastructure;
mod ledger;
mod pull_request_association;
mod shared_repair;

pub use auto_fix::{
    PR_AUTO_FIX_ADMITTED_EVENT, PR_AUTO_FIX_BASE_RED_EVENT, PR_AUTO_FIX_BASE_REFRESH_EVENT,
    PR_AUTO_FIX_BUDGET, PR_AUTO_FIX_CHECK_REPAIR_MARKER, PR_AUTO_FIX_CREWS_KEY,
    PR_AUTO_FIX_HEAD_FAILURE_EVENT, PR_AUTO_FIX_NO_EDIT_RERUN_EVENT, PR_AUTO_FIX_OUT_OF_RUN_EVENT,
    PR_AUTO_FIX_PUSHED_EVENT, PR_AUTO_FIX_READ_DEFERRED_EVENT, PrAutoFixAttempt, PrAutoFixBaseRed,
    PrAutoFixBlocker, PrAutoFixClaim, PrAutoFixDecision, PrAutoFixFailedCheck,
    PrAutoFixHeadFailure, PrAutoFixNoEditRerun, PrAutoFixObservation, PrAutoFixOutOfRunStart,
    PrAutoFixOutOfRunStartError, PrAutoFixPush, PrAutoFixReadDeferral, PrAutoFixReadReset,
    decide_pr_auto_fix, decide_pr_auto_fix_settled, is_pr_auto_fix_check_repair,
    pr_auto_fix_attempts, pr_auto_fix_head_chain, pr_auto_fix_no_edit_reruns,
    pr_auto_fix_out_of_run_starts, pr_auto_fix_pushes,
};
pub use base_suspect_reclassified::{
    CI_BASE_SUSPECT_RECLASSIFIED_EVENT, CiBaseSuspectReclassification,
};
pub use base_update::{
    PR_BASE_UPDATE_BUDGET_SPENT, PR_BASE_UPDATE_RESERVED_EVENT, PrBaseUpdateAdmission,
    PrBaseUpdateRefusal, PrBaseUpdateReservation, decide_pr_base_update,
    latest_pr_base_update_reservation, pr_base_update_reservations,
};
pub use ci_failure::{
    CI_FAILURE_RECLASSIFIED_EVENT, CI_FAILURE_RECORDED_EVENT, CI_FAILURE_SCHEMA_VERSION,
    CiFailureClass, CiFailureClassChange, CiFailureLedgerEntry, CiFailureReclassification,
    CiFailureRecord, ci_failure_ledger,
};
pub use ci_rerun::{
    CI_BASE_SUSPECT_EVENT, CI_CHECK_RERUN_EVENT, CI_CHECK_RERUN_SECOND_SEND_EVENT,
    CI_CHECK_RERUN_SEND_FAILED_EVENT, CI_HANDOFF_STEP_SIGNATURE_PREFIX,
    CI_INFRASTRUCTURE_RETRY_BACKOFF_EVENT, CI_RERUN_RESERVED_EVENT,
    CI_UNREADABLE_LOG_CLASSIFICATION, CiBaseSuspectIdentity, CiBaseSuspectLegacy,
    CiBaseSuspectRecord, CiCheckRerunEvent, CiCheckRerunJob, CiCheckRerunRecord,
    CiCheckRerunSendFailedRecord, CiInfrastructureRetryBackoffClass,
    CiInfrastructureRetryBackoffField, CiInfrastructureRetryBackoffRecord,
    CiInfrastructureRetryPolicy, CiRerunAdmission, CiRerunPlan, CiRerunRefusal, CiRerunRoot,
    ci_handoff_step_matches, ci_handoff_step_signature, ci_rerun_is_infrastructure,
    ci_rerun_second_send_available, ci_rerun_second_send_note, decide_ci_rerun_with_policy,
};
pub use completion::{
    MERGE_QUOTA_RECOVERY_EVENT, MergeQuotaRecoveryRecord, PR_CHECKS_RETRIGGER_EVENT,
    PR_COMPLETION_MUTATION_STARTED_EVENT, PR_COMPLETION_MUTATION_UNSENT_EVENT, PrChecksRetrigger,
    PrCompletionMutationUnsent, UnsentMergeCause, pr_completion_has_merge_provenance,
    pr_completion_has_mutation_provenance, pr_completion_mutation_attempts,
};
pub use delivery_refresh::{
    DeliveryRefreshRequest, PR_BASE_INHERITED_REFRESH_CAUSE, PullRequestRefreshOutcome,
};
pub use failure_handoff::{
    FailureHandoffHistoryNote, FailureHandoffStep, RecordedCandidateConflict,
};
pub use infrastructure::{
    PR_CANDIDATE_WORKFLOW_FAILED_EVENT, PR_CANDIDATE_WORKFLOW_FAILURE_MARKER,
    PR_INFRASTRUCTURE_RESERVED_EVENT, PrFailedWorkflowRun, PrInfrastructureAdmission,
    PrInfrastructureEvidence, PrInfrastructureFailure, PrInfrastructureReservation, RequiredGate,
    decide_pr_infrastructure, pr_infrastructure_reservations,
};
pub use ledger::read_pr_ledger_note;
pub use pull_request_association::PullRequestAssociation;
pub use shared_repair::{
    PR_AUTO_FIX_SHARED_REPAIR_EVENT, PrAutoFixLead, PrAutoFixLeadState, PrAutoFixLeadingRepair,
    PrAutoFixSharedRepair, PrAutoFixSharedRepairHold, decide_shared_repair, pr_auto_fix_leads,
};
