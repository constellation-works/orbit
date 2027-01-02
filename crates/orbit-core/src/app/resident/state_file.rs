//! Versioned JSON files the resident app keeps under `.orbit/`: the seat
//! state, the seat control decision and the `resident.default_rights` record.
//!
//! Redaction, no-follow opening, atomic replacement and the schema check live
//! here so the three files cannot drift apart.

use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_private_text_no_follow, open_read_only_no_follow};
use orbit_common::security::redaction::redact_home_dir;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::io::Read;
use std::path::Path;

/// How [`read_versioned_json`] checks a document's `schema` field.
#[derive(Debug, Clone, Copy)]
pub(super) struct SchemaCheck<'a> {
    /// The only schema identifier the reader accepts.
    pub(super) expected: &'a str,
    /// Whether a stored schema of `""` is accepted as well.
    pub(super) allow_empty: bool,
}

/// Read the versioned JSON document at `path`, or `None` when it is absent.
///
/// The file is opened without following symlinks. `noun` names the document in
/// messages; every path in a message has the home directory redacted.
pub(super) fn read_versioned_json<T: DeserializeOwned>(
    path: &Path,
    noun: &str,
    schema: SchemaCheck<'_>,
    schema_of: impl FnOnce(&T) -> &str,
) -> Result<Option<T>, OrbitError> {
    let shown = redact_home_dir(&path.display().to_string());
    let mut raw = String::new();
    match open_read_only_no_follow(path).and_then(|mut file| file.read_to_string(&mut raw)) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(OrbitError::io_with_context(
                &error,
                format!("read '{shown}': {error}"),
            ));
        }
    }
    let value: T = serde_json::from_str(&raw)
        .map_err(|error| OrbitError::Execution(format!("invalid {noun} '{shown}': {error}")))?;
    let stored = schema_of(&value);
    if stored != schema.expected && !(schema.allow_empty && stored.is_empty()) {
        return Err(OrbitError::Execution(format!(
            "unsupported {noun} schema '{stored}' in '{shown}'"
        )));
    }
    Ok(Some(value))
}

/// Write `value` to `path` as pretty JSON and a trailing newline, replacing
/// the file atomically with private permissions and refusing a symlink leaf.
pub(super) fn write_pretty_json<T: Serialize>(
    path: &Path,
    noun: &str,
    value: &T,
) -> Result<(), OrbitError> {
    let content = serde_json::to_string_pretty(value)
        .map_err(|error| OrbitError::Execution(format!("serialize {noun}: {error}")))?;
    atomic_write_private_text_no_follow(path, &format!("{content}\n")).map_err(|error| {
        OrbitError::io_with_context(
            &error,
            format!(
                "write '{}': {error}",
                redact_home_dir(&path.display().to_string())
            ),
        )
    })
}
