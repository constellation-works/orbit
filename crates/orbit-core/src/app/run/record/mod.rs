//! `orbit run` command implementation split across focused submodules.
//!
//! - `types` — `JobRunListParams` and `JobRunCancelResult` DTOs.
//! - `action` — cancel/archive/delete flows and pipeline state marking.
//! - `query` — list/show/history entry points plus backend queries.
//! - `reconcile` — stale-run reconciliation, terminal timing repair, audit parsing.
//! - `owner` — process signalling, owner identity classification, liveness probes (Unix + shims).
//! - `delivery` — the bounded public commit/landing observation for one task.
//! - `display_steps` — the one rule for which steps a run view renders and how an audit step reads.
//! - `conflict` — a run's terminal write, the cleanup it owes, and recording a terminal outcome
//!   that contradicts the one already persisted.
//! - `block_on_run_failure` — blocking, holding or requeueing the tasks coupled to a run that ended.
//! - `deferral` — recording a run that deferred its work instead of failing, for Incidents.
//! - `pr_open_quota_hold` — the task comment a run held on `pr_open`'s lookup quota leaves.
//! - `worker_limit` — adjusting a live auto drain's worker ceiling.
//! - `admissions_stop` — stopping new admissions on a live auto drain.
//! - `window_extension` — lengthening a live drain's window.
//! - `drain_cancel` — graceful and forced cancellation of a drain with in-flight leaves.
//! - `queued_cancel` — cancelling a run only while it is still queued, refusing one that started.
//! - `interrupted_review` — keeping the repair of a review a stopped run was inside.
//! - `rescue_candidate` — keeping a stopped run's candidate under a rescue ref.
//! - `child_timeout` — cancelling a child whose parent's wait expired, keeping its candidate.
//! - `root_cause` — typed root causes of cascaded failures, folding a listing by incident, and the
//!   run-failure observation query run views share.
//! - `step_recovery` — authenticating executor-owned recovery before it mutates Git.
//! - `state_write` — the one create-or-update run-state write, shared by the run controls, seeding
//!   and finalization, and the terminal-run refusal the controls share.
//! - `audit_record` — the job-run audit writers (`record_pipeline_audit`,
//!   `record_pipeline_diagnostic_step`) every module that audits a run shares, and the completion
//!   audit the stop, worker-ceiling and extension controls share.
//! - `worker_exit` — the persisted worker-exit record format and the reads reconciliation makes of it.
//! - `worker_scope` — the read side of a worker's containment scope, which `worker_exit` reads.
//! - `stop_sentence` — what stopped a run or step, in one sentence written from its typed code,
//!   and for an unread delivery from the phrase Orbit records with that code.
//! - `definition` — the definition snapshot a run pinned, and the reads that resolve it.
//! - `tests/*` — helpers and regression tests split by concern (actions, reconcile, owner, conflict).

// Pipeline imports record audit writers, definition reads, worker-exit evidence and scope reads,
// and `scripts/architecture/check-dependency-direction.sh` refuses the reverse edge.
mod action;
mod admissions_stop;
mod audit_record;
mod block_on_run_failure;
mod build_budget;
mod child_timeout;
mod conflict;
mod deferral;
mod definition;
mod delivery;
mod display_steps;
mod drain_cancel;
mod failure_streak;
mod interrupted_review;
mod owner;
mod pr_open_quota_hold;
mod projection;
mod pull_drain_detail;
mod query;
mod queued_cancel;
mod reconcile;
mod recorded;
mod rescue_candidate;
mod root_cause;
mod standing_drain;
mod state_write;
#[cfg(unix)]
mod step_child;
mod step_recovery;
mod stop_sentence;
mod types;
mod window_extension;
mod worker_exit;
mod worker_limit;
pub(super) mod worker_scope;

