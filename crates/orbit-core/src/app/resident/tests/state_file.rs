use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_home_dir;
use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::app::resident::state_file::{SchemaCheck, read_versioned_json, write_pretty_json};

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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "state file must be owner-only");

        let target = dir.path().join("outside.json");
        std::fs::write(&target, "keep-me").expect("write target");
        let link = dir.path().join("linked.json");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(
            write_pretty_json(&link, "test doc", &doc).is_err(),
            "symlink destination must be refused"
        );
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "keep-me"
        );
    }
    assert_eq!(read(&path, false).expect("read"), Some(doc));
}
