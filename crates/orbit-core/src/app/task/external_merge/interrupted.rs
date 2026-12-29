//! Recover a native worker that died after it started watching its
//! publication. Reuse ordinary orphan finalization and reservation cleanup,
//! then settle only from the authenticated publication and exact-head gates.

use orbit_common::OrbitError;
use orbit_common::fs::io::try_with_exclusive_file_lock;
use orbit_types::task::{
    DecisionGate, DecisionRequest, DecisionRequestState, Task, TaskHistoryEntry, TaskStatus,
    decision_requests_from_history,
};
use orbit_types::workflow::{JobRun, JobRunState, current_completion_hold};

use super::land::{bubblewrap_landing_evidence, required_checks_evidence, unproven_owed_checks};
use super::model::HeadObservedEvidence;
use super::refusal::{inspect_pull_request_command, refused};
use super::reviewed_merge::unreleased;
use super::waiting::{native_completion, wait_path};
use crate::app::port::TaskJob;
use crate::app::port::TaskReview;
use crate::app::task::{self, TaskPublicationPort, TaskReviewPort, TaskRunReadPort};
use crate::runtime::task_pr_forge::{MergedChecksProofGap, MergedPullRequest, PullRequestBlockers};
use crate::runtime::{Run, Stored};

/// A published native delivery at least entered completion. A matching
/// completion deadline comes from that step's own host checkpoint.
fn reached_completion(rt: &Run, run: &JobRun, task: &Task) -> Result<bool, OrbitError> {
    let Some(number) = task.github_pr_number() else {
        return Ok(false);
    };
    Ok(TaskJob(rt)
        .stored_run_state(&run.run_id)?
        .is_some_and(|state| {
            state.run_id == run.run_id
                && state.job_id == run.job_id
                && state.completion_deadlines.contains_key(number)
                && state.pipeline.get("pr_open").is_some_and(|output| {
                    output["pr_number"].as_str() == Some(number)
                        || output["pr_number"]
                            .as_u64()
                            .is_some_and(|recorded| number.parse() == Ok(recorded))
                })
        }))
}

pub(super) fn reconcile_completion_owner(rt: &Run, task: &Task) -> Result<bool, OrbitError> {
    let Some(run) = native_completion(rt, task)? else {
        return Ok(false);
    };
    let jobs = TaskJob(rt);
    if run.state != JobRunState::Running
        || !jobs.run_owner_stopped(&run)
        || !reached_completion(rt, &run, task)?
    {
        return Ok(false);
    }
    // An operator may still be in the forge call when the worker dies.
    // Orphan reconciliation repeats the process and provider checks.
    Ok(try_with_exclusive_file_lock(
        &wait_path(rt, &run.run_id),
        "recover delivery completion",
        || jobs.reconcile_delivery_owner(&run),
    )?
    .unwrap_or(false))
}

pub(super) fn interrupted_completion(rt: &Run, task: &Task) -> Result<bool, OrbitError> {
    let Some(run) = native_completion(rt, task)? else {
        return Ok(false);
    };
    Ok(
        matches!(run.state, JobRunState::Interrupted | JobRunState::Held)
            && reached_completion(rt, &run, task)?,
    )
}

/// The recorded completion hold or open operator decision that keeps `task`
/// from completing, whatever its merge proves. A security review of the merged
/// head releases the hold, never the decision.
pub(super) fn standing_hold(
    rt: &Stored,
    task: &Task,
    history: &[TaskHistoryEntry],
    merged: &MergedPullRequest,
) -> Result<Option<String>, OrbitError> {
    Ok(match recorded_hold(rt, task, history, merged)? {
        Some(hold) => Some(hold),
        None => open_decision(task, history),
    })
}

/// What keeps `task` from a merge Orbit sends: the recorded completion hold or
/// an open operator decision. No review releases either before the merge.
pub(super) fn hold_before_merge(task: &Task, history: &[TaskHistoryEntry]) -> Option<String> {
    current_completion_hold(task.status, history)
        .map(|hold| hold.summary())
        .or_else(|| open_decision(task, history))
}

/// The recorded completion hold that `merged` does not release.
fn recorded_hold(
    rt: &Stored,
    task: &Task,
    history: &[TaskHistoryEntry],
    merged: &MergedPullRequest,
) -> Result<Option<String>, OrbitError> {
    match current_completion_hold(task.status, history) {
        Some(hold) => unreleased(rt, task, history, merged, hold.summary()),
        None => Ok(None),
    }
}

/// The refusal an unanswered operator decision on `task` gives.
pub(super) fn open_decision(task: &Task, history: &[TaskHistoryEntry]) -> Option<String> {
    open_decision_where(task, history, |_| true)
}

