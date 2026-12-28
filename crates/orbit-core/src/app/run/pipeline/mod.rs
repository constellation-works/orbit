mod admission;
mod claude_credential;
mod exec;
mod execution;
mod notices;
mod parked;
mod pipeline_action;
mod script_step;
mod submit;
mod wait;
mod worker;

use chrono::Utc;
use orbit_common::fs::io::atomic_write_text;
use orbit_common::security::release::sha256_hex;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_engine::activity_job::load_job_asset;
use orbit_store::contract::{
    ChildJobRunAdmissionOutcome, ChildJobRunAdmissionParams, KeyedJobRunAdmission,
    KeyedJobRunParams, TaskReservationReleaseReason,
};
use orbit_types::record::OrbitEvent;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::activity_job::{
    TRUSTED_HOST_ADMISSION_KEY, run_input_declares_trusted_host,
};
use orbit_types::workflow::{
    JobRun, JobRunStartOutcome, JobRunState, JobRunTrigger, JobScheduleState,
};
use orbit_types::workflow::{JobV2, run_input_declares_review_reconciliation};
use orbit_types::workspace::WorkspacePaths;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::ffi::{OsStr, OsString};
use std::fs::File;
#[cfg(not(unix))]
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use crate::app::run::CANCELLATION_WORKER_EXIT_AUDIT;
use crate::app::run::ResumePlan;
use crate::app::run::log_best_effort;

#[cfg(test)]
pub(crate) use admission::record_run_trigger;
pub(crate) use admission::{
    pipeline_run_blocker, submit_keyed_pipeline_run, submit_persisted_pipeline_run,
    write_run_definition_snapshot,
};
pub(crate) use claude_credential::{
    claude_crews_without_recorded_credential, configured_crew_env_sources,
    drain_crews_runnable_here, unset_crew_env,
};
pub use exec::V2JobRunResult;
pub(crate) use exec::{V2RunFinalizationOptions, finalize_v2_pipeline_run, seed_v2_pipeline_run};
#[cfg(test)]
pub(in crate::app::run) use exec::{audit_terminal_outcome, record_delivered_worktree_cleanup};
pub use exec::{replay_job_run_with_claim, submit_replay_run};
pub(crate) use execution::{AdmittedInvocation, ExecutionPort};
pub use notices::submission_notices;
pub use notices::{SubmissionKind, SubmissionNotices};
pub(crate) use parked::wake_parked_job_runs;
pub(crate) use pipeline_action::{
    context_conflict_check, gate_admission_stop, gate_starvation_step, pipeline_success_guard,
    record_pipeline_results_audit, reserve_locks, resolve_delivery_job, validate_bundles,
    wait_success_status,
};
pub use script_step::ScriptGrantOverview;
pub(crate) use script_step::{
    apply_script_grant_answer, attach_script_files, check_free_form_act, check_script_act,
    free_form_act_card, free_form_checkout_git, free_form_cwd_in_own_checkout, load_script_act,
    prepare_free_form_act, prepare_script_act, raise_script_grant_request, record_script_act,
    run_script_line, run_script_step, script_act_card, script_sandbox_report,
    verify_script_output_set,
};
#[cfg(test)]
pub(in crate::app::run) use script_step::{
    ceiling_write_roots_or_message, council_masked_trees, keep_declared_outputs, script_env,
    script_launcher_env_from,
};
pub use script_step::{grant_script_from_dashboard, script_grant_overview};
#[cfg(not(feature = "test-support"))]
pub(crate) use submit::auto_drain_submission_receipt;
pub use submit::{
    AutoDrainRequest, AutoDrainSubmissionProfile, AutoDrainSubmissionReceipt,
    AutoDrainSubmissionSource, ShipModeResolutionProfile, ShipRunRequest, ShipSubmissionProfile,
    ShipSubmissionReceipt,
};
pub(crate) use submit::{ChildPipelineAdmission, ChildSubmission};
pub(crate) use submit::{PipelineSubmission, SubmittedDefinition};
pub(crate) use submit::{
    canonical_allowed_crews, in_flight_ship_run_for_tasks, resolve_ship_mode,
    ship_submission_receipt, submit_automation_pipeline_run, submit_catalog_job_run,
    submit_catalog_job_run_with_priority, submit_child_pipeline_run, submit_job_run_with_binding,
    submit_no_input_catalog_job_run, submit_pipeline_run_with_trigger, submit_shipped_keyed_run,
};
pub use submit::{submit_job_run, submit_pipeline_run, submit_ship_run, submit_workspace_auto_run};
pub use wait::wait_pipeline_runs;
#[cfg(unix)]
pub(crate) use wait::wait_pipeline_runs_through_broker;
#[cfg(test)]
pub(crate) use wait::{PipelineWaitClock, wait_pipeline_runs_readout};
pub use wait::{PipelineWaitEntry, PipelineWaitResult, PipelineWaitStatus};
pub(crate) use wait::{
    normalize_pipeline_wait_poll_interval, normalize_pipeline_wait_timeout,
    pipeline_wait_runs_settled, record_pipeline_wait_started, settle_pipeline_wait,
};
pub(crate) use worker::command::mark_process_as_pipeline_worker_binary;
pub(crate) use worker::command::workspace_auto_run_input;
#[cfg(test)]
pub(crate) use worker::log::configure_pipeline_worker_stdio;
pub(crate) use worker::log::pipeline_worker_log_path;
#[cfg(all(test, unix))]
pub(crate) use worker::log::pipeline_worker_log_test_hook;
pub(crate) use worker::scope::{
    ScriptScopeLauncher, USER_BUS_LOCATOR_ENV_VARS, script_containment_is_strict,
    script_scope_launcher,
};
pub(crate) use worker::supervisor::WorkerLaunchError;
pub use worker::{execute_pipeline_run_worker, read_pipeline_worker_log};
pub(crate) use worker::{
    finalize_pipeline_worker_startup_failure, spawn_claimed_leaf_worker,
    worker_resource_limit_evidence,
};

