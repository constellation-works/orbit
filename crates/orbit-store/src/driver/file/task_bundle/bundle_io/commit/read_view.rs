//! Read-side views of a task bundle while a `.pending-write.yaml` record is
//! present.

use orbit_common::OrbitError;
use orbit_types::task::{
    TASK_ACCEPTANCE_FILE_NAME, TASK_COMMENTS_FILE_NAME, TASK_DESCRIPTION_FILE_NAME,
    TASK_EVENTS_FILE_NAME, TASK_EXECUTION_SUMMARY_FILE_NAME, TASK_PLAN_FILE_NAME, TaskEventRowV2,
};
use std::path::Path;

use super::record::{
    CommitFile, PendingPhase, read_pending, validate_log_bound, validate_log_bounds,
};
use super::recovery::{EnvelopeSettlement, PendingWriteInspection, inspect_pending_write};
use crate::driver::file::task_bundle::bundle_io::{
    TaskBundleV2, jsonl, read_required_bytes, scan_jsonl_records,
};

fn pending_write_recovery_error(bundle_dir: &Path, commit_file: CommitFile) -> OrbitError {
    let changed = match commit_file {
        CommitFile::Envelope => "envelope",
        CommitFile::ArtifactManifest => "artifact manifest",
    };
    OrbitError::Store(format!(
        "pending-write recovery required for {} before reading the changed {changed}",
        bundle_dir.display()
    ))
}

/// Check whether `bundle_dir`'s `.pending-write.yaml` leaves `task.yaml`
/// readable or requires recovery before exposing the changed envelope.
pub(crate) fn check_envelope_pending_write(
    bundle_dir: &Path,
) -> Result<EnvelopeSettlement, OrbitError> {
    match inspect_pending_write(bundle_dir)? {
        PendingWriteInspection::None
        | PendingWriteInspection::PreImage(_)
        | PendingWriteInspection::CommittedInPlace
        // An artifact write leaves `task.yaml` as it was.
        | PendingWriteInspection::Unsettled(CommitFile::ArtifactManifest) => {
            Ok(EnvelopeSettlement::Settled)
        }
        PendingWriteInspection::Unsettled(CommitFile::Envelope) => {
            Ok(EnvelopeSettlement::RecoveryRequired(
                pending_write_recovery_error(bundle_dir, CommitFile::Envelope),
            ))
        }
    }
}

/// Refuse to show `bundle_dir`'s artifact manifest while an artifact write's
/// publication of it is not settled. Any other pending write leaves the
/// manifest as it was.
pub(crate) fn check_manifest_pending_write(bundle_dir: &Path) -> Result<(), OrbitError> {
    match inspect_pending_write(bundle_dir)? {
        PendingWriteInspection::Unsettled(CommitFile::ArtifactManifest) => Err(
            pending_write_recovery_error(bundle_dir, CommitFile::ArtifactManifest),
        ),
        PendingWriteInspection::None
        | PendingWriteInspection::PreImage(_)
        | PendingWriteInspection::CommittedInPlace
        | PendingWriteInspection::Unsettled(CommitFile::Envelope) => Ok(()),
    }
}

/// Committed `events.jsonl` prefix length whenever a pending record exists
/// that has not durably committed in place. The prefix remains safe even
/// after envelope publication or a failed sync.
pub(crate) fn pending_committed_events_len(bundle_dir: &Path) -> Result<Option<u64>, OrbitError> {
    Ok(read_pending(bundle_dir)?
        .filter(|pending| pending.is_legacy() || pending.phase != PendingPhase::Committed)
        .map(|pending| pending.events_len))
}

/// Read and validate the committed `events.jsonl` prefix recorded by an active
/// pending write.
pub(crate) fn read_pending_events_prefix(
    bundle_dir: &Path,
    events_len: u64,
) -> Result<Vec<TaskEventRowV2>, OrbitError> {
    let path = bundle_dir.join(TASK_EVENTS_FILE_NAME);
    let raw = read_required_bytes(&path)?;
    let len = usize::try_from(events_len).map_err(|_| {
        OrbitError::Store(format!(
            "events prefix length overflow at {}",
            path.display()
        ))
    })?;
    if raw.len() < len {
        return Err(OrbitError::Store(format!(
            "truncated task events log at {}: expected at least {} bytes, found {}",
            path.display(),
            len,
            raw.len()
        )));
    }
    jsonl::parse_task_events(&path, &raw[..len])
}

/// In-memory abort view of an incomplete pending write so listing does not
/// fail-fast. Persistence is [`super::recover_pending_write`].
pub(crate) fn apply_pending_read_view(
    bundle_dir: &Path,
    bundle: &mut TaskBundleV2,
) -> Result<(), OrbitError> {
    apply_pending_read_view_for(bundle_dir, bundle, true)
}

/// In-memory abort view for task-field-only reads: ignores unsettled
/// artifact-manifest publications (which leave the envelope, markdown bodies
/// and `events.jsonl` untouched) and never reads or validates `comments.jsonl`.
pub(crate) fn apply_pending_task_fields_view(
    bundle_dir: &Path,
    bundle: &mut TaskBundleV2,
) -> Result<(), OrbitError> {
    apply_pending_read_view_for(bundle_dir, bundle, false)
}

fn apply_pending_read_view_for(
    bundle_dir: &Path,
    bundle: &mut TaskBundleV2,
    include_sidecars: bool,
) -> Result<(), OrbitError> {
    let pending = match inspect_pending_write(bundle_dir)? {
        PendingWriteInspection::None | PendingWriteInspection::CommittedInPlace => return Ok(()),
        PendingWriteInspection::Unsettled(CommitFile::ArtifactManifest) if !include_sidecars => {
            return Ok(());
        }
        PendingWriteInspection::PreImage(pending) => pending,
        PendingWriteInspection::Unsettled(commit_file) => {
            return Err(pending_write_recovery_error(bundle_dir, commit_file));
        }
    };
    if include_sidecars {
        validate_log_bounds(bundle_dir, &pending)?;
    } else {
        validate_log_bound(
            &bundle_dir.join(TASK_EVENTS_FILE_NAME),
            pending.events_len,
            "pending-write record",
        )?;
    }
    bundle.events = read_jsonl_prefix(&bundle_dir.join(TASK_EVENTS_FILE_NAME), pending.events_len)?;
    if include_sidecars {
        bundle.comments = read_jsonl_prefix(
            &bundle_dir.join(TASK_COMMENTS_FILE_NAME),
            pending.comments_len,
        )?;
    }
    if let Some(value) = pending.documents.get(TASK_DESCRIPTION_FILE_NAME) {
        bundle.description = value.clone();
    }
    if let Some(value) = pending.documents.get(TASK_ACCEPTANCE_FILE_NAME) {
        bundle.acceptance = value.clone();
    }
    if let Some(value) = pending.documents.get(TASK_PLAN_FILE_NAME) {
        bundle.plan = value.clone();
    }
    if let Some(value) = pending.documents.get(TASK_EXECUTION_SUMMARY_FILE_NAME) {
        bundle.execution_summary = value.clone();
    }
    Ok(())
}

fn read_jsonl_prefix<T: serde::de::DeserializeOwned>(
    path: &Path,
    len: u64,
) -> Result<Vec<T>, OrbitError> {
    let raw = read_required_bytes(path)?;
    let end = (len as usize).min(raw.len());
    scan_jsonl_records(path, &raw[..end])
}
