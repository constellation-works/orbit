//! Assessment artifacts and the inline audit compatibility reader.

use orbit_common::security::redaction::{redact_all, redact_all_json};
use orbit_common::security::release::sha256_hex;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_store::contract::TaskArtifactUpdateParams;
use orbit_types::task::{
    ArtifactManifestFileV2, ArtifactWriter, CommentReceipt, TaskArtifact, TaskComment,
};
use serde_json::{Value, json};

use crate::app::task;
use crate::app::task::current_task_write_provenance;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Stored;

/// Failure while reading or decoding a task's sealed pilot audit evidence.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PilotAuditReadError {
    /// The pilot receipt, referenced assessment artifact, or embedded hold
    /// finding is malformed or failed digest verification.
    #[error("{0}")]
    UnreadableEvidence(String),
    /// Any other failure while reading task records or artifacts.
    #[error(transparent)]
    Other(#[from] OrbitError),
}

impl PilotAuditReadError {
    /// Degrade unreadable, missing or payload-corrupt pilot evidence for a
    /// task read projection and return its cause, propagating every unrelated
    /// error unchanged.
    ///
    /// Admission, approval and decision answering must keep converting via
    /// `OrbitError::from` so they stay fail-closed.
    pub(crate) fn degrade_read_projection(self) -> Result<String, OrbitError> {
        match self {
            // Missing, unreadable or invalid assessment evidence cannot
            // establish a hold in a read projection. Admission stays strict.
            Self::UnreadableEvidence(_)
            | Self::Other(OrbitError::NotFound {
                kind: NotFoundKind::Artifact,
                ..
            })
            | Self::Other(OrbitError::Io(_))
            | Self::Other(OrbitError::ArtifactPayloadAcknowledgedLost(_))
            | Self::Other(OrbitError::InvalidInput(_)) => Ok(self.to_string()),
            // A dangling or tampered requested artifact blob fails the
            // selective single-artifact read that resolves pilot evidence,
            // even though the task's structural metadata (envelope, sidecars,
            // manifest) is readable through the lightweight reads that built
            // the row. Degrade only that payload failure; any other bundle
            // damage keeps propagating below.
            Self::Other(OrbitError::TaskBundleCorrupt {
                payload_fault: Some(_),
                ..
            }) => Ok(self.to_string()),
            Self::Other(error) => Err(error),
        }
    }

    /// The cause to report when a multi-task scan leaves this task out.
    /// I/O failures still fail the scan, and bundle corruption keeps the
    /// scan's own corrupt-bundle report.
    pub(crate) fn isolate_in_scan(self) -> Result<String, OrbitError> {
        match self {
            Self::Other(error @ (OrbitError::Io(_) | OrbitError::TaskBundleCorrupt { .. })) => {
                Err(error)
            }
            other => other.degrade_read_projection(),
        }
    }
}

impl From<PilotAuditReadError> for OrbitError {
    fn from(error: PilotAuditReadError) -> Self {
        match error {
            PilotAuditReadError::UnreadableEvidence(message) => OrbitError::Execution(message),
            PilotAuditReadError::Other(error) => error,
        }
    }
}

/// Resolve an audit sealed by a pilot comment. Older receipts contain the
/// audit itself; new ones bind an artifact's exact bytes, so replacing an
/// ordinary task artifact cannot change a pilot's admission evidence.
pub(crate) fn task_pilot_audit(
    rt: &Stored,
    task_id: &str,
    receipt: CommentReceipt<'_>,
) -> Result<Value, PilotAuditReadError> {
    task_pilot_audit_with_reader(rt.base(), task_id, receipt, &|path| {
        task::get_task_artifact(rt, task_id, path)
    })
}

/// Resolve a pilot receipt for an observational caller, using the
/// settled artifact read for any referenced audit.
pub(crate) fn observe_task_pilot_audit(
    rt: &Stored,
    task_id: &str,
    receipt: CommentReceipt<'_>,
) -> Result<Value, PilotAuditReadError> {
    task_pilot_audit_with_reader(rt.base(), task_id, receipt, &|path| {
        rt.stores()
            .task_artifacts()
            .observe_task_artifact(task_id, path)
    })
}

