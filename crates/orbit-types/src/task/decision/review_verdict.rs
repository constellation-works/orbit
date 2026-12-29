//! A review verdict Orbit accepted through a task update, recorded on
//! [`REVIEW_VERDICT_RECORDED_EVENT`].
//!
//! Anyone who can comment can imitate the verdict's comment, so readers use
//! this record only. It says what a reviewer reported and at which head. The
//! reviewer names itself, so the record approves nothing. It releases a
//! completion hold only after a merge by hand of the head it accepted as a
//! security review.

use serde::{Deserialize, Serialize};

use super::TaskDecision;
use crate::desktop::DesktopReviewDecision;
use crate::task::TaskHistoryEntry;

/// History event Orbit writes when it accepts a review verdict on the head of
/// a task's linked pull request.
pub const REVIEW_VERDICT_RECORDED_EVENT: &str = "review_verdict_recorded";

/// The verdict, the exact head it covers and who reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedReviewVerdict {
    /// What the reviewer decided.
    pub decision: DesktopReviewDecision,
    /// The pull request head Orbit read from the forge when it accepted the
    /// verdict.
    pub head: String,
    /// The pull request's URL.
    pub pull_request: String,
    /// The reviewer's name as the write recorded it.
    pub reviewer: String,
    /// Whether the reviewer reported a security review. False on a record
    /// written before reviewers could say so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub security_review: bool,
}

impl RecordedReviewVerdict {
    /// The verdict `entry` records. Its note and any comment are never read.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<&Self> {
        match &entry.decision {
            Some(TaskDecision::ReviewVerdict(verdict))
                if entry.event == REVIEW_VERDICT_RECORDED_EVENT =>
            {
                Some(verdict)
            }
            _ => None,
        }
    }
}
