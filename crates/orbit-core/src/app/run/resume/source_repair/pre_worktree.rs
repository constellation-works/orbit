//! Authenticate conclusively stopped pre-worktree `source_repair` failures and
//! preserve `completion_hold` continuity across them.
//!
//! When an operator `source_repair` run fails at `worktree_setup` before
//! creating any checkout, candidate, or PR handoff, the original publishing
//! run, branch, PR head, and candidate are completely untouched. This module
//! proves those invariants from the host run record, checkpoints, V2 audit
//! trail, and retained-candidate check so:
//! - future pre-worktree failures restore the task instead of stranding it in
//!   `in-progress` or dropping its `completion_hold`;
//! - already-exhausted pre-worktree failures can be recovered cleanly and
//!   retried with a fresh `request_key` within the existing PR repair budget
//!   without resetting that budget or weakening any lifecycle, pilot, review,
//!   live-writer, or publication guard.

use orbit_common::OrbitError;
use orbit_store::contract::V2AuditEventFilter;
use orbit_types::task::{Task, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::activity_job::{V2AuditEvent, V2AuditEventKind};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, FailureHandoffDecision, JobRun, JobRunState,
    SOURCE_REPAIR_KEY, SOURCE_REPAIR_LINKED, SOURCE_REPAIR_READMITTED, SourceRepairAdmission,
    SourceRepairLink, TASK_PR_PIPELINE_JOB, current_completion_hold, is_claimed_run,
    source_repair_authorizations, unresolved_source_repair_completion_hold,
};
use serde_json::Value;
use std::collections::BTreeSet;

use super::adoption_conflict::collect_step_ids;
use super::handoff::routes_failure_handoff;
use super::successor::PUBLICATION_KEYS;
use super::*;
use crate::app::run::get_job_run_backend;
use crate::app::run::read_run_state;
use crate::app::task;
use crate::app::task::RetainedCandidate;
use crate::runtime::{Run, list_v2_audit_events};

/// Task history status event written when a `source_repair` run fails before
/// `worktree_setup` creates a checkout and returns the task to its prior review
/// status (or `blocked`).
pub(crate) const SOURCE_REPAIR_PRE_WORKTREE_FAILED_EVENT: &str =
    "source_repair_pre_worktree_failed";

/// Task history status event written when a `source_repair` run is cancelled or
/// interrupted before `worktree_setup` creates a checkout and returns the task
/// to `review`.
pub(crate) const SOURCE_REPAIR_PRE_WORKTREE_STOPPED_EVENT: &str =
    "source_repair_pre_worktree_stopped";

/// Task history event written when an operator explicitly recovers an already-
/// stranded or cleared-`completion_hold` stopped `source_repair` attempt.
pub(in crate::app::run::resume::source_repair) const SOURCE_REPAIR_PRE_WORKTREE_RECOVERED_EVENT:
    &str = "source_repair_pre_worktree_recovered";

/// Authenticated identity of a conclusively stopped `source_repair` run that
/// stopped before `worktree_setup` completed, leaving zero checkout, candidate,
/// or PR handoff.
pub(in crate::app::run::resume::source_repair) struct VerifiedPreWorktreeFailure {
    pub(in crate::app::run::resume::source_repair) run_id: String,
    pub(in crate::app::run::resume::source_repair) source_run_id: String,
    pub(in crate::app::run::resume::source_repair) request_key: String,
    pub(in crate::app::run::resume::source_repair) branch: String,
    pub(in crate::app::run::resume::source_repair) head_sha: String,
    pub(in crate::app::run::resume::source_repair) pull_request: String,
    pub(in crate::app::run::resume::source_repair) pull_request_url: String,
}

/// Information required to restore a task when a `source_repair` run stops
/// before `worktree_setup` creates a checkout.
pub(crate) struct PreWorktreeStopRestoration {
    pub(crate) from_status: TaskStatus,
    pub(crate) prior_hold: Option<CompletionHold>,
}