/// [`standing_hold`] as the write that settles without a handoff asks it. A
/// blocked task's triage question does not count there: it asks how to get the
/// task going again, which its merged delivery answers.
pub(super) fn write_hold(
    rt: &Stored,
    task: &Task,
    history: &[TaskHistoryEntry],
    merged: &MergedPullRequest,
) -> Result<Option<String>, OrbitError> {
    Ok(match recorded_hold(rt, task, history, merged)? {
        Some(hold) => Some(hold),
        None => open_decision_where(task, history, |request| {
            task.status != TaskStatus::Blocked || request.gate != DecisionGate::BlockTriage
        }),
    })
}

fn open_decision_where(
    task: &Task,
    history: &[TaskHistoryEntry],
    counts: impl Fn(&DecisionRequest) -> bool,
) -> Option<String> {
    decision_requests_from_history(task, history, None, chrono::Utc::now())
        .iter()
        .any(|request| request.state == DecisionRequestState::Open && counts(request))
        .then(|| "an operator decision is still open".to_string())
}

/// Independent gates for interrupted completion, publications a requeue
/// preserved, changed publications, linked deliveries and stopped handoffs.
/// `accept` is how an operator accepts the task without the evidence, as a
/// refusal names it.
pub(super) fn merged_landing_evidence(
    rt: &Run,
    task: &Task,
    merge: &MergedPullRequest,
    replacement: Option<&super::candidate::Replacement>,
    accept: &str,
) -> Result<Vec<HeadObservedEvidence>, OrbitError> {
    let id = &task.id;
    let history = task::get_task_history(rt.stored(), id)?;
    if let Some(hold) = standing_hold(rt.stored(), task, &history, merge)? {
        return Err(refused(id, &hold));
    }
    if let Some(proof) = replacement
        && !rt.base().completion_hold_rules().is_empty()
        && let Some(hold) = orbit_engine::candidate_commit_completion_hold(
            rt.base().env(),
            rt.base().completion_hold_rules(),
            task,
            &rt.base().paths().repo_root,
            &proof.base_sha,
            &merge.head_sha,
            &proof.publisher,
        )?
        && let Some(why) = unreleased(rt.stored(), task, &history, merge, hold.summary())?
    {
        return Err(refused(id, &why));
    }
    let review = TaskReview(rt);
    if !review.handoff_landing_review_ready(task, Some(&merge.head_sha), None)? {
        return Err(refused(
            id,
            "the required review does not cover the merged head",
        ));
    }
    let number = merge.pull.number;
    let missing = || {
        refused(
            id,
            &format!(
                "pull request #{number} merged, but its required checks lack passing proof on {}: \
                 merged check evidence did not match the final head, pull request, head branch, base branch {}, or merge commit; {}. \
                 Verify the check policy and rerun missing, cancelled or inconclusive checks on this exact head \
                 before retrying `orbit task settle-merged {id}`.",
                merge.head_sha,
                merge.base_branch,
                safe_recovery_action(id, number, &merge.head_sha, true, accept),
            ),
        )
    };
    let blockers = rt
        .host()
        .task_pr_forge()
        .merged_pull_request_checks(&rt.base().paths().repo_root, merge)?
        .filter(|checks| {
            checks.head_sha == merge.head_sha
                && checks.pull.number == number
                && checks.pull.head_branch == merge.pull.head_branch
        })
        .ok_or_else(missing)?;
    if blockers.requires_status_checks.is_none()
        || ((replacement.is_some() || blockers.requires_status_checks == Some(true))
            && blockers.passed_required_checks.is_empty())
        || !blockers.failed_required_checks.is_empty()
        || !blockers.pending_required_checks.is_empty()
        || !blockers.unreported_required_checks.is_empty()
        || !blockers.inconclusive_required_checks.is_empty()
    {
        return Err(refused(
            id,
            &format_checks_refusal(id, merge, &blockers, accept),
        ));
    }
    let owed = unproven_owed_checks(&review.landing_owed_hosted_checks(task)?, &blockers);
    if !owed.is_empty() {
        return Err(refused(
            id,
            &format!(
                "merged head lacks passing hosted checks {owed:?}; {}",
                safe_recovery_action(id, number, &merge.head_sha, false, accept),
            ),
        ));
    }
    let mut observed: Vec<_> = required_checks_evidence(number, &blockers, &merge.merge_commit)
        .into_iter()
        .collect();
    if let Some(coverage) = bubblewrap_landing_evidence(rt.host(), id, number, &blockers)? {
        observed.push(HeadObservedEvidence::new(
            number,
            &merge.head_sha,
            Some(merge.merge_commit.clone()),
            coverage,
        ));
    }
    Ok(observed)
}

