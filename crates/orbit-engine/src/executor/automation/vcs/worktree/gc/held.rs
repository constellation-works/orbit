//! Directories held open by no-follow descriptors.
//!
//! A path is re-resolved on every use, so a component replaced after a check
//! redirects whatever the path is used for next. A descriptor stays bound to
//! the directory it opened. Every operation here addresses one entry of a held
//! directory and never follows a symlink, so replacing an ancestor or the entry
//! itself after it was checked cannot redirect a permission change, traversal
//! or unlink outside the held tree.

use orbit_common::fs::io::dir_at;
use std::ffi::{CStr, CString, OsStr};
#[cfg(target_os = "linux")]
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path};

/// Linux path descriptors can hold directories without read access.
#[cfg(target_os = "linux")]
const HELD_FLAGS: libc::c_int =
    libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// Darwin has no O_PATH. Require read access at open time and fail closed
/// otherwise; fchmod can restore owner write/search access through this fd.
/// Do not emulate O_PATH with a checked path or a /dev/fd path.
#[cfg(target_os = "macos")]
const HELD_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// Listing reopens a held directory's own `.`, which is never a symlink.
const LIST_FLAGS: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;

const OWNER_RWX: libc::mode_t = 0o700;

/// The device and inode an entry had when it was observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Identity {
    device: libc::dev_t,
    inode: libc::ino_t,
}

/// What a no-follow stat of one entry saw.
pub(super) struct Entry {
    pub(super) identity: Identity,
    /// A real directory, not a symlink to one.
    pub(super) is_directory: bool,
}

pub(super) struct HeldDirectory {
    fd: OwnedFd,
    identity: Identity,
    mode: libc::mode_t,
}

impl HeldDirectory {
    /// Open an absolute path from `/`, one component at a time, without
    /// following a symlink anywhere along it.
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let mut held = Self::from_fd(dir_at::open_at(libc::AT_FDCWD, c"/", HELD_FLAGS)?)?;
        for component in path.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => held = held.open_child(&entry_name(name)?)?,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("'{}' is not an absolute canonical path", path.display()),
                    ));
                }
            }
        }
        Ok(held)
    }

    pub(super) fn identity(&self) -> Identity {
        self.identity
    }

    /// Open a child directory. A symlink is refused (`ELOOP`), never followed.
    pub(super) fn open_child(&self, name: &CStr) -> io::Result<Self> {
        Self::from_fd(dir_at::open_at(self.fd.as_raw_fd(), name, HELD_FLAGS)?)
    }

    /// Open a child directory only while it is still the observed one.
    pub(super) fn open_entry(&self, name: &CStr, expected: Identity) -> io::Result<Self> {
        let child = self.open_child(name)?;
        if child.identity != expected {
            return Err(replaced(name));
        }
        Ok(child)
    }

    /// Stat one entry without following it.
    pub(super) fn entry(&self, name: &CStr) -> io::Result<Entry> {
        let metadata = dir_at::fstat_at_no_follow(self.fd.as_raw_fd(), name)?;
        Ok(Entry {
            identity: identity(&metadata),
            is_directory: metadata.st_mode & libc::S_IFMT == libc::S_IFDIR,
        })
    }

    /// The names of this directory's entries, without `.` and `..`.
    pub(super) fn names(&self) -> io::Result<Vec<CString>> {
        // Opening `.` gives the read its own offset and descriptor. `.` is
        // never a symlink, so this open does not pass `O_NOFOLLOW`.
        dir_at::read_dir_names_at(self.fd.as_raw_fd(), c".", LIST_FLAGS)
    }

    /// The summed size of every entry beneath this directory.
    pub(super) fn contents_bytes(&self) -> io::Result<u64> {
        let mut total = 0u64;
        for name in self.names()? {
            let metadata = dir_at::fstat_at_no_follow(self.fd.as_raw_fd(), &name)?;
            total = total.saturating_add(u64::try_from(metadata.st_size).unwrap_or(0));
            if metadata.st_mode & libc::S_IFMT == libc::S_IFDIR {
                let child = self.open_entry(&name, identity(&metadata))?;
                total = total.saturating_add(child.contents_bytes()?);
            }
        }
        Ok(total)
    }

    /// Remove the child directory `name` and everything beneath it, while it
    /// is still the `expected` directory.
    ///
    /// Owner access is restored to each directory through its own descriptor
    /// before its entries are unlinked, so a read-only directory a test left
    /// behind cannot stop the removal midway. Symlinks inside are unlinked,
    /// never followed. After the opening identity check, only the final
    /// unlink of `name` addresses it by name again: that removes an empty
    /// directory, so a substitute that took the name in that instant is
    /// refused unless it is empty.
    pub(super) fn remove_directory(&self, name: &CStr, expected: Identity) -> io::Result<()> {
        let directory = self.open_entry(name, expected)?;
        if directory.mode & OWNER_RWX != OWNER_RWX {
            // A path descriptor cannot be passed to fchmod. Its /proc link
            // names exactly the held inode, never a path that can move.
            #[cfg(target_os = "linux")]
            fs::set_permissions(
                format!("/proc/self/fd/{}", directory.fd.as_raw_fd()),
                fs::Permissions::from_mode((directory.mode | OWNER_RWX) & 0o7777),
            )?;
            #[cfg(target_os = "macos")]
            {
                // SAFETY: the readable no-follow descriptor is still bound
                // to the expected directory, even if its name was replaced.
                if unsafe {
                    libc::fchmod(
                        directory.fd.as_raw_fd(),
                        (directory.mode | OWNER_RWX) & 0o7777,
                    )
                } < 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        for child in directory.names()? {
            let entry = directory.entry(&child)?;
            if entry.is_directory {
                directory.remove_directory(&child, entry.identity)?;
            } else {
                // A type swap to a directory fails rather than switching to
                // directory removal; a symlink is unlinked, not followed.
                dir_at::unlink_at(directory.fd.as_raw_fd(), &child, 0)?;
            }
        }
        if self.entry(name)?.identity != expected {
            return Err(replaced(name));
        }
        dir_at::unlink_at(self.fd.as_raw_fd(), name, libc::AT_REMOVEDIR)
    }

    fn from_fd(fd: OwnedFd) -> io::Result<Self> {
        let metadata = dir_at::fstat_fd(fd.as_raw_fd())?;
        Ok(Self {
            fd,
            identity: identity(&metadata),
            mode: metadata.st_mode,
        })
    }
}

/// One path component as the C string the descriptor-relative calls take.
pub(super) fn entry_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

fn replaced(name: &CStr) -> io::Error {
    io::Error::other(format!(
        "'{}' was replaced after it was checked",
        name.to_string_lossy()
    ))
}

// Keep native types: Darwin dev_t is signed, unlike Linux dev_t.
fn identity(metadata: &libc::stat) -> Identity {
    Identity {
        device: metadata.st_dev,
        inode: metadata.st_ino,
    }
}
