//! Bundle creation, deletion, deletion recovery, document/envelope/manifest
//! rewrites, and event/comment appends.

use orbit_common::OrbitError;
use orbit_common::fs::io::{
    atomic_write_text, atomic_write_text_volatile, sync_parent_dir, with_exclusive_file_lock,
};
use orbit_types::task::{
    ArtifactManifestV2, TASK_ARTIFACT_MANIFEST_FILE_NAME, TASK_ARTIFACTS_DIR_NAME,
    TASK_COMMENTS_FILE_NAME, TASK_EVENTS_FILE_NAME, TaskCommentRowV2, TaskEnvelopeV2,
    TaskEventRowV2,
};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use super::read::read_bundle_consistently;
use super::{TaskBundleCreateResult, TaskBundleStoreV2, TaskBundleV2, TaskDocumentV2};
use crate::driver::file::task_bundle::{
    PendingWriteGuard, append_jsonl_rows, bundle_lock_target, cleanup_partial_bundle_best_effort,
    publish_envelope, recover_pending_write, write_bundle_at,
    write_bundle_with_inline_artifacts_at,
};
use crate::driver::file::yaml::{serialize_yaml_with, write_yaml_durable_with};

impl TaskBundleStoreV2 {
    /// Publish `envelope` as `task_id`'s `task.yaml` within `pending`'s write.
    pub(crate) fn publish_pending_envelope(
        &self,
        pending: &mut PendingWriteGuard<'_>,
        task_id: &str,
        envelope: &TaskEnvelopeV2,
    ) -> Result<(), OrbitError> {
        validate_envelope_for(task_id, envelope)?;
        pending.publish_envelope(envelope)
    }

    /// The caller has durably reserved this ID for one action and input digest.
    /// Re-enter after a crash under the canonical bundle lock. A readable bundle
    /// wins; unreadable bytes are retained for explicit recovery.
    /// The replay flag is decided under the lock, so concurrent creators
    /// cannot both report publishing the same bundle.
    pub(crate) fn create_or_recover_action_bundle(
        &self,
        proposed: &TaskBundleV2,
        initial_blobs: &[(String, Vec<u8>)],
    ) -> Result<(TaskBundleV2, bool), OrbitError> {
        let id = &proposed.envelope.id;
        let path = self.bundle_path(id)?;
        with_exclusive_file_lock(&bundle_lock_target(&path), "task action admission", || {
            // Re-entrant read under the same lock as lifecycle writes.
            if let Ok(existing) = read_bundle_consistently(&path, None) {
                self.registry
                    .register_task_bundle(id, &self.workspace_id, &path)?;
                return Ok((existing, true));
            }
            if path.try_exists()? {
                return Err(OrbitError::Store(
                    "action task bundle is unreadable; repair the retained bundle before replay"
                        .into(),
                ));
            }
            self.create_bundle_locked(id, &path, proposed, initial_blobs)?;
            Ok((proposed.clone(), false))
        })
    }

    pub(crate) fn create_bundle(
        &self,
        bundle: &TaskBundleV2,
        initial_blobs: &[(String, Vec<u8>)],
    ) -> Result<TaskBundleCreateResult, OrbitError> {
        let task_id = bundle.envelope.id.clone();
        let bundle_dir = self.bundle_path(&task_id)?;
        with_exclusive_file_lock(
            &bundle_lock_target(&bundle_dir),
            "task bundle create",
            || self.create_bundle_locked(&task_id, &bundle_dir, bundle, initial_blobs),
        )
    }

    pub(crate) fn delete_bundle(&self, task_id: &str) -> Result<bool, OrbitError> {
        orbit_types::task::validate_orb_task_id(task_id)?;
        let bundle_dir = self.bundle_path(task_id)?;
        with_exclusive_file_lock(
            &bundle_lock_target(&bundle_dir),
            "task bundle delete",
            || self.delete_bundle_locked(task_id, &bundle_dir),
        )
    }