/// Stopped `source_repair` run authenticated for explicit `recover` action.
pub(in crate::app::run::resume::source_repair) struct VerifiedRecoverableRepairStop {
    pub(in crate::app::run::resume::source_repair) run_id: String,
    pub(in crate::app::run::resume::source_repair) request_key: String,
    pub(in crate::app::run::resume::source_repair) pre_worktree: bool,
}

/// Prove that `run` is a conclusively stopped owner-local `source_repair` run
/// for `task` that failed (or timed out) before `worktree_setup` succeeded,
/// with zero checkout, zero candidate, zero handoff, and zero post-worktree
/// step starts. Used for same-head retry exemption; cancelled or interrupted
/// attempts keep their head reservation and are not exempted.
pub(in crate::app::run::resume::source_repair) fn authenticate_pre_worktree_source_repair_failure(
    rt: &Run,
    task: &Task,
    run: &JobRun,
) -> Result<VerifiedPreWorktreeFailure, OrbitError> {
    if !matches!(run.state, JobRunState::Failed | JobRunState::Timeout) {
        return Err(refuse(
            "pre-worktree failure must be a failed or timed-out owner-local pipeline run",
        ));
    }
    authenticate_pre_worktree_source_repair_stop_inner(rt, task, run, false)
}

pub(in crate::app::run::resume::source_repair) fn authenticate_pre_worktree_source_repair_stop(
    rt: &Run,
    task: &Task,
    run: &JobRun,
) -> Result<VerifiedPreWorktreeFailure, OrbitError> {
    authenticate_pre_worktree_source_repair_stop_inner(rt, task, run, false)
}

