//! Artifact manifests and blobs: manifest reads with optional payload
//! verification, blob copies and manifest-to-file validation.

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod initial_artifact_write_fault {
    use orbit_common::OrbitError;
    use std::cell::RefCell;

    thread_local! {
        static ARMED: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
    }

    pub(crate) fn set(path: Option<String>) {
        ARMED.with(|slot| *slot.borrow_mut() = Some(path));
    }

    pub(crate) fn clear() {
        ARMED.with(|slot| *slot.borrow_mut() = None);
    }

    pub(super) fn take(path: &str) -> Option<OrbitError> {
        ARMED.with(|slot| {
            let mut guard = slot.borrow_mut();
            let matches = match guard.as_ref() {
                Some(Some(expected)) => expected == path,
                Some(None) => true,
                None => false,
            };
            if matches {
                *guard = None;
                Some(OrbitError::Store(format!(
                    "injected initial artifact write failure for {path}"
                )))
            } else {
                None
            }
        })
    }
}

use orbit_common::fs::io::{atomic_write_bytes, create_private_dir_all};
use orbit_common::security::release::sha256_hex;
use orbit_common::{ArtifactPayloadFault, OrbitError};
use orbit_types::task::{
    ArtifactManifestFileV2, ArtifactManifestV2, ArtifactPayloadLoss, TASK_ARTIFACT_FILES_DIR_NAME,
    TASK_ARTIFACT_MANIFEST_FILE_NAME, TASK_ARTIFACTS_DIR_NAME,
};
use std::path::Path;

use crate::driver::file::task_bundle::artifact_blob::journal::read_contained_bundle_artifact_file;
use crate::driver::file::task_bundle::artifact_blob::{
    BlobReadError, read_contained_artifact_blob,
};
use crate::driver::file::yaml::parse_yaml_with;

/// Whether a bundle read must hash every `artifacts/files/**` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ArtifactPayloadCheck<'a> {
    /// Canonical full-read: open each blob and verify size plus sha256, using
    /// `task_id` (and `owning_workspace` when reading a task owned by another
    /// registered workspace) to name the governed repair when a blob is missing.
    Verify {
        task_id: &'a str,
        owning_workspace: Option<(&'a str, &'a str)>,
    },
    /// Listing/search materialization: parse the manifest, skip payload bytes.
    Defer,
}

/// Why reading one contained blob named by `file` did not yield verified
/// bytes. Callers map a payload fault to their own error class and message
/// text; `Error` passes a containment or I/O refusal through unchanged.
#[derive(Debug)]
pub(crate) enum ManifestBlobReadFailure {
    Payload(ArtifactPayloadFault),
    Error(BlobReadError),
}

/// The reason a bundle read gives for `fault` in the blob at `blob_path`.
///
/// When `owning_workspace` is `Some((partition_id, selector))`, the missing-blob
/// hint names the owning workspace and scopes the preview command with
/// `--workspace <selector>` (POSIX-quoted when needed) because
/// `orbit doctor artifact-blobs` only repairs tasks owned by its invoked
/// workspace.
pub(crate) fn manifest_payload_fault_message(
    fault: ArtifactPayloadFault,
    blob_path: &Path,
    task_id: &str,
    owning_workspace: Option<(&str, &str)>,
) -> String {
    match fault {
        ArtifactPayloadFault::Missing => {
            let preview_guidance = match owning_workspace {
                Some((partition_id, selector)) => {
                    let quoted_selector =
                        orbit_common::process::shell::quote_posix_arg_if_needed(selector);
                    format!(
                        "task {task_id} belongs to workspace '{partition_id}'; preview recovery \
                         with `orbit --workspace {quoted_selector} doctor artifact-blobs --task \
                         {task_id}`"
                    )
                }
                None => {
                    format!("preview recovery with `orbit doctor artifact-blobs --task {task_id}`")
                }
            };
            format!(
                "artifact manifest references missing file {}; {preview_guidance} (add `--source <path>` to restore or `--acknowledge-loss --reason <text>` where no source exists; pass `--confirm` to apply)",
                blob_path.display()
            )
        }
        ArtifactPayloadFault::SizeMismatch => {
            format!(
                "artifact manifest size mismatch for {}",
                blob_path.display()
            )
        }
        ArtifactPayloadFault::DigestMismatch => {
            format!(
                "artifact manifest sha256 mismatch for {}",
                blob_path.display()
            )
        }
    }
}

