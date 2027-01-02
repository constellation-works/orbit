use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{ExecutionClaimPhase, JobRunQuery};
use orbit_types::task::{TaskStatus, is_valid_orb_task_id};
use orbit_types::workflow::{self, JobRun, JobRunState};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::stalled_review::{ReviewDeliveryRead, live_check_repair, stalled_review};
use super::{history, value};
use crate::app;
use crate::app::run::read_run_state;
use crate::app::run::review_hold::{delivery_hold_next_step, is_source_repair_run};
use crate::app::run::stale_owner_base_cleared;
use crate::app::run::{run_display_steps, run_error_step};
use crate::app::task;
use crate::app::task::{DeliveryAttentionRead, TaskRow};
use crate::runtime::Host;
use crate::runtime::Stored;
use crate::runtime::run_input::carried_task_ids;
use crate::runtime::task_pr_forge::{ReviewDelivery, TaskPrForge, fresh_review_delivery};

const REVIEW_READ_BUDGET: Duration = Duration::from_secs(8);

/// Pull requests read at once for one workspace's review-delivery check.
/// Matches the plugin broker's in-flight worker pool so direct and brokered
/// reads stay bounded without overflowing the broker.
const REVIEW_READ_WORKERS: usize = 4;

const MAX_TRACKED_REVIEW_READS: usize = 1024;

/// One pull request's observation, read by the caller's own route to the
/// forge: the workspace checkout, the pull-request number and the read's
/// deadline.
pub(crate) type ReviewDeliveryReader<'a> =
    &'a (dyn Fn(&Path, u64, Instant) -> Result<Option<ReviewDelivery>, OrbitError> + Sync);

/// The hold a task's latest delivery stopped on, and the next step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeliveryHold {
    pub run_id: String,
    pub code: String,
    pub step: Option<String>,
    pub message: Option<String>,
    pub next: String,
    pub task_ids: Vec<String>,
}

/// Why a task's latest delivery hold could not be read. Names the delivery
/// job when its runs were unreadable, or the held run when that run's base was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeliveryHoldReadError {
    pub task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub error: String,
}

/// How a stalled-review read obtains each pull request's forge observation.
#[derive(Clone, Copy)]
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

/// Process-local ordering of review-delivery reads per `(repo, pr_number)`.
/// A pull request never attempted runs first; the others run by their latest
/// attempt, oldest first, whether that attempt answered or not. A pull request
/// that keeps failing therefore cannot hold the read workers ahead of healthy
/// ones, so repeated reads reach every waiting pull request even when more are
/// parked in review than fit in one budget.
#[derive(Default)]
struct ReviewReadOrder {
    next_seq: u64,
    /// The sequence number of each pull request's latest read attempt.
    latest_attempt: HashMap<(PathBuf, u64), u64>,
}

impl ReviewReadOrder {
    fn shared() -> &'static Mutex<Self> {
        static ORDER: OnceLock<Mutex<ReviewReadOrder>> = OnceLock::new();
        ORDER.get_or_init(|| Mutex::new(Self::default()))
    }

    fn bump_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1);
        if self.next_seq == 0 {
            self.latest_attempt.clear();
            self.next_seq = 1;
        }
        self.next_seq
    }

    fn record_attempt(&mut self, repo: &Path, number: u64) {
        let seq = self.bump_seq();
        let key = (repo.to_path_buf(), number);
        if !self.latest_attempt.contains_key(&key)
            && self.latest_attempt.len() >= MAX_TRACKED_REVIEW_READS
            && let Some(oldest) = self
                .latest_attempt
                .iter()
                .min_by_key(|(_, attempt)| **attempt)
                .map(|(key, _)| key.clone())
        {
            self.latest_attempt.remove(&oldest);
        }
        self.latest_attempt.insert(key, seq);
    }
}