fn authenticate_pre_worktree_source_repair_stop_inner(
    rt: &Run,
    task: &Task,
    run: &JobRun,
    allow_self_finalizing: bool,
) -> Result<VerifiedPreWorktreeFailure, OrbitError> {
    let id = run.run_id.as_str();
    let local = rt
        .stored()
        .automation_machine_identity()
        .ok_or_else(|| refuse("local machine identity unavailable"))?;
    let stopped_or_self_finalizing = run_finished_and_owner_stopped(run)
        || (allow_self_finalizing
            && run.finished_at.is_some()
            && run.pid == Some(std::process::id()));
    if !matches!(
        run.state,
        JobRunState::Failed
            | JobRunState::Timeout
            | JobRunState::Cancelled
            | JobRunState::Interrupted
    ) || !stopped_or_self_finalizing
        || run.job_id != TASK_PR_PIPELINE_JOB
        || run
            .executed_on
            .as_ref()
            .is_none_or(|origin| origin.machine_id != local)
        || rt
            .stored()
            .stores()
            .jobs()
            .local_pull_for_run(id)?
            .is_some()
    {
        return Err(refuse(
            "pre-worktree failure must be a conclusively stopped owner-local pipeline run",
        ));
    }
    let input = run
        .input
        .as_ref()
        .ok_or_else(|| refuse("pre-worktree failure is missing run input"))?;
    if is_claimed_run(input) || carried_task_ids(input) != BTreeSet::from([task.id.clone()]) {
        return Err(refuse(
            "pre-worktree failure must be an unclaimed single-task run",
        ));
    }
    let admission: SourceRepairAdmission = serde_json::from_value(
        input
            .get(SOURCE_REPAIR_KEY)
            .cloned()
            .ok_or_else(|| refuse("pre-worktree failure is not an operator source-repair run"))?,
    )
    .map_err(|err| refuse(format!("unreadable source-repair admission: {err}")))?;
    if admission.binding.task_id != task.id
        || run.retry_source_run_id.as_deref() != Some(admission.binding.source_run_id.as_str())
    {
        return Err(refuse(
            "pre-worktree failure source-repair admission disagrees with task or source run",
        ));
    }

    let task_history = task::get_task_history(rt.stored(), &task.id)?;
    let expected_digest = digest(&admission)?;
    let authorizations =
        source_repair_authorizations(&task_history).map_err(|err| refuse(err.to_string()))?;
    if !authorizations.iter().any(|record| {
        record.request_key == admission.request_key
            && digest(record).ok() == Some(expected_digest.clone())
    }) {
        return Err(refuse(
            "pre-worktree failure lacks matching durable source-repair reservation",
        ));
    }
    let linked = task_history.iter().any(|entry| {
        entry.event == SOURCE_REPAIR_LINKED
            && entry.by == "system"
            && SourceRepairLink::from_history_entry(entry)
                .is_ok_and(|link| link.request_key == admission.request_key && link.run_id == id)
    });
    if !linked {
        return Err(refuse(
            "pre-worktree failure lacks matching durable source-repair link",
        ));
    }

    let definition = source_repair_definition(rt.host(), run)?;
    let worktree_index = definition
        .steps
        .iter()
        .position(|step| {
            step.id == "worktree" && step.deterministic_action() == Some("worktree_setup")
        })
        .ok_or_else(|| refuse("pre-worktree failure definition lacks worktree_setup step"))?;

    let mut later_step_ids = BTreeSet::new();
    for step in &definition.steps[worktree_index + 1..] {
        collect_step_ids(step, &mut later_step_ids);
    }

    let mut no_candidate_handoff = false;
    if let Some(state) = read_run_state(rt.stored(), id)? {
        if state.run_id != id || state.job_id != run.job_id {
            return Err(refuse("pre-worktree failure checkpoint identity mismatch"));
        }
        if state.pipeline.get("worktree").is_some_and(|v| !v.is_null())
            || state
                .pipeline
                .get("resume_candidate")
                .is_some_and(|v| !v.is_null())
            || PUBLICATION_KEYS
                .iter()
                .any(|key| state.pipeline.get(key).is_some_and(|v| !v.is_null()))
            || later_step_ids
                .iter()
                .any(|key| state.pipeline.get(key).is_some_and(|v| !v.is_null()))
        {
            return Err(refuse(
                "failed repair run recorded worktree or post-worktree checkpoints",
            ));
        }
        if !matches!(
            state.step_states.get(&(worktree_index as u32)),
            None | Some(JobRunState::Failed)
        ) || state
            .step_states
            .keys()
            .any(|index| *index as usize > worktree_index)
        {
            return Err(refuse(
                "failed repair run progressed at or past worktree_setup",
            ));
        }
        if let Some(checkpoint) = state.failure_activity_checkpoint.as_ref() {
            if !routes_failure_handoff(&definition, checkpoint)
                || FailureHandoffDecision::from_output(&checkpoint.output)
                    != Some(FailureHandoffDecision::NoCandidate)
                || checkpoint.output.get("task_id").and_then(Value::as_str)
                    != Some(task.id.as_str())
                || checkpoint
                    .output
                    .get("handoff_run_id")
                    .and_then(Value::as_str)
                    != Some(id)
            {
                return Err(refuse(
                    "failed repair run recorded a non-empty failure handoff",
                ));
            }
            no_candidate_handoff = true;
        }
    }

    if run.state == JobRunState::Failed
        && !run
            .steps
            .iter()
            .any(|step| step.state == JobRunState::Failed)
    {
        return Err(refuse("failed repair run has no recorded failure step"));
    }
    if run.steps.iter().any(|step| {
        (step.target_id == "worktree" && step.state == JobRunState::Success)
            || later_step_ids.contains(step.target_id.as_str())
            || PUBLICATION_KEYS.contains(&step.target_id.as_str())
    }) {
        return Err(refuse(
            "failed repair run recorded worktree success or post-worktree step rows",
        ));
    }

    let rows = list_v2_audit_events(
        rt.stored(),
        V2AuditEventFilter {
            workspace_id: rt.base().workspace_id()?,
            run_id: Some(id.into()),
            source: Some("v2_envelope".into()),
            body_kinds: vec!["step_started".into()],
            limit: Some(257),
            ..Default::default()
        },
    )?;
    if rows.len() > 256 {
        return Err(refuse(
            "pre-worktree failure audit exceeds the bounded inspection window",
        ));
    }
    for row in rows {
        let event: V2AuditEvent = serde_json::from_str(&row.payload_json)
            .map_err(|err| refuse(format!("pre-worktree failure audit is unreadable: {err}")))?;
        if let V2AuditEventKind::StepStarted { step_id } = event.kind {
            let allowed =
                step_id == "worktree" || (no_candidate_handoff && step_id == "pr_failure_handoff");
            if !allowed {
                return Err(refuse(format!(
                    "failed repair run started post-worktree step '{step_id}'"
                )));
            }
        }
    }

    if !matches!(
        task::retained_candidate(rt, task, Some(id), Some(run)),
        RetainedCandidate::Absent { .. }
    ) {
        return Err(refuse(
            "failed repair run left a retained worktree or candidate on disk",
        ));
    }

    Ok(VerifiedPreWorktreeFailure {
        run_id: id.to_string(),
        source_run_id: admission.binding.source_run_id,
        request_key: admission.request_key,
        branch: admission.binding.branch,
        head_sha: admission.binding.head_sha,
        pull_request: admission.binding.pull_request,
        pull_request_url: admission.binding.pull_request_url,
    })
}

