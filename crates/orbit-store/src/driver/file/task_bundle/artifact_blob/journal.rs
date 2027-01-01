//! Contained I/O for the pending artifact repair journal.

#[cfg(unix)]
mod unix_fd {
    use orbit_common::fs::io::sync_file;
    use std::ffi::CString;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::driver::file::task_bundle::artifact_blob::unix_fd::{
        RESTORE_TMP_COUNTER, UnlinkTempGuard, fstat_at_no_follow, fsync_fd, is_eloop, is_enotdir,
        open_dir_at_no_follow, open_root_dir_no_follow, os_str_to_cstring,
    };

    fn open_bundle_artifacts_dir_fd(
        bundle_dir: &Path,
        leaf_label: &str,
    ) -> Result<Option<OwnedFd>, BlobReadError> {
        let bundle_fd = match open_root_dir_no_follow(bundle_dir) {
            Ok(fd) => fd,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) if is_eloop(&err) => {
                return Err(BlobReadError::OutsideRoot(leaf_label.to_owned()));
            }
            Err(err) if is_enotdir(&err) => {
                if fs::symlink_metadata(bundle_dir).is_ok_and(|meta| meta.file_type().is_symlink())
                {
                    return Err(BlobReadError::OutsideRoot(leaf_label.to_owned()));
                }
                return Err(OrbitError::Io(err.to_string()).into());
            }
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        };

