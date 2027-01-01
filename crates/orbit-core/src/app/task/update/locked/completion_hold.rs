//! Authenticate the actual published candidate when a stopped managed
//! `source_repair` task returns to `review` via `update_task`, failing closed
//! when exact candidate proof is unavailable.

use orbit_common::OrbitError;
use orbit_types::plugin::is_sha1_commit_id;
use orbit_types::task::{Task, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    CompletionHold, JobRunState, SOURCE_REPAIR_LINKED, SOURCE_REPAIR_READMITTED,
    SOURCE_REPAIR_RECONCILED, SOURCE_REPAIR_RESERVED, SourceRepairAdmission, SourceRepairLink,
    source_repair_authorizations, unresolved_source_repair_completion_hold,
};
use serde_json::Value;

use crate::app::task;
use crate::runtime::Run;

const REPAIR_PUBLICATION_KEYS: &[&str] = &[
    "push",
    "landing_push",
    "pr_open",
    "promote_tasks",
    "complete_pr",
    "git_merge",
    "handoff_land",
];

const REPAIR_PUBLICATION_STEP_TARGETS: &[&str] = &[
    "push",
    "landing_push",
    "pr_open",
    "promote_tasks",
    "complete_pr",
    "git_merge",
    "handoff_land",
    "git_push",
    "pr_promote",
    "pr_complete",
];

/// Observe the pull request from the forge before taking the task write lock
/// when a task with an unresolved `source_repair` completion hold is returning
/// to `review`. A failed provider lookup returns `Ok(None)` so the locked write
/// fails closed rather than aborting the update.
pub(super) fn observe_review_pull_request_for_completion_hold(
    rt: &Run,
    id: &str,
) -> Result<Option<(String, orbit_engine::PullRequestStatus)>, OrbitError> {
    let task = task::get_task(rt.stored(), id)?;
    if task.status == TaskStatus::Review {
        return Ok(None);
    }
    let history = task::get_task_history(rt.stored(), id)?;
    if unresolved_source_repair_completion_hold(task.status, &history).is_none() {
        return Ok(None);
    }
    let pr_number = latest_readmission_reservation(&history)
        .map(|record| record.binding.pull_request)
        .or_else(|| task.github_pr_number().map(ToOwned::to_owned));
    let Some(pr_number) = pr_number else {
        return Ok(None);
    };
    Ok(task::observe_pull_request_status(rt, &pr_number)
        .ok()
        .map(|status| (pr_number, status)))
}

