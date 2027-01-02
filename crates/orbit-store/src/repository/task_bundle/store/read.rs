//! Bundle, envelope, manifest, search-doc and sidecar reads, listing, and
//! consistent and in-flight-tolerant read helpers.

use orbit_common::OrbitError;
use orbit_common::fs::io::{
    FileLockOptions, hold_step, with_shared_file_lock, with_shared_file_lock_options,
};
use orbit_types::task::{
    ArtifactManifestFileV2, ArtifactManifestV2, TASK_ARTIFACTS_DIR_NAME, TASK_COMMENTS_FILE_NAME,
    TASK_ENVELOPE_FILE_NAME, TASK_EVENTS_FILE_NAME, TaskCommentRowV2, TaskEnvelopeV2,
    TaskEventRowV2,
};
use std::path::{Path, PathBuf};

use super::lock::{has_interrupted_commit, refuse_interrupted_commit};
use super::{
    ARTIFACT_BLOB_READ_STEP, BUNDLE_READ_STEP, ENVELOPE_READ_STEP, SEARCH_DOCS_READ_STEP,
    SIDECAR_READ_STEP, TaskBundleStoreV2, TaskBundleV2, TaskSearchDocs,
};
#[cfg(any(test, feature = "test-support"))]
use super::{CANONICAL_BUNDLE_READS, LIGHTWEIGHT_BUNDLE_READS, LISTING_BUNDLE_READS};
use crate::driver::file::task_bundle::{
    EnvelopeSettlement, ManifestBlobReadFailure, PENDING_WRITE_FILE_NAME, acknowledged_loss_error,
    bundle_lock_target, bundle_writer_holds, check_envelope_pending_write, is_unpublished_stub,
    manifest_payload_fault_message, read_artifact_manifest_at, read_bundle_at,
    read_bundle_for_owner_at, read_bundle_lightweight_at, read_comments_at, read_envelope_at,
    read_events_at, read_search_docs_at, read_task_search_fields_at, read_verified_manifest_blob,
    verify_manifest_blob_entry,
};
#[cfg(feature = "test-support")]
use crate::repository::task_bundle::lock_timeout_hook;

