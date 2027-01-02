//! Platform-neutral entry points for contained artifact blob access.

#[cfg(not(unix))]
use orbit_common::fs::io::apply_no_follow_flags;
use orbit_common::{ArtifactPayloadFault, OrbitError};
use orbit_types::task::validate_relative_artifact_path;
use std::fs;
#[cfg(not(unix))]
use std::fs::OpenOptions;
#[cfg(not(unix))]
use std::io::Read;
use std::path::{Component, Path, PathBuf};

#[cfg(test)]
use super::blob_read_fault_hook;
#[cfg(unix)]
use super::unix_fd;

const ARTIFACT_BLOB_OUTSIDE_ROOT: &str = "resolves outside the task artifact directory";

#[derive(Debug)]
pub(crate) enum BlobReadError {
    OutsideRoot(String),
    /// The artifact manifest itself failed the containment check. Bundle
    /// readers classify this as task-bundle corruption so scans can isolate it.
    ManifestOutsideRoot(String),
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
            BlobReadError::ManifestOutsideRoot(blob) => artifact_blob_outside_root(&blob),
            BlobReadError::Payload { message, .. } => OrbitError::Store(message),
            BlobReadError::Other(error) => error,
        }
    }
}

/// Inspect `artifacts_root` and every existing relative component of `blob`
/// underneath it with `symlink_metadata`, refusing symbolic links (including
/// dangling links) and non-canonical paths. Non-directory intermediates fail
/// as `OrbitError::Io` rather than containment escapes.
pub(crate) fn reject_symlink_artifact_blob_components(
    artifacts_root: &Path,
    blob: &str,
) -> Result<(), BlobReadError> {
    if validate_relative_artifact_path(blob).is_err() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    match fs::symlink_metadata(artifacts_root) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(BlobReadError::OutsideRoot(blob.to_owned()));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(OrbitError::Io(format!(
                "task artifact directory '{}' is not a directory",
                artifacts_root.display()
            ))
            .into());
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
    }
    let components = split_relative_blob_components(blob)?;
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
                    return Err(OrbitError::Io(format!(
                        "artifact blob ancestor '{}' is not a directory",
                        current.display()
                    ))
                    .into());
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

/// Read a manifest blob strictly inside `artifacts_root`.
///
/// On Unix, traverses every directory component from a kernel-pinned descriptor
/// for `artifacts_root` with `openat(..., O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)`
/// and opens the leaf with `openat(..., O_RDONLY | O_NOFOLLOW | O_CLOEXEC)`,
/// eliminating pathname-based ancestor substitution races.
///
/// `Ok(None)` is absence. Symbolic links (including `ELOOP` races) yield
/// `BlobReadError::OutsideRoot`. A directory or non-regular file at the blob
/// path yields `OrbitError::Io`.
pub(crate) fn read_contained_artifact_blob(
    artifacts_root: &Path,
    blob: &str,
) -> Result<Option<Vec<u8>>, BlobReadError> {
    #[cfg(test)]
    if let Some(error) = blob_read_fault_hook::take_for(blob) {
        return Err(error);
    }

    #[cfg(unix)]
    {
        unix_fd::read_contained_artifact_blob_fd(artifacts_root, blob)
    }
    #[cfg(not(unix))]
    {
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
        if metadata.file_type().is_symlink() {
            return Err(BlobReadError::OutsideRoot(blob.to_owned()));
        }
        if !metadata.is_file() {
            return Err(OrbitError::Io(format!(
                "artifact blob '{}' is not a regular file",
                path.display()
            ))
            .into());
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|err| OrbitError::Io(err.to_string()))?;
        Ok(Some(bytes))
    }
}

/// Restore verified `bytes` into an absent manifest blob path beneath
/// `artifacts_root`, using descriptor-relative `O_NOFOLLOW | O_DIRECTORY`
/// traversal and atomic no-replace publication (`linkat`) on Unix so neither
/// concurrent ancestor substitution nor a concurrently created regular file or
/// symlink can escape or be overwritten.
pub(crate) fn write_contained_restored_artifact_blob(
    artifacts_root: &Path,
    blob: &str,
    bytes: &[u8],
    receipt: &str,
) -> Result<PathBuf, BlobReadError> {
    #[cfg(unix)]
    {
        unix_fd::write_contained_restored_artifact_blob_fd(artifacts_root, blob, bytes, receipt)
    }
    #[cfg(not(unix))]
    {
        let _ = (artifacts_root, blob, bytes, receipt);
        Err(OrbitError::Store(
            "artifact restoration requires publication receipts on this platform".into(),
        )
        .into())
    }
}

/// Compare or remove the retained staging link without following path components.
pub(crate) fn restored_blob_receipt(
    root: &Path,
    blob: &str,
    receipt: &str,
    remove: bool,
) -> Result<bool, BlobReadError> {
    #[cfg(unix)]
    {
        unix_fd::receipt_status(root, blob, receipt, remove)
    }
    #[cfg(not(unix))]
    {
        let _ = (root, blob, receipt, remove);
        Err(OrbitError::Store(
            "artifact publication receipts are unsupported on this platform".into(),
        )
        .into())
    }
}

fn artifact_blob_outside_root(blob: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "artifact blob '{blob}' {ARTIFACT_BLOB_OUTSIDE_ROOT}"
    ))
}

pub(super) fn split_relative_blob_components(
    blob: &str,
) -> Result<Vec<&std::ffi::OsStr>, BlobReadError> {
    if validate_relative_artifact_path(blob).is_err() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    let components: Vec<_> = Path::new(blob)
        .components()
        .map(|component| match component {
            Component::Normal(name) => Ok(name),
            _ => Err(BlobReadError::OutsideRoot(blob.to_owned())),
        })
        .collect::<Result<_, _>>()?;
    if components.is_empty() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    Ok(components)
}
