//! The run application checks the target before handing execution to composition.

use orbit_common::OrbitError;
use orbit_engine::activity_job::JobAsset;
use orbit_engine::{DispatchError, JobOutcome, V2AuditWriter};
use orbit_types::workflow::{JobRunState, JobV2, PipelineState};
use serde_json::Value;
use std::sync::Arc;

use super::ExecutionTarget;

/// Execute one admitted target and preserve the engine's typed result for run finalization.
pub(crate) trait ExecutionPort {
    fn invoke(&self, invocation: AdmittedInvocation<'_>) -> Result<JobOutcome, DispatchError>;
}

/// The resolved inputs consumed together by one invocation.
pub(crate) struct ExecutionRequest<'a> {
    pub(crate) target: &'a str,
    pub(crate) job: &'a JobV2,
    pub(crate) input: Value,
    pub(crate) audit: Arc<V2AuditWriter>,
    pub(crate) snapshot: Option<&'a PipelineState>,
}

/// Only a run workflow that has acquired execution authority can assemble this request.
pub(crate) struct AdmittedInvocation<'a>(ExecutionRequest<'a>);

impl<'a> AdmittedInvocation<'a> {
    pub(in crate::app::run) fn new(
        target: &ExecutionTarget<'a>,
        asset: &'a JobAsset,
        audit: Arc<V2AuditWriter>,
        snapshot: Option<&'a PipelineState>,
    ) -> Result<Self, OrbitError> {
        let run = target.run();
        if run.run_id.trim().is_empty() {
            return Err(OrbitError::JobValidation(
                "execution requires a target run ID".into(),
            ));
        }
        if asset.name.trim().is_empty() || asset.name != run.job_id {
            return Err(OrbitError::JobValidation(format!(
                "job run '{}' requires job '{}' but the definition names '{}'",
                run.run_id, run.job_id, asset.name
            )));
        }
        if audit.run_id() != run.run_id {
            return Err(OrbitError::JobValidation(format!(
                "audit writer for run '{}' cannot record job run '{}'",
                audit.run_id(),
                run.run_id
            )));
        }

        // A copied checkpoint retains the batch owner's IDs inside its input and outputs.
        // Only the enclosing state identifies the execution target, even for a fresh start.
        if let Some(state) = snapshot
            && (state.run_id != run.run_id || state.job_id != run.job_id)
        {
            return Err(OrbitError::JobValidation(format!(
                "checkpoint for run '{}' and job '{}' does not match run '{}' and job '{}'",
                state.run_id, state.job_id, run.run_id, run.job_id
            )));
        }

        // Frozen auto-task bindings and deadlines survive even before the first success.
        let snapshot = snapshot.filter(|state| {
            state.auto_task.is_some()
                || state
                    .step_states
                    .values()
                    .any(|step_state| *step_state == JobRunState::Success)
        });
        Ok(Self(ExecutionRequest {
            target: &run.run_id,
            job: &asset.spec,
            input: target.input().clone(),
            audit,
            snapshot,
        }))
    }

    pub(crate) fn into_request(self) -> ExecutionRequest<'a> {
        self.0
    }
}