impl TaskBundleStoreV2 {
    /// Canonical single-envelope read under this task's shared bundle lock.
    ///
    /// Waits for any active bundle writer to release the lock before reading
    /// `task.yaml`, refuses an interrupted commit or unresolved pending write,
    /// and returns [`OrbitError::NotFound`] when no bundle exists.
    pub(crate) fn read_envelope(&self, task_id: &str) -> Result<TaskEnvelopeV2, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        read_envelope_consistently(&bundle_dir)
    }

    /// Canonical full-bundle read: hashes every artifact payload.
    pub(crate) fn read_bundle(&self, task_id: &str) -> Result<TaskBundleV2, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        read_bundle_consistently(&bundle_dir, None)
    }

    /// Canonical full-bundle read for a task owned by another registered
    /// workspace, carrying `owning_workspace` (`(partition_id, cli_selector)`)
    /// into missing-blob recovery guidance.
    pub(crate) fn read_bundle_for_owner(
        &self,
        task_id: &str,
        owning_workspace: (&str, &str),
    ) -> Result<TaskBundleV2, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        read_bundle_consistently(&bundle_dir, Some(owning_workspace))
    }

    /// Registration is the creation commit point, after the complete bundle and
    /// its parent directory have been synced. Check it under the publication /
    /// deletion lock, then verify only the envelope identity. Mutable documents,
    /// history, comments and artifacts are deliberately outside receipt recovery.
    pub(crate) fn committed_creation_id(
        &self,
        task_id: &str,
    ) -> Result<Option<String>, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        with_shared_file_lock(
            &bundle_lock_target(&bundle_dir),
            "task creation receipt",
            || {
                let Some(binding) = self.registry.find_task_binding(task_id)? else {
                    // The existing creation path will either finish publication at
                    // the reserved ID or refuse an unreadable retained bundle.
                    return Ok(None);
                };
                if binding.partition_id != self.workspace_id
                    || orbit_common::fs::physical::normalize_path(&binding.canonical_path)
                        != orbit_common::fs::physical::normalize_path(&bundle_dir)
                {
                    return Err(OrbitError::Store(
                        "creation task registration does not match its workspace and bundle".into(),
                    ));
                }
                // Do not translate missing/corrupt registered envelopes to None:
                // that would route damage into the creation/recovery path.
                let envelope = read_envelope_at(&bundle_dir)?;
                envelope
                    .validate()
                    .map_err(|error| OrbitError::Store(error.to_string()))?;
                Ok(Some(envelope.id))
            },
        )
    }

    /// Assemble a task bundle without opening artifact payload bytes.
    pub(crate) fn read_bundle_lightweight(
        &self,
        task_id: &str,
    ) -> Result<TaskBundleV2, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        read_bundle_lightweight_consistently(&bundle_dir)
    }

    /// Task-only fallback for the lexical index when search sidecars fail.
    pub(crate) fn read_task_search_fields(
        &self,
        task_id: &str,
    ) -> Result<TaskBundleV2, OrbitError> {
        read_under_bundle_lock(&self.bundle_path(task_id)?, read_task_search_fields_at)
    }

    /// Read only a task's artifact manifest, under the same shared lock and
    /// interrupted-commit refusal as a lightweight bundle read.
    pub(crate) fn read_artifact_manifest(
        &self,
        task_id: &str,
    ) -> Result<Option<ArtifactManifestV2>, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        read_artifact_manifest_consistently(&bundle_dir)
    }

    /// Read one manifest blob under the shared bundle lock.
    ///
    /// This does not open or hash the rest of the bundle, so it is not a
    /// canonical or lightweight bundle read. It checks this file's size and
    /// manifest sha256, and refuses an interrupted commit the same way a
    /// bundle read does.
    pub(crate) fn read_manifest_blob(
        &self,
        task_id: &str,
        file: &ArtifactManifestFileV2,
    ) -> Result<Vec<u8>, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        if !bundle_dir.try_exists()? {
            return Err(OrbitError::not_found(
                orbit_common::NotFoundKind::Task,
                task_id.to_string(),
            ));
        }
        hold_step(ARTIFACT_BLOB_READ_STEP, || {
            with_shared_file_lock(&bundle_lock_target(&bundle_dir), "task artifact v2", || {
                refuse_interrupted_commit(&bundle_dir)?;
                let artifact_dir = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
                read_verified_manifest_blob(&artifact_dir, file).map_err(|failure| match failure {
                    ManifestBlobReadFailure::Payload(
                        orbit_common::ArtifactPayloadFault::Missing,
                    ) if file.payload_loss.is_some() => match &file.payload_loss {
                        Some(loss) => acknowledged_loss_error(task_id, file, loss),
                        None => unreachable!("checked above"),
                    },
                    ManifestBlobReadFailure::Payload(fault) => OrbitError::TaskBundleCorrupt {
                        task_id: task_id.to_string(),
                        path: bundle_dir.to_string_lossy().into_owned(),
                        reason: OrbitError::Store(manifest_payload_fault_message(
                            fault,
                            &artifact_dir.join(&file.blob),
                            task_id,
                            None,
                        ))
                        .to_string(),
                        payload_fault: Some(fault),
                    },
                    ManifestBlobReadFailure::Error(error) => error.into(),
                })
            })
        })
    }

    /// Authenticate one manifest entry under the shared bundle lock without
    /// requiring bytes for an entry whose missing payload is already
    /// operator-acknowledged lost. Containment violations, tampered files on
    /// disk, and unacknowledged missing blobs still fail closed.
    pub(crate) fn verify_manifest_blob(
        &self,
        task_id: &str,
        file: &ArtifactManifestFileV2,
    ) -> Result<(), OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        if !bundle_dir.try_exists()? {
            return Err(OrbitError::not_found(
                orbit_common::NotFoundKind::Task,
                task_id.to_string(),
            ));
        }
        hold_step(ARTIFACT_BLOB_READ_STEP, || {
            with_shared_file_lock(&bundle_lock_target(&bundle_dir), "task artifact v2", || {
                refuse_interrupted_commit(&bundle_dir)?;
                let artifact_dir = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
                verify_manifest_blob_entry(&artifact_dir, file).map_err(|failure| match failure {
                    ManifestBlobReadFailure::Payload(fault) => OrbitError::TaskBundleCorrupt {
                        task_id: task_id.to_string(),
                        path: bundle_dir.to_string_lossy().into_owned(),
                        reason: OrbitError::Store(manifest_payload_fault_message(
                            fault,
                            &artifact_dir.join(&file.blob),
                            task_id,
                            None,
                        ))
                        .to_string(),
                        payload_fault: Some(fault),
                    },
                    ManifestBlobReadFailure::Error(error) => error.into(),
                })
            })
        })
    }

    /// List bundles registered to this workspace using the lightweight read.
    ///
    /// Task-field corruption is still fail-fast — one damaged envelope, body,
    /// event log, or event/envelope status mismatch fails the list so store
    /// damage is never silently hidden. Artifact payload existence, size, and
    /// sha256 are deferred; [`Self::read_bundle`] and explicit reindex, import,
    /// publication restore, and bulk artifact retrieval still verify those
    /// bytes. Local single-artifact reads ([`Self::read_manifest_blob`])
    /// verify only the requested blob.
    /// An incomplete multi-file write is recognized by `.pending-write.yaml`
    /// and recovered rather than reported as damage. What is *not* fail-fast
    /// is a bundle caught mid-publication or mid-removal by a concurrent
    /// writer (ORB-10988 / F2026-07-119): the binding list is a snapshot, so a
    /// create or delete of one task would otherwise fail every read of every
    /// other task. Those bundles are skipped, exactly as they would be had
    /// the snapshot been taken a moment earlier or later.
    pub(crate) fn list_bundles(&self) -> Result<Vec<TaskBundleV2>, OrbitError> {
        let bindings = self.registry.tasks_for_workspace(&self.workspace_id)?;
        let mut bundles = Vec::with_capacity(bindings.len());
        for binding in &bindings {
            if let Some(bundle) = read_bundle_tolerating_in_flight(&binding.canonical_path)? {
                bundles.push(bundle);
            }
        }
        Ok(bundles)
    }

    /// Read one registered bundle on the lightweight listing path, skipping it
    /// when a concurrent writer has it in flight. See [`Self::list_bundles`]
    /// for the tolerance rule and the checks this read defers.
    pub(crate) fn read_bundle_if_settled(
        &self,
        task_id: &str,
    ) -> Result<Option<TaskBundleV2>, OrbitError> {
        read_bundle_tolerating_in_flight(&self.bundle_path(task_id)?)
    }

    /// The documents task search matches on, read under this bundle's shared
    /// lock without its envelope or event log (see [`read_search_docs_at`]).
    ///
    /// A pruning read: `None` means the files cannot decide (a pending write,
    /// a bundle in flight, any read failure), and the caller falls back to
    /// [`Self::read_bundle_if_settled`], which decides authoritatively and
    /// reports the failure itself.
    pub(crate) fn read_search_docs(&self, task_id: &str) -> Option<TaskSearchDocs> {
        // One span per call on the task-query target, like the freshness
        // span, so search cost audits can count bundle-document reads at
        // the composed-runtime boundary.
        let _span = orbit_common::tracing::trace_span!(
            target: "orbit.store.task_query",
            "task_search_docs_read",
            task_id = %task_id,
        )
        .entered();
        let bundle_dir = self.bundle_path(task_id).ok()?;
        if !bundle_dir.try_exists().ok()? {
            return None;
        }
        hold_step(SEARCH_DOCS_READ_STEP, || {
            with_shared_file_lock(&bundle_lock_target(&bundle_dir), "task artifact v2", || {
                read_search_docs_at(&bundle_dir)
            })
        })
        .ok()
        .flatten()
    }

    /// This task's event log alone, read under its shared bundle lock without
    /// the rest of the bundle (see [`read_events_at`]).
    ///
    /// `None` when the log cannot be read on its own: an incomplete write is
    /// recorded for the bundle, or a commit interrupted after its decision
    /// awaits replay. The caller then settles the partition and reads the
    /// whole bundle.
    pub(crate) fn read_events_if_settled(
        &self,
        task_id: &str,
    ) -> Result<Option<Vec<TaskEventRowV2>>, OrbitError> {
        self.read_sidecar_if_settled(task_id, read_events_at)
    }

    /// [`Self::read_events_if_settled`] for the comment log.
    pub(crate) fn read_comments_if_settled(
        &self,
        task_id: &str,
    ) -> Result<Option<Vec<TaskCommentRowV2>>, OrbitError> {
        self.read_sidecar_if_settled(task_id, read_comments_at)
    }

    /// The event and comment logs the two reads above parse, for a caller
    /// that stamps them instead of reading them. `None` when the logs alone
    /// do not show what a read would return: an incomplete write is recorded
    /// for the bundle, or an interrupted commit awaits replay.
    pub(crate) fn settled_log_paths(
        &self,
        task_id: &str,
    ) -> Result<Option<[PathBuf; 2]>, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        if bundle_dir.join(PENDING_WRITE_FILE_NAME).try_exists()?
            || has_interrupted_commit(&bundle_dir)?
        {
            return Ok(None);
        }
        Ok(Some([
            bundle_dir.join(TASK_EVENTS_FILE_NAME),
            bundle_dir.join(TASK_COMMENTS_FILE_NAME),
        ]))
    }

    /// The bundle directory a caller stamps instead of reading, under the
    /// same settledness rule as [`Self::settled_log_paths`]: `None` while an
    /// incomplete write is recorded for it or an interrupted commit awaits
    /// replay.
    pub(crate) fn settled_bundle_dir(&self, task_id: &str) -> Result<Option<PathBuf>, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        if bundle_dir.join(PENDING_WRITE_FILE_NAME).try_exists()?
            || has_interrupted_commit(&bundle_dir)?
        {
            return Ok(None);
        }
        Ok(Some(bundle_dir))
    }

    /// The bundle directory when it holds data but has no `task.yaml`, which
    /// is damage by the rule [`Self::list_bundles`] applies; `None` for an
    /// absent directory, an unpublished stub or a present envelope.
    pub(crate) fn damaged_bundle_dir(&self, task_id: &str) -> Result<Option<PathBuf>, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        let damaged = bundle_dir.try_exists()?
            && !bundle_dir.join(TASK_ENVELOPE_FILE_NAME).is_file()
            && !is_unpublished_stub(&bundle_dir);
        Ok(damaged.then_some(bundle_dir))
    }

    /// Read one registered bundle's envelope, skipping it when a concurrent
    /// writer has it in flight. See [`Self::list_bundles`] for the rule.
    pub(crate) fn read_envelope_if_settled(
        &self,
        task_id: &str,
    ) -> Result<Option<TaskEnvelopeV2>, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        hold_step(ENVELOPE_READ_STEP, || {
            const IN_FLIGHT_ENVELOPE_RECHECKS: usize = 2;
            let mut rechecks_remaining = IN_FLIGHT_ENVELOPE_RECHECKS;
            loop {
                let envelope = match read_envelope_at(&bundle_dir) {
                    Ok(envelope) => envelope,
                    Err(err) => return skip_if_in_flight(&bundle_dir, err),
                };
                match check_envelope_pending_write(&bundle_dir) {
                    Ok(EnvelopeSettlement::Settled) => return Ok(Some(envelope)),
                    Ok(EnvelopeSettlement::RecoveryRequired(err)) => {
                        // A live `PendingWriteGuard` writer still holds the
                        // exclusive bundle lock between `rewrite_envelope` and
                        // `pending.finish()`. Skip it instead of treating the
                        // in-flight write as requiring recovery; if the lock is
                        // now free, re-check briefly in case the writer just
                        // finished `pending.finish()` and unlocked.
                        if bundle_writer_holds(&bundle_dir) {
                            orbit_common::tracing::debug!(
                                target: "orbit.store.task_bundle_v2",
                                bundle_dir = %bundle_dir.display(),
                                "skipped a task bundle envelope held by an active pending-write writer",
                            );
                            return Ok(None);
                        }
                        if rechecks_remaining == 0 {
                            return skip_if_in_flight(&bundle_dir, err);
                        }
                        rechecks_remaining -= 1;
                    }
                    Err(err) => return skip_if_in_flight(&bundle_dir, err),
                }
            }
        })
    }

    fn read_sidecar_if_settled<T>(
        &self,
        task_id: &str,
        read: fn(&Path) -> Result<Option<Vec<T>>, OrbitError>,
    ) -> Result<Option<Vec<T>>, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        // As for a whole-bundle read, a missing bundle needs no lock target.
        if !bundle_dir.try_exists()? {
            return read(&bundle_dir);
        }
        hold_step(SIDECAR_READ_STEP, || {
            with_shared_file_lock(&bundle_lock_target(&bundle_dir), "task artifact v2", || {
                if has_interrupted_commit(&bundle_dir)? {
                    return Ok(None);
                }
                read(&bundle_dir)
            })
        })
    }
}

