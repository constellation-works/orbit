//! Whether only a person's approval keeps a reviewed pull request from
//! landing.
//!
//! [`awaited_approval`] is the one answer, for the label ([`label`]) and for
//! every page that shows the state. It is a sign only: nothing approves,
//! holds, lands or settles a task on it, on the label or on the recorded
//! verdict it reads. A recorded verdict names its reviewer by what the
//! reviewer reported, which is enough for a sign and for nothing more.

mod label;

use orbit_common::OrbitError;
use orbit_store::contract::ExecutionClaimPhase;
use orbit_types::desktop::DesktopReviewDecision;
use orbit_types::task::{RecordedReviewVerdict, Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::current_completion_hold;
use orbit_types::workflow::handoff::HandoffDelivery;

use crate::app::port::{TaskJob, TaskReview};
use crate::app::task::desktop::pull_number;
use crate::app::task::{self, DeliveryCompletion, TaskReviewPort, TaskRunReadPort};
use crate::runtime::Run;

pub use label::refresh_awaiting_approval_labels;

/// A pull request that only a person's approval keeps from landing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwaitedApproval {
    /// The pull request.
    pub pull_request: u64,
    /// The head the review covers and the required checks passed on.
    pub head: String,
}

/// The pull request of `task` that waits only for a person, or `None`.
///
/// All of these hold for the pull request's current head:
/// - a `completion.hold` rule holds the delivery, or
///   `workflow.distributed_completion = "review"` asks a person to approve
///   every landing, and nobody has approved yet;
/// - someone other than the author accepted exactly this head: Orbit's own
///   review certificate, or a recorded verdict, and no later verdict asks for
///   changes on it;
/// - the required checks passed and the branch does not conflict.
///
/// The forge is read only once the first two can hold.
pub fn awaited_approval(rt: &Run, task: &Task) -> Result<Option<AwaitedApproval>, OrbitError> {
    if task.status != TaskStatus::Review {
        return Ok(None);
    }
    let history = task::get_task_history(rt.stored(), &task.id)?;
    let Some(pull_request) = pull_request_awaiting_a_person(rt, task, &history)? else {
        return Ok(None);
    };
    // An operator's link approves the head it names, but ends no hold.
    let approved = current_completion_hold(task.status, &history)
        .is_none()
        .then(|| task::linked_delivery_head(&history))
        .flatten()
        .filter(|link| link.by_operator && link.pull_request == pull_request)
        .map(|link| link.head);
    let certified = TaskReview(rt).certified_review_head(task)?;
    let ready = |head: &str| {
        if approved.as_deref() == Some(head) {
            return false;
        }
        match newest_independent_verdict(task, &history, pull_request, head) {
            Some(verdict) => verdict.decision == DesktopReviewDecision::Accept,
            None => certified.as_deref() == Some(head),
        }
    };
    let any_ready = certified.as_deref().is_some_and(ready)
        || history
            .iter()
            .filter_map(RecordedReviewVerdict::from_entry)
            .any(|verdict| ready(&verdict.head));
    if !any_ready {
        return Ok(None);
    }
    let forge = rt.host().task_pr_forge();
    let repo_root = &rt.base().paths().repo_root;
    let Some(checks) = forge.pull_request_required_checks(repo_root, pull_request)? else {
        return Ok(None);
    };
    let green = !checks.conflicting
        && checks.failed_required_checks.is_empty()
        && checks.pending_required_checks.is_empty()
        && task::incomplete_required_checks_reason(&checks).is_none();
    Ok(
        (green && ready(&checks.head_sha)).then_some(AwaitedApproval {
            pull_request,
            head: checks.head_sha,
        }),
    )
}

/// The task's pull request while a person is asked to approve its landing and
/// has not.
fn pull_request_awaiting_a_person(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Result<Option<u64>, OrbitError> {
    let completion = TaskJob(rt).delivery_completion(&task.id)?;
    if matches!(completion, DeliveryCompletion::Live) || task::manual_merge_pending(rt, task)? {
        return Ok(None);
    }
    let held = current_completion_hold(task.status, history).is_some();
    let asks_for_every_landing = rt.base().workflow_distributed_completion() == "review";
    let handed_off = task::inspect_task_execution_claims(rt.stored(), &task.id)?
        .into_iter()
        .find(|claim| claim.claim.phase == ExecutionClaimPhase::HandedOff);
    let Some(claim) = handed_off else {
        let asked = held
            || asks_for_every_landing && matches!(completion, DeliveryCompletion::NotAuthorized);
        // A pull request opened by hand is known only by its link.
        let number = match task.github_pr_number() {
            Some(number) => number.parse().ok(),
            None => task::linked_delivery_head(history).map(|link| link.pull_request),
        };
        return Ok(number.filter(|_| asked));
    };
    let tasks = rt.stored().stores().tasks();
    let Some(accepted) = tasks.find_accepted_handoff(&claim.claim.claim_id)? else {
        return Ok(None);
    };
    let HandoffDelivery::PullRequest { number } = accepted.handoff.candidate.delivery else {
        return Ok(None);
    };
    // The start request exists once the landing is authorized, by the owner's
    // policy or by an operator's approval.
    let asked = if tasks
        .observe_landing_start_request(&accepted.handoff_id)?
        .is_none()
    {
        held || asks_for_every_landing
    } else {
        held && !task::operator_approved(rt.stored(), &accepted)
    };
    Ok(asked.then_some(number))
}

/// The newest verdict on `head` of `pull_request` from someone other than the
/// author.
fn newest_independent_verdict<'a>(
    task: &Task,
    history: &'a [TaskHistoryEntry],
    pull_request: u64,
    head: &str,
) -> Option<&'a RecordedReviewVerdict> {
    history.iter().rev().find_map(|entry| {
        RecordedReviewVerdict::from_entry(entry).filter(|verdict| {
            verdict.head == head
                && pull_number(&verdict.pull_request) == Some(pull_request)
                && independent_of_the_author(task, history, entry, &verdict.reviewer)
        })
    })
}

/// Whether the records name someone other than the author as the reviewer.
/// The sessions that started the work or moved it to review are the author's:
/// one model can write in one session and review in another, and a session
/// that names itself differently stays the same writer. Sending work back from
/// review is the reviewer's act and makes nobody an author. Without a session
/// on both sides the names decide, and an unknown author is never ruled out.
fn independent_of_the_author(
    task: &Task,
    history: &[TaskHistoryEntry],
    verdict: &TaskHistoryEntry,
    reviewer: &str,
) -> bool {
    let session = |entry: &TaskHistoryEntry| {
        entry
            .actor
            .as_ref()
            .and_then(|actor| actor.session_id.clone())
            // A redacted ID names no particular session.
            .filter(|session| !session.contains("[REDACTED"))
    };
    let authors: Vec<_> = history
        .iter()
        .filter(|entry| {
            entry.from_status != Some(TaskStatus::Review)
                && matches!(
                    entry.to_status,
                    Some(TaskStatus::InProgress | TaskStatus::Review)
                )
        })
        .filter_map(session)
        .collect();
    match session(verdict) {
        Some(reviewer) if !authors.is_empty() => !authors.contains(&reviewer),
        _ => task
            .implemented_by
            .as_deref()
            .is_some_and(|author| !author.trim().eq_ignore_ascii_case(reviewer.trim())),
    }
}
