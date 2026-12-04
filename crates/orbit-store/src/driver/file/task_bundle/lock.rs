use orbit_common::fs::io::{FileLockProbe, probe_file_lock};
use std::path::{Path, PathBuf};

/// Stable identity outside the removable bundle. Never unlink these lock files:
/// queued flock callers must acquire the same inode after a deletion. Keeping
/// the lock in the existing parent also lets a first reader coordinate with a
/// first writer before any auxiliary directories have been created.
pub(crate) fn bundle_lock_target(bundle_dir: &Path) -> PathBuf {
    bundle_dir.with_extension("bundle")
}

/// Whether an exclusive writer currently holds the bundle lock for `bundle_dir`.
pub(crate) fn bundle_writer_holds(bundle_dir: &Path) -> bool {
    let target = bundle_lock_target(bundle_dir);
    let Some(file_name) = target.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lock_path = target.with_file_name(format!(".{file_name}.lock"));
    let lock_path = match lock_path.parent().map(std::fs::canonicalize) {
        Some(Ok(parent)) => parent.join(format!(".{file_name}.lock")),
        _ => lock_path,
    };
    matches!(probe_file_lock(&lock_path), Ok(FileLockProbe::Held))
}
