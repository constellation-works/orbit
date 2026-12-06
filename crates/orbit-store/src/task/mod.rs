//! Task bundle v2 persistence is split into focused submodules by operation surface.
//! The `crud` module owns task creation, listing, filtering, searching, and deletion.
//! The `updates` module owns document and history mutations.
//! The `artifacts` module owns task artifact reads, manifests, and upserts.
//! The `sidecars` module owns comments and history row reads.
//! The `creation_grant` module carries a task's context creation grant through envelope revisions.
//! The `index` module owns generated index reads, rebuilds, bundle translation, and task locking helpers.
//! The `observation` module owns informational display reads that never enter the commit boundary.
//! The `query` module owns in-memory, sidecar, and artifact query matching.
//! The `relations` module owns relation construction and replacement helpers.

mod artifacts;
mod bundle_stamp;
mod creation_grant;
mod crud;
mod desktop;
mod index;
pub(crate) mod listing;
mod observation;
mod operations;
mod query;
mod relations;
mod row_cache;
mod sidecars;
mod task_artifact;
mod task_document;
mod task_history;
mod task_reservation;
mod updates;
mod workspace;

use chrono::Utc;
use orbit_common::fs::io::atomic_write_bytes;
use orbit_common::security::release::sha256_hex;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{
    ArtifactManifestFileV2, ArtifactManifestV2, ExternalRef, TASK_ARTIFACT_FILES_DIR_NAME,
    TASK_ARTIFACT_SCHEMA_VERSION, TASK_ARTIFACTS_DIR_NAME, Task, TaskArtifact, TaskComment,
    TaskCommentRowV2, TaskEnvelopeV2, TaskEventRowV2, TaskHistoryEntry, TaskPriority, TaskRelation,
    TaskRelationType, TaskStatus, normalize_task_tags, validate_os_tags,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use crate::boundary::TaskCommitBoundary;
use crate::contract::{
    RegisteredTaskResolution, TaskArtifactUpdateParams, TaskCreateParams, TaskDocumentUpdateParams,
    TaskHistoryUpdateParams,
};
#[cfg(doc)]
use crate::repository::task_bundle::envelope_cache;
use crate::repository::task_bundle::{
    EnvelopeCache, TaskBundleStoreV2, TaskBundleV2, TaskDocumentV2, creation_state, next_event_id,
    next_sequence, normalize_v2_artifact_path, parallel_chunks, parse_acceptance,
    pending_done_resolves, persisted_file_stamp, render_acceptance, tags_changed_event,
    task_and_events_from_bundle, task_comment_from_row, task_from_bundle, task_history_from_events,
};
use crate::repository::task_index::{TaskIndexFilter, TaskRegistryStore};
use creation_grant::{append_creation_grant, reject_forged_grant};
use relations::{relations_from_create_params, replace_relations};
use row_cache::RowCache;

pub use task_artifact::TaskArtifactRepository;
pub use task_document::TaskDocumentRepository;
pub use task_history::TaskHistoryRepository;
pub use task_reservation::TaskReservationRepository;
#[cfg(test)]
pub(crate) use updates::pending_document_write_checkpoint;
pub use workspace::{CoordinatedWorkspaceBackends, WorkspaceTaskBackends};

pub struct TaskV2Store {
    registry: TaskRegistryStore,
    bundle_store: TaskBundleStoreV2,
    workspace_id: String,
    /// Envelope parses reused across listings; see [`envelope_cache`].
    envelope_cache: EnvelopeCache,
    /// Hydrated rows reused across listings; see [`row_cache`].
    row_cache: RowCache,
    /// The execution claims and shared commit boundary for this partition
    /// ([`crate::CoordinatedWorkspaceBackends::workspace_coordinated_backends`]).
    ///
    /// Every ordinary mutation runs inside the boundary and every read settles
    /// an interrupted commit before exposing state, so an admission decision
    /// can read readiness and publish without a task write slipping in
    /// between.
    pub(super) coordination: crate::claim::TaskCoordination,
}

impl TaskV2Store {
    /// Compose a task store participating in one partition's commit boundary.
    pub(crate) fn with_commit_boundary(
        registry: TaskRegistryStore,
        workspace_id: String,
        coordination: Arc<TaskCommitBoundary>,
    ) -> Self {
        let bundle_store = TaskBundleStoreV2::new(registry.clone(), workspace_id.clone());
        Self {
            registry,
            bundle_store,
            workspace_id,
            envelope_cache: EnvelopeCache::default(),
            row_cache: RowCache::default(),
            coordination: crate::claim::TaskCoordination::new(coordination),
        }
    }

    /// Run an ordinary mutation inside the boundary.
    #[track_caller]
    pub(crate) fn in_boundary<T, F>(&self, op: F) -> Result<T, OrbitError>
    where
        F: FnOnce() -> Result<T, OrbitError>,
    {
        self.coordination.commit_boundary().enter_ordinary(op)
    }

    /// Settle an interrupted commit before a read exposes task state. One
    /// existence check when nothing is pending.
    #[track_caller]
    pub(super) fn ensure_recovered(&self) -> Result<(), OrbitError> {
        self.coordination.commit_boundary().recover_if_pending()
    }
}

pub(super) fn stamp_pending_events(
    bundle_events: &mut [TaskEventRowV2],
    pending_events: &mut [TaskEventRowV2],
    provenance: Option<&orbit_types::task::TaskWriteProvenance>,
) {
    for event in pending_events.iter_mut() {
        event.stamp_human_provenance(provenance);
    }
    let start = bundle_events.len().saturating_sub(pending_events.len());
    for event in &mut bundle_events[start..] {
        event.stamp_human_provenance(provenance);
    }
}

#[cfg(test)]
mod tests;
