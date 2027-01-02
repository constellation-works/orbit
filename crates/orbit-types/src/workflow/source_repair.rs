//! Owner-local authority for preserved published candidates.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{CompletionHold, ReviewAdmission};
use crate::task::TaskDecision;

/// Reserved run-input key, admitted only by governed source recovery.
pub const SOURCE_REPAIR_KEY: &str = "__source_repair";

/// Task history status event written when a managed `source_repair` run
/// readmits a task into `in-progress`.
pub const SOURCE_REPAIR_READMITTED: &str = "source_repair_readmitted";

/// Provenance of an authenticated resident recovery reservation.
pub const RESIDENT_SOURCE_REPAIR_PROVENANCE: &str = "resident_cycle";

/// Total elapsed minutes available for the resident recovery leaf's agent activities.
pub const RESIDENT_SOURCE_REPAIR_MINUTES: i64 = 120;

/// Append-only reservation, written before run admission or source effects.
pub const SOURCE_REPAIR_RESERVED: &str = "source_repair_reserved";

/// Append-only link to the one admitted repair run.
pub const SOURCE_REPAIR_LINKED: &str = "source_repair_linked";

/// Evidence that an admitted repair applied its bound retained edits: names
/// the request, the source run, the patch digest and the successor run.
pub const SOURCE_REPAIR_RETAINED_PATCH_APPLIED: &str = "source_repair_retained_patch_applied";

/// Fresh authorization of an unbound reservation after correcting its plan.
/// The original reservation and its budget charge remain immutable.
pub const SOURCE_REPAIR_RECONCILED: &str = "source_repair_reconciled";

/// Append-only history event preserving a stopped run's publication across a requeue.
pub const PUBLISHED_OWNER_REQUEUED_EVENT: &str = "published_owner_requeued";

/// Publication preserved across a requeue, recorded on
/// [`PUBLISHED_OWNER_REQUEUED_EVENT`] as
/// [`crate::task::TaskDecision::PreservedPublication`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreservedPublication {
    pub schema_version: u32,
    pub source_run_id: String,
    pub task_digest: String,
    /// The publication is the source's failure-handoff PR, authenticated
    /// from its handoff receipt rather than pipeline checkpoints.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failure_handoff: bool,
}

impl PreservedPublication {
    /// Decode a [`PUBLISHED_OWNER_REQUEUED_EVENT`] history entry.
    ///
    /// Prefers [`crate::task::TaskDecision::PreservedPublication`] when present
    /// even if `entry.note` disagrees or is not JSON. Falls back to the legacy
    /// JSON note only when `entry.decision` is `None`. Returns an error for
    /// any other event or any mismatched `Some(_)` decision without reading
    /// `entry.note`.
    pub fn from_history_entry(
        entry: &crate::task::TaskHistoryEntry,
    ) -> Result<Self, serde_json::Error> {
        use serde::de::Error;
        if entry.event != PUBLISHED_OWNER_REQUEUED_EVENT {
            return Err(serde_json::Error::custom(format!(
                "expected `{PUBLISHED_OWNER_REQUEUED_EVENT}` event, got `{}`",
                entry.event
            )));
        }
        match &entry.decision {
            Some(TaskDecision::PreservedPublication(record)) => Ok(record.clone()),
            Some(_) => Err(serde_json::Error::custom(
                "published_owner_requeued entry carries a mismatched decision",
            )),
            None => serde_json::from_str(entry.note.as_deref().unwrap_or_default()),
        }
    }
}

/// Observed immutable source and current task scope the operator authorizes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRepairBinding {
    pub schema_version: u32,
    pub workspace_id: String,
    pub task_id: String,
    pub source_run_id: String,
    pub machine_id: String,
    pub source_digest: String,
    pub task_digest: String,
    pub repository: String,
    pub remote_url: String,
    pub branch: String,
    pub pull_request: String,
    pub pull_request_url: String,
    pub head_sha: String,
    pub base_sha: String,
    pub base_branch: String,
    /// The inspected task binding and its complete stopped execution chain.
    /// For kept inline publications this includes completion-only retries;
    /// the binding can still name the publisher when no replacement set it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded: Option<SourceRepairSuccessor>,
    /// The original run whose worktree checkpoints a generic-resume source
    /// reused, when that source's own final recovery committed the repair its
    /// failure hook published. Absent for every other source shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_owner: Option<SourceRepairOwner>,
    /// The retained local branch tip the successor adopts when it is not the
    /// published `head_sha`: an unpublished tip the source run's own
    /// host-certified rebase recoveries chained from `head_sha`. The remote
    /// branch and pull request stay bound to `head_sha`, which leases the
    /// push that publishes this tip. Absent when the candidate is the
    /// published head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_head_sha: Option<String>,
    /// Durable remote/local ref (e.g. `refs/orbit/candidates/<task>/<run>`)
    /// where `candidate_head_sha` is preserved when it is not on `origin/<branch>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_ref: Option<String>,
    /// The tip a resume held on its deferred footprint left on the
    /// publication's local branch: the base it was set up on, to which it
    /// renamed its own unedited run branch. Adoption may move the branch from
    /// this tip. Absent unless such a held run proves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_resume_tip: Option<String>,
    /// Uncommitted edits the stopped source's final recovery left in its
    /// retained checkout, which the operator adopts explicitly. The successor
    /// applies these exact bytes over the candidate head. Absent unless the
    /// operator asked inspection to bind them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_patch: Option<SourceRepairRetainedPatch>,
    /// Authenticated operator base-only merge observed on the remote PR branch:
    /// proves that `head_sha` is a two-parent merge of `published_head_sha`
    /// (also bound as `candidate_head_sha`) and `merged_base_sha` on
    /// `base_branch` with the exact clean merge tree `tree_sha`. Absent unless
    /// the remote PR tip advanced via a verified base-only merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_only_merge: Option<SourceRepairBaseOnlyMerge>,
}

