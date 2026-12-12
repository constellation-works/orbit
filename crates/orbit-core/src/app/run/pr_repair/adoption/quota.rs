//! Merge-quota recovery: a drain pass resumes a delivery the local GitHub
//! quota guard held before its merge was sent, once the recorded reset has
//! passed.
//!
//! `pr_complete` holds such a leaf as `delivery_merge_quota_unsent` and
//! records `pr_completion_mutation_unsent` proof that the merge or auto-merge
//! never reached GitHub. Every owner drain pass, with or without
//! `--auto-fix`, resumes the leaf through the ordinary checkpoint resume
//! (`orbit job resume`). Completion then honours the durable reset again,
//! re-reads the pull request and verifies its head, base, required checks and
//! review before it sends a merge, so the pass itself reads no pull request:
//! when the head or base moved, those landing gates decide.
//!
//! A leaf is resumed only when all of these hold:
//!
//! - its task is in `review`, records a pull request, has nothing live (no
//!   run, no unsettled claim), and its newest own delivery leaf is that held
//!   run, which is not a claimed execution;
//! - the task carries neither `no-drain` (a hold) nor `no-auto-approve`, and
//!   no `completion.hold` rule keeps it for a person;
//! - the drain holds the `--complete` grant the run was started with;
//! - every merge or auto-merge attempt in the task's history is matched by
//!   unsent proof, and at least one proof names the pull request: a sent or
//!   ambiguous attempt is a person's to check;
//! - the latest reset those proofs record, plus the run's jitter, has passed;
//! - fewer than [`RECOVERY_CEILING`] automatic recoveries resumed the pull
//!   request before.
//!
//! Recoveries are staggered so drains waking at one reset do not spend the
//! fresh window in a burst. A pass resumes at most one leaf, the oldest held
//! first, and only [`RECOVERY_SPACING`] plus that leaf's jitter after the
//! workspace's last automatic recovery. Right before it resumes one, it
//! re-reads the host's shared GitHub quota record and waits while the record
//! reports the bucket exhausted. Each recovery is recorded in task history as
//! [`PR_MERGE_QUOTA_RECOVERED_EVENT`], naming the reset and the attempt.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_store::contract::JobRunQuery;
use orbit_tools::github_quota::SharedReset;
use orbit_types::task::{NO_AUTO_APPROVE_TAG, NO_DRAIN_TAG, Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    self, DeliveryRefusal, JobRun, JobRunState, current_completion_hold,
    pr_completion_has_merge_provenance, pr_completion_mutation_attempts,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Duration;

use super::scan::{delivery_candidate_tasks, newest_own_delivery_leaf};
use crate::OrbitRuntime;
use crate::app::run::AdoptionAuthority;
use crate::app::run::held_refusal;
use crate::app::task;
use crate::app::task::{EngineHostPort, SYSTEM_ACTOR_LABEL};
use crate::runtime::Stored;
use crate::runtime::run_input::carried_task_ids;

/// Task history event recording one automatic merge-quota recovery.
pub(crate) const PR_MERGE_QUOTA_RECOVERED_EVENT: &str = "pr_merge_quota_recovered";

/// The least time between two automatic recoveries in a workspace, before
/// the next leaf's jitter.
const RECOVERY_SPACING: Duration = Duration::from_secs(60);

/// The upper bound of the per-run jitter added to a reset and to the spacing.
const RECOVERY_JITTER_MS: u64 = 15_000;

/// Automatic recoveries of one pull request before it is left to an
/// operator.
const RECOVERY_CEILING: usize = 3;

#[cfg(feature = "test-support")]
thread_local! {
    static RECOVERY_TIME: std::cell::Cell<Option<DateTime<Utc>>> =
        const { std::cell::Cell::new(None) };
}

/// Run merge-quota recovery passes on this thread at `now`, restoring the
/// previous time on return or unwind. Other threads keep the real clock, and
/// a resumed completion still reads the real clock for its reset.
#[cfg(feature = "test-support")]
pub fn with_merge_quota_recovery_time<T>(now: DateTime<Utc>, operation: impl FnOnce() -> T) -> T {
    struct Restore(Option<DateTime<Utc>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            RECOVERY_TIME.set(self.0);
        }
    }
    let _restore = Restore(RECOVERY_TIME.replace(Some(now)));
    operation()
}

