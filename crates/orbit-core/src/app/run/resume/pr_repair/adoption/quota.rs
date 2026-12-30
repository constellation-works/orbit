//! Recover the oldest eligible owner-local completion whose merge was
//! refused by the local quota guard before dispatch. The ordinary resume
//! path keeps the publication and rechecks all landing gates.

use chrono::{DateTime, TimeDelta, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::JobRunQuery;
use orbit_tools::github_quota::SharedReset;
use orbit_types::task::{NO_AUTO_APPROVE_TAG, NO_DRAIN_TAG, Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    self, DeliveryRefusal, JobRun, JobRunState, MergeQuotaRecoveryRecord, PrLedgerError,
    RunCompletion, current_completion_hold, is_claimed_run, pr_completion_has_merge_provenance,
    pr_completion_mutation_attempts, run_completion,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;

use super::scan::{delivery_candidate_tasks, newest_own_delivery_leaf};
use crate::app::run::is_claimed_execution;
use crate::app::run::read_run_state;
use crate::app::run::read_run_states_exact;
use crate::app::run::resume::{MergeQuotaRecovery, merge_quota_recovery_now};
use crate::app::run::task_port::active_review_deliveries;
use crate::app::run::{AdoptionAuthority, PipelineInvokeResult, held_refusal};
use crate::app::task::{self, SYSTEM_ACTOR_LABEL};
use crate::runtime::run_input::carried_task_ids;
use crate::runtime::{Host, Stored};

const RECOVERY_SPACING: TimeDelta = TimeDelta::seconds(60);

const RECOVERY_JITTER_MS: u32 = 15_000;

struct Ready {
    task_id: String,
    pr_number: String,
    run_id: String,
    batch_id: String,
    checkout: PathBuf,
    resources: BTreeSet<String>,
    reset: u64,
    reset_at: DateTime<Utc>,
    attempt: usize,
}

type SubmitRecovery<'a> =
    dyn FnMut(&str, MergeQuotaRecovery) -> Result<PipelineInvokeResult, OrbitError> + 'a;

type Refusal = (&'static str, String);

/// Resume at most one quota-held delivery within the drain's free slots.
pub(crate) fn recover_merge_quota_holds(
    rt: &Host,
    authority: &AdoptionAuthority<'_>,
    budget: usize,
    submit: &mut SubmitRecovery<'_>,
) -> Value {
    match recover(rt, authority, budget, merge_quota_recovery_now(), submit) {
        Ok(pass) => pass,
        Err(error) => json!({ "started": [], "skipped": [], "pass_error": error.to_string() }),
    }
}

fn recover(
    rt: &Host,
    authority: &AdoptionAuthority<'_>,
    budget: usize,
    now: DateTime<Utc>,
    submit: &mut SubmitRecovery<'_>,
) -> Result<Value, OrbitError> {
    let hold = if rt.stored().is_write_free() || rt.stored().task().held_by_owner() {
        Some("owner_only")
    } else if !authority.completion_done {
        Some("authority")
    } else if budget == 0 {
        Some("no_capacity")
    } else if rt.resource_admission().throttle.is_some() {
        Some("resource_throttled")
    } else {
        None
    };
    if let Some(reason) = hold {
        return Ok(json!({ "started": [], "skipped": [], "hold_reason": reason }));
    }

    let mut candidates = Vec::new();
    let mut skipped = Vec::new();
    for task in delivery_candidate_tasks(
        rt.stored(),
        vec![JobRunState::Held],
        vec![TaskStatus::Review],
    )? {
        let Some(pr) = task.github_pr_number() else {
            continue;
        };
        match held_quota_leaf(rt.stored(), &task.id) {
            Ok(Some(run)) => candidates.push((task, run)),
            Ok(None) => {}
            Err(error) => skipped.push(skip(&task.id, None, pr, unreadable(error))),
        }
    }
    candidates.sort_by(|(_, left), (_, right)| {
        left.recency_at()
            .cmp(&right.recency_at())
            .then_with(|| left.run_id.cmp(&right.run_id))
    });

    let mut started = Vec::new();
    let mut selected = false;
    for (task, run) in candidates {
        let Some(pr) = task.github_pr_number() else {
            continue;
        };
        let verdict = admit(rt.stored(), &task, &run, pr, now).and_then(|ready| {
            if selected {
                return Err(staggered("an older held merge was considered in this pass"));
            }
            if let Some(owner) = active_pr_owner(rt.stored(), pr).map_err(unreadable)? {
                return Err((
                    "live_pr",
                    format!("the pull request has an active delivery ({owner})"),
                ));
            }
            let result = start_recovery(rt.stored(), authority, now, ready, submit);
            // Respect the oldest recovery's quota and spacing. A local
            // resume refusal (such as a lost checkout) spends neither.
            selected = !matches!(result, Err(("resume_failed", _)));
            result
        });
        match verdict {
            Ok(entry) => started.push(entry),
            Err(refusal) => skipped.push(skip(&task.id, Some(&run.run_id), pr, refusal)),
        }
    }
    Ok(json!({ "started": started, "skipped": skipped }))
}

fn held_quota_leaf(rt: &Stored, task_id: &str) -> Result<Option<JobRun>, OrbitError> {
    let Some(leaf) = newest_own_delivery_leaf(rt, task_id)? else {
        return Ok(None);
    };
    if leaf.state != JobRunState::Held {
        return Ok(None);
    }
    Ok(rt
        .stores()
        .jobs()
        .get_job_run(&leaf.run_id)?
        .filter(|run| held_refusal(run) == Some(DeliveryRefusal::MergeQuotaUnsent)))
}

fn admit(
    rt: &Stored,
    task: &Task,
    run: &JobRun,
    pr: &str,
    now: DateTime<Utc>,
) -> Result<Ready, Refusal> {
    if task.status != TaskStatus::Review
        || task.hold.is_some()
        || task.tags.iter().any(|tag| tag == NO_DRAIN_TAG)
    {
        return Err((
            "task_hold",
            "the task is held or no longer in review".into(),
        ));
    }
    if task.tags.iter().any(|tag| tag == NO_AUTO_APPROVE_TAG) {
        return Err(("opted_out", "the task requires manual approval".into()));
    }
    if !rt.task_run_is_local(task)
        || run.input.as_ref().is_some_and(is_claimed_run)
        || is_claimed_execution(rt, run).map_err(unreadable)?
    {
        return Err((
            "claimed_execution",
            "the delivery is bound to a claim".into(),
        ));
    }
    if let Some(live) = task::live_task_delivery(rt, task) {
        return Err(("live_run", live));
    }
    if run
        .input
        .as_ref()
        .is_none_or(|input| run_completion(input) != Some(RunCompletion::Done))
    {
        return Err((
            "authority",
            "the held delivery lacks completion authority".into(),
        ));
    }

    let history = task::get_task_history(rt, &task.id).map_err(unreadable)?;
    if let Some(hold) = current_completion_hold(task.status, &history) {
        return Err((
            "completion_held",
            format!("the task requires manual completion ({hold})"),
        ));
    }
    if pr_completion_has_merge_provenance(&history) {
        return Err((
            "merge_maybe_sent",
            "a merge attempt has no matching unsent proof".into(),
        ));
    }

    let missing_publication = || {
        (
            "publication_unbound",
            "the checkpoint does not bind the task's current pull request to its worktree".into(),
        )
    };
    let state = read_run_state(rt, &run.run_id)
        .map_err(unreadable)?
        .ok_or_else(missing_publication)?;
    let worktree = &state.pipeline["worktree"];
    let batch = worktree["job_run_id"]
        .as_str()
        .ok_or_else(missing_publication)?;
    let checkout = worktree["workspace_path"]
        .as_str()
        .ok_or_else(missing_publication)?;
    if state.pipeline["pr_open"]["pr_number"].as_str() != Some(pr)
        || task.job_run_id.as_deref() != Some(batch)
    {
        return Err(missing_publication());
    }

    let proofs: Vec<_> = pr_completion_mutation_attempts(&history)
        .filter_map(|(_, proof)| {
            proof.filter(|proof| proof.pr_number == pr && proof.quota().is_some())
        })
        .collect();
    if !proofs.iter().any(|proof| proof.run_id == batch) {
        return Err((
            "no_unsent_proof",
            "the held publication has no matching unsent proof".into(),
        ));
    }
    let reset = proofs
        .iter()
        .filter_map(|proof| proof.quota())
        .map(|(_, reset)| reset)
        .max()
        .unwrap_or_default();
    let reset_at = i64::try_from(reset)
        .ok()
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .ok_or_else(|| ("invalid_reset", format!("invalid quota reset {reset}")))?;
    if now < reset_at {
        return Err((
            "quota_reset_pending",
            format!("the recorded reset is {reset_at}"),
        ));
    }

    let earlier = recovery_records(&history)
        .map_err(|error| unreadable(error.into()))?
        .iter()
        .filter(|(_, record)| record.pr_number == pr)
        .count();
    Ok(Ready {
        task_id: task.id.clone(),
        pr_number: pr.to_string(),
        run_id: run.run_id.clone(),
        batch_id: batch.to_string(),
        checkout: PathBuf::from(checkout),
        resources: proofs
            .iter()
            .filter_map(|proof| proof.quota())
            .map(|(resource, _)| resource.to_owned())
            .collect(),
        reset,
        reset_at,
        attempt: earlier + 1,
    })
}

fn start_recovery(
    rt: &Stored,
    authority: &AdoptionAuthority<'_>,
    now: DateTime<Utc>,
    ready: Ready,
    submit: &mut SubmitRecovery<'_>,
) -> Result<Value, Refusal> {
    let last = last_recovery_at(rt, now).map_err(unreadable)?;
    let earliest = last
        .map_or(ready.reset_at, |at| {
            ready.reset_at.max(at + RECOVERY_SPACING)
        })
        .checked_add_signed(jitter(&ready.run_id))
        .ok_or_else(|| ("invalid_reset", "quota reset and jitter overflowed".into()))?;
    if now < earliest {
        return Err(staggered(&format!(
            "the oldest recovery waits until {earliest}"
        )));
    }
    let resources: Vec<_> = ready.resources.iter().map(String::as_str).collect();
    if let SharedReset::Guarded(Some(reset)) =
        orbit_engine::shared_github_quota_reset(rt.base().env(), &ready.checkout, &resources)
            .map_err(|error| ("quota_unreadable", error.to_string()))?
    {
        return Err((
            "quota_exhausted",
            format!("the shared quota record reports exhaustion until {reset}"),
        ));
    }

    let task = task::get_task(rt, &ready.task_id).map_err(unreadable)?;
    if let Some(live) = task::live_task_delivery(rt, &task) {
        return Err(("live_run", live));
    }
    if let Some(owner) = active_pr_owner(rt, &ready.pr_number).map_err(unreadable)? {
        return Err((
            "live_pr",
            format!("the pull request has an active delivery ({owner})"),
        ));
    }
    let invoke = submit(
        &ready.run_id,
        MergeQuotaRecovery {
            task_id: ready.task_id.clone(),
            pr_number: ready.pr_number.clone(),
            reset_epoch_seconds: ready.reset,
            reset_at: ready.reset_at,
            batch_id: ready.batch_id,
            attempt: ready.attempt,
            drain_run_id: authority.drain_run_id.to_string(),
        },
    )
    .map_err(|error| ("resume_failed", error.to_string()))?;
    Ok(json!({
        "task_id": ready.task_id,
        "source_run_id": ready.run_id,
        "resumed_run_id": invoke.run_id,
        "pr_number": ready.pr_number,
        "reset_at": ready.reset_at,
        "attempt": ready.attempt,
    }))
}

/// A PR can be shared by more than one task. Check both live checkpoints and
/// their tasks' PR references, including a retry still waiting to start.
fn active_pr_owner(rt: &Stored, pr: &str) -> Result<Option<String>, OrbitError> {
    let runs = rt.stores().jobs().list_job_runs_filtered(&JobRunQuery {
        job_id: Some(workflow::TASK_PR_PIPELINE_JOB.to_string()),
        states: vec![
            JobRunState::Pending,
            JobRunState::Running,
            JobRunState::Retrying,
        ],
        include_steps: false,
        input_keys: Some(&[]),
        ..Default::default()
    })?;
    let ids: Vec<_> = runs.iter().map(|run| run.run_id.clone()).collect();
    for (id, state) in read_run_states_exact(rt, &ids)? {
        if state.is_some_and(|state| state.pipeline["pr_open"]["pr_number"].as_str() == Some(pr)) {
            return Ok(Some(id));
        }
    }
    let active = active_review_deliveries(rt)?;
    let tasks = task::list_task_metadata_for_ids(rt, &active)?;
    Ok(tasks
        .into_iter()
        .find(|task| task.github_pr_number() == Some(pr))
        .map(|task| task.id))
}

/// Every recovery `history` records and when. An unreadable one is an error:
/// dropping it would renumber the attempt and lift the spacing.
fn recovery_records(
    history: &[TaskHistoryEntry],
) -> Result<Vec<(DateTime<Utc>, MergeQuotaRecoveryRecord)>, PrLedgerError> {
    let mut records = Vec::new();
    for entry in history
        .iter()
        .filter(|entry| entry.by == SYSTEM_ACTOR_LABEL)
    {
        records.extend(
            MergeQuotaRecoveryRecord::from_ledger_entry(entry)?.map(|record| (entry.at, record)),
        );
    }
    Ok(records)
}

/// Include landed tasks in the spacing check by locating the recent resume
/// runs first. The audit is written before worker launch.
fn last_recovery_at(rt: &Stored, now: DateTime<Utc>) -> Result<Option<DateTime<Utc>>, OrbitError> {
    let query = JobRunQuery {
        job_id: Some(workflow::TASK_PR_PIPELINE_JOB.to_string()),
        include_steps: false,
        input_keys: Some(&["task_ids", "task_id"]),
        ..Default::default()
    };
    let jobs = rt.stores().jobs();
    let mut nearby = jobs.list_job_runs_filtered(&JobRunQuery {
        recency_since: Some(
            now.min(Utc::now())
                - RECOVERY_SPACING
                - TimeDelta::milliseconds(i64::from(RECOVERY_JITTER_MS)),
        ),
        ..query.clone()
    })?;
    // Admission can record the audit long after inserting a still-pending row.
    // Started and stopped rows already have a recency at or after dispatch.
    nearby.extend(jobs.list_job_runs_filtered(&JobRunQuery {
        state: Some(JobRunState::Pending),
        ..query
    })?);
    let resumed: Vec<_> = nearby
        .into_iter()
        .filter(|run| run.retry_source_run_id.is_some())
        .collect();
    let mut last = None;
    for task_id in carried_tasks(&resumed) {
        let history = task::get_task_history(rt, &task_id)?;
        last = recovery_records(&history)
            .map_err(|error| OrbitError::Store(format!("task {task_id}: {error}")))?
            .into_iter()
            .filter(|(_, record)| {
                resumed
                    .iter()
                    .any(|run| record.resumed_run_id == run.run_id)
            })
            .map(|(at, _)| at)
            .chain(last)
            .max();
    }
    Ok(last)
}

fn carried_tasks(runs: &[JobRun]) -> BTreeSet<String> {
    runs.iter()
        .filter_map(|run| run.input.as_ref())
        .flat_map(carried_task_ids)
        .filter(|id| orbit_types::task::is_valid_orb_task_id(id))
        .collect()
}

fn jitter(run_id: &str) -> TimeDelta {
    let hash = run_id.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    TimeDelta::milliseconds(i64::from(hash % RECOVERY_JITTER_MS))
}

fn unreadable(error: OrbitError) -> Refusal {
    ("store_unreadable", error.to_string())
}

fn staggered(detail: &str) -> Refusal {
    ("merge_quota_staggered", detail.into())
}

fn skip(task_id: &str, run_id: Option<&str>, pr: &str, (reason, detail): Refusal) -> Value {
    json!({
        "task_id": task_id,
        "source_run_id": run_id,
        "pr_number": pr,
        "reason": reason,
        "detail": detail,
    })
}