/// Authenticate a conclusively stopped `source_repair` run for `source_run_id`
/// for explicit `recover`: either an authenticated pre-worktree stop, or a
/// post-worktree stopped (`failed`/`timeout`/`cancelled`/`interrupted`) repair
/// run that did not publish a replacement head to the PR (`push` and
/// `promote_tasks` did not succeed).
pub(in crate::app::run::resume::source_repair) fn latest_recoverable_repair_stop_for_source(
    rt: &Run,
    task: &Task,
    source_run_id: &str,
) -> Result<Option<VerifiedRecoverableRepairStop>, OrbitError> {
    if let Some(pre) = latest_pre_worktree_failed_repair_for_source(rt, task, source_run_id)? {
        return Ok(Some(VerifiedRecoverableRepairStop {
            run_id: pre.run_id,
            request_key: pre.request_key,
            pre_worktree: true,
        }));
    }
    let task_history = task::get_task_history(rt.stored(), &task.id)?;
    let local = rt
        .stored()
        .automation_machine_identity()
        .ok_or_else(|| refuse("local machine identity unavailable"))?;
    for entry in task_history
        .iter()
        .rev()
        .filter(|entry| entry.event == SOURCE_REPAIR_LINKED && entry.by == "system")
    {
        let Ok(link) = SourceRepairLink::from_history_entry(entry) else {
            continue;
        };
        let Some(run) = get_job_run_backend(rt.stored(), &link.run_id)? else {
            continue;
        };
        if run.retry_source_run_id.as_deref() != Some(source_run_id) {
            continue;
        }
        if !matches!(
            run.state,
            JobRunState::Failed
                | JobRunState::Timeout
                | JobRunState::Cancelled
                | JobRunState::Interrupted
        ) || !run_finished_and_owner_stopped(&run)
            || run.job_id != TASK_PR_PIPELINE_JOB
            || run
                .executed_on
                .as_ref()
                .is_none_or(|origin| origin.machine_id != local)
        {
            continue;
        }
        let Some(input) = run.input.as_ref() else {
            continue;
        };
        if is_claimed_run(input) || carried_task_ids(input) != BTreeSet::from([task.id.clone()]) {
            continue;
        }
        let Ok(admission) = serde_json::from_value::<SourceRepairAdmission>(
            input.get(SOURCE_REPAIR_KEY).cloned().unwrap_or(Value::Null),
        ) else {
            continue;
        };
        if admission.binding.task_id != task.id
            || admission.binding.source_run_id != source_run_id
            || admission.request_key != link.request_key
        {
            continue;
        }
        // Only recover a post-worktree stop if it never published a replacement
        // head or opened/promoted a replacement pull request.
        let published = rt
            .stored()
            .stores()
            .jobs()
            .local_pull_for_run(&run.run_id)?
            .is_some()
            || run.steps.iter().any(|step| {
                PUBLICATION_KEYS.contains(&step.target_id.as_str())
                    || matches!(
                        step.target_id.as_str(),
                        "landing_push" | "git_push" | "pr_promote" | "pr_complete"
                    )
            })
            || read_run_state(rt.stored(), &run.run_id)?.is_some_and(|state| {
                PUBLICATION_KEYS
                    .iter()
                    .chain(std::iter::once(&"landing_push"))
                    .any(|key| state.pipeline.get(*key).is_some_and(|v| !v.is_null()))
            });
        if published {
            continue;
        }
        return Ok(Some(VerifiedRecoverableRepairStop {
            run_id: run.run_id,
            request_key: link.request_key,
            pre_worktree: false,
        }));
    }
    Ok(None)
}