        let artifacts_c = CString::new(TASK_ARTIFACTS_DIR_NAME.as_bytes())
            .map_err(|_| BlobReadError::OutsideRoot(leaf_label.to_owned()))?;
        match open_dir_at_no_follow(&bundle_fd, &artifacts_c) {
            Ok(fd) => Ok(Some(fd)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) if is_eloop(&err) => Err(BlobReadError::OutsideRoot(leaf_label.to_owned())),
            Err(err) if is_enotdir(&err) => {
                if let Ok(st) = fstat_at_no_follow(&bundle_fd, &artifacts_c)
                    && (st.st_mode & libc::S_IFMT) == libc::S_IFLNK
                {
                    return Err(BlobReadError::OutsideRoot(leaf_label.to_owned()));
                }
                Err(OrbitError::Io(err.to_string()).into())
            }
            Err(err) => Err(OrbitError::Io(err.to_string()).into()),
        }
    }

    pub(super) fn has_contained_bundle_artifact_file_fd(
        bundle_dir: &Path,
        name: &str,
    ) -> Result<bool, BlobReadError> {
        let leaf_c = validate_single_artifact_filename_c(name)?;
        let Some(artifacts_fd) = open_bundle_artifacts_dir_fd(bundle_dir, name)? else {
            return Ok(false);
        };
        match fstat_at_no_follow(&artifacts_fd, &leaf_c) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Ok(st) if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK => {
                Err(BlobReadError::OutsideRoot(name.to_owned()))
            }
            Ok(st) if (st.st_mode & libc::S_IFMT) == libc::S_IFREG => Ok(true),
            Ok(_) => Err(OrbitError::Io(format!("artifact file '{name}' is not regular")).into()),
            Err(err) => Err(OrbitError::Io(err.to_string()).into()),
        }
    }

    pub(super) fn read_contained_bundle_artifact_file_fd(
        bundle_dir: &Path,
        name: &str,
    ) -> Result<Option<Vec<u8>>, BlobReadError> {
        let leaf_c = validate_single_artifact_filename_c(name)?;
        let Some(artifacts_fd) = open_bundle_artifacts_dir_fd(bundle_dir, name)? else {
            return Ok(None);
        };
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        // SAFETY: `artifacts_fd` is an open directory fd and `leaf_c` is NUL-terminated.
        let fd = unsafe { libc::openat(artifacts_fd.as_raw_fd(), leaf_c.as_ptr(), flags) };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::NotFound {
                return Ok(None);
            }
            if is_eloop(&err) {
                return Err(BlobReadError::OutsideRoot(name.to_owned()));
            }
            return Err(OrbitError::Io(err.to_string()).into());
        }
        // SAFETY: `fd` is a newly opened descriptor owned by this `File`.
        let mut file = unsafe { fs::File::from_raw_fd(fd) };
        let meta = file
            .metadata()
            .map_err(|err| OrbitError::Io(err.to_string()))?;
        if meta.file_type().is_symlink() {
            return Err(BlobReadError::OutsideRoot(name.to_owned()));
        }
        if !meta.is_file() {
            return Err(OrbitError::Io(format!("artifact file '{name}' is not regular")).into());
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|err| OrbitError::Io(err.to_string()))?;
        Ok(Some(bytes))
    }

    pub(super) fn write_contained_bundle_artifact_file_no_replace_fd(
        bundle_dir: &Path,
        name: &str,
        bytes: &[u8],
    ) -> Result<(), BlobReadError> {
        let leaf_c = validate_single_artifact_filename_c(name)?;
        let artifacts_fd = open_bundle_artifacts_dir_fd(bundle_dir, name)?.ok_or_else(|| {
            OrbitError::Io(format!(
                "task artifact directory '{}' does not exist",
                bundle_dir.join(TASK_ARTIFACTS_DIR_NAME).display()
            ))
        })?;
        match fstat_at_no_follow(&artifacts_fd, &leaf_c) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Ok(st) if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK => {
                return Err(BlobReadError::OutsideRoot(name.to_owned()));
            }
            Ok(_) => {
                return Err(OrbitError::Store(format!(
                    "refusing to overwrite existing artifact file '{name}'"
                ))
                .into());
            }
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        }

        let seq = RESTORE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".journal-{}-{seq}.tmp", std::process::id());
        let tmp_c =
            CString::new(tmp_name.as_bytes()).map_err(|_| OrbitError::Io("invalid tmp".into()))?;
        let tmp_flags =
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `artifacts_fd` is open, `tmp_c` is NUL-terminated, mode is owner-only 0o600.
        let tmp_fd =
            unsafe { libc::openat(artifacts_fd.as_raw_fd(), tmp_c.as_ptr(), tmp_flags, 0o600) };
        if tmp_fd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(OrbitError::from_write_io(bundle_dir, err).into());
        }
        let mut guard = UnlinkTempGuard::new(&artifacts_fd, tmp_c.clone());
        // SAFETY: `tmp_fd` is a newly created descriptor owned by this `File`.
        let mut tmp_file = unsafe { fs::File::from_raw_fd(tmp_fd) };
        tmp_file
            .write_all(bytes)
            .map_err(|err| OrbitError::from_write_io(bundle_dir, err))?;
        sync_file(&tmp_file).map_err(|err| OrbitError::from_write_io(bundle_dir, err))?;
        drop(tmp_file);

        #[cfg(test)]
        journal_publish_hook::run();

        // Atomic no-replace publication strictly inside the pinned `artifacts_fd`.
        // SAFETY: `artifacts_fd` is open and both `tmp_c` and `leaf_c` are valid CStrings.
        let link_rc = unsafe {
            libc::linkat(
                artifacts_fd.as_raw_fd(),
                tmp_c.as_ptr(),
                artifacts_fd.as_raw_fd(),
                leaf_c.as_ptr(),
                0,
            )
        };
        if link_rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                if let Ok(st) = fstat_at_no_follow(&artifacts_fd, &leaf_c)
                    && (st.st_mode & libc::S_IFMT) == libc::S_IFLNK
                {
                    return Err(BlobReadError::OutsideRoot(name.to_owned()));
                }
                return Err(OrbitError::Store(format!(
                    "refusing to overwrite existing artifact file '{name}'"
                ))
                .into());
            }
            return Err(OrbitError::from_write_io(bundle_dir, err).into());
        }

        // SAFETY: `artifacts_fd` is open and `tmp_c` is a valid CString.
        let unlink_rc = unsafe { libc::unlinkat(artifacts_fd.as_raw_fd(), tmp_c.as_ptr(), 0) };
        if unlink_rc == 0 {
            guard.disarm();
        }
        fsync_fd(&artifacts_fd, bundle_dir)?;
        Ok(())
    }

    pub(super) fn remove_contained_bundle_artifact_file_fd(
        bundle_dir: &Path,
        name: &str,
    ) -> Result<(), BlobReadError> {
        let leaf_c = validate_single_artifact_filename_c(name)?;
        let Some(artifacts_fd) = open_bundle_artifacts_dir_fd(bundle_dir, name)? else {
            return Ok(());
        };
        match fstat_at_no_follow(&artifacts_fd, &leaf_c) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Ok(st) if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK => {
                return Err(BlobReadError::OutsideRoot(name.to_owned()));
            }
            Ok(st) if (st.st_mode & libc::S_IFMT) != libc::S_IFREG => {
                return Err(
                    OrbitError::Io(format!("artifact file '{name}' is not regular")).into(),
                );
            }
            Ok(_) => {}
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        }
        // SAFETY: `artifacts_fd` is open and `leaf_c` is a valid CString.
        let rc = unsafe { libc::unlinkat(artifacts_fd.as_raw_fd(), leaf_c.as_ptr(), 0) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::NotFound {
                return Err(OrbitError::from_write_io(bundle_dir, err).into());
            }
        }
        fsync_fd(&artifacts_fd, bundle_dir)?;
        Ok(())
    }

    fn validate_single_artifact_filename_c(name: &str) -> Result<CString, BlobReadError> {
        let components = split_relative_blob_components(name)?;
        if components.len() != 1 {
            return Err(BlobReadError::OutsideRoot(name.to_owned()));
        }
        os_str_to_cstring(components[0], name)
    }
}

