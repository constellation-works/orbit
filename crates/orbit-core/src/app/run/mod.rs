//! Run commands and their typed results. Only this module, its flows and
//! `app::drain`, whose commands compose the drain units above this app, can
//! construct a command, pairing its operation with the work it authorizes.
//!
//! Tier: core. Names: task.

mod activity_tool_requirements;
mod admission_port;
mod agent;
mod auto;
mod auto_concurrency_port;
mod auto_task_port;
mod automation_port;
mod binding;
mod cancel_request;
mod catalog;
mod catalog_command;
mod claimed;
mod claimed_leaf;
mod dashboard;
mod dashboard_drain;
mod delivery;
mod delivery_attention;
mod detail;
mod drain_entry;
mod drain_leaf_port;
mod drain_port;
mod exec;
mod execution;
mod experiment_port;
mod failure;
mod fields;
mod final_recovery;
mod fleet;
mod forecast_delivery;
mod forge_hold_resume;
mod gc_port;
mod history;
mod inspection;
mod job;
mod leaves;
mod lineage;
mod locate;
mod lock_holders;
mod logs;
mod metrics;
mod orphan_adoption;
mod pilot_submit;
mod pipeline;
mod pipeline_action;
mod pipeline_command;
mod pr_repair;
mod published_delivery;
mod pull_run_detail;
mod pull_settlement;
mod read;
mod record;
mod reliability;
mod resume;
mod review_hold;
mod review_hook;
mod review_layer;
mod run_stage;
mod run_worktree;
mod script;
mod script_step;
mod show;
mod stale_base;
mod standing_drain_keeper;
mod submission;
mod summary;
mod task_labels;
mod task_port;
mod triage_submit;
mod upgrade_resume;
mod why_stuck;
mod workflow;
mod workflow_rule;

use std::marker::PhantomData;

use super::exec::{self as app_exec, App, DashboardRow, Operation};
use crate::app::task::current_task_write_provenance;
use crate::{Core, OrbitError};
use catalog::{catalog_reference_layers, resolve_ci_sweep_input};
use pipeline::{
    normalize_pipeline_wait_poll_interval, normalize_pipeline_wait_timeout, resolve_ship_mode,
    ship_submission_receipt, unset_crew_env_warning, worker_resource_limit_evidence,
};
use pr_repair::{auto_fix_stopped, unrepaired_check_repair};
use resume::{OUT_OF_RUN_AUTO_FIX_KEY, shelving_run_id};
use resume::{plan_completion_repair_resume, resume_lineage_run_ids};

