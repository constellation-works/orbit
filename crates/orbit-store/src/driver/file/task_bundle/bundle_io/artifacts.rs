//! Artifact manifests and blobs: manifest reads with optional payload
//! verification, blob copies and manifest-to-file validation.

use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_bytes, create_private_dir_all};
use orbit_common::security::release::sha256_hex;
use orbit_types::task::{
    ArtifactManifestFileV2, ArtifactManifestV2, TASK_ARTIFACT_FILES_DIR_NAME,
    TASK_ARTIFACT_MANIFEST_FILE_NAME, TASK_ARTIFACTS_DIR_NAME,
};
use std::fs::{self};
use std::path::Path;

use crate::fs::path_safety::{BlobReadError, read_contained_artifact_blob};
use crate::fs::yaml::parse_yaml_with;

/// Whether a bundle read must hash every `artifacts/files/**` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ArtifactPayloadCheck {
    /// Canonical full-read: open each blob and verify size plus sha256.
    Verify,
    /// Listing/search materialization: parse the manifest, skip payload bytes.
    Defer,
}

/// Why reading one contained blob named by `file` did not yield verified
/// bytes. Callers map each case to their own error class and message text;
/// `Error` passes a containment or I/O refusal through unchanged.
#[derive(Debug)]
pub(crate) enum ManifestBlobReadFailure {
    Missing,
    SizeMismatch,
    DigestMismatch,
    Error(BlobReadError),
}

pub(super) fn read_artifact_manifest(
    bundle_dir: &Path,
    payloads: ArtifactPayloadCheck,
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
    match fs::read_to_string(&manifest_path) {
        Ok(raw) => {
            let manifest: ArtifactManifestV2 = parse_yaml_with(&raw, &manifest_path, |_, err| {
                OrbitError::Store(format!(
                    "invalid artifact manifest {}: {err}",
                    manifest_path.display()
                ))
            })?;
            manifest.validate().map_err(OrbitError::from)?;
            if payloads == ArtifactPayloadCheck::Verify {
                validate_artifact_manifest_files(&artifact_dir, &manifest)?;
            }
            Ok(Some(manifest))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(OrbitError::Io(err.to_string()).into()),
    }
}

/// Read the contained blob `file` names under `artifact_dir` and check its
/// size and sha256 against `file`.
pub(crate) fn read_verified_manifest_blob(
    artifact_dir: &Path,
    file: &ArtifactManifestFileV2,
) -> Result<Vec<u8>, ManifestBlobReadFailure> {
    let bytes = match read_contained_artifact_blob(artifact_dir, &file.blob) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err(ManifestBlobReadFailure::Missing),
        Err(error) => return Err(ManifestBlobReadFailure::Error(error)),
    };
    if bytes.len() as u64 != file.size_bytes {
        return Err(ManifestBlobReadFailure::SizeMismatch);
    }
    if sha256_hex(&bytes) != file.sha256 {
        return Err(ManifestBlobReadFailure::DigestMismatch);
    }
    Ok(bytes)
}

/// Copy every blob referenced by `manifest` from `source_bundle_dir` into
/// `dest_bundle_dir`, validating source content against the manifest as it
/// goes. Used by `orbit task import` to round-trip `artifacts/files/**`
/// alongside the manifest — [`write_bundle_at`] intentionally writes only the
/// manifest so callers can decide where blob bytes come from (a fresh
/// `TaskBundleV2` has none; import staging supplies them from the extracted
/// archive).
///
/// This is also the primitive to reach for when backfilling blobs onto an
/// already-landed bundle whose files were lost (see the module-level docs on
/// backfill in `task_migration::mod`).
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
        let bytes =
            read_verified_manifest_blob(&source_artifact_dir, file).map_err(
                |failure| match failure {
                    ManifestBlobReadFailure::Missing => OrbitError::Store(format!(
                        "artifact source missing for blob {}",
                        source.display()
                    )),
                    ManifestBlobReadFailure::SizeMismatch => OrbitError::Store(format!(
                        "artifact source size mismatch for {}",
                        source.display()
                    )),
                    ManifestBlobReadFailure::DigestMismatch => OrbitError::Store(format!(
                        "artifact source sha256 mismatch for {}",
                        source.display()
                    )),
                    ManifestBlobReadFailure::Error(error) => error.into(),
                },
            )?;
        let dest = dest_artifact_dir.join(&file.blob);
        atomic_write_bytes(&dest, &bytes).map_err(|err| OrbitError::from_write_io(&dest, err))?;
    }
    Ok(())
}

fn validate_artifact_manifest_files(
    artifact_dir: &Path,
    manifest: &ArtifactManifestV2,
) -> Result<(), BlobReadError> {
    for file in &manifest.files {
        let blob_path = artifact_dir.join(&file.blob);
        read_verified_manifest_blob(artifact_dir, file).map_err(|failure| match failure {
            ManifestBlobReadFailure::Missing => OrbitError::Store(format!(
                "artifact manifest references missing file {}",
                blob_path.display()
            ))
            .into(),
            ManifestBlobReadFailure::SizeMismatch => OrbitError::Store(format!(
                "artifact manifest size mismatch for {}",
                blob_path.display()
            ))
            .into(),
            ManifestBlobReadFailure::DigestMismatch => OrbitError::Store(format!(
                "artifact manifest sha256 mismatch for {}",
                blob_path.display()
            ))
            .into(),
            ManifestBlobReadFailure::Error(error) => error,
        })?;
    }
    Ok(())
}