/// Re-evaluate an unresolved `source_repair` completion hold against the
/// authenticated actual published candidate when returning a task to `review`.
///
/// Never trusts a pre-repair reservation SHA after a repair run published a
/// replacement or when live provider proof is unavailable; fails closed and
/// attributes the hold to the repair run whenever the candidate may have moved.
pub(super) fn reassess_stopped_source_repair_completion_hold(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    prior_hold: &CompletionHold,
    observed_pr: Option<&(String, orbit_engine::PullRequestStatus)>,
) -> Result<Option<CompletionHold>, OrbitError> {
    let Some((readmit_index, reservation)) = latest_readmission_with_reservation(history) else {
        let attributed = task.job_run_id.as_deref().unwrap_or(&prior_hold.run_id);
        return Ok(Some(fail_closed_hold(
            prior_hold,
            attributed,
            "unverified candidate after stopped source_repair (reservation missing)",
        )));
    };
    let repair_run_id = history[readmit_index + 1..]
        .iter()
        .rev()
        .find(|entry| entry.event == SOURCE_REPAIR_LINKED && entry.by == "system")
        .and_then(|entry| SourceRepairLink::from_history_entry(entry).ok())
        .filter(|link| link.request_key == reservation.request_key)
        .map(|link| link.run_id)
        .or_else(|| {
            task.job_run_id
                .clone()
                .filter(|id| id != &reservation.binding.source_run_id)
        });
    let attributed_repair_id = repair_run_id.as_deref().unwrap_or(&prior_hold.run_id);
    let jobs = rt.stored().stores().jobs();
    let repair_run = match repair_run_id.as_deref() {
        Some(run_id) => jobs.get_job_run(run_id)?,
        None => None,
    };
    let repair_state = match repair_run_id.as_deref() {
        Some(run_id) => jobs.read_run_state(run_id)?,
        None => None,
    };
    let repair_published_head = repair_state.as_ref().and_then(|state| {
        state
            .pipeline
            .get("landing_push")
            .and_then(|value| value.get("local_sha"))
            .and_then(Value::as_str)
            .or_else(|| {
                state
                    .pipeline
                    .get("push")
                    .and_then(|value| value.get("local_sha"))
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|sha| is_sha1_commit_id(sha))
            .map(ToOwned::to_owned)
    });
    let repair_base_branch = repair_state
        .as_ref()
        .and_then(|state| state.pipeline.get("sync_base"))
        .and_then(|value| value.get("base"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|base| !base.is_empty())
        .unwrap_or(&reservation.binding.base_branch);
    let repair_local_pull = match repair_run_id.as_deref() {
        Some(run_id) => jobs.local_pull_for_run(run_id)?.is_some(),
        None => false,
    };
    let repair_touched_publication = repair_published_head.is_some()
        || repair_local_pull
        || repair_state.as_ref().is_some_and(|state| {
            REPAIR_PUBLICATION_KEYS
                .iter()
                .any(|key| state.pipeline.get(*key).is_some_and(|v| !v.is_null()))
        })
        || repair_run.as_ref().is_some_and(|run| {
            run.steps
                .iter()
                .any(|step| REPAIR_PUBLICATION_STEP_TARGETS.contains(&step.target_id.as_str()))
        });
    let repair_stopped = repair_run.as_ref().is_some_and(|run| {
        run.finished_at.is_some()
            && matches!(
                run.state,
                JobRunState::Failed
                    | JobRunState::Timeout
                    | JobRunState::Cancelled
                    | JobRunState::Interrupted
                    | JobRunState::Held
                    | JobRunState::Success
            )
    });
    let repair_is_pre_worktree = repair_stopped
        && !repair_touched_publication
        && repair_state.as_ref().is_none_or(|state| {
            state.pipeline.get("worktree").is_none_or(Value::is_null)
                && state
                    .pipeline
                    .get("resume_candidate")
                    .is_none_or(Value::is_null)
        })
        && repair_run.as_ref().is_none_or(|run| {
            !run.steps
                .iter()
                .any(|step| step.target_id == "worktree" && step.state == JobRunState::Success)
        });
    let live_open_head = authenticated_open_pr_head(
        observed_pr,
        &reservation.binding.pull_request,
        &reservation.binding.branch,
        &[repair_base_branch, &reservation.binding.base_branch],
    );

    if let Some(published_head) = repair_published_head.as_deref() {
        if live_open_head == Some(published_head) {
            return evaluate_verified_candidate(
                rt,
                task,
                repair_base_branch,
                published_head,
                attributed_repair_id,
                prior_hold,
            );
        }
        return Ok(Some(fail_closed_hold(
            prior_hold,
            attributed_repair_id,
            "unverified published candidate after stopped source_repair",
        )));
    }

    if repair_touched_publication || (repair_run_id.is_some() && !repair_stopped) {
        return Ok(Some(fail_closed_hold(
            prior_hold,
            attributed_repair_id,
            "unverified published candidate after stopped source_repair",
        )));
    }

    if live_open_head == Some(reservation.binding.head_sha.as_str()) {
        return evaluate_verified_candidate(
            rt,
            task,
            &reservation.binding.base_branch,
            &reservation.binding.head_sha,
            &reservation.binding.source_run_id,
            prior_hold,
        );
    }

    if live_open_head.is_some() {
        return Ok(Some(fail_closed_hold(
            prior_hold,
            attributed_repair_id,
            "unverified changed pull request head after stopped source_repair",
        )));
    }

    if repair_run_id.is_none() || repair_is_pre_worktree {
        return Ok(Some(prior_hold.clone()));
    }

    Ok(Some(fail_closed_hold(
        prior_hold,
        attributed_repair_id,
        "unverified candidate after stopped post-worktree source_repair",
    )))
}

fn evaluate_verified_candidate(
    rt: &Run,
    task: &Task,
    base_branch: &str,
    head_sha: &str,
    attributed_run_id: &str,
    prior_hold: &CompletionHold,
) -> Result<Option<CompletionHold>, OrbitError> {
    let rules = rt.base().completion_hold_rules();
    if rules.is_empty() {
        return Ok(Some(fail_closed_hold(
            prior_hold,
            attributed_run_id,
            "unverified across stopped source_repair: no completion.hold rules loaded",
        )));
    }
    match orbit_engine::candidate_completion_hold(
        rt.base().env(),
        rules,
        task,
        &rt.base().paths().repo_root,
        base_branch,
        head_sha,
        attributed_run_id,
    )? {
        Some(hold)
            if hold.matched.starts_with("changed files unreadable")
                && attributed_run_id == prior_hold.run_id =>
        {
            Ok(Some(prior_hold.clone()))
        }
        other => Ok(other),
    }
}

fn fail_closed_hold(prior_hold: &CompletionHold, run_id: &str, reason: &str) -> CompletionHold {
    CompletionHold {
        rule: prior_hold.rule.clone(),
        field: prior_hold.field,
        pattern: prior_hold.pattern.clone(),
        matched: format!("{reason} (prior match: {})", prior_hold.matched),
        matched_task_id: None,
        run_id: run_id.to_string(),
    }
}

fn authenticated_open_pr_head<'a>(
    observed_pr: Option<&'a (String, orbit_engine::PullRequestStatus)>,
    expected_pr_number: &str,
    expected_branch: &str,
    expected_bases: &[&str],
) -> Option<&'a str> {
    let (pr_number, status) = observed_pr?;
    let expected_num = expected_pr_number.parse::<u64>().ok()?;
    if pr_number != expected_pr_number
        || status.number != Some(expected_num)
        || status.state.as_deref() != Some("OPEN")
        || status.head_branch.as_deref() != Some(expected_branch)
        || !status
            .base_branch
            .as_deref()
            .is_some_and(|base| expected_bases.contains(&base))
    {
        return None;
    }
    status
        .head_sha
        .as_deref()
        .filter(|sha| is_sha1_commit_id(sha))
}