pub(super) fn read_artifact_manifest(
    bundle_dir: &Path,
    payloads: ArtifactPayloadCheck<'_>,
) -> Result<Option<ArtifactManifestV2>, BlobReadError> {
    let artifact_dir = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
    if !artifact_dir.is_dir() {
        return Err(OrbitError::Store(format!(
            "missing artifact directory {}",
            artifact_dir.display()
        ))
        .into());
    }

    let manifest_path = artifact_dir.join(TASK_ARTIFACT_MANIFEST_FILE_NAME);
    let manifest_bytes =
        read_contained_bundle_artifact_file(bundle_dir, TASK_ARTIFACT_MANIFEST_FILE_NAME).map_err(
            |error| match error {
                BlobReadError::OutsideRoot(name) => BlobReadError::ManifestOutsideRoot(name),
                other => other,
            },
        )?;
    match manifest_bytes {
        Some(bytes) => {
            let raw = String::from_utf8(bytes).map_err(|err| OrbitError::Io(err.to_string()))?;
            let manifest: ArtifactManifestV2 = parse_yaml_with(&raw, &manifest_path, |_, err| {
                OrbitError::Store(format!(
                    "invalid artifact manifest {}: {err}",
                    manifest_path.display()
                ))
            })?;
            manifest.validate().map_err(OrbitError::from)?;
            if let ArtifactPayloadCheck::Verify {
                task_id,
                owning_workspace,
            } = payloads
            {
                validate_artifact_manifest_files(
                    &artifact_dir,
                    &manifest,
                    task_id,
                    owning_workspace,
                )?;
            }
            Ok(Some(manifest))
        }
        None => Ok(None),
    }
}

/// Honest error returned when a caller explicitly requests payload bytes for
/// an artifact entry whose missing blob was operator-acknowledged lost.
pub(crate) fn acknowledged_loss_error(
    task_id: &str,
    file: &ArtifactManifestFileV2,
    loss: &ArtifactPayloadLoss,
) -> OrbitError {
    OrbitError::ArtifactPayloadAcknowledgedLost(format!(
        "artifact '{}' on task '{}' payload is unavailable (operator-acknowledged loss at {} by {}: {}; original sha256={}, {} bytes)",
        file.path,
        task_id,
        loss.acknowledged_at.to_rfc3339(),
        loss.acknowledged_by,
        loss.reason,
        file.sha256,
        file.size_bytes
    ))
}

/// Read the contained blob `file` names under `artifact_dir` and check its
/// size and sha256 against `file`.
pub(crate) fn read_verified_manifest_blob(
    artifact_dir: &Path,
    file: &ArtifactManifestFileV2,
) -> Result<Vec<u8>, ManifestBlobReadFailure> {
    let bytes = match read_contained_artifact_blob(artifact_dir, &file.blob) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            return Err(ManifestBlobReadFailure::Payload(
                ArtifactPayloadFault::Missing,
            ));
        }
        Err(error) => return Err(ManifestBlobReadFailure::Error(error)),
    };
    if bytes.len() as u64 != file.size_bytes {
        return Err(ManifestBlobReadFailure::Payload(
            ArtifactPayloadFault::SizeMismatch,
        ));
    }
    if sha256_hex(&bytes) != file.sha256 {
        return Err(ManifestBlobReadFailure::Payload(
            ArtifactPayloadFault::DigestMismatch,
        ));
    }
    Ok(bytes)
}

/// Authenticate one manifest entry for bundle validation and scans:
/// - For live entries (`payload_loss.is_none()`), the blob MUST exist inside
///   `artifact_dir` and match exact `size_bytes` and `sha256`.
/// - For operator-acknowledged lost entries (`payload_loss.is_some()`), an
///   absent blob is accepted without treating it as silent corruption, while
///   containment/symlink violations and unexpected tampered bytes on disk
///   still fail closed.
pub(crate) fn verify_manifest_blob_entry(
    artifact_dir: &Path,
    file: &ArtifactManifestFileV2,
) -> Result<(), ManifestBlobReadFailure> {
    match read_verified_manifest_blob(artifact_dir, file) {
        Ok(_) => Ok(()),
        Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::Missing))
            if file.payload_loss.is_some() =>
        {
            Ok(())
        }
        Err(failure) => Err(failure),
    }
}

