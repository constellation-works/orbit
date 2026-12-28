//! What a delivery link written by an agent session is held to.
//!
//! An operator's link is the operator's approval of the head it names. A
//! session's link is a narrower thing: it shows which head was named, by
//! which session, while the pull request was open. It is no review, and it
//! never stands over a hold rule that matches the linked diff, a hold on the
//! task, an open decision or a required review.

use orbit_common::OrbitError;
use orbit_types::identity::RecordActor;
use serde::{Deserialize, Serialize};

use super::interrupted::standing_hold;
use super::manual_link::{LinkedManualDelivery, ManualDeliveryLink};
use super::refusal::{MergeSettlementRefusal, MergeSettlementRefusalCode, SweepMergeError};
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
        ))
    } else {
        higher_approval_needed(rt, task_id, linked, merged)
            .map_err(SweepMergeError::other)?
            .map(|why| (MergeSettlementRefusalCode::ApprovalInsufficient, why))
    };
    let Some((code, why)) = doubt else {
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
                "pull request #{number} merged at {head}, but {why}. The operator approves that \
                 head with `orbit task update {task_id} --delivery-pr {number} --delivery-head \
                 {head}`",
                head = merged.head_sha
            ),
        },
    ))
}

/// What asks for more than a session's link on this merge, if anything.
fn higher_approval_needed(
    rt: &Run,
    task_id: &str,
    linked: &LinkedManualDelivery,
    merged: &MergedPullRequest,
) -> Result<Option<String>, OrbitError> {
    let task = task::get_task(rt.stored(), task_id)?;
    let history = task::get_task_history(rt.stored(), task_id)?;
    if let Some(hold) = standing_hold(&task, &history) {
        return Ok(Some(hold));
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
        return Ok(Some(hold.summary()));
    }
    if !TaskReview(rt).handoff_landing_review_ready(&task, Some(&merged.head_sha), None)? {
        return Ok(Some(
            "the required review does not cover that head".to_string(),
        ));
    }
    Ok(None)
}
