//! Execution-claim rules: admission, selection, handoff, landing, lifecycle,
//! repair, owner wave and perf lane. They run inside the commit protocol of
//! [`crate::boundary`] and are inherent methods of [`TaskCommitBoundary`].

mod admission;
mod branch_observation;
mod handoff;
mod landing;
mod lease_notices;
mod lifecycle;
mod owner_wave;
mod perf_lane;
mod repair;
mod selection;

use orbit_common::OrbitError;
use std::sync::Arc;

use crate::contract::{ClaimInspection, ClaimInvocation, OwnerWaveAdmission, OwnerWaveCandidate};
// Shared with child modules through `super::`.
use crate::boundary::{Section, TaskCommitBoundary, TaskCommitIntent};

pub(crate) use admission::active_claim_reason;
pub use admission::{AdmissionCall, admission_refusal};
#[cfg(test)]
pub(crate) use admission::{
    ValidationHold, canonical_footprint, claim_decodes, reset_claim_decodes,
};
#[cfg(test)]
pub(crate) use lifecycle::STATE_DECODES;
#[cfg(test)]
pub(crate) use lifecycle::codec::CLAIM;
pub(crate) use lifecycle::{coverage_witness, reject_reserved_artifact, review_report_history};
#[cfg(test)]
pub(crate) use selection::after_selection;

#[cfg(feature = "test-support")]
pub(crate) use repair::fallback_hook;

/// A workspace's task coordination over its commit boundary.
#[derive(Clone)]
pub struct TaskCoordination {
    boundary: Arc<TaskCommitBoundary>,
}

impl TaskCoordination {
    pub(crate) fn new(boundary: Arc<TaskCommitBoundary>) -> Self {
        Self { boundary }
    }

    /// Admit the owner's drain wave in order.
    pub fn admit_owner_wave(
        &self,
        candidates: &[OwnerWaveCandidate],
        owner_machine_id: Option<&str>,
    ) -> Result<Vec<OwnerWaveAdmission>, OrbitError> {
        self.boundary.admit_owner_wave(candidates, owner_machine_id)
    }

    /// Settle an interrupted commit, then read execution claims.
    pub fn resolve_execution_claims(&self) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.boundary.resolve_execution_claims()
    }

    /// Refuse a worker invocation whose claim lost its authority.
    pub fn verify_worker_claim(&self, invocation: &ClaimInvocation) -> Result<(), OrbitError> {
        self.boundary.verify_worker_claim(invocation)
    }
}
