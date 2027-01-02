//! Shared low-level GitHub workflow API read and verification primitives.

use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::operations::completion_deadline::Deadline;
use crate::executor::automation::vcs::operations::input::{number, same};

/// Expected binding for a verified GitHub Actions `check-suites/{id}` read.
pub(in crate::executor::automation::vcs::operations) struct CheckSuiteBinding<'a> {
    pub(in crate::executor::automation::vcs::operations) head: &'a str,
    pub(in crate::executor::automation::vcs::operations) repository_id: u64,
    pub(in crate::executor::automation::vcs::operations) label_prefix: &'a str,
}

pub(in crate::executor::automation::vcs::operations) fn unreadable(reason: &str) -> OrbitError {
    OrbitError::workflow_evidence_unavailable(reason)
}

pub(in crate::executor::automation::vcs::operations) fn api(
    process_env: &dyn VcsEnvironment,
    deadline: Deadline,
    workspace: &Path,
    endpoint: &str,
) -> Result<Value, OrbitError> {
    let response = deadline.execute(
        process_env,
        "gh",
        vec!["api".into(), endpoint.into()],
        workspace,
        &format!("workflow prerequisite read {endpoint}"),
    )?;
    serde_json::from_str(&response.stdout).map_err(|_| unreadable("invalid API JSON"))
}

pub(in crate::executor::automation::vcs::operations) fn complete_list<'a>(
    value: &'a Value,
    key: &str,
) -> Result<&'a Vec<Value>, OrbitError> {
    let list = value[key].as_array().ok_or_else(|| unreadable(key))?;
    if value["total_count"].as_u64() != Some(list.len() as u64) || list.len() > 100 {
        return Err(unreadable(&format!("truncated {key}")));
    }
    Ok(list)
}

pub(in crate::executor::automation::vcs::operations) fn encoded(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// Whether any run in `runs` for `workflow_id` supersedes `run_id`, failing
/// closed (`true`) when a same-workflow entry has a missing/non-integer `id`
/// or an `id` greater than `run_id`.
pub(in crate::executor::automation::vcs::operations) fn workflow_run_superseded(
    runs: &[Value],
    workflow_id: u64,
    run_id: u64,
) -> bool {
    runs.iter().any(|run| {
        run["workflow_id"].as_u64() == Some(workflow_id)
            && run["id"].as_u64().is_none_or(|id| id > run_id)
    })
}

/// Read and authenticate `check-suites/{id}` for `run` against `binding`,
/// returning `(suite, app_id)`.
pub(in crate::executor::automation::vcs::operations) fn verified_github_actions_check_suite(
    process_env: &dyn VcsEnvironment,
    deadline: Deadline,
    workspace: &Path,
    run: &Value,
    binding: CheckSuiteBinding<'_>,
) -> Result<(Value, u64), OrbitError> {
    let suite_id = number(run, "check_suite_id", unreadable)?;
    let suite = api(
        process_env,
        deadline,
        workspace,
        &format!("repos/{{owner}}/{{repo}}/check-suites/{suite_id}"),
    )?;
    let label = |suffix: &str| {
        if binding.label_prefix.is_empty() {
            suffix.to_string()
        } else {
            format!("{} {suffix}", binding.label_prefix)
        }
    };
    same(&suite["id"], &json!(suite_id), &label("suite"), unreadable)?;
    same(
        &suite["head_sha"],
        &json!(binding.head),
        &label("suite head"),
        unreadable,
    )?;
    same(
        &suite["repository"]["id"],
        &json!(binding.repository_id),
        &label("suite repository"),
        unreadable,
    )?;
    same(
        &suite["app"]["slug"],
        &json!("github-actions"),
        &label("workflow integration"),
        unreadable,
    )?;
    let app_id = number(&suite["app"], "id", unreadable)?;
    Ok((suite, app_id))
}
