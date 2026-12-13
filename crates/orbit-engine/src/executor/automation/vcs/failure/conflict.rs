use orbit_common::OrbitError;
use serde_json::Value;
use std::path::Path;

use super::PipelineFailure;
use crate::context::VcsEnvironment;
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::git::git_output;

pub(super) fn pipeline_checkpoint_string(input: &Value, step: &str, field: &str) -> Option<String> {
    input
        .get("pipeline")
        .and_then(|pipeline| pipeline.get(step))
        .and_then(|checkpoint| input_string_field(checkpoint, field))
}

pub(super) fn pipeline_step<'a>(input: &'a Value, step: &str) -> Result<&'a Value, OrbitError> {
    input
        .get("pipeline")
        .and_then(|pipeline| pipeline.get(step))
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "pr_failure_handoff: missing pipeline.{step} checkpoint"
            ))
        })
}

pub(super) fn checkpoint_base_sha(input: &Value, step: &str) -> Option<String> {
    input
        .get("pipeline")
        .and_then(|pipeline| pipeline.get(step))
        .and_then(|checkpoint| checkpoint.get("base_sha"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|sha| !sha.is_empty())
        .map(ToOwned::to_owned)
}

pub(super) fn unmerged_paths(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<Vec<String>, OrbitError> {
    Ok(git_output(
        process_env,
        workspace_path,
        &["diff", "--name-only", "--diff-filter=U"],
    )?
    .lines()
    .map(str::trim)
    .filter(|path| !path.is_empty())
    .map(ToOwned::to_owned)
    .collect())
}

pub(super) fn conflicts_from_error(error: &str) -> Vec<String> {
    let Some((_, paths)) = error.split_once("conflicting paths: ") else {
        return Vec::new();
    };
    paths
        .lines()
        .next()
        .unwrap_or_default()
        .split(", ")
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

pub(super) fn blocked_pr_body(
    task_id: &str,
    failure: PipelineFailure<'_>,
    original_base_sha: &str,
    target_base_sha: &str,
    conflicting_paths: &[String],
) -> String {
    let PipelineFailure {
        run_id,
        failed_step_id,
        error_code,
        error_message,
    } = failure;
    let (heading, summary) = if conflicting_paths.is_empty() {
        (
            "Delivery failure handoff",
            "Orbit preserved and pushed this task's candidate after the shipment pipeline failed. \
             This PR is intentionally blocked; inspect the recorded failure before retrying delivery.",
        )
    } else {
        (
            "Merge conflict handoff",
            "Orbit preserved and pushed this task's candidate after a merge conflict stopped delivery. \
             This PR is intentionally blocked; reconcile the named paths before retrying delivery.",
        )
    };
    let conflicts = if conflicting_paths.is_empty() {
        "- None reported; inspect the failed pipeline step before merging.".to_string()
    } else {
        conflicting_paths
            .iter()
            .map(|path| format!("- `{path}`"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        "## {heading}\n\n{summary}\n\n\
         - Task: `{task_id}`\n\
         - Run: `{run_id}`\n\
         - Failed step: `{failed_step_id}`\n\
         - Error code: `{error_code}`\n\
         - Original base: `{original_base_sha}`\n\
         - Target base: `{target_base_sha}`\n\n\
         ## Conflicting paths\n\n{conflicts}\n\n\
         ## Failure\n\n```text\n{error_message}\n```"
    )
}
