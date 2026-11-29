//! `orbit run` command implementation split across focused submodules.
//!
//! - `types` — `JobRunListParams` and `JobRunCancelResult` DTOs.
//! - `actions` — cancel/archive/delete flows and pipeline state marking.
//! - `query` — list/show/history entry points plus backend queries.
//! - `reconcile` — stale-run reconciliation, terminal timing repair, audit parsing.
//! - `owner` — process signalling, owner identity classification, liveness probes (Unix + shims).
//! - `delivery` — the bounded public commit/landing observation for one task.
//! - `display_steps` — the one rule for which steps a run view renders and how an audit step reads.
//! - `conflict` — a run's terminal write, the cleanup it owes, and recording a terminal outcome
//!   that contradicts the one already persisted.
//! - `block_on_run_failure` — blocking, holding or requeueing the tasks coupled to a run that ended.
//! - `deferral` — recording a run that deferred its work instead of failing, for Incidents.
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
//! - `state_write` — the one create-or-update run-state write and terminal-run refusal the run controls share.
//! - `audit_record` — the job-run audit writers (`record_pipeline_audit`,
//!   `record_pipeline_diagnostic_step`) every module that audits a run shares, and the completion
//!   audit the stop, worker-ceiling and extension controls share.
//! - `worker_exit` — the persisted worker-exit record format and the reads reconciliation makes of it.
//! - `worker_scope` — the read side of a worker's containment scope, which `worker_exit` reads.
//! - `definition` — the definition snapshot a run pinned, and the reads that resolve it.
//! - `tests/*` — helpers and regression tests split by concern (actions, reconcile, owner, conflict).

// `run` sits below `pipeline`: pipeline imports the four `pub(super)` modules
// below (audit writer, definition reads, worker-exit evidence and scope reads),
// and `scripts/check-dependency-direction.sh` refuses the reverse edge.
mod actions;
mod admissions_stop;
pub(crate) mod audit_record;
mod block_on_run_failure;
mod build_budget;
mod child_timeout;
mod conflict;
mod deferral;
pub(crate) mod definition;
mod delivery;
mod display_steps;
mod drain_cancel;
mod failure_streak;
mod interrupted_review;
mod owner;
mod projection;
pub mod pull_drain_detail;
mod query;
mod queued_cancel;
mod reconcile;
mod recorded;
mod rescue_candidate;
mod root_cause;
mod standing_drain;
mod state_write;
mod step_recovery;
mod types;
mod window_extension;
pub(crate) mod worker_exit;
mod worker_limit;
pub(crate) mod worker_scope;

#[cfg(feature = "test-support")]
pub use root_cause::with_run_root_cause_write_hook;

#[cfg(unix)]
pub(crate) use actions::{CANCELLATION_WORKER_EXIT_AUDIT, active_cancellation_request};
pub use admissions_stop::{
    DrainAdmissionsStopChange, DrainAdmissionsStopOutcome, DrainAdmissionsStopRequest,
    DrainAdmissionsStopResult, RemainingDrainChild,
};
pub(crate) use child_timeout::{kept_candidate, kept_clause};
pub(crate) use delivery::CodebaseDeliveryScan;
pub use display_steps::{RunDisplayStep, RunDisplaySteps, RunStepSource, run_display_steps};
pub use failure_streak::{JOB_FAILURE_STREAK_WARN, JobFailureStreak, StreakErrorAgreement};
pub(crate) use owner::running_run_has_verified_owner;
pub(crate) use owner::running_run_owner_is_stale;
pub(crate) use owner::{RunOwnerLiveness, run_owner_liveness};
pub use projection::{
    ActivityInvocationEvidence, BOUNDED_RUN_ANSWER_MAX_BYTES, BOUNDED_RUN_STEP_LIMIT,
    JobRunListStates, JobRunProjectionEvidence, JobRunProjectionProfile,
    add_bounded_display_steps_to_json, bound_bounded_agent_invocation_answer,
    display_steps_with_agent_execution_to_json, job_run_task_ids, job_run_to_json,
    job_run_to_json_with_activity_provenance, project_job_run, run_error_step,
    run_execution_progress_to_json, trim_full_show_agent_invocation_answer,
};
pub(crate) use query::job_run_query;
pub use recorded::{JobRunHolder, RecordedJobRun};
pub use root_cause::{
    RunFailureCause, RunFailureContext, RunFailureContextProfile, RunFailureContextWarning,
    RunFailureEvidence, RunFailureRead, RunIncident, fold_run_incidents, run_upgrade_paused,
};
pub(crate) use standing_drain::{DrainAdmissionWindow, drain_intent_json};
pub use types::{
    JobRunCancelOutcome, JobRunCancelResult, JobRunCancelResultProfile, JobRunListParams,
    JobRunOrder, UnstoppedChild, UnstoppedLeaf,
};
pub use window_extension::{
    DrainWindowExtensionChange, DrainWindowExtensionOutcome, DrainWindowExtensionRequest,
};
pub(crate) use window_extension::{drain_deadline, pull_window_closed};
pub use worker_limit::{
    DrainWorkerLimitChange, DrainWorkerLimitChangeProfile, DrainWorkerLimitOutcome,
    DrainWorkerLimitRequest,
};

#[cfg(test)]
mod tests;

/// A claimed worker conclusively exited without a recorded cancellation.
/// The reconciler cannot reap its exit signal once the process is gone; it
/// names the exit the worker's supervisor recorded, if any [ORB-17179].
pub(crate) const WORKER_TERMINATED_ERROR_CODE: &str = "worker_terminated";
