//! Single-read latest check runs for one commit, used while waiting for
//! pending required checks on a pull request head or base tip.
//!
//! Uses `GET repos/{owner}/{repo}/commits/{commit}/check-runs?filter=latest&per_page=100`
//! instead of `actions/runs` + `/jobs` listings, paginating only when
//! `total_count` exceeds the returned page. Every check run keeps its provider
//! `head_sha` so `pr::check_run` rejects stale or mismatched answers.

use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::operations::DEFAULT_TIMEOUT_MS;
use crate::executor::automation::vcs::operations::completion_deadline::Deadline;
use crate::executor::automation::vcs::operations::input::{
    required_string, valid_expected_remote_sha,
};
use crate::executor::automation::vcs::operations::process::execute_with_transient_retry;
use crate::executor::automation::vcs::operations::workflow_api::encoded;

const CHECK_RUNS_LABEL: &str = "commit check runs";

const CHECK_RUNS_PAGE_LIMIT: usize = 10;

// Project inside gh so large check-run outputs or annotation summaries cannot
// exceed process capture bounds while keeping name, status, conclusion, and
// head_sha intact. Do not default a missing list to []: malformed reads fail.
const COMMIT_CHECK_RUNS_FIELDS: &str = concat!(
    "{total_count, check_runs: (.check_runs | ",
    "if type != \"array\" then error(\"check_runs must be an array\") ",
    "else map({id, name, status, conclusion, head_sha}) end)}",
);

/// Latest check runs on `commit` in one REST call (paginating only when
/// `total_count` exceeds 100 and `single_page` is not set). When `check_name`
/// is supplied, GitHub filters to check runs with that exact name.
pub(in crate::executor::automation::vcs::operations) fn ci_commit_check_runs(
    process_env: &dyn VcsEnvironment,
    input: &Value,
) -> Result<Value, OrbitError> {
    let commit = required_string(input, "commit")?;
    let workspace_path = Path::new(required_string(input, "workspace_path")?);
    if !valid_expected_remote_sha(Some(commit)) {
        return Err(OrbitError::InvalidInput(format!(
            "private automation VCS commit check runs requires a full commit id, not '{commit}'"
        )));
    }
    let single_page = input["single_page"] == true;
    let check_name = match input.get("check_name") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if !name.trim().is_empty() => Some(name.trim()),
        Some(_) => {
            return Err(OrbitError::InvalidInput(
                "private automation VCS commit check runs requires a non-empty string check_name"
                    .to_string(),
            ));
        }
    };
    let page_limit = if single_page {
        1
    } else {
        CHECK_RUNS_PAGE_LIMIT
    };
    let name_param = match check_name {
        Some(name) => format!("&check_name={}", encoded(name)),
        None => String::new(),
    };
    let mut collected = Vec::new();
    for page in 1..=page_limit {
        let page_param = if page == 1 {
            String::new()
        } else {
            format!("&page={page}")
        };
        let endpoint = format!(
            "repos/{{owner}}/{{repo}}/commits/{commit}/check-runs?filter=latest&per_page=100{name_param}{page_param}"
        );
        let args = vec![
            "api".to_string(),
            endpoint,
            "--jq".to_string(),
            COMMIT_CHECK_RUNS_FIELDS.to_string(),
        ];
        let result = run_gh(process_env, input, workspace_path, args)?;
        let body: Value = serde_json::from_str(&result.stdout).map_err(|error| {
            OrbitError::Execution(format!(
                "private automation VCS {CHECK_RUNS_LABEL} returned invalid JSON: {error}"
            ))
        })?;
        let list = body
            .get("check_runs")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                OrbitError::Execution(format!(
                    "private automation VCS {CHECK_RUNS_LABEL} omitted check_runs"
                ))
            })?;
        let total = body
            .get("total_count")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                OrbitError::Execution(format!(
                    "private automation VCS {CHECK_RUNS_LABEL} omitted total_count"
                ))
            })?;
        if list.is_empty() {
            if u64::try_from(collected.len()).ok() != Some(total) {
                return Err(truncated());
            }
            return Ok(json!({
                "commit": commit,
                "total_count": total,
                "check_runs": collected,
            }));
        }
        collected.extend(list.iter().cloned());
        let len = u64::try_from(collected.len()).map_err(|_| truncated())?;
        if len >= total {
            if len != total {
                return Err(OrbitError::Execution(format!(
                    "private automation VCS {CHECK_RUNS_LABEL} returned inconsistent total_count"
                )));
            }
            return Ok(json!({
                "commit": commit,
                "total_count": total,
                "check_runs": collected,
            }));
        }
        if page == page_limit {
            break;
        }
    }
    Err(truncated())
}

fn run_gh(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace_path: &Path,
    args: Vec<String>,
) -> Result<orbit_exec::ExecutionResult, OrbitError> {
    if input.get("deadline_ms").is_some() {
        Deadline::from_input(input)?.execute(
            process_env,
            "gh",
            args,
            workspace_path,
            CHECK_RUNS_LABEL,
        )
    } else {
        execute_with_transient_retry(
            process_env,
            "gh",
            &args,
            Some(workspace_path),
            DEFAULT_TIMEOUT_MS,
            CHECK_RUNS_LABEL,
        )
    }
}

fn truncated() -> OrbitError {
    OrbitError::Execution(format!(
        "private automation VCS {CHECK_RUNS_LABEL} was truncated"
    ))
}
