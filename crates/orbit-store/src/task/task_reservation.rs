use orbit_common::OrbitError;

use crate::claim::TaskCoordination;
use crate::contract::{
    TaskReservationCheckParams, TaskReservationCheckResult, TaskReservationListResult,
    TaskReservationOwnedConflictsParams, TaskReservationOwnedConflictsResult,
    TaskReservationReleaseByOwnerParams, TaskReservationReleaseByOwnerResult,
    TaskReservationReleaseParams, TaskReservationReleaseResult, TaskReservationReserveParams,
    TaskReservationReserveResult, WorkspaceClaimAcquireParams, WorkspaceClaimAcquireResult,
    WorkspaceClaimCheckParams, WorkspaceClaimCheckResult, WorkspaceClaimReleaseParams,
    WorkspaceClaimReleaseResult, WorkspaceClaimStatusResult,
};
use crate::{ActiveTaskReservation, Store};

/// Reservation records that share the task commit boundary.
#[derive(Clone)]
pub struct TaskReservationRepository {
    pub(crate) store: Store,
    /// The partition's mandatory commit boundary. Reservation
    /// mutations then share the serialization an admission decision holds, so
    /// a reservation cannot be taken between an admission's readiness read and
    /// its commit (ORB-12528).
    pub(crate) coordination: TaskCoordination,
}

impl TaskReservationRepository {
    /// Read every task reservation, active or released, oldest first.
    /// Read-only: it neither expires nor releases rows.
    pub fn list_task_reservation_history(
        &self,
        workspace_orbit_dir: &str,
        workspace_id: Option<&str>,
    ) -> Result<Vec<crate::contract::TaskReservationRecord>, OrbitError> {
        self.store
            .list_task_reservation_history(workspace_orbit_dir, workspace_id)
    }

    /// Read active task reservations without expiring or otherwise mutating
    /// rows.
    pub fn inspect_active_task_reservations(
        &self,
        workspace_orbit_dir: &str,
        workspace_id: Option<&str>,
    ) -> Result<Vec<ActiveTaskReservation>, OrbitError> {
        self.store
            .inspect_active_task_reservations(workspace_orbit_dir, workspace_id)
    }

    /// Read one active reservation by id with the visibility of
    /// [`Self::inspect_active_task_reservations`]; `None` when it is gone,
    /// released, expired, or outside the workspace.
    pub fn inspect_active_task_reservation(
        &self,
        workspace_orbit_dir: &str,
        workspace_id: Option<&str>,
        reservation_id: &str,
    ) -> Result<Option<ActiveTaskReservation>, OrbitError> {
        self.store.inspect_active_task_reservation(
            workspace_orbit_dir,
            workspace_id,
            reservation_id,
        )
    }

    pub fn list_active_task_reservations(
        &self,
        workspace_orbit_dir: &str,
        workspace_id: Option<&str>,
    ) -> Result<TaskReservationListResult, OrbitError> {
        // Listing marks expired rows released, so it is a mutation.
        self.in_boundary(|| {
            self.store
                .list_active_task_reservations(workspace_orbit_dir, workspace_id)
        })
    }

    pub fn check_task_reservation_conflicts(
        &self,
        params: TaskReservationCheckParams,
    ) -> Result<TaskReservationCheckResult, OrbitError> {
        self.in_boundary(|| self.store.check_task_reservation_conflicts(&params))
    }

    pub fn reserve_task_reservation(
        &self,
        params: TaskReservationReserveParams,
    ) -> Result<TaskReservationReserveResult, OrbitError> {
        self.in_boundary(|| {
            let conflicts = self
                .coordination
                .frozen_claim_conflicts(&params.stored_files)?;
            if !conflicts.is_empty() {
                return Ok(TaskReservationReserveResult {
                    reserved: false,
                    reservation_id: None,
                    expires_at: None,
                    reserved_files: Vec::new(),
                    conflicts,
                    expired_reservations: Vec::new(),
                });
            }
            self.store.reserve_task_reservation(&params)
        })
    }

    pub fn release_task_reservation(
        &self,
        params: TaskReservationReleaseParams,
    ) -> Result<TaskReservationReleaseResult, OrbitError> {
        self.in_boundary(|| self.store.release_task_reservation(&params))
    }

    pub fn release_task_reservations_by_owner_run_id(
        &self,
        params: TaskReservationReleaseByOwnerParams,
    ) -> Result<TaskReservationReleaseByOwnerResult, OrbitError> {
        self.in_boundary(|| {
            self.store
                .release_task_reservations_by_owner_run_id(&params)
        })
    }

    pub fn list_owned_task_reservation_conflicts(
        &self,
        params: TaskReservationOwnedConflictsParams,
    ) -> Result<TaskReservationOwnedConflictsResult, OrbitError> {
        self.in_boundary(|| self.store.list_owned_task_reservation_conflicts(&params))
    }

    /// Take the exclusive workspace claim [ADR-0352, ORB-10709], or report the
    /// incumbent that refused it.
    pub fn acquire_workspace_claim(
        &self,
        params: WorkspaceClaimAcquireParams,
    ) -> Result<WorkspaceClaimAcquireResult, OrbitError> {
        self.in_boundary(|| self.store.acquire_workspace_claim(&params))
    }

    /// Release the claim with its token, or force-release it.
    pub fn release_workspace_claim(
        &self,
        params: WorkspaceClaimReleaseParams,
    ) -> Result<WorkspaceClaimReleaseResult, OrbitError> {
        self.in_boundary(|| self.store.release_workspace_claim(&params))
    }

    /// Whether an unexpired workspace claim exists, without releasing
    /// expired rows.
    pub fn has_active_workspace_claim(
        &self,
        workspace_orbit_dir: &str,
        workspace_id: Option<&str>,
    ) -> Result<bool, OrbitError> {
        self.store
            .has_active_workspace_claim(workspace_orbit_dir, workspace_id)
    }

    /// The active claim after lazy expiry, or `None` when unclaimed.
    pub fn show_workspace_claim(
        &self,
        workspace_orbit_dir: &str,
        workspace_id: Option<&str>,
    ) -> Result<WorkspaceClaimStatusResult, OrbitError> {
        // Showing marks expired claims released, so it is a mutation.
        self.in_boundary(|| {
            self.store
                .show_workspace_claim(workspace_orbit_dir, workspace_id)
        })
    }

    /// Whether a presented token satisfies the active claim. The comparison
    /// stays inside the store so a refusal never has to carry the incumbent's
    /// token back out.
    pub fn check_workspace_claim(
        &self,
        params: WorkspaceClaimCheckParams,
    ) -> Result<WorkspaceClaimCheckResult, OrbitError> {
        self.in_boundary(|| self.store.check_workspace_claim(&params))
    }

    #[track_caller]
    fn in_boundary<T, F>(&self, op: F) -> Result<T, OrbitError>
    where
        F: FnOnce() -> Result<T, OrbitError>,
    {
        self.coordination.commit_boundary().enter_ordinary(op)
    }
}
