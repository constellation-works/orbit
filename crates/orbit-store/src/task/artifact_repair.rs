//! Operator-scoped inspection and repair of missing task artifact payload blobs.
//!
//! Dry-run previews open bundles read-only without creating lock files or
//! modifying state (STD-01 §R31). Confirmed repairs acquire each task's native
//! exclusive bundle lock, validate full entry identity under the lock, use
//! descriptor-relative `O_NOFOLLOW` traversal for source reads and atomic
//! no-replace publication for restored blobs (STD-05 §R6/R7/R21), and journal
//! repair intent in `artifacts/.repair-pending.yaml` so a crash between
//! manifest/blob publication and history emission always settles the
//! `artifact_blobs_repaired` audit event on retry without duplicates.

#[cfg(unix)]
mod unix_source {
    use std::ffi::{CStr, CString, OsStr};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;

    use super::*;

    pub(super) struct DirScanTargets<'a> {
        pub(super) display_root: &'a Path,
        pub(super) needed_keys: &'a BTreeSet<(u64, String)>,
        pub(super) needed_sizes: &'a BTreeSet<u64>,
        pub(super) expected_blob_names: &'a BTreeMap<String, BTreeSet<(u64, String)>>,
    }

    struct DirStream(*mut libc::DIR);

    impl Drop for DirStream {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by `fdopendir` and not yet closed.
                unsafe {
                    let _ = libc::closedir(self.0);
                }
            }
        }
    }

    fn is_eloop(err: &std::io::Error) -> bool {
        err.raw_os_error() == Some(libc::ELOOP)
    }

    fn is_enotdir(err: &std::io::Error) -> bool {
        err.raw_os_error() == Some(libc::ENOTDIR)
    }

    fn open_root_slash() -> Result<OwnedFd, OrbitError> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        // SAFETY: literal NUL-terminated path "/".
        let fd = unsafe { libc::open(c"/".as_ptr(), flags) };
        if fd < 0 {
            return Err(OrbitError::Io(format!(
                "open root directory '/': {}",
                std::io::Error::last_os_error()
            )));
        }
        // SAFETY: `fd` is a newly opened directory descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn open_dir_at_no_follow(dir: &OwnedFd, name: &CStr) -> std::io::Result<OwnedFd> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `dir` is open and `name` is a valid CStr.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `fd` is a newly opened descriptor owned by this function.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn fstat_at_no_follow(dir: &OwnedFd, name: &CStr) -> std::io::Result<libc::stat> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `dir` is open, `name` is valid, `stat` is writable.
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

    fn is_macos_system_root_symlink(path: &Path) -> bool {
        #[cfg(target_os = "macos")]
        {
            let Some(raw) = path.to_str() else {
                return false;
            };
            matches!(raw, "/var" | "/tmp" | "/etc")
                && fs::canonicalize(path)
                    .ok()
                    .and_then(|canon| canon.to_str().map(ToOwned::to_owned))
                    .is_some_and(|canon| {
                        matches!(
                            (raw, canon.as_str()),
                            ("/var", "/private/var")
                                | ("/tmp", "/private/tmp")
                                | ("/etc", "/private/etc")
                        )
                    })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = path;
            false
        }
    }

    /// Traverse `raw` from `/` using descriptor-relative `openat(..., O_NOFOLLOW | O_DIRECTORY)`
    /// for every ancestor directory and open the leaf directly from its pinned parent descriptor
    /// without ever reopening by pathname.
    pub(super) fn open_source_no_follow(raw: &Path) -> Result<OpenedSource, OrbitError> {
        if raw.as_os_str().is_empty() {
            return Err(OrbitError::InvalidInput(
                "source path must not be empty".to_string(),
            ));
        }
        let full = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|err| OrbitError::Io(format!("resolve current directory: {err}")))?
                .join(raw)
        };

        let mut segments: Vec<&OsStr> = Vec::new();
        for component in full.components() {
            match component {
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir => {
                    // Reject `..` if it would pop past root; checking each segment in
                    // order below still refuses any symlinked directory before `..`.
                    if segments.pop().is_none() {
                        return Err(OrbitError::InvalidInput(format!(
                            "source path '{}' escapes filesystem root",
                            raw.display()
                        )));
                    }
                }
                Component::Normal(seg) => segments.push(seg),
                Component::Prefix(_) => {}
            }
        }
        // Also verify that raw components containing `..` do not traverse a symlink
        // before popping (e.g. `/dir/link_to_etc/../file`).
        reject_raw_symlink_before_parent_dir(raw, &full)?;

        let Some((leaf, ancestors)) = segments.split_last() else {
            return Err(OrbitError::InvalidInput(format!(
                "source path '{}' must not be filesystem root",
                raw.display()
            )));
        };

        let mut dir_fd = open_root_slash()?;
        let mut walked = PathBuf::from("/");
        for seg in ancestors {
            walked.push(seg);
            let c_seg = CString::new(seg.as_bytes()).map_err(|_| {
                OrbitError::InvalidInput(format!("invalid source path '{}'", raw.display()))
            })?;
            dir_fd = match open_dir_at_no_follow(&dir_fd, &c_seg) {
                Ok(fd) => fd,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    return Err(OrbitError::InvalidInput(format!(
                        "source path '{}' does not exist",
                        raw.display()
                    )));
                }
                Err(err) if is_eloop(&err) || is_enotdir(&err) => {
                    let is_symlink = fstat_at_no_follow(&dir_fd, &c_seg)
                        .is_ok_and(|st| (st.st_mode & libc::S_IFMT) == libc::S_IFLNK);
                    if is_symlink {
                        if is_macos_system_root_symlink(&walked) {
                            let private_fd = open_dir_at_no_follow(&dir_fd, c"private")
                                .map_err(|e| OrbitError::Io(format!("open /private: {e}")))?;
                            open_dir_at_no_follow(&private_fd, &c_seg).map_err(|e| {
                                OrbitError::Io(format!("open /private/{}: {e}", seg.display()))
                            })?
                        } else {
                            return Err(OrbitError::InvalidInput(format!(
                                "source path '{}' traverses symbolic link '{}'",
                                raw.display(),
                                walked.display()
                            )));
                        }
                    } else {
                        return Err(OrbitError::InvalidInput(format!(
                            "source path '{}' has non-directory ancestor '{}'",
                            raw.display(),
                            walked.display()
                        )));
                    }
                }
                Err(err) => {
                    return Err(OrbitError::Io(format!(
                        "open source ancestor '{}': {err}",
                        walked.display()
                    )));
                }
            };
        }

        let leaf_c = CString::new(leaf.as_bytes()).map_err(|_| {
            OrbitError::InvalidInput(format!("invalid source path '{}'", raw.display()))
        })?;
        let leaf_stat = fstat_at_no_follow(&dir_fd, &leaf_c).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                OrbitError::InvalidInput(format!("source path '{}' does not exist", raw.display()))
            } else {
                OrbitError::Io(format!("inspect source path '{}': {err}", raw.display()))
            }
        })?;
        let file_type = leaf_stat.st_mode & libc::S_IFMT;
        if file_type == libc::S_IFLNK {
            return Err(OrbitError::InvalidInput(format!(
                "source path '{}' must not be a symbolic link",
                raw.display()
            )));
        }
        if file_type == libc::S_IFREG {
            #[cfg(test)]
            fault_hook::run_before_source_file_open(raw);

            let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
            // SAFETY: `dir_fd` is open and `leaf_c` is NUL-terminated.
            let fd = unsafe { libc::openat(dir_fd.as_raw_fd(), leaf_c.as_ptr(), flags) };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                if is_eloop(&err) {
                    return Err(OrbitError::InvalidInput(format!(
                        "source path '{}' must not be a symbolic link",
                        raw.display()
                    )));
                }
                return Err(OrbitError::Io(format!(
                    "open source file '{}': {err}",
                    raw.display()
                )));
            }
            // SAFETY: `fd` is a newly opened regular file descriptor.
            let file = unsafe { File::from_raw_fd(fd) };
            let meta = file.metadata().map_err(|err| {
                OrbitError::Io(format!("stat source file '{}': {err}", raw.display()))
            })?;
            if !meta.is_file() {
                return Err(OrbitError::InvalidInput(format!(
                    "source path '{}' must be a regular file or directory",
                    raw.display()
                )));
            }
            return Ok(OpenedSource::File {
                display_path: raw.display().to_string(),
                file,
            });
        }
        if file_type == libc::S_IFDIR {
            let target_dir_fd = open_dir_at_no_follow(&dir_fd, &leaf_c).map_err(|err| {
                if is_eloop(&err) {
                    OrbitError::InvalidInput(format!(
                        "source path '{}' must not be a symbolic link",
                        raw.display()
                    ))
                } else {
                    OrbitError::Io(format!("open source directory '{}': {err}", raw.display()))
                }
            })?;
            return Ok(OpenedSource::Directory {
                display_root: raw.to_path_buf(),
                dir_fd: target_dir_fd,
            });
        }
        Err(OrbitError::InvalidInput(format!(
            "source path '{}' must be a regular file or directory",
            raw.display()
        )))
    }

    fn reject_raw_symlink_before_parent_dir(raw: &Path, full: &Path) -> Result<(), OrbitError> {
        let mut current = PathBuf::new();
        for component in full.components() {
            match component {
                Component::RootDir => current.push("/"),
                Component::CurDir => {}
                Component::ParentDir => {
                    current.pop();
                }
                Component::Normal(seg) => {
                    current.push(seg);
                    if let Ok(meta) = fs::symlink_metadata(&current)
                        && meta.file_type().is_symlink()
                        && !is_macos_system_root_symlink(&current)
                    {
                        return Err(OrbitError::InvalidInput(format!(
                            "source path '{}' traverses symbolic link '{}'",
                            raw.display(),
                            current.display()
                        )));
                    }
                }
                Component::Prefix(prefix) => current.push(prefix.as_os_str()),
            }
        }
        Ok(())
    }

    /// Recursively scan a kernel-pinned source directory descriptor using
    /// `fdopendir` + `fstatat(..., AT_SYMLINK_NOFOLLOW)` + `openat(..., O_NOFOLLOW)`,
    /// never reopening any file or subdirectory by pathname.
    pub(super) fn scan_source_dir_fd(
        display_dir: &Path,
        dir_fd: &OwnedFd,
        targets: &DirScanTargets<'_>,
        matched: &mut BTreeMap<(u64, String), VerifiedSourceBlob>,
        mismatches: &mut Vec<String>,
    ) -> Result<(), OrbitError> {
        let display_root = targets.display_root;
        let needed_keys = targets.needed_keys;
        let needed_sizes = targets.needed_sizes;
        let expected_blob_names = targets.expected_blob_names;
        let entries = read_dir_entry_names(dir_fd, display_dir)?;
        for name in entries {
            let child_display = display_dir.join(OsStr::from_bytes(name.as_bytes()));
            let st = fstat_at_no_follow(dir_fd, &name).map_err(|err| {
                OrbitError::Io(format!(
                    "inspect source entry '{}': {err}",
                    child_display.display()
                ))
            })?;
            let kind = st.st_mode & libc::S_IFMT;
            if kind == libc::S_IFLNK {
                return Err(OrbitError::InvalidInput(format!(
                    "source directory '{}' contains symbolic link '{}'",
                    display_root.display(),
                    child_display.display()
                )));
            }
            if kind == libc::S_IFDIR {
                let child_fd = open_dir_at_no_follow(dir_fd, &name).map_err(|err| {
                    if is_eloop(&err) || is_enotdir(&err) {
                        OrbitError::InvalidInput(format!(
                            "source directory '{}' contains symbolic link '{}'",
                            display_root.display(),
                            child_display.display()
                        ))
                    } else {
                        OrbitError::Io(format!(
                            "open source subdirectory '{}': {err}",
                            child_display.display()
                        ))
                    }
                })?;
                scan_source_dir_fd(&child_display, &child_fd, targets, matched, mismatches)?;
            } else if kind == libc::S_IFREG {
                let file_size = u64::try_from(st.st_size).unwrap_or(0);
                let named_targets = name
                    .to_str()
                    .ok()
                    .and_then(|file_name| expected_blob_names.get(file_name));
                if !needed_sizes.contains(&file_size) && named_targets.is_none() {
                    continue;
                }
                #[cfg(test)]
                fault_hook::run_before_source_file_open(&child_display);

                let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
                // SAFETY: `dir_fd` is open and `name` is a valid NUL-terminated CString.
                let fd = unsafe { libc::openat(dir_fd.as_raw_fd(), name.as_ptr(), flags) };
                if fd < 0 {
                    let err = std::io::Error::last_os_error();
                    if is_eloop(&err) {
                        return Err(OrbitError::InvalidInput(format!(
                            "source directory '{}' contains symbolic link '{}'",
                            display_root.display(),
                            child_display.display()
                        )));
                    }
                    return Err(OrbitError::Io(format!(
                        "open source file '{}': {err}",
                        child_display.display()
                    )));
                }
                // SAFETY: `fd` is a newly opened descriptor; verify regular file before reading.
                let mut file = unsafe { File::from_raw_fd(fd) };
                let meta = file.metadata().map_err(|err| {
                    OrbitError::Io(format!(
                        "stat source file '{}': {err}",
                        child_display.display()
                    ))
                })?;
                if !meta.is_file() {
                    return Err(OrbitError::InvalidInput(format!(
                        "source entry '{}' is not a regular file",
                        child_display.display()
                    )));
                }
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).map_err(|err| {
                    OrbitError::Io(format!(
                        "read source file '{}': {err}",
                        child_display.display()
                    ))
                })?;
                record_dir_file_scan(
                    &child_display.display().to_string(),
                    bytes,
                    needed_keys,
                    named_targets,
                    matched,
                    mismatches,
                );
            }
        }
        Ok(())
    }

    fn read_dir_entry_names(
        dir_fd: &OwnedFd,
        display_dir: &Path,
    ) -> Result<Vec<CString>, OrbitError> {
        // Duplicate the pinned directory descriptor so `fdopendir`/`closedir`
        // consumes only the dup and leaves `dir_fd` valid for `openat` calls.
        // SAFETY: `dir_fd` is open.
        let dup_fd = unsafe { libc::fcntl(dir_fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if dup_fd < 0 {
            return Err(OrbitError::Io(format!(
                "dup source directory '{}': {}",
                display_dir.display(),
                std::io::Error::last_os_error()
            )));
        }
        // SAFETY: `dup_fd` is a fresh directory descriptor; rewind ensures reading from start.
        unsafe {
            libc::lseek(dup_fd, 0, libc::SEEK_SET);
        }
        // SAFETY: `dup_fd` is owned exclusively by `fdopendir`.
        let raw_dir = unsafe { libc::fdopendir(dup_fd) };
        if raw_dir.is_null() {
            let err = std::io::Error::last_os_error();
            // SAFETY: `fdopendir` failed, so we still own `dup_fd` and must close it.
            unsafe {
                libc::close(dup_fd);
            }
            return Err(OrbitError::Io(format!(
                "read source directory '{}': {err}",
                display_dir.display()
            )));
        }
        let stream = DirStream(raw_dir);
        let mut names = Vec::new();
        loop {
            // SAFETY: errno is thread-local and `stream.0` is an open `DIR*`.
            // Clear errno before every `readdir` call so an I/O or enumeration
            // error is never mistaken for normal end-of-directory.
            let entry = unsafe {
                *errno_ptr() = 0;
                #[cfg(test)]
                let injected = fault_hook::take_readdir_errno(names.len());
                #[cfg(not(test))]
                let injected: Option<libc::c_int> = None;
                if let Some(code) = injected {
                    *errno_ptr() = code;
                    std::ptr::null_mut()
                } else {
                    libc::readdir(stream.0)
                }
            };
            if entry.is_null() {
                // SAFETY: `errno_ptr()` points to this thread's errno slot.
                let err_code = unsafe { *errno_ptr() };
                if err_code != 0 {
                    let err = std::io::Error::from_raw_os_error(err_code);
                    return Err(OrbitError::Io(format!(
                        "read source directory '{}': {err}",
                        display_dir.display()
                    )));
                }
                break;
            }
            // SAFETY: `entry` is non-null and `d_name` is NUL-terminated.
            let c_name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if c_name.to_bytes() == b"." || c_name.to_bytes() == b".." {
                continue;
            }
            names.push(c_name.to_owned());
        }
        names.sort();
        Ok(names)
    }

    fn errno_ptr() -> *mut libc::c_int {
        #[cfg(target_os = "linux")]
        // SAFETY: libc returns this thread's errno storage.
        unsafe {
            libc::__errno_location()
        }
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd"
        ))]
        // SAFETY: libc returns this thread's errno storage.
        unsafe {
            libc::__error()
        }
    }
}

