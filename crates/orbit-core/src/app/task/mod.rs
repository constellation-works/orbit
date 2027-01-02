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
//!   `orbit decision act check`, which reads the host's standing acts.
//! - A read model or a record the dashboard takes: [`Command::Read`] and
//!   [`Command::Record`].
//!
//! Decision commands call the flows in `decision` and `decision_channel`.
//! Its tool-field parsers and JSON projections live in `input.rs` and `json.rs`.
//!
//! Tier: core. Names: none.

mod add;
mod artifact_export;
pub mod artifact_put_result;
mod audit;
mod awaiting_approval;
mod base_revision;
mod baseline_hold;
mod baseline_repair;
mod batch_prepare;
mod block_cause;
mod blocked_recovery;
mod bundle_publication;
mod candidate_checkpoint;
pub(crate) mod ci_sweep_resolution;
mod conflict_repair;
mod contention;
mod context_repair;
mod context_widening;
mod contract;
mod corpus_path;
mod create;
mod decision;
mod decision_channel;
mod decision_dispatch;
mod desktop;
mod dispatch;
mod escalation_triage_step;
mod external_merge;
mod fields_result;
mod final_recovery;
mod finding_verification;
mod grant;
mod handoff_claim;
mod helpers;
mod human_format;
mod input;
mod job_name;
mod json;
mod warning_approval;
// compat-until: 2026-11-11 (cbece167592f, ORB-15717)
mod legacy_decision;
mod lifecycle;
mod light_delivery;
mod lint;
mod list_result;
mod listing;
mod mutation_audit;
mod mutation_proposal;
mod operation;
mod os_readout;
mod owner_source_identity;
mod params;
mod paths;
pub(crate) mod pilot;
mod pilot_note;
mod pilot_reservation;
mod port;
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
mod resolve;
mod retained_candidate;
mod row;
mod schedule;
mod screened;
mod selector_match;
mod show;
mod steering;
mod surface;
mod terminal_dates;
mod transient_infra;
mod transition;
mod update;
mod update_input;
mod upgrade_readmission;
mod validation_tool;
mod web;
mod what_landed;
mod write;

