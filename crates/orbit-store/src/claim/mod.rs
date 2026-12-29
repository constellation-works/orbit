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
    ///
    /// Each pending mark advances a per-task generation token so an indexing
    /// attempt that started before a newer mark cannot clear the newer mark.
    pub fn set_search_repair_pending(
        &self,
        task_id: &str,
        pending: bool,
    ) -> Result<(), orbit_common::OrbitError> {
        orbit_types::task::validate_orb_task_id(task_id)?;
        self.boundary.enter_ordinary(|| {
            let payload_json = if pending {
                let next = self
                    .boundary
                    .task_coordination_row("search-repair-v1", task_id)?
                    .and_then(|row| parse_search_repair_generation(&row.payload_json))
                    .map_or(1, |generation| generation.saturating_add(1));
                format!("pending:{next}")
            } else {
                "false".into()
            };
            let row = crate::contract::TaskCoordinationRow {
                kind: "search-repair-v1".into(),
                row_id: task_id.into(),
                payload_json,
            };
            self.boundary.upsert_sql_task_coordination_rows(&[row])
        })
    }

    /// Task IDs whose search repair is still pending.
    pub fn pending_search_repairs(&self) -> Result<Vec<String>, orbit_common::OrbitError> {
        Ok(self
            .boundary
            .coordination_rows("search-repair-v1")?
            .into_iter()
            .filter(|row| is_search_repair_pending(&row.payload_json))
            .map(|row| row.row_id)
            .collect())
    }

    /// Current raw repair-mark token for `task_id`, if a row exists.
    pub fn search_repair_state(
        &self,
        task_id: &str,
    ) -> Result<Option<String>, orbit_common::OrbitError> {
        Ok(self
            .boundary
            .coordination_row("search-repair-v1", task_id)?
            .map(|row| row.payload_json))
    }

    /// Settle an existing repair mark only if it still matches `expected`.
    ///
    /// Returns `true` when the row is absent, already settled, or settled by
    /// this call; returns `false` when a newer pending mark arrived after
    /// `expected` was observed and was left pending.
    pub fn settle_search_repair_if_unchanged(
        &self,
        task_id: &str,
        expected: Option<&str>,
    ) -> Result<bool, orbit_common::OrbitError> {
        self.boundary.enter_ordinary(|| {
            let Some(row) = self
                .boundary
                .task_coordination_row("search-repair-v1", task_id)?
            else {
                return Ok(true);
            };
            if !is_search_repair_pending(&row.payload_json) {
                return Ok(true);
            }
            if expected == Some(row.payload_json.as_str()) {
                self.boundary
                    .replace_task_coordination_payload(&row, "false")?;
                return Ok(true);
            }
            Ok(false)
        })
    }

    /// Settle an existing repair without creating a row for ordinary writes.
    pub fn settle_search_repair(&self, task_id: &str) -> Result<(), orbit_common::OrbitError> {
        self.boundary.enter_ordinary(|| {
            if let Some(row) = self
                .boundary
                .task_coordination_row("search-repair-v1", task_id)?
                && is_search_repair_pending(&row.payload_json)
            {
                self.boundary
                    .replace_task_coordination_payload(&row, "false")?;
            }
            Ok(())
        })
    }
}

fn is_search_repair_pending(payload: &str) -> bool {
    payload == "true" || payload.starts_with("pending:")
}

fn parse_search_repair_generation(payload: &str) -> Option<u64> {
    if payload == "true" {
        Some(0)
    } else {
        payload.strip_prefix("pending:")?.parse::<u64>().ok()
    }
}
