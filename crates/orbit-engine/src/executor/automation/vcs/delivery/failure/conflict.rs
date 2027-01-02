use orbit_common::OrbitError;
use serde_json::Value;

use super::PipelineFailure;
use crate::executor::automation::input::input_string_field;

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

/// Keep the NUL-separated reader's paths inside a single Markdown list item.
/// Mark control characters and backticks with U+FFFD [ORB-38173].
fn render_conflict_path(path: &str) -> String {
    let escaped: String = path
        .chars()
        .map(|character| {
            if character == '`' || character.is_control() {
                '\u{FFFD}'
            } else {
                character
            }
        })
        .collect();
    format!("- `{escaped}`")
}

/// The `[BLOCKED]` pull request's body. The failure message can repeat task
/// text, so `withhold_message` replaces it with where to read it.
pub(super) fn blocked_pr_body(
    task_id: &str,
    failure: PipelineFailure<'_>,
    original_base_sha: &str,
    target_base_sha: &str,
    conflicting_paths: &[String],
    withhold_message: bool,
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
            .map(|path| render_conflict_path(path))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let message = if withhold_message {
        format!(
            "The failure message is kept off this PR because it can repeat the task's text. \
             Read it with `orbit run show {run_id} --json` on the host that ran it."
        )
    } else {
        // The failure diagnostic can also contain a raw conflict path.
        let longest_backtick_run = error_message
            .split(|character| character != '`')
            .map(str::len)
            .max()
            .unwrap_or_default();
        let fence = "`".repeat((longest_backtick_run + 1).max(3));
        format!("{fence}text\n{error_message}\n{fence}")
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
         ## Failure\n\n{message}"
    )
}
