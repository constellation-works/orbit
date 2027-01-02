//! Footprint guards: the claim overlap checks that ordinary writes and admission both apply.

use orbit_common::fs::selector::overlaps;
use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_types::task::{TaskStatus, is_no_diff_expected, validate_orb_task_id};

use super::canonical_footprint;
use crate::claim::TaskCoordination;
use crate::contract;
use crate::contract::*;

impl<B: std::ops::Deref<Target = crate::boundary::TaskCommitBoundary>> TaskCoordination<B> {
    pub(crate) fn refuse_unscoped_claim_write(&self, task_id: &str) -> Result<(), OrbitError> {
        if let Some(claim) = self.protecting_claim_for_task(task_id)? {
            return Err(OrbitError::ClaimRefused {
                kind: ClaimRefusalKind::ActiveClaim,
                message: active_claim_reason(&claim),
            });
        }
        Ok(())
    }

    /// Like [`Self::refuse_unscoped_claim_write`], except a `handed_off` claim
    /// is admitted and reported as `Ok(true)` (an unclaimed task is
    /// `Ok(false)`). Any protecting claim in another phase keeps the ordinary
    /// refusal [ORB-40870].
    pub(crate) fn protecting_handed_off_claim_for_task(
        &self,
        task_id: &str,
    ) -> Result<bool, OrbitError> {
        match self.protecting_claim_for_task(task_id)? {
            None => Ok(false),
            Some(claim) if claim.phase == ExecutionClaimPhase::HandedOff => Ok(true),
            Some(claim) => Err(OrbitError::ClaimRefused {
                kind: ClaimRefusalKind::ActiveClaim,
                message: active_claim_reason(&claim),
            }),
        }
    }
}

impl TaskCoordination {
    pub(crate) fn is_no_diff_claim(&self, task_id: &str) -> Result<bool, OrbitError> {
        if validate_orb_task_id(task_id).is_err() {
            return Ok(false);
        }
        let holder = match self.boundary.read_envelope_if_settled(task_id) {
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
            .boundary
            .find_workspace_checkout()?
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
        let unlocked = self.boundary.unlocked_context_paths();
        if let Some(conflicting_claim) = claim_refusing_work_start(protecting, &canonical, unlocked)
        {
            let kind = ClaimRefusalKind::FootprintOverlap;
            return Err(OrbitError::ClaimRefused {
                kind,
                message: format!(
                    "{} (task {}, run {})",
                    kind.message(),
                    conflicting_claim.task_id,
                    conflicting_claim.run_context.run_id
                ),
            });
        }
        Ok(())
    }

    /// The live claims that lock one of `files`, which are the files to
    /// reserve, already reduced to what each task locks.
    pub(crate) fn frozen_claim_conflicts(
        &self,
        files: &[String],
    ) -> Result<Vec<TaskLockConflict>, OrbitError> {
        let unlocked = self.boundary.unlocked_context_paths();
        let mut conflicts = Vec::new();
        for claim in self.footprint_protecting_claims()? {
            if !claim.phase.protects_footprint() || self.is_no_diff_claim(&claim.task_id)? {
                continue;
            }
            let held = unlocked.lock_surface(&claim.footprint);
            conflicts.extend(
                files
                    .iter()
                    .filter(|file| held.iter().any(|held| overlaps(file, held)))
                    .map(|file| TaskLockConflict {
                        file: file.clone(),
                        held_by: TaskLockHolder::Task,
                        held_by_id: claim.task_id.clone(),
                    }),
            );
        }
        Ok(conflicts)
    }
}

/// Why an active claim refuses desktop writes, and the supported way out: a
/// claim-scoped mutation, never a status change. The task and claiming run are
/// named so a refusal can be traced without a second lookup.
pub(crate) fn active_claim_reason(claim: &crate::contract::ExecutionClaim) -> String {
    let identity = format!(
        " (task {}, run {})",
        claim.task_id, claim.run_context.run_id
    );
    match claim.phase {
        contract::ExecutionClaimPhase::HandedOff => format!(
            "active execution claim requires a claim-scoped mutation{identity}: its handoff \
             awaits the owner's completion authority; land it through that authority, or revoke \
             the handoff and recover the claim from the owner's operator console"
        ),
        contract::ExecutionClaimPhase::RepairPending => format!(
            "active execution claim requires a claim-scoped mutation{identity}: its landing \
             stopped on its base and an automatic repair is pending; let the repair re-hand it \
             off, or recover the claim from the owner's operator console"
        ),
        _ => format!(
            "active execution claim requires a claim-scoped mutation{identity}: its run is still \
             executing; wait for it to settle, or recover the claim from the owner's operator \
             console"
        ),
    }
}
