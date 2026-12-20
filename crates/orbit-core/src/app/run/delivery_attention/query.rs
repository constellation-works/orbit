use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{ExecutionClaimPhase, JobRunQuery};
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{self, JobRun, JobRunState};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

use super::stalled_review::{ReviewDeliveryRead, live_check_repair, stalled_review};
use super::{history, value};
use crate::app;
use crate::app::run::read_run_state;
use crate::app::run::stale_owner_base_cleared;
use crate::app::run::{run_display_steps, run_error_step};
use crate::app::task;
use crate::app::task::{DeliveryAttentionRead, TaskRow};
use crate::runtime::Host;
use crate::runtime::Stored;
use crate::runtime::run_input::carried_task_ids;
use crate::runtime::task_pr_forge::ReviewDelivery;

const REVIEW_READ_BUDGET: Duration = Duration::from_secs(8);

/// One pull request's observation, read by the caller's own route to the
/// forge: the workspace checkout, the pull-request number and the read's
/// deadline.
pub(crate) type ReviewDeliveryReader<'a> =
    &'a dyn Fn(&Path, u64, Instant) -> Result<Option<ReviewDelivery>, OrbitError>;

/// How a stalled-review read obtains each pull request's forge observation.
pub(crate) enum ReviewDeliverySource<'a> {
    /// Call the forge, using its short-lived cache when that observation is fresh.
    Live,
    /// Read through the caller's own route instead of this process's forge:
    /// a sandboxed caller, which holds no forge credentials, reads through
    /// its host broker.
    Brokered(ReviewDeliveryReader<'a>),
    /// Use the forge's last cached observation, including one older than the
    /// live freshness window. A pull request with nothing cached contributes
    /// nothing and makes no provider call.
    Cached,
}

/// Latest delivery outcome per task, independent of its current eligibility.
pub(crate) fn latest_delivery_holds(
    rt: &Stored,
    ids: &[String],
) -> (BTreeMap<String, Value>, BTreeMap<String, Value>) {
    let mut latest: BTreeMap<String, JobRun> = BTreeMap::new();
    let mut errors = BTreeMap::new();
    for job in workflow::DELIVERY_LEAF_JOBS {
        let read = |ids: &[String]| rt.stores().jobs().recent_job_runs_for_tasks(job, ids, 1);
        // Keep the normal batched read; only isolate tasks if a batch fails.
        let runs = match read(ids) {
            Ok(runs) => runs,
            Err(_) => {
                let mut isolated = BTreeMap::new();
                for id in ids {
                    match read(std::slice::from_ref(id)) {
                        Ok(runs) => isolated.extend(runs),
                        Err(error) => {
                            errors.insert(
                                id.clone(),
                                serde_json::json!({
                                    "task_id": id, "job_id": job, "error": error.to_string(),
                                }),
                            );
                        }
                    }
                }
                isolated
            }
        };
        for (id, runs) in runs {
            if let Some(run) = runs.into_iter().next()
                && latest
                    .get(&id)
                    .is_none_or(|old| run.recency_at() > old.recency_at())
            {
                latest.insert(id, run);
            }
        }
    }
    let mut holds = BTreeMap::new();
    for (id, run) in latest {
        // An unreadable job may be newer, so do not report a known-latest hold.
        if errors.contains_key(&id) {
            continue;
        }
        if let Some(hold) = delivery_hold(&run) {
            if hold["code"] == "delivery_stale_branch" {
                match stale_owner_base_cleared(rt, &run) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(error) => {
                        errors.insert(
                            id.clone(),
                            serde_json::json!({
                                "task_id": id, "run_id": run.run_id, "error": error.to_string(),
                            }),
                        );
                        continue;
                    }
                }
            }
            holds.insert(id, hold);
        }
    }
    (holds, errors)
}

