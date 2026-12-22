use orbit_common::OrbitError;
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::Read;
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::Arc;

use super::rules::canonical_existing;
use super::spawn::prepare_mount_source;

/// The largest Git pointer file read: one path and its prefix.
const MAX_POINTER_BYTES: u64 = 8 * 1024;

/// Restore linked-checkout metadata hidden by the private `/tmp`. Resolve
/// pointers from disk rather than invoking Git with ambient Git overrides.
/// The caller emits these read-only mounts before policy and read masks.
pub(super) fn append_git_metadata_mounts(
    out: &mut Vec<String>,
    cwd: &Path,
    mount_sources: &mut Vec<Arc<File>>,
) -> Result<(), OrbitError> {
    for root in cwd.ancestors() {
        let pointer = root.join(".git");
        match std::fs::metadata(&pointer) {
            Ok(metadata) if metadata.is_dir() => return Ok(()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(pointer_error(&pointer, error)),
        }
        let text = read_pointer(&pointer).map_err(|error| pointer_error(&pointer, error))?;
        let target = text
            .trim()
            .strip_prefix("gitdir:")
            .map(str::trim)
            .filter(|target| !target.is_empty())
            .ok_or_else(|| OrbitError::InvalidInput("invalid Git metadata pointer".to_string()))?;
        let git_dir = canonical_existing(&root.join(target), "Git directory")?;
        let common_pointer = git_dir.join("commondir");
        let common_dir = match read_pointer(&common_pointer) {
            Ok(target) if !target.trim().is_empty() => {
                canonical_existing(&git_dir.join(target.trim()), "Git common directory")?
            }
            Ok(_) => {
                return Err(OrbitError::InvalidInput(
                    "empty Git commondir pointer".to_string(),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => git_dir.clone(),
            Err(error) => return Err(pointer_error(&common_pointer, error)),
        };
        // Parent paths sort before their children. Keep separate metadata
        // roots too: Git's commondir need not contain the per-worktree gitdir.
        for path in BTreeSet::from([git_dir, common_dir]) {
            if !path.is_dir() || path == Path::new("/tmp") {
                return Err(OrbitError::PolicyDenied(format!(
                    "linux-bwrap refuses Git metadata mount `{}`: expected a directory narrower than host /tmp",
                    path.display()
                )));
            }
            if path.starts_with("/tmp") {
                let source = prepare_mount_source(Arc::new(open_git_directory(&path)?))?;
                #[cfg(unix)]
                {
                    out.extend([
                        "--ro-bind-fd".to_string(),
                        source.as_raw_fd().to_string(),
                        path.display().to_string(),
                    ]);
                }
                #[cfg(not(unix))]
                {
                    return Err(OrbitError::Execution(
                        "Linux sandbox Git metadata mounts require Unix file descriptors"
                            .to_string(),
                    ));
                }
                mount_sources.push(source);
            }
        }
        return Ok(());
    }
    Ok(())
}

/// A pointer is a small regular file, read without following a link.
fn read_pointer(path: &Path) -> std::io::Result<String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Non-blocking so that opening something other than a file returns.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    let mut text = String::new();
    file.take(MAX_POINTER_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_POINTER_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "larger than a Git pointer",
        ));
    }
    Ok(text)
}

/// Hold a Git directory to mount: the directory itself at this path, holding
/// a `HEAD`.
fn open_git_directory(path: &Path) -> Result<File, OrbitError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let directory = options
        .open(path)
        .map_err(|error| pointer_error(path, error))?;
    #[cfg(target_os = "linux")]
    let head = {
        super::mounts::check_mount_object(path, &directory)?;
        Path::new("/proc/self/fd")
            .join(directory.as_raw_fd().to_string())
            .join("HEAD")
    };
    #[cfg(not(target_os = "linux"))]
    let head = path.join("HEAD");
    if !head.is_file() {
        return Err(OrbitError::PolicyDenied(format!(
            "linux-bwrap refuses Git metadata mount `{}`: not a Git directory",
            path.display()
        )));
    }
    Ok(directory)
}

fn pointer_error(path: &Path, error: std::io::Error) -> OrbitError {
    OrbitError::Execution(format!(
        "read Linux sandbox Git metadata pointer `{}`: {error}",
        path.display()
    ))
}
