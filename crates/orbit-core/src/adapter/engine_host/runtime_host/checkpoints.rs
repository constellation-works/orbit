use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::{DispatchError, RebaseRecoveryAttemptScope};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::OrbitRuntime;
use crate::runtime::Base;
use crate::runtime::recovery_authority::RecoveryAuthority;

/// One completed top-level step's checkpoint, as the engine hands it over.
#[derive(Clone, Copy)]
pub(super) struct StepCheckpoint<'a> {
    pub(super) run_id: &'a str,
    pub(super) step_index: u32,
    pub(super) step_id: &'a str,
    pub(super) output: &'a Value,
    pub(super) compound_outputs: &'a BTreeMap<String, Value>,
    pub(super) script_outputs:
        &'a BTreeMap<String, orbit_types::workflow::activity_job::ScriptOutputSet>,
    /// The step's `when:` was false: it records a null output and the
    /// `skipped_steps` marker; any other checkpoint clears that marker.
    pub(super) skipped: bool,
}

/// [ORB-10002] Persist a per-step checkpoint into the run's
/// `PipelineState` so an interrupted run can be resumed without
/// re-executing completed steps. The step's output lands in
/// `step_outputs[step_index]` and a compound step's other exposed entries
/// in `compound_outputs[step_index]` and the script output sets behind them
/// in `script_output_sets[step_index]` (what resume seeds from); every entry
/// is also merged into `pipeline` by key (what mid-run readers such as step
/// recovery and `orbit run show` key by). A missing run row (direct
/// `execute_job` callers that never persisted a run) is a silent no-op —
/// there is nothing durable to checkpoint into.
pub(super) fn checkpoint_step(
    runtime: &OrbitRuntime,
    checkpoint: &StepCheckpoint<'_>,
) -> Result<(), DispatchError> {
    let StepCheckpoint {
        run_id,
        step_index,
        step_id,
        output,
        compound_outputs,
        script_outputs,
        skipped,
    } = *checkpoint;
    // [ORB-11253] Read-modify-write in one transaction rather than a
    // separate read and write: an operator run control written into this
    // same state document between the two would otherwise be silently
    // discarded by the checkpoint that follows it.
    runtime
        .stores()
        .jobs()
        .update_run_state(run_id, &mut |run_state, state| {
            if run_state.is_terminal() {
                return Err(crate::app::run::terminal_run_error(run_id, run_state));
            }
            state.record_step(
                step_index,
                orbit_types::workflow::JobRunState::Success,
                Some(output.clone()),
                None,
            );
            state.record_step_skipped(step_index, skipped);
            state.record_compound_outputs(step_index, compound_outputs.clone());
            state.record_script_output_sets(step_index, script_outputs.clone());
            for (key, value) in compound_outputs {
                state.record_pipeline_output(key, value.clone());
            }
            state.record_pipeline_output(step_id, output.clone());
            Ok(())
        })
        .map(|_| ())
        .map_err(|error| {
            DispatchError::JobExecution(format!(
                "persist step checkpoint (run {run_id}, step {step_index} `{step_id}`): {error}"
            ))
        })
}

pub(super) fn checkpoint_failure_activity(
    runtime: &OrbitRuntime,
    run_id: &str,
    activity_name: &str,
    failed_step_id: &str,
    output: &Value,
) -> Result<(), DispatchError> {
    runtime
        .stores()
        .jobs()
        .update_run_state(run_id, &mut |run_state, state| {
            if run_state.is_terminal() {
                return Err(crate::app::run::terminal_run_error(run_id, run_state));
            }
            state.record_failure_activity(
                activity_name.to_string(),
                failed_step_id.to_string(),
                output.clone(),
            );
            Ok(())
        })
        .map(|_| ())
        .map_err(|error| {
            DispatchError::JobExecution(format!(
                "persist terminal failure activity checkpoint (run {run_id}, step \
                 `{failed_step_id}`, activity `{activity_name}`): {error}"
            ))
        })
}

