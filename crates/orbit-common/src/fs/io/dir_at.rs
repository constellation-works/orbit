//! Descriptor-relative directory operations.
//!
//! This is the one Unix home for `openat`, `fstatat` with
//! `AT_SYMLINK_NOFOLLOW`, `fstat`, `unlinkat`, and directory entry reads
//! (`fdopendir`, `readdir`, `closedir`, and the thread-local errno slot
//! `__errno_location` / `__error`). It replaces the copied `DirectoryStream`
//! and `DirStream` wrappers.
//!
//! Callers keep their own flags and policy: which directories may be opened,
//! whether a symlink is a hard error or a permitted system root, identity
//! checks, and permission restoration. An open follows no symlink only when
//! the caller passes `O_NOFOLLOW`. [`fstat_at_no_follow`] always stats the
//! entry itself. [`unlink_at`] removes a symlink, never its target.

use std::ffi::{CStr, CString};
use std::fmt;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};

/// `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`.
const DIR_NOFOLLOW_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// Why [`read_dir_entry_names`] failed.
///
/// Duplicating the directory descriptor and reading its entries fail
/// separately, so a caller can keep the wording it already shows for each.
#[derive(Debug)]
pub enum DirEntryReadError {
    /// `F_DUPFD_CLOEXEC` failed. The caller's descriptor is unchanged.
    Duplicate(io::Error),
    /// Opening the entry stream or reading an entry failed.
    Read(io::Error),
}

impl fmt::Display for DirEntryReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Duplicate(error) | Self::Read(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for DirEntryReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Duplicate(error) | Self::Read(error) => Some(error),
        }
    }
}

/// A `DIR*` owned by this value and closed when it is dropped.
///
/// The stream is not shared across threads. `readdir` updates this one
/// `DIR`, and the names it returns are copied before the next read.
pub struct DirectoryStream {
    dir: *mut libc::DIR,
}

impl DirectoryStream {
    /// Take ownership of `fd` with `fdopendir`.
    ///
    /// On success the stream closes `fd` when dropped. On failure `fd` is
    /// closed here and the error is the one `fdopendir` set.
    pub fn from_owned_fd(fd: OwnedFd) -> io::Result<Self> {
        let raw = fd.into_raw_fd();
        // SAFETY: `raw` is a newly owned descriptor. On success `fdopendir`
        // takes it. On failure the caller still owns it, so it is closed below.
        let dir = unsafe { libc::fdopendir(raw) };
        if dir.is_null() {
            let error = io::Error::last_os_error();
            // SAFETY: `fdopendir` failed, so `raw` is still this caller's to close.
            unsafe { libc::close(raw) };
            return Err(error);
        }
        Ok(Self { dir })
    }

    /// Entry names other than `.` and `..`, in directory order.
    pub fn read_entry_names(&mut self) -> io::Result<Vec<CString>> {
        self.read_entry_names_before(|_| None)
    }

    /// Like [`Self::read_entry_names`].
    ///
    /// `before_read` receives how many names have already been kept. When it
    /// returns `Some(errno)`, that read fails with `errno` and `readdir` is
    /// not called. Artifact-repair tests use this to inject a failure after
    /// a chosen number of entries. The count excludes `.` and `..`.
    pub fn read_entry_names_before(
        &mut self,
        mut before_read: impl FnMut(usize) -> Option<libc::c_int>,
    ) -> io::Result<Vec<CString>> {
        let mut names = Vec::new();
        loop {
            if let Some(code) = before_read(names.len()) {
                return Err(io::Error::from_raw_os_error(code));
            }
            // SAFETY: `self.dir` is a live `DIR*` owned by this stream. Errno
            // is this thread's. The name is copied before the next `readdir`
            // invalidates the returned pointer.
            let entry = unsafe {
                *errno_location() = 0;
                libc::readdir(self.dir)
            };
            if entry.is_null() {
                // SAFETY: `errno_location` points at this thread's errno slot,
                // cleared before this `readdir` and read before any other call.
                let code = unsafe { *errno_location() };
                return if code == 0 {
                    Ok(names)
                } else {
                    Err(io::Error::from_raw_os_error(code))
                };
            }
            // SAFETY: a non-null `readdir` result has a NUL-terminated `d_name`
            // that stays valid until the next read on this stream.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if name != c"." && name != c".." {
                names.push(name.to_owned());
            }
        }
    }
}

impl Drop for DirectoryStream {
    fn drop(&mut self) {
        // SAFETY: `fdopendir` created this stream and it is closed only here.
        unsafe { libc::closedir(self.dir) };
    }
}

