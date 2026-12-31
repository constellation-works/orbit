use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use serde::{Deserialize, Serialize};

/// History event recorded when the external-merge sweep sees a merged
/// delivery pull request it cannot settle. Its note is a
/// [`MergeSettlementRefusal`].
pub const MERGE_SETTLEMENT_REFUSED_EVENT: &str = "merge_settlement_refused";

/// Stable classification of why a merged delivery pull request could not
/// settle its task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeSettlementRefusalCode {
    /// An unmet-criteria hold (or unreadable unmet-criteria report) kept the
    /// task from settling.
    UnmetCriteriaHeld,
    /// The merged pull request head could not be verified against the
    /// published head, the reviewed head, or a clean base refresh.
    UnverifiedMergedHead,
    /// An operator decision remains open after the delivery merged.
    OpenOperatorDecision,
    /// Another settlement refusal kept the merged pull request from settling.
    SettlementRefused,
    /// No approval that counts names the merged head: an agent session's
    /// link was not written while the pull request was open.
    NotApproved,
    /// An agent session's link stands where a higher approval is required: a
    /// hold, an open decision or a review.
    ApprovalInsufficient,
}

impl MergeSettlementRefusalCode {
    /// Stable wire name for history notes, logs and attention items.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnmetCriteriaHeld => "unmet_criteria_held",
            Self::UnverifiedMergedHead => "unverified_merged_head",
            Self::OpenOperatorDecision => "open_operator_decision",
            Self::SettlementRefused => "settlement_refused",
            Self::NotApproved => "not_approved",
            Self::ApprovalInsufficient => "approval_insufficient",
        }
    }
}

/// Why the external-merge sweep refused to settle a task whose delivery pull
/// request merged. Stored as the JSON note of [`MERGE_SETTLEMENT_REFUSED_EVENT`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeSettlementRefusal {
    /// Stable refusal kind.
    pub code: MergeSettlementRefusalCode,
    /// The merged delivery pull request number.
    pub pull_request: u64,
    /// The merged pull request head commit SHA.
    pub head_sha: String,
    /// The merge commit SHA on the target branch, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_commit: Option<String>,
    /// One-line refusal reason.
    pub reason: String,
}

/// Result error for a sweep settlement attempt: either a durable refusal on a
/// merged delivery pull request (which the sweep records when the current
/// reason or head changes) or a transient/other error (logged only).
pub(super) enum SweepMergeError {
    Refused {
        refusal: Box<MergeSettlementRefusal>,
        error: Box<OrbitError>,
    },
    Other(Box<OrbitError>),
}

impl SweepMergeError {
    pub(super) fn refused(id: &str, refusal: MergeSettlementRefusal) -> Self {
        let error = refused(id, &refusal.reason);
        Self::refused_with_error(refusal, error)
    }

    pub(super) fn refused_with_error(refusal: MergeSettlementRefusal, error: OrbitError) -> Self {
        Self::Refused {
            refusal: Box::new(refusal),
            error: Box::new(error),
        }
    }

    pub(super) fn other(error: OrbitError) -> Self {
        Self::Other(Box::new(error))
    }

    pub(super) fn into_error(self) -> OrbitError {
        match self {
            Self::Refused { error, .. } | Self::Other(error) => *error,
        }
    }
}

impl From<OrbitError> for SweepMergeError {
    fn from(error: OrbitError) -> Self {
        Self::other(error)
    }
}

/// The command Orbit suggests for a look at pull request `number`. Without
/// `--json`, older `gh` versions ask GitHub for a field it retired and fail.
pub(crate) fn inspect_pull_request_command(number: u64) -> String {
    format!("gh pr view {number} --json url,state,headRefOid,mergeStateStatus,statusCheckRollup")
}

/// The newest sweep settlement refusal recorded during `task`'s current
/// `review` episode, along with when it was recorded.
///
/// Returns `None` when `task` is not in `review` or has no automation-written
/// [`MERGE_SETTLEMENT_REFUSED_EVENT`] entry at or after its latest transition
/// into `review`.
pub(crate) fn current_merge_settlement_refusal(
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Option<(DateTime<Utc>, MergeSettlementRefusal)> {
    if task.status != TaskStatus::Review {
        return None;
    }
    let slice = history_since_status(history, TaskStatus::Review);
    slice.iter().rev().find_map(|entry| {
        if entry.event != MERGE_SETTLEMENT_REFUSED_EVENT || !is_automation_actor(&entry.by) {
            return None;
        }
        let refusal =
            serde_json::from_str::<MergeSettlementRefusal>(entry.note.as_deref()?).ok()?;
        Some((entry.at, refusal))
    })
}

/// Whether the latest automation-written refusal in the current status episode
/// records `(pull_request, code, reason)`, and `head_sha` when given.
pub(super) fn hold_refusal_already_recorded(
    history: &[TaskHistoryEntry],
    status: TaskStatus,
    pull_request: u64,
    head_sha: Option<&str>,
    code: MergeSettlementRefusalCode,
    reason: &str,
) -> bool {
    history_since_status(history, status)
        .iter()
        .rev()
        .filter(|entry| {
            entry.event == MERGE_SETTLEMENT_REFUSED_EVENT && is_automation_actor(&entry.by)
        })
        .filter_map(|entry| {
            serde_json::from_str::<MergeSettlementRefusal>(entry.note.as_deref()?).ok()
        })
        .next()
        .is_some_and(|recorded| {
            recorded.pull_request == pull_request
                && head_sha.is_none_or(|head| recorded.head_sha.eq_ignore_ascii_case(head))
                && recorded.code == code
                && recorded.reason == reason
        })
}

/// Slice of `history` from the latest entry that moved the task into `status`
/// onward, or all of `history` when no such entry exists.
pub(super) fn history_since_status(
    history: &[TaskHistoryEntry],
    status: TaskStatus,
) -> &[TaskHistoryEntry] {
    match history
        .iter()
        .rposition(|entry| entry.to_status == Some(status))
    {
        Some(index) => &history[index..],
        None => history,
    }
}

pub(super) fn refused(id: &str, reason: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "task '{id}' does not settle from a merged delivery pull request: {reason}"
    ))
}

/// The reason in `error` without the prefix [`refused`] gives task `id`.
pub(super) fn bare_reason(id: &str, error: OrbitError) -> String {
    let message = match error {
        OrbitError::PolicyDenied(message) => message,
        error => reason(error),
    };
    let prefix = format!("task '{id}' does not settle from a merged delivery pull request: ");
    message
        .strip_prefix(&prefix)
        .map(str::to_string)
        .unwrap_or(message)
}

pub(super) fn reason(error: OrbitError) -> String {
    match error {
        OrbitError::InvalidInput(message)
        | OrbitError::ClaimRefused { message, .. }
        | OrbitError::InvalidInputDiagnostic { message, .. } => message,
        OrbitError::ForceOverridable(refusal) => refusal.message,
        error => error.to_string(),
    }
}
