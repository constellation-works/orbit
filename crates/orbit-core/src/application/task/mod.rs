//! Task commands and coordinated record writes.

mod artifact_export;
pub mod artifact_put_result;
mod automation_port;

pub(crate) mod base_revision;
mod baseline_hold;
mod baseline_repair;
pub(crate) mod batch_prepare;
mod block_cause;
pub(crate) mod candidate_checkpoint;
mod ci_sweep_filing;
pub(crate) mod contention;
mod context_repair;
mod context_widening;
pub(crate) mod corpus_path;
mod distributed_port;
mod evolution_port;
mod executor_host_os;
mod experiment_port;
mod finding_verification;
mod grants;
mod handoff_claim;
mod helpers;
mod human_format;
mod job_port;
pub(crate) mod legacy_decisions;
pub(crate) mod light_delivery;
mod lint;
mod list_result;
mod listing;
mod notice_port;
mod os_readout;
mod params;
mod paths;

mod plugin_apply_port;
mod post_deploy;
mod pr_closure;
mod proposed;
mod provider_hold;
mod pull_request_links;
mod query;
mod readiness_waiver;
mod record_json;
mod records;
mod resident_port;
mod resolves;
mod retained_candidate;
mod review_port;
mod schedule;
mod selector_match;
mod steering;
mod sweep_filing_port;
mod terminal_dates;
mod transient_infra;
pub(crate) mod validation_tools;
mod workspace_auto_port;

/// The shared non-pruning footprint calculation. Task reads, projections,
/// reservations, status-derived locks, and the admission work that freezes a
/// claim's footprint all resolve declarations through it.
pub use crate::runtime::base::path::declared_context::{
    DeclaredContextFiles, declared_context_files,
};
pub use artifact_export::TaskArtifactRead;
pub(crate) use automation_port::{SourceGit, TaskAutomationPort};
pub(crate) use baseline_hold::refresh_baseline_holds_step;
pub(crate) use baseline_hold::standing_baseline_hold_from_history;
pub use baseline_hold::{BASELINE_HOLD_REFRESH_JOB, BaselineHoldRefresh};
pub(crate) use baseline_repair::BASELINE_RED_REPAIR_TAG;
pub(crate) use block_cause::{
    Anchor, BlockCause, SettledFailure, actor_kind, classify_block, entry_marks_run,
};
pub use contention::LockContentionReport;
pub(crate) use distributed_port::TaskDistributedPort;
pub(crate) use distributed_port::execution_claim_phase_label;
pub(crate) use evolution_port::TaskEvolutionPort;
pub(crate) use experiment_port::TaskExperimentPort;
pub(crate) use finding_verification::{
    AnalyzedFinding, InvalidFinding, VerdictWrite, crew_named_by, finding_fingerprint,
    latest_verification,
};
pub(crate) use finding_verification::{
    FindingEvidence, REVIEW_FINDING_TAGS, VerdictConfidence, is_review_finding,
};
pub use finding_verification::{FindingVerdict, VerdictSource};
pub(crate) use helpers::{
    SYSTEM_ACTOR_LABEL, TaskAttributionInput, assemble_task_attribution,
    authoritative_recovery_outcome, effective_actor_label,
};
pub(crate) use helpers::{
    authored_role_value, build_task_comments, crew_assigned_history, describe_optional_field_value,
    implementation_label, is_automation_actor,
};
pub(crate) use human_format::human_task_format_warnings;
pub(crate) use job_port::{CrewPools, DeliveryCompletion, NativePublicationIdentity, TaskJobPort};
pub(crate) use lint::TaskLintReport;
pub use lint::{TaskLintFinding, TaskLintSeverity};
pub use list_result::{TaskListResultPolicy, TaskListResultProfile};
pub(crate) use listing::task_bundle_scan_result;
pub use listing::{
    TaskCandidateKey, TaskCandidateKeys, TaskCandidates, TaskListFilter, TaskListHydration,
    TaskListQuery, TaskPage, TaskRow,
};
pub(crate) use listing::{TaskEligibilityQuery, metadata_task};
pub(crate) use notice_port::TaskNoticePort;
pub use os_readout::TaskOsReadout;
pub(crate) use params::TaskRecordUpdateParams;
pub use params::{TaskAddParams, TaskUpdateParams};
pub(crate) use paths::ContextCreationAuthorization;
pub(crate) use paths::context_workspace_root;
pub(crate) use paths::{
    canonicalize_context_files_for_read, compute_task_add_warnings,
    normalize_context_files_for_write,
};
pub(crate) use plugin_apply_port::TaskPluginApplyPort;
pub(crate) use post_deploy::owed_criteria_json;
pub use post_deploy::{PostDeployOperatorRecord, PostDeployRecordRefusal};
pub(crate) use pr_closure::unsettled_claim_reason;
pub use proposed::ProposedTaskInput;
pub(crate) use provider_hold::AdmissionProviderPass;
pub use pull_request_links::PullRequestLinks;
pub(crate) use readiness_waiver::{
    readiness_waiver_history, refuse_filed_readiness_waiver, refuse_unauthorized_readiness_waiver,
};
pub(crate) use record_json::task_listing_field_json;
pub(crate) use record_json::task_record_json;
pub(crate) use record_json::task_show_field_json_with_row;
pub use record_json::task_show_json;
pub(crate) use records::TaskRecords;
pub(crate) use resident_port::{DisabledCycleRoutine, ResidentMandateAttachment, TaskResidentPort};
#[cfg(test)]
pub(crate) use resolves::FAIL_HISTORY_READ;
pub(crate) use resolves::{pending_resolves_history, pull_request_delivery};
pub(crate) use retained_candidate::RetainedCandidate;
pub(crate) use review_port::{OwnerQuestionEvidence, TaskReviewPort};
pub(crate) use schedule::schedule_hold_in;
pub(crate) use selector_match::task_selectors_contain_path;
pub(crate) use sweep_filing_port::TaskSweepFilingPort;
pub(crate) use sweep_filing_port::{
    AdmissionClosure, CiSweepAdmission, CiSweepAdmissionDecision, CiSweepAdmissionRequest,
    CiSweepFilingEvidence, CiSweepFilingSource, PromotionDecision,
};
pub use terminal_dates::TerminalTaskDates;
pub(crate) use terminal_dates::latest_status_entry_at;
pub use transient_infra::TransientInfraBlockedTask;
pub(crate) use validation_tools::positive_validation_tools;
pub(crate) use workspace_auto_port::TaskWorkspaceAutoPort;

/// What a task write needs from `codebase` [ORB-22625]: the transition into
/// done records the landed delivery's diff stats. `codebase` owns the landed
/// rows and sits above `task`, so a direct call from here would climb into
/// it; `app::codebase` implements this port on a struct holding the runtime,
/// bound in `app::port`.
pub(crate) trait TaskCodebasePort {
    /// On `task`'s transition into done from `previous_status`, record the
    /// diff stats of the landing its history's receipt names. Never fails
    /// the write: a missing commit or a store error is logged.
    fn record_landed_diff_stats_on_done(
        &self,
        previous_status: orbit_types::task::TaskStatus,
        task: &orbit_types::task::Task,
    );
}

#[cfg(test)]
pub(crate) mod tests;
