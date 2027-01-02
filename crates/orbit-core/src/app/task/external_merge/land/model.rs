//! The values a landing passes between its steps, and its refusals.

use orbit_common::OrbitError;
use orbit_types::task::TaskStatus;
use serde::Serialize;
use std::time::Duration;

use crate::app::task;
use crate::app::task::external_merge::model::{HeadObservedEvidence, LandedPullRequest};
use crate::runtime::task_pr_forge::PullRequestBlockers;

/// How long a landing waits while GitHub reports mergeability `UNKNOWN`.
///
/// A push to the base branch makes every open pull request `UNKNOWN` until
/// GitHub recomputes, often for 30–60 seconds on a busy integration branch.
/// Landing reads again after 5, 10, 20 and 40 seconds, then once more with
/// whatever of this budget remains, and then refuses with the same
/// `pull request #N mergeability is unknown` error. A reported conflict is
/// refused on the first read. The bound is fixed: the delay is GitHub's
/// recomputation, not an operator policy, so it is not a workspace setting.
pub(super) const MERGEABILITY_UNKNOWN_BUDGET: Duration = Duration::from_secs(90);

/// Backoff before each further read, in seconds. The last read uses whatever
/// of [`MERGEABILITY_UNKNOWN_BUDGET`] remains after these steps.
pub(super) const MERGEABILITY_UNKNOWN_BACKOFF_SECS: [u64; 4] = [5, 10, 20, 40];

/// The audit step a merge requested through `orbit.workflow.land` names.
pub(in crate::app::task::external_merge) const LAND_TOOL_MERGE_STEP: &str = "workflow.land";

/// The stable code a refused landing's error starts with.
pub const TASK_LANDING_REFUSED: &str = "task_landing_refused";

/// A landed delivery pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskPullRequestLanding {
    /// The landed task.
    pub task_id: String,
    /// The merged pull request.
    pub pull_request: u64,
    /// The commit it merged as.
    pub merge_commit: String,
    /// The task's status after the call: `done`, or `review` when the merge
    /// has not settled yet.
    pub status: TaskStatus,
    /// Why the merged task did not settle in this call. The owner's next
    /// settlement pass completes it; merging again is neither needed nor possible.
    pub settlement_pending: Option<String>,
}

/// The open delivery pull requests a task has.
pub(in crate::app::task::external_merge) enum OpenDelivery {
    /// None of the task's recorded pull requests is open.
    None,
    /// Exactly one open pull request delivers the task into its target branch.
    One { number: u64, target_branch: String },
    /// Several open pull requests deliver the task, ascending. Which one lands
    /// is not Orbit's choice.
    Several(Vec<u64>),
}

/// Outcome of checking a delivery pull request a second time and asking the
/// forge to merge it.
pub(in crate::app::task::external_merge) enum DeliveryMergeOutcome {
    /// The forge merged the pull request, with the evidence observed on its head.
    Merged {
        head_sha: String,
        merge_commit: String,
        pre_merge: Vec<HeadObservedEvidence>,
    },
    /// Mergeability could not be read (`None` or `PullRequestMergeabilityUnknown`).
    BlockersUnavailable { reason: String },
    /// The pull request head moved from the judged `expected_head`.
    HeadChanged,
    /// The pull request conflicts with its base.
    Conflicting,
    /// Required checks are no longer ready (`failed`, `pending`, or absent
    /// passed checks when `require_passed_check` is set).
    ChecksNotReady {
        failed: Vec<String>,
        pending: Vec<String>,
    },
    /// The pull request no longer targets `expected_base`, or the base it was
    /// judged on moved its tip or required-check policy before the merge.
    TargetBranchChanged { reason: String },
    /// Required pre-landing review does not cover the pull request head
    /// (neither exact match nor conflict-free base refresh merges).
    ReviewNotSettled,
    /// No verified hosted pass covers an outstanding Bubblewrap criterion.
    CriteriaNotReady { reason: String },
    /// The forge refused the merge because the base branch moved concurrently;
    /// nothing merged and the next sweep may try again.
    BaseModified { reason: String },
    /// The forge itself refused the merge request.
    ForgeRefused { reason: String },
    /// A pre-send read or audit failed, so no merge request reached the forge.
    /// This is not a refusal: nothing was judged, and a later attempt may
    /// merge the same head.
    NotSent { reason: String },
}

