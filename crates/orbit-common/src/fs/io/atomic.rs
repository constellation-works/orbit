use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::dir_sync::published_not_synced;
use super::{SyncDir, create_new_private_file, create_private_dir_all, open_dir_for_sync};
#[cfg(unix)]
use crate::fs::path;

/// Set to `1` to make durability syncs no-ops in a debug build's test run.
///
/// `.cargo/config.toml` sets it for every process Cargo launches, so test
/// binaries and the `orbit` children they spawn inherit it. On macOS each
/// sync is an `F_FULLFSYNC` that flushes the whole drive's write cache, and
/// concurrent suites queue behind each other's flushes. A test process loses
/// nothing by skipping them: only a power loss or kernel crash can observe a
/// missing sync. Release builds ignore the variable.
pub use crate::env_vars::ORBIT_TEST_RELAXED_DURABILITY as RELAXED_DURABILITY_ENV;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

static RELAXED_DURABILITY: OnceLock<bool> = OnceLock::new();

/// Live [`crate::test_env::require_durable_syncs`] guards. Any one of them
/// restores real syncs process-wide.
pub(crate) static DURABLE_SYNC_HOLDS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Durability syncs requested on this thread, relaxed or not.
    static DURABILITY_SYNCS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetLeafPolicy {
    AllowSymlink,
    RejectSymlink,
}

/// A staged write that can be committed or dropped. Useful when a caller
/// needs to perform additional validation between staging and commit.
///
/// Drop before `commit()` removes the temp file.
pub struct StagedTextFile {
    target_path: PathBuf,
    temp_path: PathBuf,
    parent_dir: Option<SyncDir>,
    sync_parent: bool,
    committed: bool,
}

impl StagedTextFile {
    /// Stage a durable write. `commit()` renames and syncs the parent dir,
    /// with the guarantee [`SyncDir`] gives on this platform.
    pub fn new(target_path: &Path, content: &str) -> io::Result<Self> {
        Self::new_internal(target_path, content.as_bytes(), true)
    }

    fn new_internal(target_path: &Path, content: &[u8], durable: bool) -> io::Result<Self> {
        Self::new_internal_with_permissions(
            target_path,
            content,
            durable,
            true,
            TargetLeafPolicy::AllowSymlink,
        )
    }

    fn new_internal_with_permissions(
        target_path: &Path,
        content: &[u8],
        durable: bool,
        preserve_existing_permissions: bool,
        leaf_policy: TargetLeafPolicy,
    ) -> io::Result<Self> {
        Self::stage_with(
            target_path,
            durable,
            preserve_existing_permissions,
            leaf_policy,
            |file| file.write_all(content),
        )
    }

    fn stage_with<F>(
        target_path: &Path,
        durable: bool,
        preserve_existing_permissions: bool,
        leaf_policy: TargetLeafPolicy,
        write: F,
    ) -> io::Result<Self>
    where
        F: FnOnce(&mut File) -> io::Result<()>,
    {
        let parent = target_path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("no parent dir for {}", target_path.display()),
            )
        })?;
        create_private_dir_all(parent)?;
        let canonical_target = validated_atomic_target_with_policy(target_path, leaf_policy)?;
        let canonical_parent = canonical_target.parent().ok_or_else(|| {
            io::Error::other("validated atomic target is missing its parent directory")
        })?;

        let temp_path = temp_path_for(&canonical_target);
        let mut file = create_new_private_file(&temp_path)?;
        let mut cleanup = TempFileCleanup::new(temp_path.clone());

        if preserve_existing_permissions && let Ok(metadata) = fs::metadata(&canonical_target) {
            fs::set_permissions(&temp_path, metadata.permissions())?;
        }

        write(&mut file)?;
        if durable {
            sync_file(&file)?;
        }
        drop(file);

        let parent_dir = durable
            .then(|| open_dir_for_sync(canonical_parent))
            .transpose()?;

        cleanup.disarm();

        Ok(Self {
            target_path: canonical_target,
            temp_path,
            parent_dir,
            sync_parent: durable,
            committed: false,
        })
    }

    /// Rename the staged file into place. A durable write can report a directory sync failure
    /// after the rename succeeded.
    pub fn commit(&mut self) -> io::Result<()> {
        #[cfg(feature = "test-support")]
        fail_staged_commit(&self.target_path, false)?;
        fs::rename(&self.temp_path, &self.target_path)?;
        self.committed = true;
        if self.sync_parent {
            let Some(parent_dir) = self.parent_dir.as_ref() else {
                return Err(io::Error::other(
                    "durable staged file is missing its parent directory handle",
                ));
            };
            #[cfg(feature = "test-support")]
            fail_staged_commit(&self.target_path, true)?;
            parent_dir.sync()?;
        }
        Ok(())
    }
}

