//! Bundle and envelope reads with migration and consistency validation.

use orbit_common::migration::Plan;
use orbit_common::{NotFoundKind, OrbitError, StorageLayer};
use orbit_types::task::{
    ArtifactManifestV2, TASK_ACCEPTANCE_FILE_NAME, TASK_COMMENTS_FILE_NAME,
    TASK_DESCRIPTION_FILE_NAME, TASK_ENVELOPE_FILE_NAME, TASK_EVENTS_FILE_NAME,
    TASK_EXECUTION_SUMMARY_FILE_NAME, TASK_PLAN_FILE_NAME, TaskCommentRowV2, TaskEnvelopeV2,
    TaskEventRowV2,
};
use serde::de::DeserializeOwned;
use std::path::Path;

use crate::driver::file::task_bundle::artifact_blob::BlobReadError;
use crate::driver::file::task_bundle::bundle_io::artifacts::ArtifactPayloadCheck;
use crate::driver::file::task_bundle::bundle_io::artifacts::read_artifact_manifest;
use crate::driver::file::task_bundle::bundle_io::commit;
use crate::driver::file::task_bundle::bundle_io::jsonl::read_task_comments;
use crate::driver::file::task_bundle::bundle_io::jsonl::read_task_events;
use crate::driver::file::task_bundle::migrations as task_migrations;
use crate::driver::file::task_bundle::types::{TaskBundleV2, TaskSearchDocs};
use crate::driver::file::yaml::parse_yaml_with;

/// Canonical full-bundle read: parse every sidecar and hash every artifact blob.
pub(crate) fn read_bundle_at(bundle_dir: &Path) -> Result<TaskBundleV2, OrbitError> {
    read_bundle_at_with(bundle_dir, true, None)
}

/// Canonical full-bundle read for a task owned by another registered workspace:
/// names `owning_workspace` (`(partition_id, cli_selector)`) in missing-blob
/// recovery guidance.
pub(crate) fn read_bundle_for_owner_at(
    bundle_dir: &Path,
    owning_workspace: (&str, &str),
) -> Result<TaskBundleV2, OrbitError> {
    read_bundle_at_with(bundle_dir, true, Some(owning_workspace))
}

/// Assemble a task bundle without opening artifact payload bytes.
///
/// This is the listing/search materialization primitive. It still reads the
/// envelope, markdown bodies, events, comments, and `artifacts/manifest.yaml`,
/// applies the pending-write view, and checks event-log/envelope status
/// consistency. Callers that need a consistent snapshot must take the same
/// canonical bundle lock used by [`read_bundle_at`].
///
/// Deferred checks, performed by [`read_bundle_at`] and by import, reindex,
/// publication restore, and bulk artifact retrieval: containment, existence,
/// size, and sha256 of every `artifacts/files/**` blob named by the manifest.
/// Local single-artifact reads instead parse the manifest and verify only the
/// requested blob.
pub(crate) fn read_bundle_lightweight_at(bundle_dir: &Path) -> Result<TaskBundleV2, OrbitError> {
    read_bundle_at_with(bundle_dir, false, None)
}

/// Read only a bundle's artifact manifest: the envelope's presence (the
/// missing-task check every bundle read makes) and `artifacts/manifest.yaml`,
/// without parsing the envelope, bodies, events or comments the full reads
/// assemble. Like them, it refuses a manifest an unsettled artifact write
/// published, so this is the same manifest a lightweight read returns;
/// callers that need a consistent snapshot must take the same canonical
/// bundle lock used by [`read_bundle_at`].
pub(crate) fn read_artifact_manifest_at(
    bundle_dir: &Path,
) -> Result<Option<ArtifactManifestV2>, OrbitError> {
    let expected_task_id = task_id_from_bundle_dir(bundle_dir)?;
    let manifest = (|| {
        if !bundle_dir.join(TASK_ENVELOPE_FILE_NAME).is_file() {
            return Err(OrbitError::not_found(
                NotFoundKind::Task,
                expected_task_id.clone(),
            ));
        }
        commit::check_manifest_pending_write(bundle_dir)?;
        read_artifact_manifest(bundle_dir, ArtifactPayloadCheck::Defer).map_err(Into::into)
    })();
    manifest.map_err(|error| corrupt_unless_missing_or_io(bundle_dir, expected_task_id, error))
}