impl DeliveryMergeOutcome {
    pub(in crate::app::task::external_merge) fn into_merge(
        self,
        id: &str,
        number: u64,
    ) -> Result<LandedPullRequest, OrbitError> {
        match self {
            Self::Merged {
                head_sha,
                merge_commit,
                pre_merge,
            } => Ok(LandedPullRequest {
                pr_number: number,
                head_sha,
                merge_commit,
                pre_merge,
            }),
            Self::BlockersUnavailable { reason } | Self::TargetBranchChanged { reason } => {
                Err(landing_refused(id, reason))
            }
            Self::HeadChanged => Err(landing_refused(
                id,
                format_args!("pull request #{number} head changed since it was judged"),
            )),
            Self::Conflicting => Err(landing_refused(
                id,
                format_args!("pull request #{number} conflicts with its base"),
            )),
            Self::ChecksNotReady { failed, pending } => Err(landing_refused(
                id,
                format_args!(
                    "pull request #{number} has required checks failed {failed:?} and unfinished {pending:?}"
                ),
            )),
            Self::ReviewNotSettled => Err(landing_refused(
                id,
                format_args!(
                    "the required pre-landing review does not cover pull request #{number} head"
                ),
            )),
            Self::CriteriaNotReady { reason } => Err(landing_refused(id, reason)),
            Self::BaseModified { reason } | Self::ForgeRefused { reason } => Err(landing_refused(
                id,
                format_args!("the forge refused to merge pull request #{number}: {reason}"),
            )),
            // Not a landing refusal: the merge was never requested, so the
            // caller sees the underlying failure.
            Self::NotSent { reason } => Err(merge_not_sent(number, reason)),
        }
    }
}

pub(super) enum KnownMergeBlockers {
    Ready(Box<PullRequestBlockers>),
    Unavailable(String),
}

pub(in crate::app::task::external_merge) struct DeliveryMergePin<'a> {
    pub(in crate::app::task::external_merge) head: Option<&'a str>,
    pub(in crate::app::task::external_merge) head_branch: Option<&'a str>,
    pub(in crate::app::task::external_merge) url: Option<&'a str>,
    pub(in crate::app::task::external_merge) base: &'a str,
    pub(in crate::app::task::external_merge) publication:
        Option<&'a task::NativePublicationIdentity>,
    pub(in crate::app::task::external_merge) delivery_run: Option<&'a str>,
}

/// The failure of a merge that was never requested. It is not a landing
/// refusal, so callers treat it as an ordinary retryable error.
pub(in crate::app::task::external_merge) fn merge_not_sent(
    number: u64,
    reason: impl std::fmt::Display,
) -> OrbitError {
    OrbitError::Execution(format!(
        "pull request #{number} was not merged; no merge request was sent: {reason}"
    ))
}

pub(in crate::app::task::external_merge) fn landing_refused(
    id: &str,
    reason: impl std::fmt::Display,
) -> OrbitError {
    OrbitError::PolicyDenied(format!(
        "{TASK_LANDING_REFUSED}: task '{id}' did not land: {reason}"
    ))
}

/// Refuse landing when `observed_base` does not match the `expected_base`
/// established during candidate selection.
pub(in crate::app::task::external_merge) fn ensure_delivery_target_branch(
    number: u64,
    observed_base: Option<&str>,
    expected_base: &str,
) -> Result<(), String> {
    if observed_base == Some(expected_base) {
        return Ok(());
    }
    Err(format!(
        "pull request #{number} targets {}, not its delivery target branch {expected_base}",
        observed_base.unwrap_or("no branch")
    ))
}
