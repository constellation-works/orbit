//! Mutation provenance that disqualifies read-only completion continuation,
//! and the audit of a drain resuming a completion the quota guard held.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::task::{TaskDecision, TaskHistoryEntry};

/// Written before a completion merge, auto-merge or local rebase is attempted.
/// Only a matching local refusal before dispatch can disprove a merge attempt.
pub const PR_COMPLETION_MUTATION_STARTED_EVENT: &str = "pr_completion_mutation_started";

/// Written when the local quota guard proves a particular merge was unsent.
pub const PR_COMPLETION_MUTATION_UNSENT_EVENT: &str = "pr_completion_mutation_unsent";

/// Written before a drain resumes a completion whose merge the local quota
/// guard refused, so the resumed worker never acts unaudited.
pub const MERGE_QUOTA_RECOVERY_EVENT: &str = "pr_merge_quota_recovered";

/// A drain's resume of a merge-quota-held completion, recorded on
/// [`MERGE_QUOTA_RECOVERY_EVENT`] as [`TaskDecision::MergeQuotaRecovery`]
/// beside the same fields as a JSON note.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeQuotaRecoveryRecord {
    /// The held pull request.
    pub pr_number: String,
    /// The held delivery run that was resumed.
    pub source_run_id: String,
    /// The run the resume started.
    pub resumed_run_id: String,
    /// Unix seconds at which the exhausted quota window ended.
    pub reset_epoch_seconds: u64,
    /// The same reset as an instant.
    pub reset_at: DateTime<Utc>,
    /// The 1-based recovery attempt for this pull request.
    pub attempt: usize,
    /// The drain run that resumed the delivery.
    pub drain_run_id: String,
}

impl MergeQuotaRecoveryRecord {
    /// Decode a [`MERGE_QUOTA_RECOVERY_EVENT`] history entry.
    ///
    /// A [`TaskDecision::MergeQuotaRecovery`] is authoritative even when the
    /// note disagrees. The JSON note is read only from an entry written before
    /// the decision existed, one with no decision; any other decision, or any
    /// other event, yields `None`.
    #[must_use]
    pub fn from_history_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.event != MERGE_QUOTA_RECOVERY_EVENT {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::MergeQuotaRecovery(record)) => Some(record.clone()),
            Some(_) => None,
            None => serde_json::from_str(entry.note.as_deref()?).ok(),
        }
    }
}

/// Quota evidence that discharges one write-ahead merge attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrCompletionMutationUnsent {
    /// The unique attempt identifier written before invoking the operation.
    pub attempt_id: String,
    /// The batch that owns the reviewed publication.
    pub run_id: String,
    /// The pull request selector passed to the operation.
    pub pr_number: String,
    /// The exhausted GitHub quota bucket.
    pub resource: String,
    /// Unix seconds at which the exhausted window ends.
    pub reset_epoch_seconds: u64,
}

/// Write-ahead records paired with any later system proof that the exact
/// merge attempt was never sent. Legacy or malformed starts stay unmatched.
pub fn pr_completion_mutation_attempts(
    history: &[TaskHistoryEntry],
) -> impl Iterator<Item = (&TaskHistoryEntry, Option<PrCompletionMutationUnsent>)> {
    let proofs: BTreeMap<_, _> = history
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            entry.event == PR_COMPLETION_MUTATION_UNSENT_EVENT && entry.by == "system"
        })
        .filter_map(|(index, entry)| {
            let proof: PrCompletionMutationUnsent =
                serde_json::from_str(entry.note.as_deref()?).ok()?;
            if proof.attempt_id.is_empty()
                || proof.run_id.is_empty()
                || proof.pr_number.is_empty()
                || !matches!(proof.resource.as_str(), "core" | "graphql")
                || proof.reset_epoch_seconds == 0
            {
                return None;
            }
            Some((proof.attempt_id.clone(), (index, proof)))
        })
        .collect();
    history
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.event == PR_COMPLETION_MUTATION_STARTED_EVENT)
        .map(move |(index, entry)| {
            let proof = (|| {
                let note: Value = serde_json::from_str(entry.note.as_deref()?).ok()?;
                if entry.by != "system"
                    || !matches!(note["operation"].as_str(), Some("merge" | "auto_merge"))
                {
                    return None;
                }
                let (proof_index, proof) = proofs.get(note["attempt_id"].as_str()?)?;
                (*proof_index > index
                    && note["run_id"] == proof.run_id
                    && note["pr_number"] == proof.pr_number)
                    .then(|| proof.clone())
            })();
            (entry, proof)
        })
}

/// Whether a merge or auto-merge may have been sent. Unknown operations are
/// treated as merges so an unreadable write-ahead record stays fail-closed.
pub fn pr_completion_has_merge_provenance(history: &[TaskHistoryEntry]) -> bool {
    pr_completion_mutation_attempts(history).any(|(entry, unsent)| {
        unsent.is_none()
            && !entry
                .note
                .as_deref()
                .and_then(|note| serde_json::from_str::<Value>(note).ok())
                .is_some_and(|note| note["operation"] == "rebase")
    })
}

/// Whether this task has ever admitted a repair or attempted a completion mutation.
///
/// Unreadable reservations cannot prove absence of a mutation. Prior task
/// repairs retain their governed recovery route even when they produced the
/// same commit/tree.
pub fn pr_completion_has_mutation_provenance(history: &[TaskHistoryEntry]) -> bool {
    history.iter().any(|entry| {
        matches!(
            entry.event.as_str(),
            super::PR_AUTO_FIX_ADMITTED_EVENT
                | super::PR_AUTO_FIX_PUSHED_EVENT
                | super::PR_BASE_UPDATE_RESERVED_EVENT
                | super::PR_INFRASTRUCTURE_RESERVED_EVENT
                | crate::workflow::SOURCE_REPAIR_RESERVED
                | crate::workflow::SOURCE_REPAIR_LINKED
        )
    }) || pr_completion_mutation_attempts(history).any(|(_, unsent)| unsent.is_none())
}