/// Assemble a whole bundle under this task's shared read lock.
///
/// A bundle spans several files, so reading it is only atomic with respect to
/// a lifecycle write that publishes across those same files if the reader
/// observes the writer's lock (ORB-11349). Without it a reader could pair an
/// appended transition event with the envelope the writer had not yet
/// republished, and report that mismatch as bundle corruption.
///
/// Envelope-only reads stay lock-free on purpose: `task.yaml` is renamed into
/// place atomically, so one file is always self-consistent, and the index
/// validation that reads it on every listing pays nothing here.
pub(super) fn read_bundle_consistently(
    bundle_dir: &Path,
    owning_workspace: Option<(&str, &str)>,
) -> Result<TaskBundleV2, OrbitError> {
    let _span = orbit_common::tracing::trace_span!(
        target: "orbit.store.task_query", "task_bundle_canonical_read",
    )
    .entered();
    // A missing bundle cannot be in a lifecycle transition. Avoid asking the
    // shared-lock helper to create a stable lock target for a filtered miss.
    if !bundle_dir.try_exists()? {
        return match owning_workspace {
            Some(owner) => read_bundle_for_owner_at(bundle_dir, owner),
            None => read_bundle_at(bundle_dir),
        };
    }

    #[cfg(any(test, feature = "test-support"))]
    CANONICAL_BUNDLE_READS.with(|reads| reads.set(reads.get() + 1));
    hold_step(BUNDLE_READ_STEP, || {
        with_shared_file_lock(&bundle_lock_target(bundle_dir), "task artifact v2", || {
            refuse_interrupted_commit(bundle_dir)?;
            match owning_workspace {
                Some(owner) => read_bundle_for_owner_at(bundle_dir, owner),
                None => read_bundle_at(bundle_dir),
            }
        })
    })
}

