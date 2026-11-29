//! Task commands and coordinated record writes.

mod add;
mod artifact_export;
pub mod artifact_put_result;
mod automation_port;

pub(crate) mod base_revision;
mod baseline_hold;
mod baseline_repair;
pub(crate) mod batch_prepare;
mod block_cause;
pub(crate) mod blocked_recovery;
pub(crate) mod candidate_checkpoint;
mod ci_sweep_filing;
pub(crate) mod contention;
mod context_repair;
mod context_widening;
pub(crate) mod corpus_path;
mod corpus_port;
mod decision;
mod decision_channel;
mod desktop;
mod distributed_port;
pub(crate) mod escalation_triage_steps;
mod evolution_port;
mod executor_host_os;
mod experiment_port;
mod external_merge;
mod final_recovery;
mod finding_verification;
mod grants;
mod handoff_claim;
mod helpers;
mod human_format;
mod job_port;
pub(crate) mod legacy_decisions;
mod lifecycle;
pub(crate) mod light_delivery;
mod lint;
mod list_result;
mod listing;
mod mutation_audit;
mod mutation_proposals;
mod notice_port;
mod os_readout;
mod params;
mod paths;
pub(crate) mod pilot;

mod plugin_apply_port;
mod post_deploy;
mod pr_closure;
mod proposed;
mod provider_hold;
pub(crate) mod provider_limit;
mod pull_request_links;
mod query;
mod readiness_waiver;
mod record_json;
mod records;
mod requeue;
mod resident_port;
mod resolves;
mod retained_candidate;
mod review_port;
mod schedule;
mod screened;
mod selector_match;
mod steering;
mod sweep_filing_port;
mod terminal_dates;
mod transient_infra;
mod transitions;
mod update;
pub(crate) mod validation_tools;
mod workspace_auto_port;
mod write_response;

pub(crate) use baseline_hold::standing_baseline_hold_from_history;
pub(crate) use baseline_repair::BASELINE_RED_REPAIR_TAG;
use decision::raise as decision_raise;
pub(crate) use decision::rules as decision_rules;
pub(crate) use desktop::HandoffPullRequest;
pub use proposed::ProposedTaskInput;
pub(crate) use provider_hold::AdmissionProviderPass;
pub(crate) use retained_candidate::RetainedCandidate;
pub(crate) use schedule::schedule_hold_in;
pub use terminal_dates::TerminalTaskDates;
pub(crate) use terminal_dates::latest_status_entry_at;

