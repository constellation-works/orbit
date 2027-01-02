//! Opening a file beneath a directory without following a link on the way.

use std::fs::File;
use std::io;
use std::path::Path;

/// Open `relative` beneath the directory `root` for reading, one component at
/// a time, each relative to the descriptor of the one before.
///
/// No component is followed through a symbolic link: a link met anywhere on
/// the walk, including one that replaced a directory after the caller resolved
/// the path, fails the open, so the file read is the one at that path below
/// `root`. `root` itself is opened as given; resolve it first. `relative`
/// holds plain names only: a root, prefix, `.` or `..` component is refused.
/// An empty `relative` opens `root`.
///
/// Every descriptor is close-on-exec and nonblocking, so a FIFO cannot stall
/// the open. The caller checks what kind of file it got.
#[cfg(unix)]
pub fn open_read_only_beneath(root: &Path, relative: &Path) -> io::Result<File> {
    walk(|| File::open(root), root, relative)
}

/// [`open_read_only_beneath`] from a directory the caller already holds open,
/// so the walk starts in that directory whatever its path names by now.
#[cfg(unix)]
pub fn open_read_only_beneath_handle(directory: &File, relative: &Path) -> io::Result<File> {
    walk(|| directory.try_clone(), Path::new(""), relative)
}

/// The walk from the directory `start` opens, naming refusals under `root`.
#[cfg(unix)]
fn walk(
    start: impl FnOnce() -> io::Result<File>,
    root: &Path,
    relative: &Path,
) -> io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;

    let names = relative
        .components()
        .map(|component| match component {
            Component::Normal(name) => CString::new(name.as_bytes()).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("path '{}' contains a NUL byte", relative.display()),
                )
            }),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "path '{}' is not a plain path below '{}'",
                    relative.display(),
                    root.display()
                ),
            )),
        })
        .collect::<io::Result<Vec<_>>>()?;
    let mut current = start()?;
    let mut walked = root.to_path_buf();
    for (index, name) in names.iter().enumerate() {
        let directory = index + 1 < names.len();
        let flags = libc::O_RDONLY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | libc::O_NONBLOCK
            | if directory { libc::O_DIRECTORY } else { 0 };
        walked.push(std::ffi::OsStr::from_bytes(name.as_bytes()));
        // SAFETY: `current` is a live descriptor and `name` is one
        // NUL-terminated component; a successful open returns a new descriptor.
        let fd = unsafe { libc::openat(current.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            let error = io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                Some(libc::ELOOP) => io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("'{}' is a symbolic link", walked.display()),
                ),
                Some(libc::ENOTDIR) => io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "'{}' is a symbolic link or not a directory",
                        walked.display()
                    ),
                ),
                _ => error,
            });
        }
        // SAFETY: the descriptor was just opened and has no other owner.
        current = unsafe { File::from_raw_fd(fd) };
    }
    Ok(current)
}
