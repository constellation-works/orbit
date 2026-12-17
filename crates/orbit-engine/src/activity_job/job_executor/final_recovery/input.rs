use orbit_types::workflow::{
    FINAL_RECOVERY_CREWS_KEY, FinalRecoveryDecision, PR_CANDIDATE_WORKFLOW_FAILURE_MARKER,
};

use super::types;
use crate::activity_job::job_executor::*;

/// Keys whose value names the provider, crew or model a step ran on.
const MODEL_IDENTITY_KEYS: [&str; 13] = [
    "model",
    "models",
    "provider",
    "crew",
    "crew_name",
    "crew_account",
    "crew_draw",
    "crew_draws",
    "argv_redacted",
    "agent_execution_id",
    "effort",
    "reasoning_effort",
    "auto_effort",
];

/// What stands in for a withheld crew or model name inside evidence text.
const WITHHELD_MODEL: &str = "[implementer model withheld]";

/// Packet fields that carry the failed run's own evidence. The ids, paths and
/// step lists Orbit set itself are never rewritten.
const EVIDENCE_KEYS: [&str; 6] = [
    "error_message",
    "failed_step_input",
    "log_tail",
    "required_check_failures",
    "step_outputs",
    "step_recovery_attempts",
];

pub(super) enum FinalRecoveryInput {
    Ready(Value),
    Wait(String),
    BaseRed(String),
}

/// The one task this run carries, from `task_id` or a one-element `task_ids`.
pub(super) fn single_task_id(input: &Value) -> Option<String> {
    let non_empty = |value: &Value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
    };
    match input.get("task_ids").and_then(Value::as_array) {
        Some(ids) if ids.len() == 1 => non_empty(&ids[0]),
        Some(ids) if !ids.is_empty() => None,
        _ => input.get("task_id").and_then(non_empty),
    }
}