impl SourceRepairBinding {
    /// The commit the successor adopts and continues: the bound candidate head
    /// (a certified local tip, preserved review tip, or original published head
    /// before a verified base-only merge) when set, otherwise `head_sha`.
    pub fn candidate_head(&self) -> &str {
        self.candidate_head_sha.as_deref().unwrap_or(&self.head_sha)
    }
}

/// Authenticated base-only merge observed on the remote pull request branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRepairBaseOnlyMerge {
    /// Original authenticated published candidate head (`head_sha^1`).
    pub published_head_sha: String,
    /// Merged base commit on `base_branch` (`head_sha^2`).
    pub merged_base_sha: String,
    /// Exact tree OID of the merge commit, equal to the clean merge tree of
    /// `published_head_sha` and `merged_base_sha`.
    pub tree_sha: String,
}

/// Retained final-recovery edits, read from the source's own checkout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRepairRetainedPatch {
    /// SHA-256 of the exact binary patch bytes.
    pub sha256: String,
    /// Patch length in bytes.
    pub bytes: u64,
    /// The retained checkout's `HEAD`, which the patch applies to; always the
    /// binding's candidate head.
    pub base_sha: String,
    /// Changed tracked paths, in `git status` order.
    pub paths: Vec<String>,
}

/// Exact original checkpoint owner of a resumed source, bound immutably.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRepairOwner {
    pub run_id: String,
    /// Digest of the owner's run, steps, checkpoints and definition.
    pub digest: String,
}

/// Task binding and stopped execution evidence acknowledged by source repair.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRepairSuccessor {
    pub run_id: String,
    /// Digest of the complete stopped execution chain and its checkpoints.
    pub digest: String,
}

/// One request key consumes one bounded repair reservation, even if cancelled.
/// Recorded on [`SOURCE_REPAIR_RESERVED`] as
/// [`crate::task::TaskDecision::SourceRepairReserved`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRepairAdmission {
    pub request_key: String,
    pub binding: SourceRepairBinding,
    /// Explicit remaining source work and observed failure identities.
    pub diagnosis: String,
    /// Operator evidence that the successful or kept inline publication did
    /// not meet acceptance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmet_acceptance: Option<String>,
    /// Current execution policy and operator identity observed before submission.
    /// Required for successful or kept inline publication rework; absent on
    /// older repairs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_digest: Option<String>,
    pub authorized_by: String,
    pub authorizer_provenance: String,
    pub authorized_at: DateTime<Utc>,
    pub attempt: u32,
    /// Current policy captured for this attempt, never inherited from its source.
    pub review: ReviewAdmission,
    /// Unresolved completion hold active on the task when this managed
    /// source-repair readmission left `review`. Carried durably so the pending
    /// gate remains visible during repair and is restored or re-evaluated
    /// against the actual candidate when the task returns to `review`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserved_completion_hold: Option<CompletionHold>,
}

impl SourceRepairAdmission {
    /// Reservation key for an operator's delivery recovery of a source run.
    pub fn operator_resume_key(source_run_id: &str) -> String {
        format!("operator-resume:{source_run_id}")
    }

    /// Shared deadline for agent activities of a resident recovery leaf.
    pub fn resident_repair_deadline(&self) -> Option<DateTime<Utc>> {
        (self.authorizer_provenance == RESIDENT_SOURCE_REPAIR_PROVENANCE)
            .then(|| self.authorized_at + chrono::Duration::minutes(RESIDENT_SOURCE_REPAIR_MINUTES))
    }
}

/// Append-only proof of the original consent and the separately authorized plan.
/// Recorded on [`SOURCE_REPAIR_RECONCILED`] as
/// [`crate::task::TaskDecision::SourceRepairReconciled`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRepairReconciliation {
    pub reservation: SourceRepairAdmission,
    pub authorization: SourceRepairAdmission,
}

/// Durable link between a source-repair reservation (`request_key`) and the
/// one admitted repair run (`run_id`), recorded on [`SOURCE_REPAIR_LINKED`] as
/// [`TaskDecision::SourceRepairLinked`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRepairLink {
    pub request_key: String,
    pub run_id: String,
}

