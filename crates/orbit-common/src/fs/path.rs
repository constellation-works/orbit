use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::OrbitError;

/// Worker-facing scratch directory under a checkout: `<root>/.orbit/tmp`.
///
/// Gitignored with the rest of `.orbit/`, inside `workspace_root` so
/// `orbit.task.artifact.put` accepts it, and run-scoped in a job worktree.
pub use crate::env_vars::ORBIT_SCRATCH_DIR as ORBIT_SCRATCH_DIR_ENV;

/// Whether `path` names an executable regular file.
///
/// On Unix this follows symbolic links and returns true when the target is a
/// regular file with any owner, group or other execute bit (`0o111`) set. It
/// does not check whether the current user may run the file. A path whose
/// metadata cannot be read is not executable.
///
/// Non-Unix targets have no execute bit, so this falls back to
/// [`Path::is_file`]: any regular file counts, with no check for an
/// executable extension.
pub fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        std::fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    }

    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Find the first executable `program` in a PATH value, split into entries as
/// the platform does ([`std::env::split_paths`]).
///
/// Each non-empty entry is joined with `program` and tested with
/// [`is_executable_file`]. Empty entries are skipped, and no suffix is added
/// to `program`.
pub fn find_in_path(program: &str, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|entry| !entry.as_os_str().is_empty())
        .map(|entry| entry.join(program))
        .find(|candidate| is_executable_file(candidate))
}

/// Find the first executable `program` in a colon-separated PATH value.
///
/// Each non-empty entry is joined with `program` and tested with
/// [`is_executable_file`], so the Unix execute-bit check and the non-Unix
/// regular-file fallback both apply. Empty entries are skipped, and no suffix
/// is added to `program`.
pub fn find_in_colon_path(program: &str, path: &str) -> Option<PathBuf> {
    path.split(':')
        .filter(|entry| !entry.is_empty())
        .map(|entry| Path::new(entry).join(program))
        .find(|candidate| is_executable_file(candidate))
}

/// The directory that holds `path`, with the empty parent of a bare relative
/// name (`state.json`) read as the current directory (`.`), as an atomic write
/// target does. `None` for a path with no parent, such as a root.
pub(crate) fn parent_dir_or_current(path: &Path) -> Option<&Path> {
    let parent = path.parent()?;
    Some(if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    })
}

/// Absolute path of the sanctioned worker scratch directory for `workspace_root`.
pub fn orbit_scratch_dir(workspace_root: impl AsRef<Path>) -> PathBuf {
    workspace_root.as_ref().join(".orbit").join("tmp")
}

/// Create `<workspace_root>/.orbit/tmp` and return its canonical path.
pub fn ensure_orbit_scratch_dir(workspace_root: impl AsRef<Path>) -> Result<PathBuf, OrbitError> {
    let scratch = orbit_scratch_dir(workspace_root);
    crate::fs::io::create_private_dir_all(&scratch).map_err(|error| {
        OrbitError::Io(format!(
            "create scratch dir '{}': {error}",
            scratch.display()
        ))
    })?;
    scratch.canonicalize().map_err(|error| {
        OrbitError::Io(format!(
            "canonicalize scratch dir '{}': {error}",
            scratch.display()
        ))
    })
}

/// Whether `value` is a single normal path component with no separators,
/// traversal, or trailing separator: exactly one `Component::Normal`
/// component whose text is `value` itself.
///
/// A trailing separator such as `"foo/"` is not a bare file name, so it is
/// rejected even though `Path::components` strips it.
pub fn is_single_path_component(value: &str) -> bool {
    let mut components = Path::new(value).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(part)), None) if part.to_str() == Some(value)
    )
}

/// Validate that `value` is a single normal path component, for `{kind}` ids
/// that name a definition file.
pub fn validate_single_path_component(value: &str, kind: &str) -> Result<(), OrbitError> {
    if is_single_path_component(value) {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(format!(
        "{kind} id must be a single path component without separators or traversal: {value}"
    )))
}

/// Return the machine-global Orbit directory at `~/.orbit`.
pub fn global_orbit_dir(env: &crate::EnvSnapshot) -> Result<PathBuf, OrbitError> {
    Ok(home_dir(env)?.join(".orbit"))
}

/// Directory holding authenticated SSH control sockets for remote sessions.
///
/// This follows the invoking user's home even when a runtime uses a relocated
/// registry root. Sandboxed agents must hide this same directory.
pub fn ssh_socket_dir(env: &crate::EnvSnapshot) -> Result<PathBuf, OrbitError> {
    Ok(global_orbit_dir(env)?.join("ssh"))
}

/// The invoking user's home directory.
///
/// Machine-global Orbit state hangs off this, and so do the SSH files a
/// destination's caller authorization is read against, so both resolve it the
/// same way rather than each spelling out its own fallback.
pub fn home_dir(env: &crate::EnvSnapshot) -> Result<PathBuf, OrbitError> {
    let home = env
        .home()
        .and_then(std::ffi::OsStr::to_str)
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            env.userprofile()
                .and_then(std::ffi::OsStr::to_str)
                .filter(|value| !value.trim().is_empty())
        })
        .ok_or_else(|| OrbitError::WorkspaceError("cannot determine home directory".to_string()))?;
    Ok(PathBuf::from(home))
}