pub(in crate::app::run) use action::cancel_job_run_for_task_close;
#[cfg(unix)]
pub(crate) use action::{CANCELLATION_WORKER_EXIT_AUDIT, active_cancellation_request};
pub use action::{
    archive_job_run, cancel_job_run, cancel_job_run_with_reason, delete_job_run, read_run_state,
    read_run_states, read_run_states_exact, write_run_state,
};
pub(crate) use action::{read_run_state_json, read_run_state_jsons};
pub(crate) use admissions_stop::drain_admissions_stopped;
pub use admissions_stop::{
    DrainAdmissionsStopChange, DrainAdmissionsStopIntent, DrainAdmissionsStopOutcome,
    DrainAdmissionsStopRequest, DrainAdmissionsStopResult, RemainingDrainChild,
    stop_workspace_auto_admissions,
};
pub(in crate::app::run) use audit_record::LiveRunSteps;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use audit_record::watchdog_diagnostic_step;
pub(crate) use audit_record::{
    PipelineAuditRow, SupervisedRuns, diagnostic_step, pipeline_audit, record_pipeline_audit,
    record_pipeline_diagnostic_step, record_workspace_pipeline_audit,
};
pub use build_budget::BuildBudgetWarning;
pub(crate) use build_budget::build_budget_capacity_warnings;
pub(crate) use child_timeout::{cancel_timed_out_child, kept_candidate, kept_clause};
pub(in crate::app::run) use conflict::{TerminalRunDetail, finalize_job_run_transition};
pub use conflict::{
    finalize_job_run_with_reservation_cleanup,
    finalize_job_run_with_reservation_cleanup_and_diagnostic,
};
pub(crate) use deferral::{record_held_deferral, record_run_deferral};
pub(crate) use definition::{
    pipeline_worker_file_name, read_run_definition_snapshot, resolve_run_definition,
    run_definition_snapshot_path,
};
pub(crate) use delivery::{
    CodebaseDeliveryScan, find_task_delivery, observe_claimed_leaf_delivery,
    observe_codebase_task_delivery, observe_run_delivery_for_task,
};
pub use delivery::{observe_run_delivery, observe_task_delivery};
pub use display_steps::{RunDisplayStep, RunDisplaySteps, RunStepSource, run_display_steps};
pub(crate) use drain_cancel::complete_graceful_drain_cancel;
pub use drain_cancel::{cancel_job_run_with_options, cancel_job_run_with_options_and_policy};
pub(crate) use failure_streak::JOB_FAILURE_STREAK_WARN;
pub use failure_streak::{JobFailureStreak, StreakErrorAgreement, job_failure_streaks};
pub(crate) use owner::{
    RunOwnerLiveness, run_finished_and_owner_stopped, run_owner_liveness,
    running_run_has_verified_owner, running_run_owner_is_stale,
};
pub(crate) use pr_open_quota_hold::{PrOpenQuotaRecovery, record_pr_open_quota_hold};
pub use projection::{
    ActivityInvocationEvidence, JobRunListStates, JobRunProjectionEvidence,
    JobRunProjectionProfile, display_steps_with_agent_execution_to_json, job_run_task_ids,
    job_run_to_json, project_job_run, run_error_step,
};
pub(crate) use projection::{
    add_bounded_display_steps_to_json, bound_bounded_agent_invocation_answer,
    read_job_run_list_states, run_execution_progress_to_json,
    trim_full_show_agent_invocation_answer,
};
pub use pull_drain_detail::{RunPullDrainEvidence, RunPullDrainWarning};
pub(crate) use pull_drain_detail::{RunPullDrainSource, read_run_pull_drain_evidence};
pub use query::{
    activity_invocation_evidence, count_job_runs_observed, get_job_runs_by_id, job_history,
    list_job_runs, list_job_runs_observed, show_job_run, show_job_run_observed,
};
pub(crate) use query::{
    count_job_runs, list_job_run_durations, show_job_run_without_drain_leaf_settlement,
};
pub(crate) use query::{get_job_run_backend, get_job_run_state_backend, job_run_query};
pub use queued_cancel::cancel_queued_job_run;
pub(crate) use reconcile::{
    grant_after_stale_owner_reconcile, list_orphaned_pending_job_runs,
    list_orphaned_running_job_runs, list_stale_task_reservations,
};
pub(crate) use reconcile::{
    job_live_on_host, provider_evidence_allows_orphan_finalization, reconcile_stale_job_run,
    reconcile_stale_job_run_by_id, reconcile_stale_job_runs, reconcile_stale_job_runs_on_open,
    stale_job_run_candidates,
};
pub use reconcile::{
    reconcile_stale_owned_reservations_for_files, release_stale_task_reservations,
    reserve_task_locks,
};
pub use recorded::{
    JobRunHolder, RecordedJobRun, job_run_holder, job_run_recording_workspaces, recorded_job_run,
};
pub(crate) use rescue_candidate::keep_rescue_candidate;
pub use root_cause::{RunFailureCause, RunIncident, fold_run_incidents, run_upgrade_paused};
pub(crate) use root_cause::{
    RunFailureContextProfile, RunFailureContextWarning, RunFailureEvidence, RunFailureRead,
    run_failure_cause, run_failure_context, run_root_cause,
};
pub(crate) use root_cause::{record_run_root_cause, run_outcome_reason};
pub use standing_drain::workspace_drain_intent;
pub(crate) use standing_drain::{
    DrainAdmissionWindow, drain_admission_windows_since, drain_intent_json,
    record_drain_start_intent,
};
pub(in crate::app::run) use state_write::{RunStateCreation, update_or_create_run_state};
pub(crate) use state_write::{ensure_run_not_terminal, terminal_run_error};
pub(crate) use step_recovery::{recovery_run_descends_from, validate_step_recovery_mutation};
pub use stop_sentence::audit_step_error_sentence;
pub(crate) use stop_sentence::{
    refusal_sentence, released_task_hold_sentence, run_stop_sentence, unread_delivery_stop_sentence,
};
pub use types::{
    JobRunCancelOutcome, JobRunCancelResult, JobRunCancelResultProfile, JobRunListParams,
    JobRunOrder, UnstoppedChild, UnstoppedLeaf,
};
pub use window_extension::{
    DrainWindowExtensionChange, DrainWindowExtensionOutcome, DrainWindowExtensionRequest,
    extend_drain_window,
};
pub(crate) use window_extension::{close_pull_window, drain_deadline, pull_window_closed};
pub(crate) use worker_exit::lifecycle::{WorkerLifetime, record_worker_reap};
pub(crate) use worker_exit::{
    NO_EXIT_OBSERVED, ScopeEvidence, SignalSender, WORKER_CLAIM_AUDIT, WORKER_EXIT_AUDIT,
    WorkerExit,
};
#[cfg(target_os = "linux")]
pub(crate) use worker_exit::{SENDER_CGROUP_MAX_BYTES, SENDER_COMM_MAX_BYTES};
// Linux workers write stop evidence and unix tests read it back; no other build uses these names.
#[cfg(any(target_os = "linux", all(unix, test)))]
pub(crate) use worker_exit::{
    SIGNAL_SENDER_MARKER, STOP_EVIDENCE_HEADER, StopEvidenceHeader, stop_evidence_path,
};
pub(crate) use worker_limit::active_drain_run_id;
pub use worker_limit::{
    DrainWorkerLimitChange, DrainWorkerLimitChangeProfile, DrainWorkerLimitOutcome,
    DrainWorkerLimitRequest, set_drain_worker_limit,
};
pub(crate) use worker_scope::{
    SCOPE_UNIT_PREFIX, SCOPE_UNIT_SUFFIX, WorkerScopeCgroup, event_count, stat_value,
};