/// Check whether a single-component file (such as `.repair-pending.yaml`)
/// exists under `bundle_dir/artifacts` without following symbolic links on
/// `bundle_dir`, `artifacts`, or the leaf.
use orbit_common::OrbitError;
#[cfg(not(unix))]
use orbit_common::fs::io::{apply_no_follow_flags, sync_file, sync_parent_dir};
use orbit_types::task::TASK_ARTIFACTS_DIR_NAME;
use std::fs;
#[cfg(not(unix))]
use std::fs::OpenOptions;
#[cfg(not(unix))]
use std::io::Write;
use std::path::Path;

use super::{BlobReadError, split_relative_blob_components};
#[cfg(not(unix))]
use super::{read_contained_artifact_blob, reject_symlink_artifact_blob_components};

pub(crate) fn has_contained_bundle_artifact_file(
    bundle_dir: &Path,
    name: &str,
) -> Result<bool, BlobReadError> {
    #[cfg(unix)]
    {
        unix_fd::has_contained_bundle_artifact_file_fd(bundle_dir, name)
    }
    #[cfg(not(unix))]
    {
        validate_single_artifact_filename(name)?;
        match fs::symlink_metadata(bundle_dir) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(BlobReadError::OutsideRoot(name.to_owned()));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(OrbitError::Io("task bundle path is not a directory".into()).into());
            }
            Ok(_) => {}
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        }
        let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
        reject_symlink_artifact_blob_components(&artifacts_root, name)?;
        let path = artifacts_root.join(name);
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Ok(meta) if meta.file_type().is_symlink() => {
                Err(BlobReadError::OutsideRoot(name.to_owned()))
            }
            Ok(meta) if meta.is_file() => Ok(true),
            Ok(_) => Err(OrbitError::Io(format!("artifact file '{name}' is not regular")).into()),
            Err(err) => Err(OrbitError::Io(err.to_string()).into()),
        }
    }
}

/// Read a single-component file under `bundle_dir/artifacts` via descriptor-
/// relative `O_NOFOLLOW` traversal on Unix.
pub(crate) fn read_contained_bundle_artifact_file(
    bundle_dir: &Path,
    name: &str,
) -> Result<Option<Vec<u8>>, BlobReadError> {
    #[cfg(unix)]
    {
        unix_fd::read_contained_bundle_artifact_file_fd(bundle_dir, name)
    }
    #[cfg(not(unix))]
    {
        validate_single_artifact_filename(name)?;
        match fs::symlink_metadata(bundle_dir) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(BlobReadError::OutsideRoot(name.to_owned()));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(OrbitError::Io("task bundle path is not a directory".into()).into());
            }
            Ok(_) => {}
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        }
        read_contained_artifact_blob(&bundle_dir.join(TASK_ARTIFACTS_DIR_NAME), name)
    }
}

