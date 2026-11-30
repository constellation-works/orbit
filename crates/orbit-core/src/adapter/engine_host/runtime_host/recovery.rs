//! Adapter hooks through which the engine's step and final recovery reach the runtime.

use orbit_common::OrbitError;
use serde_json::Value;
use std::collections::BTreeMap;

use super::checkpoints::StepCheckpoint;
use crate::OrbitRuntime;

pub(super) fn source_repair_admission(
    runtime: &OrbitRuntime,
    run_id: &str,
) -> Result<Option<orbit_types::workflow::SourceRepairAdmission>, OrbitError> {
    crate::app::run::get_job_run_backend(runtime, run_id)?
        .and_then(|run| run.input)
        .and_then(|input| input.get(orbit_types::workflow::SOURCE_REPAIR_KEY).cloned())
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| OrbitError::JobValidation(format!("source repair admission unreadable: {e}")))
}

pub(super) fn final_recovery_log_tail(
    runtime: &OrbitRuntime,
    run_id: &str,
) -> Result<Option<String>, OrbitError> {
    Ok(crate::app::run::read_pipeline_worker_log(runtime, run_id)?
        .and_then(|snapshot| snapshot.content))
}

pub(super) fn authorize_step_recovery(
    _runtime: &OrbitRuntime,
    _run_id: &str,
    _step_id: &str,
) -> Result<orbit_engine::StepRecoveryAdmission, OrbitError> {
    Ok(orbit_engine::StepRecoveryAdmission::Allowed)
}

pub(super) fn validate_step_recovery_mutation(
    runtime: &OrbitRuntime,
    run_id: &str,
    step_id: &str,
    task_ids: &[String],
    workspace_path: &std::path::Path,
) -> Result<(), OrbitError> {
    crate::app::run::validate_step_recovery_mutation(
        runtime,
        run_id,
        step_id,
        task_ids,
        workspace_path,
    )
}

pub(super) fn checkpoint_step(
    runtime: &OrbitRuntime,
    checkpoint: &StepCheckpoint<'_>,
) -> Result<(), orbit_engine::DispatchError> {
    super::checkpoints::checkpoint_step(runtime, checkpoint)?;
    // The step is durable, so this is a safe point to yield to an upgrade.
    crate::app::run::yield_run_at_step_boundary(runtime, checkpoint.run_id);
    Ok(())
}

/// Checkpoint a completed step with its output and the compound and script
/// output sets behind it, as the engine hands them over.
pub(super) fn checkpoint_step_outputs(
    runtime: &OrbitRuntime,
    run_id: &str,
    step_index: u32,
    step_id: &str,
    output: &Value,
    compound_outputs: &BTreeMap<String, Value>,
    script_outputs: &BTreeMap<String, orbit_types::workflow::activity_job::ScriptOutputSet>,
) -> Result<(), orbit_engine::DispatchError> {
    checkpoint_step(
        runtime,
        &StepCheckpoint {
            run_id,
            step_index,
            step_id,
            output,
            compound_outputs,
            script_outputs,
            skipped: false,
        },
    )
}

/// Checkpoint a step whose `when:` was false: a null output and the skipped
/// marker, with no compound or script output sets.
pub(super) fn checkpoint_skipped_step(
    runtime: &OrbitRuntime,
    run_id: &str,
    step_index: u32,
    step_id: &str,
) -> Result<(), orbit_engine::DispatchError> {
    checkpoint_step(
        runtime,
        &StepCheckpoint {
            run_id,
            step_index,
            step_id,
            output: &Value::Null,
            compound_outputs: &BTreeMap::new(),
            script_outputs: &BTreeMap::new(),
            skipped: true,
        },
    )
}

pub(super) fn acquire_deferred_footprint(
    runtime: &OrbitRuntime,
    run_id: &str,
    activity_name: &str,
) -> Result<(), orbit_engine::DispatchError> {
    // A footprint still held when the wait ends is held for the same
    // reason on an immediate retry, so the refusal is not retried. The
    // wait-expired refusal keeps its typed variant so the run ends held;
    // every other refusal (including the run-stopped one) stays permanent.
    crate::unit::admission::acquire_deferred_footprint(runtime, run_id, activity_name).map_err(
        |error| match error {
            OrbitError::FootprintUnavailable(message) => {
                orbit_engine::DispatchError::FootprintUnavailable(message)
            }
            other => orbit_engine::DispatchError::CliInvocationPermanent(other.to_string()),
        },
    )
}

pub(super) fn admit_final_recovery(
    runtime: &OrbitRuntime,
    run_id: &str,
    request: &orbit_engine::FinalRecoveryAdmissionRequest,
) -> Result<orbit_engine::FinalRecoveryAdmission, OrbitError> {
    crate::app::run::admit_run_final_recovery(runtime, run_id, request)
}

pub(super) fn completion_policy_digest(
    runtime: &OrbitRuntime,
    run_id: &str,
    task_ids: &[String],
) -> Result<Option<String>, OrbitError> {
    crate::app::run::published_completion_policy(runtime, run_id, task_ids)
}

pub(super) fn completion_observation_admission(
    runtime: &OrbitRuntime,
    run_id: &str,
    task_id: &str,
    step_id: &str,
) -> Result<orbit_engine::CompletionObservationAdmission, OrbitError> {
    crate::app::run::classify_published_completion(runtime, run_id, task_id, step_id, true)
}

pub(super) fn authenticate_completion_tail(
    runtime: &OrbitRuntime,
    run_id: &str,
    task_id: &str,
    step_id: &str,
) -> Result<bool, OrbitError> {
    crate::app::run::authenticate_published_completion(runtime, run_id, task_id, step_id)
}

pub(super) fn apply_final_recovery(
    runtime: &OrbitRuntime,
    run_id: &str,
    application: &orbit_engine::FinalRecoveryApplication,
) -> Result<orbit_engine::FinalRecoveryApplied, OrbitError> {
    crate::app::run::apply_run_final_recovery(runtime, run_id, application)
}

pub(super) fn allocate_step_recovery_decision(
    _runtime: &OrbitRuntime,
    request: &orbit_engine::StepRecoveryDecisionRequest,
) -> Result<Option<orbit_engine::StepRecoveryDecisionSlot>, OrbitError> {
    crate::runtime::recovery_decision::allocate(request).map(Some)
}

pub(super) fn read_step_recovery_decision(
    _runtime: &OrbitRuntime,
    slot: &orbit_engine::StepRecoveryDecisionSlot,
) -> Result<orbit_engine::StepRecoveryDecisionRead, OrbitError> {
    crate::runtime::recovery_decision::read(slot)
}

pub(super) fn owner_published_candidate(
    runtime: &OrbitRuntime,
    task_id: &str,
    source_run_id: Option<&str>,
) -> Result<Option<orbit_types::workflow::SourceRepairBinding>, OrbitError> {
    crate::app::run::owner_published_candidate(runtime, task_id, source_run_id)
}

pub(super) fn owner_publication_binding(
    runtime: &OrbitRuntime,
    run_id: &str,
) -> Result<Option<orbit_types::workflow::SourceRepairBinding>, OrbitError> {
    crate::app::run::owner_publication_binding(runtime, run_id)
}

pub(super) fn validate_source_repair(
    runtime: &OrbitRuntime,
    run_id: &str,
) -> Result<(), OrbitError> {
    crate::app::run::validate_source_repair_admission(runtime, run_id)
}