#[cfg(feature = "test-support")]
pub use exec::{replay_job_run, run_job_v2_from_yaml};
#[cfg(feature = "test-support")]
pub use script_step::open_script_grant_requests;
#[cfg(feature = "test-support")]
pub use submit::auto_drain_submission_receipt;
#[cfg(feature = "test-support")]
pub use wait::{pipeline_worker_observer_completed, pipeline_workers_spawned};
#[cfg(feature = "test-support")]
pub(crate) use worker::command::worker_command_override;
#[cfg(all(feature = "test-support", unix))]
pub use worker::log::pipeline_worker_log_test_hook::with_pipeline_worker_log_open_hook;
#[cfg(feature = "test-support")]
pub use worker::supervisor::worker_reap_hook::{WorkerReapPhase, install_worker_reap_hook};
#[cfg(all(feature = "test-support", target_os = "linux"))]
pub use worker::supervisor::worker_scope_hook::install_worker_scope_hook;

/// [ORB-11998] Run-input field carrying the owning workspace's `.orbit`
/// directory, as set by routine dispatch (`RuntimeDispatch::submit`). The
/// executing worker verifies its own resolved workspace against this value
/// before running any step, so a workspace-routing failure surfaces as a
/// visibly failed run instead of a silent no-op success.
pub(crate) const ROUTINE_DISPATCH_ORBIT_DIR_FIELD: &str = "__routine_dispatch_orbit_dir";

#[derive(Debug, Clone, Serialize)]
pub struct PipelineInvokeResult {
    pub run_id: String,
    pub job_name: String,
    pub submitted_at: String,
    pub queued: bool,
    /// One-based position among runs waiting for a concurrency slot at admission.
    pub queue_position: Option<usize>,
}

impl PipelineInvokeResult {
    /// The submission state surfaces report: `queued` while the run waits for
    /// a concurrency slot, otherwise `submitted`.
    #[must_use]
    pub const fn submission_state(&self) -> &'static str {
        if self.queued { "queued" } else { "submitted" }
    }

    /// Project the accepted submission for a surface's wire contract.
    #[must_use]
    pub const fn receipt(
        &self,
        profile: PipelineSubmissionProfile,
    ) -> PipelineSubmissionReceipt<'_> {
        PipelineSubmissionReceipt {
            invoke: self,
            state: self.submission_state(),
            profile,
            notices: None,
        }
    }
}