impl Drop for StagedTextFile {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let _ = fs::remove_file(&self.temp_path);
    }
}

/// Removes a newly-created staging file if setup or writing fails before the
/// staged file can take ownership of cleanup.
struct TempFileCleanup {
    path: PathBuf,
    armed: bool,
}

impl TempFileCleanup {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileCleanup {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Inject a single staged publication failure on this thread for an exact target.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn fail_next_staged_commit(path: PathBuf, after_rename: bool) {
    STAGED_FAILURE.with(|slot| *slot.borrow_mut() = Some((path, after_rename)));
}

#[cfg(feature = "test-support")]
thread_local! {
    static STAGED_FAILURE: std::cell::RefCell<Option<(PathBuf, bool)>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(feature = "test-support")]
fn fail_staged_commit(path: &Path, after_rename: bool) -> io::Result<()> {
    STAGED_FAILURE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|(target, phase)| target == path && *phase == after_rename)
        {
            *slot = None;
            Err(io::Error::other("injected staged publication failure"))
        } else {
            Ok(())
        }
    })
}

/// Atomically write `content` to `path`, then sync the parent directory so
/// the rename survives a crash. Creates parent directories as needed. On
/// Windows the directory sync does nothing, so the rename is not guaranteed to
/// survive one: see [`SyncDir`].
pub fn atomic_write_text(path: &Path, content: &str) -> io::Result<()> {
    atomic_write_bytes(path, content.as_bytes())
}

/// Atomically write `content` bytes to `path`, then sync the parent directory
/// so the rename survives a crash. Creates parent directories as needed. On
/// Windows the rename has no such guarantee: see [`SyncDir`].
pub fn atomic_write_bytes(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut staged = StagedTextFile::new_internal(path, content, true)?;
    staged.commit()
}

/// Atomically write secret-bearing bytes to `path`. On Unix the file is `0o600`
/// even when it replaces a broader-mode file. Other platforms stage, sync and
/// rename the same way but apply no private mode, so the owner-only guarantee
/// is Unix-specific. Windows does not sync the parent: see [`SyncDir`].
pub fn atomic_write_private_bytes(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut staged = StagedTextFile::new_internal_with_permissions(
        path,
        content,
        true,
        false,
        TargetLeafPolicy::AllowSymlink,
    )?;
    staged.commit()
}

/// Atomically write secret-bearing text to `path`; see [`atomic_write_private_bytes`].
pub fn atomic_write_private_text(path: &Path, content: &str) -> io::Result<()> {
    atomic_write_private_bytes(path, content.as_bytes())
}

/// Atomically write secret-bearing bytes to `path`, refusing a destination
/// leaf that is already a symlink at staging time.
///
/// Behaves like [`atomic_write_private_bytes`] for absent targets and regular
/// files, and fails before creating a staging sibling when the resolved
/// destination leaf is a symlink (leaving the link and its referent intact).
pub fn atomic_write_private_bytes_no_follow(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut staged = StagedTextFile::new_internal_with_permissions(
        path,
        content,
        true,
        false,
        TargetLeafPolicy::RejectSymlink,
    )?;
    staged.commit()
}

