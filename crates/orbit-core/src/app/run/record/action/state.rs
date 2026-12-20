use super::*;
use crate::app::run::record::state_write::update_or_create_run_state;

pub fn read_run_state(
    rt: &Stored,
    run_id: &str,
) -> Result<Option<orbit_types::workflow::PipelineState>, OrbitError> {
    rt.stores().jobs().read_run_state(run_id)
}

/// The run's serialized pipeline state, unparsed, for a reader that
/// needs only a projection of it (pilot attribution reads a crew draw
/// and two fields per applied task from thousands of runs per scan).
pub(crate) fn read_run_state_json(rt: &Stored, run_id: &str) -> Result<Option<String>, OrbitError> {
    rt.stores().jobs().read_run_state_json(run_id)
}

/// [`read_run_state_json`] for many runs in one store call.
pub(crate) fn read_run_state_jsons(
    rt: &Stored,
    run_ids: &[String],
) -> Result<HashMap<String, Option<String>>, OrbitError> {
    rt.stores().jobs().read_run_state_jsons(run_ids)
}

/// Pipeline state for a list page in one store round-trip, not one per run.
pub fn read_run_states(
    rt: &Stored,
    run_ids: &[String],
) -> Result<HashMap<String, Option<orbit_types::workflow::PipelineState>>, OrbitError> {
    rt.stores().jobs().read_run_states(run_ids)
}

/// Pipeline state for a triage scan: one store call, and unreadable JSON
/// fails the scan the way [`read_run_state`] does.
///
/// [`read_run_states`] turns a bad checkpoint into an absent state so
/// a list page still renders. Using that here would bind the run from its
/// submitted input instead of failing the scan.
pub fn read_run_states_exact(
    rt: &Stored,
    run_ids: &[String],
) -> Result<HashMap<String, Option<orbit_types::workflow::PipelineState>>, OrbitError> {
    let _read = tracing::debug_span!(
        target: "orbit.core.job_run_state",
        "read_job_run_states_exact",
        run_count = run_ids.len() as u64,
    )
    .entered();
    rt.stores().jobs().read_run_states_exact(run_ids)
}

/// Persist a complete run-state snapshot. Changes that must survive another
/// writer use the store's transactional `update_run_state` instead.
pub fn write_run_state(rt: &Stored, run_id: &str, state: &PipelineState) -> Result<(), OrbitError> {
    #[cfg(test)]
    run_run_state_write_hook();
    rt.stores().jobs().write_run_state(run_id, state)
}

/// Cancelling a run preserves its child lineage. `clear_waiting_reasons`
/// deliberately does not touch `child_dispatches`: dependency and lock
/// waits are momentary and meaningless once terminal, but the child a
/// parent dispatched outlives the parent's own record of waiting for it.
pub(in crate::app::run::record) fn mark_cancelled_pipeline_state(
    rt: &Stored,
    run: &JobRun,
) -> Result<(), OrbitError> {
    let creation = if run.input.is_some() {
        RunStateCreation::CreateIfMissing
    } else {
        RunStateCreation::PreserveMissing
    };
    update_or_create_run_state(
        rt,
        &run.run_id,
        &run.job_id,
        run.input.as_ref(),
        creation,
        &mut |_, state| {
            if let Some(object) = state.pipeline.as_object_mut() {
                object.insert(
                    "status".to_string(),
                    Value::String(JobRunState::Cancelled.to_string()),
                );
                object.insert(
                    "state".to_string(),
                    Value::String(JobRunState::Cancelled.to_string()),
                );
                object.insert("cancelled".to_string(), Value::Bool(true));
            }
            state.clear_waiting_reasons();
            state.updated_at = Utc::now();
            Ok(())
        },
    )?;
    Ok(())
}
