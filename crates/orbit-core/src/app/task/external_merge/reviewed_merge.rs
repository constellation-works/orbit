//! A merge by hand of exactly the head an independent security review accepted
//! releases a completion hold. The forge names an account and not a person, so
//! the review is what counts, and the merge only has to be one Orbit did not
//! send. It releases nothing else: an open decision, a claim, an unmet or a
//! post-deploy criterion hold as before.

use orbit_common::OrbitError;
use orbit_engine::HandoffHeadVerificationError;
use orbit_store::contract::AuditEventFilter;
use orbit_types::desktop::DesktopReviewDecision;
use orbit_types::task::{RecordedReviewVerdict, Task, TaskHistoryEntry};
use orbit_types::workflow::handoff::HandoffDelivery;
use orbit_types::workflow::{PullRequestStatus, pr_completion_has_merge_provenance};
use serde_json::json;

use crate::app::task;
use super::candidate::stopped_landing_handoff;
use crate::app::task::awaiting_approval::{independent_of_the_author, newest_independent_verdict};
use crate::app::task::desktop::pull_number;
use crate::runtime::{Run, Stored};
use crate::runtime::task_pr_forge::MergedPullRequest;

/// The most merge audit rows one pull request can have before the answer is
/// taken to be that Orbit sent its merge.
const MERGE_ROWS: usize = 1000;

/// The review a merge by hand stands on.
struct ReviewedMerge {
    reviewer: String,
    head: String,
}

impl ReviewedMerge {
    /// What a close that stands on this review records.
    fn close_note(&self) -> String {
        format!(
            "; {} passed a security review of head {}; merged on GitHub, person not known",
            self.reviewer, self.head
        )
    }
}

/// A security verdict that may be recorded while a claim holds the task. The
/// claim refuses every other write, and this one changes no status, claim,
/// authority or criterion: it leaves the review that a merge by hand of the
/// stopped delivery stands on.
pub(crate) struct ClaimedReview {
    handoff_id: String,
}

/// The admission of a security verdict on `head` of `url` under the claim that
/// holds `task`: the handoff's owner landing has stopped, and `head` is the
/// accepted candidate or that candidate brought up to its base. `None` leaves
/// the claim to refuse the write. Reads git, so never call it under a task's
/// write lock.
pub(crate) fn claimed_review(
    rt: &Run,
    task: &Task,
    url: &str,
    head: &str,
) -> Result<Option<ClaimedReview>, OrbitError> {
    let Some(accepted) = stopped_landing_handoff(rt.stored(), task)? else {
        return Ok(None);
    };
    let candidate = &accepted.handoff.candidate;
    let number = pull_number(url);
    if !matches!(
        candidate.delivery,
        HandoffDelivery::PullRequest { number: delivered } if number == Some(delivered)
    ) {
        return Ok(None);
    }
    if head != candidate.candidate.commit {
        let status = PullRequestStatus::from_status_response(&json!({"pull_request":{
            "number":number, "url":url, "state":"OPEN",
            "headRefName":candidate.source_branch,
            "baseRefName":candidate.landing_branch, "headRefOid":head,
        }}));
        match orbit_engine::verify_handoff_pull_request_head(
            rt.base().env(),
            &rt.base().paths().repo_root,
            candidate,
            &status,
        ) {
            Ok(()) => {}
            Err(HandoffHeadVerificationError::Mismatch(_)) => return Ok(None),
            Err(HandoffHeadVerificationError::Failed(error)) => return Err(error),
        }
    }
    Ok(Some(ClaimedReview {
        handoff_id: accepted.handoff_id,
    }))
}

/// [`claimed_review`] as the write lock repeats it, and the one thing only the
/// verdict itself shows: that someone other than the author gave it.
pub(crate) fn check_claimed_review(
    rt: &Stored,
    task: &Task,
    verdict: &TaskHistoryEntry,
    reviewer: &str,
    admitted: &ClaimedReview,
) -> Result<(), OrbitError> {
    let stopped = stopped_landing_handoff(rt, task)?;
    if stopped.is_none_or(|accepted| accepted.handoff_id != admitted.handoff_id) {
        return Err(OrbitError::InvalidInput(
            "the claim's owner landing changed since the review was admitted".into(),
        ));
    }
    let history = task::get_task_history(rt, &task.id)?;
    if !independent_of_the_author(task, &history, verdict, reviewer) {
        return Err(OrbitError::InvalidInput(
            "a security review under an execution claim must come from someone other than \
             the author"
                .into(),
        ));
    }
    Ok(())
}