/// Read only the documents task search matches on: the four text documents,
/// the comments and the manifest paths. The envelope (the caller has it), the
/// event log, and the checks that need them are skipped, so this is a pruning
/// read: it says whether a task can match, and the caller re-reads the whole
/// bundle with [`read_bundle_lightweight_at`] before returning a match.
///
/// `None` when an incomplete write is recorded for the bundle, whose visible
/// documents only the full read reconstructs. Callers hold the bundle's shared
/// lock, as for any multi-file read.
pub(crate) fn read_search_docs_at(bundle_dir: &Path) -> Result<Option<TaskSearchDocs>, OrbitError> {
    if commit::has_pending_write(bundle_dir) {
        return Ok(None);
    }
    let description = read_required_text(&bundle_dir.join(TASK_DESCRIPTION_FILE_NAME))?;
    let acceptance = read_required_text(&bundle_dir.join(TASK_ACCEPTANCE_FILE_NAME))?;
    let plan = read_required_text(&bundle_dir.join(TASK_PLAN_FILE_NAME))?;
    let execution_summary = read_required_text(&bundle_dir.join(TASK_EXECUTION_SUMMARY_FILE_NAME))?;
    let comments = read_task_comments(&bundle_dir.join(TASK_COMMENTS_FILE_NAME))?;
    let expected_task_id = task_id_from_bundle_dir(bundle_dir)?;
    let artifact_manifest = read_artifact_manifest(bundle_dir, ArtifactPayloadCheck::Defer)
        .map_err(OrbitError::from)
        .map_err(|error| corrupt_unless_missing_or_io(bundle_dir, expected_task_id, error))?;
    Ok(Some(TaskSearchDocs {
        description,
        acceptance,
        plan,
        execution_summary,
        comments,
        artifact_manifest,
    }))
}

fn read_bundle_at_with(
    bundle_dir: &Path,
    verify_payloads: bool,
    owning_workspace: Option<(&str, &str)>,
) -> Result<TaskBundleV2, OrbitError> {
    let expected_task_id = task_id_from_bundle_dir(bundle_dir)?;
    let payloads = if verify_payloads {
        ArtifactPayloadCheck::Verify {
            task_id: &expected_task_id,
            owning_workspace,
        }
    } else {
        ArtifactPayloadCheck::Defer
    };
    read_bundle_for_id(bundle_dir, &expected_task_id, payloads).map_err(|error| match error {
        manifest @ BlobReadError::ManifestOutsideRoot(_) => {
            corrupt_unless_missing_or_io(bundle_dir, expected_task_id, manifest.into())
        }
        BlobReadError::OutsideRoot(_) => error.into(),
        BlobReadError::Payload { fault, message } => OrbitError::TaskBundleCorrupt {
            task_id: expected_task_id,
            path: bundle_dir.to_string_lossy().into_owned(),
            reason: OrbitError::Store(message).to_string(),
            payload_fault: Some(fault),
        },
        BlobReadError::Other(error) => {
            corrupt_unless_missing_or_io(bundle_dir, expected_task_id, error)
        }
    })
}

/// Read only a bundle's event log, for a history read.
///
/// One file instead of the bundle's nine and no artifact payloads: the
/// envelope is checked for presence, not parsed, so the event-log/envelope
/// status check the full read makes is left to it. `None` when an incomplete
/// write is recorded for the bundle, whose visible rows only the full read
/// reconstructs. Callers hold the bundle's shared lock, as for any read a
/// writer could interleave with.
pub(crate) fn read_events_at(bundle_dir: &Path) -> Result<Option<Vec<TaskEventRowV2>>, OrbitError> {
    read_sidecar_at(bundle_dir, TASK_EVENTS_FILE_NAME, read_task_events)
}

/// Read a bundle's committed event log without taking its bundle lock.
///
/// Unlike [`read_events_at`], which returns `None` when a pending write is
/// recorded so settled sidecar readers recover first, this reads the committed
/// prefix recorded by `.pending-write.yaml`, including after envelope publication,
/// or the full log when no pending write applies. Missing
/// envelopes, unreadable logs, and corrupt pending records still fail.
pub(crate) fn read_committed_events_at(
    bundle_dir: &Path,
) -> Result<Vec<TaskEventRowV2>, OrbitError> {
    let expected_task_id = task_id_from_bundle_dir(bundle_dir)?;
    let events = || {
        if !bundle_dir.join(TASK_ENVELOPE_FILE_NAME).is_file() {
            return Err(OrbitError::not_found(
                NotFoundKind::Task,
                expected_task_id.clone(),
            ));
        }
        if let Some(events_len) = commit::pending_committed_events_len(bundle_dir)? {
            return commit::read_pending_events_prefix(bundle_dir, events_len);
        }
        let events = read_task_events(&bundle_dir.join(TASK_EVENTS_FILE_NAME))?;
        if let Some(events_len) = commit::pending_committed_events_len(bundle_dir)? {
            return commit::read_pending_events_prefix(bundle_dir, events_len);
        }
        Ok(events)
    };
    events().map_err(|error| corrupt_unless_missing_or_io(bundle_dir, expected_task_id, error))
}

