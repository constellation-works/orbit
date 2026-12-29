//! The one way collection reads a file in a worktree's Git directory. A worker
//! can write there, so a link, a pipe or a long file is refused unread.

use orbit_common::fs::io::apply_no_follow_flags;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::Path;

/// A file holding one object id and a newline.
pub(super) const OBJECT_ID_LIMIT: u64 = 128;

/// A file holding a ref name, a path or a lock reason.
pub(super) const NAME_LIMIT: u64 = 4096;

/// The raw bytes of a state file, `None` when there is none.
pub(super) fn read_bytes(path: &Path, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    // Opening without following covers the file alone, not the state
    // directory that holds it.
    let linked = path.parent().is_some_and(|parent| {
        fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.is_symlink())
    });
    if linked {
        return Err(std::io::Error::other("its directory is a link"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    apply_no_follow_flags(&mut options);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::other(format!("longer than {limit} bytes")));
    }
    Ok(Some(bytes))
}

/// The text of a state file, `None` when there is none.
pub(super) fn read(path: &Path, limit: u64) -> std::io::Result<Option<String>> {
    let Some(bytes) = read_bytes(path, limit)? else {
        return Ok(None);
    };
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| std::io::Error::new(ErrorKind::InvalidData, error))
}
