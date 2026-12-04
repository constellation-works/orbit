//! Narrow filesystem mechanics shared by persistence drivers and workflows.

pub(crate) mod lock;
pub(crate) mod path_safety;
pub(crate) mod routine_sweep_lock;
pub(crate) mod yaml;

use orbit_common::OrbitError;
use std::fs::OpenOptions;
use std::path::Path;
use tempfile::TempDir;

/// Configure `options` so opening a path does not follow a final-component
/// symlink (and on Unix sets `O_CLOEXEC | O_NONBLOCK`).
pub(crate) fn apply_no_follow_flags(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = options;
    }
}

/// Create an owner-only (`0o700` on Unix) temporary directory inside `parent`
/// with the given filename `prefix`.
pub(crate) fn create_private_tempdir_in(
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

#[cfg(test)]
mod tests;