/// Same shared bundle lock as [`read_bundle_consistently`], reading only the
/// envelope instead of assembling the whole bundle.
fn read_envelope_consistently(bundle_dir: &Path) -> Result<TaskEnvelopeV2, OrbitError> {
    let _span = orbit_common::tracing::trace_span!(
        target: "orbit.store.task_query",
        "task_envelope_canonical_read",
    )
    .entered();
    // A missing bundle cannot be in a lifecycle transition. Avoid asking the
    // shared-lock helper to create a stable lock target for a filtered miss.
    if !bundle_dir.try_exists()? {
        return read_envelope_at(bundle_dir);
    }

    hold_step(ENVELOPE_READ_STEP, || {
        with_shared_file_lock_options(
            &bundle_lock_target(bundle_dir),
            "task artifact v2",
            bundle_read_lock_options(),
            || {
                refuse_interrupted_commit(bundle_dir)?;
                let envelope = read_envelope_at(bundle_dir)?;
                match check_envelope_pending_write(bundle_dir)? {
                    EnvelopeSettlement::Settled => Ok(envelope),
                    EnvelopeSettlement::RecoveryRequired(err) => Err(err),
                }
            },
        )
    })
}

fn bundle_read_lock_options() -> FileLockOptions {
    #[cfg(feature = "test-support")]
    {
        lock_timeout_hook::applied(FileLockOptions::default())
    }
    #[cfg(not(feature = "test-support"))]
    {
        FileLockOptions::default()
    }
}

