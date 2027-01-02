//! Shared file handling for nonce-bound recovery slots.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// A refused slot or an operating-system failure inspecting it.
#[derive(Debug)]
pub enum SlotError {
    /// The path or contents were unsafe.
    Refused(String),
    /// An I/O operation failed.
    Io(String),
}

/// Create the slot directory, refusing links and foreign ownership.
pub fn create_dir(root: &Path, components: &[&str]) -> Result<PathBuf, super::io::PrivateDirError> {
    super::io::create_private_dir_chain(root, &components.iter().collect::<PathBuf>())
}

/// Recheck each directory without following its final component.
pub fn check_dir(root: &Path, components: &[&str]) -> Result<PathBuf, SlotError> {
    let mut dir = root.to_path_buf();
    for component in components {
        dir.push(component);
        match fs::symlink_metadata(&dir) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => {
                return Err(SlotError::Refused(format!(
                    "'{}' was replaced by a link or non-directory",
                    dir.display()
                )));
            }
            Err(e) => {
                return Err(SlotError::Io(format!(
                    "inspect slot directory '{}': {e}",
                    dir.display()
                )));
            }
        }
    }
    Ok(dir)
}

/// Form the name bound to an invocation. Identifiers are checked separately.
pub fn file_name(run: &str, step: &str, attempt: u64, nonce: &str) -> String {
    format!(
        "{}-{}-a{attempt}-{nonce}.json",
        name_fragment(run),
        name_fragment(step)
    )
}

fn name_fragment(value: &str) -> String {
    let value: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if value.is_empty() { "_".into() } else { value }
}

/// Read a slot after verifying its directory and identity; absence is distinct.
pub fn read(
    root: &Path,
    components: &[&str],
    path: &Path,
    cap: u64,
) -> Result<Option<Vec<u8>>, SlotError> {
    let dir = check_dir(root, components)?;
    if path.parent() != Some(dir.as_path()) {
        return Err(SlotError::Refused(format!(
            "slot path '{}' is not in '{}'",
            path.display(),
            dir.display()
        )));
    }
    let before = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(SlotError::Io(format!(
                "inspect slot '{}': {e}",
                path.display()
            )));
        }
    };
    if !before.file_type().is_file() {
        return Err(SlotError::Refused(
            "the slot is a link or not a regular file".into(),
        ));
    }
    let mut file = super::open_read_only_no_follow(path).map_err(|e| {
        if e.kind() == io::ErrorKind::InvalidInput {
            SlotError::Refused(format!("the slot path is unsafe: {e}"))
        } else {
            SlotError::Io(format!("open slot '{}': {e}", path.display()))
        }
    })?;
    let opened = file
        .metadata()
        .map_err(|e| SlotError::Io(format!("inspect opened slot '{}': {e}", path.display())))?;
    if !opened.is_file() || !same_file(&before, &opened) {
        return Err(SlotError::Refused(
            "the slot was replaced while it was being opened".into(),
        ));
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| SlotError::Io(format!("read slot '{}': {e}", path.display())))?;
    if bytes.len() as u64 > cap {
        return Err(SlotError::Refused(format!("the slot exceeds {cap} bytes")));
    }
    Ok(Some(bytes))
}

#[cfg(unix)]
fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    left.dev() == right.dev() && left.ino() == right.ino()
}

#[cfg(not(unix))]
fn same_file(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    true
}
