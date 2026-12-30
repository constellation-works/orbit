//! The job-run audit trail's writers: a run's terminal diagnostic step and a
//! pipeline audit event.
//!
//! Both are plain store writes, so the free functions take the backend they
//! write through rather than a runtime. The runtime flows and the pipeline's
//! worker supervisor share these implementations instead of keeping two
//! copies of the row shape. The run owns the audit trail, so `app/run/record` sits
//! below `app/run/pipeline`: the pipeline imports these writers, never the
//! reverse. The runtime-taking functions forward to them for the callers
//! that already hold a runtime (`gc`, `review`, `job/exec`, orphan adoption,
//! upgrade resume, composition and the run controls).
//!
//! The live drain controls (stop admissions, the worker ceiling and the window
//! extension) share one completion audit: each keeps its own event name, and
//! the arguments, the detail merge and the status mapping are one rule.

use chrono::{DateTime, Utc};
use orbit_common::observability::audit_id::audit_execution_id;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_runtime::JobRuns;
use orbit_store::Store;
use orbit_store::contract::{AuditEventInsertParams, JobRunStepParams};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{
    JobRun, JobRunState, JobTargetType, PipelineState, WorkerStartupConfigFailure,
};
use serde_json::{Value, json};
use std::path::Path;

use crate::runtime::Stored;

/// The run reads and step writes the diagnostic writers and the pipeline's
/// worker supervisor make. [`JobRuns`] is the one production implementation;
/// the seam lets a supervisor unit test fault the startup observer's run
/// reads against a real store.
pub(crate) trait SupervisedRuns: Send + Sync {
    fn get_job_run(&self, run_id: &str) -> Result<Option<JobRun>, OrbitError>;
    fn read_run_state(&self, run_id: &str) -> Result<Option<PipelineState>, OrbitError>;
    fn complete_job_run_step(
        &self,
        run_id: &str,
        params: &JobRunStepParams,
        held_cause: Option<orbit_types::workflow::HeldStepCause>,
    ) -> Result<bool, OrbitError>;
    fn record_startup_config_failure(
        &self,
        run: &JobRun,
        failure: &WorkerStartupConfigFailure,
    ) -> Result<(), OrbitError>;
}

impl SupervisedRuns for JobRuns {
    fn get_job_run(&self, run_id: &str) -> Result<Option<JobRun>, OrbitError> {
        JobRuns::get_job_run(self, run_id)
    }

    fn read_run_state(&self, run_id: &str) -> Result<Option<PipelineState>, OrbitError> {
        JobRuns::read_run_state(self, run_id)
    }

    fn complete_job_run_step(
        &self,
        run_id: &str,
        params: &JobRunStepParams,
        held_cause: Option<orbit_types::workflow::HeldStepCause>,
    ) -> Result<bool, OrbitError> {
        JobRuns::complete_job_run_step_with_cause(self, run_id, params, held_cause)
    }

    fn record_startup_config_failure(
        &self,
        run: &JobRun,
        failure: &WorkerStartupConfigFailure,
    ) -> Result<(), OrbitError> {
        let initial = PipelineState::new(
            run.run_id.clone(),
            run.job_id.clone(),
            run.input
                .clone()
                .unwrap_or_else(|| Value::Object(Default::default())),
        );
        let _ = self.update_or_initialize_run_state(&run.run_id, &initial, &mut |state, ps| {
            if state == JobRunState::Pending && ps.startup_config_failure.is_none() {
                ps.startup_config_failure = Some(failure.clone());
            }
            Ok(())
        })?;
        Ok(())
    }
}

/// [`JobRuns`] for the worker finishing its own run: its diagnostic step is
/// recorded only while the run has not ended. Supervisors and reconciliation
/// explain a run after it ended, so they use [`JobRuns`] itself.
pub(in crate::app::run) struct LiveRunSteps<'a>(pub(in crate::app::run) &'a JobRuns);

