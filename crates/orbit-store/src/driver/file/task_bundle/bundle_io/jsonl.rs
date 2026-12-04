//! JSONL sidecars (events, comments): whole-file writes, reads, durable
//! appends and torn-tail repair.

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod append_fault {
    use orbit_common::OrbitError;
    use std::cell::RefCell;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::path::{Path, PathBuf};

    use crate::driver::file::task_bundle::bundle_io::{
        open_bundle_file_no_follow, validated_bundle_file_path,
    };

    struct ArmedFault {
        path: PathBuf,
        partial_bytes: usize,
    }

    thread_local! {
        static FAULT: RefCell<Option<ArmedFault>> = const { RefCell::new(None) };
    }

    /// Arm the next `append_jsonl_rows` for `path` to fail right after
    /// `repair_jsonl_tail`, optionally writing `partial_bytes` of the
    /// uncommitted replacement payload first.
    pub(crate) fn set(path: PathBuf, partial_bytes: usize) {
        let canonical = validated_bundle_file_path(&path).unwrap_or(path);
        FAULT.with(|slot| {
            *slot.borrow_mut() = Some(ArmedFault {
                path: canonical,
                partial_bytes,
            });
        });
    }

    pub(super) fn check(validated_path: &Path, encoded: &[u8]) -> Result<(), OrbitError> {
        let armed = FAULT.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot
                .as_ref()
                .is_some_and(|armed| armed.path == validated_path)
            {
                slot.take()
            } else {
                None
            }
        });
        let Some(armed) = armed else {
            return Ok(());
        };
        if armed.partial_bytes > 0 {
            let prefix_len = armed.partial_bytes.min(encoded.len());
            let mut options = OpenOptions::new();
            options.create(true).append(true);
            let mut file = open_bundle_file_no_follow(validated_path, &mut options)
                .map_err(|err| OrbitError::from_write_io(validated_path, err))?;
            file.write_all(&encoded[..prefix_len])
                .map_err(|err| OrbitError::from_write_io(validated_path, err))?;
            file.flush()
                .map_err(|err| OrbitError::from_write_io(validated_path, err))?;
        }
        Err(OrbitError::Store(
            "injected jsonl append failure after tail repair".into(),
        ))
    }
}

use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_text, with_exclusive_file_lock};
use orbit_types::task::{TaskCommentRowV2, TaskEventRowV2};
use serde::de::DeserializeOwned;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use super::read_required_bytes;

struct JsonlTailScan {
    truncate_at: u64,
}

pub(super) fn write_jsonl_file<T>(path: &Path, rows: &[T]) -> Result<(), OrbitError>
where
    T: serde::Serialize,
{
    let mut content = String::new();
    for row in rows {
        content.push_str(
            &serde_json::to_string(row).map_err(|err| OrbitError::Store(err.to_string()))?,
        );
        content.push('\n');
    }
    atomic_write_text(path, &content).map_err(|err| OrbitError::from_write_io(path, err))
}

pub(super) fn read_task_events(path: &Path) -> Result<Vec<TaskEventRowV2>, OrbitError> {
    let raw = read_required_bytes(path)?;
    parse_task_events(path, &raw)
}

pub(super) fn parse_task_events(
    path: &Path,
    raw: &[u8],
) -> Result<Vec<TaskEventRowV2>, OrbitError> {
    let events: Vec<TaskEventRowV2> = scan_jsonl_records(path, raw)?;
    for event in &events {
        event.validate()?;
    }
    Ok(events)
}

pub(super) fn read_task_comments(path: &Path) -> Result<Vec<TaskCommentRowV2>, OrbitError> {
    let comments: Vec<TaskCommentRowV2> = read_jsonl_file(path)?;
    for comment in &comments {
        comment.validate()?;
    }
    Ok(comments)
}

fn read_jsonl_file<T>(path: &Path) -> Result<Vec<T>, OrbitError>
where
    T: DeserializeOwned,
{
    let raw = read_required_bytes(path)?;
    scan_jsonl_records(path, &raw)
}

/// Byte length of the valid JSONL prefix on disk (excluding any ignorable
/// torn tail). Returns `0` when the sidecar file does not yet exist.
pub(crate) fn jsonl_valid_prefix_len(path: &Path) -> Result<u64, OrbitError> {
    let raw = match super::read_bundle_file_bytes(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(OrbitError::from_write_io(path, err)),
    };
    Ok(scan_jsonl_tail(path, &raw)?.truncate_at)
}

