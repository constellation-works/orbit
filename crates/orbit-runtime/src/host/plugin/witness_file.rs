//! File access shared by host-owned grant and build witnesses.

use orbit_common::OrbitError;
use orbit_common::fs::io::{
    atomic_write_private_text_no_follow, create_private_dir_chain, open_read_only_no_follow,
};
use std::path::Path;

use super::paths::plugin_install_root;

/// Host-owned directory beside the namespace install directories. A namespace
/// must start with a lowercase letter (`is_valid_segment`), so the leading dot
/// cannot collide with one. Named in `orbit-tools` because the plugin sandbox
/// decides who may read it: the directory is denied to every confined backend,
/// which is granted its own witness file and no other.
pub(super) const GRANT_WITNESS_DIR: &str = orbit_tools::plugin::PLUGIN_GRANT_WITNESS_DIR;

/// Witness directories may be read or traversed but must be owned by the
/// host uid and must not grant writes to any other user.
pub(super) fn check_witness_directories(global_root: &Path) -> std::io::Result<()> {
    for dir in [
        plugin_install_root(global_root),
        plugin_install_root(global_root).join(GRANT_WITNESS_DIR),
    ] {
        let metadata = std::fs::symlink_metadata(&dir)?;
        if !metadata.is_dir() {
            return Err(std::io::Error::other(format!(
                "{} must be a plain directory",
                dir.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid only queries the calling process's credentials.
            if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
                return Err(std::io::Error::other(format!(
                    "{} must be owned and writable only by this user",
                    dir.display()
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn write_witness_text(
    global_root: &Path,
    path: &Path,
    body: &str,
) -> Result<(), OrbitError> {
    let dir = path
        .parent()
        .and_then(|parent| parent.strip_prefix(global_root).ok())
        .ok_or_else(|| OrbitError::InvalidInput("invalid plugin witness path".to_string()))?;
    // Refuse an existing unsafe ancestor before creating anything beneath it.
    match check_witness_directories(global_root) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            create_private_dir_chain(global_root, dir)
                .map_err(|error| OrbitError::Io(error.to_string()))?;
            check_witness_directories(global_root)?;
        }
        Err(error) => return Err(error.into()),
    }
    atomic_write_private_text_no_follow(path, body)
        .map_err(|error| OrbitError::Io(format!("write {}: {error}", path.display())))
}

pub(super) fn remove_witness(global_root: &Path, path: &Path) -> std::io::Result<()> {
    match check_witness_directories(global_root).and_then(|()| std::fs::remove_file(path)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Read and validate the same descriptor without following a witness symlink.
pub(super) fn read_witness_text(global_root: &Path, path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    check_witness_directories(global_root)?;
    let mut file = open_read_only_no_follow(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::other(
            "plugin witness must be a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid only queries the calling process's credentials.
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(std::io::Error::other("plugin witness must be owner-only"));
        }
    }
    let mut raw = String::new();
    file.read_to_string(&mut raw)?;
    Ok(raw)
}
