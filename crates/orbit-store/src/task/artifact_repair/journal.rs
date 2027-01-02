//! Persist repair intent and settle interrupted repairs inside the task write lock.

use chrono::{DateTime, Utc};
use orbit_common::security::release::sha256_hex;
use orbit_common::{ArtifactPayloadFault, OrbitError};
use orbit_types::task::{
    ArtifactPayloadLoss, TASK_ARTIFACT_SCHEMA_VERSION, TASK_ARTIFACTS_DIR_NAME, TaskEventRowV2,
    TaskWriteProvenance,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::driver::file::task_bundle::artifact_blob::journal as journal_io;
use crate::driver::file::task_bundle::artifact_blob::restored_blob_receipt;
use crate::driver::file::task_bundle::{
    ManifestBlobReadFailure, TaskBundleV2, read_verified_manifest_blob,
};
use crate::repository::task_bundle::{StatusWrite, next_event_id};
use crate::task::{TaskV2Store, stamp_pending_events};

const PENDING_ARTIFACT_REPAIR_FILE_NAME: &str = ".repair-pending.yaml";

pub(super) struct RepairHistoryEvent<'a> {
    pub(super) operation_id: &'a str,
    pub(super) at: DateTime<Utc>,
    pub(super) actor: &'a str,
    pub(super) note: String,
    pub(super) write_provenance: Option<&'a TaskWriteProvenance>,
}

/// Full identity of one planned artifact blob repair persisted in the durable
/// repair journal so crash recovery matches only the exact original manifest
/// entry and never touches or falsely attributes an unrelated replacement.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingRepairEntry {
    pub(super) path: String,
    pub(super) blob: String,
    pub(super) sha256: String,
    pub(super) size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) expected_payload_loss: Option<ArtifactPayloadLoss>,
}

/// Durable journal written inside `artifacts/.repair-pending.yaml` via
/// descriptor-relative no-follow/no-replace I/O before any restored blob or
/// manifest mutation takes effect, and removed only after the
/// `artifact_blobs_repaired` event with matching `operation_id` commits to
/// `events.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingArtifactBlobRepair {
    pub(super) schema_version: u32,
    pub(super) operation_id: String,
    #[serde(default)]
    pub(super) publication_receipts: bool,
    pub(super) at: DateTime<Utc>,
    pub(super) by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) write_provenance: Option<TaskWriteProvenance>,
    #[serde(default)]
    pub(super) restored_entries: Vec<PendingRepairEntry>,
    #[serde(default)]
    pub(super) acknowledged_entries: Vec<PendingRepairEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reason: Option<String>,
    pub(super) note: String,
}