/// Append `rows` in order with one write and one sync; nothing at all, not
/// even the file, for no rows.
pub(crate) fn append_jsonl_rows<T>(path: &Path, rows: &[T]) -> Result<(), OrbitError>
where
    T: serde::Serialize,
{
    if rows.is_empty() {
        return Ok(());
    }
    let mut encoded = String::new();
    for row in rows {
        encoded.push_str(
            &serde_json::to_string(row).map_err(|err| OrbitError::Store(err.to_string()))?,
        );
        encoded.push('\n');
    }
    // Refuse a symlinked bundle directory or leaf before the lock runs: its
    // sibling `.<name>.lock` is created beside the canonical parent, which
    // would otherwise write into a symlink target. A missing parent is left to
    // the lock, which creates it.
    match super::validated_bundle_file_path(path) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(OrbitError::from_write_io(path, err)),
    }
    with_exclusive_file_lock(path, "task jsonl", || {
        let validated_path = super::validated_bundle_file_path(path)
            .map_err(|err| OrbitError::from_write_io(path, err))?;
        repair_jsonl_tail(&validated_path)?;
        #[cfg(any(test, feature = "test-support"))]
        append_fault::check(&validated_path, encoded.as_bytes())?;
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = super::open_bundle_file_no_follow(&validated_path, &mut options)
            .map_err(|err| OrbitError::from_write_io(&validated_path, err))?;
        file.write_all(encoded.as_bytes())
            .map_err(|err| OrbitError::from_write_io(&validated_path, err))?;
        file.flush()
            .map_err(|err| OrbitError::from_write_io(&validated_path, err))?;
        orbit_common::fs::io::sync_file(&file)
            .map_err(|err| OrbitError::from_write_io(&validated_path, err))?;
        Ok(())
    })
}

fn repair_jsonl_tail(path: &Path) -> Result<(), OrbitError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    let mut file = match super::open_bundle_file_no_follow(path, &mut options) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(OrbitError::from_write_io(path, err)),
    };

    let mut raw = Vec::new();
    file.read_to_end(&mut raw).map_err(OrbitError::from)?;
    let scan = scan_jsonl_tail(path, &raw)?;
    if scan.truncate_at < raw.len() as u64 {
        file.set_len(scan.truncate_at)
            .map_err(|err| OrbitError::from_write_io(path, err))?;
        file.seek(SeekFrom::End(0))
            .map_err(|err| OrbitError::from_write_io(path, err))?;
        orbit_common::fs::io::sync_file(&file)
            .map_err(|err| OrbitError::from_write_io(path, err))?;
    }
    Ok(())
}

pub(super) fn scan_jsonl_records<T>(path: &Path, raw: &[u8]) -> Result<Vec<T>, OrbitError>
where
    T: DeserializeOwned,
{
    let scan = scan_jsonl_tail(path, raw)?;
    let valid = std::str::from_utf8(&raw[..scan.truncate_at as usize])
        .map_err(|err| OrbitError::Io(err.to_string()))?;
    valid
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line).map_err(|err| {
                OrbitError::Store(format!("invalid JSONL row at {}: {err}", path.display()))
            })
        })
        .collect()
}

fn scan_jsonl_tail(path: &Path, raw: &[u8]) -> Result<JsonlTailScan, OrbitError> {
    if raw.is_empty() {
        return Ok(JsonlTailScan { truncate_at: 0 });
    }

    let mut offset = 0usize;
    let mut last_good = 0usize;
    for chunk in raw.split_inclusive(|byte| *byte == b'\n') {
        let next_offset = offset + chunk.len();
        if !chunk.ends_with(b"\n") {
            return Ok(JsonlTailScan {
                truncate_at: last_good as u64,
            });
        }

        let line_bytes = chunk.strip_suffix(b"\n").unwrap_or(chunk);
        let line_bytes = line_bytes.strip_suffix(b"\r").unwrap_or(line_bytes);
        let line =
            std::str::from_utf8(line_bytes).map_err(|err| OrbitError::Io(err.to_string()))?;
        if line.trim().is_empty() {
            return Err(OrbitError::Store(format!(
                "blank JSONL row before tail at {}",
                path.display()
            )));
        }
        if let Err(err) = serde_json::from_str::<serde_json::Value>(line) {
            if next_offset == raw.len() {
                return Ok(JsonlTailScan {
                    truncate_at: last_good as u64,
                });
            }
            return Err(OrbitError::Store(format!(
                "invalid JSONL row before tail at {}: {err}",
                path.display()
            )));
        }

        last_good = next_offset;
        offset = next_offset;
    }

    Ok(JsonlTailScan {
        truncate_at: last_good as u64,
    })
}
