//! Internal attempt lifecycle on the existing task commit journal. No public pull route.

pub(super) mod codec;
mod evidence;
mod inspect;
mod late_effort;
mod leaf_evidence;
mod mutate;
mod releases;
mod retention;
mod steering;

use orbit_types::task::{ArtifactManifestV2, TaskCommentRowV2, TaskStatus};
use serde::{Deserialize, Serialize};

use crate::contract::{ClaimInspection, ClaimMutationResult, ExecutionClaim, TaskCoordinationRow};
use crate::repository::task_bundle::TaskBundleV2;

#[cfg(test)]
pub(super) use codec::STATE_DECODES;
pub(super) use codec::{CLAIM, STATE, decode, decode_state, encode, invalid, row};
pub(crate) use evidence::{coverage_witness, reject_reserved_artifact, review_report_history};
pub(super) use releases::{DrainReleases, fresh_offer_history};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MutationReceipt {
    input: String,
    result: ClaimMutationResult,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct EvidenceIntent {
    summary: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    pub(super) comments_len: Option<u64>,
    comments: Vec<TaskCommentRowV2>,
    artifacts: Vec<orbit_types::task::TaskArtifact>,
    manifest: Option<ArtifactManifestV2>,
}

/// What [`super::TaskCommitBoundary::claim_authority`] established about a claim.
struct ClaimAuthority {
    row: TaskCoordinationRow,
    claim: ExecutionClaim,
    state: ClaimInspection,
    state_row: Option<TaskCoordinationRow>,
    bundle: TaskBundleV2,
    expected_status: TaskStatus,
}

/// The optional claim identifier in historical pull notes. Non-string fields
/// have the same meaning as a missing identifier.
#[derive(Deserialize)]
struct PulledByNote {
    #[serde(default, deserialize_with = "deserialize_optional_claim_id")]
    claim_id: Option<String>,
}

fn deserialize_optional_claim_id<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<String>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_str().map(str::to_owned))
}

fn decode_pulled_by(note: &str) -> Result<Option<String>, serde_json::Error> {
    // Historical notes may be any valid JSON, including a non-object.
    let value: serde_json::Value = serde_json::from_str(note)?;
    Ok(serde_json::from_value::<PulledByNote>(value)
        .ok()
        .and_then(|note| note.claim_id))
}
