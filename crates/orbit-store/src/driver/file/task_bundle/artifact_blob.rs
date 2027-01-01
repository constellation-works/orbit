#[cfg(unix)]
mod unix_fd {
    use orbit_common::fs::io::sync_file;
    use std::ffi::{CStr, CString, OsStr};
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static RESTORE_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct UnlinkTempGuard<'a> {
        dir_fd: &'a OwnedFd,
        name: CString,
        armed: bool,
    }

    impl<'a> UnlinkTempGuard<'a> {
        fn new(dir_fd: &'a OwnedFd, name: CString) -> Self {
            Self {
                dir_fd,
                name,
                armed: true,
            }
        }

        fn disarm(&mut self) {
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

    fn os_str_to_cstring(name: &OsStr, blob: &str) -> Result<CString, BlobReadError> {
        CString::new(name.as_bytes()).map_err(|_| BlobReadError::OutsideRoot(blob.to_owned()))
    }

    fn is_eloop(err: &std::io::Error) -> bool {
        err.raw_os_error() == Some(libc::ELOOP)
    }

    fn is_enotdir(err: &std::io::Error) -> bool {
        err.raw_os_error() == Some(libc::ENOTDIR)
    }

    fn open_root_dir_no_follow(path: &Path) -> std::io::Result<OwnedFd> {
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

    fn open_dir_at_no_follow(dir: &OwnedFd, name: &CStr) -> std::io::Result<OwnedFd> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `dir` is an open directory fd and `name` is a valid NUL-terminated CStr.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `fd` is a newly opened descriptor owned by this function.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn fstat_at_no_follow(dir: &OwnedFd, name: &CStr) -> std::io::Result<libc::stat> {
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

    fn fsync_fd(fd: &OwnedFd, target: &Path) -> Result<(), BlobReadError> {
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
            return Err(
                OrbitError::Io(format!("artifact blob '{blob}' is not a regular file")).into(),
            );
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
    ) -> Result<PathBuf, BlobReadError> {
        let components = split_relative_blob_components(blob)?;
        let (leaf_name, dir_names) = components
            .split_last()
            .ok_or_else(|| BlobReadError::OutsideRoot(blob.to_owned()))?;

        let mut dir_fd = match open_root_dir_no_follow(artifacts_root) {
            Ok(fd) => fd,
            Err(err) if is_eloop(&err) => return Err(BlobReadError::OutsideRoot(blob.to_owned())),
            Err(err) if is_enotdir(&err) => {
                if fs::symlink_metadata(artifacts_root)
                    .is_ok_and(|meta| meta.file_type().is_symlink())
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

        let seq = RESTORE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".restore-{}-{seq}.tmp", std::process::id());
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

        // Remove the staging link and durably sync the pinned parent directory.
        // SAFETY: `dir_fd` is open and `tmp_c` is a valid CString.
        let unlink_rc = unsafe { libc::unlinkat(dir_fd.as_raw_fd(), tmp_c.as_ptr(), 0) };
        if unlink_rc == 0 {
            guard.disarm();
        }
        fsync_fd(&dir_fd, artifacts_root)?;
        Ok(artifacts_root.join(blob))
    }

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

#[cfg(not(unix))]
use orbit_common::fs::io::{
    apply_no_follow_flags, atomic_write_private_bytes_no_follow, create_private_dir_all, sync_file,
    sync_parent_dir,
};
use orbit_common::{ArtifactPayloadFault, OrbitError};
use orbit_types::task::{TASK_ARTIFACTS_DIR_NAME, validate_relative_artifact_path};
use std::fs;
#[cfg(not(unix))]
use std::fs::OpenOptions;
use std::io::Read;
#[cfg(not(unix))]
use std::io::Write;
use std::path::{Component, Path, PathBuf};

const ARTIFACT_BLOB_OUTSIDE_ROOT: &str = "resolves outside the task artifact directory";

#[derive(Debug)]
pub(crate) enum BlobReadError {
    OutsideRoot(String),
    /// A manifest entry's payload failed verification. Reads as
    /// `OrbitError::Store(message)` where no bundle wrap keeps the fault.
    Payload {
        fault: ArtifactPayloadFault,
        message: String,
    },
    Other(OrbitError),
}

impl From<OrbitError> for BlobReadError {
    fn from(error: OrbitError) -> Self {
        Self::Other(error)
    }
}

impl From<BlobReadError> for OrbitError {
    fn from(error: BlobReadError) -> Self {
        match error {
            BlobReadError::OutsideRoot(blob) => artifact_blob_outside_root(&blob),
            BlobReadError::Payload { message, .. } => OrbitError::Store(message),
            BlobReadError::Other(error) => error,
        }
    }
}

/// Inspect `artifacts_root` and every existing relative component of `blob`
/// underneath it with `symlink_metadata`, refusing symbolic links (including
/// dangling links) and non-canonical paths. Non-directory intermediates fail
/// as `OrbitError::Io` rather than containment escapes.
pub(crate) fn reject_symlink_artifact_blob_components(
    artifacts_root: &Path,
    blob: &str,
) -> Result<(), BlobReadError> {
    if validate_relative_artifact_path(blob).is_err() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    match fs::symlink_metadata(artifacts_root) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(BlobReadError::OutsideRoot(blob.to_owned()));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(OrbitError::Io(format!(
                "task artifact directory '{}' is not a directory",
                artifacts_root.display()
            ))
            .into());
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
    }
    let components = split_relative_blob_components(blob)?;
    let last_index = components.len().saturating_sub(1);
    let mut current = artifacts_root.to_path_buf();
    for (index, name) in components.into_iter().enumerate() {
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(BlobReadError::OutsideRoot(blob.to_owned()));
                }
                if index < last_index && !meta.is_dir() {
                    return Err(OrbitError::Io(format!(
                        "artifact blob ancestor '{}' is not a directory",
                        current.display()
                    ))
                    .into());
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        }
    }
    Ok(())
}

/// Canonicalize `blob` under `artifacts_root` and refuse a target outside that root.
///
/// `Ok(None)` means the root or the blob is absent. Callers that must not drop
/// a manifest entry turn that into their own missing-blob error. A symlink at
/// any component beneath `artifacts_root` (including a dangling symlink) or a
/// target leaving the root yields a typed containment refusal, converted at
/// the public boundary to the established invalid-input error. Both sides are
/// canonicalized so a bundle stored under a symlinked ancestor still compares
/// as one directory.
pub(crate) fn resolve_contained_artifact_blob(
    artifacts_root: &Path,
    blob: &str,
) -> Result<Option<PathBuf>, BlobReadError> {
    if Path::new(blob).is_absolute() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    reject_symlink_artifact_blob_components(artifacts_root, blob)?;
    let root = match fs::canonicalize(artifacts_root) {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
    };
    // Join the original root, matching the singular resolver: `Path::join`
    // would drop `root` for an absolute blob, which is already refused above.
    let resolved = match fs::canonicalize(artifacts_root.join(blob)) {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
    };
    if !resolved.starts_with(&root) {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    Ok(Some(resolved))
}

/// Read a manifest blob strictly inside `artifacts_root`.
///
/// On Unix, traverses every directory component from a kernel-pinned descriptor
/// for `artifacts_root` with `openat(..., O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)`
/// and opens the leaf with `openat(..., O_RDONLY | O_NOFOLLOW | O_CLOEXEC)`,
/// eliminating pathname-based ancestor substitution races.
///
/// `Ok(None)` is absence. Symbolic links (including `ELOOP` races) yield
/// `BlobReadError::OutsideRoot`. A directory or non-regular file at the blob
/// path yields `OrbitError::Io`.
pub(crate) fn read_contained_artifact_blob(
    artifacts_root: &Path,
    blob: &str,
) -> Result<Option<Vec<u8>>, BlobReadError> {
    #[cfg(test)]
    if let Some(error) = blob_read_fault_hook::take_for(blob) {
        return Err(error);
    }

    #[cfg(unix)]
    {
        unix_fd::read_contained_artifact_blob_fd(artifacts_root, blob)
    }
    #[cfg(not(unix))]
    {
        let Some(path) = resolve_contained_artifact_blob(artifacts_root, blob)? else {
            return Ok(None);
        };
        let mut options = OpenOptions::new();
        options.read(true);
        apply_no_follow_flags(&mut options);
        let mut file = match options.open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        };
        let metadata = file
            .metadata()
            .map_err(|err| OrbitError::Io(err.to_string()))?;
        if metadata.file_type().is_symlink() {
            return Err(BlobReadError::OutsideRoot(blob.to_owned()));
        }
        if !metadata.is_file() {
            return Err(OrbitError::Io(format!(
                "artifact blob '{}' is not a regular file",
                path.display()
            ))
            .into());
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|err| OrbitError::Io(err.to_string()))?;
        Ok(Some(bytes))
    }
}

/// Restore verified `bytes` into an absent manifest blob path beneath
/// `artifacts_root`, using descriptor-relative `O_NOFOLLOW | O_DIRECTORY`
/// traversal and atomic no-replace publication (`linkat`) on Unix so neither
/// concurrent ancestor substitution nor a concurrently created regular file or
/// symlink can escape or be overwritten.
pub(crate) fn write_contained_restored_artifact_blob(
    artifacts_root: &Path,
    blob: &str,
    bytes: &[u8],
) -> Result<PathBuf, BlobReadError> {
    #[cfg(unix)]
    {
        unix_fd::write_contained_restored_artifact_blob_fd(artifacts_root, blob, bytes)
    }
    #[cfg(not(unix))]
    {
        reject_symlink_artifact_blob_components(artifacts_root, blob)?;
        let root_meta =
            fs::symlink_metadata(artifacts_root).map_err(|err| OrbitError::Io(err.to_string()))?;
        if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
            return Err(BlobReadError::OutsideRoot(blob.to_owned()));
        }
        let canonical_root =
            fs::canonicalize(artifacts_root).map_err(|err| OrbitError::Io(err.to_string()))?;
        let dest = canonical_root.join(blob);
        if !dest.starts_with(&canonical_root) {
            return Err(BlobReadError::OutsideRoot(blob.to_owned()));
        }
        if let Some(parent) = dest.parent() {
            create_private_dir_all(parent).map_err(|err| OrbitError::from_write_io(parent, err))?;
            reject_symlink_artifact_blob_components(&canonical_root, blob)?;
            let canonical_parent =
                fs::canonicalize(parent).map_err(|err| OrbitError::Io(err.to_string()))?;
            if !canonical_parent.starts_with(&canonical_root) {
                return Err(BlobReadError::OutsideRoot(blob.to_owned()));
            }
        }
        match fs::symlink_metadata(&dest) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(BlobReadError::OutsideRoot(blob.to_owned()));
            }
            Ok(_) => {
                return Err(OrbitError::Store(format!(
                    "refusing to overwrite existing artifact blob '{}'",
                    dest.display()
                ))
                .into());
            }
            Err(err) => return Err(OrbitError::Io(err.to_string()).into()),
        }
        #[cfg(test)]
        restored_blob_publish_hook::run();
        atomic_write_private_bytes_no_follow(&dest, bytes)
            .map_err(|err| OrbitError::from_write_io(&dest, err))?;
        Ok(dest)
    }
}