#[cfg(not(unix))]
mod non_unix_source {
    use super::*;

    pub(super) fn validate_source_paths(
        paths: &[PathBuf],
    ) -> Result<Vec<OpenedSource>, OrbitError> {
        let mut validated = Vec::with_capacity(paths.len());
        for raw in paths {
            let canonical = reject_symlink_ancestors_for_source(raw)?;
            let meta = fs::symlink_metadata(&canonical).map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    OrbitError::InvalidInput(format!(
                        "source path '{}' does not exist",
                        raw.display()
                    ))
                } else {
                    OrbitError::Io(format!("inspect source path '{}': {err}", raw.display()))
                }
            })?;
            if meta.file_type().is_symlink() {
                return Err(OrbitError::InvalidInput(format!(
                    "source path '{}' must not be a symbolic link",
                    raw.display()
                )));
            }
            if meta.is_file() {
                validated.push(OpenedSource::File {
                    display_path: raw.display().to_string(),
                    canonical_path: canonical,
                });
            } else if meta.is_dir() {
                let mut files = Vec::new();
                collect_contained_source_dir_files(&canonical, &canonical, &mut files)?;
                files.sort_by(|left, right| left.1.cmp(&right.1));
                validated.push(OpenedSource::Directory { files });
            } else {
                return Err(OrbitError::InvalidInput(format!(
                    "source path '{}' must be a regular file or directory",
                    raw.display()
                )));
            }
        }
        Ok(validated)
    }

    fn reject_symlink_ancestors_for_source(raw: &Path) -> Result<PathBuf, OrbitError> {
        if raw.as_os_str().is_empty() {
            return Err(OrbitError::InvalidInput(
                "source path must not be empty".to_string(),
            ));
        }
        let full = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|err| OrbitError::Io(format!("resolve current directory: {err}")))?
                .join(raw)
        };
        let mut current = PathBuf::new();
        for component in full.components() {
            match component {
                Component::Prefix(prefix) => current.push(prefix.as_os_str()),
                Component::RootDir => current.push(component.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !current.pop() {
                        return Err(OrbitError::InvalidInput(format!(
                            "source path '{}' escapes filesystem root",
                            raw.display()
                        )));
                    }
                }
                Component::Normal(segment) => {
                    current.push(segment);
                    let meta = fs::symlink_metadata(&current).map_err(|err| {
                        if err.kind() == std::io::ErrorKind::NotFound {
                            OrbitError::InvalidInput(format!(
                                "source path '{}' does not exist",
                                raw.display()
                            ))
                        } else {
                            OrbitError::Io(format!(
                                "inspect source path '{}': {err}",
                                current.display()
                            ))
                        }
                    })?;
                    if meta.file_type().is_symlink() {
                        return Err(OrbitError::InvalidInput(format!(
                            "source path '{}' traverses symbolic link '{}'",
                            raw.display(),
                            current.display()
                        )));
                    }
                }
            }
        }
        fs::canonicalize(&current).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                OrbitError::InvalidInput(format!("source path '{}' does not exist", raw.display()))
            } else {
                OrbitError::Io(format!(
                    "canonicalize source path '{}': {err}",
                    raw.display()
                ))
            }
        })
    }

    fn collect_contained_source_dir_files(
        canonical_root: &Path,
        dir: &Path,
        out: &mut Vec<(String, PathBuf, u64)>,
    ) -> Result<(), OrbitError> {
        let entries = fs::read_dir(dir).map_err(|err| {
            OrbitError::Io(format!("read source directory '{}': {err}", dir.display()))
        })?;
        for entry in entries {
            let entry = entry.map_err(|err| {
                OrbitError::Io(format!(
                    "read entry in source directory '{}': {err}",
                    dir.display()
                ))
            })?;
            let child = entry.path();
            let meta = fs::symlink_metadata(&child).map_err(|err| {
                OrbitError::Io(format!("inspect source entry '{}': {err}", child.display()))
            })?;
            if meta.file_type().is_symlink() {
                return Err(OrbitError::InvalidInput(format!(
                    "source directory '{}' contains symbolic link '{}'",
                    canonical_root.display(),
                    child.display()
                )));
            }
            let canonical_child = fs::canonicalize(&child).map_err(|err| {
                OrbitError::Io(format!(
                    "canonicalize source entry '{}': {err}",
                    child.display()
                ))
            })?;
            if !canonical_child.starts_with(canonical_root) {
                return Err(OrbitError::InvalidInput(format!(
                    "source entry '{}' escapes source directory '{}'",
                    child.display(),
                    canonical_root.display()
                )));
            }
            if meta.is_dir() {
                collect_contained_source_dir_files(canonical_root, &canonical_child, out)?;
            } else if meta.is_file() {
                out.push((
                    canonical_child.display().to_string(),
                    canonical_child,
                    meta.len(),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn read_source_file_no_follow(path: &Path) -> Result<Vec<u8>, OrbitError> {
        let mut options = OpenOptions::new();
        options.read(true);
        apply_no_follow_flags(&mut options);
        let mut file = options.open(path).map_err(|err| {
            OrbitError::Io(format!("open source file '{}': {err}", path.display()))
        })?;
        let meta = file.metadata().map_err(|err| {
            OrbitError::Io(format!("stat source file '{}': {err}", path.display()))
        })?;
        if !meta.is_file() {
            return Err(OrbitError::InvalidInput(format!(
                "source path '{}' must be a regular file",
                path.display()
            )));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|err| {
            OrbitError::Io(format!("read source file '{}': {err}", path.display()))
        })?;
        Ok(bytes)
    }
}

use chrono::{DateTime, Utc};
#[cfg(not(unix))]
use orbit_common::fs::io::apply_no_follow_flags;
use orbit_common::security::release::sha256_hex;
use orbit_common::security::token::random_hex;
use orbit_common::{ArtifactPayloadFault, NotFoundKind, OrbitError};
use orbit_types::task::{
    ArtifactManifestFileV2, ArtifactManifestV2, ArtifactPayloadLoss, TASK_ARTIFACT_SCHEMA_VERSION,
    TASK_ARTIFACTS_DIR_NAME, TaskEventRowV2, TaskWriteProvenance, validate_orb_task_id,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(unix))]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io::Read;
#[cfg(not(unix))]
use std::path::Component;
use std::path::{Path, PathBuf};

use super::{TaskV2Store, stamp_pending_events};
use crate::contract::{
    ArtifactBlobCondition, ArtifactBlobRepairAction, ArtifactBlobRepairEntry,
    ArtifactBlobRepairReport, ArtifactBlobRepairRequest,
};
use crate::driver::file::task_bundle::artifact_blob::{
    BlobReadError, has_contained_bundle_artifact_file, read_contained_bundle_artifact_file,
    reject_symlink_artifact_blob_components, remove_contained_bundle_artifact_file,
    resolve_contained_artifact_blob, write_contained_bundle_artifact_file_no_replace,
    write_contained_restored_artifact_blob,
};
use crate::driver::file::task_bundle::{
    ManifestBlobReadFailure, TaskBundleV2, read_artifact_manifest_at, read_verified_manifest_blob,
};
use crate::repository::task_bundle::{StatusWrite, next_event_id};

const PENDING_ARTIFACT_REPAIR_FILE_NAME: &str = ".repair-pending.yaml";

struct RepairHistoryEvent<'a> {
    operation_id: &'a str,
    at: DateTime<Utc>,
    actor: &'a str,
    note: String,
    write_provenance: Option<&'a TaskWriteProvenance>,
}

/// Full identity of one planned artifact blob repair persisted in the durable
/// repair journal so crash recovery matches only the exact original manifest
/// entry and never touches or falsely attributes an unrelated replacement.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingRepairEntry {
    path: String,
    blob: String,
    sha256: String,
    size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_payload_loss: Option<ArtifactPayloadLoss>,
}

/// Durable journal written inside `artifacts/.repair-pending.yaml` via
/// descriptor-relative no-follow/no-replace I/O before any restored blob or
/// manifest mutation takes effect, and removed only after the
/// `artifact_blobs_repaired` event with matching `operation_id` commits to
/// `events.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingArtifactBlobRepair {
    schema_version: u32,
    operation_id: String,
    at: DateTime<Utc>,
    by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    write_provenance: Option<TaskWriteProvenance>,
    #[serde(default)]
    restored_entries: Vec<PendingRepairEntry>,
    #[serde(default)]
    acknowledged_entries: Vec<PendingRepairEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    note: String,
}

