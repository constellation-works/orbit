//! The folder of programs below the host cache.
//!
//! Workers share the host cache and write it. A program in it could be started
//! by a build outside their sandbox, so `cache/bin` is never theirs to write.

use orbit_types::policy::ResolvedFsProfile;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

/// The physical `bin` folder of the host cache at `cache`, created when it is
/// missing.
///
/// It has to exist: Bubblewrap mounts a deny onto something, and on a macOS
/// volume that ignores case a missing folder could be created under another
/// spelling than the one the rule names. `None` means a deny by path would not
/// protect it, for example because it is a link; the caller then leaves out
/// the whole cache grant, which costs a worker only its cached builds.
pub(super) fn protected_program_folder(cache: &Path) -> Option<PathBuf> {
    let folder = cache.join("bin");
    let physical = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .and_then(|()| folder.symlink_metadata())
        .and_then(|metadata| match metadata.is_dir() {
            true => folder.canonicalize(),
            false => Err(std::io::ErrorKind::NotADirectory.into()),
        });
    physical
        .inspect_err(|error| {
            tracing::warn!(
                folder = %folder.display(),
                %error,
                "skipping sandbox grant for the host cache: its program folder cannot be kept read-only"
            );
        })
        .ok()
}

/// Deny writes to the folder [`protected_program_folder`] returned. Call it
/// after every grant, so none of them can open the folder again.
pub(super) fn deny_program_folder(folder: Option<PathBuf>, resolved: &mut ResolvedFsProfile) {
    if let Some(folder) = folder {
        resolved.modify.push(format!("!{}/**", folder.display()));
    }
}