fn latest_readmission_reservation(history: &[TaskHistoryEntry]) -> Option<SourceRepairAdmission> {
    latest_readmission_with_reservation(history).map(|(_, record)| record)
}

fn latest_readmission_with_reservation(
    history: &[TaskHistoryEntry],
) -> Option<(usize, SourceRepairAdmission)> {
    let (readmit_index, _) = history.iter().enumerate().rev().find(|(_, entry)| {
        entry.event == SOURCE_REPAIR_READMITTED && entry.to_status == Some(TaskStatus::InProgress)
    })?;
    for entry in history[..readmit_index].iter().rev() {
        if entry.to_status.is_some() {
            break;
        }
        match &entry.decision {
            Some(TaskDecision::SourceRepairReconciled(reconciliation))
                if entry.event == SOURCE_REPAIR_RECONCILED =>
            {
                return Some((readmit_index, reconciliation.authorization.clone()));
            }
            Some(TaskDecision::SourceRepairReserved(admission))
                if entry.event == SOURCE_REPAIR_RESERVED =>
            {
                return Some((readmit_index, admission.as_ref().clone()));
            }
            _ => {}
        }
    }
    let fallback = source_repair_authorizations(&history[..readmit_index])
        .ok()
        .and_then(|records| records.into_iter().last())?;
    Some((readmit_index, fallback))
}