/// One verified local source file whose bytes were read once via `O_NOFOLLOW`
/// from a kernel-pinned descriptor and hashed in memory.
struct VerifiedSourceBlob {
    display_path: String,
    bytes: Vec<u8>,
}

/// Full identity of a discovered entry, revalidated under the task lock before
/// any restore or loss acknowledgment is applied.
struct PlannedTaskEntry {
    file: ArtifactManifestFileV2,
    condition: ArtifactBlobCondition,
    detail: Option<String>,
}

struct SourceScanResult {
    matched: BTreeMap<(u64, String), VerifiedSourceBlob>,
    mismatches: Vec<String>,
}

#[cfg(unix)]
enum OpenedSource {
    File {
        display_path: String,
        file: File,
    },
    Directory {
        display_root: PathBuf,
        dir_fd: std::os::fd::OwnedFd,
    },
}

#[cfg(not(unix))]
enum OpenedSource {
    File {
        display_path: String,
        canonical_path: PathBuf,
    },
    Directory {
        files: Vec<(String, PathBuf, u64)>,
    },
}

impl TaskV2Store {
    /// Inspect or repair missing artifact payload blobs across registered task
    /// bundles in this workspace.
    ///
    /// When `request.confirm` is `false`, this operation is strictly read-only:
    /// it creates no lock files, modifies no manifests, and writes no blobs.
    /// When `request.confirm` is `true`, it runs inside the partition commit
    /// boundary and acquires each affected task's exclusive bundle write lock.
    pub(crate) fn repair_artifact_blobs(
        &self,
        request: &ArtifactBlobRepairRequest,
    ) -> Result<ArtifactBlobRepairReport, OrbitError> {
        let reason = validate_repair_request_inputs(request)?;
        let validated_sources = open_validated_sources(&request.source_paths)?;
        let targets = self.resolve_repair_targets(&request.task_ids)?;

        let mut pending_journal_tasks = BTreeSet::new();
        for (task_id, bundle_dir) in &targets {
            if has_pending_repair_journal(bundle_dir)? {
                pending_journal_tasks.insert(task_id.clone());
            }
        }
        if request.confirm
            && request.source_paths.is_empty()
            && !request.acknowledge_loss
            && pending_journal_tasks.is_empty()
        {
            return Err(OrbitError::InvalidInput(
                "--confirm requires at least one repair action: pass --source <PATH> to restore \
                 verified blobs, --acknowledge-loss --reason <TEXT> to mark unrecoverable missing \
                 blobs as lost, or both"
                    .to_string(),
            ));
        }

        // Before scanning for new work during `--confirm`, settle any leftover
        // `.repair-pending.yaml` journal from a prior interrupted repair so no
        // committed manifest/blob change ever loses its audit history event.
        if request.confirm {
            for task_id in &pending_journal_tasks {
                self.with_task_lock(task_id, || Ok(()))?;
            }
        }

        let mut scanned_entries = 0usize;
        let mut findings_by_task: BTreeMap<String, Vec<PlannedTaskEntry>> = BTreeMap::new();
        for (task_id, bundle_dir) in &targets {
            let Some(manifest) = read_artifact_manifest_for_inspection(bundle_dir)? else {
                continue;
            };
            let mut files = manifest.files;
            files.sort_by(|left, right| left.path.cmp(&right.path));
            let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
            for file in files {
                scanned_entries += 1;
                if let Some((condition, detail)) = inspect_blob_condition(&artifacts_root, &file)? {
                    findings_by_task
                        .entry(task_id.clone())
                        .or_default()
                        .push(PlannedTaskEntry {
                            file,
                            condition,
                            detail,
                        });
                }
            }
        }

        let needed_keys: BTreeSet<(u64, String)> = findings_by_task
            .values()
            .flatten()
            .filter(|entry| {
                matches!(
                    entry.condition,
                    ArtifactBlobCondition::Missing | ArtifactBlobCondition::AcknowledgedLoss
                )
            })
            .map(|entry| (entry.file.size_bytes, entry.file.sha256.clone()))
            .collect();

        let expected_blob_names: BTreeMap<String, BTreeSet<(u64, String)>> = {
            let mut map: BTreeMap<String, BTreeSet<(u64, String)>> = BTreeMap::new();
            for entry in findings_by_task.values().flatten() {
                if matches!(
                    entry.condition,
                    ArtifactBlobCondition::Missing | ArtifactBlobCondition::AcknowledgedLoss
                ) && let Some(name) = Path::new(&entry.file.blob)
                    .file_name()
                    .and_then(|value| value.to_str())
                {
                    map.entry(name.to_string())
                        .or_default()
                        .insert((entry.file.size_bytes, entry.file.sha256.clone()));
                }
            }
            map
        };

        let source_scan = scan_verified_sources(
            validated_sources,
            &needed_keys,
            &expected_blob_names,
            !needed_keys.is_empty(),
        )?;

        if request.confirm {
            if !source_scan.mismatches.is_empty() {
                return Err(OrbitError::InvalidInput(format!(
                    "verified source mismatch: {}",
                    source_scan.mismatches.join("; ")
                )));
            }
            let refused: Vec<String> = findings_by_task
                .iter()
                .flat_map(|(task_id, entries)| {
                    entries
                        .iter()
                        .filter(|entry| is_corrupt_or_containment(entry.condition))
                        .map(move |entry| {
                            format!(
                                "{task_id}:{} ({})",
                                entry.file.path,
                                entry.detail.as_deref().unwrap_or(entry.condition.as_str())
                            )
                        })
                })
                .collect();
            if !refused.is_empty() {
                return Err(OrbitError::InvalidInput(format!(
                    "refusing to repair damaged or uncontained artifact blob(s): {}",
                    refused.join("; ")
                )));
            }
        }

        if !request.confirm {
            return Ok(build_dry_run_report(
                targets.len(),
                scanned_entries,
                &findings_by_task,
                &source_scan.matched,
                request.acknowledge_loss,
            ));
        }

        let mut report_entries = Vec::new();
        let mut restored_entries = 0usize;
        let mut newly_acknowledged_entries = 0usize;
        let mut missing_entries = 0usize;
        let mut acknowledged_loss_entries = 0usize;
        let mut verified_local_matches = 0usize;
        let mut affected_tasks = BTreeSet::new();

        for (task_id, planned) in &findings_by_task {
            let needs_write = planned.iter().any(|entry| {
                let key = (entry.file.size_bytes, entry.file.sha256.clone());
                let has_match = source_scan.matched.contains_key(&key);
                has_match
                    || (request.acknowledge_loss
                        && entry.condition == ArtifactBlobCondition::Missing)
            });

            if !needs_write {
                for entry in planned {
                    affected_tasks.insert(task_id.clone());
                    let action = match entry.condition {
                        ArtifactBlobCondition::Missing => {
                            missing_entries += 1;
                            ArtifactBlobRepairAction::Unrecoverable
                        }
                        ArtifactBlobCondition::AcknowledgedLoss => {
                            acknowledged_loss_entries += 1;
                            ArtifactBlobRepairAction::AlreadyAcknowledged
                        }
                        _ => ArtifactBlobRepairAction::Refused,
                    };
                    report_entries.push(ArtifactBlobRepairEntry {
                        task_id: task_id.clone(),
                        artifact_path: entry.file.path.clone(),
                        blob: entry.file.blob.clone(),
                        expected_sha256: entry.file.sha256.clone(),
                        expected_size_bytes: entry.file.size_bytes,
                        condition: entry.condition,
                        local_match: false,
                        matched_source: None,
                        action,
                        payload_loss: entry.file.payload_loss.clone(),
                        detail: entry.detail.clone(),
                    });
                }
                continue;
            }

            let task_results = self.apply_task_blob_repairs(
                task_id,
                planned,
                &source_scan.matched,
                request,
                reason.as_deref(),
            )?;
            for item in task_results {
                affected_tasks.insert(task_id.clone());
                if item.local_match {
                    verified_local_matches += 1;
                }
                match item.condition {
                    ArtifactBlobCondition::Missing => missing_entries += 1,
                    ArtifactBlobCondition::AcknowledgedLoss => acknowledged_loss_entries += 1,
                    _ => {}
                }
                match item.action {
                    ArtifactBlobRepairAction::Restored => restored_entries += 1,
                    ArtifactBlobRepairAction::AcknowledgedLoss => newly_acknowledged_entries += 1,
                    _ => {}
                }
                report_entries.push(item);
            }
        }

        Ok(ArtifactBlobRepairReport {
            dry_run: false,
            scanned_tasks: targets.len(),
            scanned_entries,
            affected_tasks: affected_tasks.len(),
            missing_entries,
            acknowledged_loss_entries,
            verified_local_matches,
            restored_entries,
            newly_acknowledged_entries,
            corrupted_or_refused_entries: 0,
            entries: report_entries,
        })
    }

