//! Contracts for inspecting and repairing missing task artifact payload blobs.

use orbit_types::task::{ArtifactPayloadLoss, TaskWriteProvenance};
use serde::Serialize;
use std::path::PathBuf;

/// Request to inspect or repair missing task artifact payload blobs in one workspace.
#[derive(Debug, Clone)]
pub struct ArtifactBlobRepairRequest {
    /// Specific task IDs to inspect or repair; empty scans all registered
    /// bundles in the workspace.
    pub task_ids: Vec<String>,
    /// Local files or directories to search for verified byte-identical recovery blobs.
    pub source_paths: Vec<PathBuf>,
    /// Explicitly mark unrecoverable missing blobs as operator-acknowledged lost in the manifest.
    pub acknowledge_loss: bool,
    /// Redacted non-empty reason recorded when acknowledging unrecoverable loss.
    pub reason: Option<String>,
    /// Operator actor label recorded in manifest loss provenance and task history events.
    pub actor: String,
    /// Optional authenticated write provenance for recorded history events.
    pub write_provenance: Option<TaskWriteProvenance>,
    /// Apply mutations when true; dry-run read-only preview when false.
    pub confirm: bool,
}

/// Observed state of a missing or damaged artifact manifest entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactBlobCondition {
    /// Unacknowledged missing blob on disk.
    Missing,
    /// Previously marked operator-acknowledged lost in the manifest.
    AcknowledgedLoss,
    /// Stored file exists on disk with a mismatched byte size.
    SizeMismatch,
    /// Stored file exists on disk with a mismatched SHA-256 digest.
    DigestMismatch,
    /// Blob path or an ancestor resolves through a symbolic link or outside the artifact root.
    ContainmentViolation,
}

impl ArtifactBlobCondition {
    /// Canonical lowercase token for display and structured payloads.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::AcknowledgedLoss => "acknowledged_loss",
            Self::SizeMismatch => "size_mismatch",
            Self::DigestMismatch => "digest_mismatch",
            Self::ContainmentViolation => "containment_violation",
        }
    }
}

/// Planned (dry-run) or executed (`--confirm`) disposition for one inspected blob entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactBlobRepairAction {
    /// Dry-run: verified byte-identical local source match found; would restore on `--confirm`.
    WouldRestore,
    /// Applied: restored byte-identical blob from verified local source.
    Restored,
    /// Dry-run: unrecoverable missing blob; would mark operator-acknowledged lost on `--confirm`.
    WouldAcknowledgeLoss,
    /// Applied: marked unrecoverable missing blob as operator-acknowledged lost in the manifest.
    AcknowledgedLoss,
    /// Dry-run without `--acknowledge-loss`: missing blob has no verified local source match.
    Unrecoverable,
    /// Already marked operator-acknowledged lost with no matching restore source; left unchanged.
    AlreadyAcknowledged,
    /// A confirmation check prevents repair from modifying this entry.
    Refused,
}

impl ArtifactBlobRepairAction {
    /// Canonical lowercase token for display and structured payloads.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WouldRestore => "would_restore",
            Self::Restored => "restored",
            Self::WouldAcknowledgeLoss => "would_acknowledge_loss",
            Self::AcknowledgedLoss => "acknowledged_loss",
            Self::Unrecoverable => "unrecoverable",
            Self::AlreadyAcknowledged => "already_acknowledged",
            Self::Refused => "refused",
        }
    }
}

/// One missing, acknowledged-lost, or damaged artifact blob entry reported by repair inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArtifactBlobRepairEntry {
    pub task_id: String,
    pub artifact_path: String,
    pub blob: String,
    pub expected_sha256: String,
    pub expected_size_bytes: u64,
    pub condition: ArtifactBlobCondition,
    pub local_match: bool,
    pub matched_source: Option<String>,
    pub action: ArtifactBlobRepairAction,
    pub payload_loss: Option<ArtifactPayloadLoss>,
    pub detail: Option<String>,
}

/// Summary and per-entry findings returned by inspecting or repairing task artifact blobs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArtifactBlobRepairReport {
    pub dry_run: bool,
    pub scanned_tasks: usize,
    pub scanned_entries: usize,
    pub affected_tasks: usize,
    pub missing_entries: usize,
    pub acknowledged_loss_entries: usize,
    pub verified_local_matches: usize,
    pub restored_entries: usize,
    pub newly_acknowledged_entries: usize,
    pub corrupted_or_refused_entries: usize,
    /// Supplied recovery sources that would cause confirmation to refuse the repair.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub source_mismatches: Vec<String>,
    pub entries: Vec<ArtifactBlobRepairEntry>,
}
