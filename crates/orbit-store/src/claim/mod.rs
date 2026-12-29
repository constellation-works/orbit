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

    /// Record or settle a search repair for this workspace's task.
    pub fn set_search_repair_pending(
        &self,
        task_id: &str,
        pending: bool,
    ) -> Result<(), orbit_common::OrbitError> {
        orbit_types::task::validate_orb_task_id(task_id)?;
        let row = crate::contract::TaskCoordinationRow {
            kind: "search-repair-v1".into(),
            row_id: task_id.into(),
            payload_json: if pending { "true" } else { "false" }.into(),
        };
        self.boundary
            .enter_ordinary(|| self.boundary.upsert_sql_task_coordination_rows(&[row]))
    }

    /// Task IDs whose search repair is still pending.
    pub fn pending_search_repairs(&self) -> Result<Vec<String>, orbit_common::OrbitError> {
        Ok(self
            .boundary
            .coordination_rows("search-repair-v1")?
            .into_iter()
            .filter(|row| row.payload_json == "true")
            .map(|row| row.row_id)
            .collect())
    }

    /// Settle an existing repair without creating a row for ordinary writes.
    pub fn settle_search_repair(&self, task_id: &str) -> Result<(), orbit_common::OrbitError> {
        self.boundary.enter_ordinary(|| {
            if let Some(row) = self
                .boundary
                .task_coordination_row("search-repair-v1", task_id)?
            {
                self.boundary
                    .replace_task_coordination_payload(&row, "false")?;
            }
            Ok(())
        })
    }
}