    /// Settle any pending `.repair-pending.yaml` journal for `task_id` while
    /// the caller holds the task's exclusive bundle write lock.
    ///
    /// Called automatically before every ordinary task mutation inside
    /// `with_task_lock` / `with_task_comment_lock` /
    /// `with_task_handed_off_comment_lock` as well as on repair retry so an
    /// interrupted repair never loses its audit history event or collides with
    /// subsequent sequential event IDs.
    pub(super) fn recover_pending_repair_journal(&self, task_id: &str) -> Result<bool, OrbitError> {
        let bundle_dir = match self.bundle_store.bundle_path(task_id) {
            Ok(path) => path,
            Err(OrbitError::NotFound { .. }) => return Ok(false),
            Err(err) => return Err(err),
        };
        let Some(raw_bytes) =
            read_contained_bundle_artifact_file(&bundle_dir, PENDING_ARTIFACT_REPAIR_FILE_NAME)?
        else {
            return Ok(false);
        };
        let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
        let raw = String::from_utf8(raw_bytes).map_err(|err| {
            OrbitError::Store(format!(
                "invalid UTF-8 in pending repair journal for {task_id}: {err}"
            ))
        })?;
        let journal: PendingArtifactBlobRepair = serde_yaml::from_str(&raw).map_err(|err| {
            OrbitError::Store(format!(
                "invalid pending repair journal for {task_id}: {err}"
            ))
        })?;
        if journal.schema_version != TASK_ARTIFACT_SCHEMA_VERSION {
            return Err(OrbitError::Store(format!(
                "unsupported pending repair journal schema_version {} for {task_id}",
                journal.schema_version
            )));
        }
        if journal.operation_id.trim().is_empty() {
            return Err(OrbitError::Store(format!(
                "pending repair journal for {task_id} is missing operation_id"
            )));
        }

        let mut bundle = self.bundle_store.read_bundle_lightweight(task_id)?;
        let already_recorded = bundle.events.iter().any(|event| {
            event.event_type == "artifact_blobs_repaired"
                && event.operation_id.as_deref() == Some(journal.operation_id.as_str())
        });
        if already_recorded {
            remove_pending_repair_journal(&bundle_dir)?;
            return Ok(false);
        }

        let mut actually_restored = Vec::new();
        let mut actually_acknowledged = Vec::new();
        if let Some(mut manifest) = bundle.artifact_manifest.take() {
            let mut manifest_needs_fix = false;
            for planned in &journal.restored_entries {
                let Some(file) = manifest.files.iter_mut().find(|file| {
                    file.path == planned.path
                        && file.blob == planned.blob
                        && file.sha256 == planned.sha256
                        && file.size_bytes == planned.size_bytes
                }) else {
                    continue;
                };
                match read_verified_manifest_blob(&artifacts_root, file) {
                    Ok(_) => {
                        if file.payload_loss.is_some()
                            && file.payload_loss == planned.expected_payload_loss
                        {
                            file.payload_loss = None;
                            manifest_needs_fix = true;
                        }
                        actually_restored.push(file.path.clone());
                    }
                    Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::Missing)) => {
                        // Definite absence: the crash occurred before this blob was published.
                    }
                    Err(ManifestBlobReadFailure::Payload(fault)) => {
                        return Err(OrbitError::Store(format!(
                            "pending repair journal recovery failed verifying restored blob \
                             '{task_id}:{}' ({fault:?}); journal preserved for retry",
                            file.path
                        )));
                    }
                    Err(ManifestBlobReadFailure::Error(error)) => {
                        return Err(error.into());
                    }
                }
            }
            for planned in &journal.acknowledged_entries {
                let Some(file) = manifest.files.iter().find(|file| {
                    file.path == planned.path
                        && file.blob == planned.blob
                        && file.sha256 == planned.sha256
                        && file.size_bytes == planned.size_bytes
                }) else {
                    continue;
                };
                let stamped_by_this_repair = file.payload_loss.as_ref().is_some_and(|loss| {
                    loss.acknowledged_at == journal.at
                        && loss.acknowledged_by == journal.by
                        && loss.reason == journal.reason.as_deref().unwrap_or_default()
                });
                if stamped_by_this_repair {
                    actually_acknowledged.push(file.path.clone());
                }
            }
            if manifest_needs_fix {
                let mut manifest_write = self.bundle_store.begin_manifest_write(task_id)?;
                manifest_write.publish_manifest(&manifest)?;
                manifest_write.finish()?;
            }
        }

        if !actually_restored.is_empty() || !actually_acknowledged.is_empty() {
            let note = if actually_restored.len() == journal.restored_entries.len()
                && actually_acknowledged.len() == journal.acknowledged_entries.len()
            {
                journal.note.clone()
            } else {
                build_repair_event_note(
                    &actually_restored,
                    &actually_acknowledged,
                    journal.reason.as_deref(),
                )
            };
            self.append_repair_history_event(
                task_id,
                &mut bundle,
                RepairHistoryEvent {
                    operation_id: &journal.operation_id,
                    at: journal.at,
                    actor: &journal.by,
                    note,
                    write_provenance: journal.write_provenance.as_ref(),
                },
            )?;
        }

        remove_pending_repair_journal(&bundle_dir)?;
        Ok(true)
    }

    fn resolve_repair_targets(
        &self,
        task_ids: &[String],
    ) -> Result<Vec<(String, PathBuf)>, OrbitError> {
        let bindings = self.registry.tasks_for_workspace(&self.workspace_id)?;
        let by_id: BTreeMap<String, PathBuf> = bindings
            .into_iter()
            .map(|binding| (binding.task_id, binding.canonical_path))
            .collect();
        if task_ids.is_empty() {
            return Ok(by_id.into_iter().collect());
        }
        let unique: BTreeSet<&str> = task_ids.iter().map(String::as_str).collect();
        let mut selected = Vec::with_capacity(unique.len());
        for task_id in unique {
            let Some(path) = by_id.get(task_id) else {
                return Err(OrbitError::not_found(
                    NotFoundKind::Task,
                    task_id.to_string(),
                ));
            };
            selected.push((task_id.to_string(), path.clone()));
        }
        Ok(selected)
    }

    fn apply_task_blob_repairs(
        &self,
        task_id: &str,
        planned: &[PlannedTaskEntry],
        matched_sources: &BTreeMap<(u64, String), VerifiedSourceBlob>,
        request: &ArtifactBlobRepairRequest,
        reason: Option<&str>,
    ) -> Result<Vec<ArtifactBlobRepairEntry>, OrbitError> {
        #[cfg(test)]
        fault_hook::run_before_task_lock(task_id);

        self.with_task_lock(task_id, || {
            let mut bundle = self.bundle_store.read_bundle_lightweight(task_id)?;
            let bundle_dir = self.bundle_store.bundle_path(task_id)?;
            let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
            let mut manifest = bundle.artifact_manifest.take().ok_or_else(|| {
                OrbitError::Store(format!(
                    "task '{task_id}' artifact manifest disappeared before repair"
                ))
            })?;

            // Bind full entry identity (path + blob + sha256 + size + condition)
            // under the exclusive lock so concurrent manifest updates can never
            // cause a stale scan to overwrite or mis-acknowledge a changed entry.
            let planned_by_path: BTreeMap<&str, &PlannedTaskEntry> = planned
                .iter()
                .map(|entry| (entry.file.path.as_str(), entry))
                .collect();

            let now = Utc::now();
            let mut planned_restore_entries = Vec::new();
            let mut planned_ack_entries = Vec::new();
            let mut planned_restore_paths = Vec::new();
            let mut planned_ack_paths = Vec::new();

            for (path, expected) in &planned_by_path {
                let Some(live_file) = manifest.files.iter().find(|file| file.path == *path) else {
                    return Err(OrbitError::Store(format!(
                        "task '{task_id}' artifact '{path}' changed concurrently (removed \
                         from manifest since scan); re-run `orbit doctor artifact-blobs`"
                    )));
                };
                if live_file.blob != expected.file.blob
                    || live_file.sha256 != expected.file.sha256
                    || live_file.size_bytes != expected.file.size_bytes
                {
                    return Err(OrbitError::Store(format!(
                        "task '{task_id}' artifact '{path}' changed concurrently (digest, \
                         size, or blob path differs from scan); re-run `orbit doctor \
                         artifact-blobs` to inspect current state"
                    )));
                }
                let Some((live_condition, live_detail)) =
                    inspect_blob_condition(&artifacts_root, live_file)?
                else {
                    return Err(OrbitError::Store(format!(
                        "task '{task_id}' artifact '{path}' changed concurrently (blob is no \
                         longer missing); re-run `orbit doctor artifact-blobs`"
                    )));
                };
                if is_corrupt_or_containment(live_condition) {
                    return Err(OrbitError::InvalidInput(format!(
                        "refusing to repair damaged or uncontained artifact blob \
                         '{task_id}:{path}': {}",
                        live_detail.as_deref().unwrap_or(live_condition.as_str())
                    )));
                }
                if live_condition != expected.condition {
                    return Err(OrbitError::Store(format!(
                        "task '{task_id}' artifact '{path}' changed concurrently (condition \
                         changed from {} to {}); re-run `orbit doctor artifact-blobs`",
                        expected.condition.as_str(),
                        live_condition.as_str()
                    )));
                }
                let key = (live_file.size_bytes, live_file.sha256.clone());
                if matched_sources.contains_key(&key) {
                    planned_restore_paths.push(live_file.path.clone());
                    planned_restore_entries.push(PendingRepairEntry {
                        path: live_file.path.clone(),
                        blob: live_file.blob.clone(),
                        sha256: live_file.sha256.clone(),
                        size_bytes: live_file.size_bytes,
                        expected_payload_loss: live_file.payload_loss.clone(),
                    });
                } else if request.acknowledge_loss
                    && live_condition == ArtifactBlobCondition::Missing
                {
                    planned_ack_paths.push(live_file.path.clone());
                    planned_ack_entries.push(PendingRepairEntry {
                        path: live_file.path.clone(),
                        blob: live_file.blob.clone(),
                        sha256: live_file.sha256.clone(),
                        size_bytes: live_file.size_bytes,
                        expected_payload_loss: None,
                    });
                }
            }

            let operation_id = format!("artifact-blob-repair-{}", random_hex(16)?);
            let event_note =
                build_repair_event_note(&planned_restore_paths, &planned_ack_paths, reason);

            // Write durable repair intent journal BEFORE touching any blob or
            // manifest, anchored on the verified bundle dirfd with no-replace
            // publication, so any crash settles the audit history event cleanly.
            if !planned_restore_entries.is_empty() || !planned_ack_entries.is_empty() {
                let journal = PendingArtifactBlobRepair {
                    schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                    operation_id: operation_id.clone(),
                    at: now,
                    by: request.actor.clone(),
                    write_provenance: request.write_provenance.clone(),
                    restored_entries: planned_restore_entries,
                    acknowledged_entries: planned_ack_entries,
                    reason: reason.map(ToOwned::to_owned),
                    note: event_note.clone(),
                };
                write_pending_repair_journal(&bundle_dir, &journal)?;
            }

            let mut restored_paths = Vec::new();
            let mut acknowledged_paths = Vec::new();
            let mut entries_out = Vec::new();
            let mut manifest_changed = false;

            let mut manifest_write = self.bundle_store.begin_manifest_write(task_id)?;

            for file in &mut manifest.files {
                let Some(expected) = planned_by_path.get(file.path.as_str()) else {
                    continue;
                };
                let key = (file.size_bytes, file.sha256.clone());
                if let Some(source_blob) = matched_sources.get(&key) {
                    if source_blob.bytes.len() as u64 != file.size_bytes
                        || sha256_hex(&source_blob.bytes) != file.sha256
                    {
                        return Err(OrbitError::InvalidInput(format!(
                            "verified source bytes no longer match expected SHA-256 and size \
                             for '{task_id}:{}'",
                            file.path
                        )));
                    }
                    write_contained_restored_artifact_blob(
                        &artifacts_root,
                        &file.blob,
                        &source_blob.bytes,
                    )?;
                    read_verified_manifest_blob(&artifacts_root, file).map_err(|failure| {
                        match failure {
                            ManifestBlobReadFailure::Payload(fault) => OrbitError::Store(format!(
                                "restored blob verification failed for '{task_id}:{}': \
                                 {fault:?}",
                                file.path
                            )),
                            ManifestBlobReadFailure::Error(error) => error.into(),
                        }
                    })?;
                    if file.payload_loss.take().is_some() {
                        manifest_changed = true;
                    }
                    restored_paths.push(file.path.clone());
                    entries_out.push(ArtifactBlobRepairEntry {
                        task_id: task_id.to_string(),
                        artifact_path: file.path.clone(),
                        blob: file.blob.clone(),
                        expected_sha256: file.sha256.clone(),
                        expected_size_bytes: file.size_bytes,
                        condition: expected.condition,
                        local_match: true,
                        matched_source: Some(source_blob.display_path.clone()),
                        action: ArtifactBlobRepairAction::Restored,
                        payload_loss: None,
                        detail: None,
                    });
                } else if request.acknowledge_loss
                    && expected.condition == ArtifactBlobCondition::Missing
                {
                    reject_symlink_artifact_blob_components(&artifacts_root, &file.blob)?;
                    if resolve_contained_artifact_blob(&artifacts_root, &file.blob)?.is_some() {
                        return Err(OrbitError::Store(format!(
                            "artifact blob '{task_id}:{}' reappeared before loss \
                             acknowledgment",
                            file.path
                        )));
                    }
                    let loss = ArtifactPayloadLoss {
                        acknowledged_at: now,
                        acknowledged_by: request.actor.clone(),
                        reason: reason
                            .ok_or_else(|| {
                                OrbitError::InvalidInput(
                                    "--acknowledge-loss requires a non-empty --reason".into(),
                                )
                            })?
                            .to_string(),
                    };
                    file.payload_loss = Some(loss.clone());
                    manifest_changed = true;
                    acknowledged_paths.push(file.path.clone());
                    entries_out.push(ArtifactBlobRepairEntry {
                        task_id: task_id.to_string(),
                        artifact_path: file.path.clone(),
                        blob: file.blob.clone(),
                        expected_sha256: file.sha256.clone(),
                        expected_size_bytes: file.size_bytes,
                        condition: expected.condition,
                        local_match: false,
                        matched_source: None,
                        action: ArtifactBlobRepairAction::AcknowledgedLoss,
                        payload_loss: Some(loss),
                        detail: None,
                    });
                } else {
                    let action = match expected.condition {
                        ArtifactBlobCondition::AcknowledgedLoss => {
                            ArtifactBlobRepairAction::AlreadyAcknowledged
                        }
                        _ => ArtifactBlobRepairAction::Unrecoverable,
                    };
                    entries_out.push(ArtifactBlobRepairEntry {
                        task_id: task_id.to_string(),
                        artifact_path: file.path.clone(),
                        blob: file.blob.clone(),
                        expected_sha256: file.sha256.clone(),
                        expected_size_bytes: file.size_bytes,
                        condition: expected.condition,
                        local_match: false,
                        matched_source: None,
                        action,
                        payload_loss: file.payload_loss.clone(),
                        detail: expected.detail.clone(),
                    });
                }
            }

            if manifest_changed {
                manifest_write.publish_manifest(&manifest)?;
            }
            manifest_write.finish()?;
            drop(manifest_write);

            #[cfg(test)]
            if let Some(error) = fault_hook::take_after_manifest_fault(task_id) {
                return Err(error);
            }

            if !restored_paths.is_empty() || !acknowledged_paths.is_empty() {
                self.append_repair_history_event(
                    task_id,
                    &mut bundle,
                    RepairHistoryEvent {
                        operation_id: &operation_id,
                        at: now,
                        actor: &request.actor,
                        note: event_note,
                        write_provenance: request.write_provenance.as_ref(),
                    },
                )?;
                remove_pending_repair_journal(&bundle_dir)?;
            }

            entries_out.sort_by(|left, right| left.artifact_path.cmp(&right.artifact_path));
            Ok(entries_out)
        })
    }

    fn append_repair_history_event(
        &self,
        task_id: &str,
        bundle: &mut TaskBundleV2,
        event: RepairHistoryEvent<'_>,
    ) -> Result<(), OrbitError> {
        let event_id = next_event_id(&bundle.events);
        let mut pending = self
            .bundle_store
            .begin_pending_write(task_id, StatusWrite::Kept)?;
        let mut pending_events = vec![TaskEventRowV2 {
            actor: None,
            schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
            event_id,
            at: event.at,
            by: event.actor.to_string(),
            event_type: "artifact_blobs_repaired".to_string(),
            note: Some(event.note),
            from_status: None,
            to_status: None,
            operation_id: Some(event.operation_id.to_string()),
            decision: None,
            surface: None,
            caller: None,
        }];
        stamp_pending_events(
            &mut bundle.events,
            &mut pending_events,
            event.write_provenance,
        );
        self.bundle_store.append_events(task_id, &pending_events)?;
        // Never regress envelope `updated_at` backward when settling a prior
        // repair after a newer event has already advanced the envelope timestamp.
        if event.at > bundle.envelope.updated_at {
            bundle.envelope.updated_at = event.at;
        }
        self.bundle_store
            .publish_pending_envelope(&mut pending, task_id, &bundle.envelope)?;
        pending.finish()?;
        drop(pending);
        self.publish_task_index(&bundle.envelope, "artifact blob repair")?;
        Ok(())
    }
}