/// Same lock as [`read_bundle_consistently`], without hashing artifact blobs.
fn read_bundle_lightweight_consistently(bundle_dir: &Path) -> Result<TaskBundleV2, OrbitError> {
    let _span = orbit_common::tracing::trace_span!(
        target: "orbit.store.task_query", "task_bundle_lightweight_read",
    )
    .entered();
    #[cfg(any(test, feature = "test-support"))]
    LIGHTWEIGHT_BUNDLE_READS.with(|reads| reads.set(reads.get() + 1));
    read_under_bundle_lock(bundle_dir, read_bundle_lightweight_at)
}

fn read_under_bundle_lock<T>(
    bundle_dir: &Path,
    read: fn(&Path) -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    if !bundle_dir.try_exists()? {
        return read(bundle_dir);
    }

    hold_step(BUNDLE_READ_STEP, || {
        with_shared_file_lock(&bundle_lock_target(bundle_dir), "task artifact v2", || {
            refuse_interrupted_commit(bundle_dir)?;
            read(bundle_dir)
        })
    })
}

/// Same lock as [`read_bundle_lightweight_consistently`], reading only the
/// artifact manifest instead of assembling the whole bundle.
fn read_artifact_manifest_consistently(
    bundle_dir: &Path,
) -> Result<Option<ArtifactManifestV2>, OrbitError> {
    read_under_bundle_lock(bundle_dir, read_artifact_manifest_at)
}

