//! Shared evidence for clearing a stale owner-base setup refusal.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_engine::BaseSyncMode;
use orbit_store::contract::{
    JobRunExecutionHostFilter, JobRunInputTextFilter, JobRunStepTargetQuery,
};
use orbit_types::workflow::{
    DELIVERY_LEAF_JOBS, JobRun, JobRunState, JobRunStep, JobTargetType,
    TASK_CLAIMED_LOCAL_PIPELINE_JOB, WORKTREE_STEP_ID,
};

/// Opens every owner-base refusal the worktree setup reports.
pub(crate) const STALE_BASE_REFUSAL: &str = "worktree setup refusing stale base: ";

const STALE_BASE_CLEAR_QUERY_LIMIT: usize = 64;

const STALE_BASE_CLEAR_LOOKBACK_MINUTES: i64 = 5;

const STALE_BASE_INPUT_KEYS: &[&str] = &["base_sync", "base_branch"];

pub(crate) struct Hold<'a> {
    pub(crate) branch: &'a str,
    pub(crate) checkout: Option<&'a str>,
    at: DateTime<Utc>,
}

// The setup error is the durable evidence of the precise branch and checkout.
// Retained candidate-branch refusals have a different message and are excluded.
fn refusal(message: &str) -> Option<(&str, Option<&str>)> {
    let rest = message.split_once(STALE_BASE_REFUSAL)?.1;
    if let Some(rest) = rest.strip_prefix("owner checkout '") {
        let (checkout, rest) = rest.split_once("' holds '")?;
        let (branch, _) = rest.split_once("' at ")?;
        Some((branch, Some(checkout)))
    } else {
        let rest = rest.strip_prefix("no checkout holds '")?;
        Some((rest.split_once("', which is at ")?.0, None))
    }
}

fn step_at(step: &JobRunStep) -> Option<DateTime<Utc>> {
    step.finished_at.or(step.started_at)
}

/// The owner-base refusal a held run ended on. A run that does not succeed
/// records its error on a diagnostic step for the job itself, not on a step
/// named for the setup.
pub(crate) fn stale_base_hold(run: &JobRun) -> Option<Hold<'_>> {
    run.steps
        .iter()
        .rev()
        .filter(|step| step.target_type == JobTargetType::Job && step.target_id == run.job_id)
        .find_map(|step| {
            let (branch, checkout) = refusal(step.error_message.as_deref()?)?;
            Some(Hold {
                branch,
                checkout,
                at: step_at(step).unwrap_or_else(|| run.recency_at()),
            })
        })
}

fn uses_local_base_sync(run: &JobRun) -> bool {
    let explicit = run
        .input
        .as_ref()
        .and_then(|input| input.get("base_sync"))
        .and_then(serde_json::Value::as_str);
    match explicit {
        Some(value) => value.parse::<BaseSyncMode>().ok() == Some(BaseSyncMode::Local),
        None => run.job_id == TASK_CLAIMED_LOCAL_PIPELINE_JOB,
    }
}

fn setup_admitted_after_hold(later: &JobRun, hold: &Hold<'_>) -> bool {
    if !uses_local_base_sync(later) {
        return false;
    }
    let same_branch = later
        .input
        .as_ref()
        .and_then(|input| input["base_branch"].as_str())
        .is_some_and(|base| base.strip_prefix("origin/").unwrap_or(base) == hold.branch);
    if !same_branch {
        return false;
    }
    later.steps.iter().any(|step| {
        if step.target_type != JobTargetType::Activity
            || step.target_id != WORKTREE_STEP_ID
            || step.state != JobRunState::Success
        {
            return false;
        }
        let Some(finished_at) = step_at(step) else {
            return false;
        };
        let started_at = step.started_at.unwrap_or(finished_at);
        started_at >= hold.at && finished_at > hold.at
    })
}

pub(crate) fn retain_local_host_runs(runs: &mut Vec<JobRun>, machine_id: &str) {
    runs.retain(|run| {
        run.executed_on
            .as_ref()
            .is_none_or(|host| host.machine_id == machine_id)
    });
}

fn clearing_query(
    job_ids: Vec<String>,
    allow_missing_base_sync: bool,
    branch_values: &[String],
    recency_since: Option<DateTime<Utc>>,
    machine_id: Option<&str>,
) -> JobRunStepTargetQuery {
    JobRunStepTargetQuery {
        job_ids,
        recency_since,
        execution_host: Some(match machine_id {
            Some(id) => JobRunExecutionHostFilter::MissingOrMachine(id.to_owned()),
            None => JobRunExecutionHostFilter::Missing,
        }),
        step_target_id: Some(WORKTREE_STEP_ID.into()),
        step_target_type: Some(JobTargetType::Activity),
        step_state: Some(JobRunState::Success),
        input_text_filters: vec![
            JobRunInputTextFilter {
                key: "base_sync",
                values: vec!["local".into()],
                trim: true,
                allow_missing: allow_missing_base_sync,
            },
            JobRunInputTextFilter {
                key: "base_branch",
                values: branch_values.to_vec(),
                trim: false,
                allow_missing: false,
            },
        ],
        input_keys: Some(STALE_BASE_INPUT_KEYS),
        limit: Some(STALE_BASE_CLEAR_QUERY_LIMIT),
        ..Default::default()
    }
}

pub(crate) fn has_admitted_local_setup_after_hold(
    runtime: &crate::runtime::Stored,
    machine_id: Option<&str>,
    hold: &Hold<'_>,
) -> Result<bool, OrbitError> {
    let jobs = runtime.stores().jobs();
    let branch_values = [hold.branch.to_owned(), format!("origin/{}", hold.branch)];
    let explicit_local_jobs = DELIVERY_LEAF_JOBS
        .iter()
        .copied()
        .filter(|job| *job != TASK_CLAIMED_LOCAL_PIPELINE_JOB)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let default_local_jobs = vec![TASK_CLAIMED_LOCAL_PIPELINE_JOB.to_owned()];
    // Only a successful later delivery clears the hold. Its Activity row is
    // written at finalization on success; a still-running delivery holds
    // its admitted setup only in its pipeline checkpoint, and a failed or
    // held one keeps that checkpoint beside a single diagnostic step, so
    // neither can match this query. That is deliberate: the hold stays
    // until a delivery on the same host and base completes.
    let recent_since = Some(hold.at - Duration::minutes(STALE_BASE_CLEAR_LOOKBACK_MINUTES));
    for (job_ids, allow_missing) in [(explicit_local_jobs, false), (default_local_jobs, true)] {
        let candidates = jobs.list_job_runs_with_step_target(&clearing_query(
            job_ids,
            allow_missing,
            &branch_values,
            recent_since,
            machine_id,
        ))?;
        if candidates
            .iter()
            .any(|later| setup_admitted_after_hold(later, hold))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Clear only an owner-base refusal after a later admission on the same host and base.
pub(crate) fn stale_owner_base_cleared(
    runtime: &crate::runtime::Stored,
    run: &JobRun,
) -> Result<bool, OrbitError> {
    let Some(hold) = stale_base_hold(run) else {
        return Ok(false);
    };
    let machine_id = run
        .executed_on
        .as_ref()
        .map(|host| host.machine_id.as_str())
        .or_else(|| runtime.automation_machine_identity());
    has_admitted_local_setup_after_hold(runtime, machine_id, &hold)
}