fn build_repair_event_note(
    restored_paths: &[String],
    acknowledged_paths: &[String],
    reason: Option<&str>,
) -> String {
    let mut clauses = Vec::new();
    if !restored_paths.is_empty() {
        clauses.push(format!(
            "restored {} blob(s): {}",
            restored_paths.len(),
            restored_paths.join(", ")
        ));
    }
    if !acknowledged_paths.is_empty() {
        clauses.push(format!(
            "acknowledged {} unrecoverable lost blob(s) (reason: {}): {}",
            acknowledged_paths.len(),
            reason.unwrap_or_default(),
            acknowledged_paths.join(", ")
        ));
    }
    clauses.join("; ")
}

pub(super) fn has_pending_repair_journal(bundle_dir: &Path) -> Result<bool, OrbitError> {
    has_contained_bundle_artifact_file(bundle_dir, PENDING_ARTIFACT_REPAIR_FILE_NAME)
        .map_err(Into::into)
}

fn write_pending_repair_journal(
    bundle_dir: &Path,
    journal: &PendingArtifactBlobRepair,
) -> Result<(), OrbitError> {
    let yaml = serde_yaml::to_string(journal).map_err(|err| OrbitError::Store(err.to_string()))?;
    write_contained_bundle_artifact_file_no_replace(
        bundle_dir,
        PENDING_ARTIFACT_REPAIR_FILE_NAME,
        yaml.as_bytes(),
    )
    .map_err(Into::into)
}