fn recovery_now() -> DateTime<Utc> {
    #[cfg(feature = "test-support")]
    if let Some(now) = RECOVERY_TIME.get() {
        return now;
    }
    Utc::now()
}

/// One automatic recovery, as recorded in the task's history.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecoveryRecord {
    pr_number: String,
    source_run_id: String,
    resumed_run_id: String,
    /// The quota buckets the unsent proofs named.
    resources: Vec<String>,
    /// The latest recorded reset, in Unix seconds.
    reset_epoch_seconds: u64,
    /// The same reset, as an RFC 3339 time.
    reset_at: String,
    /// This recovery's ordinal for the pull request, from 1.
    attempt: usize,
    drain_run_id: String,
}

/// A held leaf that passed every per-candidate rule.
struct Ready {
    task_id: String,
    pr_number: String,
    run: JobRun,
    resources: Vec<String>,
    reset: u64,
    attempt: usize,
}

type Refusal = (&'static str, String);

/// Resume at most one delivery held as `delivery_merge_quota_unsent` whose
/// reset has passed, within `authority` and `budget` free leaf slots.
/// Returns the recovery started and the candidates left alone. Never fails.
pub(crate) fn recover_merge_quota_holds(
    rt: &OrbitRuntime,
    authority: &AdoptionAuthority<'_>,
    budget: usize,
) -> Value {
    if rt.is_write_free() {
        return json!({ "started": [], "skipped": [], "hold_reason": "write_free" });
    }
    let now = recovery_now();
    let tasks =
        match delivery_candidate_tasks(rt, vec![JobRunState::Held], vec![TaskStatus::Review]) {
            Ok(tasks) => tasks,
            Err(error) => {
                return json!({
                    "started": [],
                    "skipped": [],
                    "pass_error": format!("list tasks: {error}"),
                });
            }
        };
    let mut skipped = Vec::new();
    let mut candidates = Vec::new();
    for task in tasks
        .into_iter()
        .filter(|task| task.status == TaskStatus::Review)
    {
        let Some(pr_number) = task.github_pr_number().map(str::to_string) else {
            continue;
        };
        match held_quota_leaf(rt.stored(), &task.id) {
            Ok(Some(run)) => candidates.push((task, pr_number, run)),
            Ok(None) => {}
            Err(error) => skipped.push(skip_entry(
                &task.id,
                None,
                Some(&pr_number),
                (
                    "store_unreadable",
                    format!("read the task's delivery leaves: {error}"),
                ),
            )),
        }
    }
    // Oldest hold first.
    candidates.sort_by(|(_, _, left), (_, _, right)| {
        left.finished_at
            .cmp(&right.finished_at)
            .then_with(|| left.run_id.cmp(&right.run_id))
    });
    let mut ready = Vec::new();
    for (task, pr_number, run) in candidates {
        match admit(rt, &task, &pr_number, run, authority, now) {
            Ok(candidate) => ready.push(candidate),
            Err((run_id, refusal)) => skipped.push(skip_entry(
                &task.id,
                Some(&run_id),
                Some(&pr_number),
                refusal,
            )),
        }
    }
    let mut started = Vec::new();
    let mut queue = ready.into_iter();
    if let Some(first) = queue.next() {
        match start_recovery(rt, authority, budget, now, &first) {
            Ok(entry) => started.push(entry),
            Err(refusal) => skipped.push(ready_skip(&first, refusal)),
        }
    }
    for waiting in queue {
        skipped.push(ready_skip(
            &waiting,
            (
                "merge_quota_staggered",
                "one held merge is recovered per pass, oldest first; this one waits for a \
                 later pass"
                    .to_string(),
            ),
        ));
    }
    json!({ "started": started, "skipped": skipped })
}

/// The newest own delivery leaf of `task_id`, with its steps, when it is held
/// as `delivery_merge_quota_unsent`.
fn held_quota_leaf(rt: &Stored, task_id: &str) -> Result<Option<JobRun>, OrbitError> {
    let Some(leaf) = newest_own_delivery_leaf(rt, task_id)? else {
        return Ok(None);
    };
    if leaf.state != JobRunState::Held {
        return Ok(None);
    }
    let Some(run) = rt.stores().jobs().get_job_run(&leaf.run_id)? else {
        return Ok(None);
    };
    Ok((held_refusal(&run) == Some(DeliveryRefusal::MergeQuotaUnsent)).then_some(run))
}

/// The per-candidate rules of the module documentation, in order.
fn admit(
    rt: &OrbitRuntime,
    task: &Task,
    pr_number: &str,
    run: JobRun,
    authority: &AdoptionAuthority<'_>,
    now: DateTime<Utc>,
) -> Result<Ready, (String, Refusal)> {
    let refuse = |reason: &'static str, detail: String| (run.run_id.clone(), (reason, detail));
    let input = run.input.clone().unwrap_or(Value::Null);
    if input.get("claimed").and_then(Value::as_bool) == Some(true)
        || !rt.stored().task_run_is_local(task)
    {
        return Err(refuse(
            "claimed_execution",
            "the task's delivery is bound to a claimed execution".to_string(),
        ));
    }
    if task.tags.iter().any(|tag| tag == NO_DRAIN_TAG) {
        return Err(refuse(
            "task_hold",
            format!("the task is tagged {NO_DRAIN_TAG}; an operator resumes its delivery"),
        ));
    }
    if task.tags.iter().any(|tag| tag == NO_AUTO_APPROVE_TAG) {
        return Err(refuse(
            "opted_out",
            format!("the task is tagged {NO_AUTO_APPROVE_TAG}; a person decides its delivery"),
        ));
    }
    let history = task::get_task_history(rt.stored(), &task.id)
        .map_err(|error| refuse("store_unreadable", format!("read the history: {error}")))?;
    if let Some(hold) = current_completion_hold(task.status, &history) {
        return Err(refuse(
            "completion_held",
            format!("a completion.hold rule keeps the task in review for a person ({hold})"),
        ));
    }
    if let Some(live) = task::live_task_delivery(rt.stored(), task) {
        return Err(refuse("live_run", live));
    }
    match crate::app::run::is_claimed_execution(rt.stored(), &run.run_id) {
        Ok(false) => {}
        Ok(true) => {
            return Err(refuse(
                "claimed_execution",
                "a claimed leaf's release keeps its pull request for the task's next claim"
                    .to_string(),
            ));
        }
        Err(error) => {
            return Err(refuse(
                "store_unreadable",
                format!("read the run's claim: {error}"),
            ));
        }
    }
    if input.get("completion").and_then(Value::as_str) == Some("done") && !authority.completion_done
    {
        return Err(refuse(
            "authority",
            "the run was started with --complete; this drain was not".to_string(),
        ));
    }
    if pr_completion_has_merge_provenance(&history) {
        return Err(refuse(
            "merge_maybe_sent",
            "a merge or auto-merge attempt in the task's history has no proof that it was never \
             sent, so it may have reached GitHub; a person checks the pull request"
                .to_string(),
        ));
    }
    let proofs: Vec<_> = pr_completion_mutation_attempts(&history)
        .filter_map(|(_, proof)| proof)
        .filter(|proof| proof.pr_number == pr_number)
        .collect();
    let Some(reset) = proofs.iter().map(|proof| proof.reset_epoch_seconds).max() else {
        return Err(refuse(
            "no_unsent_proof",
            format!("no recorded proof shows that the held merge of #{pr_number} was never sent"),
        ));
    };
    let resources: Vec<String> = proofs
        .iter()
        .map(|proof| proof.resource.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let earlier = recoveries(&history, pr_number);
    if earlier >= RECOVERY_CEILING {
        return Err(refuse(
            "merge_quota_recovery_ceiling",
            format!(
                "#{pr_number} was recovered automatically {earlier} times, the ceiling of \
                 {RECOVERY_CEILING}; resume it with `orbit job resume {}`",
                run.run_id
            ),
        ));
    }
    let eligible = epoch(reset) + jitter(&run.run_id);
    if now < eligible {
        return Err(refuse(
            "quota_reset_pending",
            format!(
                "its merge was refused on the local GitHub `{}` quota until {}; it is resumed no \
                 earlier than {}",
                resources.join("`, `"),
                epoch(reset).to_rfc3339(),
                eligible.to_rfc3339()
            ),
        ));
    }
    Ok(Ready {
        task_id: task.id.clone(),
        pr_number: pr_number.to_string(),
        run,
        resources,
        reset,
        attempt: earlier + 1,
    })
}

/// Resume `ready` when the pass's capacity, the workspace spacing and the
/// shared quota record allow it, and record the recovery.
fn start_recovery(
    rt: &OrbitRuntime,
    authority: &AdoptionAuthority<'_>,
    budget: usize,
    now: DateTime<Utc>,
    ready: &Ready,
) -> Result<Value, Refusal> {
    if rt.resource_admission().throttle.is_some() {
        return Err((
            "resource_throttled",
            "host resource pressure holds this pass".to_string(),
        ));
    }
    if budget == 0 {
        return Err((
            "no_capacity",
            "no free leaf slot remains after adoption".to_string(),
        ));
    }
    let last = last_recovery_at(rt.stored(), now).map_err(|error| {
        (
            "store_unreadable",
            format!("read the recent automatic recoveries: {error}"),
        )
    })?;
    if let Some(last) = last {
        let next = last + to_chrono(RECOVERY_SPACING) + jitter(&ready.run.run_id);
        if now < next {
            return Err((
                "merge_quota_staggered",
                format!(
                    "the last automatic merge-quota recovery started at {}; the next starts no \
                     earlier than {}",
                    last.to_rfc3339(),
                    next.to_rfc3339()
                ),
            ));
        }
    }
    let resources: Vec<&str> = ready.resources.iter().map(String::as_str).collect();
    let repo_root = rt.base().paths().repo_root.clone();
    match orbit_engine::shared_github_quota_reset(rt.env(), &repo_root, &resources) {
        Ok(SharedReset::Guarded(Some(reset))) => {
            return Err((
                "quota_exhausted",
                format!(
                    "the host's shared GitHub quota record reports `{}` exhausted until {}",
                    resources.join("`, `"),
                    epoch(reset).to_rfc3339()
                ),
            ));
        }
        Ok(SharedReset::Guarded(None) | SharedReset::Unguarded) => {}
        Err(error) => {
            return Err((
                "quota_unreadable",
                format!("read the host's shared GitHub quota record: {error}"),
            ));
        }
    }
    let invoke = crate::app::run::submit_resume_run(
        rt,
        &ready.run.run_id,
        Some(authority.drain_run_id),
        None,
    )
    .map_err(|error| ("resume_failed", error.to_string()))?;
    let record = RecoveryRecord {
        pr_number: ready.pr_number.clone(),
        source_run_id: ready.run.run_id.clone(),
        resumed_run_id: invoke.run_id.clone(),
        resources: ready.resources.clone(),
        reset_epoch_seconds: ready.reset,
        reset_at: epoch(ready.reset).to_rfc3339(),
        attempt: ready.attempt,
        drain_run_id: authority.drain_run_id.to_string(),
    };
    record_recovery(rt, &ready.task_id, &record, now);
    tracing::info!(
        target: "orbit.core.drain",
        source_run_id = %record.source_run_id,
        resumed_run_id = %record.resumed_run_id,
        task_id = %ready.task_id,
        pr = %record.pr_number,
        reset_at = %record.reset_at,
        attempt = record.attempt,
        drain_run_id = authority.drain_run_id,
        "resumed a merge the local GitHub quota held after its reset",
    );
    Ok(json!({
        "task_id": ready.task_id,
        "source_run_id": record.source_run_id,
        "resumed_run_id": record.resumed_run_id,
        "pr_number": record.pr_number,
        "reset_at": record.reset_at,
        "attempt": record.attempt,
    }))
}

/// Record `record` in the task's history at `at`. A lost record is logged:
/// the spacing and ceiling then undercount, and completion's own quota and
/// landing gates still bound the resumed run.
fn record_recovery(rt: &OrbitRuntime, task_id: &str, record: &RecoveryRecord, at: DateTime<Utc>) {
    let result = serde_json::to_string(record)
        .map_err(|error| OrbitError::Execution(error.to_string()))
        .and_then(|note| {
            rt.engine_host()
                .apply_task_automation_update(
                    task_id,
                    TaskAutomationUpdate {
                        append_history: vec![
                            TaskHistoryEntry::new(
                                at,
                                SYSTEM_ACTOR_LABEL,
                                PR_MERGE_QUOTA_RECOVERED_EVENT,
                            )
                            .with_note(Some(note)),
                        ],
                        ..TaskAutomationUpdate::default()
                    },
                )
                .map(|_| ())
        });
    if let Err(error) = result {
        tracing::warn!(
            target: "orbit.core.drain",
            task_id = %task_id,
            resumed_run_id = %record.resumed_run_id,
            error = %error,
            "could not record the merge-quota recovery in task history",
        );
    }
}

/// Every automatic recovery recorded in `history`.
fn recovery_records(
    history: &[TaskHistoryEntry],
) -> impl Iterator<Item = (&TaskHistoryEntry, RecoveryRecord)> {
    history
        .iter()
        .filter(|entry| entry.event == PR_MERGE_QUOTA_RECOVERED_EVENT)
        .filter_map(|entry| {
            serde_json::from_str::<RecoveryRecord>(entry.note.as_deref()?)
                .ok()
                .map(|record| (entry, record))
        })
}

/// How many automatic recoveries resumed `pr_number` before.
fn recoveries(history: &[TaskHistoryEntry], pr_number: &str) -> usize {
    recovery_records(history)
        .filter(|(_, record)| record.pr_number == pr_number)
        .count()
}

/// When the workspace's last automatic recovery started, read from the tasks
/// of the delivery resumes created within the spacing window. A recovered
/// task may have landed since, so the candidates' own history is not enough.
fn last_recovery_at(rt: &Stored, now: DateTime<Utc>) -> Result<Option<DateTime<Utc>>, OrbitError> {
    let window = to_chrono(RECOVERY_SPACING)
        + chrono::Duration::milliseconds(i64::try_from(RECOVERY_JITTER_MS).unwrap_or(i64::MAX));
    let resumed: Vec<JobRun> = rt
        .stores()
        .jobs()
        .list_job_runs_filtered(&JobRunQuery {
            job_id: Some(workflow::TASK_PR_PIPELINE_JOB.to_string()),
            created_since: Some(now.min(Utc::now()) - window),
            include_steps: false,
            input_keys: Some(&["task_ids", "task_id"]),
            ..JobRunQuery::default()
        })?
        .into_iter()
        .filter(|run| run.retry_source_run_id.is_some())
        .collect();
    let mut tasks = BTreeSet::new();
    for run in &resumed {
        tasks.extend(run.input.as_ref().map(carried_task_ids).unwrap_or_default());
    }
    let mut last = None;
    for task_id in tasks {
        let history = task::get_task_history(rt, &task_id)?;
        last = recovery_records(&history)
            .filter(|(_, record)| {
                resumed
                    .iter()
                    .any(|run| run.run_id == record.resumed_run_id)
            })
            .map(|(entry, _)| entry.at)
            .chain(last)
            .max();
    }
    Ok(last)
}

/// A deterministic per-run delay below [`RECOVERY_JITTER_MS`], so recoveries
/// of several held runs do not line up on one reset.
fn jitter(run_id: &str) -> chrono::Duration {
    // FNV-1a: stable across processes and releases.
    let hash = run_id
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    chrono::Duration::milliseconds(i64::try_from(hash % RECOVERY_JITTER_MS).unwrap_or(0))
}

fn epoch(seconds: u64) -> DateTime<Utc> {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

fn to_chrono(duration: Duration) -> chrono::Duration {
    chrono::Duration::from_std(duration).unwrap_or(chrono::Duration::MAX)
}

fn ready_skip(ready: &Ready, refusal: Refusal) -> Value {
    skip_entry(
        &ready.task_id,
        Some(&ready.run.run_id),
        Some(&ready.pr_number),
        refusal,
    )
}

fn skip_entry(
    task_id: &str,
    source_run_id: Option<&str>,
    pr_number: Option<&str>,
    (reason, detail): Refusal,
) -> Value {
    tracing::debug!(
        target: "orbit.core.drain",
        run_id = source_run_id,
        task_id = %task_id,
        reason,
        detail = %detail,
        "drain left a merge held on local GitHub quota alone",
    );
    json!({
        "task_id": task_id,
        "source_run_id": source_run_id,
        "pr_number": pr_number,
        "reason": reason,
        "detail": detail,
    })
}