pub use crate::app::task::pilot::{
    TaskPilotRefusal, TaskPilotSubmission, TaskPilotSubmissionDashboardView, TaskPilotSubmitError,
};
#[cfg(test)]
pub(crate) use activity_tool_requirements::set_grant_classification_override;
pub(crate) use activity_tool_requirements::{
    DisallowGrant, IMPLEMENTING_ACTIVITY, agent_tool_grant_classification, classify_disallow_grant,
    drops_disallowed_requirements, granted_tool_refusal, implementing_activity_disallow_list,
    unliftable_required_tool_error,
};
pub(crate) use admission_port::{JobAdmissionPort, OPERATOR_READINESS_OVERRIDE_INPUT};
pub use agent::{AgentInvokeResult, agent_invoke_result};
pub(crate) use auto_concurrency_port::JobAutoConcurrencyPort;
pub(crate) use auto_task_port::JobAutoTaskPort;
pub(crate) use automation_port::JobAutomationPort;
pub use binding::{RunBindingView, run_binding_view};
pub(crate) use binding::{
    admit_submission_binding, plugin_call_binding, recheck_plugin_call_binding,
    require_operator_dispatch,
};
pub use cancel_request::{JobRunCancelOptions, JobRunCancelRequest};
pub use catalog::{
    CatalogReferenceLayer, JobCatalogEntry, JobCatalogFilter, JobDefinitionReads,
    job_catalog_to_json_with_last_run,
};
pub(crate) use catalog::{
    DEFAULT_JOB_FILES, V2JobExecutionMembership, V2JobNameCache, is_default_job_name,
    job_activity_roles, job_default_input, load_v2_job_asset_by_name, load_v2_job_assets,
    load_v2_job_execution_membership, resolved_job_spec, seed_default_jobs, shipped_job_spec,
    v2_job_by_name_cached,
};
pub use catalog::{list_job_catalog_with_last_run, show_job_catalog_entry};
pub use catalog_command::{JobCatalog, JobRunsPage};
pub(crate) use claimed::{
    ClaimedLeaf, authorize_claimed_leaf, captured_final_validation_commands,
    claim_validation_gates, claimed_leaf_admission, claimed_leaf_in_final_recovery,
    current_claimed_leaf, host_validation_gates, live_claimed_leaf, local_validation_gates,
};
pub(crate) use delivery::{
    PrForgeCheck, pr_forge_refusal, resolve_admitted_delivery_route, resolve_delivery_route,
    task_delivery_job_ids,
};
pub(crate) use delivery_attention::{
    LANDING_REVIEW_SETTLE_STEP, ReviewDeliverySource, StalledReviewDelivery, delivery_hold,
    landing_review_gate_facts, latest_delivery_holds, newest_delivery_run,
    newest_single_task_delivery_run, stalled_review_deliveries,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use delivery_attention::{delivery_attention, delivery_attention_map};
pub use drain_entry::DrainEntryPoint;
pub(crate) use drain_leaf_port::JobDrainLeafPort;
pub(crate) use drain_port::{JobDrainPort, JobPullSettlementPort};
pub use exec::V2JobRunResult;
pub(crate) use exec::{V2RunFinalizationOptions, finalize_v2_pipeline_run, seed_v2_pipeline_run};
#[cfg(not(feature = "test-support"))]
pub(crate) use exec::{replay_job_run_with_claim, submit_replay_run};
pub(crate) use execution::{AdmittedInvocation, ExecutionPort};
pub(crate) use experiment_port::JobExperimentPort;
pub(crate) use failure::failure_root_line;
pub(crate) use final_recovery::{admit_run_final_recovery, apply_run_final_recovery};
pub(crate) use forecast_delivery::is_forecast_delivery_run;
pub(crate) use forge_hold_resume::auto_resume_forge_held_runs;
pub(crate) use gc_port::JobGcPort;
pub use history::{
    FailureRow, RUN_FAILURE_OUTCOMES, RunHistory, RunListFilter, RunListProfile, RunStateRefusal,
    RunStateSelector,
};
pub use job::{JobEntry, PilotRequest, SubmittedJob, WorkflowDispatchResult, wait_timeout};
pub use leaves::{DrainLeafSummary, WaitingBacklog, WaitingTask, waiting_backlog};
pub use locate::{LookupError, RunLookup, admit_dashboard_replay};
pub use logs::{LogFollower, LogSnapshot};
pub use metrics::{
    ActivityCount, ActivityRole, BucketGranularity, BucketOutcomeRow, DoubleReadSummary,
    JobOutcomeRow, JobRunReliability, KnowledgeCoverage, KnowledgeStatsSummary,
    MIN_CONFIDENT_SAMPLE, ManagedExecutionCost, MetricsWindow, NormalizedTokenSummary,
    OrchestrationBucketKind, OrchestrationBucketSummary, OrchestrationModelSummary,
    OrchestrationSummary, OutcomeCounts, Rate, RatioSummary, RecoveryReliability,
    ReliabilityWindow, RuntimeReliability, TaskTokenSpend, TaskTokenTotals, TokenInputSummary,
};
pub(crate) use orphan_adoption::{AdoptionAuthority, adopt_orphaned_deliveries};
#[cfg(not(feature = "test-support"))]
pub(crate) use pilot_submit::submit_explicit_task_pilot;
pub(crate) use pilot_submit::{live_task_pilot_run, validate_pilot_string_task_ids_input};
#[cfg(not(feature = "test-support"))]
pub(crate) use pipeline::auto_drain_submission_receipt;
#[cfg(all(test, unix))]
pub(crate) use pipeline::pipeline_worker_log_test_hook;
pub use pipeline::{
    AutoDrainRequest, AutoDrainSubmissionProfile, AutoDrainSubmissionReceipt,
    AutoDrainSubmissionSource, PipelineInvokeResult, PipelineSubmissionProfile,
    PipelineSubmissionReceipt, PipelineWaitEntry, PipelineWaitResult, PipelineWaitStatus,
    PipelineWorkerLogSnapshot, ShipModeResolutionProfile, ShipRunRequest, ShipSubmissionProfile,
    ShipSubmissionReceipt, SubmissionKind, SubmissionNotices,
};
pub(crate) use pipeline::{
    ChildPipelineAdmission, ChildSubmission, PipelineSubmission, ROUTINE_DISPATCH_ORBIT_DIR_FIELD,
    ScriptScopeLauncher, SubmittedDefinition, USER_BUS_LOCATOR_ENV_VARS, WorkerLaunchError,
    canonical_allowed_crews, claude_crews_without_recorded_credential, configured_crew_env_sources,
    drain_crews_runnable_here, finalize_pipeline_worker_startup_failure,
    in_flight_ship_run_for_tasks, pipeline_run_blocker, reserved_reconciliation_key_error,
    reserved_trusted_host_key_error, script_containment_is_strict, script_scope_launcher,
    spawn_claimed_leaf_worker, submit_automation_pipeline_run, submit_catalog_job_run,
    submit_catalog_job_run_with_priority, submit_child_pipeline_run, submit_job_run_with_binding,
    submit_keyed_pipeline_run, submit_no_input_catalog_job_run, submit_persisted_pipeline_run,
    submit_pipeline_run_with_trigger, unset_crew_env, wake_parked_job_runs,
    write_run_definition_snapshot,
};
#[cfg(test)]
pub(crate) use pipeline::{
    PipelineWaitClock, configure_pipeline_worker_stdio, record_run_trigger,
    wait_pipeline_runs_readout,
};
pub use pipeline::{
    execute_pipeline_run_worker, read_pipeline_worker_log, submission_notices, submit_job_run,
    submit_pipeline_run, submit_ship_run, submit_workspace_auto_run, wait_pipeline_runs,
};
pub(crate) use pipeline_action::{
    context_conflict_check, gate_admission_stop, gate_starvation_step, pipeline_success_guard,
    record_pipeline_results_audit, reserve_locks, resolve_delivery_job, validate_bundles,
    wait_success_status,
};
pub(crate) use pipeline_command::{answer_pipeline_wait_check, validate_resident_job_call};
pub use pr_repair::{TaskAutoFixError, TaskAutoFixRefusal};
pub(crate) use pr_repair::{
    admit_ci_rerun, admit_handoff_base_update, admit_pr_auto_fix, admit_pr_base_update,
    admit_pr_infrastructure, live_out_of_run_auto_fixes, pr_auto_fix_spent,
    recover_merge_quota_holds, repair_out_of_run_pull_requests,
};
pub(crate) use pr_repair::{handed_back_hold, held_refusal};
#[cfg(not(feature = "test-support"))]
pub(crate) use pr_repair::{start_task_pr_auto_fix, task_pr_auto_fix_readiness};
pub(crate) use published_delivery::PublishedDelivery;
pub use pull_run_detail::{OwnerBusyBackoff, PullCrewWindow, PullLeafClaim, RefusedPullSettlement};
pub(crate) use pull_settlement::SETTLEMENT_REFUSAL_REMEDY;
pub use read::RunRead;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use record::watchdog_diagnostic_step;
pub use record::{
    ActivityInvocationEvidence, DrainAdmissionsStopChange, DrainAdmissionsStopIntent,
    DrainAdmissionsStopOutcome, DrainAdmissionsStopRequest, DrainAdmissionsStopResult,
    DrainWindowExtensionChange, DrainWindowExtensionOutcome, DrainWindowExtensionRequest,
    DrainWorkerLimitChange, DrainWorkerLimitChangeProfile, DrainWorkerLimitOutcome,
    DrainWorkerLimitRequest, JobFailureStreak, JobRunCancelOutcome, JobRunCancelResult,
    JobRunCancelResultProfile, JobRunHolder, JobRunListParams, JobRunListStates, JobRunOrder,
    JobRunProjectionEvidence, JobRunProjectionProfile, RecordedJobRun, RemainingDrainChild,
    RunDisplayStep, RunDisplaySteps, RunFailureCause, RunIncident, RunPullDrainEvidence,
    RunPullDrainWarning, RunStepSource, StreakErrorAgreement, UnstoppedChild, UnstoppedLeaf,
    activity_invocation_evidence, archive_job_run, cancel_job_run, cancel_job_run_with_options,
    cancel_job_run_with_options_and_policy, cancel_job_run_with_reason, cancel_queued_job_run,
    count_job_runs_observed, delete_job_run, display_steps_with_agent_execution_to_json,
    extend_drain_window, finalize_job_run_with_reservation_cleanup,
    finalize_job_run_with_reservation_cleanup_and_diagnostic, fold_run_incidents,
    get_job_runs_by_id, job_failure_streaks, job_history, job_run_holder,
    job_run_recording_workspaces, job_run_task_ids, job_run_to_json, list_job_runs,
    list_job_runs_observed, observe_run_delivery, observe_task_delivery, project_job_run,
    read_run_state, read_run_states, read_run_states_exact,
    reconcile_stale_owned_reservations_for_files, recorded_job_run,
    release_stale_task_reservations, reserve_task_locks, run_display_steps, run_error_step,
    run_upgrade_paused, set_drain_worker_limit, show_job_run, show_job_run_observed,
    stop_workspace_auto_admissions, workspace_drain_intent, write_run_state,
};
#[cfg(unix)]
pub(crate) use record::{CANCELLATION_WORKER_EXIT_AUDIT, active_cancellation_request};
pub(crate) use record::{
    CodebaseDeliveryScan, DrainAdmissionWindow, JOB_FAILURE_STREAK_WARN, NO_EXIT_OBSERVED,
    PipelineAuditRow, RunFailureContextProfile, RunFailureContextWarning, RunFailureEvidence,
    RunFailureRead, RunOwnerLiveness, RunPullDrainSource, SCOPE_UNIT_PREFIX, SCOPE_UNIT_SUFFIX,
    ScopeEvidence, SignalSender, SupervisedRuns, WORKER_CLAIM_AUDIT, WORKER_EXIT_AUDIT,
    WORKER_TERMINATED_ERROR_CODE, WorkerExit, WorkerLifetime, WorkerScopeCgroup,
    active_drain_run_id, add_bounded_display_steps_to_json, bound_bounded_agent_invocation_answer,
    build_budget_capacity_warnings, cancel_timed_out_child, close_pull_window,
    complete_graceful_drain_cancel, count_job_runs, diagnostic_step, drain_admission_windows_since,
    drain_admissions_stopped, drain_deadline, drain_intent_json, ensure_run_not_terminal,
    event_count, find_task_delivery, get_job_run_backend, get_job_run_state_backend,
    grant_after_stale_owner_reconcile, job_live_on_host, job_run_query, keep_rescue_candidate,
    kept_candidate, kept_clause, list_job_run_durations, list_orphaned_pending_job_runs,
    list_orphaned_running_job_runs, list_stale_task_reservations, observe_claimed_leaf_delivery,
    observe_codebase_task_delivery, observe_run_delivery_for_task, pipeline_audit,
    pipeline_worker_file_name, provider_evidence_allows_orphan_finalization, pull_window_closed,
    read_job_run_list_states, read_run_definition_snapshot, read_run_pull_drain_evidence,
    read_run_state_json, read_run_state_jsons, reconcile_stale_job_run,
    reconcile_stale_job_run_by_id, reconcile_stale_job_runs, reconcile_stale_job_runs_on_open,
    record_drain_start_intent, record_held_deferral, record_pipeline_audit,
    record_pipeline_diagnostic_step, record_run_deferral, record_run_root_cause,
    record_worker_reap, record_workspace_pipeline_audit, recovery_run_descends_from,
    resolve_run_definition, run_definition_snapshot_path, run_execution_progress_to_json,
    run_failure_cause, run_failure_context, run_outcome_reason, run_owner_liveness, run_root_cause,
    running_run_has_verified_owner, running_run_owner_is_stale,
    show_job_run_without_drain_leaf_settlement, stale_job_run_candidates, stat_value,
    terminal_run_error, trim_full_show_agent_invocation_answer, validate_step_recovery_mutation,
};
// Linux sender capture only; unix tests read these at `record::worker_exit`.
#[cfg(target_os = "linux")]
pub(crate) use record::{SENDER_CGROUP_MAX_BYTES, SENDER_COMM_MAX_BYTES};
pub(crate) use review_layer::{review_layer_json, review_layer_json_for_run};
pub(crate) use workflow_rule::{
    AUTO_WORKFLOW_ALIAS, MAX_DRAIN_WINDOW_SECONDS, SHIP_WORKFLOW_ALIAS, build_ship_input,
    drain_window_input_error, find_workflow, validate_drain_window,
};
// Linux workers write stop evidence and unix tests read it back; no other build uses these names.
#[cfg(any(target_os = "linux", all(unix, test)))]
pub(crate) use record::{
    SIGNAL_SENDER_MARKER, STOP_EVIDENCE_HEADER, StopEvidenceHeader, stop_evidence_path,
};
pub(crate) use resume::submit_drain_resume;
#[cfg(not(feature = "test-support"))]
pub(crate) use resume::submit_resume_run;
pub(crate) use resume::{
    DeliveryRecoveryAuthority, authenticate_published_completion, classify_published_completion,
    desktop_native_publication_proof, escalated_publication_local_gate,
    escalated_publication_requeue_record_with, failure_handoff_local_gate,
    failure_handoff_requeue_record_with, held_forge_observation_source, owner_publication_binding,
    owner_published_candidate, pipeline_conflict_source_repair_route, plan_job_run_resume,
    preservation_to_append_with, published_completion_policy, published_owner_requeue_record,
    published_owner_requeue_refusal, published_resume, read_owner_publication_binding,
    reconcile_resume_task_ownership, record_completion_core_quota_hold, source_repair_request,
    source_repair_retained_patch, stopped_native_settlement_proof, submit_delivery_recovery,
    unbound_publication_on_record_with, validate_source_repair_admission,
};
pub(crate) use resume::{DrainResume, PublishedResume, ResumePlan, task_ids_from_input};
pub use resume::{ResumeSubmissionProfile, ResumeSubmissionReceipt};
pub use review_hold::{HandedOffReviewClaim, ReviewHold, ReviewHoldKind};
pub(crate) use review_hold::{
    current_review_hold, open_handed_off_claim, recover_handed_off_claim_command,
    settle_merged_command,
};
pub(crate) use review_hook::ReviewAdmissionHook;
pub(crate) use run_stage::job_run_stage;
pub(crate) use run_worktree::{job_run_worktree, local_run_branches, recorded_run_worktree};
pub use script::DashboardScriptGrant;
pub use script_step::ScriptGrantOverview;
pub(crate) use script_step::{
    apply_script_grant_answer, attach_script_files, check_free_form_act, check_script_act,
    free_form_act_card, free_form_checkout_git, free_form_cwd_in_own_checkout, load_script_act,
    prepare_free_form_act, prepare_script_act, raise_script_grant_request, record_script_act,
    run_script_line, run_script_step, script_act_card, script_sandbox_report,
    verify_script_output_set,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use script_step::{grant_script_from_dashboard, script_grant_overview};
pub use show::{RunDetail, ShownRun, WaitingTasks};
pub(crate) use stale_base::{
    has_admitted_local_setup_after_hold, retain_local_host_runs, stale_base_hold,
    stale_owner_base_cleared,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use standing_drain_keeper::standing_drain_keeper_view;
pub(crate) use standing_drain_keeper::{
    KeeperDecision, run_standing_drain_keeper_tick, standing_drain_keeper_breaker,
    standing_drain_work_waiting,
};
pub(crate) use task_port::TaskPort;
pub use triage_submit::{EscalationTriageRefusal, EscalationTriageSubmitError};
#[cfg(not(feature = "test-support"))]
pub(crate) use triage_submit::{
    escalation_triage_eligibility_json, submit_explicit_escalation_triage,
};
pub(crate) use upgrade_resume::{
    auto_resume_upgrade_interrupted_runs, drain_upgrade_boundary, is_claimed_execution,
    yield_run_at_step_boundary,
};
// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use crate::unit::change_watch::{RunStateStamp, TaskChangeStamp};
pub use crate::unit::crew_pool::TaskCrewBackfill;
pub use claimed_leaf::{ClaimedLeafStage, DrainClaimedLeaf};
pub use orbit_runtime::audit::run::{
    AuditStepOutcome, RunAuditEvent, RunAuditStep, RunProviderProcess, RunScriptExecution,
};
pub use orbit_runtime::audit::run_events::{RunEventsPage, RunEventsPageResult};
pub use orbit_runtime::audit::run_logs::{HTTP_PREVIEW_MAX_BYTES, RunCliInvocationProfile};
pub use orbit_runtime::host_resource::accuracy::{
    AccuracySelection, DrainLimiters, DrainShadowDecisions, ErrorSummary, ForecastAccuracy,
    OffsetAccuracy,
};
pub use orbit_runtime::host_resource::forecast::HostCapacity;
pub use orbit_runtime::host_resource::profile::{
    BUILD_LIKE_CORES, BUILD_LIKE_MINUTES, ResourceProfile,
};
pub use orbit_runtime::host_resource::{HostResourceMonitor, HostResourceStatus};
pub use orbit_runtime::scripts::{ScriptGrantOptions, ScriptGrantState, ScriptStatus};
pub use pull_settlement::{PullSettlementEntry, PullSettlementOutcome};
pub use review_layer::SUPERVISOR_LOCAL_REVIEW_SCOPE;
pub use workflow_rule::{CompletionPolicy, ShipMode, resolved_ship_mode};

// Entry points a shipped build reaches only through `exec`; fixtures drive them directly.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use delivery_attention::{
    delivery_attention, delivery_attention_map, with_review_read_budget_for_test,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use exec::{
    replay_job_run, replay_job_run_with_claim, run_job_v2_from_yaml, submit_replay_run,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use pilot_submit::submit_explicit_task_pilot;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use pipeline::auto_drain_submission_receipt;
#[cfg(all(feature = "test-support", target_os = "linux"))]
#[doc(hidden)]
pub use pipeline::install_worker_scope_hook;
#[cfg(all(feature = "test-support", unix))]
#[doc(hidden)]
pub use pipeline::with_pipeline_worker_log_open_hook;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use pipeline::worker_command_override::{
    RUN_ID_PLACEHOLDER, install_process_wide as install_substitute_pipeline_worker,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use pipeline::{
    WorkerReapPhase, install_worker_reap_hook, pipeline_worker_observer_completed,
    pipeline_workers_spawned,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use pr_repair::{start_task_pr_auto_fix, task_pr_auto_fix_readiness};
#[cfg(feature = "test-support")]
pub use record::with_run_root_cause_write_hook;
#[cfg(feature = "test-support")]
pub(crate) use record::{add_delivery_repository_reads, delivery_repository_reads};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use reliability::pipeline_reliability;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use resume::submit_resume_run;
#[cfg(feature = "test-support")]
pub use resume::with_merge_quota_recovery_time;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use script_step::{
    grant_script_from_dashboard, open_script_grant_requests, script_grant_overview,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use standing_drain_keeper::standing_drain_keeper_view;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use triage_submit::{escalation_triage_eligibility_json, submit_explicit_escalation_triage};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use upgrade_resume::record_upgrade_interruption_for_test;

/// The job a follower drain runs. Run records persist this string, so its
/// value never changes.
pub const PULL_DRAIN_JOB: &str = orbit_types::workflow::WORKSPACE_PULL_PIPELINE_JOB;

/// Audit identity used for system-initiated (non-agent) mutations.
pub(crate) const SYSTEM_AUDIT_IDENTITY: &str = "system";

/// A run operation whose result has type `T`.
pub struct Command<'a, T> {
    operation: Operation,
    flow: Box<RunFlow<'a, T>>,
}

impl<'a, T> Command<'a, T> {
    pub(crate) fn new(
        operation: Operation,
        flow: impl FnOnce(&Core) -> Result<T, Error> + 'a,
    ) -> Self {
        Self {
            operation,
            flow: Box::new(move |core| {
                flow(core).map(|value| Outcome {
                    value,
                    exit_code: 0,
                    row: RowDue::Declared,
                })
            }),
        }
    }
}

type RunFlow<'a, T> = dyn FnOnce(&Core) -> Result<Outcome<T>, OrbitError> + 'a;

/// The read model or submission receipt, with its native command exit status.
pub struct Outcome<T> {
    /// The value the surface renders.
    pub value: T,
    exit_code: i32,
    row: RowDue,
}

/// What the dashboard row a command declared records of an admitted outcome.
enum RowDue {
    /// A success.
    Declared,
    /// Nothing: the command wrote nothing.
    Nothing,
    /// A failure with this text.
    Failure(&'static str),
}

/// A run flow's error, preserved for surface-specific error rendering.
pub type Error = OrbitError;

struct RunApp<'a, T>(PhantomData<&'a T>);

impl<'a, T: 'a> App for RunApp<'a, T> {
    type Command = Command<'a, T>;

    type Outcome = Outcome<T>;

    type Error = Error;

    fn operation(command: &Self::Command) -> Operation {
        command.operation.clone()
    }

    fn run(core: &Core, command: Self::Command) -> Result<Self::Outcome, Error> {
        (command.flow)(core)
    }

    fn exit_code(outcome: &Self::Outcome) -> i32 {
        outcome.exit_code
    }

    fn dashboard_row(
        result: &Result<Self::Outcome, Error>,
        _target: &str,
        arguments: serde_json::Value,
    ) -> Option<DashboardRow> {
        match result.as_ref().map(|outcome| &outcome.row) {
            Ok(RowDue::Nothing) => None,
            Ok(RowDue::Failure(failure)) => Some(DashboardRow {
                failure: Some((*failure).to_string()),
                target: None,
                arguments,
            }),
            Ok(RowDue::Declared) | Err(_) => Some(DashboardRow::of(result, arguments)),
        }
    }
}

/// Authorize, audit and execute one run command.
pub fn exec<'a, T: 'a>(core: &Core, command: Command<'a, T>) -> Result<Outcome<T>, Error> {
    app_exec::run::<RunApp<'a, T>>(core, command)
}

/// Allow this production Orbit binary to re-execute itself as a pipeline
/// worker. Call once from its `main` before it can submit any runs. Tests in
/// other crates must install the `test-support` worker override instead.
pub fn mark_process_as_pipeline_worker_binary() {
    pipeline::mark_process_as_pipeline_worker_binary();
}

/// Report a failed follow-up (diagnostic step, audit row, cancellation) that
/// must not replace the outcome the caller is already returning. Discarding
/// the result would leave the run without the record and without a trace of
/// why.
pub(crate) fn log_best_effort<T>(
    operation: &'static str,
    run_id: &str,
    result: Result<T, orbit_common::OrbitError>,
) {
    if let Err(error) = result {
        tracing::warn!(
            target: "orbit.core.job_run",
            run_id,
            operation,
            error = %error,
            "best-effort run bookkeeping failed",
        );
    }
}

pub(crate) fn stamp_run_starter(
    trigger: &mut orbit_types::workflow::JobRunTrigger,
    local_actor: impl FnOnce() -> orbit_types::identity::RecordActor,
) {
    use orbit_types::identity::{RecordActor, RecordActorKind};
    use orbit_types::workflow::JobRunTriggerKind;

    if trigger.actor.is_some() || trigger.kind == JobRunTriggerKind::Child {
        return;
    }
    let actor = if let Some(name) = &trigger.routine {
        let mut actor = RecordActor::new(RecordActorKind::Routine, name);
        actor.routine = Some(name.clone());
        Box::new(actor)
    } else {
        current_task_write_provenance()
            .and_then(|provenance| provenance.actor)
            .unwrap_or_else(|| Box::new(local_actor()))
    };
    trigger.actor = Some(actor);
}

#[cfg(test)]
mod tests;
