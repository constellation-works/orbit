use orbit_common::OrbitError;
use serde::Serialize;

#[cfg(test)]
use crate::boundary::section_probe::STATE_DECODES;
use crate::contract::{ClaimInspection, TaskCoordinationRow};

pub(crate) const CLAIM: &str = "distributed-execution-claim-v1";

pub(in crate::claim) const STATE: &str = "distributed-claim-lifecycle-v1";

/// Immutable attribution, separate from the closed settlement vocabulary older
/// lifecycle readers understand. Published in the handoff's commit transaction.
pub(super) const HANDOFF_SETTLEMENT: &str = "distributed-handoff-settlement-v1";

/// [ORB-20906] A settled claim's leaf-run evidence, one immutable row per
/// claim keyed by claim id. Like the handoff sidecar it is a row family older
/// lifecycle readers never touch, so a rewrite of the lifecycle state cannot
/// drop it.
pub(super) const LEAF_RUN_EVIDENCE: &str = "distributed-leaf-run-evidence-v1";

/// [ORB-24115] A follower's late report of a settled leaf's reasoning effort,
/// one immutable row per claim keyed by claim id. A row family older
/// lifecycle readers never touch, like the handoff and leaf-evidence
/// sidecars; inspection fills the settlement's absent effort from it.
pub(super) const LATE_LEAF_EFFORT: &str = "distributed-late-leaf-effort-v1";

/// [ORB-24206] A later follower's crew for an already-held late effort,
/// one immutable row per claim keyed by claim id.
pub(super) const LATE_LEAF_CREW: &str = "distributed-late-leaf-crew-v1";

/// [ORB-24150] A follower's late report of a settled leaf's implementing
/// model, one immutable row per claim keyed by claim id, beside the late
/// effort row. Older readers never touch this family.
pub(super) const LATE_LEAF_MODEL: &str = "distributed-late-leaf-model-v1";

/// The executing machine's newest report of a live claimed leaf, one row per
/// claim keyed by claim id, replaced by each report. Older readers never touch
/// this family.
pub(super) const LEAF_OBSERVATION: &str = "distributed-leaf-observation-v1";

/// A follower's reported completed invocations for a settled claimed leaf, one
/// immutable row per claim keyed by claim id. Older readers never touch this
/// family.
pub(super) const LEAF_INVOCATIONS: &str = crate::contract::LEAF_INVOCATIONS_ROW_KIND;

pub(in crate::claim) const RECEIPT: &str = "distributed-claim-mutation-v1";

/// A friction mutation's recorded friction, keyed by its receipt id.
pub(super) const FRICTION: &str = "distributed-claim-friction-v1";

/// Budgeted failure releases a task takes within
/// [`RELEASE_BUDGET_WINDOW_HOURS`] before its next one blocks it instead
/// [ORB-14257]. A release is never the candidate's fault, but one that keeps
/// recurring unattended needs a human anyway.
pub(super) const RELEASE_BUDGET: usize = 2;

pub(super) const RELEASE_BUDGET_WINDOW_HOURS: i64 = 24;

/// `transient` releases for the owner's own busy store
/// (`ClaimFailure::owner_busy`) a task takes within
/// [`RELEASE_BUDGET_WINDOW_HOURS`] outside its release budget. Each follower
/// drain suppresses its host after a few busy episodes, but a task can still
/// cycle across drains and followers while the owner stays busy; past this
/// many, a busy release counts against the budget like any other `transient`
/// one, and holds the task from the drain that released it.
pub(super) const OWNER_BUSY_RELEASE_ALLOWANCE: usize = 3;

pub(in crate::claim) fn invalid(message: &str) -> OrbitError {
    OrbitError::InvalidInput(message.into())
}

pub(in crate::claim) fn encode<T: Serialize>(value: &T) -> Result<String, OrbitError> {
    serde_json::to_string(value).map_err(|e| OrbitError::Store(e.to_string()))
}

pub(in crate::claim) fn decode<T: serde::de::DeserializeOwned>(
    value: &str,
) -> Result<T, OrbitError> {
    serde_json::from_str(value).map_err(|e| OrbitError::Store(e.to_string()))
}

/// Decode one claim lifecycle ([`STATE`]) row's payload. Every lifecycle
/// decode goes through here, so a test can count what one section decodes.
pub(in crate::claim) fn decode_state(value: &str) -> Result<ClaimInspection, OrbitError> {
    #[cfg(test)]
    STATE_DECODES.with(|decodes| decodes.set(decodes.get() + 1));
    decode(value)
}

pub(in crate::claim) fn row<T: Serialize>(
    kind: &str,
    id: &str,
    value: &T,
) -> Result<TaskCoordinationRow, OrbitError> {
    Ok(TaskCoordinationRow {
        kind: kind.into(),
        row_id: id.into(),
        payload_json: encode(value)?,
    })
}
