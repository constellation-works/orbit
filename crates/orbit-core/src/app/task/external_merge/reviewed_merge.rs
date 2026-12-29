//! A merge by hand of exactly the head an independent security review accepted
//! releases a completion hold. The forge names an account and not a person, so
//! the review is what counts, and the merge only has to be one Orbit did not
//! send. It releases nothing else: an open decision, a claim, an unmet or a
//! post-deploy criterion hold as before.

use orbit_common::OrbitError;
use orbit_store::contract::AuditEventFilter;
use orbit_types::desktop::DesktopReviewDecision;
use orbit_types::task::{RecordedReviewVerdict, Task, TaskHistoryEntry};
use orbit_types::workflow::pr_completion_has_merge_provenance;

use crate::app::task;
use crate::app::task::awaiting_approval::newest_independent_verdict;
use crate::app::task::desktop::pull_number;
use crate::runtime::Stored;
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
