//! Descriptor-relative `O_NOFOLLOW` traversal and no-replace publication.

use orbit_common::OrbitError;
use orbit_common::fs::io::sync_file;
use std::ffi::{CStr, CString, OsStr};
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;

use super::{BlobReadError, split_relative_blob_components};
#[cfg(test)]
use super::{restored_blob_publish_hook, restored_blob_published_hook};

pub(super) static RESTORE_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) struct UnlinkTempGuard<'a> {
    dir_fd: &'a OwnedFd,
    name: CString,
    armed: bool,
}

impl<'a> UnlinkTempGuard<'a> {
    pub(super) fn new(dir_fd: &'a OwnedFd, name: CString) -> Self {
        Self {
            dir_fd,
            name,
            armed: true,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for UnlinkTempGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: `dir_fd` outlives this guard and `name` is a NUL-terminated CString.
            unsafe {
                let _ = libc::unlinkat(self.dir_fd.as_raw_fd(), self.name.as_ptr(), 0);
            }
        }
    }
}

pub(super) fn os_str_to_cstring(name: &OsStr, blob: &str) -> Result<CString, BlobReadError> {
    CString::new(name.as_bytes()).map_err(|_| BlobReadError::OutsideRoot(blob.to_owned()))
}

pub(super) fn is_eloop(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(libc::ELOOP)
}

pub(super) fn is_enotdir(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(libc::ENOTDIR)
}

