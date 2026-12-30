use chrono::{DateTime, Utc};
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{ObservedEvidence, PostHandoffEvidence};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::task::NativePublicationIdentity;
use crate::runtime::task_pr_forge::MergedPullRequest;

/// The statuses a task settles from.
pub(super) const SETTLEABLE_STATUSES: [TaskStatus; 4] = [
    TaskStatus::Blocked,
    TaskStatus::Backlog,
    TaskStatus::InProgress,
    TaskStatus::Review,
];

/// History event of the required-check evidence a landing observed on the
/// head it then merged. Its note is a [`HeadObservedEvidence`] naming the pull
/// request, head and merge commit. A settlement that cannot verify the merge
/// in the landing's own call reads it back, so a retry after a failed
/// post-merge read still proves the checks of that one merge.
pub(super) const PRE_MERGE_EVIDENCE_RECORDED_EVENT: &str = "pre_merge_evidence_recorded";

/// Post-handoff evidence observed on a specific pull request head before it
/// merged. Settlement admits it only for a merge of that same pull request,
/// head and (when known) merge commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HeadObservedEvidence {
    pr_number: u64,
    head_sha: String,
    merge_commit: Option<String>,
    evidence: ObservedEvidence,
}

impl HeadObservedEvidence {
    pub(super) fn new(
        pr_number: u64,
        head_sha: impl Into<String>,
        merge_commit: Option<String>,
        evidence: ObservedEvidence,
    ) -> Self {
        Self {
            pr_number,
            head_sha: head_sha.into(),
            merge_commit,
            evidence,
        }
    }

    /// The required-check evidence Orbit recorded in `history` for merges it
    /// made, oldest first. Only Orbit's own entries that name the merge
    /// commit count; an unreadable entry proves nothing.
    pub(super) fn recorded(history: &[TaskHistoryEntry], by: &str) -> Vec<Self> {
        history
            .iter()
            .filter(|entry| entry.event == PRE_MERGE_EVIDENCE_RECORDED_EVENT && entry.by == by)
            .filter_map(|entry| entry.note.as_deref())
            .filter_map(|note| serde_json::from_str::<Self>(note).ok())
            .filter(|bound| {
                bound.merge_commit.is_some()
                    && matches!(
                        bound.evidence.kind,
                        PostHandoffEvidence::RequiredChecks | PostHandoffEvidence::BubblewrapTests
                    )
            })
            .collect()
    }

    pub(super) fn matches_landing(&self, landing: &MergedPullRequest) -> bool {
        self.pr_number == landing.pull.number
            && self.head_sha.eq_ignore_ascii_case(&landing.head_sha)
            && self
                .merge_commit
                .as_deref()
                .is_none_or(|commit| commit.eq_ignore_ascii_case(&landing.merge_commit))
    }

    pub(super) fn evidence(&self) -> &ObservedEvidence {
        &self.evidence
    }

    /// The history entry recording this evidence of a merge Orbit made.
    pub(super) fn history_entry(&self, at: DateTime<Utc>, by: &str) -> TaskHistoryEntry {
        TaskHistoryEntry::new(at, by, PRE_MERGE_EVIDENCE_RECORDED_EVENT)
            .with_note(serde_json::to_string(self).ok())
    }
}

/// The pull request a landing call just merged, together with any pre-merge
/// evidence observed on that head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LandedPullRequest {
    pub(super) pr_number: u64,
    pub(super) head_sha: String,
    pub(super) merge_commit: String,
    pub(super) pre_merge: Vec<HeadObservedEvidence>,
}

impl LandedPullRequest {
    pub(super) fn matches_merged(&self, merged: &MergedPullRequest) -> bool {
        self.pr_number == merged.pull.number
            && self.head_sha.eq_ignore_ascii_case(&merged.head_sha)
            && self.merge_commit.eq_ignore_ascii_case(&merged.merge_commit)
    }
}

/// The single PR a requeue preserved for a backlog task.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BacklogDelivery {
    FailureHandoff(u64),
    OwnerPublication(u64),
}

impl NativePublicationIdentity {
    pub(super) fn matches_exact_merge(&self, merged: &MergedPullRequest) -> bool {
        self.number.parse::<u64>().ok() == Some(merged.pull.number)
            && orbit_types::plugin::is_sha1_commit_id(&merged.merge_commit)
            && self.url.as_deref() == Some(merged.url.as_str())
            && self.branch == merged.pull.head_branch
            && self.base_branch == merged.base_branch
            && self.head == merged.head_sha
    }
}

/// A task settled from its merged delivery PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalMergeSettlement {
    /// The settled task.
    pub task_id: String,
    /// The status the task settled from.
    pub previous_status: TaskStatus,
    /// The merged delivery PR.
    pub pr_number: u64,
    /// The branch it merged into.
    pub base_branch: String,
    /// The commit it merged as.
    pub merge_commit: String,
}

impl ExternalMergeSettlement {
    /// The shared settlement-row projection every surface serves.
    ///
    /// The [`ExternalMergeSettlementProfile::Cli`] row is the five settlement
    /// fields; [`ExternalMergeSettlementProfile::Http`] adds `status: "done"`.
    /// No renames or formatting changes: the field mapping is the one the CLI
    /// and HTTP paths each carried before.
    pub fn settlement_json(&self, profile: ExternalMergeSettlementProfile) -> Value {
        match profile {
            ExternalMergeSettlementProfile::Cli => json!({
                "task_id": self.task_id,
                "previous_status": self.previous_status,
                "pr_number": self.pr_number,
                "base_branch": self.base_branch,
                "merge_commit": self.merge_commit,
            }),
            ExternalMergeSettlementProfile::Http => json!({
                "task_id": self.task_id,
                "previous_status": self.previous_status,
                "status": "done",
                "pr_number": self.pr_number,
                "base_branch": self.base_branch,
                "merge_commit": self.merge_commit,
            }),
        }
    }
}

/// Which existing settlement-row contract a surface serves.
///
/// The CLI row carries the five settlement fields; the HTTP row carries those
/// five plus `status: "done"`. Each surface keeps its own envelope (the CLI
/// always serves `{settled: [...]}`, HTTP serves a bare row for one task);
/// the profile only selects the row shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalMergeSettlementProfile {
    /// `orbit task settle-merged`: the five settlement fields, no `status`.
    Cli,
    /// Dashboard HTTP row: the five fields plus `status`.
    Http,
}
