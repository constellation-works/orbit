//! What a delivery link written by an agent session is held to.
//!
//! An operator's link is the operator's approval of the head it names. A
//! session's link is a narrower thing: it shows which head was named, by
//! which session, while the pull request was open. It is no review, and it
//! never stands over a hold rule that matches the linked diff, a hold on the
//! task, an open decision or a required review.

use orbit_common::OrbitError;
use orbit_types::identity::RecordActor;
use orbit_types::workflow::current_completion_hold;
use serde::{Deserialize, Serialize};

use super::interrupted::standing_hold;
use super::manual_link::{LinkedManualDelivery, ManualDeliveryLink};
use super::refusal::{MergeSettlementRefusal, MergeSettlementRefusalCode, SweepMergeError};
use super::reviewed_merge::unreleased;
use crate::app::port::TaskReview;
use crate::app::task::{self, TaskReviewPort};
use crate::runtime::Run;
use crate::runtime::task_pr_forge::MergedPullRequest;

/// What only an agent session's link records. The agent and model are what
/// the session reported about itself; Orbit verifies neither.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionLink {
    /// The agent the session writes as.
    pub(super) reported_agent: String,
    /// The model the session reported.
    pub(super) reported_model: String,
    /// The machine a remote session called from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) caller_machine_id: Option<String>,
    /// Whether the forge answered, as the link was written, that the pull
    /// request was open at the linked head.
    pub(super) open_at_link: bool,
}

impl SessionLink {
    /// The record of the session writing as agent `by` and recorded as
    /// `actor`, or `None` when it reports no model; such a writer is refused
    /// before the link is kept.
    pub(super) fn reported(
        by: &str,
        actor: Option<&RecordActor>,
        caller_machine_id: Option<String>,
        open_at_link: bool,
    ) -> Option<Self> {
        Some(Self {
            reported_agent: by.trim().to_string(),
            reported_model: actor?.model.clone()?,
            caller_machine_id,
            open_at_link,
        })
    }
}

/// Whether `new`, written after the merge, names what the session link
/// `standing` already named while the pull request was open.
pub(super) fn repeats_after_merge(standing: &ManualDeliveryLink, new: &ManualDeliveryLink) -> bool {
    let open = |link: &ManualDeliveryLink| link.session.as_ref().map(|by| by.open_at_link);
    open(standing) == Some(true)
        && open(new) == Some(false)
        && standing.pull_request == new.pull_request
        && standing.head_sha == new.head_sha
}

/// Refuse a merge that a session's link alone cannot close. An operator's
/// link passes: it is the operator's own approval.
pub(super) fn require_approval(
    rt: &Run,
    task_id: &str,
    linked: &LinkedManualDelivery,
    merged: &MergedPullRequest,
) -> Result<(), SweepMergeError> {
    let Some(session) = &linked.link.session else {
        return Ok(());
    };
    let number = linked.link.pull_request;
    let doubt = if !session.open_at_link || merged.merged_at <= linked.at {
        Some((
            MergeSettlementRefusalCode::NotApproved,
            "the session's link was not written while the pull request was open".to_string(),
            relink(task_id, number, &merged.head_sha),
        ))
    } else {
        higher_approval_needed(rt, task_id, linked, merged)
            .map_err(|error| SweepMergeError::other(unread(task_id, number, &error)))?
            .map(|(why, ends)| (MergeSettlementRefusalCode::ApprovalInsufficient, why, ends))
    };
    let Some((code, why, ends)) = doubt else {
        return Ok(());
    };
    Err(SweepMergeError::refused(
        task_id,
        MergeSettlementRefusal {
            code,
            pull_request: number,
            head_sha: merged.head_sha.clone(),
            merge_commit: Some(merged.merge_commit.clone()),
            reason: format!(
                "pull request #{number} merged at {head}, but {why}. {ends}",
                head = merged.head_sha
            ),
        },
    ))
}

/// A passing failure to read what a session's link is held to. It says
/// nothing about the task, so nothing is recorded and a later pass reads it
/// again. A doubt about the merge is a recorded refusal instead, including a
/// diff that was fetched and still cannot be listed.
fn unread(task_id: &str, number: u64, error: &OrbitError) -> OrbitError {
    OrbitError::Execution(format!(
        "task '{task_id}' is not settled yet: what an agent session's link to pull request \
         #{number} is held to could not be read, so nothing was decided or recorded; retry \
         once it can be read: {error}"
    ))
}

/// The act that ends a doubt an operator's own link answers.
fn relink(task_id: &str, number: u64, head: &str) -> String {
    format!(
        "The operator reads the merged head and approves it with `orbit task update {task_id} \
         --delivery-pr {number} --delivery-head {head}`"
    )
}

/// What asks for more than a session's link on this merge, if anything, and
/// the act that ends it. A hold, a decision and a required review stand
/// against an operator's link too, so linking again ends none of them.
fn higher_approval_needed(
    rt: &Run,
    task_id: &str,
    linked: &LinkedManualDelivery,
    merged: &MergedPullRequest,
) -> Result<Option<(String, String)>, OrbitError> {
    let task = task::get_task(rt.stored(), task_id)?;
    let history = task::get_task_history(rt.stored(), task_id)?;
    if let Some(hold) = standing_hold(rt.stored(), &task, &history, merged)? {
        let ends = if current_completion_hold(task.status, &history).is_some() {
            format!("The operator answers the hold: `orbit task update {task_id} --approve`")
        } else {
            "The operator answers the decision, and a later pass settles".to_string()
        };
        return Ok(Some((hold, ends)));
    }
    let rules = rt.base().completion_hold_rules();
    if !rules.is_empty()
        && let Some(hold) = orbit_engine::merged_pull_completion_hold(
            rt.base().env(),
            rules,
            &task,
            &rt.base().paths().repo_root,
            &orbit_engine::MergedPullDiff {
                head_sha: &merged.head_sha,
                merge_commit: &merged.merge_commit,
                base_branch: &merged.base_branch,
                head_branch: &linked.link.head_branch,
                pull_request: linked.link.pull_request,
            },
            "manual delivery link",
        )?
    {
        if let Some(why) = unreleased(rt.stored(), &task, &history, merged, hold.summary())? {
            let ends = relink(task_id, linked.link.pull_request, &merged.head_sha);
            return Ok(Some((why, ends)));
        }
    }
    if !TaskReview(rt).handoff_landing_review_ready(&task, Some(&merged.head_sha), None)? {
        return Ok(Some((
            "the required review does not cover that head".to_string(),
            "Only Orbit's review certificate for that head ends this".to_string(),
        )));
    }
    Ok(None)
}