impl TaskV2Store {
    /// Settle any pending `.repair-pending.yaml` journal for `task_id` while
    /// the caller holds the task's exclusive bundle write lock.
    ///
    /// Called automatically before every ordinary task mutation inside
    /// `with_task_lock` / `with_task_comment_lock` /
    /// `with_task_handed_off_comment_lock` as well as on repair retry so an
    /// interrupted repair never loses its audit history event or collides with
    /// subsequent sequential event IDs.
    pub(in crate::task) fn recover_pending_repair_journal(
        &self,
        task_id: &str,
    ) -> Result<bool, OrbitError> {
        let bundle_dir = match self.bundle_store.bundle_path(task_id) {
            Ok(path) => path,
            Err(OrbitError::NotFound { .. }) => return Ok(false),
            Err(err) => return Err(err),
        };
        let Some(raw_bytes) = journal_io::read_contained_bundle_artifact_file(
            &bundle_dir,
            PENDING_ARTIFACT_REPAIR_FILE_NAME,
        )?
        else {
            return Ok(false);
        };
        let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
        let raw = String::from_utf8(raw_bytes).map_err(|err| {
            OrbitError::Store(format!(
                "invalid UTF-8 in pending repair journal for {task_id}: {err}"
            ))
        })?;
        let journal: PendingArtifactBlobRepair = serde_yaml::from_str(&raw).map_err(|err| {
            OrbitError::Store(format!(
                "invalid pending repair journal for {task_id}: {err}"
            ))
        })?;
        if journal.schema_version != TASK_ARTIFACT_SCHEMA_VERSION {
            return Err(OrbitError::Store(format!(
                "unsupported pending repair journal schema_version {} for {task_id}",
                journal.schema_version
            )));
        }
        if journal.operation_id.trim().is_empty() {
            return Err(OrbitError::Store(format!(
                "pending repair journal for {task_id} is missing operation_id"
            )));
        }

        let mut bundle = self.bundle_store.read_bundle_lightweight(task_id)?;
        let already_recorded = bundle.events.iter().any(|event| {
            event.event_type == "artifact_blobs_repaired"
                && event.operation_id.as_deref() == Some(journal.operation_id.as_str())
        });
        if already_recorded {
            cleanup_repair_receipts(&artifacts_root, &journal)?;
            remove_pending_repair_journal(&bundle_dir)?;
            return Ok(false);
        }

        let mut actually_restored = Vec::new();
        let mut actually_acknowledged = Vec::new();
        if let Some(mut manifest) = bundle.artifact_manifest.take() {
            let mut manifest_needs_fix = false;
            for planned in &journal.restored_entries {
                let Some(file) = manifest.files.iter_mut().find(|file| {
                    file.path == planned.path
                        && file.blob == planned.blob
                        && file.sha256 == planned.sha256
                        && file.size_bytes == planned.size_bytes
                }) else {
                    continue;
                };
                if !journal.publication_receipts
                    || !restored_blob_receipt(
                        &artifacts_root,
                        &planned.blob,
                        &receipt_name(&journal.operation_id, &planned.path),
                        false,
                    )?
                {
                    continue;
                }
                match read_verified_manifest_blob(&artifacts_root, file) {
                    Ok(_) => {
                        if file.payload_loss.is_some()
                            && file.payload_loss == planned.expected_payload_loss
                        {
                            file.payload_loss = None;
                            manifest_needs_fix = true;
                        }
                        actually_restored.push(file.path.clone());
                    }
                    Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::Missing)) => {
                        // Definite absence: the crash occurred before this blob was published.
                    }
                    Err(ManifestBlobReadFailure::Payload(fault)) => {
                        return Err(OrbitError::Store(format!(
                            "pending repair journal recovery failed verifying restored blob \
                             '{task_id}:{}' ({fault:?}); journal preserved for retry",
                            file.path
                        )));
                    }
                    Err(ManifestBlobReadFailure::Error(error)) => {
                        return Err(error.into());
                    }
                }
            }
            for planned in &journal.acknowledged_entries {
                let Some(file) = manifest.files.iter().find(|file| {
                    file.path == planned.path
                        && file.blob == planned.blob
                        && file.sha256 == planned.sha256
                        && file.size_bytes == planned.size_bytes
                }) else {
                    continue;
                };
                let stamped_by_this_repair = file.payload_loss.as_ref().is_some_and(|loss| {
                    loss.acknowledged_at == journal.at
                        && loss.acknowledged_by == journal.by
                        && loss.reason == journal.reason.as_deref().unwrap_or_default()
                });
                if stamped_by_this_repair {
                    actually_acknowledged.push(file.path.clone());
                }
            }
            if manifest_needs_fix {
                let mut manifest_write = self.bundle_store.begin_manifest_write(task_id)?;
                manifest_write.publish_manifest(&manifest)?;
                manifest_write.finish()?;
            }
        }

        if !actually_restored.is_empty() || !actually_acknowledged.is_empty() {
            let note = if actually_restored.len() == journal.restored_entries.len()
                && actually_acknowledged.len() == journal.acknowledged_entries.len()
            {
                journal.note.clone()
            } else {
                build_repair_event_note(
                    &actually_restored,
                    &actually_acknowledged,
                    journal.reason.as_deref(),
                )
            };
            self.append_repair_history_event(
                task_id,
                &mut bundle,
                RepairHistoryEvent {
                    operation_id: &journal.operation_id,
                    at: journal.at,
                    actor: &journal.by,
                    note,
                    write_provenance: journal.write_provenance.as_ref(),
                },
            )?;
        }

        cleanup_repair_receipts(&artifacts_root, &journal)?;
        remove_pending_repair_journal(&bundle_dir)?;
        Ok(true)
    }

    pub(super) fn append_repair_history_event(
        &self,
        task_id: &str,
        bundle: &mut TaskBundleV2,
        event: RepairHistoryEvent<'_>,
    ) -> Result<(), OrbitError> {
        let event_id = next_event_id(&bundle.events);
        let mut pending = self
            .bundle_store
            .begin_pending_write(task_id, StatusWrite::Kept)?;
        let mut pending_events = vec![TaskEventRowV2 {
            actor: None,
            schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
            event_id,
            at: event.at,
            by: event.actor.to_string(),
            event_type: "artifact_blobs_repaired".to_string(),
            note: Some(event.note),
            from_status: None,
            to_status: None,
            operation_id: Some(event.operation_id.to_string()),
            decision: None,
            surface: None,
            caller: None,
        }];
        stamp_pending_events(
            &mut bundle.events,
            &mut pending_events,
            event.write_provenance,
        );
        self.bundle_store.append_events(task_id, &pending_events)?;
        // Never regress envelope `updated_at` backward when settling a prior
        // repair after a newer event has already advanced the envelope timestamp.
        if event.at > bundle.envelope.updated_at {
            bundle.envelope.updated_at = event.at;
        }
        self.bundle_store
            .publish_pending_envelope(&mut pending, task_id, &bundle.envelope)?;
        pending.finish()?;
        drop(pending);
        self.publish_task_index(&bundle.envelope, "artifact blob repair")?;
        Ok(())
    }
}