    /// Reindex resumes only published deletions, never deletes a live bundle.
    pub(crate) fn recover_deletion(&self, task_id: &str) -> Result<bool, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        with_exclusive_file_lock(
            &bundle_lock_target(&bundle_dir),
            "task deletion recovery",
            || {
                if !deletion_path(&bundle_dir).try_exists()? {
                    return Ok(false);
                }
                self.delete_bundle_locked(task_id, &bundle_dir)
            },
        )
    }

    pub(crate) fn rewrite_document(
        &self,
        task_id: &str,
        document: TaskDocumentV2,
        content: &str,
    ) -> Result<(), OrbitError> {
        let path = self.bundle_path(task_id)?.join(document.file_name());
        atomic_write_text(&path, content).map_err(|err| OrbitError::from_write_io(&path, err))
    }

    pub(crate) fn rewrite_envelope(
        &self,
        task_id: &str,
        envelope: &TaskEnvelopeV2,
    ) -> Result<(), OrbitError> {
        validate_envelope_for(task_id, envelope)?;
        publish_envelope(&self.envelope_path(task_id)?, envelope)
    }

    /// Show `envelope` to readers at once, without its durability syncs. For
    /// a coordinated commit's decided transition, whose journal replays it
    /// durably if the volatile copy is lost; [`Self::rewrite_envelope`]
    /// makes it durable before the journal settles.
    pub(crate) fn publish_envelope_volatile(
        &self,
        task_id: &str,
        envelope: &TaskEnvelopeV2,
    ) -> Result<(), OrbitError> {
        validate_envelope_for(task_id, envelope)?;
        let path = self.envelope_path(task_id)?;
        let yaml = serialize_yaml_with(envelope, |err| OrbitError::Store(err.to_string()))?;
        atomic_write_text_volatile(&path, &yaml)
            .map_err(|err| OrbitError::from_write_io(&path, err))
    }

    pub(crate) fn rewrite_artifact_manifest(
        &self,
        task_id: &str,
        manifest: &ArtifactManifestV2,
    ) -> Result<(), OrbitError> {
        manifest.validate()?;
        write_yaml_durable_with(
            &self
                .bundle_path(task_id)?
                .join(TASK_ARTIFACTS_DIR_NAME)
                .join(TASK_ARTIFACT_MANIFEST_FILE_NAME),
            manifest,
            |err| OrbitError::Store(err.to_string()),
        )
    }

    /// Append `events` in order with one write and one sync.
    pub(crate) fn append_events(
        &self,
        task_id: &str,
        events: &[TaskEventRowV2],
    ) -> Result<(), OrbitError> {
        for event in events {
            event.validate()?;
        }
        append_jsonl_rows(
            &self.bundle_path(task_id)?.join(TASK_EVENTS_FILE_NAME),
            events,
        )
    }

    /// Append `comments` in order with one write and one sync.
    pub(crate) fn append_comments(
        &self,
        task_id: &str,
        comments: &[TaskCommentRowV2],
    ) -> Result<(), OrbitError> {
        for comment in comments {
            comment.validate()?;
        }
        append_jsonl_rows(
            &self.bundle_path(task_id)?.join(TASK_COMMENTS_FILE_NAME),
            comments,
        )
    }

    fn create_bundle_locked(
        &self,
        task_id: &str,
        bundle_dir: &Path,
        bundle: &TaskBundleV2,
        initial_blobs: &[(String, Vec<u8>)],
    ) -> Result<TaskBundleCreateResult, OrbitError> {
        if deletion_path(bundle_dir).try_exists()? {
            return Err(OrbitError::Store(
                "task deletion is pending; rerun deletion or reindex before creation".into(),
            ));
        }
        if bundle_dir.try_exists()? {
            return Err(OrbitError::Store(format!(
                "task bundle already exists at {}",
                bundle_dir.display()
            )));
        }

        // Nothing is removed on a failed write: the staged write removes its own
        // staging directory, and its publish removes a bundle it published whose
        // directory sync then fails.
        if initial_blobs.is_empty() {
            write_bundle_at(bundle_dir, bundle)?;
        } else {
            write_bundle_with_inline_artifacts_at(bundle_dir, bundle, initial_blobs)?;
        }

        // `write_bundle_at` fsyncs each artifact into `bundle_dir`, but the
        // mkdir that created `bundle_dir` is an entry in its parent that is
        // otherwise left in the page cache. Without fsyncing the parent, a power
        // loss in the creation window can orphan the whole bundle even though
        // every file inside was durably written.
        if let Err(err) = sync_parent_path(bundle_dir) {
            cleanup_partial_bundle_best_effort(bundle_dir, "bundle dir fsync", &err);
            return Err(err);
        }

        let binding =
            match self
                .registry
                .register_task_bundle(task_id, &self.workspace_id, bundle_dir)
            {
                Ok(binding) => binding,
                Err(err) => {
                    cleanup_partial_bundle_best_effort(bundle_dir, "registry registration", &err);
                    return Err(err);
                }
            };
        Ok(TaskBundleCreateResult { binding })
    }

    fn delete_bundle_locked(&self, task_id: &str, bundle_dir: &Path) -> Result<bool, OrbitError> {
        let tombstone = deletion_path(bundle_dir);
        let published = tombstone.try_exists()?;
        let exists = bundle_dir.try_exists()?;
        if published && exists {
            return Err(OrbitError::Store(format!(
                "task {task_id} has both a canonical bundle and a deletion tombstone; retained both for repair"
            )));
        }
        // A leftover write is settled, its receipt stored, before its journal
        // goes with the bundle; one that cannot be keeps the bundle.
        if exists {
            recover_pending_write(bundle_dir, self.ledger())?;
        }
        // Rename publishes deletion before any destructive cleanup. The whole
        // bundle survives registry failure, and a cleanup failure stays outside
        // the canonical namespace. Retry always rolls a published deletion forward.
        if exists {
            fs::rename(bundle_dir, &tombstone)
                .map_err(|err| OrbitError::from_write_io(bundle_dir, err))?;
        }
        if exists || published {
            sync_parent_path(&tombstone)?;
        }
        let unregistered = self
            .registry
            .unregister_task_bundle(task_id, &self.workspace_id)?;
        if exists || published {
            fs::remove_dir_all(&tombstone)
                .map_err(|err| OrbitError::from_write_io(&tombstone, err))?;
            sync_parent_path(&tombstone)?;
        }
        Ok(unregistered || exists || published)
    }
}

fn sync_parent_path(path: &Path) -> Result<(), OrbitError> {
    let parent = path.parent().ok_or_else(|| {
        OrbitError::Store(format!("path has no parent directory: {}", path.display()))
    })?;
    let parent_dir = File::open(parent).map_err(|err| OrbitError::from_write_io(path, err))?;
    sync_parent_dir(&parent_dir).map_err(|err| OrbitError::from_write_io(path, err))
}

/// A published deletion is retained here until registry/projection removal and
/// cleanup finish. Canonical and tombstone coexistence is ambiguous and retained.
pub(crate) fn deletion_path(bundle_dir: &Path) -> PathBuf {
    bundle_dir.with_extension("deleted")
}

fn validate_envelope_for(task_id: &str, envelope: &TaskEnvelopeV2) -> Result<(), OrbitError> {
    if envelope.id != task_id {
        return Err(OrbitError::InvalidInput(format!(
            "task envelope id '{}' does not match target task id '{task_id}'",
            envelope.id
        )));
    }
    Ok(envelope.validate()?)
}