pub(crate) fn delivery_hold(run: &JobRun) -> Option<Value> {
    if run.state != JobRunState::Held {
        return None;
    }
    let step = run.steps.iter().rev().find(|step| {
        step.state != JobRunState::Skipped
            && (step.error_code.is_some() || step.error_message.is_some())
    });
    let code = step
        .and_then(|step| step.error_code.as_deref())
        .unwrap_or("held");
    let message = step.and_then(|step| step.error_message.as_deref());
    let owner_base = code == "delivery_stale_branch"
        && message.is_some_and(|message| {
            message.contains("worktree setup refusing stale base: owner checkout '")
                || message.contains("worktree setup refusing stale base: no checkout holds '")
        });
    let next = if owner_base {
        concat!(
            "Preserve the owner base's commits and any checkout changes, ",
            "reconcile the base with origin, then start a new delivery attempt."
        )
        .to_string()
    } else if code == "delivery_stale_branch"
        && message.is_some_and(|message| message.contains("refusing stale branch"))
    {
        concat!(
            "Inspect the retained branch or worktree; move it aside or delete it only ",
            "after confirming no retained work is needed, then start a new delivery attempt."
        )
        .to_string()
    } else {
        workflow::DeliveryRefusal::from_error_code(code)
            .map(|refusal| refusal.operator_next_step(&run.run_id))
            .unwrap_or_else(|| {
                format!(
                    "Inspect run {} before starting another attempt.",
                    run.run_id
                )
            })
    };
    Some(serde_json::json!({
        "run_id": run.run_id, "code": code, "step": step.map(|step| &step.target_id),
        "message": message, "next": next,
        "task_ids": app::run::job_run_task_ids(run),
    }))
}

/// Attention for one task row, using the same lookup and projection as lists.
pub fn delivery_attention(rt: &Host, row: &TaskRow) -> Result<DeliveryAttentionRead, OrbitError> {
    delivery_attention_map(rt, [row])
}

/// Attention for a list page: chunked indexed ownership seeks, with an
/// independent eight-run recency window per eligible task and batched step
/// reads. Active review deliveries are excluded before the bounded forge
/// read. Audit reads are only for rows with a failed run. A task whose stored
/// delivery history cannot be read is reported in
/// [`DeliveryAttentionRead::unavailable`] and never fails the other rows.
pub fn delivery_attention_map<'a>(
    rt: &Host,
    rows: impl IntoIterator<Item = &'a TaskRow>,
) -> Result<DeliveryAttentionRead, OrbitError> {
    let rows: Vec<&TaskRow> = rows
        .into_iter()
        .filter(|row| history::eligible(&row.task))
        .collect();
    let ids = rows
        .iter()
        .map(|row| row.task.id.clone())
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Ok(DeliveryAttentionRead::default());
    }
    let mut review = stalled_review_deliveries(
        rt,
        rows.iter().copied(),
        chrono::Utc::now(),
        ReviewDeliverySource::Live,
    )
    .unwrap_or_else(|error| {
        tracing::warn!(%error, "Could not read stalled review deliveries");
        Default::default()
    });
    if let Some((task_id, error)) = review.errors.first() {
        tracing::debug!(
            %error,
            %task_id,
            affected_count = review.errors.len(),
            "Review delivery coverage is incomplete"
        );
    }
    let read = |ids: &[String]| {
        rt.stored().stores().jobs().recent_job_runs_for_tasks(
            workflow::TASK_PR_PIPELINE_JOB,
            ids,
            8,
        )
    };
    // Keep the batched read; only isolate tasks if the batch fails.
    let mut unavailable = BTreeMap::new();
    let runs = match read(&ids) {
        Ok(runs) => runs,
        Err(_) => {
            let mut isolated = BTreeMap::new();
            for id in &ids {
                match read(std::slice::from_ref(id)) {
                    Ok(runs) => isolated.extend(runs),
                    Err(error) => {
                        unavailable.insert(
                            id.clone(),
                            serde_json::json!({"task_id": id, "error": error.to_string()}),
                        );
                    }
                }
            }
            isolated
        }
    };
    let mut map = BTreeMap::new();
    for row in rows {
        if let Some(stalled) = review.stalled.remove(&row.task.id) {
            map.insert(row.task.id.clone(), stalled.projection());
            continue;
        }
        if review.cleared.contains(&row.task.id) {
            continue;
        }
        if unavailable.contains_key(&row.task.id) {
            continue;
        }
        let runs = runs
            .get(&row.task.id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let newest = runs
            .iter()
            .find(|run| history::single_task(run, &row.task.id));
        // A healthy open head retires an old delivery warning only when
        // it moved after the newest run ended. An unchanged head (for
        // example after a rejected before-landing review) or one whose
        // movement is unknown keeps the failed run and its step visible.
        if let Some(pushed_at) = review.unstalled.get(&row.task.id)
            && !newest.is_some_and(|run| {
                history::run_failed(run) && !pushed_at.is_some_and(|at| at > run.recency_at())
            })
        {
            continue;
        }
        // Detail has always treated any carried live run, including a
        // multi-task repair, as repairing within this task's window.
        let repairing = runs.iter().any(is_live);
        let failed = newest.filter(|run| history::run_failed(run));
        let step = failed.and_then(|run| failed_step_id(rt.stored(), run));
        if let Some(value) = value::delivery_attention_value(
            &row.task,
            &row.history,
            newest,
            step.as_deref(),
            repairing,
        ) {
            map.insert(row.task.id.clone(), value);
        }
    }
    Ok(DeliveryAttentionRead {
        attention: map,
        unavailable,
    })
}

