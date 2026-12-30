//! Mutation provenance that disqualifies read-only completion continuation,
//! and the audit of a drain resuming a completion the quota guard held.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use super::ledger::read_pr_ledger_note;
use crate::task::{TaskDecision, TaskHistoryEntry};
use crate::workflow::{DeliveryRefusal, PrLedgerError};

/// Written before a completion merge, auto-merge, local rebase or local
/// base-refresh merge is attempted. Only a matching local refusal before
/// dispatch can disprove a merge attempt.
pub const PR_COMPLETION_MUTATION_STARTED_EVENT: &str = "pr_completion_mutation_started";

/// Written when the local quota guard proves a particular merge was unsent.
pub const PR_COMPLETION_MUTATION_UNSENT_EVENT: &str = "pr_completion_mutation_unsent";

/// Written before a drain resumes a completion whose merge the local quota
/// guard refused, so the resumed worker never acts unaudited.
pub const MERGE_QUOTA_RECOVERY_EVENT: &str = "pr_merge_quota_recovered";

/// Task event recording one check re-trigger for a pull request head,
/// written before the forge is asked.
pub const PR_CHECKS_RETRIGGER_EVENT: &str = "pr_checks_retrigger_requested";

/// One check re-trigger requested for a pull request head, recorded on
/// [`PR_CHECKS_RETRIGGER_EVENT`] as [`TaskDecision::PrChecksRetrigger`]
/// beside the same fields as a JSON note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrChecksRetrigger {
    /// Pull request number whose checks were re-triggered.
    pub pr_number: String,
    /// Head commit SHA that was re-triggered.
    pub head_sha: String,
    /// Unix epoch milliseconds when the re-trigger was recorded.
    pub requested_at_ms: u64,
    /// The run that requested the re-trigger, or `None` when absent.
    pub run_id: Option<String>,
}

impl PrChecksRetrigger {
    /// Decode a [`PR_CHECKS_RETRIGGER_EVENT`] history entry; `Ok(None)` for
    /// another event.
    ///
    /// A [`TaskDecision::PrChecksRetrigger`] is authoritative even when the
    /// note disagrees. The JSON note is read only from an entry with no
    /// decision, written before the decision existed. Any other decision is
    /// not a re-trigger record.
    ///
    /// # Errors
    ///
    /// The entry is this event with no decision and no readable note: the
    /// re-trigger it recorded is unknown.
    pub fn from_ledger_entry(entry: &TaskHistoryEntry) -> Result<Option<Self>, PrLedgerError> {
        if entry.event != PR_CHECKS_RETRIGGER_EVENT {
            return Ok(None);
        }
        match &entry.decision {
            Some(TaskDecision::PrChecksRetrigger(record)) => Ok(Some(record.clone())),
            Some(_) => Ok(None),
            None => read_pr_ledger_note(entry).map(Some),
        }
    }
}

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
    /// The recovery a [`MERGE_QUOTA_RECOVERY_EVENT`] entry records; `None` for
    /// another event and for an entry [`Self::from_ledger_entry`] refuses.
    #[must_use]
    pub fn from_history_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        Self::from_ledger_entry(entry).ok().flatten()
    }

    /// Decode a [`MERGE_QUOTA_RECOVERY_EVENT`] history entry; `Ok(None)` for
    /// another event.
    ///
    /// A [`TaskDecision::MergeQuotaRecovery`] is authoritative even when the
    /// note disagrees. The JSON note is read only from an entry with no
    /// decision, written before the decision existed. Any other decision is
    /// not a recovery.
    ///
    /// # Errors
    ///
    /// The entry is this event with no decision and no readable note: the
    /// recovery it recorded is unknown.
    pub fn from_ledger_entry(entry: &TaskHistoryEntry) -> Result<Option<Self>, PrLedgerError> {
        if entry.event != MERGE_QUOTA_RECOVERY_EVENT {
            return Ok(None);
        }
        match &entry.decision {
            Some(TaskDecision::MergeQuotaRecovery(record)) => Ok(Some(record.clone())),
            Some(_) => Ok(None),
            None => read_pr_ledger_note(entry).map(Some),
        }
    }
}

/// Evidence that discharges one write-ahead merge attempt: it was never sent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrCompletionMutationUnsent {
    /// The unique attempt identifier written before invoking the operation.
    pub attempt_id: String,
    /// The batch that owns the reviewed publication.
    pub run_id: String,
    /// The pull request selector passed to the operation.
    pub pr_number: String,
    /// Why the merge was not sent.
    #[serde(flatten)]
    pub cause: UnsentMergeCause,
}

impl PrCompletionMutationUnsent {
    /// The exhausted quota bucket and its reset, or `None` for another cause.
    pub fn quota(&self) -> Option<(&str, u64)> {
        match &self.cause {
            UnsentMergeCause::Quota {
                resource,
                reset_epoch_seconds,
            } => Some((resource, *reset_epoch_seconds)),
            UnsentMergeCause::Refused { .. } => None,
        }
    }
}

/// What kept a recorded merge attempt from being sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum UnsentMergeCause {
    /// The host's quota guard refused the request.
    Quota {
        /// The exhausted GitHub quota bucket.
        resource: String,
        /// Unix seconds at which the exhausted window ends.
        reset_epoch_seconds: u64,
    },
    /// The last read before the send refused the delivery.
    Refused {
        /// The refusal the run ended with.
        refusal: DeliveryRefusal,
    },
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
                || proof.quota().is_some_and(|(resource, reset)| {
                    !matches!(resource, "core" | "graphql") || reset == 0
                })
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

/// Whether a merge or auto-merge may have been sent. Local `rebase` and
/// `base_refresh_merge` writes never reach the forge's merge endpoints, so they
/// are not merge provenance. Unknown operations are treated as merges so an
/// unreadable write-ahead record stays fail-closed.
pub fn pr_completion_has_merge_provenance(history: &[TaskHistoryEntry]) -> bool {
    pr_completion_mutation_attempts(history).any(|(entry, unsent)| {
        unsent.is_none()
            && !entry
                .note
                .as_deref()
                .and_then(|note| serde_json::from_str::<Value>(note).ok())
                .is_some_and(|note| {
                    matches!(
                        note["operation"].as_str(),
                        Some("rebase" | "base_refresh_merge")
                    )
                })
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