/// Whether an existing `source_repair` reservation on `(PR, head)` ended in an
/// authenticated pre-worktree failure (zero checkout, candidate, or handoff),
/// so a fresh `request_key` may be reserved on the unchanged head while keeping
/// the failed attempt charged against the PR repair budget.
pub(in crate::app::run::resume::source_repair) fn reservation_ended_in_pre_worktree_failure(
    rt: &Run,
    task: &Task,
    record: &SourceRepairAdmission,
) -> Result<bool, OrbitError> {
    let Some(run) = source_repair_linked_run(
        rt.stored(),
        &task.id,
        &record.binding.source_run_id,
        &record.request_key,
    )?
    else {
        return Ok(false);
    };
    let Ok(verified) = authenticate_pre_worktree_source_repair_failure(rt, task, &run) else {
        return Ok(false);
    };
    Ok(verified.source_run_id == record.binding.source_run_id
        && verified.request_key == record.request_key
        && verified.pull_request == record.binding.pull_request
        && verified.pull_request_url == record.binding.pull_request_url
        && verified.head_sha == record.binding.head_sha
        && verified.branch == record.binding.branch)
}

/// The most recent authenticated pre-worktree stopped `source_repair` run for
/// `source_run_id` recorded on `task`, if any (including `failed`, `timeout`,
/// `cancelled`, or `interrupted` pre-worktree stops eligible for `recover`).
pub(in crate::app::run::resume::source_repair) fn latest_pre_worktree_failed_repair_for_source(
    rt: &Run,
    task: &Task,
    source_run_id: &str,
) -> Result<Option<VerifiedPreWorktreeFailure>, OrbitError> {
    let task_history = task::get_task_history(rt.stored(), &task.id)?;
    let links: Vec<SourceRepairLink> = task_history
        .iter()
        .rev()
        .filter(|entry| entry.event == SOURCE_REPAIR_LINKED && entry.by == "system")
        .filter_map(|entry| SourceRepairLink::from_history_entry(entry).ok())
        .collect();
    for link in links {
        let Some(run) = get_job_run_backend(rt.stored(), &link.run_id)? else {
            continue;
        };
        if run.retry_source_run_id.as_deref() != Some(source_run_id) {
            continue;
        }
        if let Ok(verified) =
            authenticate_pre_worktree_source_repair_stop_inner(rt, task, &run, false)
        {
            return Ok(Some(verified));
        }
    }
    Ok(None)
}

/// The effective [`SourceRepairAdmission`] authenticating
/// `candidate_run_id` for `retry_source_run_id` after the task's latest
/// `source_repair_readmitted` transition, if any.
fn linked_source_repair_authorization(
    history: &[TaskHistoryEntry],
    retry_source_run_id: &str,
    candidate_run_id: &str,
) -> Option<SourceRepairAdmission> {
    let (readmit_index, readmit_entry) = history
        .iter()
        .enumerate()
        .rev()
        .find(|(_, entry)| entry.to_status.is_some())?;
    if readmit_entry.event != SOURCE_REPAIR_READMITTED
        || readmit_entry.to_status != Some(TaskStatus::InProgress)
    {
        return None;
    }
    let link = history[readmit_index + 1..]
        .iter()
        .rev()
        .find(|entry| entry.event == SOURCE_REPAIR_LINKED && entry.by == "system")
        .and_then(|entry| SourceRepairLink::from_history_entry(entry).ok())?;
    if link.run_id != candidate_run_id {
        return None;
    }
    let authorizations = source_repair_authorizations(history).ok()?;
    authorizations.into_iter().rev().find(|record| {
        record.request_key == link.request_key
            && record.binding.source_run_id == retry_source_run_id
    })
}