fn newest_matching_delivery_run(
    rt: &Stored,
    task_id: &str,
    matches: impl Fn(&JobRun) -> bool,
) -> Result<Option<JobRun>, OrbitError> {
    let ids = [task_id.to_string()];
    let mut best: Option<JobRun> = None;
    for job in [
        workflow::TASK_PR_PIPELINE_JOB,
        workflow::TASK_CLAIMED_PR_PIPELINE_JOB,
    ] {
        let runs = rt.stores().jobs().recent_job_runs_for_tasks(job, &ids, 8)?;
        let Some(runs) = runs.get(task_id) else {
            continue;
        };
        let Some(newest) = runs.iter().find(|run| matches(run)) else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|current| newest.recency_at() > current.recency_at())
        {
            best = Some(newest.clone());
        }
    }
    Ok(best)
}

/// The newest single-task delivery run for `task_id`.
///
/// Owner (`task_pr_pipeline`) and claimed (`task_claimed_pr_pipeline`)
/// pipelines both count. Each contributes its newest run that carries
/// exactly this task, and the later of the two wins. An equal timestamp
/// keeps the owner pipeline, which is read first. This does not change
/// which runs [`delivery_attention_map`] treats as delivery attention.
pub fn newest_single_task_delivery_run(
    rt: &Stored,
    task_id: &str,
) -> Result<Option<JobRun>, OrbitError> {
    newest_matching_delivery_run(rt, task_id, |run| history::single_task(run, task_id))
}

/// The newest delivery run carrying `task_id` (single-task or multi-task).
///
/// Owner (`task_pr_pipeline`) and claimed (`task_claimed_pr_pipeline`)
/// pipelines both count, and the later of the two wins.
pub fn newest_delivery_run(rt: &Stored, task_id: &str) -> Result<Option<JobRun>, OrbitError> {
    newest_matching_delivery_run(rt, task_id, |run| {
        run.input
            .as_ref()
            .is_some_and(|input| carried_task_ids(input).contains(task_id))
    })
}