/// Atomically write secret-bearing text to `path`, refusing a symlinked
/// destination leaf at staging time; see [`atomic_write_private_bytes_no_follow`].
pub fn atomic_write_private_text_no_follow(path: &Path, content: &str) -> io::Result<()> {
    atomic_write_private_bytes_no_follow(path, content.as_bytes())
}

/// Atomically save private text beneath a root using a relative directory.
/// Refuses symlinked directory components, traversal and non-file names.
pub fn write_private_text_beneath(
    root: &Path,
    directory: &Path,
    name: &str,
    content: &str,
) -> io::Result<()> {
    write_private_bytes_beneath(root, directory, name, content.as_bytes())
}

/// Atomically save private bytes beneath a root using a relative directory.
/// Refuses symlinked directory components, traversal and non-file names.
#[cfg(unix)]
pub fn write_private_bytes_beneath(
    root: &Path,
    directory: &Path,
    name: &str,
    content: &[u8],
) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    if !path::is_single_path_component(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "scratch artifact must be a single file name",
        ));
    }
    let name = CString::new(name).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "scratch artifact contains NUL")
    })?;
    let root = fs::canonicalize(root)?;
    let mut dir = File::open(root)?;
    for component in directory.components() {
        let std::path::Component::Normal(component) = component else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "directory must be relative and contain no traversal",
            ));
        };
        let name = CString::new(component.as_bytes()).map_err(io::Error::other)?;
        // SAFETY: dir and name remain valid for both calls; mkdirat creates no file through a link.
        let created = unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o700) };
        if created != 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error);
            }
        }
        // SAFETY: openat returns a new owned descriptor on success.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd is newly opened and owned by this File.
        dir = unsafe { File::from_raw_fd(fd) };
    }
    let serial = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = CString::new(format!(".orbit-scratch-{}-{serial}", std::process::id()))
        .map_err(io::Error::other)?;
    // SAFETY: dir and temp are valid; O_EXCL and O_NOFOLLOW prevent following a planted file.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            temp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    struct StagingCleanup<'a> {
        dir: &'a File,
        name: &'a std::ffi::CStr,
        armed: bool,
    }
    impl Drop for StagingCleanup<'_> {
        fn drop(&mut self) {
            if self.armed {
                // SAFETY: the directory and staging name outlive this guard.
                unsafe {
                    libc::unlinkat(self.dir.as_raw_fd(), self.name.as_ptr(), 0);
                }
            }
        }
    }
    let mut cleanup = StagingCleanup {
        dir: &dir,
        name: &temp,
        armed: true,
    };
    // SAFETY: fd is newly opened and owned by this File.
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(content)?;
    sync_file(&file)?;
    // renameat replaces a final symlink itself and never follows it.
    // SAFETY: both names and the held directory descriptor remain valid.
    if unsafe {
        libc::renameat(
            dir.as_raw_fd(),
            temp.as_ptr(),
            dir.as_raw_fd(),
            name.as_ptr(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    cleanup.armed = false;
    sync_file(&dir)
}

/// Fail closed where descriptor-relative scratch writes are unavailable.
#[cfg(not(unix))]
pub fn write_private_bytes_beneath(
    _root: &Path,
    _directory: &Path,
    _name: &str,
    _content: &[u8],
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "contained writes are unavailable on this platform",
    ))
}

