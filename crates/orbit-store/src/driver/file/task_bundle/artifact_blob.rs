use orbit_common::{ArtifactPayloadFault, OrbitError};
use std::fs;
use std::path::{Path, PathBuf};

const ARTIFACT_BLOB_OUTSIDE_ROOT: &str = "resolves outside the task artifact directory";

#[derive(Debug)]
pub(crate) enum BlobReadError {
    OutsideRoot(String),
    /// A manifest entry's payload failed verification. Reads as
    /// `OrbitError::Store(message)` where no bundle wrap keeps the fault.
    Payload {
        fault: ArtifactPayloadFault,
        message: String,
    },
    Other(OrbitError),
}

impl From<OrbitError> for BlobReadError {
    fn from(error: OrbitError) -> Self {
        Self::Other(error)
    }
}

impl From<BlobReadError> for OrbitError {
    fn from(error: BlobReadError) -> Self {
        match error {
            BlobReadError::OutsideRoot(blob) => artifact_blob_outside_root(&blob),
            BlobReadError::Payload { message, .. } => OrbitError::Store(message),
            BlobReadError::Other(error) => error,
        }
    }
}

/// Canonicalize `blob` under `artifacts_root` and refuse a target outside that root.
///
/// `Ok(None)` means the root or the blob is absent. Callers that must not drop
/// a manifest entry turn that into their own missing-blob error. A symlink
/// whose target leaves the root yields a typed containment refusal, converted
/// at the public boundary to the established invalid-input error. Both sides
/// are canonicalized so a bundle stored under a symlinked
/// ancestor still compares as one directory.
pub(crate) fn resolve_contained_artifact_blob(
    artifacts_root: &Path,
    blob: &str,
) -> Result<Option<PathBuf>, BlobReadError> {
    if Path::new(blob).is_absolute() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    let root = match fs::canonicalize(artifacts_root) {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
    };
    // Join the original root, matching the singular resolver: `Path::join`
    // would drop `root` for an absolute blob, which is already refused above.
    let resolved = match fs::canonicalize(artifacts_root.join(blob)) {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
    };
    if !resolved.starts_with(&root) {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    Ok(Some(resolved))
}

/// Read a manifest blob after `resolve_contained_artifact_blob`.
///
/// `Ok(None)` is absence, including a blob that disappears after it was
/// resolved. The returned bytes are the canonical file inside `artifacts_root`.
pub(crate) fn read_contained_artifact_blob(
    artifacts_root: &Path,
    blob: &str,
) -> Result<Option<Vec<u8>>, BlobReadError> {
    let Some(path) = resolve_contained_artifact_blob(artifacts_root, blob)? else {
        return Ok(None);
    };
    match fs::read(&path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(OrbitError::Io(err.to_string()).into()),
    }
}

pub(crate) fn artifact_blob_outside_root(blob: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "artifact blob '{blob}' {ARTIFACT_BLOB_OUTSIDE_ROOT}"
    ))
}