/// Stalled review deliveries for review tasks that record a pull request.
///
/// [`ReviewDeliverySource::Live`] calls the forge and
/// [`ReviewDeliverySource::Brokered`] the caller's route to it.
/// [`ReviewDeliverySource::Cached`] reads only the forge's last observation
/// and never calls it.
pub(crate) fn stalled_review_deliveries<'a>(
    rt: &Host,
    rows: impl IntoIterator<Item = &'a TaskRow>,
    now: DateTime<Utc>,
    source: ReviewDeliverySource<'_>,
) -> Result<ReviewDeliveryRead, OrbitError> {
    let mut read = ReviewDeliveryRead::default();
    if !rt.stored().task().reads_visible() || rt.stored().task().held_by_owner() {
        return Ok(read);
    }
    let candidates = rows
        .into_iter()
        .filter(|row| row.task.status == TaskStatus::Review)
        .filter_map(|row| Some((row, row.task.github_pr_number()?.parse::<u64>().ok()?)))
        .collect::<Vec<_>>();
    let repo = &rt.base().paths().repo_root;
    if candidates.is_empty() || !has_forge_remote(repo) {
        return Ok(read);
    }
    let active = active_review_deliveries(rt.stored())?;
    let forge = rt.task_pr_forge();
    let deadline = Instant::now() + REVIEW_READ_BUDGET;
    for (row, number) in candidates {
        if active.contains(&row.task.id) {
            read.cleared.insert(row.task.id.clone());
            continue;
        }
        let observed = match source {
            ReviewDeliverySource::Cached => Ok(forge.cached_review_delivery(repo, number)),
            ReviewDeliverySource::Live => forge.review_delivery(repo, number, deadline),
            ReviewDeliverySource::Brokered(read) => read(repo, number, deadline),
        };
        match observed {
            Ok(Some(ReviewDelivery::Open(head))) if live_check_repair(row, number, &head) => {
                read.cleared.insert(row.task.id.clone());
            }
            Ok(Some(ReviewDelivery::Open(head))) => {
                let pushed_at = head.pushed_at;
                match stalled_review(row, number, head, now) {
                    Ok(Some(stalled)) => {
                        read.stalled.insert(row.task.id.clone(), stalled);
                    }
                    Ok(None) => {
                        read.unstalled.insert(row.task.id.clone(), pushed_at);
                    }
                    Err(error) => read.errors.push((row.task.id.clone(), error)),
                }
            }
            Ok(Some(ReviewDelivery::Closed)) => {
                read.cleared.insert(row.task.id.clone());
            }
            Ok(None) => {}
            Err(error) => read.errors.push((row.task.id.clone(), error)),
        }
    }
    Ok(read)
}

pub(in crate::app::run) fn active_review_deliveries(
    rt: &Stored,
) -> Result<BTreeSet<String>, OrbitError> {
    let claims = task::inspect_live_execution_claims(rt)?;
    let mut active = claims
        .into_iter()
        .filter(|record| {
            matches!(
                record.claim.phase,
                ExecutionClaimPhase::Claimed | ExecutionClaimPhase::Running
            )
        })
        .map(|record| record.claim.task_id)
        .collect::<BTreeSet<_>>();
    for job in [
        workflow::TASK_PR_PIPELINE_JOB,
        workflow::TASK_CLAIMED_PR_PIPELINE_JOB,
        workflow::TASK_LANDING_PIPELINE_JOB,
    ] {
        let runs = rt.stores().jobs().list_job_runs_filtered(&JobRunQuery {
            job_id: Some(job.into()),
            states: vec![
                JobRunState::Pending,
                JobRunState::Running,
                JobRunState::Retrying,
            ],
            include_steps: false,
            input_keys: Some(&["task_id", "task_ids"]),
            ..Default::default()
        })?;
        active.extend(
            runs.iter()
                .filter_map(|run| run.input.as_ref())
                .flat_map(carried_task_ids),
        );
    }
    Ok(active)
}

pub(super) fn failed_step_id(runtime: &Stored, run: &JobRun) -> Option<String> {
    if let Ok(Some(state)) = read_run_state(runtime, &run.run_id)
        && let Some(checkpoint) = &state.failure_activity_checkpoint
    {
        return Some(checkpoint.failed_step_id.clone());
    }
    // Audit-derived steps carry the YAML step id (e.g. `complete_pr`).
    let display = run_display_steps(run, || {
        runtime
            .collect_run_audit_steps(&run.run_id)
            .unwrap_or_default()
    });
    let from_display = display
        .records
        .iter()
        .rev()
        .find(|step| {
            step.state != "skipped"
                && (step.error_message.is_some()
                    || matches!(step.state.as_str(), "failed" | "timeout" | "interrupted"))
        })
        .map(|step| step.target_id.clone());
    if from_display.is_some() {
        return from_display;
    }
    run_error_step(run).map(|step| step.target_id.clone())
}

fn is_live(run: &JobRun) -> bool {
    matches!(
        run.state,
        JobRunState::Pending | JobRunState::Running | JobRunState::Retrying
    )
}

fn has_forge_remote(path: &std::path::Path) -> bool {
    git2::Repository::open(path).ok().is_some_and(|repo| {
        repo.find_remote("origin").ok().is_some_and(|remote| {
            remote.url().is_ok_and(|url| {
                url.starts_with("https://")
                    || url.starts_with("http://")
                    || url.starts_with("ssh://")
                    || (url.contains('@') && url.contains(':'))
            })
        })
    })
}