pub(super) fn build_repair_event_note(
    restored_paths: &[String],
    acknowledged_paths: &[String],
    reason: Option<&str>,
) -> String {
    let mut clauses = Vec::new();
    if !restored_paths.is_empty() {
        clauses.push(format!(
            "restored {} blob(s): {}",
            restored_paths.len(),
            restored_paths.join(", ")
        ));
    }
    if !acknowledged_paths.is_empty() {
        clauses.push(format!(
            "acknowledged {} unrecoverable lost blob(s) (reason: {}): {}",
            acknowledged_paths.len(),
            reason.unwrap_or_default(),
            acknowledged_paths.join(", ")
        ));
    }
    clauses.join("; ")
}

pub(in crate::task) fn has_pending_repair_journal(bundle_dir: &Path) -> Result<bool, OrbitError> {
    journal_io::has_contained_bundle_artifact_file(bundle_dir, PENDING_ARTIFACT_REPAIR_FILE_NAME)
        .map_err(Into::into)
}

pub(super) fn write_pending_repair_journal(
    bundle_dir: &Path,
    journal: &PendingArtifactBlobRepair,
) -> Result<(), OrbitError> {
    let yaml = serde_yaml::to_string(journal).map_err(|err| OrbitError::Store(err.to_string()))?;
    journal_io::write_contained_bundle_artifact_file_no_replace(
        bundle_dir,
        PENDING_ARTIFACT_REPAIR_FILE_NAME,
        yaml.as_bytes(),
    )
    .map_err(Into::into)
}

pub(super) fn remove_pending_repair_journal(bundle_dir: &Path) -> Result<(), OrbitError> {
    journal_io::remove_contained_bundle_artifact_file(bundle_dir, PENDING_ARTIFACT_REPAIR_FILE_NAME)
        .map_err(Into::into)
}

/// Name the private staging link from the operation and original artifact path.
pub(super) fn receipt_name(operation_id: &str, path: &str) -> String {
    let identity = format!("{}:{}:{}", operation_id.len(), operation_id, path);
    format!(".repair-{}", sha256_hex(identity.as_bytes()))
}

pub(super) fn cleanup_repair_receipts(
    root: &Path,
    journal: &PendingArtifactBlobRepair,
) -> Result<(), OrbitError> {
    if journal.publication_receipts {
        for entry in &journal.restored_entries {
            restored_blob_receipt(
                root,
                &entry.blob,
                &receipt_name(&journal.operation_id, &entry.path),
                true,
            )?;
        }
    }
    Ok(())
}
