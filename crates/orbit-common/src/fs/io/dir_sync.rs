//! Making a published name durable: syncing the directory that holds it.
//!
//! A file's own sync covers its content. A new name, a rename or a removal is
//! a change to the directory, and this is the one place that opens a directory
//! to sync it.

#[cfg(unix)]
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use super::atomic::sync_file;

/// A directory held so that the names in it can be synced after they change.
///
/// Open it before publishing a name, so that a directory that cannot be opened
/// fails with nothing published.
///
/// What [`SyncDir::sync`] gives on each platform:
///
/// - **Linux**: `fsync` on the directory, which puts a name changed before the
///   call on stable storage.
/// - **macOS**: the same through `File::sync_all`, which is `F_FULLFSYNC`.
/// - **Windows**: **no durability**. The call returns `Ok` without syncing
///   anything, so a new name or a rename is not guaranteed to survive a crash
///   or power loss. Windows keeps file system metadata cached until the file
///   is flushed or written through
///   (<https://learn.microsoft.com/en-us/windows/win32/fileio/file-caching>),
///   and documents no way to flush a directory: `FlushFileBuffers` needs a
///   handle with write access and says nothing about directory handles
///   (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-flushfilebuffers>).
///
/// A test run that relaxes [`super::sync_file`] relaxes this sync too.
#[derive(Debug)]
pub struct SyncDir {
    #[cfg(unix)]
    dir: File,
}

impl SyncDir {
    /// Sync the directory. See [`SyncDir`] for what each platform guarantees:
    /// on Windows, nothing.
    pub fn sync(&self) -> io::Result<()> {
        #[cfg(unix)]
        return sync_file(&self.dir);
        #[cfg(not(unix))]
        return Ok(());
    }
}

/// A file that is in place under its name, in a directory that then could not
/// be synced.
#[derive(Debug, thiserror::Error)]
#[error("{} was written, but its directory could not be synced: {source}", .path.display())]
struct PublishedNotSynced {
    path: PathBuf,
    source: io::Error,
}

/// Open the directory at `path` for a later [`SyncDir::sync`].
#[cfg(unix)]
pub fn open_dir_for_sync(path: &Path) -> io::Result<SyncDir> {
    Ok(SyncDir {
        dir: File::open(path)?,
    })
}

/// Check that `path` is a directory. Windows has no directory to hold open:
/// see [`SyncDir`].
#[cfg(not(unix))]
pub fn open_dir_for_sync(path: &Path) -> io::Result<SyncDir> {
    if !std::fs::metadata(path)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("not a directory: {}", path.display()),
        ));
    }
    Ok(SyncDir {})
}

/// Open the directory at `path` and sync it. See [`SyncDir`] for what each
/// platform guarantees: on Windows, nothing.
pub fn sync_dir(path: &Path) -> io::Result<()> {
    open_dir_for_sync(path)?.sync()
}

/// The error for a sync that failed after `path` was published. It keeps the
/// sync's kind, so that a read-only or access denial is still classified as
/// one, but is never [`io::ErrorKind::AlreadyExists`].
pub(super) fn published_not_synced(path: PathBuf, source: io::Error) -> io::Error {
    let kind = match source.kind() {
        io::ErrorKind::AlreadyExists => io::ErrorKind::Other,
        kind => kind,
    };
    io::Error::new(kind, PublishedNotSynced { path, source })
}

/// Whether `error` reports a file that **was** published and only its
/// directory sync failed: the content is in place under its name, but the name
/// may not survive a crash. Any other error from the same write means that the
/// call published nothing.
pub fn is_published_not_synced(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<PublishedNotSynced>())
}
