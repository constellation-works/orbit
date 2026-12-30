use orbit_types::workflow::activity_job::{ScriptOutputSet, script_failure};
use orbit_types::workflow::{JobRunState, PipelineState, SuccessfulCheckpoint};

use super::checkpoint::fan_in_alias;
use crate::activity_job::job_executor::*;

/// [ORB-10002] Seed the executor pipeline map from successful checkpoints so
/// resume-skipped steps' outputs stay visible without exposing failed or
/// timed-out data. A step its `when:` skipped (`skipped_steps`) stays absent,
/// as it was in the source run; an executed step's null output is restored.
///
/// Per completed step, in step order (so a later step's write wins, as it
/// did in the source run): its own output, a top-level fan-in `collect`
/// alias (always the same value as that output, so it is derived rather
/// than stored), then the nested entries in `compound_outputs`. Checkpoints
/// recorded before `compound_outputs` existed restore the first two only.
///
/// The second map holds the script output sets behind `steps.<id>.files`,
/// by pipeline key. A step's recorded sets are restored only for keys that
/// step wrote, and a later step's write of a key drops an earlier set, so a
/// set never outlives the output it belongs to.
pub(super) fn seed_pipeline_from_resume(
    job: &JobV2,
    resume: Option<&PipelineState>,
) -> (HashMap<String, Value>, HashMap<String, ScriptOutputSet>) {
    let Some(state) = resume else {
        return (HashMap::new(), HashMap::new());
    };

    let mut seeded = HashMap::new();
    let mut sets: HashMap<String, ScriptOutputSet> = HashMap::new();
    for (index, step) in job.steps.iter().enumerate() {
        let step_index = index as u32;
        if state.step_states.get(&step_index) != Some(&JobRunState::Success) {
            continue;
        }
        // A step its `when:` skipped exposed nothing; its null checkpoint
        // output is not one to restore.
        if state.skipped_steps.contains(&step_index) {
            continue;
        }
        let Some(output) = state.step_outputs.get(&step_index) else {
            continue;
        };
        insert_checkpointed_step_outputs(step, step_index, output, state, &mut seeded, &mut sets);
    }
    (seeded, sets)
}

/// Reconstruct the `steps.*` template map visible immediately before top-level
/// `step_index`, rejecting any checkpoint whose step output and pipeline entry
/// disagree.
pub(in crate::activity_job::job_executor) fn seed_pipeline_before_step(
    job: &JobV2,
    state: &PipelineState,
    step_index: usize,
) -> Result<PipelineSteps, DispatchError> {
    let Some(prior_steps) = job.steps.get(..step_index) else {
        return Err(DispatchError::JobExecution(format!(
            "step index {step_index} is out of bounds for job with {} steps",
            job.steps.len()
        )));
    };

    let mut seeded = HashMap::new();
    let mut sets: HashMap<String, ScriptOutputSet> = HashMap::new();
    for (index, step) in prior_steps.iter().enumerate() {
        let Ok(prior_index) = u32::try_from(index) else {
            continue;
        };
        if state.skipped_steps.contains(&prior_index) {
            continue;
        }
        match state.successful_checkpoint(prior_index, &step.id) {
            SuccessfulCheckpoint::Recorded(output) => {
                insert_checkpointed_step_outputs(
                    step,
                    prior_index,
                    output,
                    state,
                    &mut seeded,
                    &mut sets,
                );
            }
            SuccessfulCheckpoint::Inconsistent => {
                return Err(DispatchError::JobExecution(format!(
                    "step checkpoint '{}' (index {prior_index}) is inconsistent between step \
                     output and pipeline state",
                    step.id
                )));
            }
            SuccessfulCheckpoint::Absent => {}
        }
    }
    Ok(pipeline_steps_from_raw(seeded, sets))
}

