//! Authenticate the actual published candidate (both head and base commits)
//! when a stopped managed `source_repair` task returns to `review` via
//! `update_task`, failing closed when exact candidate proof is unavailable.

use orbit_common::OrbitError;
use orbit_common::fs::git::{GIT_REMOTE_TIMEOUT, run_git, run_git_within};
use orbit_types::plugin::is_sha1_commit_id;
use orbit_types::task::{Task, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    CompletionHold, JobRunState, SOURCE_REPAIR_LINKED, SOURCE_REPAIR_READMITTED,
    SOURCE_REPAIR_RECONCILED, SOURCE_REPAIR_RESERVED, SourceRepairAdmission, SourceRepairLink,
    source_repair_authorizations, unresolved_source_repair_completion_hold,
};
use serde_json::Value;
use std::path::Path;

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

/// Live pull-request and remote base commit observation captured outside the
/// task write lock before returning a stopped `source_repair` task to `review`.
pub(super) struct ObservedReviewPullRequest {
    pub(super) pr_number: String,
    pub(super) status: orbit_engine::PullRequestStatus,
    pub(super) remote_url: Option<String>,
    pub(super) remote_base_sha: Option<String>,
}

/// Observe the pull request and its remote base commit from the provider/remote
/// before taking the task write lock when a task with an unresolved
/// `source_repair` completion hold is returning to `review`. A failed lookup
/// returns `Ok(None)` (or `remote_base_sha: None`) so the locked write fails
/// closed rather than aborting the update.
pub(super) fn observe_review_pull_request_for_completion_hold(
    rt: &Run,
    id: &str,
) -> Result<Option<ObservedReviewPullRequest>, OrbitError> {
    let task = task::get_task(rt.stored(), id)?;
    if task.status == TaskStatus::Review {
        return Ok(None);
    }
    let history = task::get_task_history(rt.stored(), id)?;
    if unresolved_source_repair_completion_hold(task.status, &history).is_none() {
        return Ok(None);
    }
    let reservation = latest_readmission_reservation(&history);
    let pr_number = reservation
        .as_ref()
        .map(|record| record.binding.pull_request.clone())
        .or_else(|| task.github_pr_number().map(ToOwned::to_owned));
    let Some(pr_number) = pr_number else {
        return Ok(None);
    };
    let remote_url = read_checkout_origin_url(rt);
    if let Some(record) = reservation.as_ref()
        && remote_url.as_deref() != Some(record.binding.remote_url.as_str())
    {
        return Ok(None);
    }
    let Some(status) = task::observe_pull_request_status_with_base_tip(
        rt,
        &pr_number,
        reservation
            .as_ref()
            .map(|record| record.binding.repository.as_str()),
    )
    .ok() else {
        return Ok(None);
    };
    let probe_remote = reservation
        .as_ref()
        .map(|record| record.binding.remote_url.as_str())
        .unwrap_or("origin");
    let remote_base_sha = status
        .base_branch
        .as_deref()
        .map(str::trim)
        .filter(|base| !base.is_empty())
        .and_then(|base| observe_remote_base_sha(rt, probe_remote, base));
    Ok(Some(ObservedReviewPullRequest {
        pr_number,
        status,
        remote_url,
        remote_base_sha,
    }))
}