/// Resolve a receipt using an aggregate's already loaded manifest.
pub(crate) fn task_pilot_audit_with_reader(
    _rt: &Base,
    task_id: &str,
    receipt: CommentReceipt<'_>,
    artifact: &dyn Fn(&str) -> Result<Option<TaskArtifact>, OrbitError>,
) -> Result<Value, PilotAuditReadError> {
    let decode = |bytes: &[u8]| {
        serde_json::from_slice::<Value>(bytes).map_err(|error| {
            PilotAuditReadError::UnreadableEvidence(format!("decode pilot assessment: {error}"))
        })
    };
    let reference = decode(receipt.body.as_bytes())?;
    let Some(path) = reference.get("assessment_artifact") else {
        // Compatibility-only from 2026-11-09. Retain for at least 30 days
        // and until the release/remaining-record checks permit retirement.
        return Ok(reference);
    };
    let path = path.as_str().ok_or_else(|| {
        PilotAuditReadError::UnreadableEvidence(
            "pilot assessment artifact path must be a string".into(),
        )
    })?;
    orbit_types::task::validate_relative_artifact_path(path).map_err(OrbitError::from)?;
    let artifact = artifact(path)?.ok_or_else(|| {
        OrbitError::not_found(NotFoundKind::Artifact, format!("{task_id}/{path}"))
    })?;
    artifact
        .validate_inline_size(task_id)
        .map_err(OrbitError::from)?;
    if reference["assessment_sha256"].as_str() != Some(sha256_hex(&artifact.content).as_str()) {
        return Err(PilotAuditReadError::UnreadableEvidence(
            "pilot assessment artifact digest mismatch".into(),
        ));
    }
    decode(&artifact.content)
}

/// [`task_pilot_audit`] using `manifest` for the receipt blob.
///
/// `None` reads that one blob through the selective single-artifact getter,
/// which parses the manifest and verifies only the requested blob's
/// containment, size, and sha256 without hashing the rest of the bundle. A
/// manifest the caller already holds reads that one blob and checks its size
/// and sha256, then the receipt's `assessment_sha256`, likewise without
/// hashing the rest of the bundle.
pub(crate) fn task_pilot_audit_with(
    rt: &Stored,
    task_id: &str,
    receipt: CommentReceipt<'_>,
    manifest: Option<&[ArtifactManifestFileV2]>,
) -> Result<Value, PilotAuditReadError> {
    task_pilot_audit_with_reader(rt.base(), task_id, receipt, &|path| {
        Ok(Some(receipt_artifact(rt, task_id, path, manifest)?))
    })
}

/// Resolve pilot audits for readers that also consume ordinary comments.
/// Raw task/comment projections continue returning the compact messages.
pub(crate) fn resolve_task_pilot_comments(
    rt: &Stored,
    task_id: &str,
    comments: &[TaskComment],
) -> Result<Vec<TaskComment>, OrbitError> {
    resolve_task_pilot_comments_with(comments, |receipt| task_pilot_audit(rt, task_id, receipt))
}

pub(crate) fn observe_task_pilot_comments(
    rt: &Stored,
    task_id: &str,
    comments: &[TaskComment],
) -> Result<Vec<TaskComment>, OrbitError> {
    resolve_task_pilot_comments_with(comments, |receipt| {
        observe_task_pilot_audit(rt, task_id, receipt)
    })
}

pub(crate) fn get_task_pilot_comments(
    rt: &Stored,
    task_id: &str,
) -> Result<Vec<TaskComment>, OrbitError> {
    resolve_task_pilot_comments(rt, task_id, &task::get_task_comments(rt, task_id)?)
}