/// What a close of task `id` adds to its landing note when `merged` stands on
/// a review: nothing otherwise. The write rechecks the task it was read for.
pub(super) fn review_close_note(
    rt: &Stored,
    id: &str,
    merged: &MergedPullRequest,
) -> Result<String, OrbitError> {
    let task = task::get_task(rt, id)?;
    let history = task::get_task_history(rt, id)?;
    Ok(review_of(rt, &task, &history, merged)?
        .map(|review| review.close_note())
        .unwrap_or_default())
}

/// The review that lets `merged` release the completion holds of `task`, or
/// what is missing. Local reads only, so a write lock may hold around it.
fn review_of(
    rt: &Stored,
    task: &Task,
    history: &[TaskHistoryEntry],
    merged: &MergedPullRequest,
) -> Result<Result<ReviewedMerge, String>, OrbitError> {
    let number = merged.pull.number;
    let head = merged.head_sha.as_str();
    let Some((entry, verdict)) = newest_independent_verdict(task, history, number, head) else {
        return Ok(Err(missing_review(history, number, head)));
    };
    let why = if verdict.decision != DesktopReviewDecision::Accept {
        "the newest independent review of the merged head asks for changes"
    } else if !verdict.security_review {
        "the newest independent review of the merged head is not a security review"
    } else if entry.at >= merged.merged_at {
        "the security review of the merged head was recorded after the merge"
    } else if sent_by_orbit(rt, history, number)? {
        "Orbit sent a merge of this pull request, so it does not count as a merge by hand"
    } else {
        return Ok(Ok(ReviewedMerge {
            reviewer: verdict.reviewer.clone(),
            head: head.to_string(),
        }));
    };
    Ok(Err(why.to_string()))
}

/// `hold`, with what is missing, unless the review of `merged` releases it.
pub(super) fn unreleased(
    rt: &Stored,
    task: &Task,
    history: &[TaskHistoryEntry],
    merged: &MergedPullRequest,
    hold: String,
) -> Result<Option<String>, OrbitError> {
    Ok(review_of(rt, task, history, merged)?
        .err()
        .map(|missing| format!("{hold}; {missing}")))
}

/// Why no independent verdict covers `head` of pull request `number`.
fn missing_review(history: &[TaskHistoryEntry], number: u64, head: &str) -> String {
    let verdicts = || {
        history
            .iter()
            .filter_map(RecordedReviewVerdict::from_entry)
            .filter(|verdict| pull_number(&verdict.pull_request) == Some(number))
    };
    if verdicts().any(|verdict| verdict.head == head) {
        return "no one the records tell apart from the author reviewed the merged head".into();
    }
    match verdicts()
        .rfind(|verdict| verdict.security_review)
        .map(|verdict| &verdict.head)
    {
        Some(reviewed) => {
            format!("the security review covers head {reviewed}, not the merged head")
        }
        None => "no independent security review covers the merged head".into(),
    }
}

/// Whether Orbit may have sent a merge of pull request `number`. Only a
/// request the forge refused or never received proves that it did not, so
/// every other trace counts as sent.
fn sent_by_orbit(
    rt: &Stored,
    history: &[TaskHistoryEntry],
    number: u64,
) -> Result<bool, OrbitError> {
    if pr_completion_has_merge_provenance(history) {
        return Ok(true);
    }
    let rows = rt
        .stores()
        .host_store()
        .read()?
        .audit_event()
        .list(&AuditEventFilter {
            target_type: Some("pull_request".into()),
            target_id: Some(number.to_string()),
            workspace_id: rt.base().workspace_id().ok(),
            limit: MERGE_ROWS,
            ..AuditEventFilter::default()
        })?;
    if rows.len() == MERGE_ROWS {
        return Ok(true);
    }
    let (mut requested, mut unsent) = (0, 0);
    for row in rows.iter().filter(|row| row.command == "pr_merge") {
        match row.subcommand.as_deref() {
            Some("requested") => requested += 1,
            Some("refused") => unsent += 1,
            Some("failed") if proves_unsent(row.arguments_json.as_deref()) => unsent += 1,
            Some("failed") => {}
            _ => return Ok(true),
        }
    }
    Ok(requested > unsent)
}

fn proves_unsent(arguments: Option<&str>) -> bool {
    arguments
        .and_then(|arguments| serde_json::from_str::<serde_json::Value>(arguments).ok())
        .is_some_and(|arguments| {
            let unsent = &arguments["merge_not_sent"];
            !unsent.is_null() && unsent != &serde_json::Value::Bool(false)
        })
}
