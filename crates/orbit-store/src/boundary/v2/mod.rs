//! Task bundle v2 persistence is split into focused submodules by operation surface.
//! The `crud` module owns task creation, listing, filtering, searching, and deletion.
//! The `updates` module owns document and history mutations.
//! The `artifacts` module owns task artifact reads, manifests, and upserts.
//! The `sidecars` module owns comments and history row reads.
//! The `creation_grant` module carries a task's context creation grant through envelope revisions.
//! The `index` module owns generated index reads, rebuilds, bundle translation, and task locking helpers.
//! The `repair_gate` module bounds repeated automatic index rebuilds that keep failing over unchanged bundles.
//! The `envelope_cache` module owns freshness-stamped reuse of parsed envelopes.
//! The `observation` module owns informational display reads that never enter the commit boundary.
//! The `query` module owns in-memory, sidecar, and artifact query matching.
//! The `relations` module owns relation construction and replacement helpers.
//! The `sequencing` module owns monotonic event and comment sequence calculations.
//! The `artifact_paths` module owns artifact path normalization and safe resolution.
//! The `acceptance` module owns acceptance-criteria rendering and parsing.

mod acceptance;
mod artifact_paths;
mod artifacts;
mod bundle_stamp;
mod creation_grant;
mod crud;
pub(crate) mod desktop;
mod envelope_cache;
mod index;
pub(crate) mod listing;

mod observation;
mod query;
mod relations;
mod repair_gate;
mod row_cache;
pub(crate) mod sequencing;
mod sidecars;
mod updates;

use chrono::Utc;
use orbit_common::fs::io::atomic_write_bytes;
use orbit_common::security::release::sha256_hex;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::identity::OrbitId;
use orbit_types::task::{
    ArtifactManifestFileV2, ArtifactManifestV2, ExternalRef, TASK_ARTIFACT_FILES_DIR_NAME,
    TASK_ARTIFACT_SCHEMA_VERSION, TASK_ARTIFACTS_DIR_NAME, Task, TaskArtifact, TaskComment,
    TaskCommentRowV2, TaskEnvelopeV2, TaskEventRowV2, TaskHistoryEntry, TaskPriority, TaskRelation,
    TaskRelationType, TaskStatus, normalize_task_tags, validate_os_tags,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::boundary::coordination::TaskCommitBoundary;
use crate::boundary::v2_bundle::{TaskBundleStoreV2, TaskBundleV2, TaskDocumentV2};
use crate::contract::{
    RegisteredTaskResolution, TaskArtifactUpdateParams, TaskCreateParams, TaskDocumentUpdateParams,
    TaskHistoryUpdateParams, sort_task_created_desc_id_asc,
};
use crate::repository::task_index::{TaskIndexFilter, TaskRegistryStore};
use acceptance::{parse_acceptance, render_acceptance};
use creation_grant::{append_creation_grant, creation_state, reject_forged_grant};
use envelope_cache::{EnvelopeCache, EnvelopeStamp, persisted_file_stamp};
use relations::{relations_from_create_params, replace_relations};
use row_cache::RowCache;
use sequencing::{next_event_id, next_sequence};

pub(crate) use artifact_paths::normalize_v2_artifact_path;
pub(crate) use artifact_paths::resolve_v2_artifact_file_path;
pub(crate) use artifacts::{coverage_witness, reject_reserved_artifact, review_report_history};
pub(crate) use creation_grant::make_creation_grant;
pub(crate) use index::TaskIndexSelector;
pub(crate) use sidecars::{task_comment_from_row, task_history_from_events};
#[cfg(test)]
pub(crate) use updates::pending_document_write_checkpoint;
pub(crate) use updates::{pending_done_resolves, tags_changed_event};

pub struct TaskV2Store {
    registry: TaskRegistryStore,
    bundle_store: TaskBundleStoreV2,
    workspace_id: String,
    /// Envelope parses reused across listings; see [`envelope_cache`].
    envelope_cache: EnvelopeCache,
    /// Hydrated rows reused across listings; see [`row_cache`].
    row_cache: RowCache,
    /// The partition's durable commit boundary
    /// ([`crate::CoordinatedWorkspaceBackends::workspace_coordinated_backends`]).
    ///
    /// Every ordinary mutation runs inside the boundary and every read settles
    /// an interrupted commit before exposing state, so an admission decision
    /// can read readiness and publish without a task write slipping in
    /// between.
    pub(super) coordination: Arc<TaskCommitBoundary>,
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
            coordination,
        }
    }

    /// Run an ordinary mutation inside the boundary.
    #[track_caller]
    pub(crate) fn in_boundary<T, F>(&self, op: F) -> Result<T, OrbitError>
    where
        F: FnOnce() -> Result<T, OrbitError>,
    {
        self.coordination.enter_ordinary(op)
    }

    /// Settle an interrupted commit before a read exposes task state. One
    /// existence check when nothing is pending.
    #[track_caller]
    pub(super) fn ensure_recovered(&self) -> Result<(), OrbitError> {
        self.coordination.recover_if_pending()
    }
}

pub(crate) fn task_from_bundle(bundle: TaskBundleV2) -> Task {
    task_and_events_from_bundle(bundle).0
}

fn task_and_events_from_bundle(bundle: TaskBundleV2) -> (Task, Vec<TaskEventRowV2>) {
    let _span = orbit_common::tracing::trace_span!(
        target: "orbit.store.task_query",
        "task_bundle_materialization",
        task_id = %bundle.envelope.id,
    )
    .entered();
    let hold = orbit_types::task::TaskHold::from_events(&bundle.envelope.tags, &bundle.events);
    let mut task = Task::from_envelope_parts(
        bundle.envelope,
        bundle.description,
        parse_acceptance(&bundle.acceptance),
        bundle.plan,
        bundle.execution_summary,
    );
    task.hold = hold;
    (task, bundle.events)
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

fn parallel_chunks<T: Sync, R: Send>(
    items: &[T],
    min_items: usize,
    max_threads: usize,
    work: impl Fn(&[T]) -> R + Sync,
    on_panic: impl Fn(&[T]) -> R,
) -> Vec<R> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |p| p.get())
        .min(max_threads);
    if items.len() < min_items || threads < 2 || items.is_empty() {
        return vec![work(items)];
    }
    std::thread::scope(|scope| {
        let work = &work;
        let handles = items
            .chunks(items.len().div_ceil(threads))
            .map(|chunk| {
                (
                    chunk,
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || work(chunk))
                        .ok(),
                )
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|(chunk, handle)| match handle {
                Some(handle) => handle.join().unwrap_or_else(|_| on_panic(chunk)),
                None => work(chunk),
            })
            .collect()
    })
}

#[cfg(test)]
mod tests;