impl SupervisedRuns for LiveRunSteps<'_> {
    fn get_job_run(&self, run_id: &str) -> Result<Option<JobRun>, OrbitError> {
        self.0.get_job_run(run_id)
    }

    fn read_run_state(&self, run_id: &str) -> Result<Option<PipelineState>, OrbitError> {
        self.0.read_run_state(run_id)
    }

    fn complete_job_run_step(
        &self,
        run_id: &str,
        params: &JobRunStepParams,
        held_cause: Option<orbit_types::workflow::HeldStepCause>,
    ) -> Result<bool, OrbitError> {
        self.0
            .complete_live_job_run_step(run_id, params, held_cause)
    }

    fn record_startup_config_failure(
        &self,
        run: &JobRun,
        failure: &WorkerStartupConfigFailure,
    ) -> Result<(), OrbitError> {
        SupervisedRuns::record_startup_config_failure(self.0, run, failure)
    }
}

/// One pipeline audit row, as its callers describe it.
pub(crate) struct PipelineAuditRow<'a> {
    pub(crate) tool_name: &'a str,
    pub(crate) target_id: Option<&'a str>,
    pub(crate) actor: Option<&'a str>,
    pub(crate) status: AuditEventStatus,
    pub(crate) arguments: Value,
    pub(crate) error_message: Option<String>,
    /// The logical workspace the row belongs to, for a decision about the
    /// workspace rather than one run; `None` for a run's own rows.
    pub(crate) workspace_id: Option<String>,
}

/// [ORB-10002] Record a terminal diagnostic step with an explicit state
/// (`failed` for job errors, `interrupted` for orphan reconciliation).
pub(crate) fn record_pipeline_diagnostic_step(
    rt: &Stored,
    run: &JobRun,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
    error_code: Option<&str>,
    message: &str,
    state: JobRunState,
) -> Result<(), OrbitError> {
    diagnostic_step(
        rt.stores().jobs(),
        run,
        started_at,
        finished_at,
        (error_code, None),
        message,
        state,
    )
}

/// Record one pipeline audit event for a job run.
pub(crate) fn record_pipeline_audit(
    rt: &Stored,
    tool_name: &str,
    target_id: Option<&str>,
    actor: Option<&str>,
    status: AuditEventStatus,
    arguments: Value,
    error_message: Option<String>,
) -> Result<(), OrbitError> {
    pipeline_audit(
        rt.stores().host_store(),
        &rt.base().paths().repo_root,
        PipelineAuditRow {
            tool_name,
            target_id,
            actor,
            status,
            arguments,
            error_message,
            workspace_id: None,
        },
    )
}

/// Record one pipeline audit event about this workspace as a whole,
/// stamped with its logical workspace id so a read can scope to it.
pub(crate) fn record_workspace_pipeline_audit(
    rt: &Stored,
    row: PipelineAuditRow<'_>,
) -> Result<(), OrbitError> {
    let row = PipelineAuditRow {
        workspace_id: Some(rt.base().workspace_id()?),
        ..row
    };
    pipeline_audit(rt.stores().host_store(), &rt.base().paths().repo_root, row)
}

/// Records how one drain control request ended under `event`.
///
/// The arguments are the request id, run id, outcome and completion time,
/// with `detail` merged in after them. A `rejected` outcome is a failure;
/// every other outcome is a success.
pub(super) fn record_drain_control_completion(
    rt: &Stored,
    event: &str,
    run_id: Option<&str>,
    request_id: &str,
    outcome: &str,
    detail: Value,
    error: Option<String>,
) -> Result<(), OrbitError> {
    let mut arguments = json!({
        "request_id": request_id,
        "run_id": run_id,
        "outcome": outcome,
        "completed_at": Utc::now().to_rfc3339(),
    });
    if let (Some(target), Some(detail)) = (arguments.as_object_mut(), detail.as_object()) {
        for (key, value) in detail {
            target.insert(key.clone(), value.clone());
        }
    }
    record_pipeline_audit(
        rt,
        event,
        run_id,
        None,
        if outcome == "rejected" {
            AuditEventStatus::Failure
        } else {
            AuditEventStatus::Success
        },
        arguments,
        error,
    )
}