/// Re-evaluate an unresolved `source_repair` completion hold against the
/// authenticated actual published candidate (exact verified head AND base
/// commits) when returning a task to `review`.
///
/// Never trusts a pre-repair reservation SHA after a repair run published a
/// replacement, never falls back to a disagreeing local base ref, and fails
/// closed under the repair run whenever either commit identity or diff proof is
/// unavailable.
pub(super) fn reassess_stopped_source_repair_completion_hold(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    prior_hold: &CompletionHold,
    observed_pr: Option<&ObservedReviewPullRequest>,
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

    if let Some(published_head) = repair_published_head.as_deref() {
        let verified = authenticated_open_pr_commits(
            rt,
            observed_pr,
            &reservation.binding,
            repair_base_branch,
        );
        if let Some((live_head, verified_base_sha)) = verified
            && live_head == published_head
        {
            return evaluate_verified_candidate(
                rt,
                task,
                verified_base_sha,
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

    if let Some((live_head, verified_base_sha)) = authenticated_open_pr_commits(
        rt,
        observed_pr,
        &reservation.binding,
        &reservation.binding.base_branch,
    ) {
        if live_head == reservation.binding.head_sha.as_str() {
            return evaluate_verified_candidate(
                rt,
                task,
                verified_base_sha,
                &reservation.binding.head_sha,
                &reservation.binding.source_run_id,
                prior_hold,
            );
        }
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
    verified_base_sha: &str,
    verified_head_sha: &str,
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
    match orbit_engine::candidate_commit_completion_hold(
        rt.base().env(),
        rules,
        task,
        &rt.base().paths().repo_root,
        verified_base_sha,
        verified_head_sha,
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

/// Authenticate the live open PR's exact `(head_sha, base_commit_sha)` against
/// the reserved PR number, PR URL, origin remote URL, head branch, exact base
/// branch name, remote base commit, and locally resolved base commit (with zero
/// fallback to a stale or disagreeing local base ref).
fn authenticated_open_pr_commits<'a>(
    rt: &Run,
    observed_pr: Option<&'a ObservedReviewPullRequest>,
    binding: &orbit_types::workflow::SourceRepairBinding,
    expected_base_branch: &str,
) -> Option<(&'a str, &'a str)> {
    let observed = observed_pr?;
    let expected_num = binding.pull_request.parse::<u64>().ok()?;
    let status = &observed.status;
    let current_remote_url = read_checkout_origin_url(rt)?;
    if current_remote_url != binding.remote_url
        || observed.remote_url.as_deref() != Some(binding.remote_url.as_str())
        || observed.pr_number != binding.pull_request
        || status.number != Some(expected_num)
        || status.url.as_deref() != Some(binding.pull_request_url.as_str())
        || status.state.as_deref() != Some("OPEN")
        || status.head_branch.as_deref() != Some(binding.branch.as_str())
        || status.base_branch.as_deref() != Some(expected_base_branch)
    {
        return None;
    }
    let head_sha = status
        .head_sha
        .as_deref()
        .filter(|sha| is_sha1_commit_id(sha))?;
    let forge_base_sha = status
        .base_sha
        .as_deref()
        .filter(|sha| is_sha1_commit_id(sha))?;
    let remote_base_sha = observed
        .remote_base_sha
        .as_deref()
        .filter(|sha| is_sha1_commit_id(sha))?;
    if remote_base_sha != forge_base_sha {
        return None;
    }
    let repo_root = &rt.base().paths().repo_root;
    let local_base_sha = resolve_local_base_commit(rt, repo_root, expected_base_branch)?;
    if local_base_sha != forge_base_sha {
        return None;
    }
    if !local_commit_exists(rt, repo_root, forge_base_sha)
        || !local_commit_exists(rt, repo_root, head_sha)
    {
        return None;
    }
    Some((head_sha, forge_base_sha))
}

fn read_checkout_origin_url(rt: &Run) -> Option<String> {
    git2::Repository::open(&rt.base().paths().repo_root)
        .and_then(|repo| repo.config()?.get_string("remote.origin.url"))
        .ok()
        .map(|url| url.trim().to_string())
}

fn observe_remote_base_sha(rt: &Run, remote_url: &str, base_branch: &str) -> Option<String> {
    let branch = base_branch.strip_prefix("origin/").unwrap_or(base_branch);
    let full_ref = format!("refs/heads/{branch}");
    let output = run_git_within(
        rt.base().env(),
        &rt.base().paths().repo_root,
        &[
            "ls-remote",
            "--exit-code",
            "--heads",
            "--",
            remote_url,
            &full_ref,
        ],
        GIT_REMOTE_TIMEOUT,
    )
    .ok()?;
    if !output.success {
        return None;
    }
    output.stdout.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let sha = fields.next()?;
        (fields.next() == Some(full_ref.as_str()) && is_sha1_commit_id(sha)).then(|| sha.to_owned())
    })
}

fn resolve_local_base_commit(rt: &Run, repo_root: &Path, base_branch: &str) -> Option<String> {
    let branch = base_branch.strip_prefix("origin/").unwrap_or(base_branch);
    for reference in [
        format!("refs/remotes/origin/{branch}"),
        format!("refs/heads/{branch}"),
    ] {
        let spec = format!("{reference}^{{commit}}");
        let Ok(output) = run_git(
            rt.base().env(),
            repo_root,
            &["rev-parse", "--verify", "--quiet", &spec],
        ) else {
            continue;
        };
        if output.success {
            let sha = output.stdout.trim().to_string();
            if is_sha1_commit_id(&sha) {
                return Some(sha);
            }
        }
    }
    None
}

fn local_commit_exists(rt: &Run, repo_root: &Path, sha: &str) -> bool {
    let spec = format!("{sha}^{{commit}}");
    run_git(
        rt.base().env(),
        repo_root,
        &["rev-parse", "--verify", "--quiet", &spec],
    )
    .is_ok_and(|output| output.success)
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