#[cfg(feature = "test-support")]
pub(crate) use delivery::{add_delivery_repository_reads, delivery_repository_reads};
#[cfg(feature = "test-support")]
pub use root_cause::with_run_root_cause_write_hook;

/// A claimed worker conclusively exited without a recorded cancellation.
/// The reconciler cannot reap its exit signal once the process is gone; it
/// names the exit the worker's supervisor recorded, if any [ORB-17179].
pub(crate) const WORKER_TERMINATED_ERROR_CODE: &str = "worker_terminated";

/// Error code on the diagnostic step of a run that failed after its worker
/// scope hit a memory or task limit.
pub(crate) const WORKER_RESOURCE_LIMIT_ERROR_CODE: &str = "worker_resource_limit";

/// Diagnostic code for a strict launch refused before any worker process ran.
pub(crate) const WORKER_CONTAINMENT_UNAVAILABLE_ERROR_CODE: &str = "worker_containment_unavailable";

/// Diagnostic code for a worker that exited before claiming its run because
/// the workspace's effective configuration failed admission.
pub(crate) const WORKER_STARTUP_CONFIG_INVALID_ERROR_CODE: &str = "worker_startup_config_invalid";

/// [ORB-12038] `error_code` recorded on the diagnostic step for a routine-
/// dispatch workspace mismatch, so `orbit run show` names the cause rather
/// than an operator finding only a bare `cancelled` state.
pub(crate) const ROUTINE_DISPATCH_WORKSPACE_MISMATCH_ERROR_CODE: &str =
    "routine_dispatch_workspace_mismatch";

#[cfg(test)]
mod tests;