pub(crate) fn pipeline_audit(
    store: &Store,
    working_directory: &Path,
    row: PipelineAuditRow<'_>,
) -> Result<(), OrbitError> {
    let arguments_json = serde_json::to_string(&row.arguments)
        .map_err(|error| OrbitError::Store(format!("serialize pipeline audit args: {error}")))?;
    let execution_id = audit_execution_id("exec");
    let params = AuditEventInsertParams {
        subcommand: Some("run".to_string()),
        tool_name: Some(row.tool_name.to_string()),
        target_type: Some("job_run".to_string()),
        target_id: row.target_id.map(ToOwned::to_owned),
        role: "admin".to_string(),
        status: row.status,
        exit_code: if row.status == AuditEventStatus::Success {
            0
        } else {
            1
        },
        duration_ms: 0,
        working_directory: working_directory.display().to_string(),
        arguments_json: Some(arguments_json),
        error_message: row.error_message,
        host: row.actor.map(ToOwned::to_owned),
        workspace_id: row.workspace_id,
        job_run_id: row.target_id.map(ToOwned::to_owned),
        ..AuditEventInsertParams::unattributed(execution_id, "tool")
    };
    store.write(|tx| tx.audit_event().insert(&params))
}

/// [ORB-10002] Record a terminal diagnostic step with an explicit state
/// (`failed` for job errors, `interrupted` for orphan reconciliation).
///
/// The first recorded error wins: a run that already carries one keeps it, so
/// a later supervisor observation cannot overwrite the cause the worker
/// itself reported.
pub(crate) fn diagnostic_step(
    runs: &dyn SupervisedRuns,
    run: &JobRun,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
    diagnostic: (Option<&str>, Option<orbit_types::workflow::HeldStepCause>),
    message: &str,
    state: JobRunState,
) -> Result<(), OrbitError> {
    let current = runs
        .get_job_run(&run.run_id)?
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::JobRun, run.run_id.clone()))?;
    let already_has_error = current
        .steps
        .iter()
        .any(|step| step.error_code.is_some() || step.error_message.is_some());
    if already_has_error {
        return Ok(());
    }

    write_diagnostic_step(
        runs,
        &current,
        started_at,
        finished_at,
        diagnostic,
        message,
        state,
    )
}

/// A watchdog cause must remain visible even when an earlier activity failed.
/// Linux scope diagnostics retain their existing first-error policy. Only the
/// macOS watchdog calls it; it compiles on Linux with the watchdog module.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "only the macOS watchdog calls this; Linux compiles it for CodeQL extraction and never starts a watchdog"
    )
)]
pub(crate) fn watchdog_diagnostic_step(
    runs: &dyn SupervisedRuns,
    run: &JobRun,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
    error_code: Option<&str>,
    message: &str,
    state: JobRunState,
) -> Result<(), OrbitError> {
    let current = runs
        .get_job_run(&run.run_id)?
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::JobRun, run.run_id.clone()))?;
    write_diagnostic_step(
        runs,
        &current,
        started_at,
        finished_at,
        (error_code, None),
        message,
        state,
    )
}

fn write_diagnostic_step(
    runs: &dyn SupervisedRuns,
    current: &JobRun,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
    diagnostic: (Option<&str>, Option<orbit_types::workflow::HeldStepCause>),
    message: &str,
    state: JobRunState,
) -> Result<(), OrbitError> {
    let step_index = current
        .steps
        .iter()
        .map(|step| step.step_index)
        .max()
        .map(|index| index.saturating_add(1) as usize)
        .unwrap_or(0);
    let duration_ms = Some(
        finished_at
            .signed_duration_since(started_at)
            .num_milliseconds()
            .max(0) as u64,
    );
    let (error_code, held_cause) = diagnostic;
    let params = JobRunStepParams {
        lock_wait_ms: None,
        step_index,
        target_type: JobTargetType::Job,
        target_id: current.job_id.clone(),
        started_at,
        finished_at,
        duration_ms,
        exit_code: None,
        agent_response_json: None,
        state,
        error_code: error_code.map(str::to_string),
        error_message: Some(message.to_string()),
    };
    let _ = runs.complete_job_run_step(&current.run_id, &params, held_cause)?;
    Ok(())
}