/// Durably create a single-component file under `bundle_dir/artifacts` without
/// following symlinks or overwriting an existing file.
pub(crate) fn write_contained_bundle_artifact_file_no_replace(
    bundle_dir: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<(), BlobReadError> {
    #[cfg(unix)]
    {
        unix_fd::write_contained_bundle_artifact_file_no_replace_fd(bundle_dir, name, bytes)
    }
    #[cfg(not(unix))]
    {
        validate_single_artifact_filename(name)?;
        let bundle_meta =
            fs::symlink_metadata(bundle_dir).map_err(|err| OrbitError::Io(err.to_string()))?;
        if bundle_meta.file_type().is_symlink() || !bundle_meta.is_dir() {
            return Err(BlobReadError::OutsideRoot(name.to_owned()));
        }
        let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
        reject_symlink_artifact_blob_components(&artifacts_root, name)?;
        let path = artifacts_root.join(name);
        #[cfg(test)]
        journal_publish_hook::run();
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        apply_no_follow_flags(&mut options);
        let mut file = options.open(&path).map_err(|err| {
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                OrbitError::Store(format!(
                    "refusing to overwrite existing artifact file '{name}'"
                ))
            } else {
                OrbitError::from_write_io(&path, err)
            }
        })?;
        file.write_all(bytes)
            .map_err(|err| OrbitError::from_write_io(&path, err))?;
        sync_file(&file).map_err(|err| OrbitError::from_write_io(&path, err))?;
        drop(file);
        let dir = fs::File::open(&artifacts_root)
            .map_err(|err| OrbitError::from_write_io(&artifacts_root, err))?;
        sync_parent_dir(&dir).map_err(|err| OrbitError::from_write_io(&artifacts_root, err))?;
        Ok(())
    }
}

/// Remove a single-component regular file under `bundle_dir/artifacts` via
/// descriptor-relative `unlinkat` on Unix, refusing symlinked ancestors or
/// leaves.
pub(crate) fn remove_contained_bundle_artifact_file(
    bundle_dir: &Path,
    name: &str,
) -> Result<(), BlobReadError> {
    #[cfg(unix)]
    {
        unix_fd::remove_contained_bundle_artifact_file_fd(bundle_dir, name)
    }
    #[cfg(not(unix))]
    {
        validate_single_artifact_filename(name)?;
        match fs::symlink_metadata(bundle_dir) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(BlobReadError::OutsideRoot(name.to_owned()));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(OrbitError::Io("task bundle path is not a directory".into()).into());
            }
            Ok(_) => {}
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        }
        let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
        reject_symlink_artifact_blob_components(&artifacts_root, name)?;
        let path = artifacts_root.join(name);
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(BlobReadError::OutsideRoot(name.to_owned()));
            }
            Ok(meta) if !meta.is_file() => {
                return Err(
                    OrbitError::Io(format!("artifact file '{name}' is not regular")).into(),
                );
            }
            Ok(_) => {}
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        }
        if let Err(err) = fs::remove_file(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            return Err(OrbitError::from_write_io(&path, err).into());
        }
        let dir = fs::File::open(&artifacts_root)
            .map_err(|err| OrbitError::from_write_io(&artifacts_root, err))?;
        sync_parent_dir(&dir).map_err(|err| OrbitError::from_write_io(&artifacts_root, err))?;
        Ok(())
    }
}

#[cfg(not(unix))]
fn validate_single_artifact_filename(name: &str) -> Result<(), BlobReadError> {
    let components = split_relative_blob_components(name)?;
    if components.len() != 1 {
        return Err(BlobReadError::OutsideRoot(name.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod journal_publish_hook {
    use std::cell::RefCell;

    type HookFn = Box<dyn FnOnce()>;

    thread_local! {
        static HOOK: RefCell<Option<HookFn>> = const { RefCell::new(None) };
    }

    pub(crate) fn set(hook: impl FnOnce() + 'static) {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    pub(super) fn run() {
        let hook = HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }
}
