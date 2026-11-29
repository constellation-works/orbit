//! Run commands and their typed results. Only this module and its flows can
//! construct a command, pairing its operation with the work it authorizes.

mod auto;

mod catalog;

mod catalog_command;

mod dashboard;

mod dashboard_drain;

mod detail;

mod drain;

mod failure;

mod fields;

mod fleet;

mod history;

mod inspection;

mod job;

mod leaves;

mod lineage;

mod locate;

mod lock_holders;

mod logs;

mod metrics;

mod pipeline;

mod pipeline_action;

mod pipeline_command;

mod pr_repair;

mod read;

mod resume;

mod script;

mod show;

mod submission;

mod task_labels;

mod workflow;

use std::marker::PhantomData;

use super::exec::{self, App, DashboardRow, Operation};
use crate::{Core, OrbitError};
use catalog::{catalog_reference_layers, resolve_ci_sweep_input};
use pipeline::{
    auto_drain_submission_receipt, normalize_pipeline_wait_poll_interval,
    normalize_pipeline_wait_timeout, resolve_ship_mode, ship_submission_receipt,
    unset_crew_env_warning, worker_resource_limit_evidence,
};
use pr_repair::{auto_fix_stopped, unrepaired_check_repair};
use resume::{OUT_OF_RUN_AUTO_FIX_KEY, shelving_run_id};
use resume::{plan_completion_repair_resume, resume_lineage_run_ids, submit_completion_repair_run};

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
pub(crate) use drain::prepare_input;
pub(crate) use failure::failure_root_line;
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
    JobOutcomeRow, JobRunReliability, KnowledgeStatsSummary, MIN_CONFIDENT_SAMPLE,
    ManagedExecutionCost, MetricsWindow, NormalizedTokenSummary, OrchestrationBucketKind,
    OrchestrationBucketSummary, OrchestrationModelSummary, OrchestrationSummary, OutcomeCounts,
    Rate, RatioSummary, RecoveryReliability, ReliabilityWindow, RuntimeReliability, TaskTokenSpend,
    TaskTokenTotals, TokenInputSummary,
};
#[cfg(all(test, unix))]
pub(crate) use pipeline::pipeline_worker_log_test_hook;
pub use pipeline::{
    AutoDrainRequest, AutoDrainSubmissionProfile, AutoDrainSubmissionReceipt,
    AutoDrainSubmissionSource, PipelineInvokeResult, PipelineWaitEntry, PipelineWaitResult,
    PipelineWaitStatus, PipelineWorkerLogSnapshot, ShipModeResolutionProfile, ShipRunRequest,
    ShipSubmissionProfile, ShipSubmissionReceipt, SubmissionKind, SubmissionNotices,
};
pub(crate) use pipeline::{
    ChildPipelineAdmission, ChildSubmission, PipelineSubmission, ROUTINE_DISPATCH_ORBIT_DIR_FIELD,
    ScriptScopeLauncher, SubmittedDefinition, USER_BUS_LOCATOR_ENV_VARS, WorkerLaunchError,
    canonical_allowed_crews, claude_crews_without_recorded_credential, configured_crew_env_sources,
    drain_crews_runnable_here, finalize_pipeline_worker_startup_failure,
    in_flight_ship_run_for_tasks, reserved_reconciliation_key_error,
    reserved_trusted_host_key_error, script_containment_is_strict, script_scope_launcher,
    spawn_claimed_leaf_worker, submit_automation_pipeline_run, submit_catalog_job_run,
    submit_child_pipeline_run, submit_keyed_pipeline_run, submit_no_input_catalog_job_run,
    submit_persisted_pipeline_run, submit_pipeline_run_with_trigger, unset_crew_env,
    wake_parked_job_runs, write_run_definition_snapshot,
};
#[cfg(test)]
pub(crate) use pipeline::{
    PipelineWaitClock, configure_pipeline_worker_stdio, record_run_trigger,
    run_definition_snapshot_path, wait_pipeline_runs_with_clock,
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
pub use pr_repair::{TaskAutoFixError, TaskAutoFixRefusal};
pub(crate) use pr_repair::{
    admit_ci_rerun, admit_handoff_base_update, admit_pr_auto_fix, admit_pr_base_update,
    admit_pr_infrastructure, live_out_of_run_auto_fixes, repair_out_of_run_pull_requests,
};
pub(crate) use pr_repair::{handed_back_hold, held_refusal};
pub use pr_repair::{start_task_pr_auto_fix, task_pr_auto_fix_readiness};
pub use read::RunRead;
pub use resume::submit_resume_run;
pub(crate) use resume::{PublishedResume, ResumePlan, task_ids_from_input};
pub use resume::{ResumeSubmissionProfile, ResumeSubmissionReceipt};
pub(crate) use resume::{
    authenticate_published_completion, classify_published_completion,
    desktop_native_publication_proof, escalated_publication_local_gate,
    escalated_publication_requeue_record_with, failure_handoff_local_gate,
    failure_handoff_requeue_record_with, held_forge_observation_source, owner_publication_binding,
    owner_published_candidate, pipeline_conflict_source_repair_route, plan_job_run_resume,
    preservation_to_append_with, published_completion_policy, published_owner_requeue_record,
    published_owner_requeue_refusal, published_resume, read_owner_publication_binding,
    reconcile_resume_task_ownership, record_completion_core_quota_hold, source_repair_request,
    source_repair_retained_patch, stopped_native_settlement_proof,
    submit_resident_delivery_recovery, unbound_publication_on_record_with,
    validate_source_repair_admission,
};
pub use script::DashboardScriptGrant;
pub use show::{RunDetail, ShownRun, WaitingTasks};
// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use crate::app::workspace::workspace_live_run_ids;
pub use crate::application::change_watch::{RunStateStamp, TaskChangeStamp};
pub use crate::application::contracts::{
    ClaimedLeafStage, DrainClaimedLeaf, PULL_DRAIN_JOB, PullSettlementEntry, PullSettlementOutcome,
    SUPERVISOR_LOCAL_REVIEW_SCOPE,
};
pub use crate::application::job::{
    ActivityInvocationEvidence, DrainAdmissionsStopOutcome, DrainAdmissionsStopRequest,
    DrainWindowExtensionOutcome, DrainWindowExtensionRequest, DrainWorkerLimitChangeProfile,
    DrainWorkerLimitOutcome, DrainWorkerLimitRequest, EscalationTriageSubmitError,
    JobFailureStreak, JobRunCancelOutcome, JobRunCancelResultProfile, JobRunHolder,
    JobRunListParams, JobRunOrder, JobRunProjectionEvidence, JobRunProjectionProfile,
    RunDisplayStep, RunFailureCause, RunStepSource, agent_invoke_result,
    display_steps_with_agent_execution_to_json, fold_run_incidents, job_run_task_ids,
    project_job_run, run_error_step, run_upgrade_paused,
};
pub use crate::application::workflow::{CompletionPolicy, ShipMode, resolved_ship_mode};
pub use crate::unit::crew_pool::TaskCrewBackfill;
pub use crate::unit::distributed::{
    FollowerRunObserver, LeafHydrationOutcome, LeafHydrationRequest, PULL_START_CONFLICT_ARG_IDS,
    PULL_START_HOST_REQUIRES_ARG_ID, PullStartOptionsSupplied, WorkspacePullRequest,
    pull_start_review_refusal,
};
pub use orbit_runtime::HostLifetime;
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
pub use orbit_store::contract::LandedDiffStats;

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

/// A run operation whose result has type `T`.
pub struct Command<'a, T> {
    operation: Operation,
    flow: Box<RunFlow<'a, T>>,
}

impl<'a, T> Command<'a, T> {
    fn new(operation: Operation, flow: impl FnOnce(&Core) -> Result<T, Error> + 'a) -> Self {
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
    exec::run::<RunApp<'a, T>>(core, command)
}

/// Allow this production Orbit binary to re-execute itself as a pipeline
/// worker. Call once from its `main` before it can submit any runs. Tests in
/// other crates must install the `test-support` worker override instead.
pub fn mark_process_as_pipeline_worker_binary() {
    pipeline::mark_process_as_pipeline_worker_binary();
}
