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
use orbit_types::identity::{is_named_session, is_same_session};
use orbit_types::task::{RecordedReviewVerdict, Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::current_completion_hold;
use orbit_types::workflow::handoff::{HandoffDelivery, LandingStartState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::app::port::{TaskJob, TaskReview};
use crate::app::task::desktop::pull_number;
use crate::app::task::{self, DeliveryCompletion, TaskReviewPort, TaskRunReadPort};
use crate::runtime::Run;

pub use label::{
    AwaitingApprovalCache, awaiting_approval_state_map, cached_awaited_approval,
    refresh_awaiting_approval, refresh_awaiting_approval_labels,
};

/// How a person is asked to approve a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalWay {
    /// A `completion.hold` rule holds the pull request; the operator merges it on GitHub.
    Hold,
    /// The workspace asks the operator to approve every landing
    /// (`distributed_completion = "review"`).
    Review,
}

/// A pull request that only a person's approval keeps from landing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwaitedApproval {
    /// The pull request.
    pub pull_request: u64,
    /// The head the review covers and the required checks passed on.
    pub head: String,
}

/// What the records alone say: a person is asked about `pull_request`, and
/// each of `heads` is accepted and not approved, except that `approved` may
/// name one of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AcceptedHeads {
    pull_request: u64,
    heads: BTreeSet<String>,
    /// A dashboard approval's pin. Its head asks a person only while the pull
    /// request targets another base branch, which only the forge can tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approved: Option<ApprovedPin>,
}

/// The head and base branch name one dashboard approval covers together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ApprovedPin {
    head: String,
    base_branch: String,
}

/// The pull request of `task` that waits only for a person, or `None`.
///
/// All of these hold for the pull request's current head:
/// - a `completion.hold` rule holds the delivery, or
///   `workflow.distributed_completion = "review"` asks a person to approve
///   every landing, and nobody has approved yet (a dashboard approval of a
///   hold covers only the head and base branch name it pinned);
/// - someone other than the author accepted exactly this head: Orbit's own
///   review certificate, or a recorded verdict, and no later verdict asks for
///   changes on it;
/// - the required checks passed and the branch does not conflict.
///
/// The forge is read only once the first two can hold.
pub fn awaited_approval(rt: &Run, task: &Task) -> Result<Option<AwaitedApproval>, OrbitError> {
    match accepted_heads(rt, task)? {
        Some(accepted) => read_awaited_approval(rt, &accepted),
        None => Ok(None),
    }
}

/// The accepted heads of `task` while a person is asked to approve it, or
/// `None` when no head is. Reads no forge.
fn accepted_heads(rt: &Run, task: &Task) -> Result<Option<AcceptedHeads>, OrbitError> {
    if task.status != TaskStatus::Review {
        return Ok(None);
    }
    let history = task::get_task_history(rt.stored(), &task.id)?;
    Ok(accepted_heads_with_history(rt, task, &history)?.map(|(asked, _)| asked))
}