/// Latest delivery outcome per task, independent of its current eligibility.
pub(crate) fn latest_delivery_holds(
    rt: &Stored,
    ids: &[String],
) -> (
    BTreeMap<String, DeliveryHold>,
    BTreeMap<String, DeliveryHoldReadError>,
) {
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
                                DeliveryHoldReadError {
                                    task_id: id.clone(),
                                    job_id: Some(job),
                                    run_id: None,
                                    error: error.to_string(),
                                },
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
        if let Some(hold) = delivery_hold(rt, &run) {
            if hold.code == "delivery_stale_branch" {
                match stale_owner_base_cleared(rt, &run) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(error) => {
                        errors.insert(
                            id.clone(),
                            DeliveryHoldReadError {
                                task_id: id,
                                job_id: None,
                                run_id: Some(run.run_id),
                                error: error.to_string(),
                            },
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

pub(crate) fn delivery_hold(rt: &Stored, run: &JobRun) -> Option<DeliveryHold> {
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
            .map(|refusal| {
                // A held run records only a job-level step, so the task's
                // status, not the step, tells whether it got to review.
                let in_progress =
                    is_source_repair_run(run) && source_repair_task_in_progress(rt, run);
                delivery_hold_next_step(run, refusal, in_progress)
            })
            .unwrap_or_else(|| {
                format!(
                    "Inspect run {} before starting another attempt.",
                    run.run_id
                )
            })
    };
    Some(DeliveryHold {
        run_id: run.run_id.clone(),
        code: code.to_string(),
        step: step.map(|step| step.target_id.clone()),
        message: message.map(str::to_string),
        next,
        task_ids: app::run::job_run_task_ids(run),
    })
}

/// True while the task a source-repair run carries is still `in-progress`: the
/// run held before promoting it, where a new repair request and a status
/// update that discards the candidate are both refused.
///
/// Observational: reads each task's settled envelope without entering the
/// commit boundary or triggering pending-write or journal recovery.
fn source_repair_task_in_progress(rt: &Stored, run: &JobRun) -> bool {
    app::run::job_run_task_ids(run)
        .into_iter()
        .filter(|id| is_valid_orb_task_id(id))
        .any(|id| {
            rt.task()
                .observe_status(&id)
                .inspect_err(|error| {
                    tracing::warn!(
                        %error,
                        task_id = %id,
                        "Could not observe a held source-repair task"
                    );
                })
                .is_ok_and(|status| status == Some(TaskStatus::InProgress))
        })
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
/// keeps the owner pipeline, which is read first. A recorded string that is
/// not a task id does not count as another task. This does not change which
/// runs [`delivery_attention_map`] treats as delivery attention.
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
    let mut pending = Vec::with_capacity(candidates.len());
    for (row, number) in candidates {
        if active.contains(&row.task.id) {
            read.cleared.insert(row.task.id.clone());
        } else {
            pending.push((row, number));
        }
    }
    if pending.is_empty() {
        return Ok(read);
    }
    let forge = rt.task_pr_forge();
    let observed = read_pending_review_deliveries(forge, repo, &pending, source);
    for ((row, number), observed) in pending.into_iter().zip(observed) {
        match observed {
            Ok(Some(ReviewDelivery::Open(head))) if live_check_repair(row, number, &head) => {
                read.cleared.insert(row.task.id.clone());
            }
            Ok(Some(ReviewDelivery::Open(head))) => {
                let pushed_at = head.pushed_at;
                match stalled_review(rt.stored(), row, number, head, now) {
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

fn sort_review_reads_oldest_first(repo: &Path, pending: &[(&TaskRow, u64)], indices: &mut [usize]) {
    let order = ReviewReadOrder::shared()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let mut key = (repo.to_path_buf(), 0u64);
    let keys: Vec<Option<u64>> = pending
        .iter()
        .map(|(_, number)| {
            key.1 = *number;
            order.latest_attempt.get(&key).copied()
        })
        .collect();
    drop(order);
    indices.sort_by_key(|&idx| (keys[idx], idx));
}

fn record_review_read_attempt(repo: &Path, number: u64) {
    ReviewReadOrder::shared()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .record_attempt(repo, number);
}

#[cfg(feature = "test-support")]
fn test_review_read_budgets() -> &'static Mutex<HashMap<PathBuf, Duration>> {
    static BUDGETS: OnceLock<Mutex<HashMap<PathBuf, Duration>>> = OnceLock::new();
    BUDGETS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(feature = "test-support")]
fn review_read_budget(repo: &Path) -> Duration {
    test_review_read_budgets()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .get(repo)
        .copied()
        .unwrap_or(REVIEW_READ_BUDGET)
}

#[cfg(not(feature = "test-support"))]
fn review_read_budget(_repo: &Path) -> Duration {
    REVIEW_READ_BUDGET
}

/// Override [`REVIEW_READ_BUDGET`] for `repo_root` while `body` runs so
/// slow-forge tests can exercise budget exhaustion without waiting eight
/// seconds per read.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn with_review_read_budget_for_test<T>(
    repo_root: &Path,
    budget: Duration,
    body: impl FnOnce() -> T,
) -> T {
    struct Guard {
        repo_root: PathBuf,
        previous: Option<Duration>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let mut budgets = test_review_read_budgets()
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            match self.previous {
                Some(previous) => {
                    budgets.insert(self.repo_root.clone(), previous);
                }
                None => {
                    budgets.remove(&self.repo_root);
                }
            }
        }
    }

    let key = repo_root.to_path_buf();
    let previous = test_review_read_budgets()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .insert(key.clone(), budget);
    let _guard = Guard {
        repo_root: key,
        previous,
    };
    body()
}

fn read_pending_review_deliveries(
    forge: &dyn TaskPrForge,
    repo: &Path,
    pending: &[(&TaskRow, u64)],
    source: ReviewDeliverySource<'_>,
) -> Vec<Result<Option<ReviewDelivery>, OrbitError>> {
    if matches!(source, ReviewDeliverySource::Cached) {
        return pending
            .iter()
            .map(|(_, number)| Ok(forge.cached_review_delivery(repo, *number)))
            .collect();
    }
    let mut results: Vec<Option<Result<Option<ReviewDelivery>, OrbitError>>> =
        (0..pending.len()).map(|_| None).collect();
    let mut to_fetch = Vec::with_capacity(pending.len());
    for (idx, (_, number)) in pending.iter().enumerate() {
        let fresh = match source {
            ReviewDeliverySource::Live => forge.fresh_review_delivery(repo, *number),
            ReviewDeliverySource::Brokered(_) => fresh_review_delivery(repo, *number),
            ReviewDeliverySource::Cached => None,
        };
        if let Some(delivery) = fresh {
            results[idx] = Some(Ok(Some(delivery)));
        } else {
            to_fetch.push(idx);
        }
    }
    if !to_fetch.is_empty() {
        sort_review_reads_oldest_first(repo, pending, &mut to_fetch);
        let deadline = Instant::now() + review_read_budget(repo);
        let next_pos = AtomicUsize::new(0);
        let workers = REVIEW_READ_WORKERS.min(to_fetch.len());
        let run_worker = || {
            let mut completed = Vec::new();
            while Instant::now() < deadline {
                let pos = next_pos.fetch_add(1, Ordering::Relaxed);
                let Some(&orig_idx) = to_fetch.get(pos) else {
                    break;
                };
                let (_, number) = pending[orig_idx];
                record_review_read_attempt(repo, number);
                let outcome = match source {
                    ReviewDeliverySource::Live => forge.review_delivery(repo, number, deadline),
                    ReviewDeliverySource::Brokered(read) => read(repo, number, deadline),
                    ReviewDeliverySource::Cached => Ok(forge.cached_review_delivery(repo, number)),
                };
                completed.push((orig_idx, outcome));
            }
            completed
        };
        let completed = if workers <= 1 {
            run_worker()
        } else {
            let dispatch = tracing::dispatcher::get_default(Clone::clone);
            let run_worker = &run_worker;
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers - 1);
                for _ in 1..workers {
                    let dispatch = dispatch.clone();
                    match std::thread::Builder::new()
                        .name("orbit-review-delivery".into())
                        .spawn_scoped(scope, move || {
                            tracing::dispatcher::with_default(&dispatch, run_worker)
                        }) {
                        Ok(handle) => handles.push(handle),
                        Err(error) => {
                            tracing::warn!(%error, "could not spawn review delivery read worker");
                            break;
                        }
                    }
                }
                let mut all = run_worker();
                for handle in handles {
                    match handle.join() {
                        Ok(worker_results) => all.extend(worker_results),
                        Err(payload) => std::panic::resume_unwind(payload),
                    }
                }
                all
            })
        };
        for (orig_idx, outcome) in completed {
            results[orig_idx] = Some(outcome);
        }
    }
    results
        .into_iter()
        .map(|observed| {
            observed.unwrap_or_else(|| {
                Err(OrbitError::Execution(
                    "Review delivery read budget exhausted".into(),
                ))
            })
        })
        .collect()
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
        workflow::REVIEW_RECONCILIATION_JOB,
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
