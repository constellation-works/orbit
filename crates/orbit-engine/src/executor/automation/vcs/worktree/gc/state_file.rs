//! The one way collection reads a file in a worktree's Git directory. A worker
//! can write there, so a link, a pipe or a long file is refused unread, as is
//! a file whose directory changed during the read.

#[cfg(all(unix, feature = "test-support"))]
mod read_fixture {
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;

    /// A point within one state-file read where a fixture can act.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum StateReadBoundary {
        /// The file's directory is open and the file is not.
        DirectoryHeld,
        /// The file has been read and its directory not yet checked again.
        FileRead,
    }

    type Hook = Rc<dyn Fn(StateReadBoundary, &Path)>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Run `hook` with the path of each state file collection reads, at both
    /// boundaries of the read, on this thread, for one fixture operation.
    pub fn with_state_read_hook<T>(
        hook: impl Fn(StateReadBoundary, &Path) + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Restore(Option<Hook>);
        impl Drop for Restore {
            fn drop(&mut self) {
                HOOK.with(|slot| *slot.borrow_mut() = self.0.take());
            }
        }
        let _restore = Restore(HOOK.with(|slot| slot.replace(Some(Rc::new(hook)))));
        operation()
    }

    pub(super) fn reached(boundary: StateReadBoundary, path: &Path) {
        let hook = HOOK.with(|slot| slot.borrow().clone());
        if let Some(hook) = hook {
            hook(boundary, path);
        }
    }
}

#[cfg(not(unix))]
use orbit_common::fs::io::apply_no_follow_flags;
#[cfg(unix)]
use orbit_common::fs::io::{open_read_only_beneath, open_read_only_beneath_handle};
use std::fs::File;
use std::io::{ErrorKind, Read};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[cfg(all(unix, feature = "test-support"))]
pub use read_fixture::{StateReadBoundary, with_state_read_hook};

/// A file holding one object id and a newline.
pub(super) const OBJECT_ID_LIMIT: u64 = 128;

/// A file holding a ref name, a path or a lock reason.
pub(super) const NAME_LIMIT: u64 = 4096;

/// The raw bytes of the state file `name` under the worktree Git directory
/// `admin`, `None` when there is none.
///
/// The directory holding the file is opened once, from `admin` down with no
/// link followed, and the file is opened relative to that descriptor. The read
/// is refused unless the path still names that directory afterwards: one moved
/// aside or replaced proves nothing about what is recorded there now.
#[cfg(unix)]
pub(super) fn read_bytes(admin: &Path, name: &str, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    let state = Path::new(name);
    let (Some(above), Some(entry), Some(file_name)) =
        (admin.parent(), admin.file_name(), state.file_name())
    else {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "not a file in a Git directory",
        ));
    };
    let below = Path::new(entry).join(state.parent().unwrap_or(Path::new("")));

    let directory = match open_read_only_beneath(above, &below) {
        Ok(directory) => directory,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let held = directory.metadata()?;
    if !held.is_dir() {
        return Err(std::io::Error::other("its directory is not a directory"));
    }
    #[cfg(feature = "test-support")]
    read_fixture::reached(StateReadBoundary::DirectoryHeld, &admin.join(name));

    let read = match open_read_only_beneath_handle(&directory, Path::new(file_name)) {
        Ok(file) => bounded(file, limit).map(Some),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    #[cfg(feature = "test-support")]
    read_fixture::reached(StateReadBoundary::FileRead, &admin.join(name));

    let unchanged = open_read_only_beneath(above, &below)
        .and_then(|now| now.metadata())
        .is_ok_and(|now| (now.dev(), now.ino()) == (held.dev(), held.ino()));
    if !unchanged {
        return Err(std::io::Error::other(
            "its directory changed while it was read",
        ));
    }
    read
}

/// The raw bytes of the state file `name` under the worktree Git directory
/// `admin`, `None` when there is none.
#[cfg(not(unix))]
pub(super) fn read_bytes(admin: &Path, name: &str, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    // Opening without following covers the file alone, not the directories
    // that hold it.
    let path = admin.join(name);
    let linked = path
        .ancestors()
        .skip(1)
        .take_while(|directory| directory.starts_with(admin))
        .any(|directory| {
            std::fs::symlink_metadata(directory).is_ok_and(|metadata| metadata.is_symlink())
        });
    if linked {
        return Err(std::io::Error::other("its directory is a link"));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    apply_no_follow_flags(&mut options);
    match options.open(path) {
        Ok(file) => bounded(file, limit).map(Some),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// All of `file`, refused unless it is a regular file within `limit`.
fn bounded(file: File, limit: u64) -> std::io::Result<Vec<u8>> {
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::other(format!("longer than {limit} bytes")));
    }
    Ok(bytes)
}

/// The text of a state file, `None` when there is none.
pub(super) fn read(admin: &Path, name: &str, limit: u64) -> std::io::Result<Option<String>> {
    let Some(bytes) = read_bytes(admin, name, limit)? else {
        return Ok(None);
    };
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| std::io::Error::new(ErrorKind::InvalidData, error))
}
