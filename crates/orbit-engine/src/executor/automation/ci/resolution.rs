//! Positive job observations for retiring repairs during backlog admission.

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::partition::{run_branch, run_is_completed, run_order};
use super::query::CiQueries;
use super::refs::{RefKind, ScannedRef};
use super::run_event::is_branch_event;

/// Match the maximum configurable consecutive-run threshold.
const RUNS_PER_WORKFLOW: usize = 10;

const MAX_JOB_STATUS_READS: usize = 24;

pub(super) fn observe_base_jobs<Q: CiQueries + ?Sized>(
    queries: &Q,
    refs: &[ScannedRef],
    runs: &[Value],
) -> Value {
    let Some(base) = refs.iter().find(|head| head.kind == RefKind::Integration) else {
        return Value::Null;
    };
    let Some(tip) = base.head_sha.as_deref().filter(|sha| !sha.is_empty()) else {
        return Value::Null;
    };
    let mut workflows: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for run in runs.iter().filter(|run| {
        run_branch(run) == base.branch && run["event"].as_str().is_some_and(is_branch_event)
    }) {
        if let Some(workflow) = run["workflow"].as_str().filter(|name| !name.is_empty()) {
            workflows.entry(workflow).or_default().push(run);
        }
    }
    for workflow_runs in workflows.values_mut() {
        workflow_runs.sort_by_key(|run| std::cmp::Reverse(run_order(run)));
        // A pending or missing run on the tip cannot prove the base is green.
        if workflow_runs[0]["reported_head_sha"].as_str() != Some(tip) {
            workflow_runs.clear();
        }
    }

    let mut observations: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    let mut reads = 0;
    // Read the newest run of each workflow before advancing their histories.
    // A missing job verdict ends that workflow's usable prefix.
    for index in 0..RUNS_PER_WORKFLOW {
        for (workflow, workflow_runs) in &mut workflows {
            let Some(run) = workflow_runs.get(index) else {
                continue;
            };
            if reads == MAX_JOB_STATUS_READS {
                break;
            }
            if !run_is_completed(run) {
                workflow_runs.truncate(index);
                continue;
            }
            reads += 1;
            let Some(observed) = observe_run(queries, run) else {
                workflow_runs.truncate(index);
                continue;
            };
            observations.entry(workflow).or_default().push(observed);
        }
    }
    json!({
        "branch": base.branch,
        "tip": tip,
        "workflows": observations,
    })
}

fn observe_run<Q: CiQueries + ?Sized>(queries: &Q, run: &Value) -> Option<Value> {
    let id = run["run_id"].as_u64()?;
    let view = queries.run_job_statuses(&id.to_string()).ok()?;
    if !run_is_completed(&view)
        || view["run_id"] != id
        || view["reported_head_sha"] != run["reported_head_sha"]
        || view["head_branch"] != run["head_branch"]
        || view["workflow"] != run["workflow"]
    {
        return None;
    }
    let mut passed = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for job in view["jobs"].as_array()? {
        let Some(name) = job["name"].as_str().filter(|name| !name.is_empty()) else {
            continue;
        };
        // Repeated identical job names are ambiguous, even if one passed.
        if !seen.insert(name) {
            passed.remove(name);
            continue;
        }
        if run_is_completed(job)
            && job["conclusion"] == "success"
            && let Some(url) = job["url"].as_str().filter(|url| !url.is_empty())
        {
            passed.insert(name, url);
        }
    }
    Some(json!({
        "run_id": id,
        "url": run["url"],
        "created_at": run["created_at"],
        "head_sha": run["reported_head_sha"],
        "passed_jobs": passed,
    }))
}