fn insert_checkpointed_step_outputs(
    step: &JobV2Step,
    step_index: u32,
    output: &Value,
    state: &PipelineState,
    seeded: &mut HashMap<String, Value>,
    sets: &mut HashMap<String, ScriptOutputSet>,
) {
    // A guarded fan-out checkpoints null when skipped. It did not
    // publish its collect alias; restoring that null can overwrite a
    // sibling's real collection (notably the empty verification path).
    let mut written: Vec<&str> = Vec::new();
    if let Some(alias) = fan_in_alias(step)
        && output.is_array()
    {
        seeded.insert(alias.to_string(), output.clone());
        written.push(alias);
    }
    seeded.insert(step.id.clone(), output.clone());
    written.push(&step.id);
    if let Some(nested) = state.compound_outputs.get(&step_index) {
        seeded.extend(
            nested
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        written.extend(nested.keys().map(String::as_str));
    }
    let recorded = state.script_output_sets.get(&step_index);
    for key in written {
        match recorded.and_then(|recorded| recorded.get(key)) {
            Some(set) => sets.insert(key.to_string(), set.clone()),
            None => sets.remove(key),
        };
    }
}

/// Refuse a resume whose recorded output sets are not the ones their
/// producer stored: a descriptor is a claim, honoured only while it names
/// the pipeline key it backs, came from this run or a run it resumes, and
/// the host's producer record and the stored bytes still match it. A
/// missing, edited, forged or foreign set stops the run (or the restored
/// branch) before any step uses it, rather than handing a later step
/// references to files that are gone or different. Restoring the set is
/// never replaced by re-running its producer, which would hide the loss.
pub(in crate::activity_job::job_executor) fn verify_resumed_output_sets<'a>(
    host: &(impl Dispatch + ?Sized),
    run_id: &str,
    sets: impl IntoIterator<Item = (&'a String, &'a ScriptOutputSet)>,
) -> Result<(), DispatchError> {
    let mut sets: Vec<(&String, &ScriptOutputSet)> = sets.into_iter().collect();
    sets.sort_by_key(|(key, _)| *key);
    for (key, set) in sets {
        let refused = |reason: String| DispatchError::ScriptOutputFiles {
            code: script_failure::OUTPUTS_UNAVAILABLE,
            step_id: key.clone(),
            message: format!(
                "resume refused: the checkpointed output set {} {reason}",
                set.set_id
            ),
        };
        if set.step_id != *key {
            return Err(refused(format!(
                "was produced by step `{}`, not this step",
                set.step_id
            )));
        }
        if !set.identity_matches() {
            return Err(refused("does not match its own identity".to_string()));
        }
        host.verify_script_output_set(run_id, set)
            .map_err(refused)?;
    }
    Ok(())
}

/// Carry only conflict diagnostics for incomplete steps, without turning
/// their persisted output into a usable success checkpoint.
///
/// This is the seed. A conflict observed later replaces that step's entry
/// through `record_conflict_diagnostics`; final recovery does not.
pub(super) fn seed_diagnostics_from_resume(
    job: &JobV2,
    resume: Option<&PipelineState>,
) -> HashMap<String, Value> {
    let Some(state) = resume else {
        return HashMap::new();
    };
    job.steps
        .iter()
        .enumerate()
        .filter(|(index, _)| state.step_states.get(&(*index as u32)) != Some(&JobRunState::Success))
        .filter_map(|(_, step)| {
            let output = state.pipeline_step_output(&step.id)?;
            let diagnostics: serde_json::Map<String, Value> = CONFLICT_DIAGNOSTIC_KEYS
                .into_iter()
                .filter_map(|key| {
                    output
                        .get(key)
                        .map(|value| (key.to_string(), value.clone()))
                })
                .collect();
            (!diagnostics.is_empty()).then(|| (step.id.clone(), Value::Object(diagnostics)))
        })
        .collect()
}

/// [ORB-10002] True when the resume snapshot records this top-level step as
/// completed successfully; such steps are skipped instead of re-executed.
pub(super) fn step_completed_in_resume(resume: Option<&PipelineState>, step_index: u32) -> bool {
    resume.is_some_and(|state| state.step_states.get(&step_index) == Some(&JobRunState::Success))
}
