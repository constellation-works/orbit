//! Recover a native worker that died after it started watching its
//! publication. Reuse ordinary orphan finalization and reservation cleanup,
//! then settle only from the authenticated publication and exact-head gates.

use orbit_common::OrbitError;
use orbit_common::fs::io::try_with_exclusive_file_lock;
use orbit_types::task::{DecisionRequestState, Task, decision_requests_from_history};
use orbit_types::workflow::{JobRun, JobRunState, current_completion_hold};

use super::land::{bubblewrap_landing_evidence, required_checks_evidence, unproven_owed_checks};
use super::model::HeadObservedEvidence;
use super::refusal::refused;
use super::waiting::{native_completion, wait_path};
use crate::app::task::{self, TaskPublicationPort, TaskReviewPort, TaskRunReadPort};
use crate::runtime::Run;
use crate::runtime::task_pr_forge::MergedPullRequest;

/// A published native delivery at least entered completion. A matching
/// completion deadline comes from that step's own host checkpoint.
fn reached_completion(rt: &Run, run: &JobRun, task: &Task) -> Result<bool, OrbitError> {
    let Some(number) = task.github_pr_number() else {
        return Ok(false);
    };
    Ok(crate::app::port::TaskJob(rt)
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
    let jobs = crate::app::port::TaskJob(rt);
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

/// Independent gates for interrupted completion and changed publications.
pub(super) fn merged_landing_evidence(
    rt: &Run,
    task: &Task,
    merge: &MergedPullRequest,
    replacement: Option<&super::candidate::Replacement>,
) -> Result<Vec<HeadObservedEvidence>, OrbitError> {
    let id = &task.id;
    let history = task::get_task_history(rt.stored(), id)?;
    if let Some(hold) = current_completion_hold(task.status, &history) {
        return Err(refused(id, &hold.summary()));
    }
    if decision_requests_from_history(task, &history, None, chrono::Utc::now())
        .iter()
        .any(|request| request.state == DecisionRequestState::Open)
    {
        return Err(refused(id, "an operator decision is still open"));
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
    {
        return Err(refused(id, &hold.summary()));
    }
    let review = crate::app::port::TaskReview(rt);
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
                "pull request #{number} merged, but its required checks lack passing proof on {}. \
                 Verify the check policy and rerun missing, cancelled or inconclusive checks on this exact head \
                 before retrying `orbit task settle-merged {id}`.",
                merge.head_sha,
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
        return Err(missing());
    }
    let owed = unproven_owed_checks(&review.landing_owed_hosted_checks(task)?, &blockers);
    if !owed.is_empty() {
        return Err(refused(
            id,
            &format!("merged head lacks passing hosted checks {owed:?}"),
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
