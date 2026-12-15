//! The task app: every task and decision command, whichever surface sent it.
//!
//! A surface builds a [`Command`], calls [`exec`] and renders the
//! [`Outcome`]. `exec` runs through `app/exec/`, which admits and audits the
//! command; the flows here do neither. The app owns the writer of its
//! `task.mutation` row (`audit.rs`), which the chokepoint calls.
//!
//! A command is one of three kinds:
//!
//! - A verb of the task or decision operation registry, with fields under
//!   that verb's spec: [`Command::Operation`] and [`Command::Decision`]. The
//!   command line, the generic tool entry and the dashboard all send these,
//!   so `orbit task add`, `orbit.task.add` and `POST /api/tasks` end in the
//!   same arm.
//! - A task command that has no registry verb and stays hand-written on the
//!   command line: archive, locks contention, recheck-blocked,
//!   settle-merged, export, import, reindex and publication; and
//!   `orbit act check`, which reads the host's pre-approved act lines.
//! - A read model or a record the dashboard takes: [`Command::Read`] and
//!   [`Command::Record`].
//!
//! Decision commands call the flows in `decision` and `decision_channel`.
//! Its tool-field parsers and JSON projections live in `input.rs` and `json.rs`.
//!
//! Tier: core. Names: none.

mod add;
mod agent_port;
mod artifact_export;
pub mod artifact_put_result;
mod audit;
mod automation_port;
mod base_revision;
mod baseline_hold;
mod baseline_repair;
mod batch_prepare;
mod block_cause;
mod blocked_recovery;
mod bundle_publication;
mod candidate_checkpoint;
mod ci_sweep_filing;
pub(crate) mod ci_sweep_resolution;
mod conflict_repair;
mod contention;
mod context_repair;
mod context_widening;
mod corpus_path;
mod create;
mod crew_draw;
mod decision;
mod decision_channel;
mod decision_dispatch;
mod desktop;
mod distributed_port;
mod engine_host_port;
mod escalation_triage_step;
mod executor_host_os_limit;
mod experiment_port;
mod external_merge;
mod final_recovery;
mod finding_verification;
mod grant;
mod handoff_claim;
mod helpers;
mod human_format;
mod input;
mod job_crew_port;
mod job_dispatch_port;
mod job_name;
mod job_publication_port;
mod job_run_read_port;
mod json;
// compat-until: 2026-11-11 (cbece167592f, ORB-15717)
mod legacy_decision;
mod lifecycle;
mod light_delivery;
mod lint;
mod list_result;
mod listing;
mod mutation_audit;
mod mutation_proposal;
mod notice_port;
mod operation;
mod os_readout;
mod owner_source_identity;
mod params;
mod paths;
pub(crate) mod pilot;
mod pilot_note;
mod pilot_reservation;
mod plugin_apply_port;
mod post_deploy;
mod pr_closure;
mod projection;
mod proposed;
mod provider_hold;
mod provider_limit;
mod publication;
mod pull_request_links;
mod query;
mod read;
mod readiness_waiver;
pub(crate) mod record_actor;
mod record_json;
mod records;
mod requeue;
mod resident_port;
mod resolve;
mod retained_candidate;
mod retry_key;
mod review_port;
mod riskiness_port;
mod row;
mod schedule;
mod screened;
mod selector_match;
mod show;
mod steering;
mod surface;
mod sweep_filing_port;
mod terminal_dates;
mod transient_infra;
mod transition;
mod update;
mod upgrade_readmission;
mod validation_tool;
mod web;
mod workspace_auto_port;
mod write;
mod write_response;

use orbit_common::OrbitError;
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_store::TaskCompletionByComplexity;
use orbit_tools::{ActivityBinding, ReservationOwnerContext};
use orbit_types::identity::HumanCrew;
use orbit_types::task::{DecisionRequest, PilotAdmissionOperatorRecord, Task, TaskStatus};
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::JobRun;
use orbit_types::workspace::WorkspacePublicationBinding;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::Arc;

use super::exec::{self, App, DashboardOrigin, DashboardRow, Operation, Session, SessionAudit};
use crate::Core;
use crate::migrate::task_bundle::{ExportOutcome, ImportOutcome, ReindexOutcome};
use bundle_publication::PublicationRestoreOutcome;

