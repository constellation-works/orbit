//! Read-only manifest inspection and repair preview reporting.

use orbit_common::{ArtifactPayloadFault, NotFoundKind, OrbitError};
use orbit_types::task::{ArtifactManifestFileV2, ArtifactManifestV2};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use super::source::SourceScanResult;
use crate::contract::{
    ArtifactBlobCondition, ArtifactBlobRepairAction, ArtifactBlobRepairEntry,
    ArtifactBlobRepairReport,
};
use crate::driver::file::task_bundle::artifact_blob::{
    BlobReadError, reject_symlink_artifact_blob_components,
};
use crate::driver::file::task_bundle::{
    ManifestBlobReadFailure, read_artifact_manifest_at, read_verified_manifest_blob,
};

/// Full identity of a discovered entry, revalidated under the task lock before
/// any restore or loss acknowledgment is applied.
pub(super) struct PlannedTaskEntry {
    pub(super) file: ArtifactManifestFileV2,
    pub(super) condition: ArtifactBlobCondition,
    pub(super) detail: Option<String>,
}

pub(super) fn read_artifact_manifest_for_inspection(
    bundle_dir: &Path,
) -> Result<Option<ArtifactManifestV2>, OrbitError> {
    match fs::symlink_metadata(bundle_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(OrbitError::InvalidInput(format!(
                "task bundle directory '{}' must not be a symbolic link",
                bundle_dir.display()
            )));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(OrbitError::Io(err.to_string())),
    }
    match read_artifact_manifest_at(bundle_dir) {
        Ok(manifest) => Ok(manifest),
        Err(OrbitError::NotFound {
            kind: NotFoundKind::Task,
            ..
        }) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn inspect_blob_condition(
    artifacts_root: &Path,
    file: &ArtifactManifestFileV2,
) -> Result<Option<(ArtifactBlobCondition, Option<String>)>, OrbitError> {
    if let Err(error) = reject_symlink_artifact_blob_components(artifacts_root, &file.blob) {
        return match error {
            BlobReadError::OutsideRoot(blob) => Ok(Some((
                ArtifactBlobCondition::ContainmentViolation,
                Some(format!(
                    "artifact blob '{blob}' resolves outside or through a symbolic link in the \
                     task artifact directory"
                )),
            ))),
            other => Err(other.into()),
        };
    }
    match read_verified_manifest_blob(artifacts_root, file) {
        Ok(_) => Ok(None),
        Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::Missing)) => {
            if file.payload_loss.is_some() {
                Ok(Some((ArtifactBlobCondition::AcknowledgedLoss, None)))
            } else {
                Ok(Some((ArtifactBlobCondition::Missing, None)))
            }
        }
        Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::SizeMismatch)) => Ok(Some((
            ArtifactBlobCondition::SizeMismatch,
            Some(format!(
                "stored blob '{}' size does not match expected {} bytes",
                file.blob, file.size_bytes
            )),
        ))),
        Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::DigestMismatch)) => Ok(Some((
            ArtifactBlobCondition::DigestMismatch,
            Some(format!(
                "stored blob '{}' SHA-256 does not match expected {}",
                file.blob, file.sha256
            )),
        ))),
        Err(ManifestBlobReadFailure::Error(BlobReadError::OutsideRoot(blob))) => Ok(Some((
            ArtifactBlobCondition::ContainmentViolation,
            Some(format!(
                "artifact blob '{blob}' resolves outside or through a symbolic link in the task \
                 artifact directory"
            )),
        ))),
        Err(ManifestBlobReadFailure::Error(other)) => Err(other.into()),
    }
}

pub(super) fn is_corrupt_or_containment(condition: ArtifactBlobCondition) -> bool {
    matches!(
        condition,
        ArtifactBlobCondition::SizeMismatch
            | ArtifactBlobCondition::DigestMismatch
            | ArtifactBlobCondition::ContainmentViolation
    )
}

pub(super) fn build_dry_run_report(
    scanned_tasks: usize,
    scanned_entries: usize,
    findings_by_task: &BTreeMap<String, Vec<PlannedTaskEntry>>,
    source_scan: SourceScanResult,
    acknowledge_loss: bool,
) -> ArtifactBlobRepairReport {
    let mut entries = Vec::new();
    let mut missing_entries = 0usize;
    let mut acknowledged_loss_entries = 0usize;
    let mut verified_local_matches = 0usize;
    let mut corrupted_or_refused_entries = 0usize;
    let mut affected_tasks = BTreeSet::new();

    for (task_id, planned) in findings_by_task {
        for entry in planned {
            affected_tasks.insert(task_id.clone());
            let key = (entry.file.size_bytes, entry.file.sha256.clone());
            let matched = if matches!(
                entry.condition,
                ArtifactBlobCondition::Missing | ArtifactBlobCondition::AcknowledgedLoss
            ) {
                source_scan.matched.get(&key)
            } else {
                None
            };
            let local_match = matched.is_some();
            if local_match {
                verified_local_matches += 1;
            }
            let action = match entry.condition {
                ArtifactBlobCondition::Missing => {
                    missing_entries += 1;
                    if local_match {
                        ArtifactBlobRepairAction::WouldRestore
                    } else if acknowledge_loss {
                        ArtifactBlobRepairAction::WouldAcknowledgeLoss
                    } else {
                        ArtifactBlobRepairAction::Unrecoverable
                    }
                }
                ArtifactBlobCondition::AcknowledgedLoss => {
                    acknowledged_loss_entries += 1;
                    if local_match {
                        ArtifactBlobRepairAction::WouldRestore
                    } else {
                        ArtifactBlobRepairAction::AlreadyAcknowledged
                    }
                }
                ArtifactBlobCondition::SizeMismatch
                | ArtifactBlobCondition::DigestMismatch
                | ArtifactBlobCondition::ContainmentViolation => ArtifactBlobRepairAction::Refused,
            };
            let action = match action {
                ArtifactBlobRepairAction::WouldRestore
                | ArtifactBlobRepairAction::WouldAcknowledgeLoss
                    if !source_scan.mismatches.is_empty() =>
                {
                    ArtifactBlobRepairAction::Refused
                }
                action => action,
            };
            if action == ArtifactBlobRepairAction::Refused {
                corrupted_or_refused_entries += 1;
            }
            entries.push(ArtifactBlobRepairEntry {
                task_id: task_id.clone(),
                artifact_path: entry.file.path.clone(),
                blob: entry.file.blob.clone(),
                expected_sha256: entry.file.sha256.clone(),
                expected_size_bytes: entry.file.size_bytes,
                condition: entry.condition,
                local_match,
                matched_source: matched.map(|source| source.display_path.clone()),
                action,
                payload_loss: entry.file.payload_loss.clone(),
                detail: entry.detail.clone(),
            });
        }
    }

    ArtifactBlobRepairReport {
        dry_run: true,
        scanned_tasks,
        scanned_entries,
        affected_tasks: affected_tasks.len(),
        missing_entries,
        acknowledged_loss_entries,
        verified_local_matches,
        restored_entries: 0,
        newly_acknowledged_entries: 0,
        corrupted_or_refused_entries,
        source_mismatches: source_scan.mismatches,
        entries,
    }
}