impl SourceRepairLink {
    /// Decode a [`SOURCE_REPAIR_LINKED`] history entry.
    ///
    /// Prefers [`TaskDecision::SourceRepairLinked`] when present
    /// even if `entry.note` disagrees or is not JSON. Falls back to the legacy
    /// JSON note only when `entry.decision` is `None`. Returns an error for
    /// any other event or any mismatched `Some(_)` decision without reading
    /// `entry.note`.
    pub fn from_history_entry(
        entry: &crate::task::TaskHistoryEntry,
    ) -> Result<Self, serde_json::Error> {
        use serde::de::Error;
        if entry.event != SOURCE_REPAIR_LINKED {
            return Err(serde_json::Error::custom(format!(
                "expected `{SOURCE_REPAIR_LINKED}` event, got `{}`",
                entry.event
            )));
        }
        match &entry.decision {
            Some(TaskDecision::SourceRepairLinked(record)) => Ok(record.clone()),
            Some(_) => Err(serde_json::Error::custom(
                "source_repair_linked entry carries a mismatched decision",
            )),
            None => serde_json::from_str(entry.note.as_deref().unwrap_or_default()),
        }
    }
}

fn decode_source_repair_reservation(
    entry: &crate::task::TaskHistoryEntry,
) -> Result<SourceRepairAdmission, serde_json::Error> {
    use serde::de::Error;
    match &entry.decision {
        Some(TaskDecision::SourceRepairReserved(record)) => Ok((**record).clone()),
        Some(_) => Err(serde_json::Error::custom(
            "source_repair_reserved entry carries a mismatched decision",
        )),
        None => serde_json::from_str(entry.note.as_deref().unwrap_or_default()),
    }
}

fn decode_source_repair_reconciliation(
    entry: &crate::task::TaskHistoryEntry,
) -> Result<SourceRepairReconciliation, serde_json::Error> {
    use serde::de::Error;
    match &entry.decision {
        Some(TaskDecision::SourceRepairReconciled(record)) => Ok((**record).clone()),
        Some(_) => Err(serde_json::Error::custom(
            "source_repair_reconciled entry carries a mismatched decision",
        )),
        None => serde_json::from_str(entry.note.as_deref().unwrap_or_default()),
    }
}

/// Read every durable reservation, refusing unreadable history rather than
/// refunding its budget. Callers serialize access with the owning task lock.
///
/// Prefers [`crate::task::TaskDecision::SourceRepairReserved`] when present
/// even if `entry.note` disagrees or is not JSON. Falls back to the legacy
/// JSON note only when `entry.decision` is `None`. Returns an error for any
/// mismatched `Some(_)` decision without reading `entry.note`.
pub fn source_repair_reservations(
    history: &[crate::task::TaskHistoryEntry],
) -> Result<Vec<SourceRepairAdmission>, serde_json::Error> {
    history
        .iter()
        .filter(|entry| entry.event == SOURCE_REPAIR_RESERVED)
        .map(decode_source_repair_reservation)
        .collect()
}

/// Resolve each reservation's sole effective authorization without changing its
/// charge. Refuse malformed, forged, divergent or duplicate reconciliation.
///
/// Prefers [`crate::task::TaskDecision::SourceRepairReserved`] and
/// [`crate::task::TaskDecision::SourceRepairReconciled`] when present even if
/// `entry.note` disagrees or is not JSON. Falls back to legacy JSON notes only
/// when `entry.decision` is `None`. Returns an error for any mismatched
/// `Some(_)` decision without reading `entry.note`.
pub fn source_repair_authorizations(
    history: &[crate::task::TaskHistoryEntry],
) -> Result<Vec<SourceRepairAdmission>, serde_json::Error> {
    use serde::de::Error;
    let invalid = || serde_json::Error::custom("inconsistent source repair authorization history");
    let mut effective = source_repair_reservations(history)?;
    let mut keys = std::collections::BTreeSet::new();
    for entry in history.iter().filter(|e| e.event == SOURCE_REPAIR_RESERVED) {
        if entry.by != "system" {
            return Err(invalid());
        }
    }
    for record in &effective {
        if !keys.insert(record.request_key.clone()) {
            return Err(invalid());
        }
    }
    let mut reconciled = std::collections::BTreeSet::new();
    for entry in history
        .iter()
        .filter(|e| e.event == SOURCE_REPAIR_RECONCILED)
    {
        let record = decode_source_repair_reconciliation(entry)?;
        let Some(original) = effective
            .iter_mut()
            .find(|r| r.request_key == record.reservation.request_key)
        else {
            return Err(invalid());
        };
        let mut unchanged = record.authorization.clone();
        unchanged.binding.task_digest = record.reservation.binding.task_digest.clone();
        unchanged.authorized_at = record.reservation.authorized_at;
        unchanged.review.captured_at = record.reservation.review.captured_at;
        if entry.by != "system"
            || !reconciled.insert(original.request_key.clone())
            || record.reservation != *original
            || unchanged != record.reservation
            || record.authorization.authorized_at < original.authorized_at
        {
            return Err(invalid());
        }
        *original = record.authorization;
    }
    Ok(effective)
}
