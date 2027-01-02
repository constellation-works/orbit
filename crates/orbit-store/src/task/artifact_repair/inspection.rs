//! Read-only manifest inspection and repair preview reporting.

use orbit_common::{ArtifactPayloadFault, NotFoundKind, OrbitError};
use orbit_types::task::{ArtifactManifestFileV2, ArtifactManifestV2, ArtifactPayloadLoss};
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

/// Action decided for one inspected entry before mapping to a preview or
/// applied report action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EntryRepairPlan {
    Restore,
    AcknowledgeLoss,
    AlreadyAcknowledged,
    Unrecoverable,
    Refuse,
}

impl EntryRepairPlan {
    pub(super) fn into_action(
        self,
        dry_run: bool,
        has_source_mismatches: bool,
    ) -> ArtifactBlobRepairAction {
        match self {
            Self::Restore if dry_run && has_source_mismatches => ArtifactBlobRepairAction::Refused,
            Self::Restore if dry_run => ArtifactBlobRepairAction::WouldRestore,
            Self::Restore => ArtifactBlobRepairAction::Restored,
            Self::AcknowledgeLoss if dry_run && has_source_mismatches => {
                ArtifactBlobRepairAction::Refused
            }
            Self::AcknowledgeLoss if dry_run => ArtifactBlobRepairAction::WouldAcknowledgeLoss,
            Self::AcknowledgeLoss => ArtifactBlobRepairAction::AcknowledgedLoss,
            Self::AlreadyAcknowledged => ArtifactBlobRepairAction::AlreadyAcknowledged,
            Self::Unrecoverable => ArtifactBlobRepairAction::Unrecoverable,
            Self::Refuse => ArtifactBlobRepairAction::Refused,
        }
    }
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

pub(super) fn plan_entry_action(
    condition: ArtifactBlobCondition,
    local_match: bool,
    acknowledge_loss: bool,
) -> EntryRepairPlan {
    match condition {
        ArtifactBlobCondition::Missing => {
            if local_match {
                EntryRepairPlan::Restore
            } else if acknowledge_loss {
                EntryRepairPlan::AcknowledgeLoss
            } else {
                EntryRepairPlan::Unrecoverable
            }
        }
        ArtifactBlobCondition::AcknowledgedLoss => {
            if local_match {
                EntryRepairPlan::Restore
            } else {
                EntryRepairPlan::AlreadyAcknowledged
            }
        }
        ArtifactBlobCondition::SizeMismatch
        | ArtifactBlobCondition::DigestMismatch
        | ArtifactBlobCondition::ContainmentViolation => EntryRepairPlan::Refuse,
    }
}

pub(super) fn build_repair_entry(
    task_id: &str,
    file: &ArtifactManifestFileV2,
    condition: ArtifactBlobCondition,
    matched_source: Option<&str>,
    action: ArtifactBlobRepairAction,
    payload_loss: Option<ArtifactPayloadLoss>,
    detail: Option<String>,
) -> ArtifactBlobRepairEntry {
    ArtifactBlobRepairEntry {
        task_id: task_id.to_string(),
        artifact_path: file.path.clone(),
        blob: file.blob.clone(),
        expected_sha256: file.sha256.clone(),
        expected_size_bytes: file.size_bytes,
        condition,
        local_match: matched_source.is_some(),
        matched_source: matched_source.map(ToOwned::to_owned),
        action,
        payload_loss,
        detail,
    }
}

pub(super) fn build_repair_report(
    dry_run: bool,
    scanned_tasks: usize,
    scanned_entries: usize,
    source_mismatches: Vec<String>,
    entries: Vec<ArtifactBlobRepairEntry>,
) -> ArtifactBlobRepairReport {
    let mut affected_tasks = BTreeSet::new();
    let mut missing_entries = 0usize;
    let mut acknowledged_loss_entries = 0usize;
    let mut verified_local_matches = 0usize;
    let mut restored_entries = 0usize;
    let mut newly_acknowledged_entries = 0usize;
    let mut corrupted_or_refused_entries = 0usize;

    for entry in &entries {
        affected_tasks.insert(entry.task_id.as_str());
        match entry.condition {
            ArtifactBlobCondition::Missing => missing_entries += 1,
            ArtifactBlobCondition::AcknowledgedLoss => acknowledged_loss_entries += 1,
            ArtifactBlobCondition::SizeMismatch
            | ArtifactBlobCondition::DigestMismatch
            | ArtifactBlobCondition::ContainmentViolation => {}
        }
        if entry.local_match {
            verified_local_matches += 1;
        }
        match entry.action {
            ArtifactBlobRepairAction::Restored => restored_entries += 1,
            ArtifactBlobRepairAction::AcknowledgedLoss => newly_acknowledged_entries += 1,
            ArtifactBlobRepairAction::Refused => corrupted_or_refused_entries += 1,
            ArtifactBlobRepairAction::WouldRestore
            | ArtifactBlobRepairAction::WouldAcknowledgeLoss
            | ArtifactBlobRepairAction::Unrecoverable
            | ArtifactBlobRepairAction::AlreadyAcknowledged => {}
        }
    }

    ArtifactBlobRepairReport {
        dry_run,
        scanned_tasks,
        scanned_entries,
        affected_tasks: affected_tasks.len(),
        missing_entries,
        acknowledged_loss_entries,
        verified_local_matches,
        restored_entries,
        newly_acknowledged_entries,
        corrupted_or_refused_entries,
        source_mismatches,
        entries,
    }
}

pub(super) fn build_dry_run_report(
    scanned_tasks: usize,
    scanned_entries: usize,
    findings_by_task: &BTreeMap<String, Vec<PlannedTaskEntry>>,
    source_scan: SourceScanResult,
    acknowledge_loss: bool,
) -> ArtifactBlobRepairReport {
    let has_source_mismatches = !source_scan.mismatches.is_empty();
    let mut entries = Vec::new();

    for (task_id, planned) in findings_by_task {
        for entry in planned {
            let key = (entry.file.size_bytes, entry.file.sha256.clone());
            let matched = if is_corrupt_or_containment(entry.condition) {
                None
            } else {
                source_scan.matched.get(&key)
            };
            let plan = plan_entry_action(entry.condition, matched.is_some(), acknowledge_loss);
            entries.push(build_repair_entry(
                task_id,
                &entry.file,
                entry.condition,
                matched.map(|source| source.display_path.as_str()),
                plan.into_action(true, has_source_mismatches),
                entry.file.payload_loss.clone(),
                entry.detail.clone(),
            ));
        }
    }

    build_repair_report(
        true,
        scanned_tasks,
        scanned_entries,
        source_scan.mismatches,
        entries,
    )
}