/// Publish `content` at `path`, failing with
/// [`io::ErrorKind::AlreadyExists`] when it is already there.
///
/// The no-overwrite is the point: a caller that must not replace an existing
/// file gets that guarantee from the kernel rather than from a `path.exists()`
/// check something can win a race against. The content is staged in a private
/// sibling and synced before a hard link names it at `path`, so `path` never
/// holds less than all of `content`: a concurrent caller that gets
/// `AlreadyExists` reads the complete file, and an interrupted call leaves at
/// most a stray staging sibling. On Unix the file is `0o600` whatever the
/// ambient umask is, and parent directories this call creates are `0o700`.
/// Other platforms apply no private mode.
///
/// An error for which [`super::is_published_not_synced`] is true means that
/// `path` holds all of `content` but its directory could not be synced, so the
/// name may not survive a crash. Every other error means that this call
/// published nothing. On Windows the name is never synced: see [`SyncDir`].
pub fn write_new_private_text(path: &Path, content: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        create_private_dir_all(parent)?;
    }
    let target = validated_atomic_target(path)?;
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::other("validated atomic target is missing its parent"))?;
    let temp_path = temp_path_for(&target);
    let mut file = create_new_private_file(&temp_path)?;
    // Unlinks the staging name on every return, published or not.
    let _staging = TempFileCleanup::new(temp_path.clone());
    file.write_all(content.as_bytes())?;
    sync_file(&file)?;
    drop(file);
    // Held before the link, so that a directory that cannot be opened fails
    // with nothing published.
    let parent_dir = open_dir_for_sync(parent)?;
    fs::hard_link(&temp_path, &target)?;
    sync_new_name(&parent_dir, &target).map_err(|error| published_not_synced(target, error))
}

/// The sync that follows a publication at `_target`.
fn sync_new_name(parent_dir: &SyncDir, _target: &Path) -> io::Result<()> {
    #[cfg(feature = "test-support")]
    fail_staged_commit(_target, true)?;
    parent_dir.sync()
}

/// Atomically write `content` to `path` without fsyncing the parent.
/// Cheaper than [`atomic_write_text`] but post-crash the rename may be lost.
pub fn atomic_write_text_volatile(path: &Path, content: &str) -> io::Result<()> {
    let mut staged = StagedTextFile::new_internal(path, content.as_bytes(), false)?;
    staged.commit()
}

/// Resolve an atomic write target to a canonical parent and a single file
/// component.
///
/// The resolved parent becomes the containment root for the final rename.
/// Rejecting the dot components before creating a staging file also prevents a
/// path such as `parent/..` from being interpreted as the parent directory
/// itself.
fn validated_atomic_target(path: &Path) -> io::Result<PathBuf> {
    validated_atomic_target_with_policy(path, TargetLeafPolicy::AllowSymlink)
}

