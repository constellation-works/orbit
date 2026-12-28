//! Task metadata mirrored to forge labels after any successful PR publication.

use serde_json::{Value, json};
use std::collections::BTreeSet;

use crate::context::HostEnvironment;
use crate::executor::automation::vcs::commit::handoff::HandoffContext;
use crate::executor::automation::vcs::pr::{Publication, publish};

pub(super) fn apply_task_labels<H: HostEnvironment + ?Sized>(
    host: &H,
    context: &HandoffContext,
    output: &mut Value,
) {
    let conventions = &host.run_settings().pr_config.conventions;
    let mut labels = BTreeSet::new();
    for task in &context.tasks {
        labels.extend(
            task.tags
                .iter()
                .filter(|tag| conventions.task_tag_labels.contains(tag))
                .cloned(),
        );
        if let Some(label) = conventions
            .task_type_labels
            .get(&task.task_type.to_string())
        {
            labels.insert(label.clone());
        }
    }
    if labels.is_empty() {
        return;
    }
    output["task_labels"] = match publish(
        host,
        Publication::AddLabels(json!({
            "pr": output["pr_number"],
            "workspace_path": context.workspace_path,
            "labels": labels,
        })),
    ) {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(%error, "pr_open could not apply task-derived labels");
            json!({
                "applied": [],
                "failed": labels.into_iter().map(|label| json!({
                    "label": label, "reason": error.to_string(),
                })).collect::<Vec<_>>(),
            })
        }
    };
}