/// Check whether a single-component file (such as `.repair-pending.yaml`)
/// exists under `bundle_dir/artifacts` without following symbolic links on
/// `bundle_dir`, `artifacts`, or the leaf.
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

pub(crate) fn artifact_blob_outside_root(blob: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "artifact blob '{blob}' {ARTIFACT_BLOB_OUTSIDE_ROOT}"
    ))
}

fn split_relative_blob_components(blob: &str) -> Result<Vec<&std::ffi::OsStr>, BlobReadError> {
    if validate_relative_artifact_path(blob).is_err() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    let components: Vec<_> = Path::new(blob)
        .components()
        .map(|component| match component {
            Component::Normal(name) => Ok(name),
            _ => Err(BlobReadError::OutsideRoot(blob.to_owned())),
        })
        .collect::<Result<_, _>>()?;
    if components.is_empty() {
        return Err(BlobReadError::OutsideRoot(blob.to_owned()));
    }
    Ok(components)
}

#[cfg(test)]
pub(crate) mod restored_blob_publish_hook {
    use std::cell::RefCell;

    type HookFn = Box<dyn FnOnce()>;

    thread_local! {
        static HOOK: RefCell<Option<HookFn>> = const { RefCell::new(None) };
    }

    pub(crate) fn set(hook: impl FnOnce() + 'static) {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    pub(crate) fn clear() {
        HOOK.with(|slot| *slot.borrow_mut() = None);
    }

    pub(super) fn run() {
        let hook = HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }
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

    pub(crate) fn clear() {
        HOOK.with(|slot| *slot.borrow_mut() = None);
    }

    pub(super) fn run() {
        let hook = HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }
}

#[cfg(test)]
pub(crate) mod blob_read_fault_hook {
    use orbit_common::OrbitError;
    use std::cell::RefCell;

    use super::BlobReadError;

    thread_local! {
        static TARGET_BLOB: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    pub(crate) fn arm_io_once(blob: impl Into<String>) {
        TARGET_BLOB.with(|slot| *slot.borrow_mut() = Some(blob.into()));
    }

    pub(crate) fn clear() {
        TARGET_BLOB.with(|slot| *slot.borrow_mut() = None);
    }

    pub(super) fn take_for(blob: &str) -> Option<BlobReadError> {
        TARGET_BLOB.with(|slot| {
            let mut guard = slot.borrow_mut();
            if guard.as_deref() == Some(blob) {
                *guard = None;
                Some(OrbitError::Io(format!("injected transient read error for '{blob}'")).into())
            } else {
                None
            }
        })
    }
}
