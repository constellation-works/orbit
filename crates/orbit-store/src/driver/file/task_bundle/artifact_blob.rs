use orbit_common::fs::io::{
    apply_no_follow_flags, atomic_write_private_bytes_no_follow, create_private_dir_all,
};
use orbit_common::{ArtifactPayloadFault, OrbitError};
use orbit_types::task::validate_relative_artifact_path;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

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

/// Inspect `artifacts_root` and every existing relative component of `blob`
/// underneath it with `symlink_metadata`, refusing symbolic links (including
/// dangling links), non-directory intermediates, and non-canonical paths.
pub(crate) fn reject_symlink_artifact_blob_components(
    artifacts_root: &Path,
    blob: &str,
) -> Result<(), BlobReadError> {
    if validate_relative_artifact_path(blob).is_err() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    match fs::symlink_metadata(artifacts_root) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(BlobReadError::OutsideRoot(blob.to_owned()));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
    }
    let components: Vec<_> = Path::new(blob)
        .components()
        .map(|component| match component {
            Component::Normal(name) => Ok(name),
            _ => Err(BlobReadError::OutsideRoot(blob.to_owned())),
        })
        .collect::<Result<_, _>>()?;
    let last_index = components.len().saturating_sub(1);
    let mut current = artifacts_root.to_path_buf();
    for (index, name) in components.into_iter().enumerate() {
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(BlobReadError::OutsideRoot(blob.to_owned()));
                }
                if index < last_index && !meta.is_dir() {
                    return Err(BlobReadError::OutsideRoot(blob.to_owned()));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        }
    }
    Ok(())
}

/// Canonicalize `blob` under `artifacts_root` and refuse a target outside that root.
///
/// `Ok(None)` means the root or the blob is absent. Callers that must not drop
/// a manifest entry turn that into their own missing-blob error. A symlink at
/// any component beneath `artifacts_root` (including a dangling symlink) or a
/// target leaving the root yields a typed containment refusal, converted at
/// the public boundary to the established invalid-input error. Both sides are
/// canonicalized so a bundle stored under a symlinked ancestor still compares
/// as one directory.
pub(crate) fn resolve_contained_artifact_blob(
    artifacts_root: &Path,
    blob: &str,
) -> Result<Option<PathBuf>, BlobReadError> {
    if Path::new(blob).is_absolute() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    reject_symlink_artifact_blob_components(artifacts_root, blob)?;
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
/// resolved. The returned bytes are read from a `O_NOFOLLOW` descriptor for
/// the canonical regular file inside `artifacts_root`.
pub(crate) fn read_contained_artifact_blob(
    artifacts_root: &Path,
    blob: &str,
) -> Result<Option<Vec<u8>>, BlobReadError> {
    let Some(path) = resolve_contained_artifact_blob(artifacts_root, blob)? else {
        return Ok(None);
    };
    let mut options = OpenOptions::new();
    options.read(true);
    apply_no_follow_flags(&mut options);
    let mut file = match options.open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
    };
    let metadata = file
        .metadata()
        .map_err(|err| OrbitError::Io(err.to_string()))?;
    if !metadata.is_file() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|err| OrbitError::Io(err.to_string()))?;
    Ok(Some(bytes))
}

/// Restore verified `bytes` into an absent manifest blob path beneath
/// `artifacts_root`, validating physical ancestor and leaf containment on
/// both sides of the write and writing with owner-only `O_NOFOLLOW` staging.
pub(crate) fn write_contained_restored_artifact_blob(
    artifacts_root: &Path,
    blob: &str,
    bytes: &[u8],
) -> Result<PathBuf, BlobReadError> {
    reject_symlink_artifact_blob_components(artifacts_root, blob)?;
    let root_meta =
        fs::symlink_metadata(artifacts_root).map_err(|err| OrbitError::Io(err.to_string()))?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    let canonical_root =
        fs::canonicalize(artifacts_root).map_err(|err| OrbitError::Io(err.to_string()))?;
    let dest = canonical_root.join(blob);
    if !dest.starts_with(&canonical_root) {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    if let Some(parent) = dest.parent() {
        create_private_dir_all(parent).map_err(|err| OrbitError::from_write_io(parent, err))?;
        reject_symlink_artifact_blob_components(&canonical_root, blob)?;
        let canonical_parent =
            fs::canonicalize(parent).map_err(|err| OrbitError::Io(err.to_string()))?;
        if !canonical_parent.starts_with(&canonical_root) {
            return Err(BlobReadError::OutsideRoot(blob.to_owned()));
        }
    }
    match fs::symlink_metadata(&dest) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(BlobReadError::OutsideRoot(blob.to_owned()));
        }
        Ok(_) => {
            return Err(OrbitError::Store(format!(
                "refusing to overwrite existing artifact blob '{}'",
                dest.display()
            ))
            .into());
        }
        Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
    }
    atomic_write_private_bytes_no_follow(&dest, bytes)
        .map_err(|err| OrbitError::from_write_io(&dest, err))?;
    let written_meta =
        fs::symlink_metadata(&dest).map_err(|err| OrbitError::Io(err.to_string()))?;
    if written_meta.file_type().is_symlink() || !written_meta.is_file() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    let canonical_dest = fs::canonicalize(&dest).map_err(|err| OrbitError::Io(err.to_string()))?;
    if !canonical_dest.starts_with(&canonical_root) {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    Ok(canonical_dest)
}

pub(crate) fn artifact_blob_outside_root(blob: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "artifact blob '{blob}' {ARTIFACT_BLOB_OUTSIDE_ROOT}"
    ))
}