/// Wire profiles for a successful pipeline submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineSubmissionProfile {
    /// The native CLI's detached submission fields.
    Cli,
    /// The HTTP catalog submission fields, also used by task triage.
    HttpCatalog,
    /// Ordinary and resident-default tool submissions.
    Tool,
    /// The compact receipt used by replay and the desktop automation envelope.
    Compact,
}

/// A surface projection of an accepted pipeline submission.
#[derive(Debug)]
pub struct PipelineSubmissionReceipt<'a> {
    invoke: &'a PipelineInvokeResult,
    state: &'static str,
    profile: PipelineSubmissionProfile,
    notices: Option<&'a SubmissionNotices>,
}

impl<'a> PipelineSubmissionReceipt<'a> {
    /// Attach submission notices to this receipt.
    #[must_use]
    pub const fn with_notices(mut self, notices: &'a SubmissionNotices) -> Self {
        self.notices = Some(notices);
        self
    }

    /// The submission state as reported at admission.
    #[must_use]
    pub const fn state(&self) -> &'static str {
        self.state
    }

    /// Render the fields for this profile.
    #[must_use]
    pub fn fields(&self) -> Map<String, Value> {
        use PipelineSubmissionProfile::{Cli, Compact, HttpCatalog, Tool};

        let invoke = self.invoke;
        let run_id = json!(invoke.run_id);
        let mut fields = match self.profile {
            Cli | HttpCatalog => {
                let mut fields = Map::from_iter([
                    ("job_id".into(), json!(invoke.job_name)),
                    ("run_id".into(), run_id),
                    ("state".into(), json!(self.state)),
                ]);
                if self.profile == Cli {
                    fields.insert("queued".into(), json!(invoke.queued));
                }
                fields.insert("submitted_at".into(), json!(invoke.submitted_at));
                if self.profile == Cli {
                    fields.insert("waited".into(), json!(false));
                }
                fields
            }
            Tool => Map::from_iter([
                ("run_id".into(), run_id),
                ("job_name".into(), json!(invoke.job_name)),
                ("submitted_at".into(), json!(invoke.submitted_at)),
                ("queued".into(), json!(invoke.queued)),
                ("queue_position".into(), json!(invoke.queue_position)),
            ]),
            Compact => Map::from_iter([
                ("run_id".into(), run_id),
                ("state".into(), json!(self.state)),
            ]),
        };
        if let Some(notices) = self.notices {
            notices.insert_into_map(&mut fields);
        }
        fields
    }
}

/// [ORB-12038] A run's own `<run_id>.worker.log`, read for inspection when no
/// audited CLI-invocation blob exists to explain a terminal outcome. See
/// `read_pipeline_worker_log`.
#[derive(Debug, Clone, Serialize)]
pub struct PipelineWorkerLogSnapshot {
    pub path: PathBuf,
    pub content: Option<String>,
}

/// The refusal for a submission that supplied the reserved trusted-host
/// admission key it is not entitled to write [ORB-11354].
///
/// Shared by every entry point that accepts caller-shaped run input so the
/// refusal reads identically whether it came from `orbit run job`, a direct
/// YAML path, a resume, or a tool call.
pub(crate) fn reserved_reconciliation_key_error(job_name: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "run input for job '{job_name}' set the reserved `{}` field; a review reconciliation \
         run is admitted only by `orbit task reconcile-review submit`",
        orbit_types::workflow::REVIEW_RECONCILIATION_ADMISSION_KEY
    ))
}

pub(crate) fn reserved_trusted_host_key_error(job_name: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "run input for job '{job_name}' set the reserved `{TRUSTED_HOST_ADMISSION_KEY}` field; \
         trusted host invocation has been removed and cannot be requested through job input"
    ))
}
