use orbit_common::OrbitError;
use orbit_common::fs::io::{
    FileLockOptions, PrivateFilePathRefusal, ReportScopedFileLockGuard,
    acquire_exclusive_file_lock_with_report_scope, atomic_write_private_text_no_follow,
    create_private_dir_all, open_read_only_no_follow, private_file_path_refusal,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::registration::ChannelRegistration;
use crate::runtime::Base;
use crate::runtime::plugin::paths::decision_channel_store_dir;
use crate::runtime::plugin::sandbox_mask::{decision_channel_store_masked, not_visible};

const STORE_FILE: &str = "channels.json";

const STORE_SCHEMA_VERSION: u32 = 1;

#[cfg(feature = "test-support")]
type StoreWriteHook = std::cell::RefCell<Option<Box<dyn FnOnce(&Path)>>>;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct ChannelStoreFile {
    schema_version: u32,
    #[serde(default)]
    pub(super) channels: BTreeMap<String, ChannelRegistration>,
}

#[cfg(feature = "test-support")]
thread_local! {
    static STORE_WRITE_HOOK: StoreWriteHook = const { std::cell::RefCell::new(None) };
    static WITHOUT_OWNER_ONLY_FILES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this platform restricts the store's files to their owner.
pub(super) fn owner_only_files() -> bool {
    #[cfg(feature = "test-support")]
    if WITHOUT_OWNER_ONLY_FILES.get() {
        return false;
    }
    cfg!(unix)
}

/// Run `operation` as on a platform that cannot restrict a file to its owner.
#[cfg(feature = "test-support")]
pub fn without_owner_only_channel_files<T>(operation: impl FnOnce() -> T) -> T {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            WITHOUT_OWNER_ONLY_FILES.set(false);
        }
    }
    WITHOUT_OWNER_ONLY_FILES.set(true);
    let _restore = Restore;
    operation()
}

/// Refuse to make a channel key that could not be stored privately. Call it
/// before the store lock, which creates the directory and a lock file.
pub(super) fn refuse_unprotected_key() -> Result<(), OrbitError> {
    if owner_only_files() {
        return Ok(());
    }
    Err(OrbitError::PolicyDenied(
        "decision channel keys cannot be stored on Windows yet because Orbit cannot restrict the \
         file to its owner there"
            .to_string(),
    ))
}

/// Refuse to save `store` again while it holds a key that the new file could
/// not protect. A revoked registration keeps its key.
pub(super) fn refuse_unprotected_rewrite(
    rt: &Base,
    store: &ChannelStoreFile,
) -> Result<(), OrbitError> {
    if owner_only_files() || store.channels.is_empty() {
        return Ok(());
    }
    let path = decision_channel_store_dir(&rt.global_root()).join(STORE_FILE);
    Err(OrbitError::PolicyDenied(format!(
        "nothing was changed: saving the decision channels again is not possible on Windows yet \
         because Orbit cannot restrict the file with their keys to its owner there; to end every \
         channel, delete {}",
        path.display()
    )))
}

pub(super) fn decision_channel_store(rt: &Base) -> Result<ChannelStoreFile, OrbitError> {
    let Some((path, body)) = read_store_file(&rt.global_root(), STORE_FILE)? else {
        return Ok(empty_store());
    };
    serde_json::from_str(&body).map_err(|error| {
        OrbitError::Execution(format!(
            "decision channel store at {} is unreadable: {error}",
            path.display()
        ))
    })
}

pub(super) fn lock_decision_channel_store(
    rt: &Base,
) -> Result<ReportScopedFileLockGuard, OrbitError> {
    lock_store_file(&rt.global_root(), "channels.lock", "decision channels")
}

/// Callers hold `lock_decision_channel_store` across their whole
/// read-modify-write; this writer does not take it again.
pub(super) fn write_decision_channel_store(
    rt: &Base,
    store: &ChannelStoreFile,
) -> Result<(), OrbitError> {
    refuse_unprotected_rewrite(rt, store)?;
    let body = serde_json::to_string(store)
        .map_err(|error| OrbitError::Execution(format!("serialize decision channels: {error}")))?;
    write_store_file(&rt.global_root(), STORE_FILE, &body)
}