/// Reserve the host-assigned attempt one preparation or conflict recovery
/// will certify. The reservation lives in the host-only authority, so neither the
/// provider nor the shared run store can name or advance it.
pub(super) fn begin_rebase_recovery_attempt(
    runtime: &Base,
    run_id: &str,
    step_id: &str,
    scope: &RebaseRecoveryAttemptScope,
) -> Result<u64, DispatchError> {
    RecoveryAuthority::open(&runtime.global_root())
        .and_then(|authority| authority.begin_attempt(run_id, step_id, scope))
        .map_err(|error| {
            DispatchError::JobExecution(format!(
                "reserve rebase recovery attempt (run {run_id}, step `{step_id}`): {error}"
            ))
        })
}

/// Certify the host's completion first, then persist the advisory copy.
///
/// The certificate lives outside every leaf write grant; the run-state
/// entry that follows it is progress data a leaf can rewrite, and holds only
/// the latest attempt per step. Either half failing leaves the run without
/// usable evidence rather than with unauthenticated evidence, so both orders
/// are fail-closed: a certificate whose copy never landed is inert until the
/// identical payload is issued again, and a reservation that was never
/// certified certifies nothing.
pub(super) fn checkpoint_rebase_recovery(
    runtime: &OrbitRuntime,
    run_id: &str,
    step_id: &str,
    output: &Value,
) -> Result<(), DispatchError> {
    RecoveryAuthority::open(&runtime.global_root())
        .and_then(|authority| authority.issue(run_id, step_id, output))
        .map_err(|error| {
            DispatchError::JobExecution(format!(
                "certify rebase recovery (run {run_id}, step `{step_id}`): {error}"
            ))
        })?;

    runtime
        .stores()
        .jobs()
        .update_run_state(run_id, &mut |run_state, state| {
            if run_state != orbit_types::workflow::JobRunState::Running {
                return Err(orbit_common::OrbitError::Execution(
                    "rebase recovery run is no longer running".to_string(),
                ));
            }
            state
                .rebase_recovery_checkpoints
                .insert(step_id.to_string(), output.clone());
            state.updated_at = Utc::now();
            Ok(())
        })
        .and_then(|updated| {
            if matches!(updated, orbit_types::workflow::RunStateUpdate::Updated) {
                Ok(())
            } else {
                Err(orbit_common::OrbitError::Execution(
                    "rebase recovery has no durable run state".to_string(),
                ))
            }
        })
        .map_err(|error| {
            DispatchError::JobExecution(format!(
                "persist rebase recovery checkpoint (run {run_id}, step `{step_id}`): {error}"
            ))
        })
}

pub(super) fn verify_rebase_recovery(
    runtime: &Base,
    run_id: &str,
    step_id: &str,
    checkpoint: &Value,
) -> Result<bool, OrbitError> {
    RecoveryAuthority::open(&runtime.global_root())?.verify(run_id, step_id, checkpoint)
}

pub(super) fn rebase_recovery_attempts(
    runtime: &Base,
    run_id: &str,
    step_id: &str,
) -> Result<Vec<RebaseRecoveryAttemptScope>, OrbitError> {
    RecoveryAuthority::open(&runtime.global_root())?.attempts(run_id, step_id)
}

pub(super) fn checkpoint_step_diagnostic(
    runtime: &OrbitRuntime,
    run_id: &str,
    step_id: &str,
    output: &Value,
) -> Result<(), DispatchError> {
    runtime
        .stores()
        .jobs()
        .update_run_state(run_id, &mut |run_state, state| {
            if run_state.is_terminal() {
                return Err(crate::app::run::terminal_run_error(run_id, run_state));
            }
            state.record_pipeline_output(step_id, output.clone());
            Ok(())
        })
        .map(|_| ())
        .map_err(|error| {
            DispatchError::JobExecution(format!(
                "persist step diagnostics (run {run_id}, step `{step_id}`): {error}"
            ))
        })
}

pub(super) fn completion_deadline(
    runtime: &OrbitRuntime,
    run_id: &str,
    pull_request: &str,
    proposed: u64,
) -> Result<u64, OrbitError> {
    let mut deadline = proposed;
    runtime
        .stores()
        .jobs()
        .update_run_state(run_id, &mut |run_state, state| {
            if run_state.is_terminal() {
                return Err(crate::app::run::terminal_run_error(run_id, run_state));
            }
            deadline = *state
                .completion_deadlines
                .entry(pull_request.into())
                .or_insert(proposed);
            Ok(())
        })?;
    Ok(deadline)
}
