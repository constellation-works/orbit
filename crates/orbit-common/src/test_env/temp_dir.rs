#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(unix)]
use crate::fs::io;

/// Safe bound on a Unix-domain socket path under a created `tempfile::tempdir_in` directory.
///
/// Linux `sun_path` is 108 bytes and macOS is 104 bytes including the trailing NUL; `fits` adds 12
/// bytes for `/.tmpXXXXXX/` plus the trailing NUL before the relative socket suffix.
#[cfg(unix)]
const MAX_SOCKET_PATH_BYTES: usize = 96;

#[cfg(unix)]
fn is_writable_dir(dir: &Path) -> bool {
    static PROBES: AtomicUsize = AtomicUsize::new(0);
    let probe = dir.join(format!(
        ".orbit-temp-dir-probe-{}-{}",
        std::process::id(),
        PROBES.fetch_add(1, Ordering::Relaxed)
    ));
    let created = io::create_private_dir(&probe).is_ok();
    created && std::fs::remove_dir(&probe).is_ok()
}

#[cfg(unix)]
fn is_enclosed_checkout(dir: &Path) -> bool {
    let resolved = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    resolved
        .ancestors()
        .any(|ancestor| ancestor.join(".git").exists() || ancestor.join(".orbit").exists())
}

/// Byte length of the parent spelling tempfile stores for `tempdir_in`.
///
/// tempfile 3.25.0 joins a relative base onto the current directory and does
/// not canonicalize it. `None` when that directory cannot be read, so a
/// relative parent is not treated as short.
#[cfg(unix)]
fn tempfile_parent_spelling_len(dir: &Path) -> Option<usize> {
    if dir.is_absolute() {
        Some(dir.as_os_str().len())
    } else {
        let cwd = std::env::current_dir().ok()?;
        Some(cwd.join(dir).as_os_str().len())
    }
}

/// The system temporary directory with every symlink resolved.
///
/// macOS points `TMPDIR` under `/var`, a symlink to `/private/var`, so a
/// `tempfile::tempdir()` root is spelled through a link. Orbit resolves
/// symlinks in the roots it is given (discovery lists a canonical directory and
/// reports canonical paths), so a fixture that compares those paths with the
/// spelled root, or hands a path to code that must see one physical spelling,
/// passes on Linux and fails on macOS. Create such a fixture's root with
/// `tempfile::tempdir_in(canonical_temp_dir())` instead of overriding `TMPDIR`
/// for the whole suite: fixtures that do not care keep the ordinary root, so a
/// symlinked ancestor keeps being exercised where it should be.
pub fn canonical_temp_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir();
    std::fs::canonicalize(&dir).unwrap_or(dir)
}

/// A parent for the root of a fixture that seeds thousands of durable writes.
///
/// Every task write fsyncs its files and their directory. On a tmpfs temp
/// directory that costs nothing. A managed executor points `TMPDIR` at
/// its scratch directory inside the checkout, though, and there a disk under a
/// busy build host took over a second per fsync: a 4,000-task seed that runs
/// in 10 s on tmpfs reached 185 tasks in 270 s (ORB-14818). On Linux this is
/// the system temp directory when it is a tmpfs, else the first writable tmpfs
/// of `/dev/shm` and `/tmp`, else the system temp directory. Create the root
/// with `tempfile::tempdir_in(bulk_write_temp_dir())`.
pub fn bulk_write_temp_dir() -> std::path::PathBuf {
    let default = std::env::temp_dir();
    #[cfg(target_os = "linux")]
    {
        let tmpfs = |dir: &std::path::Path| {
            use std::os::unix::ffi::OsStrExt;
            let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
                return false;
            };
            let mut stat = std::mem::MaybeUninit::<libc::statfs>::zeroed();
            // Safety: `statfs` reads the NUL-terminated path and fills only
            // the struct it is handed.
            if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
                return false;
            }
            // Safety: a zero return means the kernel filled `stat`.
            unsafe { stat.assume_init() }.f_type == libc::TMPFS_MAGIC
        };
        // A sandbox may mount a directory it does not let this process write.
        if !tmpfs(&default) {
            let candidates = ["/dev/shm", "/tmp"].map(std::path::PathBuf::from);
            if let Some(dir) = candidates
                .into_iter()
                .find(|dir| tmpfs(dir) && is_writable_dir(dir))
            {
                return dir;
            }
        }
    }
    default
}

/// A temporary parent directory short enough for a `tempfile::tempdir_in` child to bind a Unix
/// socket at `relative_path` without overflowing `SUN_LEN`.
///
/// Returns `std::env::temp_dir()` when it already fits; otherwise falls back to a writable
/// system scratch directory such as `/tmp`.
///
/// Both the spelling tempfile stores and the resolved (canonicalized) length
/// must fit. A direct bind uses the stored spelling. tempfile prefixes a
/// relative base with the current directory and keeps the alias, so a short
/// relative `TMPDIR` under a deep working directory is a long absolute path
/// even when its canonical target is short. The plugin broker canonicalizes
/// its root before checking the socket length, so a short absolute alias of a
/// long directory is refused on the resolved length as well (ORB-39585).
#[must_use]
pub fn short_socket_temp_dir(relative_path: &str) -> PathBuf {
    let default = std::env::temp_dir();
    #[cfg(unix)]
    {
        // Account for `/<TempDir 10 chars>/<relative_path>` plus trailing NUL.
        let fits = |dir: &Path| {
            let Some(spelled) = tempfile_parent_spelling_len(dir) else {
                return false;
            };
            let resolved =
                std::fs::canonicalize(dir).map_or(spelled, |path| path.as_os_str().len());
            spelled
                .max(resolved)
                .saturating_add(12)
                .saturating_add(relative_path.len())
                <= MAX_SOCKET_PATH_BYTES
        };
        if fits(&default) {
            return default;
        }
        let candidates = ["/tmp", "/var/tmp"].map(PathBuf::from);
        if let Some(dir) = candidates
            .into_iter()
            .find(|dir| fits(dir) && is_writable_dir(dir))
        {
            return dir;
        }
    }
    #[cfg(not(unix))]
    let _ = relative_path;
    default
}

/// A temporary parent directory outside any enclosing `.git` or `.orbit` checkout.
///
/// When `TMPDIR` points inside a checkout (for example under `.orbit/tmp/`), directory-walk tests
/// that expect an unbound working directory would otherwise climb into that enclosing checkout.
/// Returns `std::env::temp_dir()` unless an ancestor contains `.git` or `.orbit`.
#[must_use]
pub fn unenclosed_temp_dir() -> PathBuf {
    let default = std::env::temp_dir();
    #[cfg(unix)]
    {
        if !is_enclosed_checkout(&default) {
            return default;
        }
        let candidates = ["/tmp", "/var/tmp"].map(PathBuf::from);
        if let Some(dir) = candidates
            .into_iter()
            .find(|dir| !is_enclosed_checkout(dir) && is_writable_dir(dir))
        {
            return dir;
        }
    }
    default
}
