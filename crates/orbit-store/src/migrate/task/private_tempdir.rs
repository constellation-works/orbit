use orbit_common::OrbitError;
use std::path::Path;
use tempfile::TempDir;

/// Create an owner-only (`0o700` on Unix) temporary directory inside `parent`
/// with the given filename `prefix`.
pub(super) fn create_private_tempdir_in(
    parent: &Path,
    prefix: &str,
) -> Result<TempDir, OrbitError> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder
        .tempdir_in(parent)
        .map_err(|error| OrbitError::from_write_io(parent, error))
}