/// [`accepted_heads`] over an already-loaded `history`, also reporting which
/// way asks for the person's approval. Reads no forge.
fn accepted_heads_with_history(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Result<Option<(AcceptedHeads, ApprovalWay)>, OrbitError> {
    if task.status != TaskStatus::Review {
        return Ok(None);
    }
    let Some((pull_request, way, approved)) = pull_request_awaiting_a_person(rt, task, history)?
    else {
        return Ok(None);
    };
    // An operator's link approves the head it names, but ends no hold.
    let linked = current_completion_hold(task.status, history)
        .is_none()
        .then(|| task::linked_delivery_head(history))
        .flatten()
        .filter(|link| link.by_operator && link.pull_request == pull_request)
        .map(|link| link.head);
    let certified = TaskReview(rt).certified_review_head(task)?;
    let heads: BTreeSet<String> = history
        .iter()
        .filter_map(RecordedReviewVerdict::from_entry)
        .map(|verdict| verdict.head.clone())
        .chain(certified.clone())
        .filter(|head| linked.as_ref() != Some(head))
        .filter(
            |head| match newest_independent_verdict(task, history, pull_request, head) {
                Some(verdict) => verdict.decision == DesktopReviewDecision::Accept,
                None => certified.as_ref() == Some(head),
            },
        )
        .collect();
    Ok((!heads.is_empty()).then_some((
        AcceptedHeads {
            pull_request,
            heads,
            approved,
        },
        way,
    )))
}

/// Whether the pull request's current head is one of the `accepted` ones, with
/// its required checks passed and no conflict, and no approval covers it on the
/// base branch it targets now.
fn read_awaited_approval(
    rt: &Run,
    accepted: &AcceptedHeads,
) -> Result<Option<AwaitedApproval>, OrbitError> {
    let forge = rt.host().task_pr_forge();
    let repo_root = &rt.base().paths().repo_root;
    let Some(checks) = forge.pull_request_required_checks(repo_root, accepted.pull_request)? else {
        return Ok(None);
    };
    let green = !checks.conflicting
        && checks.failed_required_checks.is_empty()
        && checks.pending_required_checks.is_empty()
        && task::incomplete_required_checks_reason(&checks).is_none();
    if !green || !accepted.heads.contains(&checks.head_sha) {
        return Ok(None);
    }
    if let Some(pin) = accepted
        .approved
        .as_ref()
        .filter(|pin| pin.head == checks.head_sha)
    {
        let pull = forge.pull_request_identity(repo_root, accepted.pull_request)?;
        if pull.is_none_or(|pull| pull.base_branch == pin.base_branch) {
            return Ok(None);
        }
    }
    Ok(Some(AwaitedApproval {
        pull_request: accepted.pull_request,
        head: checks.head_sha,
    }))
}

/// The task's pull request, way of approval and any dashboard approval of an
/// owner completion hold while a person may be asked to approve its landing.
fn pull_request_awaiting_a_person(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Result<Option<(u64, ApprovalWay, Option<ApprovedPin>)>, OrbitError> {
    let completion = TaskJob(rt).delivery_completion(&task.id)?;
    if matches!(completion, DeliveryCompletion::Live) || task::manual_merge_pending(rt, task)? {
        return Ok(None);
    }
    let hold = current_completion_hold(task.status, history);
    let held = hold.is_some();
    let asks_for_every_landing = rt.base().workflow_distributed_completion() == "review";
    let handed_off = task::inspect_task_execution_claims(rt.stored(), &task.id)?
        .into_iter()
        .find(|claim| claim.claim.phase == ExecutionClaimPhase::HandedOff);
    let Some(claim) = handed_off else {
        // A pull request opened by hand is known only by its link.
        let number = match task.github_pr_number() {
            Some(number) => number.parse().ok(),
            None => task::linked_delivery_head(history).map(|link| link.pull_request),
        };
        let (way, approved) = if let Some(hold) = hold {
            let approved = number
                .and_then(|number| super::owner_approval::approved_hold_head(history, hold, number))
                .map(|(head, base_branch)| ApprovedPin { head, base_branch });
            (Some(ApprovalWay::Hold), approved)
        } else if asks_for_every_landing && matches!(completion, DeliveryCompletion::NotAuthorized)
        {
            (Some(ApprovalWay::Review), None)
        } else {
            (None, None)
        };
        return Ok(way.zip(number).map(|(way, number)| (number, way, approved)));
    };
    // Revocation before the first start request leaves the row absent and
    // marks the claim invalidated; approval and landing both refuse it.
    if claim.landing_invalidated {
        return Ok(None);
    }
    let tasks = rt.stored().stores().tasks();
    let Some(accepted) = tasks.observe_accepted_handoff(&claim.claim.claim_id)? else {
        return Ok(None);
    };
    let HandoffDelivery::PullRequest { number } = accepted.handoff.candidate.delivery else {
        return Ok(None);
    };
    // The start request exists once the landing is authorized, by the owner's
    // policy or by an operator's approval.
    let way = match tasks
        .observe_landing_start_request(&accepted.handoff_id)?
        .map(|start| start.state)
    {
        None => {
            if held {
                Some(ApprovalWay::Hold)
            } else if asks_for_every_landing {
                Some(ApprovalWay::Review)
            } else {
                None
            }
        }
        Some(LandingStartState::Pending) => {
            let answered = task::operator_approved(rt.stored(), &accepted)
                || dashboard_approved_hold(rt, &accepted, hold);
            (held && !answered).then_some(ApprovalWay::Hold)
        }
        Some(LandingStartState::Revoked | LandingStartState::Completed) => None,
    };
    Ok(way.map(|way| (number, way, None)))
}

/// Whether a dashboard approval recorded beside the policy authorization
/// answers `hold`. An absent or unreadable approval does not: a later hold,
/// and a row whose scope does not match, still ask a person.
fn dashboard_approved_hold(
    rt: &Run,
    accepted: &orbit_types::workflow::handoff::AcceptedHandoff,
    hold: Option<&orbit_types::workflow::CompletionHold>,
) -> bool {
    let Some(hold) = hold else {
        return false;
    };
    let coordination = rt.stored().stores().task_coordination();
    let Ok(authorization) = coordination.observe_current_landing_authorization(accepted) else {
        return false;
    };
    coordination
        .observe_approved_completion_hold(&authorization)
        .ok()
        .flatten()
        .as_ref()
        == Some(hold)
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

/// Whether the records name someone other than the author as the reviewer. An
/// author that cannot be told is never ruled out.
///
/// The sessions that started the work, moved it to review or linked its pull
/// request are the author's, in this attempt and in every earlier one: one
/// model can write in one session and review in another, and a session that
/// names itself differently stays the same writer. Sending work back from
/// review is the reviewer's act and makes nobody an author.
///
/// Sessions alone decide only when each of those acts in the current attempt
/// names one; an operator's own link is an approval and no such act.
/// Otherwise part of the attempt was written by someone no session names, such
/// as a run, and the reviewer must also bear another name than the recorded
/// implementer. An earlier attempt never answers for the current one.
fn independent_of_the_author(
    task: &Task,
    history: &[TaskHistoryEntry],
    verdict: &TaskHistoryEntry,
    reviewer: &str,
) -> bool {
    fn session(entry: &TaskHistoryEntry) -> Option<&str> {
        entry
            .actor
            .as_ref()
            .and_then(|actor| actor.session_id.as_deref())
            .filter(|session| is_named_session(session))
    }
    let working =
        |status: TaskStatus| matches!(status, TaskStatus::InProgress | TaskStatus::Review);
    let by_the_author = |entry: &&TaskHistoryEntry| {
        task::links_a_delivery(entry)
            || entry.from_status != Some(TaskStatus::Review) && entry.to_status.is_some_and(working)
    };
    let reviewer_session = session(verdict);
    // One session can be recorded in clear here and as its digest there.
    if let Some(reviewer) = reviewer_session
        && history
            .iter()
            .filter(by_the_author)
            .filter_map(session)
            .any(|author| is_same_session(author, reviewer))
    {
        return false;
    }
    let attempt_start = history
        .iter()
        .rposition(|entry| entry.to_status.is_some_and(|status| !working(status)))
        .map_or(0, |last| last + 1);
    let mut attempt = history[attempt_start..]
        .iter()
        .filter(by_the_author)
        .filter(|entry| !task::is_operator_link(entry))
        .peekable();
    if attempt.peek().is_none() {
        return false;
    }
    if reviewer_session.is_some() && attempt.all(|entry| session(entry).is_some()) {
        return true;
    }
    task.implemented_by
        .as_deref()
        .is_some_and(|author| !author.trim().eq_ignore_ascii_case(reviewer.trim()))
}
