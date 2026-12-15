//! Versioned JSON files the resident app keeps under `.orbit/`: the seat
//! state, the seat control decision and the `resident.default_rights` record.
//!
//! Redaction, no-follow opening, atomic replacement and the schema check live
//! here so the three files cannot drift apart.

use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_text, open_read_only_no_follow};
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
/// the file atomically.
pub(super) fn write_pretty_json<T: Serialize>(
    path: &Path,
    noun: &str,
    value: &T,
) -> Result<(), OrbitError> {
    let content = serde_json::to_string_pretty(value)
        .map_err(|error| OrbitError::Execution(format!("serialize {noun}: {error}")))?;
    atomic_write_text(path, &format!("{content}\n")).map_err(|error| {
        OrbitError::io_with_context(
            &error,
            format!(
                "write '{}': {error}",
                redact_home_dir(&path.display().to_string())
            ),
        )
    })
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    const SCHEMA: &str = "test.doc/v1";

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Doc {
        schema: String,
        n: u32,
    }

    fn read(path: &Path, allow_empty: bool) -> Result<Option<Doc>, OrbitError> {
        read_versioned_json(
            path,
            "test doc",
            SchemaCheck {
                expected: SCHEMA,
                allow_empty,
            },
            |doc: &Doc| doc.schema.as_str(),
        )
    }

    #[test]
    fn a_missing_file_is_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            read(&dir.path().join("none.json"), false).expect("read"),
            None
        );
    }

    #[test]
    fn an_unsupported_schema_is_refused_naming_the_redacted_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("doc.json");
        std::fs::write(&path, r#"{"schema":"other/v9","n":1}"#).expect("write");
        let message = read(&path, true).expect_err("refused").to_string();
        assert!(
            message.contains("unsupported test doc schema 'other/v9'"),
            "{message}"
        );
        assert!(
            message.contains(&redact_home_dir(&path.display().to_string())),
            "{message}"
        );
    }

    #[test]
    fn an_empty_schema_is_accepted_only_when_allowed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("doc.json");
        std::fs::write(&path, r#"{"schema":"","n":2}"#).expect("write");
        assert_eq!(
            read(&path, true).expect("allowed").map(|doc| doc.n),
            Some(2)
        );
        let message = read(&path, false).expect_err("refused").to_string();
        assert!(
            message.contains("unsupported test doc schema ''"),
            "{message}"
        );
    }

    #[test]
    fn a_written_file_round_trips_and_ends_in_a_newline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("doc.json");
        let doc = Doc {
            schema: SCHEMA.to_string(),
            n: 3,
        };
        write_pretty_json(&path, "test doc", &doc).expect("write");
        let text = std::fs::read_to_string(&path).expect("read text");
        assert!(text.ends_with("}\n"), "{text:?}");
        assert_eq!(read(&path, false).expect("read"), Some(doc));
    }
}