#[cfg(not(feature = "test-support"))]
pub(crate) use crate::runtime::base::path::declared_context::DeclaredContextFiles;
#[cfg(not(feature = "test-support"))]
pub(crate) use add::{TaskAddOptions, add_task, add_task_with_options, validate_required_tools};
pub(crate) use agent_port::TaskAgentPort;
pub(crate) use automation_port::{SourceGit, TaskAutomationPort};
pub(crate) use base_revision::{commit_at, read_blob_at};
pub(crate) use base_revision::{fetched_base_commit, run_base_revision, workspace_base_revision};
pub(crate) use baseline_hold::refresh_baseline_holds_step;
#[cfg(not(feature = "test-support"))]
pub(crate) use baseline_hold::run_baseline_hold_tick;
pub(crate) use baseline_hold::standing_baseline_hold;
pub(crate) use baseline_hold::standing_baseline_hold_from_history;
pub(crate) use baseline_repair::BASELINE_RED_REPAIR_TAG;
pub(crate) use block_cause::{
    Anchor, BlockCause, SettledFailure, actor_kind, classify_block, entry_marks_run,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use blocked_recovery::run_blocked_task_recovery_tick;
pub(crate) use blocked_recovery::steps::{
    apply as apply_blocked_recovery_step, prepare as prepare_blocked_recovery_step,
};
pub(crate) use blocked_recovery::{
    BACKSTOP_DECISIONS, BACKSTOP_LANE_CONTRACT, BLOCKED_TASK_TRIAGED_EVENT,
    BlockedRecoveryPreparation, LegacyBlockedTriageDisposition, LegacyBlockedTriageOutcome,
    LegacyBlockedTriageRecord, NextStepPress, TriageCandidacy, TriageTarget, block_json,
    blocked_task_recovery_disabled_reason, blocked_triage_view, create_recovery_checkout,
    decode_blocked_task_triaged, is_legacy_triage_requeue_binding, next_step_card,
    recovery_checkout_path, remove_recovery_checkout, run_next_step, triage_candidacy,
    why_stuck_next_steps,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use blocked_recovery::{
    BLOCKED_TASK_RECOVERY_JOB, BlockedRecoveryInput, EpisodeDisposition, FinalRecoveryRecord,
    blocked_next_step, blocked_recovery_views,
};
pub(crate) use ci_sweep_filing::FailedOperatorCover;
pub(crate) use conflict_repair::ConflictSourceRepairRoute;
#[cfg(not(feature = "test-support"))]
pub(crate) use contention::task_lock_contention;
#[cfg(not(feature = "test-support"))]
pub(crate) use context_repair::{
    plan_context_file_restore, restore_pruned_context_files, sweep_context_repairs,
};
pub(crate) use context_widening::widen_context_files_for_paths;
pub(crate) use create::{TaskCreateCaller, assemble_task_add_params, parse_task_create_status};
pub(crate) use crew_draw::{
    AutoEffortSubject, CreationCrewAssignment, CrewCandidate, CrewPoolDraw, InspectionPool,
    PROVIDER_LIMIT_REASSIGNMENT_PREFIX, auto_effort_note, auto_task_minted,
};
pub use decision::DecisionListQuery;
pub(crate) use decision::host_acts;
#[cfg(not(feature = "test-support"))]
pub(crate) use decision::raise::AgentDecisionRaise;
pub(crate) use decision::raise::AgentDecisionRaised;
pub(crate) use decision::{
    ActCouncils, CouncilCaller, act_councils_sit, council_member_read, singular_field,
};
pub(crate) use decision::{ActRaiser, live_allowed_line};
pub(crate) use decision::{
    DecisionHistoryMatches, DecisionRaiseInput, DecisionWakeReads,
    archive_ended_act_request_holders, decision_holder_params, decision_human_crew,
    decision_request_json, is_plugin_decision_holder, normalize_decision_question,
    resident_triage_refusal,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use decision::{
    DecisionListProfile, answer_decision_request_as_human, decision_request_shown,
    get_decision_request, get_task_decision_requests, list_decision_requests,
    list_decision_requests_projected, open_decisions_json, raise_agent_decision_request,
    reverse_decision_answer, set_decision_rule_auto,
};
pub(crate) use decision::{
    answer_decision_request_as_human_with_commit_hook, answer_final_recovery_triage_as_resident,
    find_decision_request, has_open_plugin_decision, list_decision_requests_with_warnings,
    local_task_decision_requests, observe_local_task_decision_requests_in,
    open_decision_summaries_json, open_decisions_compact_json, raise_plugin_decision,
    search_decision_history, task_decision_requests_in,
};
pub(crate) use decision::{
    call_card, checked_write_call, complete_when_every_act_applied, free_form_act_digest,
    operator_session, record_act_row, script_act_digest,
};
pub(crate) use decision_channel::ApplyToolAllowlist;
pub use decision_channel::{DecisionApplyTool, DecisionApplyToolState, DecisionChannelInfo};
#[cfg(not(feature = "test-support"))]
pub(crate) use decision_channel::{
    DecisionSubmitCaller, DecisionSubmitParams, decision_digest, list_decision_channels,
    register_decision_channel_with_dkim_requirement, revoke_decision_channel,
    rotate_decision_channel_key, submit_decision_via_channel,
};
pub(crate) use desktop::{
    HandoffPullRequest, bounded_text, criteria, desktop_foreign_execution,
    desktop_task_snapshot_page, observe_handoff_pull_request, observe_pull_request_status,
    pull_request_unreadable, read_pull_request_status,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use desktop::{desktop_task_snapshot, desktop_task_write};
pub(crate) use distributed_port::TaskDistributedPort;
pub(crate) use distributed_port::execution_claim_phase_label;
pub(crate) use engine_host_port::EngineHostPort;
pub(crate) use escalation_triage_step::prepare as prepare_escalation_triage_step;
pub(crate) use escalation_triage_step::{
    PILOT_WARNING_TRIAGED_EVENT, PilotWarningCandidacy, TriageInspectionProof,
    check_triage_inspection_proof, observe_pilot_warning_candidacy, pilot_warning_candidacy,
    pilot_warning_candidacy_of, triaged_at,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use escalation_triage_step::{
    PilotWarningDecision, PilotWarningTriageRequest, pilot_warning_candidates_json,
    record_pilot_warning_triage,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use executor_host_os_limit::task_host_fleet_note;
pub(crate) use executor_host_os_limit::{
    crew_runs_on_host, crew_runs_on_hosts, crew_runs_on_os, crew_runs_on_serving_host,
    refuse_unsatisfiable_os_crew,
};
pub(crate) use experiment_port::TaskExperimentPort;
pub(crate) use external_merge::{
    LandingStops, PullRequestMergeAttribution, STALLED_REVIEW_AFTER, audited_delivery_refreshes,
    audited_forge_merge, audited_private_vcs_merge, delivery_target_branch,
    open_recorded_pull_requests, preflight_handoff_landing, refresh_held_delivery_pull_request,
    refresh_run_delivery_pull_request, settle_externally_merged_task_as,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use external_merge::{
    land_completion_authorized_tasks, land_task_pull_request, refresh_task_pull_request,
    settle_externally_merged_task, settle_externally_merged_tasks, settle_recovered_claim_merge,
};
pub(crate) use external_merge::{offer_completion_wait, pending_operator_merge};
pub(crate) use final_recovery::wait::{RecoveryWait, recovery_wait, recovery_wait_in};
pub(crate) use final_recovery::{
    FINAL_RECOVERY_COMPLETED_EVENT, FinalRecoveryTaskRevision, TERMINAL_REFUSAL_MARK,
    apply_classified_final_recovery, recorded_final_recovery, recorded_final_recovery_with,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use final_recovery::{
    FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest, FinalRecoveryRequeueBound,
    apply_final_recovery, final_recovery_revision,
};
pub(crate) use finding_verification::{
    AnalyzedFinding, InvalidFinding, VerdictWrite, crew_named_by, finding_fingerprint,
    latest_verification,
};
pub(crate) use finding_verification::{
    FindingEvidence, REVIEW_FINDING_TAGS, VerdictConfidence, is_review_finding, review_filed,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use finding_verification::{FindingVerdict, VerdictSource};
pub(crate) use finding_verification::{draw_finding_verifier, reject_invalid_finding};
pub(crate) use grant::{refuse_run_bound_tool_names, validate_granted_tools};
pub(crate) use handoff_claim::landing_claim;
pub(crate) use helpers::{
    SYSTEM_ACTOR_LABEL, TaskAttributionInput, assemble_task_attribution,
    authoritative_recovery_outcome, effective_actor_label,
};
pub(crate) use helpers::{
    authored_role_value, build_task_comments, crew_assigned_history, describe_optional_field_value,
    implementation_label, is_automation_actor,
};
pub(crate) use human_format::human_task_format_warnings;
pub(crate) use input::parse_artifacts;
pub(crate) use job_crew_port::{CrewPools, TaskCrewPoolPort};
pub(crate) use job_dispatch_port::{ActFailure, TaskDispatchPort};
pub use job_name::{ESCALATION_TRIAGE_JOB, FINDING_VERIFICATION_JOB};
pub(crate) use job_publication_port::{NativePublicationIdentity, TaskPublicationPort};
pub(crate) use job_run_read_port::{
    DeliveryAttentionRead, DeliveryCompletion, TaskPageRunReads, TaskRunReadPort,
};
pub(crate) use json::serialize_task;
pub(crate) use light_delivery::owner_light_delivery;
pub(crate) use light_delivery::{
    carries, light_delivery_decision, record_light_delivery, review_skip_decisions,
};
pub(crate) use lint::TaskLintReport;
#[cfg(not(feature = "test-support"))]
pub(crate) use lint::lint_task;
pub(crate) use mutation_audit::current_task_write_provenance;
#[cfg(not(feature = "test-support"))]
pub(crate) use mutation_audit::{
    TaskMutationAudit, audit_status_for_task_mutation_error, record_task_mutation_audit,
    resolve_task_mutation_audit_role, with_task_write_provenance,
};
pub(crate) use mutation_proposal::{
    admit_mutation_proposal, apply_reviewed_mutation_proposals, ensure_mutation_proposals_applied,
    unapplied_mutation_proposals,
};
pub(crate) use notice_port::TaskNoticePort;
pub(crate) use operation::parse_task_status;
#[cfg(not(feature = "test-support"))]
pub(crate) use os_readout::TaskOsReadout;
pub(crate) use owner_source_identity::{OwnerSourceIdentityRefusal, PipelineWaitPublication};
pub(crate) use params::TaskRecordUpdateParams;
pub(crate) use paths::ContextCreationAuthorization;
pub(crate) use paths::context_workspace_root;
#[cfg(test)]
pub(crate) use paths::ensure_context_selectors_exist;
pub(crate) use paths::{
    authorize_files_with_existing_parents, authorize_missing_context, context_creation_state,
    ensure_context_selectors_exist_for_task_write,
};
pub(crate) use paths::{
    canonicalize_context_files_for_read, compute_task_add_warnings,
    normalize_context_files_for_write,
};
pub(crate) use pilot_note::{admitted_pilot_notes_at, resolve_pilot_note_at};
pub(crate) use pilot_reservation::{PilotFingerprints, PilotTaskReservation, SUPERSEDED_BY_SOURCE};
pub(crate) use plugin_apply_port::TaskPluginApplyPort;
pub(crate) use post_deploy::owed_criteria_json;
#[cfg(not(feature = "test-support"))]
pub(crate) use post_deploy::record_post_deploy_as_human;
pub(crate) use post_deploy::{
    admit_owed_criteria, check_owed_criteria, outstanding_owed_criteria, post_deploy_resolution,
};
pub(crate) use pr_closure::unsettled_claim_reason;
pub(crate) use pr_closure::{
    accepted_handoff_pull_requests_with_claims, close_task_prs_after_requeue,
    close_task_prs_after_transition, delivery_authors, live_task_delivery, live_task_delivery_with,
    live_task_run, unsettled_task_claim_with_claims,
};
pub use projection::stamp_human_crew;
#[cfg(not(feature = "test-support"))]
pub(crate) use proposed::create_proposed_task;
pub(crate) use provider_hold::AdmissionProviderPass;
pub(crate) use provider_hold::{
    admission_provider_hold, held_claimed_leaf_crew_candidates, held_crew_candidates,
    provider_backoff_deferral, remember_admission_provider_holds,
};
pub(crate) use provider_limit::attempts as usage_attempts;
pub use provider_limit::{CrewUsagePressure, ProviderLimitReading, ProviderUsageStatus};
pub(crate) use provider_limit::{
    ProviderLimit, ProviderLimitWait, ProviderLimitWaits, UsagePressure, UsagePressureRead,
    admissible_claimed_leaf_crew_candidates, admissible_crew_candidates, explicit_task_crew,
    provider_limit_deferral, provider_limit_gate, provider_limit_reassignment_overridden,
    provider_limit_waits, usage_pressure_read,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use provider_limit::{provider_limits_view, short_time};
#[cfg(not(feature = "test-support"))]
pub(crate) use pull_request_links::PullRequestLinks;
pub(crate) use pull_request_links::origin_repository;
#[cfg(not(feature = "test-support"))]
pub(crate) use query::{
    browser_kit_backlog_waits, dependency_history, dependency_status_index, get_dependency_history,
    get_dependency_task, get_task, get_task_artifact, get_task_artifact_manifest,
    get_task_artifacts, get_task_comments, get_task_history, host_os_backlog_warning,
    list_run_tasks, list_task_metadata, list_task_metadata_by_tags, list_task_metadata_for_ids,
    list_task_metadata_with_any_tag, list_tasks, list_tasks_by_tags, list_tasks_filtered,
    observe_dependency_status_index, observe_task_metadata_for_ids, registered_task_workspace,
    resolve_dependency_task, satisfy_completed_archived_dependencies, search_tasks_filtered,
    task_completion_by_complexity, task_complexity_by_id, task_defect_filings, task_status_index,
    task_terminal_transitions, warning_prerequisite_is_done,
};
pub(crate) use query::{
    dependency_task_is_readable, get_task_artifact_inline, get_task_histories,
    in_task_read_section, observe_task, observe_task_artifact, search_tasks_visit,
    task_bundle_stamps, task_has_all_normalized_tags, task_history_stamps,
    task_lifecycle_stamps_matching, with_task_comment_write_locked, with_task_write_locked,
};
pub(crate) use readiness_waiver::{
    readiness_waiver_history, refuse_filed_readiness_waiver, refuse_unauthorized_readiness_waiver,
};
pub(crate) use record_json::observe_task_show_json;
pub(crate) use record_json::task_listing_field_json;
pub(crate) use record_json::task_record_json;
#[cfg(not(feature = "test-support"))]
pub(crate) use record_json::task_row_with_sidecars;
pub(crate) use record_json::task_show_field_json_with_row;
#[cfg(not(feature = "test-support"))]
pub(crate) use record_json::task_show_json;
pub(crate) use records::TaskRecords;
#[cfg(not(feature = "test-support"))]
pub(crate) use records::{
    inspect_execution_claims, inspect_live_execution_claims, inspect_task_execution_claims,
    mutate_execution_claim, resolve_execution_claims, resolve_task_execution_claims,
};
pub(crate) use records::{
    mutate_execution_claim_guarded, mutate_execution_claim_outcome,
    record_deferred_branch_observation, verify_worker_claim, worker_claim_steering,
};
pub(crate) use requeue::{
    CandidateRequeue, authenticate_published_backlog_return,
    authenticate_published_backlog_return_with, current_run_requeue_stands, handoff_receipt,
    is_requeue_record, preserved_candidate_bound_with, requeue_blocked_task_as_resident,
    rewrite_strands_candidate, rewrite_strands_candidate_with, run_published_through_pipeline,
    unsettled_run, unsettled_run_with, write_candidate_requeue,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use requeue::{
    OperatorRequeueDisposition, requeue_task_as_operator, task_has_discardable_candidate,
};
pub(crate) use resident_port::{
    DisabledCycleRoutine, ResidentMandateAttachment, ShortfallAcceptanceRecord, TaskResidentPort,
    TaskResidentTicket,
};
#[cfg(test)]
pub(crate) use resolve::FAIL_HISTORY_READ;
pub(crate) use resolve::{append_system_history, record_resolves_side_effects};
pub(crate) use resolve::{pending_resolves_history, pull_request_delivery};
pub(crate) use retained_candidate::RetainedCandidate;
pub(crate) use retained_candidate::{retained_candidate, retained_patch};
pub(crate) use retry_key::RetryKey;
pub(crate) use review_port::{HandoffLandingReview, OwnerQuestionEvidence, TaskReviewPort};
pub(crate) use riskiness_port::TASK_RISKINESS_ESTIMATOR_VERSION;
pub(crate) use row::task_bundle_scan_result;
#[cfg(not(feature = "test-support"))]
pub(crate) use row::{TaskCandidateKey, TaskCandidateKeys, TaskListHydration, TaskPage, TaskRow};
pub(crate) use row::{TaskEligibilityQuery, metadata_task};
#[cfg(not(feature = "test-support"))]
pub(crate) use row::{
    get_listed_task_row, get_task_row, observe_listed_task_row, observe_open_task_metadata,
    observe_task_candidate_key_pages, observe_task_candidate_keys, observe_task_candidates,
    observe_task_metadata, observe_task_row, observe_task_row_pages, observe_task_rows,
    query_task_rows, query_task_rows_status_aware, task_candidate_keys, task_candidates,
    task_status_index_for,
};
pub(crate) use row::{listed_task_row, task_eligibility};
pub(crate) use schedule::schedule_hold_in;
pub(crate) use schedule::{record_schedule_override, schedule_hold};
pub use screened::TaskUpdateAuthority;
#[cfg(not(feature = "test-support"))]
pub(crate) use screened::{
    ScreenedTaskWrite, TaskUpdateIdentity, TaskWriteScreen, add_task_screened,
    approve_task_dashboard_screened, approve_task_screened, update_task_screened,
    update_task_screened_with_note,
};
pub(crate) use screened::{
    add_task_screened_guarded, start_task_screened, transition_task_to_backlog_screened,
    update_task_screened_for_tool,
};
pub(crate) use selector_match::task_selectors_contain_path;
pub(crate) use steering::{admit_steering_round, steer_task_prompt, steering_gate_reading};
pub(crate) use sweep_filing_port::TaskSweepFilingPort;
pub(crate) use sweep_filing_port::{
    AdmissionClosure, CiSweepAdmission, CiSweepAdmissionDecision, CiSweepAdmissionRequest,
    CiSweepFilingEvidence, CiSweepFilingSource, PromotionDecision,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use terminal_dates::TerminalTaskDates;
pub(crate) use terminal_dates::latest_status_entry_at;
#[cfg(not(feature = "test-support"))]
pub(crate) use terminal_dates::task_terminal_dates;
#[cfg(not(feature = "test-support"))]
pub(crate) use transient_infra::{
    requeue_cleared_transient_infra_blocks, transient_infra_blocked_tasks,
};
pub use transition::{DashboardClose, InfraBlockedTask};
pub(crate) use transition::{
    DeferredApprovalEffects, INFRA_BLOCK_CLEARED_EVENT, admit_task_for_workflow_as_system,
    approve_task_for_dashboard, approve_task_guarded_deferring_effects,
    approve_task_guarding_run_ownership, approve_task_with_decision, claim_recovery_targets,
    ensure_claim_recovery_target, ensure_completion_gates, ensure_completion_run_stopped,
    ensure_post_deploy_criteria_met, ensure_resolves_are_workspace_local,
    ensure_status_change_allowed, ensure_task_can_enter_workflow_as_system,
    ensure_task_can_enter_workflow_honouring_schedule, ensure_task_has_execution_plan,
    guard_open_approval_decision, in_progress_transition_requires_plan, is_operator_rescue_close,
    live_local_run_owning, live_local_run_owning_except, reject_blocked_task_for_triage_decision,
    reject_task_with_identity, run_deferred_approval_effects, start_task_as_system,
    task_status_transition_allowed, task_status_transition_required_field,
    transition_task_to_backlog_with_identity, workflow_admissible_statuses,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use transition::{
    EXTERNAL_MERGE_SETTLED_EVENT, TaskStartRequest, archive_task_as_operator, delete_task_guarded,
    infra_blocked_in_rows, infra_blocked_tasks, reject_task, requeue_cleared_infra_blocked_tasks,
    start_task_with_identity_and_crew,
};
pub(crate) use transition::{ensure_task_not_closing, task_close_in_progress};
pub(crate) use update::{
    TaskFieldWriter, admit_agent_artifact, ensure_seat_admitted, may_publish_live_mandate,
    task_field_writer, update_task, update_task_as_decision_automation, update_task_as_precedent,
    update_task_as_system, update_task_with_owner, validate_and_normalize_task_field_edits,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use update::{
    force_update_task_with_identity, update_task_as_human, update_task_from_activity,
    update_task_with_identity,
};
pub(crate) use upgrade_readmission::{upgrade_readmission_deferral, upgrade_settled};
pub(crate) use validation_tool::positive_validation_tools;
pub(crate) use workspace_auto_port::TaskWorkspaceAutoPort;
#[cfg(not(feature = "test-support"))]
pub(crate) use write_response::{
    DashboardPageReads, TaskWriteMetadata, TaskWriteResponsePolicy, active_task_triage_map,
    job_run_is_locally_navigable, link_pull_requests, mark_readiness_preparing,
    screened_task_write_response_json, summary_status_transitions,
    task_detail_with_dashboard_extras, task_write_response_from_tool_answer,
    task_write_response_json, tasks_in_pilot_preparation,
};
pub(crate) use write_response::{
    TaskFieldProjection, task_fields_response_json_projected_hydrated, task_reference_status_index,
};
// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use crate::migrate::task_bundle::{ExportSelection, ImportAction, ImportConflictPolicy};
pub use artifact_export::TaskArtifactRead;
pub(crate) use bundle_publication::run_task_publication;
pub use bundle_publication::{
    AttachmentPolicy, AttachmentPolicyKind, PublicationFreshness, PublicationInspection,
    PublicationPublishOutcome, PublicationPublishStatus, PublicationRecoveryCompleteness,
    PublicationRenderAuthority, ScannerFailureBehavior,
};
pub(crate) use bundle_publication::{
    PublicationInspectRequest, PublicationRestoreMode, PublicationRestoreRequest,
};
pub use bundle_publication::{
    inspect_task_publication, publish_bound_task_publication, publish_task_publication,
    rebind_task_publication_source, record_task_publication_source, restore_task_publication,
};
pub use contention::LockContentionReport;
pub use create::TaskCreateInput;
pub use external_merge::{ExternalMergeSettlement, ExternalMergeSettlementProfile};
pub use list_result::{TaskListResultPolicy, TaskListResultProfile};
pub use params::{TaskAddParams, TaskUpdateParams};
pub use post_deploy::{PostDeployOperatorRecord, PostDeployRecordRefusal};
pub use proposed::ProposedTaskInput;
pub use riskiness_port::TaskRiskinessEstimator;
pub use row::{TaskListFilter, TaskListQuery};
pub use transient_infra::TransientInfraBlockedTask;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use add::{TaskAddOptions, add_task, add_task_with_options, validate_required_tools};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use blocked_recovery::{
    BLOCKED_TASK_RECOVERY_JOB, BlockedRecoveryInput, EpisodeDisposition, FinalRecoveryRecord,
    RecheckKind, blocked_next_step, blocked_recovery_view, blocked_recovery_views,
    recheck_blocked_tasks, run_blocked_task_recovery_tick,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use candidate_checkpoint::install_candidate_selection_checkpoint;
#[cfg(feature = "test-support")]
pub use decision::answer_checkpoint::{
    with_decision_answer_checkpoint, with_handoff_landing_lock_probe,
    with_handoff_landing_merge_checkpoint,
};
#[cfg(feature = "test-support")]
pub use decision::raise::AgentDecisionRaise;
#[cfg(feature = "test-support")]
pub use decision::raise::raise_checkpoint::with_decision_raise_checkpoint;
#[cfg(feature = "test-support")]
pub use decision::rules::{
    CorpusDecisionDocument, CorpusDecisionRule, CorpusDigest, CorpusRuleStatus,
    citable_decision_rules, corpus_content_digest, parse_decision_rules,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use decision::{
    DecisionListProfile, answer_decision_request_as_human, decision_request_shown,
    get_decision_request, get_task_decision_requests, list_decision_requests,
    list_decision_requests_projected, open_decisions_json, raise_agent_decision_request,
    reverse_decision_answer, set_decision_rule_auto,
};
#[cfg(feature = "test-support")]
pub use decision_channel::dkim::DkimTxtResolver;
#[cfg(feature = "test-support")]
pub use decision_channel::dkim::test_support::with_decision_dkim_resolver;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use decision_channel::{
    DecisionDigest, DecisionSubmitCaller, DecisionSubmitParams, decision_digest,
    list_decision_channels, mint_decision_token, register_decision_channel,
    register_decision_channel_with_dkim_requirement, revoke_decision_channel,
    rotate_decision_channel_key, submit_decision_via_channel,
    submit_decision_via_channel_with_resolver, with_decision_channel_store_write_hook,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use desktop::{desktop_task_snapshot, desktop_task_write};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use escalation_triage_step::{
    PilotWarningDecision, PilotWarningTriageRequest, pilot_warning_candidates_json,
    record_pilot_warning_triage,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use external_merge::{
    LANDING_FOLLOW_UP_EVENT, LANDING_STOP_ASKED_EVENT, LANDING_STOP_DECISION_TAG, LandingFollowUp,
    LandingStopAsked, land_completion_authorized_tasks, land_task_pull_request,
    refresh_task_pull_request, settle_externally_merged_task, settle_externally_merged_tasks,
    settle_recovered_claim_merge,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use final_recovery::{
    FINAL_RECOVERY_REQUEUED_EVENT, FinalRecoveryCompletion, FinalRecoveryOutcome,
    FinalRecoveryRequest, FinalRecoveryRequeueBound, apply_final_recovery, final_recovery_revision,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use mutation_audit::{
    TASK_MUTATION_AUDIT_COMMAND, TaskMutationAudit, audit_status_for_task_mutation_error,
    record_task_mutation_audit, resolve_task_mutation_audit_role, with_task_write_provenance,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use provider_limit::{provider_limits_view, short_time};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use requeue::{
    OperatorRequeueDisposition, requeue_task_as_operator, task_has_discardable_candidate,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use screened::{
    ScreenedTaskWrite, TaskUpdateIdentity, TaskWriteScreen, add_task_screened,
    approve_task_dashboard_screened, approve_task_screened, update_task_screened,
    update_task_screened_with_note,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use transition::{
    EXTERNAL_MERGE_SETTLED_EVENT, TaskStartRequest, approve_task, archive_task_as_operator,
    delete_task, delete_task_guarded, infra_blocked_in_rows, infra_blocked_tasks, reject_task,
    requeue_cleared_infra_blocked_tasks, start_task, start_task_with_identity_and_crew,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use update::{
    force_update_task_with_identity, update_task_as_human, update_task_from_activity,
    update_task_with_identity,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use write::with_artifact_put_after_write_hook;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use write_response::{
    DashboardPageReads, TaskWriteMetadata, TaskWriteResponsePolicy, active_task_triage_map,
    job_run_is_locally_navigable, link_pull_requests, mark_readiness_preparing,
    screened_task_write_response_json, summary_status_transitions,
    task_detail_with_dashboard_extras, task_write_response_from_tool_answer,
    task_write_response_json, tasks_in_pilot_preparation,
};
// Entry points a shipped build reaches only through `exec`; fixtures drive them directly.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use crate::runtime::base::path::declared_context::{
    DeclaredContextFiles, declared_context_files,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use baseline_hold::{BASELINE_HOLD_REFRESH_JOB, BaselineHoldRefresh};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use baseline_hold::{refresh_baseline_holds, run_baseline_hold_tick};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use contention::task_lock_contention;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use context_repair::{
    declared_context_surface, plan_context_file_restore, restore_pruned_context_files,
    sweep_context_repairs,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use executor_host_os_limit::task_host_fleet_note;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use finding_verification::finding_verification;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use finding_verification::{FindingVerdict, VerdictSource};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use lint::lint_task;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use lint::{TaskLintFinding, TaskLintSeverity};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use os_readout::TaskOsReadout;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use pilot::{
    has_resolvable_pilot_admission_hold, task_pilot_blocker_warnings, task_pilot_warning_findings,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use post_deploy::record_post_deploy_as_human;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use proposed::create_proposed_task;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use pull_request_links::PullRequestLinks;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use query::{
    browser_kit_backlog_waits, dependency_history, dependency_status_index, get_dependency_history,
    get_dependency_task, get_task, get_task_artifact, get_task_artifact_manifest,
    get_task_artifacts, get_task_comments, get_task_history, host_os_backlog_waits,
    host_os_backlog_warning, list_run_tasks, list_task_metadata, list_task_metadata_by_tags,
    list_task_metadata_for_ids, list_task_metadata_with_any_tag, list_tasks, list_tasks_by_tags,
    list_tasks_filtered, observe_dependency_status_index, observe_task_metadata_for_ids,
    registered_task_workspace, resolve_dependency_task, satisfy_completed_archived_dependencies,
    search_tasks, search_tasks_filtered, task_completion_by_complexity, task_complexity_by_id,
    task_defect_filings, task_status_index, task_terminal_transitions,
    warning_prerequisite_is_done,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use record_json::task_row_with_sidecars;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use record_json::task_show_json;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use records::{
    inspect_execution_claims, inspect_live_execution_claims, inspect_task_execution_claims,
    mutate_execution_claim, resolve_execution_claims, resolve_live_execution_claims,
    resolve_task_execution_claims,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use row::{
    TaskCandidateKey, TaskCandidateKeys, TaskCandidates, TaskListHydration, TaskPage, TaskRow,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use row::{
    get_listed_task_row, get_task_row, observe_listed_task_row, observe_open_task_metadata,
    observe_task_candidate_key_pages, observe_task_candidate_keys, observe_task_candidates,
    observe_task_metadata, observe_task_row, observe_task_row_pages, observe_task_rows,
    query_task_row_pages, query_task_rows, query_task_rows_status_aware, task_candidate_keys,
    task_candidates, task_status_index_for,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use terminal_dates::TerminalTaskDates;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use terminal_dates::task_terminal_dates;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use transient_infra::{requeue_cleared_transient_infra_blocks, transient_infra_blocked_tasks};

macro_rules! outcome_accessors {
    ($($(#[$doc:meta])* $method:ident => $variant:ident($inner:ty)),* $(,)?) => {
        impl Outcome {
            $(
                $(#[$doc])*
                pub fn $method(self) -> Result<$inner, crate::Error> {
                    match self {
                        Self::$variant(inner) => Ok(inner),
                        _ => Err(unexpected_outcome(stringify!($variant))),
                    }
                }
            )*
        }
    };
}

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

/// One task command.
pub enum Command<'a> {
    /// A verb of the task operation registry.
    Operation(TaskVerb, Input<'a>),
    /// A verb of the decision operation registry.
    Decision(DecisionVerb, Input<'a>),
    /// Archive a task in any status.
    Archive(Archive),
    /// The lock contention across the backlog: `orbit task locks contention`.
    Contention,
    /// The infra-blocked tasks, requeueing the cleared ones on `confirm`.
    RecheckBlocked {
        /// Return the cleared tasks to backlog.
        confirm: bool,
    },
    /// Settle tasks whose delivery pull request merged outside Orbit.
    SettleMerged(SettleMerged),
    /// Pack task bundles into an archive.
    Export {
        /// Task-registry workspace to export from; the bound one when absent.
        task_workspace: Option<String>,
        /// Which tasks to export.
        selection: ExportSelection,
        /// The archive to write.
        output: PathBuf,
    },
    /// Unpack an archive of task bundles.
    Import {
        /// The archive to read.
        archive: PathBuf,
        /// Task-registry workspace to import into; the bound one when absent.
        task_workspace: Option<String>,
        /// What to do with a task id that already exists.
        on_conflict: ImportConflictPolicy,
    },
    /// Rebuild the task index from the bundles on disk.
    Reindex {
        /// Task-registry workspace to reindex; the bound one when absent.
        task_workspace: Option<String>,
    },
    /// The task-publication and recovery workflow.
    Publication(Publication),
    /// A record the dashboard's operator writes that has no registry verb.
    Record(Box<DashboardWrite>),
    /// A read model the dashboard takes.
    Read(Read),
    /// The host's `[[acts.allow]]` entry a command line would match in a
    /// directory: `orbit act check`. It changes nothing.
    ActCheck {
        /// The command line, as a `free_form` act would carry it.
        line: String,
        /// The absolute directory it would run in.
        cwd: PathBuf,
    },
}

impl Command<'static> {
    /// The command of one dashboard write. A write that is a registry verb
    /// is that verb's command, so it ends in the arm the command line and
    /// the tool reach.
    pub fn dashboard(write: DashboardWrite) -> Self {
        let input = |write| Input {
            request: Request::Dashboard(Box::new(write)),
        };
        match &write.action {
            DashboardAction::Add { .. } => Self::Operation(TaskVerb::Add, input(write)),
            DashboardAction::Update { .. }
            | DashboardAction::Comment { .. }
            | DashboardAction::Approve { .. } => Self::Operation(TaskVerb::Update, input(write)),
            DashboardAction::Reject { .. } => Self::Operation(TaskVerb::Reject, input(write)),
            DashboardAction::Requeue { .. } => Self::Operation(TaskVerb::Requeue, input(write)),
            DashboardAction::AnswerDecision { .. } => {
                Self::Decision(DecisionVerb::Answer, input(write))
            }
            DashboardAction::Close { .. }
            | DashboardAction::Archive { .. }
            | DashboardAction::SettleMerged { .. }
            | DashboardAction::PilotAdmission { .. }
            | DashboardAction::PostDeploy { .. }
            | DashboardAction::RunNextStep { .. }
            | DashboardAction::Propose(_) => Self::Record(Box::new(write)),
        }
    }
}

/// What a registry verb is called with.
pub struct Input<'a> {
    request: Request<'a>,
}

impl Input<'static> {
    /// A request's fields, named as the verb's spec names them.
    pub fn new(fields: Map<String, Value>) -> Self {
        Self {
            request: Request::Fields(Value::Object(fields)),
        }
    }
}

impl<'a> Input<'a> {
    /// The call the generic tool entry admitted: its input and its caller.
    pub(crate) fn from_tool_entry(input: Value, call: ToolCall<'a>) -> Self {
        Self {
            request: Request::Tool(input, Box::new(call)),
        }
    }

    /// The fields a request names, for the audit row's target.
    fn fields(&self) -> &Value {
        match &self.request {
            Request::Fields(fields) | Request::Tool(fields, _) => fields,
            Request::Dashboard(_) => &Value::Null,
        }
    }

    /// The dashboard write this input carries, when the dashboard sent it.
    fn dashboard_write(&self) -> Option<&DashboardWrite> {
        match &self.request {
            Request::Dashboard(write) => Some(write),
            Request::Fields(_) | Request::Tool(..) => None,
        }
    }
}

/// The form a registry verb's request arrived in.
enum Request<'a> {
    /// Fields under the verb's spec, from a command line or a server.
    Fields(Value),
    /// The call the generic tool entry admitted.
    Tool(Value, Box<ToolCall<'a>>),
    /// A typed write from the dashboard.
    Dashboard(Box<DashboardWrite>),
}

/// Everything the tool entry knows about *who* is making a call.
///
/// Grouped rather than passed as four more parameters because the flows
/// consume different subsets of it: attribution for a persisted record, the
/// reservation owner for a lock write, and the session itself for the one
/// operation whose decision depends on the caller.
pub(crate) struct ToolCaller<'a> {
    pub(crate) session_context: &'a ToolSessionContext,
    pub(crate) agent: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) reservation_owner: Option<ReservationOwnerContext>,
    /// The managed activity the dispatching host attested for this call.
    pub(crate) activity: Option<&'a ActivityBinding>,
}

/// A tool call as the generic tool entry admitted it.
pub(crate) struct ToolCall<'a> {
    pub(crate) caller: ToolCaller<'a>,
    /// The caller holds operator capability and names no agent.
    pub(crate) operator: bool,
    /// The authenticated resident cycle's action key, when one made the call.
    pub(crate) resident_action_key: Option<&'a str>,
    pub(crate) resident_ticket: Option<&'a dyn TaskResidentTicket>,
}

/// Archive one task.
pub struct Archive {
    /// The task.
    pub id: String,
    /// Archive even if a live local run owns the task.
    pub force: bool,
}

/// Which merged deliveries to settle.
pub enum SettleMerged {
    /// Every task whose delivery merged recently.
    All,
    /// One task, reading each of its pull requests.
    Task {
        /// The task.
        id: String,
    },
    /// One task whose refused follower handoff was rescued by hand.
    RecoveredClaim {
        /// The task.
        id: String,
        /// The owner-recovered follower claim.
        claim: String,
        /// The merged delivery pull request.
        pull_request: u64,
        /// The original published head commit the operator attests.
        published_head: String,
    },
}

/// One command of the task-publication workflow.
pub enum Publication {
    /// Publish the bound workspace's task snapshot.
    Publish {
        /// What to do with attachments.
        policy: AttachmentPolicy,
    },
    /// The bound publication's recorded and remote state.
    Status,
    /// Read a published snapshot.
    Inspect(PublicationSource),
    /// Restore a published snapshot into this workspace's task store.
    Restore {
        /// The snapshot to restore.
        source: PublicationSource,
        /// Accept a destination that already holds the identical snapshot.
        allow_identical_retry: bool,
    },
}

/// The publication a consumer names.
#[derive(Clone)]
pub struct PublicationSource {
    /// The workspace the snapshot was published from.
    pub workspace_id: String,
    /// The source repository's remote.
    pub source_repository_fingerprint: String,
    /// The publication.
    pub publication_id: String,
    /// The machine holding publication authority.
    pub authority_machine_id: String,
    /// The publication remote.
    pub remote: String,
    /// The publication branch.
    pub branch: String,
    /// One commit of the publication; its tip when absent.
    pub commit: Option<String>,
}

/// One write from the dashboard, and what its mutation row records.
pub struct DashboardWrite {
    /// The mutation row's verb.
    pub verb: &'static str,
    /// The record the request names, when it names one.
    pub target_id: Option<String>,
    /// The forwarding caller, when the request came through another host.
    pub caller: Option<String>,
    /// The role recorded for the write; resolved from `model` when absent.
    pub role: Option<String>,
    /// The model the request attributes the write to.
    pub model: Option<String>,
    /// The mutation row's detail.
    pub detail: Value,
    /// Where the dashboard request came from, for a governed write's audit row.
    pub origin: DashboardOrigin,
    /// What to write.
    pub action: DashboardAction,
}

/// The governed dashboard writes of the task app, for early session admission
/// before request parsing or workspace work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashboardOperation {
    /// Close a task and stop its own active runs.
    Close,
    /// Requeue a blocked task or discard its published candidate.
    Requeue,
    /// Settle a task whose delivery pull request merged outside Orbit.
    SettleMerged,
    /// Record an operator verdict on a task-pilot admission hold.
    PilotAdmission,
    /// Record an operator measurement of an owed post-deploy criterion.
    PostDeploy,
    /// Run a blocked task's next step as the operator.
    NextStepRun,
}

/// What one dashboard write does.
pub enum DashboardAction {
    /// Close a dashboard task after explicit operator confirmation.
    Close {
        /// The task.
        id: String,
        /// Target status and confirmed runs.
        request: DashboardClose,
    },
    /// Create a task.
    Add {
        /// The task's creation fields.
        input: Box<TaskCreateInput>,
        /// Whether the request carried the retired `comment` field to ignore with a warning.
        ignored_legacy_comment: bool,
        /// Store context selectors whose targets do not exist yet.
        allow_missing_context: bool,
    },
    /// Apply a partial update.
    Update {
        /// The task.
        id: String,
        /// The fields to change.
        params: Box<TaskUpdateParams>,
        /// Store context selectors whose targets do not exist yet.
        allow_missing_context: bool,
        /// Whether a status change follows the lifecycle table.
        authority: TaskUpdateAuthority,
        /// The note recorded with a status change.
        status_note: Option<String>,
    },
    /// Append a human comment.
    Comment {
        /// The task.
        id: String,
        /// The comment.
        message: String,
        /// The human author.
        author: String,
    },
    /// Approve a task in review.
    Approve {
        /// The task.
        id: String,
        /// The approval note.
        note: Option<String>,
        /// A comment recorded with the approval.
        comment: Option<String>,
    },
    /// Reject a task.
    Reject {
        /// The task.
        id: String,
        /// The rejection note.
        note: String,
        /// A comment recorded with the rejection.
        comment: Option<String>,
    },
    /// Return a blocked task to backlog, or discard its candidate.
    Requeue {
        /// The task.
        id: String,
        /// Why; recorded with the decision.
        reason: String,
        /// Discard the published candidate instead of resuming it.
        discard_candidate: bool,
        /// The actor recorded in task history.
        actor: &'static str,
    },
    /// Answer a decision request as a human.
    AnswerDecision {
        /// The decision request.
        id: String,
        /// The chosen answer.
        answer: String,
        /// A note recorded with the answer.
        note: Option<String>,
        /// The human author.
        author: String,
    },
    /// Archive a task in any status.
    Archive {
        /// The task.
        id: String,
        /// Archive even if a live local run owns the task.
        force: bool,
    },
    /// Settle one task whose delivery merged outside Orbit.
    SettleMerged {
        /// The task.
        id: String,
        /// The actor recorded in task history.
        actor: &'static str,
    },
    /// Record the operator's pilot admission verdict.
    PilotAdmission {
        /// The task.
        id: String,
        /// The verdict and its evidence.
        record: PilotAdmissionOperatorRecord,
        /// The actor recorded in task history.
        actor: &'static str,
    },
    /// Record a post-deploy criterion's measurement.
    PostDeploy {
        /// The task.
        id: String,
        /// The criterion, its outcome and the evidence.
        record: PostDeployOperatorRecord,
        /// The actor recorded in task history.
        actor: &'static str,
    },
    /// Create a proposed task from a frozen submission.
    Propose(Box<ProposedTaskInput>),
    /// Run a blocked task's next step once, as the operator, when its call
    /// is still the one its card showed.
    RunNextStep {
        /// The task.
        id: String,
        /// The step: `resume` or `requeue`.
        step: String,
        /// The tool the card showed.
        tool: String,
        /// The input the card showed.
        input: Value,
        /// The inputs the step needs, typed at the press.
        values: BTreeMap<String, String>,
    },
}

/// One read model of the dashboard.
pub enum Read {
    /// Task pages of the bound workspace.
    Pages {
        /// Names the pages. It receives the workspace's id, which a
        /// continuation cursor is bound to.
        select: PageSelect,
        /// A task whose detail the page holding it answers.
        detail: Option<String>,
        /// The riskiness model the rows and the detail are estimated from.
        riskiness: Option<Arc<dyn TaskRiskinessEstimator>>,
        /// Whether the detail reports a published candidate.
        detail_candidate: bool,
    },
    /// One task's row, with the statuses of its dependencies.
    Row {
        /// The task.
        id: String,
    },
    /// The dashboard's detail of a row this workspace answered.
    Detail {
        /// The row.
        read: Box<RowRead>,
        /// The riskiness model the detail is estimated from.
        riskiness: Option<Arc<dyn TaskRiskinessEstimator>>,
        /// Whether the detail reports a published candidate.
        include_candidate: bool,
        /// Whether open decisions use deferred board summaries.
        defer_decision_options: bool,
    },
    /// The dashboard's summary rows of this workspace's tasks, in order.
    Rows(Box<RowsRead>),
    /// The live lock and reservation snapshot.
    Locks,
    /// The status distribution of tasks per complexity.
    CompletionByComplexity,
    /// The card a press of a blocked task's next step shows.
    NextStep {
        /// The task.
        id: String,
        /// The step: `resume` or `requeue`.
        step: String,
    },
}

/// Names the task pages to read once the workspace's id is known.
pub struct PageSelect(Box<SelectPages>);

impl PageSelect {
    /// Select pages with `select`, called with the bound workspace's id.
    pub fn new(
        select: impl FnOnce(&str) -> Result<PageSelection, OrbitError> + Send + 'static,
    ) -> Self {
        Self(Box::new(select))
    }
}

/// Names the pages of the workspace whose id it is called with.
type SelectPages = dyn FnOnce(&str) -> Result<PageSelection, OrbitError> + Send;

/// The task pages one read asks for.
pub enum PageSelection {
    /// One page.
    One(TaskListQuery),
    /// One page per filter and limit, selected in one batch under `query`.
    Sections {
        /// The fields every section shares.
        query: TaskListQuery,
        /// Each section's filter and limit.
        sections: Vec<(TaskListFilter, usize)>,
    },
}

/// What a command answers.
pub enum Outcome {
    /// A registry verb's answer, or another JSON document.
    Answer(Value),
    /// A tool call's answer and the id it persisted, for the tool entry.
    ToolAnswer(Value, Option<String>),
    /// A task write from the command line.
    Written(Box<Written>),
    /// A lock reservation's answer; a refused one exits non-zero.
    Reservation(Value),
    /// A task's full record, with what the command line shows beside it.
    Shown(Box<Shown>),
    /// The backlog's lock contention report.
    Contention(LockContentionReport),
    /// The infra-blocked tasks and the ones requeued.
    Rechecked(Rechecked),
    /// The settled tasks.
    Settled(Vec<ExternalMergeSettlement>),
    /// What an export packed.
    Exported(ExportOutcome),
    /// What an import unpacked.
    Imported(ImportOutcome),
    /// What a reindex rebuilt.
    Reindexed(ReindexOutcome),
    /// A published snapshot and its binding.
    Published(Box<(WorkspacePublicationBinding, PublicationPublishOutcome)>),
    /// A publication binding and, once it has a snapshot, the remote's.
    PublicationStatus(Box<(WorkspacePublicationBinding, Option<PublicationInspection>)>),
    /// A published snapshot.
    Inspected(Box<PublicationInspection>),
    /// What a restore wrote.
    Restored(PublicationRestoreOutcome),
    /// A decision request after a write.
    DecisionRequest(Box<DecisionRequest>),
    /// A decision channel after a write.
    Channel(DecisionChannelInfo),
    /// This host's decision channels.
    Channels(Vec<DecisionChannelInfo>),
    /// A decision apply tool after an allow or revoke.
    ApplyTool(Box<DecisionApplyTool>),
    /// This host's allowed decision apply tools.
    ApplyTools(Vec<DecisionApplyTool>),
    /// The `[[acts.allow]]` entry a line would match, or why it matches none.
    ActCheck(Box<orbit_config::ActAllowCheck>),
    /// A dashboard write that answers the task.
    Screened(Box<ScreenedWrite>),
    /// A task after a record was written on it.
    Task(Box<Task>),
    /// The id of a created task.
    Created(String),
    /// A write with nothing to answer.
    Done,
    /// Task pages.
    Pages(TaskPages),
    /// One task's row.
    Row(Box<RowRead>),
    /// Rendered task rows.
    Rows(Vec<Value>),
    /// Task counts per complexity.
    Completion(Vec<TaskCompletionByComplexity>),
}

impl Outcome {
    /// A tool call's answer and the id it persisted.
    pub(crate) fn into_tool_answer(self) -> Result<(Value, Option<String>), crate::Error> {
        match self {
            Self::ToolAnswer(value, persisted) => Ok((value, persisted)),
            _ => Err(unexpected_outcome("ToolAnswer")),
        }
    }
}

/// A command-line task write: the stored task's full record and the write's
/// notices.
pub struct Written {
    /// The full-record projection of the stored task.
    pub document: Value,
    /// The stored task.
    pub task: Task,
    /// The write's warnings.
    pub warnings: Vec<String>,
    /// Context selectors stored without a verified target.
    pub context_files_unverified: Vec<String>,
}

/// A task's full record as the command line shows it.
pub struct Shown {
    /// The tool's answer.
    pub answer: Value,
    /// The registered workspace the record was read from: its id and name.
    pub workspace: Option<(String, String)>,
    /// The status of each relation target that has one.
    pub relation_statuses: BTreeMap<String, TaskStatus>,
    /// The task's run, when it is active or in review and names one. `None`
    /// inside means the run could not be read.
    pub run: Option<Option<JobRun>>,
}

/// The infra-blocked tasks of one recheck.
pub struct Rechecked {
    /// Tasks blocked by a missing provider launcher.
    pub found: Vec<InfraBlockedTask>,
    /// Tasks blocked by transient infrastructure.
    pub transient: Vec<TransientInfraBlockedTask>,
    /// The launcher-blocked tasks this recheck requeued.
    pub requeued: Vec<InfraBlockedTask>,
    /// The transient-blocked tasks this recheck requeued.
    pub transient_requeued: Vec<TransientInfraBlockedTask>,
}

/// A dashboard write that answers the task it wrote.
pub struct ScreenedWrite {
    /// The write.
    pub written: ScreenedTaskWrite,
    /// The dashboard's full record of the task. The write stands when the
    /// record cannot be rendered.
    pub document: Result<Value, OrbitError>,
    /// The human crew the task is assigned to, when it is one.
    pub human_crew: Option<HumanCrew>,
}

/// Task pages of one workspace.
pub struct TaskPages {
    /// The workspace's id.
    pub workspace_id: String,
    /// The pages, in the order they were selected. A failed read is
    /// answered beside the workspace, which was resolved.
    pub pages: Result<Vec<PageRead>, OrbitError>,
}

/// One task page, rendered for the dashboard.
pub struct PageRead {
    /// The page.
    pub page: TaskPage,
    /// The summary row of each of the page's tasks, in page order.
    pub items: Vec<Value>,
    /// The detail of the read's `detail` task, when this page holds it.
    pub detail: Option<Result<Value, OrbitError>>,
}

/// Rows of one workspace to render as dashboard summary rows.
pub struct RowsRead {
    /// The rows.
    pub rows: Vec<TaskRow>,
    /// The riskiness model the rows are estimated from.
    pub riskiness: Option<Arc<dyn TaskRiskinessEstimator>>,
}

/// One task's row.
pub struct RowRead {
    /// The row.
    pub row: TaskRow,
    /// The status of each of the task's dependencies. A failed lookup is
    /// answered beside the row, which was read.
    pub dependency_statuses: Result<BTreeMap<String, TaskStatus>, OrbitError>,
}

outcome_accessors! {
    /// The JSON answer.
    into_answer => Answer(Value),
    /// The command-line task write.
    into_written => Written(Box<Written>),
    /// The lock reservation's answer.
    into_reservation => Reservation(Value),
    /// The task record the command line shows.
    into_shown => Shown(Box<Shown>),
    /// The lock contention report.
    into_contention => Contention(LockContentionReport),
    /// The rechecked infra-blocked tasks.
    into_rechecked => Rechecked(Rechecked),
    /// The settled tasks.
    into_settled => Settled(Vec<ExternalMergeSettlement>),
    /// The export.
    into_exported => Exported(ExportOutcome),
    /// The import.
    into_imported => Imported(ImportOutcome),
    /// The reindex.
    into_reindexed => Reindexed(ReindexOutcome),
    /// The published snapshot and its binding.
    into_published => Published(Box<(WorkspacePublicationBinding, PublicationPublishOutcome)>),
    /// The publication binding and the remote's snapshot.
    into_publication_status =>
        PublicationStatus(Box<(WorkspacePublicationBinding, Option<PublicationInspection>)>),
    /// The published snapshot.
    into_inspected => Inspected(Box<PublicationInspection>),
    /// The restore.
    into_restored => Restored(PublicationRestoreOutcome),
    /// The decision request.
    into_decision_request => DecisionRequest(Box<DecisionRequest>),
    /// The decision channel.
    into_channel => Channel(DecisionChannelInfo),
    /// The decision channels.
    into_channels => Channels(Vec<DecisionChannelInfo>),
    /// The decision apply tool.
    into_apply_tool => ApplyTool(Box<DecisionApplyTool>),
    /// The decision apply tools.
    into_apply_tools => ApplyTools(Vec<DecisionApplyTool>),
    /// The pre-approved line check.
    into_act_check => ActCheck(Box<orbit_config::ActAllowCheck>),
    /// The dashboard write and its record.
    into_screened => Screened(Box<ScreenedWrite>),
    /// The task.
    into_task => Task(Box<Task>),
    /// The created task's id.
    into_created => Created(String),
    /// The task pages.
    into_pages => Pages(TaskPages),
    /// The task row.
    into_row => Row(Box<RowRead>),
    /// The rendered task rows.
    into_rows => Rows(Vec<Value>),
    /// The task counts per complexity.
    into_completion => Completion(Vec<TaskCompletionByComplexity>),
}

struct TaskApp<'a>(PhantomData<&'a ()>);

impl<'a> App for TaskApp<'a> {
    type Command = Command<'a>;

    type Outcome = Outcome;

    type Error = crate::Error;

    fn operation(command: &Command<'a>) -> Operation {
        surface::operation(command)
    }

    fn run(core: &Core, command: Command<'a>) -> Result<Outcome, crate::Error> {
        match command {
            Command::Operation(verb, input) => match input.request {
                Request::Tool(fields, call) => {
                    operation::dispatch(core.run()?, *call, verb, fields)
                        .map(|(value, persisted)| Outcome::ToolAnswer(value, persisted))
                }
                Request::Fields(fields) => surface::operation_fields(core, verb, fields),
                Request::Dashboard(write) => {
                    web::write(core.run()?, *write, core.caller().is_dashboard_operator())
                }
            },
            Command::Decision(verb, input) => match input.request {
                Request::Tool(fields, call) => {
                    decision_dispatch::dispatch(core.run()?, *call, verb, fields)
                        .map(|value| Outcome::ToolAnswer(value, None))
                }
                Request::Fields(fields) => surface::decision_fields(core, verb, fields),
                Request::Dashboard(write) => {
                    web::write(core.run()?, *write, core.caller().is_dashboard_operator())
                }
            },
            Command::Archive(archive) => surface::archive(core.run()?, archive),
            Command::Contention => task_lock_contention(core.stored()?, &[TaskStatus::Backlog])
                .map(Outcome::Contention),
            Command::RecheckBlocked { confirm } => surface::recheck_blocked(core.run()?, confirm),
            Command::SettleMerged(settle) => surface::settle_merged(core.run()?, settle),
            Command::Export {
                task_workspace,
                selection,
                output,
            } => crate::migrate::task_bundle::export_tasks(
                core.base(),
                task_workspace.as_deref(),
                selection,
                &output,
            )
            .map(Outcome::Exported),
            Command::Import {
                archive,
                task_workspace,
                on_conflict,
            } => crate::migrate::task_bundle::import_tasks(
                core.base(),
                &archive,
                task_workspace.as_deref(),
                on_conflict,
            )
            .map(Outcome::Imported),
            Command::Reindex { task_workspace } => {
                crate::migrate::task_bundle::reindex_tasks(core.base(), task_workspace.as_deref())
                    .map(Outcome::Reindexed)
            }
            Command::Publication(command) => publication::run(core.base(), command),
            Command::Record(write) => {
                web::write(core.run()?, *write, core.caller().is_dashboard_operator())
            }
            Command::Read(read) => web::read(core.run()?, read),
            Command::ActCheck { line, cwd } => {
                decision::check_allowed_line(core.base(), &line, &cwd)
                    .map(|check| Outcome::ActCheck(Box::new(check)))
            }
        }
    }

    fn exit_code(outcome: &Outcome) -> i32 {
        match outcome {
            Outcome::Reservation(value) if value["reserved"].as_bool() != Some(true) => 3,
            _ => 0,
        }
    }

    fn session_audit(command: &Command<'a>) -> Option<SessionAudit<Outcome>> {
        let write = match command {
            Command::Operation(_, input) | Command::Decision(_, input) => match &input.request {
                Request::Dashboard(write) => write.as_ref(),
                Request::Fields(_) | Request::Tool(..) => return None,
            },
            Command::Record(write) => write.as_ref(),
            _ => return None,
        };
        Some(audit::writer(write))
    }

    fn dashboard_row(
        _result: &Result<Outcome, crate::Error>,
        _target: &str,
        _arguments: Value,
    ) -> Option<DashboardRow> {
        // Admitted dashboard task writes record their `task.mutation` row via
        // `session_audit`; `dashboard.operations` records only refused
        // sessions.
        None
    }
}

/// A command answered another outcome than the one its surface renders.
fn unexpected_outcome(expected: &str) -> crate::Error {
    OrbitError::Execution(format!(
        "task command answered an outcome other than {expected}"
    ))
}

/// Run one task command: authorize it, audit it, run it.
pub fn exec<'a>(core: &Core, command: Command<'a>) -> Result<Outcome, crate::Error> {
    exec::run::<TaskApp<'a>>(core, command)
}

/// Decide what `command` requires of `session` before workspace work. [`exec`]
/// decides the same requirement again.
pub fn admit(session: Session, command: &Command<'_>) -> Result<(), crate::Error> {
    exec::admit::<TaskApp<'_>>(session, command)
}

/// Decide what a governed dashboard task write requires of `session` before
/// request parsing or workspace work. [`exec`] decides the same requirement
/// again and records a refused session's audit row.
pub fn admit_dashboard(
    session: Session,
    operation: DashboardOperation,
) -> Result<(), crate::Error> {
    exec::admit_operation(session, &surface::dashboard_operation(operation))
}

/// Authorize a malformed dashboard request and record any session denial.
pub fn admit_malformed_dashboard(
    core: &Core,
    operation: DashboardOperation,
    target: String,
    origin: DashboardOrigin,
) -> Result<(), crate::Error> {
    let governed = surface::governed_dashboard_operation(operation);
    let operation = surface::dashboard_operation(operation).dashboard_row(
        governed,
        target,
        serde_json::json!({}),
        origin,
    );
    exec::admit_dashboard_request::<TaskApp<'_>>(core, &operation)
}

#[cfg(test)]
mod tests;
