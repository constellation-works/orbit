//! Audit identity carried by a private merge request.

use serde_json::{Value, json};

/// The merge input field carrying the run, step and task IDs. An absent
/// identity is serialized as an explicit null in the audit record.
pub const PR_MERGE_ATTRIBUTION_FIELD: &str = "attribution";

pub(in crate::executor::automation::vcs) struct Attribution<'a> {
    run_id: Option<&'a str>,
    step_id: Option<&'a str>,
    task_id: Option<&'a str>,
}

impl<'a> Attribution<'a> {
    pub(in crate::executor::automation::vcs) fn new(
        run_id: Option<&'a str>,
        input: &'a Value,
    ) -> Self {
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
        Self {
            run_id,
            step_id,
            task_id,
        }
    }

    pub(in crate::executor::automation::vcs) fn to_value(&self) -> Value {
        json!({
            "run_id": self.run_id,
            "step_id": self.step_id,
            "task_id": self.task_id,
        })
    }
}