pub(super) fn open_root_dir_no_follow(path: &Path) -> std::io::Result<OwnedFd> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `c_path` is a valid NUL-terminated CString.
    let fd = unsafe { libc::open(c_path.as_ptr(), flags) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a newly opened descriptor owned by this function.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(super) fn open_dir_at_no_follow(dir: &OwnedFd, name: &CStr) -> std::io::Result<OwnedFd> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `dir` is an open directory fd and `name` is a valid NUL-terminated CStr.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a newly opened descriptor owned by this function.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(super) fn fstat_at_no_follow(dir: &OwnedFd, name: &CStr) -> std::io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `dir` is open, `name` is NUL-terminated, `stat` is valid writable memory.
    let rc = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fstatat` succeeded and initialized `stat`.
    Ok(unsafe { stat.assume_init() })
}

pub(super) fn fsync_fd(fd: &OwnedFd, target: &Path) -> Result<(), BlobReadError> {
    // SAFETY: `fd` is an open file/directory descriptor.
    let rc = unsafe { libc::fsync(fd.as_raw_fd()) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(OrbitError::from_write_io(target, err).into());
    }
    Ok(())
}

pub(super) fn read_contained_artifact_blob_fd(
    artifacts_root: &Path,
    blob: &str,
) -> Result<Option<Vec<u8>>, BlobReadError> {
    let components = split_relative_blob_components(blob)?;
    let (leaf_name, dir_names) = components
        .split_last()
        .ok_or_else(|| BlobReadError::OutsideRoot(blob.to_owned()))?;

    let mut dir_fd = match open_root_dir_no_follow(artifacts_root) {
        Ok(fd) => fd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) if is_eloop(&err) => return Err(BlobReadError::OutsideRoot(blob.to_owned())),
        Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
    };

    for dir_name in dir_names {
        let c_name = os_str_to_cstring(dir_name, blob)?;
        dir_fd = match open_dir_at_no_follow(&dir_fd, &c_name) {
            Ok(fd) => fd,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) if is_eloop(&err) => {
                return Err(BlobReadError::OutsideRoot(blob.to_owned()));
            }
            Err(err) if is_enotdir(&err) => {
                // On macOS/Linux, `openat(..., O_DIRECTORY | O_NOFOLLOW)` can return
                // `ENOTDIR` on a symlink when `O_DIRECTORY` is evaluated before `O_NOFOLLOW`.
                // Disambiguate via `fstatat(..., AT_SYMLINK_NOFOLLOW)` on the same pinned fd.
                if let Ok(st) = fstat_at_no_follow(&dir_fd, &c_name)
                    && (st.st_mode & libc::S_IFMT) == libc::S_IFLNK
                {
                    return Err(BlobReadError::OutsideRoot(blob.to_owned()));
                }
                return Err(OrbitError::Io(err.to_string()).into());
            }
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        };
    }

    let leaf_c = os_str_to_cstring(leaf_name, blob)?;
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
    // SAFETY: `dir_fd` is an open directory fd and `leaf_c` is a valid CString.
    let leaf_fd = unsafe { libc::openat(dir_fd.as_raw_fd(), leaf_c.as_ptr(), flags) };
    if leaf_fd < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::NotFound {
            return Ok(None);
        }
        if is_eloop(&err) {
            return Err(BlobReadError::OutsideRoot(blob.to_owned()));
        }
        return Err(OrbitError::Io(err.to_string()).into());
    }
    // SAFETY: `leaf_fd` is a newly opened descriptor owned by this `File`.
    let mut file = unsafe { fs::File::from_raw_fd(leaf_fd) };
    let metadata = file
        .metadata()
        .map_err(|err| OrbitError::Io(err.to_string()))?;
    if metadata.file_type().is_symlink() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    if !metadata.is_file() {
        return Err(OrbitError::Io(format!("artifact blob '{blob}' is not a regular file")).into());
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|err| OrbitError::Io(err.to_string()))?;
    Ok(Some(bytes))
}

pub(super) fn write_contained_restored_artifact_blob_fd(
    artifacts_root: &Path,
    blob: &str,
    bytes: &[u8],
    receipt: &str,
) -> Result<PathBuf, BlobReadError> {
    let components = split_relative_blob_components(blob)?;
    let (leaf_name, dir_names) = components
        .split_last()
        .ok_or_else(|| BlobReadError::OutsideRoot(blob.to_owned()))?;

    let mut dir_fd = match open_root_dir_no_follow(artifacts_root) {
        Ok(fd) => fd,
        Err(err) if is_eloop(&err) => return Err(BlobReadError::OutsideRoot(blob.to_owned())),
        Err(err) if is_enotdir(&err) => {
            if fs::symlink_metadata(artifacts_root).is_ok_and(|meta| meta.file_type().is_symlink())
            {
                return Err(BlobReadError::OutsideRoot(blob.to_owned()));
            }
            return Err(OrbitError::Io(err.to_string()).into());
        }
        Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
    };

    for dir_name in dir_names {
        let c_name = os_str_to_cstring(dir_name, blob)?;
        dir_fd = match open_dir_at_no_follow(&dir_fd, &c_name) {
            Ok(fd) => fd,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // Create owner-only subdirectory strictly relative to the pinned parent fd.
                // SAFETY: `dir_fd` is open and `c_name` is NUL-terminated.
                let rc = unsafe { libc::mkdirat(dir_fd.as_raw_fd(), c_name.as_ptr(), 0o700) };
                if rc != 0 {
                    let mk_err = std::io::Error::last_os_error();
                    if mk_err.kind() != std::io::ErrorKind::AlreadyExists {
                        return Err(OrbitError::from_write_io(artifacts_root, mk_err).into());
                    }
                }
                fsync_fd(&dir_fd, artifacts_root)?;
                match open_dir_at_no_follow(&dir_fd, &c_name) {
                    Ok(fd) => fd,
                    Err(open_err) if is_eloop(&open_err) => {
                        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
                    }
                    Err(open_err) if is_enotdir(&open_err) => {
                        if let Ok(st) = fstat_at_no_follow(&dir_fd, &c_name)
                            && (st.st_mode & libc::S_IFMT) == libc::S_IFLNK
                        {
                            return Err(BlobReadError::OutsideRoot(blob.to_owned()));
                        }
                        return Err(OrbitError::Io(open_err.to_string()).into());
                    }
                    Err(open_err) => return Err(OrbitError::Io(open_err.to_string()).into()),
                }
            }
            Err(err) if is_eloop(&err) => {
                return Err(BlobReadError::OutsideRoot(blob.to_owned()));
            }
            Err(err) if is_enotdir(&err) => {
                if let Ok(st) = fstat_at_no_follow(&dir_fd, &c_name)
                    && (st.st_mode & libc::S_IFMT) == libc::S_IFLNK
                {
                    return Err(BlobReadError::OutsideRoot(blob.to_owned()));
                }
                return Err(OrbitError::Io(err.to_string()).into());
            }
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        };
    }

    let leaf_c = os_str_to_cstring(leaf_name, blob)?;
    match fstat_at_no_follow(&dir_fd, &leaf_c) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Ok(st) if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK => {
            return Err(BlobReadError::OutsideRoot(blob.to_owned()));
        }
        Ok(_) => {
            return Err(OrbitError::Store(format!(
                "refusing to overwrite existing artifact blob '{blob}'"
            ))
            .into());
        }
        Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
    }

    let tmp_name = receipt;
    let tmp_c =
        CString::new(tmp_name.as_bytes()).map_err(|_| OrbitError::Io("invalid tmp".into()))?;
    let tmp_flags =
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `dir_fd` is open, `tmp_c` is NUL-terminated, mode is owner-only 0o600.
    let tmp_fd = unsafe { libc::openat(dir_fd.as_raw_fd(), tmp_c.as_ptr(), tmp_flags, 0o600) };
    if tmp_fd < 0 {
        let err = std::io::Error::last_os_error();
        return Err(OrbitError::from_write_io(artifacts_root, err).into());
    }
    let mut guard = UnlinkTempGuard::new(&dir_fd, tmp_c.clone());
    // SAFETY: `tmp_fd` is a newly created file descriptor owned by this `File`.
    let mut tmp_file = unsafe { fs::File::from_raw_fd(tmp_fd) };
    tmp_file
        .write_all(bytes)
        .map_err(|err| OrbitError::from_write_io(artifacts_root, err))?;
    sync_file(&tmp_file).map_err(|err| OrbitError::from_write_io(artifacts_root, err))?;
    drop(tmp_file);
    // Persist the staging link before publishing the destination. Recovery can
    // then prove publication by comparing the two inode identities.
    fsync_fd(&dir_fd, artifacts_root)?;
    guard.disarm();

    #[cfg(test)]
    restored_blob_publish_hook::run();

    // Atomic no-replace publication inside the pinned `dir_fd`: if `leaf_c`
    // now exists (regular file, symlink, dangling symlink, or directory),
    // the kernel atomically returns `EEXIST` without clobbering it.
    // SAFETY: `dir_fd` is open and both `tmp_c` and `leaf_c` are valid CStrings.
    let link_rc = unsafe {
        libc::linkat(
            dir_fd.as_raw_fd(),
            tmp_c.as_ptr(),
            dir_fd.as_raw_fd(),
            leaf_c.as_ptr(),
            0,
        )
    };
    if link_rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            if let Ok(st) = fstat_at_no_follow(&dir_fd, &leaf_c)
                && (st.st_mode & libc::S_IFMT) == libc::S_IFLNK
            {
                return Err(BlobReadError::OutsideRoot(blob.to_owned()));
            }
            return Err(OrbitError::Store(format!(
                "refusing to overwrite existing artifact blob '{blob}'"
            ))
            .into());
        }
        return Err(OrbitError::from_write_io(artifacts_root, err).into());
    }

    // Keep the receipt until the history event is durable.
    fsync_fd(&dir_fd, artifacts_root)?;
    #[cfg(test)]
    restored_blob_published_hook::run();
    Ok(artifacts_root.join(blob))
}

pub(super) fn receipt_status(
    root: &Path,
    blob: &str,
    receipt: &str,
    remove: bool,
) -> Result<bool, BlobReadError> {
    let components = split_relative_blob_components(blob)?;
    let (leaf, dirs) = components
        .split_last()
        .ok_or_else(|| BlobReadError::OutsideRoot(blob.into()))?;
    let receipt_parts = split_relative_blob_components(receipt)?;
    if receipt_parts.len() != 1 {
        return Err(BlobReadError::OutsideRoot(receipt.into()));
    }
    let receipt_c = os_str_to_cstring(receipt_parts[0], receipt)?;
    let mut dir = match open_root_dir_no_follow(root) {
        Ok(fd) => fd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) if is_eloop(&e) => return Err(BlobReadError::OutsideRoot(blob.into())),
        Err(e) => return Err(OrbitError::Io(e.to_string()).into()),
    };
    for part in dirs {
        let name = os_str_to_cstring(part, blob)?;
        dir = match open_dir_at_no_follow(&dir, &name) {
            Ok(fd) => fd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) if is_eloop(&e) || is_enotdir(&e) => {
                return Err(BlobReadError::OutsideRoot(blob.into()));
            }
            Err(e) => return Err(OrbitError::Io(e.to_string()).into()),
        };
    }
    let receipt_stat = match fstat_at_no_follow(&dir, &receipt_c) {
        Ok(st) if (st.st_mode & libc::S_IFMT) == libc::S_IFREG => st,
        Ok(_) => return Err(BlobReadError::OutsideRoot(receipt.into())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(OrbitError::Io(e.to_string()).into()),
    };
    if remove {
        // SAFETY: pinned directory and validated, NUL-terminated receipt name.
        if unsafe { libc::unlinkat(dir.as_raw_fd(), receipt_c.as_ptr(), 0) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(OrbitError::from_write_io(root, e).into());
            }
        }
        fsync_fd(&dir, root)?;
        return Ok(false);
    }
    let leaf_c = os_str_to_cstring(leaf, blob)?;
    match fstat_at_no_follow(&dir, &leaf_c) {
        Ok(st) if (st.st_mode & libc::S_IFMT) == libc::S_IFREG => {
            Ok(st.st_dev == receipt_stat.st_dev && st.st_ino == receipt_stat.st_ino)
        }
        Ok(st) if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK => {
            Err(BlobReadError::OutsideRoot(blob.into()))
        }
        Ok(_) => {
            Err(OrbitError::Io(format!("artifact blob '{blob}' is not a regular file")).into())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(OrbitError::Io(e.to_string()).into()),
    }
}