/// Whether `candidate_run_id` is coupled to an `in-progress` task via the
/// latest `source_repair_readmitted` transition and a subsequent
/// `source_repair_linked` entry whose authorization targets
/// `retry_source_run_id` and accepts `task_owner_run_id` (`task.job_run_id`),
/// even though `worktree_setup` stopped before updating `task.job_run_id`.
///
/// Accepts the direct publisher binding (`task_owner_run_id ==
/// retry_source_run_id`), a superseded or kept-inline stopped successor
/// (`binding.superseded.run_id`), a resumed source's checkpoint owner
/// (`binding.checkpoint_owner.run_id`), or a `retry_source_run_id` ancestor of
/// `retry_source_run_id` (covering held completion-retry successors and
/// resumed sources).
pub(crate) fn is_source_repair_linked_coupling(
    rt: &crate::runtime::Stored,
    history: &[TaskHistoryEntry],
    task_owner_run_id: &str,
    retry_source_run_id: &str,
    candidate_run_id: &str,
) -> Result<bool, OrbitError> {
    let Some(admission) =
        linked_source_repair_authorization(history, retry_source_run_id, candidate_run_id)
    else {
        return Ok(false);
    };
    if task_owner_run_id == admission.binding.source_run_id
        || admission
            .binding
            .superseded
            .as_ref()
            .is_some_and(|successor| successor.run_id == task_owner_run_id)
        || admission
            .binding
            .checkpoint_owner
            .as_ref()
            .is_some_and(|owner| owner.run_id == task_owner_run_id)
    {
        return Ok(true);
    }
    let mut cursor = Some(admission.binding.source_run_id);
    let mut seen = BTreeSet::new();
    for _ in 0..super::observation::MAX_HELD_RETRY_HOPS {
        let Some(current_id) = cursor else {
            return Ok(false);
        };
        if !seen.insert(current_id.clone()) {
            return Ok(false);
        }
        let Some(current) = get_job_run_backend(rt, &current_id)? else {
            return Ok(false);
        };
        if current.job_id != TASK_PR_PIPELINE_JOB {
            return Ok(false);
        }
        let Some(parent_id) = current.retry_source_run_id else {
            return Ok(false);
        };
        if parent_id == task_owner_run_id {
            return Ok(true);
        }
        cursor = Some(parent_id);
    }
    Ok(false)
}

/// If `run` is a `source_repair` run that stopped before `worktree_setup`
/// succeeded while the task is still `in-progress` from
/// `source_repair_readmitted`, return [`PreWorktreeStopRestoration`] so run
/// terminalization restores the task instead of stranding it in `in-progress`
/// or dropping its `completion_hold`.
pub(crate) fn pre_worktree_failed_source_repair_from_status(
    rt: &Run,
    task: &Task,
    run: &JobRun,
    history: &[TaskHistoryEntry],
) -> Result<Option<PreWorktreeStopRestoration>, OrbitError> {
    if task.status != TaskStatus::InProgress {
        return Ok(None);
    }
    let Some(readmit) = history.iter().rev().find(|entry| entry.to_status.is_some()) else {
        return Ok(None);
    };
    if readmit.event != SOURCE_REPAIR_READMITTED
        || readmit.to_status != Some(TaskStatus::InProgress)
    {
        return Ok(None);
    }
    let Ok(verified) = authenticate_pre_worktree_source_repair_stop_inner(rt, task, run, true)
    else {
        return Ok(None);
    };
    let from_status = readmit.from_status.unwrap_or(TaskStatus::Blocked);
    let prior_hold = if from_status == TaskStatus::Review {
        match unresolved_source_repair_completion_hold(task.status, history).cloned() {
            Some(hold) => Some(hold),
            None => prior_completion_hold_across_pre_worktree_repairs(
                rt,
                task,
                &verified.source_run_id,
                history,
            )?,
        }
    } else {
        None
    };
    Ok(Some(PreWorktreeStopRestoration {
        from_status,
        prior_hold,
    }))
}

