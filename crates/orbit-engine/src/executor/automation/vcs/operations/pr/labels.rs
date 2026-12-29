//! Best-effort, idempotent task-derived labels, separate from PR creation.

use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::operations::DEFAULT_TIMEOUT_MS;
use crate::executor::automation::vcs::operations::input::{reject_option_like, required_string};
use crate::executor::automation::vcs::operations::process::execute_with_transient_retry;

pub(in crate::executor::automation::vcs::operations) fn add_labels(
    process_env: &dyn VcsEnvironment,
    input: &Value,
) -> Result<Value, OrbitError> {
    let workspace_path = Path::new(required_string(input, "workspace_path")?);
    let pr = required_string(input, "pr")?;
    if !pr.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(OrbitError::InvalidInput(
            "private automation VCS label operation requires a PR number".to_string(),
        ));
    }
    let values = input
        .get("labels")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            OrbitError::InvalidInput("private automation VCS labels must be an array".to_string())
        })?;
    let mut labels = BTreeSet::new();
    for value in values {
        let label = value
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                OrbitError::InvalidInput(
                    "private automation VCS labels must be non-empty strings".to_string(),
                )
            })?;
        reject_option_like("label", label.trim())?;
        labels.insert(label.to_string());
    }

    let mut ready = Vec::new();
    let mut failed = Vec::new();
    for label in labels {
        let args = vec!["label".into(), "create".into(), label.clone()];
        match execute_with_transient_retry(
            process_env,
            "gh",
            &args,
            Some(workspace_path),
            DEFAULT_TIMEOUT_MS,
            "label create",
        ) {
            Ok(_) => ready.push(label),
            // No --force: an existing label's description and color belong to
            // the repository. A retry after an ambiguous create is safe too.
            Err(error)
                if error
                    .to_string()
                    .to_ascii_lowercase()
                    .contains("already exists") =>
            {
                ready.push(label);
            }
            Err(error) => {
                tracing::warn!(%label, %error, "could not create task-derived PR label");
                failed.push(json!({"label": label, "reason": error.to_string()}));
            }
        }
    }
    let mut applied = Vec::new();
    if !ready.is_empty() {
        // This endpoint adds to the labels the pull request already has. The
        // same edit through `gh pr edit` fails on older `gh` versions, whose
        // GraphQL read names a field GitHub retired.
        let mut args = vec![
            "api".into(),
            format!("repos/{{owner}}/{{repo}}/issues/{pr}/labels"),
            "--method".into(),
            "POST".into(),
            "--silent".into(),
        ];
        for label in &ready {
            args.push("--raw-field".into());
            args.push(format!("labels[]={label}"));
        }
        match execute_with_transient_retry(
            process_env,
            "gh",
            &args,
            Some(workspace_path),
            DEFAULT_TIMEOUT_MS,
            "PR add labels",
        ) {
            Ok(_) => applied = ready,
            Err(error) => {
                tracing::warn!(%pr, %error, "could not apply task-derived PR labels");
                failed.extend(
                    ready
                        .into_iter()
                        .map(|label| json!({"label": label, "reason": error.to_string()})),
                );
            }
        }
    }
    Ok(json!({"applied": applied, "failed": failed}))
}