/// Copy every blob referenced by `manifest` from `source_bundle_dir` into
/// `dest_bundle_dir`, validating source content against the manifest as it
/// goes. Staged bundle publication calls it to copy `artifacts/files/**`
/// alongside the manifest — [`super::write_bundle_with_artifacts_at`] supplies
/// the source bundle for those blobs. [`super::write_bundle_at`] supplies no
/// artifact source and refuses to stage a nonempty artifact manifest.
///
/// Entries with `payload_loss` whose blob is absent are skipped (preserving
/// their manifest provenance without fabricating bytes), while any present
/// blob or containment violation is still verified fail-closed.
pub(crate) fn copy_artifact_blobs(
    source_bundle_dir: &Path,
    dest_bundle_dir: &Path,
    manifest: &ArtifactManifestV2,
) -> Result<(), OrbitError> {
    if manifest.files.is_empty() {
        return Ok(());
    }
    let source_artifact_dir = source_bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
    let dest_artifact_dir = dest_bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
    let dest_files_dir = dest_artifact_dir.join(TASK_ARTIFACT_FILES_DIR_NAME);
    create_private_dir_all(&dest_files_dir)
        .map_err(|err| OrbitError::from_write_io(&dest_files_dir, err))?;
    for file in &manifest.files {
        // Containment is against the source root. The destination does not
        // exist yet; checking it would refuse every ordinary copy.
        let source = source_artifact_dir.join(&file.blob);
        let bytes = match read_verified_manifest_blob(&source_artifact_dir, file) {
            Ok(bytes) => bytes,
            Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::Missing))
                if file.payload_loss.is_some() =>
            {
                continue;
            }
            Err(failure) => {
                return Err(match failure {
                    ManifestBlobReadFailure::Payload(ArtifactPayloadFault::Missing) => {
                        OrbitError::Store(format!(
                            "artifact source missing for blob {}",
                            source.display()
                        ))
                    }
                    ManifestBlobReadFailure::Payload(ArtifactPayloadFault::SizeMismatch) => {
                        OrbitError::Store(format!(
                            "artifact source size mismatch for {}",
                            source.display()
                        ))
                    }
                    ManifestBlobReadFailure::Payload(ArtifactPayloadFault::DigestMismatch) => {
                        OrbitError::Store(format!(
                            "artifact source sha256 mismatch for {}",
                            source.display()
                        ))
                    }
                    ManifestBlobReadFailure::Error(error) => error.into(),
                });
            }
        };
        let dest = dest_artifact_dir.join(&file.blob);
        atomic_write_bytes(&dest, &bytes).map_err(|err| OrbitError::from_write_io(&dest, err))?;
    }
    Ok(())
}

/// Write every blob referenced by `manifest` from `blobs` into
/// `dest_bundle_dir/artifacts/`, checking size and sha256 against the
/// manifest entry before staging each blob.
pub(crate) fn write_inline_artifact_blobs(
    dest_bundle_dir: &Path,
    manifest: &ArtifactManifestV2,
    blobs: &[(String, Vec<u8>)],
) -> Result<(), OrbitError> {
    if manifest.files.is_empty() {
        return Ok(());
    }
    let dest_artifact_dir = dest_bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
    let dest_files_dir = dest_artifact_dir.join(TASK_ARTIFACT_FILES_DIR_NAME);
    create_private_dir_all(&dest_files_dir)
        .map_err(|err| OrbitError::from_write_io(&dest_files_dir, err))?;
    let by_blob: std::collections::BTreeMap<&str, &[u8]> = blobs
        .iter()
        .map(|(blob, bytes)| (blob.as_str(), bytes.as_slice()))
        .collect();
    for file in &manifest.files {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(error) = initial_artifact_write_fault::take(&file.path) {
            return Err(error);
        }
        let Some(bytes) = by_blob.get(file.blob.as_str()) else {
            return Err(OrbitError::Store(format!(
                "initial artifact blob missing for {}",
                file.path
            )));
        };
        if bytes.len() as u64 != file.size_bytes {
            return Err(OrbitError::Store(format!(
                "initial artifact size mismatch for {}",
                file.path
            )));
        }
        if sha256_hex(bytes) != file.sha256 {
            return Err(OrbitError::Store(format!(
                "initial artifact sha256 mismatch for {}",
                file.path
            )));
        }
        let dest = dest_artifact_dir.join(&file.blob);
        atomic_write_bytes(&dest, bytes).map_err(|err| OrbitError::from_write_io(&dest, err))?;
    }
    Ok(())
}

fn validate_artifact_manifest_files(
    artifact_dir: &Path,
    manifest: &ArtifactManifestV2,
    task_id: &str,
    owning_workspace: Option<(&str, &str)>,
) -> Result<(), BlobReadError> {
    for file in &manifest.files {
        verify_manifest_blob_entry(artifact_dir, file).map_err(|failure| match failure {
            ManifestBlobReadFailure::Payload(fault) => BlobReadError::Payload {
                fault,
                message: manifest_payload_fault_message(
                    fault,
                    &artifact_dir.join(&file.blob),
                    task_id,
                    owning_workspace,
                ),
            },
            ManifestBlobReadFailure::Error(error) => error,
        })?;
    }
    Ok(())
}