fn validated_atomic_target_with_policy(
    path: &Path,
    leaf_policy: TargetLeafPolicy,
) -> io::Result<PathBuf> {
    let Some(file_name) = path.file_name() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("atomic write path has no file name: {}", path.display()),
        ));
    };
    if file_name == "." || file_name == ".." {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("atomic write path must name a file: {}", path.display()),
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("no parent dir for {}", path.display()),
        )
    })?;
    let parent_for_resolution = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let canonical_parent = fs::canonicalize(parent_for_resolution)?;
    let canonical_target = canonical_parent.join(file_name);
    if !canonical_target.starts_with(&canonical_parent) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("atomic write target escapes its parent: {}", path.display()),
        ));
    }
    if leaf_policy == TargetLeafPolicy::RejectSymlink {
        match fs::symlink_metadata(&canonical_target) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(super::private::private_file_path_refusal_error(
                    path,
                    super::private::PrivateFilePathRefusal::Symlink,
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }

    Ok(canonical_target)
}

fn temp_path_for(target_path: &Path) -> PathBuf {
    let file_name = target_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("orbit");
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_name = format!(".{file_name}.{pid}.{nanos}.{counter}.tmp");
    target_path.with_file_name(temp_name)
}

// ---------------------------------------------------------------------------
// Durability syncs
// ---------------------------------------------------------------------------

/// Whether a [`RELAXED_DURABILITY_ENV`] value relaxes durability in a build
/// that does (`debug_build`) or does not carry debug assertions.
///
/// Only an exact `1` in a debug build relaxes, so a release or installed
/// binary always syncs whatever its environment says.
#[doc(hidden)]
pub fn relaxed_durability_requested(value: Option<&OsStr>, debug_build: bool) -> bool {
    debug_build && value == Some(OsStr::new("1"))
}

/// Set the existing process-wide durability policy at application startup.
pub fn init_durability(_env: &crate::Env) {
    #[cfg(debug_assertions)]
    {
        let relaxed = relaxed_durability_requested(_env.orbit_test_relaxed_durability(), true);
        let _ = RELAXED_DURABILITY.set(relaxed);
    }
}

/// Whether durability syncs are currently skipped.
pub fn durability_syncs_relaxed() -> bool {
    #[cfg(all(debug_assertions, any(test, feature = "test-support")))]
    if RELAXED_DURABILITY.get().is_none() {
        // Unit tests and test-support harnesses do not run Orbit's main.
        init_durability(&crate::Env::capture());
    }
    RELAXED_DURABILITY.get().copied().unwrap_or(false)
        && DURABLE_SYNC_HOLDS.load(Ordering::SeqCst) == 0
}

/// How many durability syncs ([`sync_file`], [`sync_file_data`]) this thread
/// has requested, counting those a relaxed test run skips. A caller compares
/// two readings to bound the syncs a section of its own code performs.
pub fn durability_syncs_requested() -> u64 {
    DURABILITY_SYNCS.with(std::cell::Cell::get)
}

fn count_durability_sync() {
    DURABILITY_SYNCS.with(|syncs| syncs.set(syncs.get() + 1));
}

/// Flush `file`'s data and metadata to stable storage (`File::sync_all`).
///
/// Every durability sync in Orbit goes through here or [`sync_file_data`];
/// clippy's `disallowed-methods` rejects direct calls in production code. In a
/// relaxed test run ([`RELAXED_DURABILITY_ENV`]) it returns `Ok` without
/// syncing.
#[allow(
    clippy::disallowed_methods,
    reason = "the single durability-sync site; callers route through it so test runs can relax it"
)]
pub fn sync_file(file: &File) -> io::Result<()> {
    count_durability_sync();
    if durability_syncs_relaxed() {
        return Ok(());
    }
    file.sync_all()
}

/// Flush `file`'s data to stable storage (`File::sync_data`), relaxed in test
/// runs like [`sync_file`].
#[allow(
    clippy::disallowed_methods,
    reason = "the single durability-sync site; callers route through it so test runs can relax it"
)]
pub fn sync_file_data(file: &File) -> io::Result<()> {
    count_durability_sync();
    if durability_syncs_relaxed() {
        return Ok(());
    }
    file.sync_data()
}

/// The SQLite `synchronous` level to set where a store wants `durable`
/// (`"NORMAL"` or `"FULL"`): `"OFF"` in a relaxed test run, else `durable`.
///
/// Every `synchronous` pragma takes its level from here;
/// `scripts/architecture/check-durability-syncs.py` rejects one that does not.
pub fn sqlite_synchronous(durable: &'static str) -> &'static str {
    if durability_syncs_relaxed() {
        "OFF"
    } else {
        durable
    }
}

// ---------------------------------------------------------------------------
// Filesystem helpers beyond atomic write
// ---------------------------------------------------------------------------
/// Removes `path` if it exists, tolerating missing paths. Symlinks are
/// unlinked without following; directories are removed recursively.
pub fn remove_path_if_exists(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };

    if metadata.file_type().is_symlink() {
        fs::remove_file(path)
    } else if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Writes `content` to `path`, creating parent directories as needed. Not
/// atomic — for crash-safe writes use [`atomic_write_text`].
#[allow(
    clippy::disallowed_methods,
    reason = "this compatibility helper deliberately promises non-atomic writes; durable replacements use atomic_write_text"
)]
pub fn write_text_with_parent(path: &Path, content: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        create_private_dir_all(parent)?;
    }
    fs::write(path, content)
}