/// [`read_events_at`] for the comment log.
pub(crate) fn read_comments_at(
    bundle_dir: &Path,
) -> Result<Option<Vec<TaskCommentRowV2>>, OrbitError> {
    read_sidecar_at(bundle_dir, TASK_COMMENTS_FILE_NAME, read_task_comments)
}

fn read_sidecar_at<T>(
    bundle_dir: &Path,
    file_name: &str,
    read: fn(&Path) -> Result<Vec<T>, OrbitError>,
) -> Result<Option<Vec<T>>, OrbitError> {
    let expected_task_id = task_id_from_bundle_dir(bundle_dir)?;
    let rows = || {
        if !bundle_dir.join(TASK_ENVELOPE_FILE_NAME).is_file() {
            return Err(OrbitError::not_found(
                NotFoundKind::Task,
                expected_task_id.clone(),
            ));
        }
        if commit::has_pending_write(bundle_dir) {
            return Ok(None);
        }
        read(&bundle_dir.join(file_name)).map(Some)
    };
    rows().map_err(|error| corrupt_unless_missing_or_io(bundle_dir, expected_task_id, error))
}

/// A read failure as the bundle's damage, unless it says the task is missing
/// or the filesystem failed.
fn corrupt_unless_missing_or_io(
    bundle_dir: &Path,
    task_id: String,
    error: OrbitError,
) -> OrbitError {
    match error {
        OrbitError::NotFound {
            kind: NotFoundKind::Task,
            ..
        }
        | OrbitError::TaskBundleCorrupt { .. } => error,
        error if error.storage_layer() == Some(StorageLayer::Io) => error,
        other => OrbitError::TaskBundleCorrupt {
            task_id,
            path: bundle_dir.to_string_lossy().into_owned(),
            reason: other.to_string(),
            payload_fault: None,
        },
    }
}

/// Read only a bundle's envelope.
///
/// The envelope carries every field the generated task index projects, so
/// index validation reads this instead of assembling the whole bundle — one
/// small YAML file per task rather than the bundle's seven.
pub(crate) fn read_envelope_at(bundle_dir: &Path) -> Result<TaskEnvelopeV2, OrbitError> {
    let expected_task_id = task_id_from_bundle_dir(bundle_dir)?;
    read_envelope_for_id(bundle_dir, &expected_task_id)
        .map_err(|error| corrupt_unless_missing_or_io(bundle_dir, expected_task_id, error))
}

fn read_envelope_for_id(
    bundle_dir: &Path,
    expected_task_id: &str,
) -> Result<TaskEnvelopeV2, OrbitError> {
    // One span per `task.yaml` parse, whichever read asked for it: what a
    // selection's cost is counted in.
    let _span = orbit_common::tracing::trace_span!(
        target: "orbit.store.task_bundle",
        "task_envelope_read",
        task_id = expected_task_id,
    )
    .entered();
    let envelope_path = bundle_dir.join(TASK_ENVELOPE_FILE_NAME);
    let raw = match super::read_bundle_file_string(&envelope_path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(OrbitError::not_found(
                NotFoundKind::Task,
                expected_task_id.to_string(),
            ));
        }
        Err(err) if err.kind() == std::io::ErrorKind::InvalidInput => {
            return Err(OrbitError::InvalidInput(err.to_string()));
        }
        Err(err) => return Err(OrbitError::Io(err.to_string())),
    };
    let envelope: TaskEnvelopeV2 =
        migrate_yaml_text(&raw, &envelope_path, task_migrations::envelope_plan())?;
    if envelope.id != expected_task_id {
        return Err(OrbitError::Store(format!(
            "task bundle directory {} represents task id {} but contains task id {}",
            bundle_dir.display(),
            expected_task_id,
            envelope.id
        )));
    }
    Ok(envelope)
}

pub(super) fn read_bundle_for_id(
    bundle_dir: &Path,
    expected_task_id: &str,
    payloads: ArtifactPayloadCheck<'_>,
) -> Result<TaskBundleV2, BlobReadError> {
    let mut bundle = read_task_fields_for_id(bundle_dir, expected_task_id)?;
    bundle.comments = read_task_comments(&bundle_dir.join(TASK_COMMENTS_FILE_NAME))?;
    bundle.artifact_manifest = read_artifact_manifest(bundle_dir, payloads)?;
    commit::apply_pending_read_view(bundle_dir, &mut bundle)?;
    validate_bundle(&bundle)?;
    Ok(bundle)
}

