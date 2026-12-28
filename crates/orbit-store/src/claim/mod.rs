//! Execution-claim rules: admission, selection, handoff, landing, lifecycle,
//! repair, owner wave and perf lane. They run inside the commit protocol of
//! [`crate::boundary`] as methods of [`TaskCoordination`].

mod admission;
mod branch_observation;
mod commit_check;
mod handoff;
mod landing;
mod lifecycle;
mod owner_wave;
mod perf_lane;
mod repair;
mod selection;

use std::sync::Arc;

use crate::boundary::TaskCommitBoundary;
use crate::repository::task_index::TaskRegistryStore;

pub(crate) use admission::active_claim_reason;
pub use admission::{AdmissionCall, admission_refusal};
#[cfg(test)]
pub(crate) use admission::{
    ValidationHold, canonical_footprint, claim_decodes, reset_claim_decodes,
};
pub(crate) use commit_check::COMMIT_CHECKS;
#[cfg(test)]
pub(crate) use lifecycle::claim_read_checkpoint;
#[cfg(test)]
pub(crate) use lifecycle::codec::CLAIM;
pub(crate) use lifecycle::{coverage_witness, reject_reserved_artifact, review_report_history};
#[cfg(test)]
pub(crate) use selection::after_selection;

#[cfg(feature = "test-support")]
pub(crate) use repair::fallback_hook;

/// Execution-claim rules for one workspace. The public handle shares its
/// boundary through an `Arc`. The commit checks borrow that same boundary
/// during a decision or replay, including recovery while a partition opens.
#[derive(Clone)]
pub struct TaskCoordination<B = Arc<TaskCommitBoundary>> {
    boundary: B,
}

impl TaskCoordination {
    /// Open the commit boundary and execution claims of one partition.
    pub fn open(
        store: crate::Store,
        registry: TaskRegistryStore,
        workspace_id: String,
    ) -> Result<Self, orbit_common::OrbitError> {
        Ok(Self::new(Arc::new(TaskCommitBoundary::new_with_checks(
            store,
            registry,
            workspace_id,
            &COMMIT_CHECKS,
        )?)))
    }

    /// Use the claim rules on an existing partition.
    pub fn new(boundary: Arc<TaskCommitBoundary>) -> Self {
        Self { boundary }
    }

    /// The protocol shared with ordinary task and reservation writers.
    pub fn commit_boundary(&self) -> &Arc<TaskCommitBoundary> {
        &self.boundary
    }
}
