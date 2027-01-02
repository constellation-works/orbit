//! Descriptor-relative recovery source traversal.

use orbit_common::OrbitError;
use orbit_common::fs::io::dir_at;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use super::{OpenedSource, VerifiedSourceBlob, record_dir_file_scan};
#[cfg(test)]
use crate::task::artifact_repair::fault_hook;

pub(super) struct DirScanTargets<'a> {
    pub(super) display_root: &'a Path,
    pub(super) needed_keys: &'a BTreeSet<(u64, String)>,
    pub(super) needed_sizes: &'a BTreeSet<u64>,
    pub(super) expected_blob_names: &'a BTreeMap<String, BTreeSet<(u64, String)>>,
}

fn is_eloop(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(libc::ELOOP)
}

fn is_enotdir(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(libc::ENOTDIR)
}

fn open_root_slash() -> Result<OwnedFd, OrbitError> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    dir_at::open_at(libc::AT_FDCWD, c"/", flags)
        .map_err(|err| OrbitError::Io(format!("open root directory '/': {err}")))
}

fn open_dir_at_no_follow(dir: &OwnedFd, name: &CStr) -> std::io::Result<OwnedFd> {
    dir_at::open_dir_no_follow(dir.as_raw_fd(), name)
}

fn fstat_at_no_follow(dir: &OwnedFd, name: &CStr) -> std::io::Result<libc::stat> {
    dir_at::fstat_at_no_follow(dir.as_raw_fd(), name)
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
        let file = match dir_at::open_at(dir_fd.as_raw_fd(), &leaf_c, flags) {
            Ok(fd) => File::from(fd),
            Err(err) if is_eloop(&err) => {
                return Err(OrbitError::InvalidInput(format!(
                    "source path '{}' must not be a symbolic link",
                    raw.display()
                )));
            }
            Err(err) => {
                return Err(OrbitError::Io(format!(
                    "open source file '{}': {err}",
                    raw.display()
                )));
            }
        };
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

/// Recursively scan a kernel-pinned source directory descriptor.
///
/// Each entry is inspected without following a symlink and opened from that
/// pinned descriptor, never by reopening a pathname.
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
            let mut file = match dir_at::open_at(dir_fd.as_raw_fd(), &name, flags) {
                Ok(fd) => File::from(fd),
                Err(err) if is_eloop(&err) => {
                    return Err(OrbitError::InvalidInput(format!(
                        "source directory '{}' contains symbolic link '{}'",
                        display_root.display(),
                        child_display.display()
                    )));
                }
                Err(err) => {
                    return Err(OrbitError::Io(format!(
                        "open source file '{}': {err}",
                        child_display.display()
                    )));
                }
            };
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

fn read_dir_entry_names(dir_fd: &OwnedFd, display_dir: &Path) -> Result<Vec<CString>, OrbitError> {
    // Duplicate the pinned directory descriptor so the entry read consumes
    // only the duplicate and leaves `dir_fd` valid for later opens.
    let mut names = match dir_at::read_dir_entry_names_before(dir_fd, inject_readdir_errno) {
        Ok(names) => names,
        Err(dir_at::DirEntryReadError::Duplicate(err)) => {
            return Err(OrbitError::Io(format!(
                "dup source directory '{}': {err}",
                display_dir.display()
            )));
        }
        Err(dir_at::DirEntryReadError::Read(err)) => {
            return Err(OrbitError::Io(format!(
                "read source directory '{}': {err}",
                display_dir.display()
            )));
        }
    };
    names.sort();
    Ok(names)
}

fn inject_readdir_errno(entries_seen: usize) -> Option<libc::c_int> {
    #[cfg(test)]
    {
        fault_hook::take_readdir_errno(entries_seen)
    }
    #[cfg(not(test))]
    {
        let _ = entries_seen;
        None
    }
}
