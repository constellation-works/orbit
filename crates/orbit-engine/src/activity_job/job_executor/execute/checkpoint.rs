use orbit_types::workflow::activity_job::ScriptOutputSet;
use std::collections::BTreeMap;

use crate::activity_job::job_executor::*;

/// The script output sets behind the entries a completed top-level step
/// exposed (its own id and its compound entries), for its checkpoint.
pub(super) fn exposed_output_sets(
    ctx: &ExecCtx<'_, impl ?Sized>,
    step_id: &str,
    compound_outputs: &BTreeMap<String, Value>,
) -> BTreeMap<String, ScriptOutputSet> {
    let pipeline = ctx.pipeline_snapshot();
    std::iter::once(step_id)
        .chain(compound_outputs.keys().map(String::as_str))
        .filter_map(|key| {
            let set = step_output_set(pipeline.get(key)?)?;
            Some((key.to_string(), set))
        })
        .collect()
}

pub(super) fn step_is_compound(step: &JobV2Step) -> bool {
    matches!(
        step.body,
        JobV2StepBody::Parallel { .. } | JobV2StepBody::FanOut { .. } | JobV2StepBody::Loop { .. }
    )
}

/// The `collect` alias a fan-out step records next to its own id.
pub(super) fn fan_in_alias(step: &JobV2Step) -> Option<&str> {
    match &step.body {
        JobV2StepBody::FanOut { fan_in, .. } => fan_in.collect.as_deref(),
        _ => None,
    }
}

/// Pipeline entries a completed compound step wrote besides its own output:
/// every key whose value differs from the pre-step map. The step's own id
/// and a top-level fan-in alias are excluded — the checkpoint output already
/// carries both. A rewrite with an unchanged value is omitted, which resumes
/// identically because the earlier writer's checkpoint restores that value.
///
/// A failed branch tolerated by a successful `any` / `quorum` parallel join
/// keeps whatever it recorded, exactly as the uninterrupted run exposed it:
/// the resumed pipeline mirrors what downstream steps saw, not a filtered
/// view. (Fan-out workers write into their own map and never reach this one.)
pub(super) fn compound_outputs_since(
    ctx: &ExecCtx<'_, impl ?Sized>,
    step: &JobV2Step,
    before: &PipelineSteps,
) -> BTreeMap<String, Value> {
    let alias = fan_in_alias(step);
    ctx.pipeline_snapshot()
        .iter()
        .filter(|(key, _)| key.as_str() != step.id && Some(key.as_str()) != alias)
        .filter(|(key, value)| before.get(key.as_str()) != Some(*value))
        .map(|(key, value)| (key.clone(), unwrap_step_output(value)))
        .collect()
}

/// [ORB-13907] Drop what the steps from `index` on recorded, before a
/// final-recovery `resume` reruns them: their own outputs, fan-in aliases,
/// and nested entries. A rerun step whose `when:` is now false must not leave
/// the previous pass's output visible to later templates.
pub(super) fn forget_step_outputs_from(ctx: &ExecCtx<'_, impl ?Sized>, job: &JobV2, index: usize) {
    let mut keys = Vec::new();
    for step in &job.steps[index..] {
        collect_step_keys(step, &mut keys);
    }
    let mut steps = ctx.pipeline.lock().unwrap_or_else(PoisonError::into_inner);
    let steps = Arc::make_mut(&mut steps);
    for key in keys {
        steps.remove(key);
    }
}

pub(in crate::activity_job::job_executor) fn collect_step_keys<'a>(
    step: &'a JobV2Step,
    keys: &mut Vec<&'a str>,
) {
    keys.push(&step.id);
    match &step.body {
        JobV2StepBody::Parallel { parallel } => {
            for branch in &parallel.branches {
                collect_step_keys(branch, keys);
            }
        }
        JobV2StepBody::FanOut { fan_out, fan_in } => {
            keys.extend(fan_in.collect.as_deref());
            keys.extend(fan_in.errors.as_deref());
            collect_step_keys(&fan_out.worker, keys);
        }
        JobV2StepBody::Loop { loop_ } => {
            for nested in &loop_.steps {
                collect_step_keys(nested, keys);
            }
        }
        JobV2StepBody::Target(_) | JobV2StepBody::TargetRef(_) => {}
    }
}

/// [`checkpoint_completed_step`] for a top-level step its `when:` skipped.
pub(super) fn checkpoint_skipped_step(
    ctx: &ExecCtx<'_, impl Recovery + ?Sized>,
    step_index: u32,
    step_id: &str,
) {
    if let Err(error) = ctx
        .host
        .checkpoint_skipped_step(&ctx.run_id, step_index, step_id)
    {
        tracing::warn!(
            target: "orbit.engine.job_executor",
            run_id = %ctx.run_id,
            step_id,
            step_index,
            error = %error,
            "skipped step checkpoint persistence failed; run continues without a durable checkpoint",
        );
    }
}

/// [ORB-10002] Persist a checkpoint for a completed top-level step through
/// the host. The payload is what this step exposed — its output plus any
/// compound entries; the host accumulates by step, so persisted bytes per
/// checkpoint stay O(step output). Non-fatal: a checkpoint write failure
/// degrades resumability but must never fail an otherwise-successful run.
pub(super) fn checkpoint_completed_step(
    ctx: &ExecCtx<'_, impl Recovery + ?Sized>,
    step_index: u32,
    step_id: &str,
    output: &Value,
    compound_outputs: &BTreeMap<String, Value>,
    script_outputs: &BTreeMap<String, ScriptOutputSet>,
) {
    if let Err(error) = ctx.host.checkpoint_step(
        &ctx.run_id,
        step_index,
        step_id,
        output,
        compound_outputs,
        script_outputs,
    ) {
        tracing::warn!(
            target: "orbit.engine.job_executor",
            run_id = %ctx.run_id,
            step_id,
            step_index,
            error = %error,
            "step checkpoint persistence failed; run continues without a durable checkpoint",
        );
    }
}