/// Search repair may use the task documents without claiming sidecar coverage.
/// Keep the same identity, envelope pending-write refusal and event/status
/// checks as a normal read, while ignoring artifact-manifest and comment
/// pending-write state. The caller holds the shared bundle lock.
pub(crate) fn read_task_search_fields_at(bundle_dir: &Path) -> Result<TaskBundleV2, OrbitError> {
    let id = task_id_from_bundle_dir(bundle_dir)?;
    let mut bundle = read_task_fields_for_id(bundle_dir, &id)?;
    commit::apply_pending_task_fields_view(bundle_dir, &mut bundle)?;
    validate_bundle(&bundle)?;
    Ok(bundle)
}

fn read_task_fields_for_id(
    bundle_dir: &Path,
    expected_task_id: &str,
) -> Result<TaskBundleV2, OrbitError> {
    Ok(TaskBundleV2 {
        envelope: read_envelope_for_id(bundle_dir, expected_task_id)?,
        description: read_required_text(&bundle_dir.join(TASK_DESCRIPTION_FILE_NAME))?,
        acceptance: read_required_text(&bundle_dir.join(TASK_ACCEPTANCE_FILE_NAME))?,
        plan: read_required_text(&bundle_dir.join(TASK_PLAN_FILE_NAME))?,
        execution_summary: read_required_text(&bundle_dir.join(TASK_EXECUTION_SUMMARY_FILE_NAME))?,
        events: read_task_events(&bundle_dir.join(TASK_EVENTS_FILE_NAME))?,
        comments: Vec::new(),
        artifact_manifest: None,
    })
}

pub(super) fn validate_bundle(bundle: &TaskBundleV2) -> Result<(), OrbitError> {
    bundle.envelope.validate()?;
    for event in &bundle.events {
        event.validate()?;
    }
    for comment in &bundle.comments {
        comment.validate()?;
    }
    if let Some(manifest) = &bundle.artifact_manifest {
        manifest.validate()?;
    }
    validate_bundle_consistency(bundle)?;
    Ok(())
}

fn validate_bundle_consistency(bundle: &TaskBundleV2) -> Result<(), OrbitError> {
    if let Some(last_status) = bundle.events.iter().rev().find_map(|event| event.to_status)
        && last_status != bundle.envelope.status
    {
        return Err(OrbitError::Store(format!(
            "task event log status '{}' does not match envelope status '{}' for {}",
            last_status, bundle.envelope.status, bundle.envelope.id
        )));
    }
    Ok(())
}

pub(super) fn validate_bundle_dir_matches_task_id(
    bundle_dir: &Path,
    task_id: &str,
) -> Result<(), OrbitError> {
    let name = task_id_from_bundle_dir(bundle_dir)?;
    if name != task_id {
        return Err(OrbitError::Store(format!(
            "task bundle directory {} does not match task id {}",
            bundle_dir.display(),
            task_id
        )));
    }
    Ok(())
}

fn task_id_from_bundle_dir(bundle_dir: &Path) -> Result<String, OrbitError> {
    bundle_dir
        .file_name()
        .and_then(|value| value.to_str())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            OrbitError::Store(format!("invalid task bundle path {}", bundle_dir.display()))
        })
}

fn migrate_yaml_text<T>(raw: &str, path: &Path, plan: &Plan) -> Result<T, OrbitError>
where
    T: DeserializeOwned,
{
    let value: serde_yaml::Value = parse_yaml_with(raw, path, |_, err| {
        OrbitError::Store(format!("invalid YAML at {}: {err}", path.display()))
    })?;
    let migrated = plan.migrate(value).map_err(|err| match err {
        OrbitError::Migration(msg) => {
            OrbitError::Migration(format!("{} ({})", msg, path.display()))
        }
        other => other,
    })?;
    serde_yaml::from_value(migrated)
        .map_err(|err| OrbitError::Store(format!("invalid YAML at {}: {err}", path.display())))
}

pub(crate) fn read_required_text(path: &Path) -> Result<String, OrbitError> {
    map_required_read(path, super::read_bundle_file_string(path))
}

pub(super) fn read_required_bytes(path: &Path) -> Result<Vec<u8>, OrbitError> {
    map_required_read(path, super::read_bundle_file_bytes(path))
}

fn map_required_read<T>(path: &Path, result: std::io::Result<T>) -> Result<T, OrbitError> {
    match result {
        Ok(value) => Ok(value),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(OrbitError::Store(format!(
            "missing task bundle file {}",
            path.display()
        ))),
        Err(err) if err.kind() == std::io::ErrorKind::InvalidInput => {
            Err(OrbitError::InvalidInput(err.to_string()))
        }
        Err(err) => Err(OrbitError::Io(err.to_string())),
    }
}
