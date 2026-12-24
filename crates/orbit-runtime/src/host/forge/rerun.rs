//! Bounded workflow observation before re-requesting failed jobs.

use orbit_common::OrbitError;
use std::collections::BTreeMap;
use std::path::Path;
#[cfg(not(test))]
use std::thread::sleep as workflow_rerun_sleep;
use std::time::Duration;
#[cfg(not(test))]
use std::time::Instant;

use super::CheckRerunOutcome;
#[cfg(test)]
use super::tests::pr_forge_rerun as gh;
#[cfg(test)]
use super::tests::pr_forge_rerun::{workflow_rerun_now, workflow_rerun_sleep};
#[cfg(not(test))]
use crate::host::forge as gh;

// A failed job can be visible before its workflow finishes. Allow the other
// jobs to settle, but do not hold synchronous recovery indefinitely.
const WORKFLOW_WAIT_LIMIT: Duration = Duration::from_secs(120);

const WORKFLOW_POLL_INTERVAL: Duration = Duration::from_secs(5);

#[derive(serde::Deserialize)]
struct WorkflowRun {
    id: u64,
    workflow_id: u64,
    head_sha: String,
    name: String,
    created_at: chrono::DateTime<chrono::Utc>,
    status: String,
    conclusion: Option<String>,
}

#[derive(serde::Deserialize)]
struct WorkflowPage {
    total_count: usize,
    workflow_runs: Vec<WorkflowRun>,
}

#[cfg(not(test))]
fn workflow_rerun_now() -> Instant {
    Instant::now()
}

pub(super) fn rerun_failed_head_workflows(
    env: &orbit_common::EnvSnapshot,
    repo_root: &Path,
    number: u64,
    head_sha: &str,
) -> Result<CheckRerunOutcome, OrbitError> {
    let started = workflow_rerun_now();
    let mut in_progress = Vec::new();
    // Observe all running workflows before sending any requests, so waiting
    // cannot cause a workflow we just reran to be requested a second time.
    let failed = loop {
        let remaining = WORKFLOW_WAIT_LIMIT.saturating_sub(workflow_rerun_now() - started);
        if remaining.is_zero() {
            return Err(no_rerunnable_workflow(number, head_sha, &in_progress));
        }
        let latest = match latest_workflows(env, repo_root, head_sha, remaining) {
            Ok(latest) => latest,
            Err(_)
                if !in_progress.is_empty()
                    && workflow_rerun_now() - started >= WORKFLOW_WAIT_LIMIT =>
            {
                return Err(no_rerunnable_workflow(number, head_sha, &in_progress));
            }
            Err(error) => return Err(error),
        };
        in_progress = latest
            .values()
            .filter(|run| run.status != "completed")
            .map(|run| format!("{} (run {}, {})", run.name, run.id, run.status))
            .collect();
        let failed = latest
            .into_values()
            .filter(|run| {
                run.status == "completed"
                    && matches!(
                        run.conclusion.as_deref(),
                        Some("failure" | "cancelled" | "timed_out" | "startup_failure")
                    )
            })
            .map(|run| (run.id, run.name))
            .collect::<Vec<_>>();
        if in_progress.is_empty() {
            if failed.is_empty() {
                return Err(no_rerunnable_workflow(number, head_sha, &[]));
            }
            break failed;
        }
        let remaining = WORKFLOW_WAIT_LIMIT.saturating_sub(workflow_rerun_now() - started);
        if remaining.is_zero() {
            return Err(no_rerunnable_workflow(number, head_sha, &in_progress));
        }
        workflow_rerun_sleep(WORKFLOW_POLL_INTERVAL.min(remaining));
    };
    let mut rerun = Vec::new();
    for (run_id, name) in failed {
        if let Err(error) = gh::task_forge_gh_request_as(
            env,
            gh::FORGE_MUTATION_QUOTA_CALLER,
            orbit_tools::github_cli::rerun_failed_jobs_request(run_id),
            repo_root,
            "gh run rerun",
        ) {
            return Ok(CheckRerunOutcome {
                requested: rerun,
                uncertain: Some((run_id, name, error.to_string())),
            });
        }
        rerun.push((run_id, name));
    }
    Ok(CheckRerunOutcome {
        requested: rerun,
        uncertain: None,
    })
}

fn latest_workflows(
    env: &orbit_common::EnvSnapshot,
    repo_root: &Path,
    head_sha: &str,
    budget: Duration,
) -> Result<BTreeMap<u64, WorkflowRun>, OrbitError> {
    let deadline = workflow_rerun_now() + budget;
    let mut latest = BTreeMap::<u64, WorkflowRun>::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut total = None;
    for page in 1..=5 {
        let remaining = deadline.saturating_duration_since(workflow_rerun_now());
        if remaining.is_zero() {
            break;
        }
        let mut request =
            orbit_tools::github_cli::commit_workflow_runs_api_request(head_sha, page)?;
        let remaining_ms = remaining.as_millis().max(1) as u64;
        request.timeout_ms = Some(request.timeout_ms.unwrap_or(remaining_ms).min(remaining_ms));
        // Selection spends the same write reserve as the rerun it feeds.
        let stdout = gh::task_forge_gh_request_as(
            env,
            gh::FORGE_MUTATION_QUOTA_CALLER,
            request,
            repo_root,
            "gh api commit workflow runs",
        )?;
        let payload: WorkflowPage = serde_json::from_value(orbit_tools::github_cli::parse_gh_json(
            &stdout,
            "gh api commit workflow runs",
        )?)
        .map_err(|error| OrbitError::Execution(format!("invalid workflow run listing: {error}")))?;
        if total
            .replace(payload.total_count)
            .is_some_and(|prior| prior != payload.total_count)
        {
            break;
        }
        for run in payload.workflow_runs {
            if !seen.insert(run.id) {
                return Err(OrbitError::Execution(
                    "workflow run listing changed during pagination".to_owned(),
                ));
            }
            if run.head_sha == head_sha
                && latest.get(&run.workflow_id).is_none_or(|previous| {
                    (run.created_at, run.id) > (previous.created_at, previous.id)
                })
            {
                latest.insert(run.workflow_id, run);
            }
        }
        if seen.len() == payload.total_count {
            return Ok(latest);
        }
    }
    Err(OrbitError::Execution(
        "could not obtain a complete workflow run listing for rerun".to_owned(),
    ))
}

fn no_rerunnable_workflow(number: u64, head_sha: &str, in_progress: &[String]) -> OrbitError {
    let mut message =
        format!("no failed workflow run on head {head_sha} of pull request #{number} can be rerun");
    if !in_progress.is_empty() {
        message.push_str(&format!(
            "; timed out after {}s waiting for active workflows: {}",
            WORKFLOW_WAIT_LIMIT.as_secs(),
            in_progress.join(", ")
        ));
    }
    OrbitError::Execution(message)
}