fn remove_pending_repair_journal(bundle_dir: &Path) -> Result<(), OrbitError> {
    remove_contained_bundle_artifact_file(bundle_dir, PENDING_ARTIFACT_REPAIR_FILE_NAME)
        .map_err(Into::into)
}

fn validate_repair_request_inputs(
    request: &ArtifactBlobRepairRequest,
) -> Result<Option<String>, OrbitError> {
    if request.actor.trim().is_empty() {
        return Err(OrbitError::InvalidInput(
            "repair actor must not be empty".to_string(),
        ));
    }
    for task_id in &request.task_ids {
        validate_orb_task_id(task_id)?;
    }
    let trimmed_reason = request
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    if request.acknowledge_loss && trimmed_reason.is_none() {
        return Err(OrbitError::InvalidInput(
            "--acknowledge-loss requires a non-empty --reason".to_string(),
        ));
    }
    if !request.acknowledge_loss && trimmed_reason.is_some() {
        return Err(OrbitError::InvalidInput(
            "--reason is only valid together with --acknowledge-loss".to_string(),
        ));
    }
    Ok(trimmed_reason)
}

fn read_artifact_manifest_for_inspection(
    bundle_dir: &Path,
) -> Result<Option<ArtifactManifestV2>, OrbitError> {
    match fs::symlink_metadata(bundle_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(OrbitError::InvalidInput(format!(
                "task bundle directory '{}' must not be a symbolic link",
                bundle_dir.display()
            )));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(OrbitError::Io(err.to_string())),
    }
    match read_artifact_manifest_at(bundle_dir) {
        Ok(manifest) => Ok(manifest),
        Err(OrbitError::NotFound {
            kind: NotFoundKind::Task,
            ..
        }) => Ok(None),
        Err(error) => Err(error),
    }
}