/// The notes of `task_id`'s current (latest applied) assessment, one
/// `{label, text, instruction_sha256, operation_id, at}` entry per note.
///
/// `None` when the task has no assessment. An assessment that cannot be
/// read yields no notes, as the pilot readout degrades beside it
/// (`pilot_assessment_unavailable`), and never fails the task's read.
pub(crate) fn pilot_notes_readout(
    rt: &Stored,
    task_id: &str,
    comments: &[TaskComment],
    observational: bool,
) -> Option<Value> {
    let (comment, receipt) = super::pilot_receipts(comments).next()?;
    let operation_id = receipt.operation_id;
    let audit = if observational {
        observe_task_pilot_audit(rt, task_id, receipt)
    } else {
        task_pilot_audit(rt, task_id, receipt)
    };
    let notes = audit
        .ok()
        .and_then(|audit| audit.get("assessment")?.get(super::note::NOTES).cloned())
        .and_then(|notes| notes.as_array().cloned())
        .unwrap_or_default();
    Some(Value::Array(
        notes
            .iter()
            .filter_map(|note| {
                Some(json!({
                    "label": note.get("label")?.as_str()?,
                    "text": note.get("text")?.as_str()?,
                    "instruction_sha256": note.pointer("/instruction/sha256"),
                    "operation_id": operation_id,
                    "at": comment.at,
                }))
            })
            .collect(),
    ))
}

/// Publish evidence before its receipt under the caller's task write lock.
/// A failed mutation can leave an unreferenced artifact, never a receipt
/// pointing at evidence that has not been persisted. Replays use the same
/// operation path and skip this write once their receipt exists.
pub(super) fn persist_pilot_audit(
    rt: &Host,
    task_id: &str,
    operation_id: &str,
    summary: &str,
    audit: Value,
) -> Result<String, OrbitError> {
    let path = format!("pilot/assessment-{operation_id}.json");
    let content = serde_json::to_vec(&redact_all_json(audit))
        .map_err(|error| OrbitError::Execution(format!("serialize pilot assessment: {error}")))?;
    let digest = sha256_hex(&content);
    let artifact = TaskArtifact {
        path: path.clone(),
        media_type: "application/json".into(),
        content,
        created_by: None,
    };
    artifact.validate_inline_size(task_id)?;
    rt.base().ensure_registered_record_workspace()?;
    let mut provenance = current_task_write_provenance().unwrap_or_default();
    if provenance.actor.is_none() {
        provenance.actor = Some(Box::new(rt.automated_record_actor(None)));
    }
    rt.stored()
        .stores()
        .task_artifacts()
        .upsert_task_artifacts(
            task_id,
            TaskArtifactUpdateParams {
                write_provenance: Some(provenance),
                origin: None,
                actor: super::PILOT_ACTOR.into(),
                owner_run_id: None,
                writer: Some(ArtifactWriter::System),
                upsert_artifacts: vec![artifact],
            },
        )?;
    Ok(json!({
        "summary": redact_all(summary),
        "assessment_artifact": path,
        "assessment_sha256": digest,
        "operation_id": operation_id,
    })
    .to_string())
}

fn receipt_artifact(
    rt: &Stored,
    task_id: &str,
    path: &str,
    manifest: Option<&[ArtifactManifestFileV2]>,
) -> Result<TaskArtifact, OrbitError> {
    let Some(files) = manifest else {
        return task::get_task_artifact(rt, task_id, path)?.ok_or_else(|| {
            OrbitError::not_found(NotFoundKind::Artifact, format!("{task_id}/{path}"))
        });
    };
    let canonical = orbit_types::task::canonical_artifact_path(path)
        .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
    let file = files
        .iter()
        .find(|file| file.path == canonical)
        .ok_or_else(|| {
            OrbitError::not_found(NotFoundKind::Artifact, format!("{task_id}/{path}"))
        })?;
    rt.stores()
        .task_artifacts()
        .read_manifest_artifact(task_id, file)
}

fn resolve_task_pilot_comments_with(
    comments: &[TaskComment],
    audit: impl Fn(CommentReceipt<'_>) -> Result<Value, PilotAuditReadError>,
) -> Result<Vec<TaskComment>, OrbitError> {
    let mut resolved = comments.to_vec();
    for comment in &mut resolved {
        if comment.by != super::PILOT_ACTOR {
            continue;
        }
        let Some(receipt) = comment.receipt() else {
            continue;
        };
        // Leave malformed inline receipts to each reader's existing
        // failure policy. A declared artifact, however, must resolve.
        if serde_json::from_str::<Value>(receipt.body)
            .ok()
            .is_some_and(|body| body.get("assessment_artifact").is_some())
        {
            let operation_id = receipt.operation_id.to_string();
            comment.message = audit(receipt)?.to_string();
            comment.operation_id = Some(operation_id);
        }
    }
    Ok(resolved)
}
