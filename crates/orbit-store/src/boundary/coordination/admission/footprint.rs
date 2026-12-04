//! Footprint guards: the claim overlap checks that ordinary writes and admission both apply.

use orbit_common::OrbitError;
use orbit_types::task::{TaskStatus, is_no_diff_expected, validate_orb_task_id};

use super::super::TaskCommitBoundary;
use super::canonical_footprint;
use crate::contract::*;

impl TaskCommitBoundary {
    pub(crate) fn is_no_diff_claim(&self, task_id: &str) -> Result<bool, OrbitError> {
        if validate_orb_task_id(task_id).is_err() {
            return Ok(false);
        }
        let holder = match self.bundle_store.read_envelope_if_settled(task_id) {
            Ok(holder) => holder,
            Err(OrbitError::NotFound { .. }) => None,
            Err(error) => return Err(error),
        };
        Ok(holder.is_some_and(|task| is_no_diff_expected(&task.tags)))
    }

    pub(crate) fn guard_ordinary_footprint(
        &self,
        status: TaskStatus,
        files: &[String],
    ) -> Result<(), OrbitError> {
        if status != TaskStatus::InProgress {
            return Ok(());
        }
        let claims = self.footprint_protecting_claims()?;
        if claims.is_empty() {
            return Ok(());
        }
        let checkout = self
            .registry
            .find_workspace_checkout(&self.workspace_id)?
            .ok_or_else(|| OrbitError::Store("claimed workspace checkout is unavailable".into()))?;
        if files.is_empty() {
            return Ok(());
        } // legacy no-context chore semantics
        let canonical = canonical_footprint(files, &checkout.repo_root)?;
        let mut protecting = Vec::new();
        for claim in &claims {
            if !self.is_no_diff_claim(&claim.task_id)? {
                protecting.push(claim);
            }
        }
        if let Some(conflicting_claim) =
            claim_refusing_work_start(protecting, &canonical, self.store.footprint_lock_modes())
        {
            return Err(OrbitError::InvalidInput(format!(
                "task footprint overlaps an execution claim (task {}, run {})",
                conflicting_claim.task_id, conflicting_claim.run_context.run_id
            )));
        }
        Ok(())
    }

    pub(crate) fn refuse_unscoped_claim_write(&self, task_id: &str) -> Result<(), OrbitError> {
        if let Some(claim) = self.protecting_claim_for_task(task_id)? {
            return Err(OrbitError::InvalidInput(
                crate::boundary::v2::desktop::active_claim_reason(&claim),
            ));
        }
        Ok(())
    }

    pub(crate) fn frozen_claim_conflicts(
        &self,
        files: &[String],
    ) -> Result<Vec<TaskLockConflict>, OrbitError> {
        let lock_modes = self.store.footprint_lock_modes();
        Ok(self
            .footprint_protecting_claims()?
            .iter()
            .filter(|claim| claim.phase.protects_footprint())
            .flat_map(|claim| {
                files
                    .iter()
                    .filter(|file| {
                        lock_modes.footprints_block(std::slice::from_ref(*file), &claim.footprint)
                    })
                    .map(|file| TaskLockConflict {
                        file: file.clone(),
                        held_by: TaskLockHolder::Task,
                        held_by_id: claim.task_id.clone(),
                    })
                    .collect::<Vec<_>>()
            })
            .collect())
    }
}