fn inspect_blob_condition(
    artifacts_root: &Path,
    file: &ArtifactManifestFileV2,
) -> Result<Option<(ArtifactBlobCondition, Option<String>)>, OrbitError> {
    if let Err(error) = reject_symlink_artifact_blob_components(artifacts_root, &file.blob) {
        return match error {
            BlobReadError::OutsideRoot(blob) => Ok(Some((
                ArtifactBlobCondition::ContainmentViolation,
                Some(format!(
                    "artifact blob '{blob}' resolves outside or through a symbolic link in the \
                     task artifact directory"
                )),
            ))),
            other => Err(other.into()),
        };
    }
    match read_verified_manifest_blob(artifacts_root, file) {
        Ok(_) => Ok(None),
        Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::Missing)) => {
            if file.payload_loss.is_some() {
                Ok(Some((ArtifactBlobCondition::AcknowledgedLoss, None)))
            } else {
                Ok(Some((ArtifactBlobCondition::Missing, None)))
            }
        }
        Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::SizeMismatch)) => Ok(Some((
            ArtifactBlobCondition::SizeMismatch,
            Some(format!(
                "stored blob '{}' size does not match expected {} bytes",
                file.blob, file.size_bytes
            )),
        ))),
        Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::DigestMismatch)) => Ok(Some((
            ArtifactBlobCondition::DigestMismatch,
            Some(format!(
                "stored blob '{}' SHA-256 does not match expected {}",
                file.blob, file.sha256
            )),
        ))),
        Err(ManifestBlobReadFailure::Error(BlobReadError::OutsideRoot(blob))) => Ok(Some((
            ArtifactBlobCondition::ContainmentViolation,
            Some(format!(
                "artifact blob '{blob}' resolves outside or through a symbolic link in the task \
                 artifact directory"
            )),
        ))),
        Err(ManifestBlobReadFailure::Error(other)) => Err(other.into()),
    }
}

fn is_corrupt_or_containment(condition: ArtifactBlobCondition) -> bool {
    matches!(
        condition,
        ArtifactBlobCondition::SizeMismatch
            | ArtifactBlobCondition::DigestMismatch
            | ArtifactBlobCondition::ContainmentViolation
    )
}

fn build_dry_run_report(
    scanned_tasks: usize,
    scanned_entries: usize,
    findings_by_task: &BTreeMap<String, Vec<PlannedTaskEntry>>,
    matched_sources: &BTreeMap<(u64, String), VerifiedSourceBlob>,
    acknowledge_loss: bool,
) -> ArtifactBlobRepairReport {
    let mut entries = Vec::new();
    let mut missing_entries = 0usize;
    let mut acknowledged_loss_entries = 0usize;
    let mut verified_local_matches = 0usize;
    let mut corrupted_or_refused_entries = 0usize;
    let mut affected_tasks = BTreeSet::new();

    for (task_id, planned) in findings_by_task {
        for entry in planned {
            affected_tasks.insert(task_id.clone());
            let key = (entry.file.size_bytes, entry.file.sha256.clone());
            let matched = if matches!(
                entry.condition,
                ArtifactBlobCondition::Missing | ArtifactBlobCondition::AcknowledgedLoss
            ) {
                matched_sources.get(&key)
            } else {
                None
            };
            let local_match = matched.is_some();
            if local_match {
                verified_local_matches += 1;
            }
            let action = match entry.condition {
                ArtifactBlobCondition::Missing => {
                    missing_entries += 1;
                    if local_match {
                        ArtifactBlobRepairAction::WouldRestore
                    } else if acknowledge_loss {
                        ArtifactBlobRepairAction::WouldAcknowledgeLoss
                    } else {
                        ArtifactBlobRepairAction::Unrecoverable
                    }
                }
                ArtifactBlobCondition::AcknowledgedLoss => {
                    acknowledged_loss_entries += 1;
                    if local_match {
                        ArtifactBlobRepairAction::WouldRestore
                    } else {
                        ArtifactBlobRepairAction::AlreadyAcknowledged
                    }
                }
                ArtifactBlobCondition::SizeMismatch
                | ArtifactBlobCondition::DigestMismatch
                | ArtifactBlobCondition::ContainmentViolation => {
                    corrupted_or_refused_entries += 1;
                    ArtifactBlobRepairAction::Refused
                }
            };
            entries.push(ArtifactBlobRepairEntry {
                task_id: task_id.clone(),
                artifact_path: entry.file.path.clone(),
                blob: entry.file.blob.clone(),
                expected_sha256: entry.file.sha256.clone(),
                expected_size_bytes: entry.file.size_bytes,
                condition: entry.condition,
                local_match,
                matched_source: matched.map(|source| source.display_path.clone()),
                action,
                payload_loss: entry.file.payload_loss.clone(),
                detail: entry.detail.clone(),
            });
        }
    }

    ArtifactBlobRepairReport {
        dry_run: true,
        scanned_tasks,
        scanned_entries,
        affected_tasks: affected_tasks.len(),
        missing_entries,
        acknowledged_loss_entries,
        verified_local_matches,
        restored_entries: 0,
        newly_acknowledged_entries: 0,
        corrupted_or_refused_entries,
        entries,
    }
}