/// The standing [`CompletionHold`] for `source_run_id` when every excursion
/// out of `review` since that `completion_held` event was an authenticated
/// pre-worktree failed `source_repair` attempt.
///
/// Returns `Ok(None)` (fail-closed) if any other non-`review` transition
/// intervened (ordinary workflow admission, requeue, post-worktree repair, or
/// manual status change out of `review`).
pub(crate) fn prior_completion_hold_across_pre_worktree_repairs(
    rt: &Run,
    task: &Task,
    source_run_id: &str,
    history: &[TaskHistoryEntry],
) -> Result<Option<CompletionHold>, OrbitError> {
    if let Some(active) = current_completion_hold(task.status, history)
        && active.run_id == source_run_id
    {
        return Ok(Some(active.clone()));
    }
    let Some((hold_index, hold)) =
        history
            .iter()
            .enumerate()
            .rev()
            .find_map(|(idx, entry)| match &entry.decision {
                Some(TaskDecision::CompletionHeld(hold))
                    if entry.event == COMPLETION_HELD_EVENT && hold.run_id == source_run_id =>
                {
                    Some((idx, hold.clone()))
                }
                _ => None,
            })
    else {
        return Ok(None);
    };

    let after = &history[hold_index + 1..];
    for (offset, entry) in after.iter().enumerate() {
        let Some(to_status) = entry.to_status else {
            continue;
        };
        if to_status == TaskStatus::Review {
            continue;
        }
        if entry.event == SOURCE_REPAIR_READMITTED && to_status == TaskStatus::InProgress {
            // Find the matching `source_repair_linked` entry before the next
            // status transition and verify it failed pre-worktree for `source_run_id`.
            let rest = &after[offset + 1..];
            let next_transition = rest
                .iter()
                .position(|candidate| candidate.to_status.is_some())
                .unwrap_or(rest.len());
            let linked_run_id = rest[..next_transition]
                .iter()
                .find(|candidate| {
                    candidate.event == SOURCE_REPAIR_LINKED && candidate.by == "system"
                })
                .and_then(|candidate| SourceRepairLink::from_history_entry(candidate).ok())
                .map(|link| link.run_id);
            let Some(run_id) = linked_run_id else {
                return Ok(None);
            };
            let Some(run) = get_job_run_backend(rt.stored(), &run_id)? else {
                return Ok(None);
            };
            let Ok(verified) =
                authenticate_pre_worktree_source_repair_stop_inner(rt, task, &run, false)
            else {
                return Ok(None);
            };
            if verified.source_run_id != source_run_id {
                return Ok(None);
            }
            continue;
        }
        return Ok(None);
    }

    Ok(Some(hold))
}

/// The `from_status` recorded on the latest `source_repair_readmitted`
/// transition if the task is currently stranded `in-progress` under a verified
/// pre-worktree failed repair for `source_run_id`.
pub(in crate::app::run::resume::source_repair) fn stranded_pre_worktree_readmission_from_status(
    history: &[TaskHistoryEntry],
) -> Option<TaskStatus> {
    let entry = history
        .iter()
        .rev()
        .find(|entry| entry.to_status.is_some())?;
    (entry.event == SOURCE_REPAIR_READMITTED && entry.to_status == Some(TaskStatus::InProgress))
        .then(|| entry.from_status.unwrap_or(TaskStatus::Blocked))
}