pub(super) fn read_bundle_tolerating_in_flight(
    bundle_dir: &Path,
) -> Result<Option<TaskBundleV2>, OrbitError> {
    #[cfg(any(test, feature = "test-support"))]
    LISTING_BUNDLE_READS.with(|reads| reads.set(reads.get() + 1));
    match read_bundle_lightweight_consistently(bundle_dir) {
        Ok(bundle) => Ok(Some(bundle)),
        Err(err) => skip_if_in_flight(bundle_dir, err),
    }
}

/// Convert a failed bundle read into `Ok(None)` when the bundle is provably
/// mid-flight rather than damaged, and re-raise it otherwise.
///
/// The directory is rechecked after the failed read: a concurrent deletion
/// can remove it between the registry snapshot and lock acquisition. An old
/// sentinel file alone is never evidence that a damaged bundle is in flight.
/// Unpublished stubs (no `task.yaml` and no bundle content) are skipped so
/// listing of healthy neighbors still succeeds. A data-bearing directory
/// missing `task.yaml` is corruption, not a stub.
fn skip_if_in_flight<T>(bundle_dir: &Path, err: OrbitError) -> Result<Option<T>, OrbitError> {
    if is_unpublished_stub(bundle_dir) {
        orbit_common::tracing::debug!(
            target: "orbit.store.task_bundle_v2",
            bundle_dir = %bundle_dir.display(),
            error = %err,
            "skipped an unpublished task-bundle stub",
        );
        return Ok(None);
    }
    if bundle_dir.try_exists().unwrap_or(true) {
        return Err(err);
    }
    orbit_common::tracing::debug!(
        target: "orbit.store.task_bundle_v2",
        bundle_dir = %bundle_dir.display(),
        error = %err,
        "skipped a task bundle held by a concurrent writer",
    );
    Ok(None)
}