#[cfg(not(feature = "test-support"))]
pub(crate) use crate::runtime::base::path::declared_context::DeclaredContextFiles;
#[cfg(not(feature = "test-support"))]
pub(crate) use add::{TaskAddOptions, add_task, add_task_with_options, validate_required_tools};
pub use awaiting_approval::{
    AwaitedApproval, AwaitingApprovalCache, awaited_approval, awaiting_approval_state_map,
    cached_awaited_approval, refresh_awaiting_approval, refresh_awaiting_approval_labels,
};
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
pub(crate) use blocked_recovery::blocked_recovery_views;
#[cfg(not(feature = "test-support"))]
pub(crate) use blocked_recovery::run_blocked_task_recovery_tick;
pub(crate) use blocked_recovery::steps::{
    apply as apply_blocked_recovery_step, prepare as prepare_blocked_recovery_step,
};
pub(crate) use blocked_recovery::{
    BACKSTOP_DECISIONS, BACKSTOP_LANE_CONTRACT, BLOCKED_TASK_TRIAGED_EVENT,
    BlockedRecoveryPreparation, LegacyBlockedTriageDisposition, LegacyBlockedTriageOutcome,
    LegacyBlockedTriageRecord, NextStepPress, TriageCandidacy, block_json,
    blocked_task_recovery_disabled_reason, blocked_triage_view, create_recovery_checkout,
    decode_blocked_task_triaged, is_legacy_triage_requeue_binding, next_step_card,
    recovery_checkout_path, remove_recovery_checkout, run_next_step, triage_candidacy,
    why_stuck_next_steps,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use blocked_recovery::{
    BLOCKED_TASK_RECOVERY_JOB, BlockedRecoveryInput, EpisodeDisposition, FinalRecoveryRecord,
    blocked_next_step,
};
pub(crate) use conflict_repair::ConflictSourceRepairRoute;
#[cfg(not(feature = "test-support"))]
pub(crate) use contention::task_lock_contention;
#[cfg(not(feature = "test-support"))]
pub(crate) use context_repair::plan_context_file_restore;
pub(crate) use context_repair::{restore_pruned_context_files, sweep_context_repairs};
pub(crate) use context_widening::widen_context_files_for_paths;
pub(crate) use contract::{TaskCodebasePort, ToolCall, ToolCaller};
pub(crate) use create::{TaskCreateCaller, assemble_task_add_params, parse_task_create_status};
#[cfg(not(feature = "test-support"))]
pub(crate) use decision::raise::AgentDecisionRaise;
pub(crate) use decision::{
    ActCouncils, CouncilCaller, act_councils_sit, council_member_read, singular_field,
};
pub(crate) use decision::{ActRaiser, live_allowed_line};
pub use decision::{CouncilStatus, DecisionListQuery};
pub(crate) use decision::{
    DecisionHistoryMatches, DecisionRaiseInput, TaskDecisionRecheck,
    archive_ended_act_request_holders, attention_act_summary, decision_holder_params,
    decision_human_crew, decision_request_json, is_plugin_decision_holder,
    recheck_task_decision_requests, resident_triage_refusal,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use decision::{
    DecisionListProfile, answer_decision_request_as_human, decision_request_shown,
    get_decision_request, get_task_decision_requests, list_decision_requests,
    list_decision_requests_projected, open_decisions_json, reverse_decision_answer,
    set_decision_rule_auto,
};
pub(crate) use decision::{
    answer_decision_request_as_human_with_commit_hook, answer_final_recovery_triage_as_resident,
    find_decision_request, has_open_plugin_decision, insert_projected_open_decisions,
    list_decision_requests_with_warnings, list_open_task_decision_requests,
    listed_open_decisions_json, local_task_decision_requests,
    observe_local_task_decision_requests_in, open_decision_summaries_json,
    open_decisions_compact_json, raise_orbit_decision_request,
    resident_recovery_decision_requests_in, search_decision_history,
    show_task_decision_requests_in, shown_answer, task_decision_requests_in,
};
pub(crate) use decision::{
    call_card, checked_write_call, complete_when_every_act_applied, free_form_act_digest,
    operator_session, record_act_row, script_act_digest,
};
pub(crate) use decision::{host_council_settings, withdraw_finished_task_acts};
pub(crate) use decision_channel::ApplyToolAllowlist;
pub(crate) use decision_channel::StandingActs;
pub use decision_channel::{
    DecisionApplyTool, DecisionApplyToolState, DecisionChannelInfo, StandingAct, StandingActChange,
    StandingActCommand, StandingActFields, StandingActList, StandingActWritten,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use decision_channel::{
    DecisionSubmitCaller, DecisionSubmitParams, decision_digest, list_decision_channels,
    register_decision_channel_with_dkim_requirement, revoke_decision_channel,
    rotate_decision_channel_key, submit_decision_via_channel,
};
pub(crate) use desktop::{
    HandoffPullRequest, bounded_text, criteria, desktop_foreign_execution,
    desktop_task_snapshot_page, observe_handoff_pull_request, observe_pull_request_status,
    observe_pull_request_status_with_base_tip, pull_request_unreadable, read_pull_request_status,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use desktop::{desktop_task_snapshot, desktop_task_write};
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
pub(crate) use external_merge::owner_approval;
pub(crate) use external_merge::{
    LINKABLE_STATUSES, ObservedManualDelivery, ensure_link_update_keeps_its_terms,
    is_operator_link, linked_delivery_head, links_a_delivery, managed_delivery,
    manual_delivery_link_entry, observe_manual_delivery, operator_approved,
};
pub(crate) use external_merge::{
    LandingStops, PullRequestMerge, PullRequestMergeAttribution, STALLED_REVIEW_AFTER,
    audited_delivery_refreshes, audited_forge_merge, audited_private_vcs_merge,
    clear_delivery_merge, confirm_forge_merge_base, current_merge_settlement_refusal,
    delivery_target_branch, incomplete_required_checks_reason, inspect_pull_request_command,
    manual_merge_pending, open_recorded_pull_requests, preflight_handoff_landing,
    recorded_pull_requests, refresh_held_delivery_pull_request, refresh_run_delivery_pull_request,
    settle_externally_merged_task_as,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use external_merge::{
    MergeSettlementRefusal, MergeSettlementRefusalCode, land_completion_authorized_tasks,
    land_task_pull_request, refresh_task_pull_request, settle_externally_merged_task,
    settle_externally_merged_tasks, settle_recovered_claim_merge,
};
pub(crate) use external_merge::{
    ObservedHandoffMerge, foreign_claim_close_refusal, observe_foreign_handoff_merge,
};
pub(crate) use external_merge::{
    check_verified_close, close_owner_merged_handoff, offer_completion_wait,
    pending_operator_merge, verify_owner_handoff_merge,
};
pub(crate) use final_recovery::wait::{RecoveryWait, recovery_wait, recovery_wait_in};
#[cfg(not(feature = "test-support"))]
pub(crate) use final_recovery::{
    FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest, FinalRecoveryRequeueBound,
    apply_final_recovery, final_recovery_revision,
};
pub(crate) use final_recovery::{
    FinalRecoveryTaskRevision, TERMINAL_REFUSAL_MARK, apply_classified_final_recovery,
    recorded_final_recovery, recorded_final_recovery_with,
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
pub(crate) use handoff_claim::{
    StoppedLanding, landing_claim, observe_stopped_landing, retry_handoff_command,
};
pub(crate) use helpers::{
    SYSTEM_ACTOR_LABEL, TaskAttributionInput, assemble_task_attribution,
    authoritative_recovery_outcome, effective_actor_label, require_person_writer,
};
pub(crate) use helpers::{
    authored_role_value, build_task_comments, crew_assigned_history, describe_optional_field_value,
    implementation_label, is_automation_actor,
};
pub(crate) use human_format::human_task_format_warnings;
pub(crate) use input::parse_artifacts;
pub use job_name::{ESCALATION_TRIAGE_JOB, FINDING_VERIFICATION_JOB};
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
pub(crate) use mutation_audit::with_task_write_provenance;
pub(crate) use mutation_audit::{
    TaskMutationAudit, audit_status_for_task_mutation_error, record_task_mutation_audit,
    resolve_task_mutation_audit_role,
};
pub(crate) use mutation_proposal::{
    admit_mutation_proposal, apply_reviewed_mutation_proposals, ensure_mutation_proposals_applied,
    unapplied_mutation_proposals,
};
pub(crate) use operation::parse_task_status;
#[cfg(not(feature = "test-support"))]
pub(crate) use os_readout::TaskOsReadout;
pub(crate) use owner_source_identity::{
    OwnerSourceIdentityRefusal, PipelineWaitPublication, PublicationAct, RunResumableCheck,
};
pub(crate) use params::{ClaimAdmittedEffect, TaskRecordUpdateParams};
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
    normalize_context_files_for_write, unlinked_friction_warning,
};
pub(crate) use pilot_note::{admitted_pilot_notes_at, resolve_pilot_note_at};
pub(crate) use pilot_reservation::{PilotFingerprints, PilotTaskReservation, SUPERSEDED_BY_SOURCE};
pub(crate) use port::agent_port::TaskAgentPort;
pub(crate) use port::auto_task_port::TaskAutoTaskPort;
pub(crate) use port::automation_port::{SourceGit, TaskAutomationPort};
pub(crate) use port::ci_sweep_filing::FailedOperatorCover;
pub use port::council_routine_port::CouncilRoutine;
pub(crate) use port::council_routine_port::TaskCouncilRoutinePort;
pub(crate) use port::crew_draw::{
    AutoEffortSubject, CreationCrewAssignment, CrewCandidate, CrewPoolDraw, InspectionPool,
    PROVIDER_LIMIT_REASSIGNMENT_PREFIX, auto_effort_note, auto_task_minted,
};
pub(crate) use port::distributed_port::TaskDistributedPort;
pub(crate) use port::distributed_port::execution_claim_phase_label;
pub(crate) use port::engine_host_port::EngineHostPort;
#[cfg(not(feature = "test-support"))]
pub(crate) use port::executor_host_os_limit::task_host_fleet_note;
pub(crate) use port::executor_host_os_limit::{
    crew_runs_on_host, crew_runs_on_hosts, crew_runs_on_os, crew_runs_on_serving_host,
    refuse_unsatisfiable_os_crew,
};
pub(crate) use port::experiment_port::TaskExperimentPort;
pub(crate) use port::job_port::{
    ActFailure, CrewPools, DeliveryAttentionRead, DeliveryCompletion, NativePublicationIdentity,
    TaskCrewPoolPort, TaskDispatchPort, TaskPageRunReads, TaskPublicationPort, TaskRunReadPort,
};
pub(crate) use port::notice_port::TaskNoticePort;
pub(crate) use port::plugin_apply_port::TaskPluginApplyPort;
pub(crate) use port::resident_port::{
    DisabledCycleRoutine, ResidentMandateAttachment, ShortfallAcceptanceRecord, TaskResidentPort,
    TaskResidentTicket,
};
pub(crate) use port::retry_key::RetryKey;
pub(crate) use port::review_port::{HandoffLandingReview, OwnerQuestionEvidence, TaskReviewPort};
pub(crate) use port::riskiness_port::TASK_RISKINESS_ESTIMATOR_VERSION;
pub(crate) use port::sweep_filing_port::TaskSweepFilingPort;
pub(crate) use port::sweep_filing_port::{
    AdmissionClosure, CiSweepAdmission, CiSweepAdmissionDecision, CiSweepAdmissionRequest,
    CiSweepFilingEvidence, CiSweepFilingSource, PromotionDecision,
};
pub(crate) use port::workspace_auto_port::TaskWorkspaceAutoPort;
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
pub(crate) use proposed::{
    ProposalCaptureCaller, create_desktop_proposed_task, create_proposed_task, validate_request_id,
};
pub(crate) use provider_hold::AdmissionProviderPass;
pub(crate) use provider_hold::{
    admission_provider_hold, held_claimed_leaf_crew_candidates, held_crew_candidates,
    provider_backoff_deferral, remember_admission_provider_holds,
};
pub(crate) use provider_limit::attempt as usage_attempt;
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
    list_run_tasks, list_task_metadata, list_task_metadata_for_ids, list_tasks, list_tasks_by_tags,
    list_tasks_filtered, registered_task_workspace, satisfy_completed_archived_dependencies,
    search_tasks_filtered, task_completion_by_complexity, task_complexity_by_id,
    task_defect_filings, task_status_index, task_terminal_transitions,
};
pub(crate) use query::{
    dependency_task_is_readable, get_task_artifact_inline, get_task_histories,
    given_or_read_comments, given_or_read_history, in_task_read_section, observe_task,
    observe_task_artifact, search_tasks_visit, task_bundle_stamps, task_has_all_normalized_tags,
    task_history_stamps, task_lifecycle_stamps_matching, with_task_comment_write_locked,
    with_task_write_locked,
};
pub(crate) use query::{
    list_task_metadata_by_tags, list_task_metadata_with_any_tag, observe_dependency_status_index,
    observe_dependency_task, observe_task_metadata_for_ids, resolve_dependency_task,
    warning_prerequisite_is_done,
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
    CandidateRequeue, HandoffReceipt, authenticate_published_backlog_return,
    authenticate_published_backlog_return_with, current_run_requeue_stands,
    finished_change_at_stake, handoff_receipt, is_requeue_record, job_resume_command,
    preserved_candidate_bound_with, requeue_blocked_task_as_resident, rewrite_strands_candidate,
    rewrite_strands_candidate_with, run_published_through_pipeline, unsettled_run,
    unsettled_run_with, write_candidate_requeue,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use requeue::{
    OperatorRequeueDisposition, requeue_task_as_operator, task_has_discardable_candidate,
};
#[cfg(test)]
pub(crate) use resolve::FAIL_HISTORY_READ;
pub(crate) use resolve::pending_resolves_history;
pub(crate) use resolve::{append_system_history, record_resolves_side_effects};
pub(crate) use retained_candidate::RetainedCandidate;
pub(crate) use retained_candidate::{retained_candidate, retained_patch};
pub(crate) use row::task_bundle_scan_result;
#[cfg(not(feature = "test-support"))]
pub(crate) use row::{TaskCandidateKey, TaskCandidateKeys, TaskListHydration, TaskPage, TaskRow};
pub(crate) use row::{TaskEligibilityQuery, metadata_task};
pub(crate) use row::{
    get_listed_task_row, observe_backlog_metadata, observe_open_task_metadata,
    observe_task_candidate_key_pages, open_task_candidates,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use row::{
    get_task_row, observe_listed_task_row, observe_task_candidate_keys, observe_task_candidates,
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
    approve_task_screened,
};
pub(crate) use screened::{
    add_task_screened_guarded, start_task_screened, update_task_screened_for_tool,
};
pub(crate) use screened::{approve_task_dashboard_screened, update_task_screened_with_note};
pub(crate) use selector_match::task_selectors_contain_path;
pub(crate) use steering::{admit_steering_round, steer_task_prompt, steering_gate_reading};
#[cfg(not(feature = "test-support"))]
pub(crate) use terminal_dates::TerminalTaskDates;
pub(crate) use terminal_dates::latest_status_entry_at;
#[cfg(not(feature = "test-support"))]
pub(crate) use terminal_dates::task_terminal_dates;
pub(crate) use transient_infra::requeue_cleared_transient_infra_blocks_among;
#[cfg(not(feature = "test-support"))]
pub(crate) use transient_infra::{
    requeue_cleared_transient_infra_blocks, transient_infra_blocked_tasks,
};
pub use transition::{DashboardClose, InfraBlockedTask, ListedAnswer, ListedTask};
pub(crate) use transition::{
    DeferredApprovalEffects, INFRA_BLOCK_CLEARED_EVENT, admit_task_for_workflow_as_system,
    approve_task_for_dashboard, approve_task_guarded_deferring_effects,
    approve_task_guarding_run_ownership, approve_task_with_decision, claim_recovery_targets,
    ensure_claim_recovery_target, ensure_completion_gates, ensure_completion_run_stopped,
    ensure_post_deploy_criteria_met, ensure_resolves_are_workspace_local,
    ensure_status_change_allowed, ensure_task_can_enter_workflow_as_system,
    ensure_task_can_enter_workflow_honouring_schedule, ensure_task_has_execution_plan,
    guard_open_approval_decision, has_execution_plan, in_progress_transition_requires_plan,
    is_operator_rescue_close, live_local_run_owning, live_local_run_owning_except,
    may_start_in_a_list, reject_task_for_decision, reject_task_with_identity,
    run_deferred_approval_effects, task_status_transition_allowed,
    task_status_transition_required_field, transition_task_to_backlog_with_identity,
    workflow_admissible_statuses,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use transition::{
    EXTERNAL_MERGE_SETTLED_EVENT, TaskStartRequest, delete_task_guarded, reject_task,
    start_task_with_identity_and_crew,
};
pub(crate) use transition::{ensure_task_not_closing, task_close_in_progress};
pub(crate) use transition::{
    infra_blocked_in_rows, infra_blocked_tasks, requeue_cleared_infra_blocked_tasks,
    requeue_cleared_infra_blocks_among,
};
pub(crate) use update::{
    AppliedTaskUpdate, DeferredTaskUpdateEffects, TaskFieldWriter, admit_agent_artifact,
    ensure_seat_admitted, may_publish_live_mandate, run_deferred_task_update_effects,
    task_field_writer, update_task, update_task_as_decision_automation,
    update_task_as_human_deferring_effects, update_task_as_precedent, update_task_as_system,
    update_task_for_process, update_task_with_owner, validate_and_normalize_task_field_edits,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use update::{update_task_as_human, update_task_from_activity};
pub(crate) use update_input::{
    AssembledTaskUpdate, TaskToolUpdateCaller, TaskUpdateCaller, assemble_task_update_params,
};
pub(crate) use upgrade_readmission::{upgrade_readmission_deferral, upgrade_settled};
pub(crate) use validation_tool::positive_validation_tools;
pub(crate) use what_landed::{landing_receipt, refuse_unlanded, task_landing};
pub(crate) use write::{
    DashboardPageReads, TaskWriteResponsePolicy, active_task_triage_map,
    job_run_is_locally_navigable, link_pull_requests, mark_readiness_preparing,
    screened_task_write_response_json, summary_status_transitions,
    task_detail_with_dashboard_extras, task_write_response_from_tool_answer,
    task_write_response_json, tasks_in_pilot_preparation,
};
pub(crate) use write::{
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
pub use contract::{
    Archive, Command, DashboardAction, DashboardOperation, DashboardWrite, Input, Outcome,
    PageRead, PageSelect, PageSelection, Publication, PublicationSource, Read, Rechecked, RowRead,
    RowsRead, ScreenedWrite, SettleMerged, Shown, TaskPages, Written,
};
pub use create::TaskCreateInput;
pub use dispatch::{admit, admit_dashboard, admit_malformed_dashboard, exec};
pub use external_merge::{
    ExternalMergeSettlement, ExternalMergeSettlementProfile, ManualDeliveryBind,
};
pub use fields_result::TaskFieldsResultPolicy;
pub use input::parse_task_hold;
pub use json::complete_task_show;
pub use list_result::{TaskListResultPolicy, TaskListResultProfile};
pub use params::{TaskAddParams, TaskUpdateParams};
pub use port::riskiness_port::TaskRiskinessEstimator;
pub use post_deploy::{PostDeployOperatorRecord, PostDeployRecordRefusal};
pub use proposed::ProposedTaskInput;
pub use row::{TaskListFilter, TaskListQuery};
pub use transient_infra::TransientInfraBlockedTask;
pub use update_input::TaskUpdateInput;
pub use web::dashboard_answer_operation;
pub use write::TaskWriteMetadata;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use add::{TaskAddOptions, add_task, add_task_with_options, validate_required_tools};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use blocked_recovery::{
    BLOCKED_TASK_RECOVERY_JOB, BlockedRecoveryInput, EpisodeDisposition, FinalRecoveryRecord,
    RecheckKind, blocked_next_step, blocked_recovery_view, recheck_blocked_tasks,
    run_blocked_task_recovery_tick,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use candidate_checkpoint::install_candidate_selection_checkpoint;
#[cfg(feature = "test-support")]
pub use decision::answer_checkpoint::{
    with_act_withdrawal_checkpoint, with_decision_answer_checkpoint,
    with_handoff_landing_lock_probe, with_handoff_landing_merge_checkpoint,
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
    without_owner_only_channel_files,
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
    LandingStopAsked, MERGE_SETTLEMENT_REFUSED_EVENT, MergeSettlementRefusal,
    MergeSettlementRefusalCode, land_completion_authorized_tasks, land_task_pull_request,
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
pub use mutation_audit::with_task_write_provenance;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use provider_limit::{provider_limits_view, short_time};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use records::search_index_checkpoint::{
    with_search_clock_probe_checkpoint, with_search_fields_read_checkpoint,
    with_search_index_write_checkpoint, with_search_row_read_checkpoint,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use requeue::{
    OperatorRequeueDisposition, requeue_task_as_operator, task_has_discardable_candidate,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use screened::{
    ScreenedTaskWrite, TaskUpdateIdentity, TaskWriteScreen, add_task_screened,
    approve_task_screened, update_task_screened,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use transition::{
    EXTERNAL_MERGE_SETTLED_EVENT, TaskStartRequest, approve_task, archive_task_as_operator,
    delete_task, delete_task_guarded, reject_task, start_task, start_task_with_identity_and_crew,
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
pub use context_repair::plan_context_file_restore;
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
pub use port::executor_host_os_limit::task_host_fleet_note;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use post_deploy::record_post_deploy_as_human;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use pull_request_links::PullRequestLinks;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use query::{
    browser_kit_backlog_waits, dependency_history, dependency_status_index, get_dependency_history,
    get_dependency_task, get_task, get_task_artifact, get_task_artifact_manifest,
    get_task_artifacts, get_task_comments, get_task_history, host_os_backlog_warning,
    list_run_tasks, list_task_metadata, list_task_metadata_for_ids, list_tasks, list_tasks_by_tags,
    list_tasks_filtered, registered_task_workspace, satisfy_completed_archived_dependencies,
    search_tasks, search_tasks_filtered, task_completion_by_complexity, task_complexity_by_id,
    task_defect_filings, task_status_index, task_terminal_transitions,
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
    get_task_row, observe_listed_task_row, observe_task_candidate_keys, observe_task_candidates,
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

/// Exercise the scheduled search-repair entry point with a controlled deadline.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn repair_search_for_test(
    runtime: &crate::runtime::Run,
    deadline: std::time::Instant,
) -> Result<(), orbit_common::OrbitError> {
    use records::TaskRecords;
    runtime
        .stored()
        .stores()
        .task_records()
        .repair_search(Some(deadline))
}

#[cfg(test)]
mod tests;
