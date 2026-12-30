use serde::{Deserialize, Serialize};

#[cfg(doc)]
use super::ClaimMutation;
use super::{
    ClaimReleaseRecord, ClaimSettlementRecord, LateLeafEffort, LateLeafModel, LeafInvocations,
};
use crate::contract::{ClaimRun, ExecutionClaim, LeafRunEvidence, PreservedClaimCandidate};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimInspection {
    pub claim: ExecutionClaim,
    pub bound_run: Option<ClaimRun>,
    pub created_at: String,
    pub updated_at: String,
    pub last_event: String,
    pub age_seconds: Option<i64>,
    pub unresolved_merge_intent: Option<String>,
    pub landing_invalidated: bool,
    /// [ORB-14257] The typed failure release the owner applied to this claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<ClaimReleaseRecord>,
    /// [ORB-14257] The candidate this claim's failure or release preserved,
    /// offered to the task's next claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserved_candidate: Option<PreservedClaimCandidate>,
    /// [ORB-14439] The settlement the claim's leaf sent: its failure, its
    /// release or its typed handoff. Handoff attribution is projected from
    /// a separate immutable coordination row; lifecycle storage retains the
    /// fail/release vocabulary older readers support.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement: Option<ClaimSettlementRecord>,
    /// Mid-run steering's watermark for the claim's bound leaf run, recorded
    /// through [`ClaimMutation::Steering`]. It belongs to that run, and every
    /// settlement keeps it, so a later run continuing the claim's candidate
    /// starts from it rather than delivering the same comments again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steering: Option<orbit_types::workflow::SteeringWatermark>,
    /// [ORB-20906] The leaf run's job, build and failing step, projected from
    /// the claim's separate immutable evidence row. Never part of the
    /// lifecycle state a mutation rewrites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leaf_run_evidence: Option<LeafRunEvidence>,
    /// The follower's late effort report for this claim, projected from its
    /// immutable row. A settlement record holding no effort is filled from
    /// it; a claim that settled before the owner kept settlement records
    /// has only this [ORB-24150]. Never part of the lifecycle state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub late_leaf_effort: Option<LateLeafEffort>,
    /// The follower's late report of the leaf's implementing model,
    /// projected from its immutable row like [`Self::late_leaf_effort`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub late_leaf_model: Option<LateLeafModel>,
    /// The executing machine's newest report of the live leaf, projected from
    /// its own row. Never part of the lifecycle state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leaf_observation: Option<LeafObservation>,
    /// The completed invocations the executing machine reported for the
    /// claim's bound leaf run, projected from its own immutable row. Never
    /// part of the lifecycle state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leaf_invocations: Option<LeafInvocations>,
}

impl ClaimInspection {
    /// The executing machine's report of the bound run, while it still speaks
    /// for that run at `now`.
    #[must_use]
    pub fn fresh_leaf_observation(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Option<&LeafObservation> {
        let bound = self.bound_run.as_ref()?;
        self.leaf_observation.as_ref().filter(|observation| {
            observation.machine_id == bound.machine_id
                && observation.run_id == bound.run_id
                && observation.fresh(now)
        })
    }
}

/// What the machine executing a claimed leaf last reported about it: that the
/// run's worker is alive, and whether it is stalled on its own memory limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeafObservation {
    /// The reporting machine, from the trusted session, never from the report.
    pub machine_id: String,
    /// The leaf run the claim is bound to.
    pub run_id: String,
    /// When the owner received the report, on the owner's clock.
    pub received_at: chrono::DateTime<chrono::Utc>,
    /// When the run's sustained memory stall began; absent when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_stalled_since: Option<chrono::DateTime<chrono::Utc>>,
}

impl LeafObservation {
    /// Whether the report still speaks for the run at `now`.
    #[must_use]
    pub fn fresh(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        now - self.received_at
            < chrono::TimeDelta::minutes(crate::contract::RUN_OBSERVATION_TTL_MINUTES)
    }
}

/// What a claimed leaf's task-context prompt carried, as the leaf records it
/// on its owner through [`ClaimMutation::Steering`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClaimSteeringRecord {
    /// The prompt carried no steering block; `newest` is the newest comment
    /// it included.
    Snapshot {
        step_id: String,
        newest: Option<orbit_types::workflow::CommentLogMark>,
        built_at: chrono::DateTime<chrono::Utc>,
    },
    /// The prompt led with a steering block carrying `delivered` in full and
    /// cutting `truncated` down. Every operator comment up to `through` has
    /// now reached one of the run's prompts in full. The owner records a
    /// `steering_delivered` task history event in the same commit.
    Delivery {
        step_id: String,
        through: Option<orbit_types::workflow::CommentLogMark>,
        delivered: Vec<orbit_types::workflow::CommentLogMark>,
        truncated: Vec<orbit_types::workflow::CommentLogMark>,
        built_at: chrono::DateTime<chrono::Utc>,
    },
}

/// A claimed leaf's steering records, read from its owner.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimSteeringReading {
    /// The watermark the leaf's own claim recorded; absent until its run
    /// built a task-context prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<orbit_types::workflow::SteeringWatermark>,
    /// The watermark of the task's most recent other claim that recorded
    /// one: the baseline for a leaf that carries that claim's candidate and
    /// built no prompt of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited: Option<orbit_types::workflow::SteeringWatermark>,
}