fn format_checks_refusal(
    id: &str,
    merge: &MergedPullRequest,
    blockers: &PullRequestBlockers,
    accept: &str,
) -> String {
    let number = merge.pull.number;
    let head = &merge.head_sha;
    let prefix = format!(
        "pull request #{number} merged, but its required checks lack passing proof on {head}"
    );

    if blockers.requires_status_checks.is_none() {
        let cause = blockers
            .policy_read_failure
            .as_deref()
            .unwrap_or("branch protection or rulesets could not be interpreted");
        return format!(
            "{prefix}: required-check policy on {} could not be verified ({cause}); {}",
            merge.base_branch,
            safe_recovery_action(id, number, head, true, accept),
        );
    }

    if let Some(gap) = &blockers.merged_proof_gap {
        let extra = extra_blocker_buckets(blockers, false);
        let (diagnosis, retryable) = match gap {
            MergedChecksProofGap::AbsentPreMergeProof {
                missing_or_inconclusive,
                detail,
            } => (
                format!(
                    "genuinely absent pre-merge proof for [{}] ({detail})",
                    missing_or_inconclusive.join(", ")
                ),
                false,
            ),
            MergedChecksProofGap::PostMergeNoiseUnproven {
                inconclusive,
                detail,
            } => (
                format!(
                    "post-merge activity could not be proven close-only bookkeeping for [{}] ({detail})",
                    inconclusive.join(", ")
                ),
                true,
            ),
            MergedChecksProofGap::IncompleteTimeline {
                inconclusive,
                detail,
            } => (
                format!(
                    "post-merge check timeline is incomplete or ambiguous for [{}] ({detail})",
                    inconclusive.join(", ")
                ),
                true,
            ),
        };
        let detail = if extra.is_empty() {
            diagnosis
        } else {
            format!("{diagnosis}; {extra}")
        };
        return format!(
            "{prefix}: {detail}; {}",
            safe_recovery_action(id, number, head, retryable, accept),
        );
    }

    let summary = extra_blocker_buckets(blockers, true);
    let detail = if summary.is_empty() {
        "genuinely absent pre-merge proof (no passing required checks were reported)".to_string()
    } else {
        format!("genuinely absent passing proof ({summary})")
    };
    let retryable = !blockers.pending_required_checks.is_empty();
    format!(
        "{prefix}: {detail}; {}",
        safe_recovery_action(id, number, head, retryable, accept),
    )
}

fn extra_blocker_buckets(blockers: &PullRequestBlockers, include_inconclusive: bool) -> String {
    let mut parts = Vec::new();
    if !blockers.failed_required_checks.is_empty() {
        parts.push(format!(
            "failed: [{}]",
            blockers.failed_required_checks.join(", ")
        ));
    }
    if !blockers.pending_required_checks.is_empty() {
        parts.push(format!(
            "pending: [{}]",
            blockers.pending_required_checks.join(", ")
        ));
    }
    if include_inconclusive && !blockers.unreported_required_checks.is_empty() {
        parts.push(format!(
            "missing: [{}]",
            blockers.unreported_required_checks.join(", ")
        ));
    }
    if include_inconclusive && !blockers.inconclusive_required_checks.is_empty() {
        parts.push(format!(
            "inconclusive: [{}]",
            blockers.inconclusive_required_checks.join(", ")
        ));
    }
    parts.join("; ")
}

/// How an operator accepts a task no claim holds without its missing evidence.
pub(super) fn approve_action(id: &str) -> String {
    format!("approve with `orbit task update {id} --approve`")
}

/// How an operator takes over a requeued task whose merge lacks its evidence.
/// A backlog task has nothing to approve yet.
pub(super) fn leave_backlog_action(id: &str) -> String {
    format!("take the task over with `orbit task update {id} --status in-progress`")
}

fn safe_recovery_action(
    id: &str,
    number: u64,
    head: &str,
    allow_retry: bool,
    accept: &str,
) -> String {
    let inspect = inspect_pull_request_command(number);
    if allow_retry {
        format!(
            "inspect pull request #{number} checks and workflow runs on {head} (`{inspect}`), \
             then retry `orbit task settle-merged {id}` once complete evidence is readable or \
             {accept} after verifying the merged head"
        )
    } else {
        format!(
            "inspect pull request #{number} checks on {head} (`{inspect}`) and verify whether \
             the merged head satisfies the repository's requirements (or land a follow-up fix), then \
             {accept}"
        )
    }
}