/// Open `name` relative to `parent` (`AT_FDCWD` or a live descriptor).
///
/// `flags` are the caller's, unchanged. Pass `O_NOFOLLOW` to refuse a
/// symlink. Pass `O_DIRECTORY` when the entry must be a directory.
pub fn open_at(parent: RawFd, name: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: `name` is NUL-terminated and `parent` is `AT_FDCWD` or a live
    // descriptor. A non-negative result is a new descriptor owned by the caller.
    let fd = unsafe { libc::openat(parent, name.as_ptr(), flags) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: `openat` returned a new descriptor with no other owner.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

/// Open one directory entry without following a symlink.
///
/// The flags are `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`. A symlink
/// is not followed: the open fails instead of returning the link or its target.
pub fn open_dir_no_follow(parent: RawFd, name: &CStr) -> io::Result<OwnedFd> {
    open_at(parent, name, DIR_NOFOLLOW_FLAGS)
}

/// `fstatat` of one entry, including when that entry is a symlink.
pub fn fstat_at_no_follow(parent: RawFd, name: &CStr) -> io::Result<libc::stat> {
    let mut metadata = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `parent` is live, `name` is NUL-terminated, and `fstatat` writes
    // `metadata` only on success. `AT_SYMLINK_NOFOLLOW` stats a link itself.
    if unsafe {
        libc::fstatat(
            parent,
            name.as_ptr(),
            metadata.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstatat` succeeded and initialized `metadata`.
    Ok(unsafe { metadata.assume_init() })
}

/// `fstat` of a live descriptor.
pub fn fstat_fd(fd: RawFd) -> io::Result<libc::stat> {
    let mut metadata = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is live and `fstat` writes `metadata` only on success.
    if unsafe { libc::fstat(fd, metadata.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstat` succeeded and initialized `metadata`.
    Ok(unsafe { metadata.assume_init() })
}

/// `unlinkat` of one entry of `parent`.
///
/// `flags` is `0` or `AT_REMOVEDIR`. A symlink is removed itself, never followed.
pub fn unlink_at(parent: RawFd, name: &CStr, flags: libc::c_int) -> io::Result<()> {
    // SAFETY: `unlinkat` addresses one entry of a live parent descriptor and
    // removes a symlink itself, never its target.
    if unsafe { libc::unlinkat(parent, name.as_ptr(), flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Open `name` under `parent` with `flags` and read its entry names.
///
/// The opened descriptor has its own offset, so `parent`'s offset is left
/// unchanged. `.` and `..` are omitted. Directory order is preserved.
pub fn read_dir_names_at(
    parent: RawFd,
    name: &CStr,
    flags: libc::c_int,
) -> io::Result<Vec<CString>> {
    let fd = open_at(parent, name, flags)?;
    let mut stream = DirectoryStream::from_owned_fd(fd)?;
    stream.read_entry_names()
}

/// Entry names of `dir` other than `.` and `..`, in directory order.
///
/// The read duplicates `dir` with `F_DUPFD_CLOEXEC` and rewinds that
/// duplicate. The duplicate shares `dir`'s open-file offset, so the rewind
/// also sets `dir`'s offset to zero. A caller that must leave the original
/// offset alone opens `.` with [`open_at`] and reads that [`DirectoryStream`].
pub fn read_dir_entry_names(dir: &impl AsRawFd) -> Result<Vec<CString>, DirEntryReadError> {
    read_dir_entry_names_before(dir, |_| None)
}

/// [`read_dir_entry_names`] with the injection callback of
/// [`DirectoryStream::read_entry_names_before`].
pub fn read_dir_entry_names_before(
    dir: &impl AsRawFd,
    before_read: impl FnMut(usize) -> Option<libc::c_int>,
) -> Result<Vec<CString>, DirEntryReadError> {
    let owned = duplicate_directory_fd(dir)?;
    let mut stream = DirectoryStream::from_owned_fd(owned).map_err(DirEntryReadError::Read)?;
    stream
        .read_entry_names_before(before_read)
        .map_err(DirEntryReadError::Read)
}

/// `F_DUPFD_CLOEXEC` plus a rewind to the start of the directory.
///
/// A failed rewind is ignored, matching the callers this consolidates: the
/// following entry read reports its own error.
fn duplicate_directory_fd(dir: &impl AsRawFd) -> Result<OwnedFd, DirEntryReadError> {
    // SAFETY: `dir` is a live descriptor. A non-negative `F_DUPFD_CLOEXEC`
    // result is a new descriptor that shares `dir`'s open-file offset.
    let dup = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup < 0 {
        return Err(DirEntryReadError::Duplicate(io::Error::last_os_error()));
    }
    // SAFETY: `fcntl` just returned this descriptor and nothing else owns it.
    let owned = unsafe { OwnedFd::from_raw_fd(dup) };
    // SAFETY: `owned` is a live directory descriptor. `SEEK_SET` of 0 rewinds
    // the shared offset. The result is intentionally discarded.
    unsafe {
        libc::lseek(owned.as_raw_fd(), 0, libc::SEEK_SET);
    }
    Ok(owned)
}

#[cfg(target_os = "linux")]
fn errno_location() -> *mut libc::c_int {
    // SAFETY: libc returns this thread's errno storage.
    unsafe { libc::__errno_location() }
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
))]
fn errno_location() -> *mut libc::c_int {
    // SAFETY: libc returns this thread's errno storage.
    unsafe { libc::__error() }
}
