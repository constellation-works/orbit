//! Audit identity carried by a private merge request.

use serde_json::{Value, json};

use super::PR_MERGE;
use crate::executor::automation::input::required_job_run_id;

/// The merge input field carrying the run, step and task IDs. An absent
/// identity is serialized as an explicit null in the audit record.
pub const PR_MERGE_ATTRIBUTION_FIELD: &str = "attribution";

/// The [`PR_MERGE_ATTRIBUTION_FIELD`] value for a merge requested by the
/// deterministic step whose input is `input`: the dispatcher injects the
/// run as `job_run_id`/`run_id` and the step as `step_id`; the task is the
/// input's `task_id`, else the first of its `task_ids`.
pub(in crate::executor::automation::vcs) fn pr_merge_attribution(input: &Value) -> Value {
    let run_id = required_job_run_id(input, PR_MERGE).ok();
    let step_id = input
        .get("step_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|step| !step.is_empty());
    let task_id = input
        .get("task_id")
        .and_then(Value::as_str)
        .or_else(|| {
            input
                .get("task_ids")
                .and_then(Value::as_array)
                .and_then(|ids| ids.first())
                .and_then(Value::as_str)
        })
        .filter(|id| !id.is_empty());
    json!({
        "run_id": run_id,
        "step_id": step_id,
        "task_id": task_id,
    })
}