/// The worktree the earliest completed step before the failure reported:
/// the first output carrying a non-empty `workspace_path`.
pub(super) fn run_worktree(
    job: &JobV2,
    ctx: &ExecCtx<'_>,
    step_index: usize,
) -> Option<types::RunWorktree> {
    let pipeline = ctx.pipeline_snapshot();
    let text = |output: &Value, key: &str| {
        output
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    job.steps[..step_index].iter().find_map(|step| {
        let output = pipeline.get(&step.id)?.get("output")?;
        Some(types::RunWorktree {
            workspace_path: text(output, "workspace_path")?,
            base_ref: text(output, "base_ref"),
            base_sha: text(output, "base_sha"),
        })
    })
}

pub(super) fn final_recovery_input(
    job: &JobV2,
    ctx: &ExecCtx<'_>,
    step_index: usize,
    task_id: &str,
    worktree: &types::RunWorktree,
    error_message: &str,
) -> Result<FinalRecoveryInput, String> {
    let step = &job.steps[step_index];
    let candidate_workflow_failure = error_message.contains(PR_CANDIDATE_WORKFLOW_FAILURE_MARKER);
    let mut input = serde_json::json!({
        "task_id": task_id,
        "run_id": ctx.run_id,
        "workspace_path": worktree.workspace_path,
        "repo_root": worktree.workspace_path,
        "failed_step_id": step.id,
        "activity_name": step_activity_name(step),
        "error_message": bounded_recovery_text(
            "error_message",
            &ctx.run_id,
            error_message,
            MAX_RECOVERY_ERROR_MESSAGE_BYTES,
        ),
        "step_outputs": bounded_recovery_input(&ctx.run_id, ctx.pipeline_value()),
        "step_ids": job.steps.iter().map(|step| step.id.clone()).collect::<Vec<_>>(),
        "allowed_resume_step_ids": job.steps[1..=step_index]
            .iter().map(|step| step.id.clone()).collect::<Vec<_>>(),
        "crew_config_key": FINAL_RECOVERY_CREWS_KEY,
        // The run is live here: it resumes through `resume`, never through a
        // second resume of itself.
        "decisions": FinalRecoveryDecision::KINDS
            .iter()
            .filter(|kind| **kind != "resume_run" && !(candidate_workflow_failure && **kind == "rerun_ci"))
            .collect::<Vec<_>>(),
    });
    if candidate_workflow_failure {
        input["workflow_run_failure"] = serde_json::json!({"classification":"candidate_owned","evidence":input["error_message"]});
    }
    recovery::evidence::inject_final_recovery_evidence(ctx, &mut input)?;
    if let JobV2StepBody::Target(target) = &step.body {
        let completion = matches!(&target.spec, ActivityV2Spec::Deterministic(spec)
            if spec.action == "pr_complete");
        let rendered = render_input(
            target.default_input.as_ref(),
            &ctx.input,
            &ctx.template_ctx(),
            target.input_schema_json.as_ref(),
        );
        if completion {
            let rendered = rendered.as_ref().map_err(|error| {
                format!("completion recovery input cannot be rendered: {error}")
            })?;
            if rendered.get("no_diff_expected").and_then(Value::as_bool) != Some(true) {
                let checks = crate::executor::automation::vcs::completion_recovery_checks(
                    ctx.host,
                    std::path::Path::new(&worktree.workspace_path),
                    rendered,
                    task_id,
                )?;
                let checks = match checks {
                    crate::executor::automation::vcs::CompletionRecoveryChecks::Ready(checks) => {
                        checks
                    }
                    crate::executor::automation::vcs::CompletionRecoveryChecks::BaseRed(reason) => {
                        return Ok(FinalRecoveryInput::BaseRed(reason));
                    }
                    crate::executor::automation::vcs::CompletionRecoveryChecks::Wait(reason) => {
                        return Ok(FinalRecoveryInput::Wait(reason));
                    }
                };
                if checks.to_string().len() > MAX_RECOVERY_ERROR_MESSAGE_BYTES {
                    return Err("completion recovery check evidence exceeds its input budget; refusing an incomplete diagnosis".into());
                }
                input["required_check_failures"] = checks;
            }
        }
        if let Ok(rendered) = rendered {
            input["failed_step_input"] = bounded_recovery_input(&ctx.run_id, rendered);
        }
    }
    for (key, value) in [
        ("base_ref", &worktree.base_ref),
        ("base_sha", &worktree.base_sha),
    ] {
        if let Some(value) = value {
            input[key] = Value::String(value.clone());
        }
    }
    withhold_implementer_model(&mut input, &ctx.input);
    Ok(FinalRecoveryInput::Ready(input))
}

/// Leave the implementer's crew and model out of the recovery packet, so the
/// recovery agent attributes fault from the evidence alone [model ranking
/// §5.2]: drop every [`MODEL_IDENTITY_KEYS`] field from the step evidence and
/// mask the crew and model names those fields and the run input named
/// wherever else they appear, such as the log tail.
fn withhold_implementer_model(input: &mut Value, run_input: &Value) {
    let mut names = std::collections::BTreeSet::new();
    for key in ["crew", "model"] {
        collect_model_names(run_input.get(key), &mut names);
    }
    let Value::Object(packet) = input else {
        return;
    };
    let mut evidence = packet
        .iter_mut()
        .filter(|(key, _)| EVIDENCE_KEYS.contains(&key.as_str()))
        .map(|(_, value)| value)
        .collect::<Vec<_>>();
    for value in &mut evidence {
        strip_model_identity(value, &mut names);
    }
    // Short names would mask ordinary words; a provider name is only dropped
    // with its key, since it also spells paths such as `.claude/`.
    let mut names = names
        .into_iter()
        .filter(|name| name.chars().count() >= 4)
        .collect::<Vec<_>>();
    // Longest first, so `opus@high` is masked before a shorter `opus` would
    // leave `@high` behind.
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    if !names.is_empty() {
        for value in evidence {
            mask_model_names(value, &names);
        }
    }
}

fn collect_model_names(value: Option<&Value>, names: &mut std::collections::BTreeSet<String>) {
    match value {
        Some(Value::String(name)) if !name.trim().is_empty() => {
            names.insert(name.trim().to_string());
        }
        Some(Value::Array(items)) => {
            for item in items {
                collect_model_names(Some(item), names);
            }
        }
        _ => {}
    }
}

fn strip_model_identity(value: &mut Value, names: &mut std::collections::BTreeSet<String>) {
    match value {
        Value::Object(object) => {
            for key in MODEL_IDENTITY_KEYS {
                if let Some(removed) = object.remove(key)
                    && matches!(key, "model" | "models" | "crew" | "crew_name")
                {
                    collect_model_names(Some(&removed), names);
                }
            }
            for nested in object.values_mut() {
                strip_model_identity(nested, names);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_model_identity(item, names);
            }
        }
        _ => {}
    }
}

fn mask_model_names(value: &mut Value, names: &[String]) {
    match value {
        Value::String(text) => {
            for name in names {
                if text.contains(name.as_str()) {
                    *text = text.replace(name.as_str(), WITHHELD_MODEL);
                }
            }
        }
        Value::Object(object) => {
            for nested in object.values_mut() {
                mask_model_names(nested, names);
            }
        }
        Value::Array(items) => {
            for item in items {
                mask_model_names(item, names);
            }
        }
        _ => {}
    }
}

/// A compound failure keeps the nested outputs its resumed phase must repair.
pub(super) fn refused_step_output(ctx: &ExecCtx<'_>, step: &JobV2Step) -> Value {
    let outputs = ctx.pipeline_snapshot();
    if let Some(output) = outputs.get(&step.id) {
        return unwrap_step_output(output);
    }
    let mut keys = Vec::new();
    crate::activity_job::job_executor::execute::collect_step_keys(step, &mut keys);
    let nested = keys
        .into_iter()
        .filter_map(|key| {
            outputs
                .get(key)
                .map(|output| (key.to_string(), unwrap_step_output(output)))
        })
        .collect::<serde_json::Map<_, _>>();
    if nested.is_empty() {
        Value::Null
    } else {
        Value::Object(nested)
    }
}
