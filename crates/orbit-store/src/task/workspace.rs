//! Workspace task backend construction.

use std::sync::Arc;

use super::{
    TaskArtifactRepository, TaskDocumentRepository, TaskHistoryRepository,
    TaskReservationRepository, TaskV2Store,
};
use crate::Store;
use crate::boundary::TaskCommitBoundary;
use crate::claim::TaskCoordination;
use crate::repository::task_index::TaskRegistryStore;

impl TaskCommitBoundary {
    /// Open a partition and replay any interrupted commit using its claim rules.
    pub fn new(
        store: Store,
        registry: TaskRegistryStore,
        workspace_id: String,
    ) -> Result<Self, orbit_common::OrbitError> {
        Self::new_with_checks(store, registry, workspace_id, &crate::claim::COMMIT_CHECKS)
    }

    /// Observation-only handle: no directory creation, lock files, or marker
    /// writes on a settled partition. It still refuses a partition bound to
    /// a different coordination journal, which only reads the marker.
    ///
    /// Recovery is fenced before exposure here too: an unsettled journal
    /// row whose lease nobody holds (a dead lease, or one whose unsynced
    /// name a host crash lost) is replayed when this handle may write, and
    /// refused with a recovery-required error when it may not. Observation
    /// never exposes the unapplied sidecars as settled.
    pub fn for_observation(
        store: Store,
        registry: TaskRegistryStore,
        workspace_id: String,
    ) -> Result<Self, orbit_common::OrbitError> {
        Self::for_observation_with_checks(
            store,
            registry,
            workspace_id,
            &crate::claim::COMMIT_CHECKS,
        )
    }
}

pub struct WorkspaceTaskBackends {
    pub task: Arc<TaskV2Store>,
    pub coordination: TaskCoordination,
    pub document: TaskDocumentRepository,
    pub history: TaskHistoryRepository,
    pub artifact: TaskArtifactRepository,
}

impl WorkspaceTaskBackends {
    fn new(store: TaskV2Store, coordination: TaskCoordination) -> Self {
        let task = Arc::new(store);
        let document = TaskDocumentRepository {
            store: task.clone(),
        };
        let history = TaskHistoryRepository {
            store: task.clone(),
        };
        let artifact = TaskArtifactRepository {
            store: task.clone(),
        };
        Self {
            task,
            coordination,
            document,
            history,
            artifact,
        }
    }
}

/// One workspace's task backends, reservation store, and the commit boundary
/// they share.
///
/// Returned together on purpose: the boundary only serializes what holds the
/// same instance, so a caller that composed the task backends here must take
/// its reservation store from here too.
pub struct CoordinatedWorkspaceBackends {
    pub task: WorkspaceTaskBackends,
    pub reservation: TaskReservationRepository,
    /// The durable commit/recovery authority. Admission publishes a task
    /// transition, its history, a reservation, and dependent coordination rows
    /// through [`TaskCommitBoundary::commit_task_transition`], optionally
    /// inside a [`TaskCommitBoundary::with_admission`] section that also
    /// covers its readiness reads.
    pub commit_boundary: Arc<TaskCommitBoundary>,
}

impl CoordinatedWorkspaceBackends {
    /// Compose one workspace's task and reservation persistence over an
    /// observation-only commit boundary.
    ///
    /// Reads the same partition state as [`Self::workspace_coordinated_backends`], but
    /// opening it initializes nothing on a settled partition: no partition
    /// directory, lock file, or journal marker. When an unsettled journal row's
    /// lease nobody holds, a writable handle replays the decision before
    /// exposure and a read-only handle refuses with a recovery-required error;
    /// neither exposes unapplied sidecars as settled. Used by a
    /// read-only join of a foreign generation, a read-only command whose partition
    /// does not exist yet, and any open of an existing partition on storage the
    /// process cannot write.
    pub fn workspace_observational_backends(
        registry: TaskRegistryStore,
        workspace_id: String,
        store: Store,
    ) -> Result<CoordinatedWorkspaceBackends, orbit_common::OrbitError> {
        Self::build(
            registry,
            workspace_id,
            store,
            TaskCommitBoundary::for_observation,
        )
    }

    /// Compose one workspace's task and reservation persistence over a shared
    /// durable commit boundary (ORB-12528).
    ///
    /// Bundles, registry rows, and reservation rows keep their existing storage
    /// layout. Task and reservation mutations run inside the shared boundary,
    /// reads settle an interrupted commit before exposing state, and an admission
    /// decision reads readiness and publishes its transition plus reservation as
    /// one durable outcome.
    ///
    /// `store` must be the database that holds this host's reservations.
    pub fn workspace_coordinated_backends(
        registry: TaskRegistryStore,
        workspace_id: String,
        store: Store,
    ) -> Result<CoordinatedWorkspaceBackends, orbit_common::OrbitError> {
        Self::build(registry, workspace_id, store, TaskCommitBoundary::new)
    }

    fn build(
        registry: TaskRegistryStore,
        workspace_id: String,
        store: Store,
        boundary: fn(
            Store,
            TaskRegistryStore,
            String,
        ) -> Result<TaskCommitBoundary, orbit_common::OrbitError>,
    ) -> Result<Self, orbit_common::OrbitError> {
        let commit_boundary = Arc::new(boundary(
            store.clone(),
            registry.clone(),
            workspace_id.clone(),
        )?);
        let task =
            TaskV2Store::with_commit_boundary(registry, workspace_id, Arc::clone(&commit_boundary));
        let coordination = task.coordination.clone();
        Ok(CoordinatedWorkspaceBackends {
            task: WorkspaceTaskBackends::new(task, coordination.clone()),
            reservation: TaskReservationRepository {
                store,
                coordination,
            },
            commit_boundary,
        })
    }
}
