//! Private provider mutation for guarded draft recovery.

use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::operations::SLOW_TIMEOUT_MS;
use crate::executor::automation::vcs::operations::input::required_string;
use crate::executor::automation::vcs::operations::process::execute;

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
    let result = execute(
        process_env,
        "gh",
        vec![
            "pr".into(),
            "edit".into(),
            pr.into(),
            "--body".into(),
            required_string(input, "body")?.into(),
        ],
        Some(workspace),
        SLOW_TIMEOUT_MS,
        "PR edit body",
    )?;
    Ok(json!({"stdout": result.stdout, "stderr": result.stderr}))
}