/// Read one file of the private store directory under `global_root`, or
/// `None` when it (or the directory) does not exist yet. A masked store is
/// refused rather than read as empty.
pub(super) fn read_store_file(
    global_root: &Path,
    file: &str,
) -> Result<Option<(PathBuf, String)>, OrbitError> {
    refuse_masked_store(global_root)?;
    let dir = decision_channel_store_dir(global_root);
    if !require_private_store_dir(&dir)? {
        return Ok(None);
    }
    let path = dir.join(file);
    match read_private_store_file(&path) {
        Ok(body) => Ok(Some((path, body))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(map_store_read_error(&path, error)),
    }
}

fn map_store_read_error(path: &Path, error: std::io::Error) -> OrbitError {
    match error.kind() {
        // A plugin child's sandbox denies the store's contents.
        std::io::ErrorKind::PermissionDenied => not_visible("the decision channel store"),
        std::io::ErrorKind::InvalidInput => unsafe_store(path, &error.to_string()),
        _ => OrbitError::Io(format!("read {}: {error}", path.display())),
    }
}

/// The path of one database of the private store directory under
/// `global_root`, or `None` when it (or the directory) does not exist yet. A
/// masked store, a link, and a file another user owns or can read are
/// refused.
pub(super) fn private_store_file(
    global_root: &Path,
    file: &str,
) -> Result<Option<PathBuf>, OrbitError> {
    refuse_masked_store(global_root)?;
    let dir = decision_channel_store_dir(global_root);
    if !require_private_store_dir(&dir)? {
        return Ok(None);
    }
    let path = dir.join(file);
    match open_private_store_file(&path) {
        Ok(_) => Ok(Some(path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(map_store_read_error(&path, error)),
    }
}

/// Create the private store directory under `global_root` if it is missing.
pub(super) fn create_private_store_dir(global_root: &Path) -> Result<PathBuf, OrbitError> {
    let dir = decision_channel_store_dir(global_root);
    create_private_dir_all(&dir)
        .map_err(|error| OrbitError::Io(format!("create {}: {error}", dir.display())))?;
    Ok(dir)
}

/// Take the exclusive lock `lock_file` of the private store directory.
pub(super) fn lock_store_file(
    global_root: &Path,
    lock_file: &str,
    label: &str,
) -> Result<ReportScopedFileLockGuard, OrbitError> {
    refuse_masked_store(global_root)?;
    let dir = decision_channel_store_dir(global_root);
    require_private_store_dir(&dir)?;
    let lock_path = dir.join(lock_file);
    acquire_exclusive_file_lock_with_report_scope(&lock_path, label, FileLockOptions::default())
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::PermissionDenied => not_visible("the decision channel store"),
            _ => OrbitError::Io(format!("lock {}: {error}", lock_path.display())),
        })
}

/// Replace one file of the private store directory atomically and durably:
/// stage an owner-only file beside it (refusing a symlinked destination leaf),
/// rename it over, then sync the directory. Callers hold the file's lock
/// across their read-modify-write.
pub(super) fn write_store_file(
    global_root: &Path,
    file: &str,
    body: &str,
) -> Result<(), OrbitError> {
    let path = create_private_store_dir(global_root)?.join(file);
    #[cfg(feature = "test-support")]
    run_store_write_hook(&path);
    atomic_write_private_text_no_follow(&path, body)
        .map_err(|error| map_store_write_error(&path, error))
}

fn map_store_write_error(path: &Path, error: std::io::Error) -> OrbitError {
    if private_file_path_refusal(&error) == Some(PrivateFilePathRefusal::Symlink) {
        return unsafe_store(path, "is a symlink");
    }
    OrbitError::Io(format!("write {}: {error}", path.display()))
}

#[cfg(feature = "test-support")]
fn run_store_write_hook(path: &Path) {
    let hook = STORE_WRITE_HOOK.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook(path);
    }
}

/// Run `operation` with `hook` invoked once, on this thread, immediately
/// before staging a decision-channel store file write.
#[cfg(feature = "test-support")]
pub fn with_decision_channel_store_write_hook<T>(
    hook: impl FnOnce(&Path) + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            STORE_WRITE_HOOK.with(|slot| *slot.borrow_mut() = None);
        }
    }
    STORE_WRITE_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    let _clear = Clear;
    operation()
}

/// Inside an agent sandbox the store is masked; reading the sentinel as an
/// empty store would turn every channel into "not registered" and every
/// apply tool into "not allowed" for the wrong reason.
fn refuse_masked_store(global_root: &Path) -> Result<(), OrbitError> {
    if decision_channel_store_masked(global_root) {
        return Err(not_visible("the decision channel store"));
    }
    Ok(())
}

fn empty_store() -> ChannelStoreFile {
    ChannelStoreFile {
        schema_version: STORE_SCHEMA_VERSION,
        channels: BTreeMap::new(),
    }
}

/// The store holds channel keys, so an existing path that is not the running
/// user's private state is refused before any key is parsed. The reason names
/// the path and the metadata fault, never file contents.
fn unsafe_store(path: &Path, why: &str) -> OrbitError {
    OrbitError::PolicyDenied(format!(
        "refusing the decision channel store: {} {why}",
        path.display()
    ))
}

/// Refuse a store directory that is a link, not a directory, owned by another
/// user or open to group or world. `Ok(false)` means it does not exist yet.
#[cfg(unix)]
fn require_private_store_dir(dir: &Path) -> Result<bool, OrbitError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let metadata = match std::fs::symlink_metadata(dir) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(not_visible("the decision channel store"));
        }
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "inspect {}: {error}",
                dir.display()
            )));
        }
    };
    if metadata.file_type().is_symlink() {
        return Err(unsafe_store(dir, "is a symlink"));
    }
    if !metadata.is_dir() {
        return Err(unsafe_store(dir, "is not a directory"));
    }
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err(unsafe_store(dir, "is owned by another user"));
    }
    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(unsafe_store(
            dir,
            &format!("has mode {mode:03o}; it must be 0700"),
        ));
    }
    Ok(true)
}

#[cfg(not(unix))]
fn require_private_store_dir(dir: &Path) -> Result<bool, OrbitError> {
    Ok(dir.exists())
}

/// Read the state file once its handle is checked.
fn read_private_store_file(path: &Path) -> std::io::Result<String> {
    let mut body = String::new();
    open_private_store_file(path)?.read_to_string(&mut body)?;
    Ok(body)
}

/// Open a state file without following a link and check the opened handle's
/// type, owner and mode. Unsafe metadata comes back as `InvalidInput`
/// carrying the reason.
fn open_private_store_file(path: &Path) -> std::io::Result<std::fs::File> {
    let invalid = |why: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, why);
    let linked = std::fs::symlink_metadata(path)?;
    if linked.file_type().is_symlink() {
        return Err(invalid("is a symlink".to_string()));
    }
    if !linked.is_file() {
        return Err(invalid("is not a regular file".to_string()));
    }
    let file = open_read_only_no_follow(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(invalid("is not a regular file".to_string()));
        }
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if metadata.uid() != unsafe { libc::geteuid() } {
            return Err(invalid("is owned by another user".to_string()));
        }
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(invalid(format!("has mode {mode:03o}; it must be 0600")));
        }
    }
    Ok(file)
}