fn open_validated_sources(paths: &[PathBuf]) -> Result<Vec<OpenedSource>, OrbitError> {
    #[cfg(unix)]
    {
        paths
            .iter()
            .map(|raw| unix_source::open_source_no_follow(raw))
            .collect()
    }
    #[cfg(not(unix))]
    {
        non_unix_source::validate_source_paths(paths)
    }
}

fn scan_verified_sources(
    sources: Vec<OpenedSource>,
    needed_keys: &BTreeSet<(u64, String)>,
    expected_blob_names: &BTreeMap<String, BTreeSet<(u64, String)>>,
    has_missing_targets: bool,
) -> Result<SourceScanResult, OrbitError> {
    let needed_sizes: BTreeSet<u64> = needed_keys.iter().map(|(size, _)| *size).collect();
    let mut matched: BTreeMap<(u64, String), VerifiedSourceBlob> = BTreeMap::new();
    let mut mismatches = Vec::new();

    for source in sources {
        match source {
            #[cfg(unix)]
            OpenedSource::File {
                display_path,
                mut file,
            } => {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).map_err(|err| {
                    OrbitError::Io(format!("read source file '{display_path}': {err}"))
                })?;
                record_explicit_file_scan(
                    &display_path,
                    bytes,
                    needed_keys,
                    has_missing_targets,
                    &mut matched,
                    &mut mismatches,
                );
            }
            #[cfg(unix)]
            OpenedSource::Directory {
                display_root,
                dir_fd,
            } => {
                let targets = unix_source::DirScanTargets {
                    display_root: &display_root,
                    needed_keys,
                    needed_sizes: &needed_sizes,
                    expected_blob_names,
                };
                unix_source::scan_source_dir_fd(
                    &display_root,
                    &dir_fd,
                    &targets,
                    &mut matched,
                    &mut mismatches,
                )?;
            }
            #[cfg(not(unix))]
            OpenedSource::File {
                display_path,
                canonical_path,
            } => {
                let bytes = non_unix_source::read_source_file_no_follow(&canonical_path)?;
                record_explicit_file_scan(
                    &display_path,
                    bytes,
                    needed_keys,
                    has_missing_targets,
                    &mut matched,
                    &mut mismatches,
                );
            }
            #[cfg(not(unix))]
            OpenedSource::Directory { files } => {
                for (display_path, canonical_path, file_size) in files {
                    let named_targets = canonical_path
                        .file_name()
                        .and_then(|value| value.to_str())
                        .and_then(|name| expected_blob_names.get(name));
                    if !needed_sizes.contains(&file_size) && named_targets.is_none() {
                        continue;
                    }
                    let bytes = non_unix_source::read_source_file_no_follow(&canonical_path)?;
                    record_dir_file_scan(
                        &display_path,
                        bytes,
                        needed_keys,
                        named_targets,
                        &mut matched,
                        &mut mismatches,
                    );
                }
            }
        }
    }

    Ok(SourceScanResult {
        matched,
        mismatches,
    })
}

fn record_explicit_file_scan(
    display_path: &str,
    bytes: Vec<u8>,
    needed_keys: &BTreeSet<(u64, String)>,
    has_missing_targets: bool,
    matched: &mut BTreeMap<(u64, String), VerifiedSourceBlob>,
    mismatches: &mut Vec<String>,
) {
    let len = bytes.len() as u64;
    let digest = sha256_hex(&bytes);
    let key = (len, digest.clone());
    if needed_keys.contains(&key) {
        matched.entry(key).or_insert(VerifiedSourceBlob {
            display_path: display_path.to_string(),
            bytes,
        });
    } else if has_missing_targets {
        mismatches.push(format!(
            "source file '{display_path}' ({len} bytes, sha256={digest}) does not match any \
             missing artifact blob's expected SHA-256 and byte size"
        ));
    }
}

fn record_dir_file_scan(
    display_path: &str,
    bytes: Vec<u8>,
    needed_keys: &BTreeSet<(u64, String)>,
    named_targets: Option<&BTreeSet<(u64, String)>>,
    matched: &mut BTreeMap<(u64, String), VerifiedSourceBlob>,
    mismatches: &mut Vec<String>,
) {
    let len = bytes.len() as u64;
    let digest = sha256_hex(&bytes);
    let key = (len, digest.clone());
    if needed_keys.contains(&key) {
        matched.entry(key).or_insert(VerifiedSourceBlob {
            display_path: display_path.to_string(),
            bytes,
        });
    } else if let Some(expected_set) = named_targets {
        let expected_summary = expected_set
            .iter()
            .map(|(size, sha)| format!("{size} bytes, sha256={sha}"))
            .collect::<Vec<_>>()
            .join(" or ");
        mismatches.push(format!(
            "source file '{display_path}' ({len} bytes, sha256={digest}) does not match expected \
             {expected_summary}"
        ));
    }
}

#[cfg(test)]
pub(crate) mod fault_hook {
    use orbit_common::OrbitError;
    use std::cell::RefCell;
    #[cfg(unix)]
    use std::path::Path;

    type HookFn = Box<dyn FnOnce(&str)>;

    #[cfg(unix)]
    type PathHookFn = Box<dyn FnOnce(&Path)>;

    thread_local! {
        static AFTER_MANIFEST_FAULT: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
        static BEFORE_TASK_LOCK: RefCell<Option<HookFn>> = const { RefCell::new(None) };
        #[cfg(unix)]
        static READDIR_ERRNO: RefCell<Option<(usize, libc::c_int)>> = const { RefCell::new(None) };
        #[cfg(unix)]
        static BEFORE_SOURCE_FILE_OPEN: RefCell<Option<PathHookFn>> = const { RefCell::new(None) };
    }

    pub(crate) fn arm_after_manifest_fault(task_id: Option<String>) {
        AFTER_MANIFEST_FAULT.with(|slot| *slot.borrow_mut() = Some(task_id));
    }

    pub(crate) fn clear_after_manifest_fault() {
        AFTER_MANIFEST_FAULT.with(|slot| *slot.borrow_mut() = None);
    }

    pub(super) fn take_after_manifest_fault(task_id: &str) -> Option<OrbitError> {
        AFTER_MANIFEST_FAULT.with(|slot| {
            let mut guard = slot.borrow_mut();
            let matches = match guard.as_ref() {
                Some(Some(expected)) => expected == task_id,
                Some(None) => true,
                None => false,
            };
            if matches {
                *guard = None;
                Some(OrbitError::Store(format!(
                    "injected crash after manifest commit before repair event for {task_id}"
                )))
            } else {
                None
            }
        })
    }

    pub(crate) fn set_before_task_lock(hook: impl FnOnce(&str) + 'static) {
        BEFORE_TASK_LOCK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    pub(super) fn run_before_task_lock(task_id: &str) {
        let hook = BEFORE_TASK_LOCK.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook(task_id);
        }
    }

    #[cfg(unix)]
    pub(crate) fn arm_readdir_errno_after(entries_seen: usize, err_code: libc::c_int) {
        READDIR_ERRNO.with(|slot| *slot.borrow_mut() = Some((entries_seen, err_code)));
    }

    #[cfg(unix)]
    pub(crate) fn clear_readdir_errno() {
        READDIR_ERRNO.with(|slot| *slot.borrow_mut() = None);
    }

    #[cfg(unix)]
    pub(super) fn take_readdir_errno(entries_seen: usize) -> Option<libc::c_int> {
        READDIR_ERRNO.with(|slot| {
            let mut guard = slot.borrow_mut();
            if guard.is_some_and(|(after, _)| entries_seen >= after) {
                guard.take().map(|(_, code)| code)
            } else {
                None
            }
        })
    }

    #[cfg(unix)]
    pub(crate) fn set_before_source_file_open(hook: impl FnOnce(&Path) + 'static) {
        BEFORE_SOURCE_FILE_OPEN.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    #[cfg(unix)]
    pub(crate) fn clear_before_source_file_open() {
        BEFORE_SOURCE_FILE_OPEN.with(|slot| *slot.borrow_mut() = None);
    }

    #[cfg(unix)]
    pub(super) fn run_before_source_file_open(path: &Path) {
        let hook = BEFORE_SOURCE_FILE_OPEN.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook(path);
        }
    }
}