/// The shared non-pruning footprint calculation. Task reads, projections,
/// reservations, status-derived locks, and the admission work that freezes a
/// claim's footprint all resolve declarations through it.
pub use crate::runtime::base::path::declared_context::{
    DeclaredContextFiles, declared_context_files,
};
pub use artifact_export::TaskArtifactRead;
pub(crate) use automation_port::{SourceGit, TaskAutomationPort};
pub(crate) use baseline_hold::refresh_baseline_holds_step;
pub use baseline_hold::{BASELINE_HOLD_REFRESH_JOB, BaselineHoldRefresh};
pub(crate) use block_cause::{
    Anchor, BlockCause, SettledFailure, actor_kind, classify_block, entry_marks_run,
};
pub(crate) use blocked_recovery::{
    BACKSTOP_DECISIONS, BACKSTOP_LANE_CONTRACT, BlockedRecoveryPreparation, recovery_checkout_path,
};
pub use blocked_recovery::{
    BLOCKED_TASK_RECOVERY_JOB, BlockEpisode, BlockedRecoveryInput, EpisodeDisposition,
    FinalRecoveryRecord, RecheckKind,
};
pub(crate) use blocked_recovery::{
    BLOCKED_TASK_TRIAGED_EVENT, TriageCandidacy, TriageTarget, triage_candidacy,
};
pub use contention::LockContentionReport;
pub(crate) use corpus_port::TaskCorpusPort;
pub(crate) use decision::DecisionHistoryMatches;
#[cfg(feature = "test-support")]
pub use decision::answer_checkpoint::with_decision_answer_checkpoint;
pub use decision::{DecisionListProfile, DecisionListQuery};
pub(crate) use decision::{
    decision_request_json, is_plugin_decision_holder, resident_triage_refusal,
};
pub(crate) use decision_channel::ApplyToolAllowlist;
pub use decision_channel::dkim::DkimTxtResolver;
#[cfg(feature = "test-support")]
pub use decision_channel::dkim::test_support::with_decision_dkim_resolver;
pub use decision_channel::{
    DecisionApplyTool, DecisionApplyToolState, DecisionChannelInfo, DecisionDigest,
    DecisionSubmitCaller, DecisionSubmitParams,
};
pub use decision_raise::AgentDecisionRaise;
#[cfg(feature = "test-support")]
pub use decision_raise::raise_checkpoint::with_decision_raise_checkpoint;
pub use decision_rules::{
    ConsolidationAnswer, CorpusDecisionDocument, CorpusDecisionRule, CorpusDigest,
    CorpusRuleStatus, ProposedCorpusDocument, citable_decision_rules, consolidate_decision_corpus,
    corpus_content_digest, parse_decision_rules,
};
pub(crate) use distributed_port::TaskDistributedPort;
pub(crate) use distributed_port::execution_claim_phase_label;
pub(crate) use escalation_triage_steps::PILOT_WARNING_TRIAGED_EVENT;
pub(crate) use escalation_triage_steps::{PilotWarningCandidacy, pilot_warning_candidacy};
pub use escalation_triage_steps::{PilotWarningDecision, PilotWarningTriageRequest};
pub(crate) use evolution_port::TaskEvolutionPort;
pub(crate) use experiment_port::TaskExperimentPort;
pub(crate) use final_recovery::TERMINAL_REFUSAL_MARK;
pub use final_recovery::{
    FINAL_RECOVERY_REQUEUED_EVENT, FinalRecoveryCompletion, FinalRecoveryOutcome,
    FinalRecoveryRequest, FinalRecoveryRequeueBound, FinalRecoveryTaskRevision,
};
pub(crate) use finding_verification::{
    AnalyzedFinding, InvalidFinding, VerdictWrite, crew_named_by, finding_fingerprint,
    latest_verification,
};
pub(crate) use finding_verification::{
    FindingEvidence, REVIEW_FINDING_TAGS, VerdictConfidence, is_review_finding,
};
pub use finding_verification::{FindingVerdict, VerdictSource};
use job_port::CrewPools;
pub(crate) use job_port::{DeliveryCompletion, NativePublicationIdentity, TaskJobPort};
pub(crate) use lint::TaskLintReport;
pub use lint::{TaskLintFinding, TaskLintSeverity};
pub use list_result::{TaskListResultPolicy, TaskListResultProfile};
pub use listing::{
    TaskCandidateKey, TaskCandidateKeys, TaskCandidates, TaskListFilter, TaskListHydration,
    TaskListQuery, TaskPage, TaskRow,
};
pub(crate) use listing::{TaskEligibilityQuery, metadata_task};
pub(crate) use mutation_audit::current_task_write_provenance;
pub use mutation_audit::{
    TASK_MUTATION_AUDIT_COMMAND, TaskMutationAudit, audit_status_for_task_mutation_error,
    with_task_write_provenance,
};
pub(crate) use notice_port::TaskNoticePort;
pub use os_readout::TaskOsReadout;
pub(crate) use params::TaskRecordUpdateParams;
pub use params::{TaskAddParams, TaskUpdateParams};
pub(crate) use paths::ContextCreationAuthorization;
pub(crate) use pilot::pilot_assessable_status;
pub use pilot::task_pilot_warnings;
pub(crate) use pilot::{
    HostOperationalHold, MachineRequirement, NativeOsHold, NativeOsRequirement, NoDiffClosure,
    OperatorValidationHold, OperatorValidationRequirement, PILOT_VERIFIED_NO_DIFF,
    PilotAdmissionHold, VerifiedNoDiff, normalize_pilot_self_blockers,
    operator_validation_requirements, pilot_blocker_task_ids, warning_hold_findings,
};
pub(crate) use plugin_apply_port::TaskPluginApplyPort;
pub(crate) use post_deploy::owed_criteria_json;
pub use post_deploy::{PostDeployOperatorRecord, PostDeployRecordRefusal};
pub use provider_limit::{
    CrewUsagePressure, ProviderLimitReading, ProviderLimitThreshold, ProviderUsageStatus,
    UsagePressure, short_time,
};
pub use pull_request_links::PullRequestLinks;
pub(crate) use record_json::task_listing_field_json;
pub(crate) use record_json::task_record_json;
pub use record_json::task_show_json;
pub(crate) use records::TaskRecords;
pub(crate) use resident_port::{DisabledCycleRoutine, ResidentMandateAttachment, TaskResidentPort};
pub(crate) use review_port::{OwnerQuestionEvidence, TaskReviewPort};
pub use screened::{ScreenedTaskWrite, TaskUpdateAuthority, TaskUpdateIdentity, TaskWriteScreen};
pub(crate) use selector_match::task_selectors_contain_path;
pub(crate) use sweep_filing_port::TaskSweepFilingPort;
pub(crate) use sweep_filing_port::{
    AdmissionClosure, CiSweepAdmission, CiSweepAdmissionDecision, CiSweepAdmissionRequest,
    CiSweepFilingEvidence, CiSweepFilingSource, PromotionDecision,
};
pub use transient_infra::TransientInfraBlockedTask;
pub use transitions::{InfraBlockedTask, TaskStartRequest};
pub(crate) use validation_tools::positive_validation_tools;
pub(crate) use workspace_auto_port::TaskWorkspaceAutoPort;
pub use write_response::{
    DashboardPageReads, TaskWriteMetadata, TaskWriteResponsePolicy, active_task_triage_map,
    job_run_is_locally_navigable, link_pull_requests, mark_readiness_preparing,
    screened_task_write_response_json, summary_status_transitions,
    task_detail_with_dashboard_extras, task_write_response_from_tool_answer,
    task_write_response_json, tasks_in_pilot_preparation,
};
pub(crate) use write_response::{TaskFieldProjection, task_fields_response_json_projected};
pub(crate) use write_response::{
    task_fields_response_json_projected_hydrated, task_reference_status_index,
};

pub use external_merge::{
    AutoLanding, ExternalMergeSettlement, ExternalMergeSettlementProfile, FOLLOW_UP_OWNER_OPERATOR,
    LANDING_FOLLOW_UP_EVENT, LandingFollowUp,
};
pub(crate) use external_merge::{
    PullRequestMergeAttribution, audited_forge_merge, audited_private_vcs_merge,
    settled_merge_commit,
};
pub(crate) use helpers::{SYSTEM_ACTOR_LABEL, TaskAttributionInput, assemble_task_attribution};
pub use lifecycle::EXTERNAL_MERGE_SETTLED_EVENT;
pub(crate) use lifecycle::{
    claim_recovery_targets, ensure_claim_recovery_target, ensure_completion_gates,
    ensure_completion_run_stopped, ensure_post_deploy_criteria_met, ensure_task_has_execution_plan,
    in_progress_transition_requires_plan, is_operator_rescue_close,
};
pub(crate) use lifecycle::{task_status_transition_allowed, task_status_transition_required_field};
pub(crate) use paths::context_workspace_root;
pub(crate) use resolves::pull_request_delivery;
pub(crate) use update::admit_agent_artifact;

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
mod tests;
