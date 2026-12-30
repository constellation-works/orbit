//! Private provider mutation for guarded draft recovery.

use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::operations::SLOW_TIMEOUT_MS;
use crate::executor::automation::vcs::operations::input::required_string;
use crate::executor::automation::vcs::operations::process::execute_gh_throttled;

/// Replaces the description through REST. `gh pr edit` first reads the pull
/// request with a GraphQL field GitHub retired, so older `gh` versions fail.
pub(in crate::executor::automation::vcs::operations) fn edit_pr_body(
    process_env: &dyn VcsEnvironment,
    input: &Value,
) -> Result<Value, OrbitError> {
    let pr = required_string(input, "pr")?;
    let workspace = Path::new(required_string(input, "workspace_path")?);
    if pr.is_empty() || !pr.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(OrbitError::InvalidInput(
            "draft recovery requires a PR number".into(),
        ));
    }
    let result = execute_gh_throttled(
        process_env,
        vec![
            "api".into(),
            format!("repos/{{owner}}/{{repo}}/pulls/{pr}"),
            "--method".into(),
            "PATCH".into(),
            "--silent".into(),
            // A raw field: `--field` would read a body starting with `@` from
            // the file it names.
            "--raw-field".into(),
            format!("body={}", required_string(input, "body")?),
        ],
        Some(workspace),
        SLOW_TIMEOUT_MS,
        "PR edit body",
    )?;
    Ok(json!({"stdout": result.stdout, "stderr": result.stderr}))
}
