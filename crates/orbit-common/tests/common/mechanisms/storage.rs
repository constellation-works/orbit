//! Content-addressed blob storage redacts before it hashes and writes.

use orbit_common::security::redaction::redact_all;
use orbit_common::security::release::sha256_hex;
use orbit_common::storage::blob_store::BlobStore;
use orbit_common::test_env::scoped;
use std::fs;
use tempfile::tempdir;

use crate::{debug_string_body, json_string_body};

#[test]
fn write_redacts_secret_patterns_in_non_utf8_blob() {
    let temp = tempdir().expect("tempdir");
    let store = BlobStore::new(temp.path());
    let secret = b"nonutf-secret-token";
    let mut raw = b"stdout prefix\nAuthorization: Bearer ".to_vec();
    raw.extend_from_slice(secret);
    raw.extend_from_slice(b"\ninvalid byte follows: ");
    raw.push(0xff);
    raw.extend_from_slice(&b"\nprovider output".repeat(512));

    let hash = store.write(&raw).expect("write blob");
    let stored = store.read(&hash).expect("read blob");
    let expected = redact_all(&String::from_utf8_lossy(&raw));
    let path = store.root().join(&hash[..2]).join(&hash);
    let compressed = fs::read(&path).expect("read compressed file");

    assert!(compressed.starts_with(&[0x1f, 0x8b]));
    assert!(compressed.len() < stored.len());
    assert_eq!(stored, expected.as_bytes());
    assert_eq!(store.read_prefix(&hash, 20).unwrap(), &stored[..20]);
    assert!(!stored.windows(secret.len()).any(|window| window == secret));
    let stored_text = String::from_utf8(stored).expect("stored lossy utf8");
    assert!(!stored_text.contains("nonutf-secret-token"));
    assert!(stored_text.contains("Authorization: [REDACTED_AUTH]"));
    assert_eq!(hash, sha256_hex(expected.as_bytes()));

    // Seed the pre-compression layout directly, as the old writer stored it.
    fs::write(&path, expected.as_bytes()).expect("write legacy fixture");
    assert_eq!(store.read(&hash).unwrap(), expected.as_bytes());
    assert_eq!(
        store.read_prefix(&hash, 20).unwrap(),
        &expected.as_bytes()[..20]
    );
    assert_eq!(store.write(&raw).unwrap(), hash);
    assert_eq!(fs::read(&path).unwrap(), expected.as_bytes());
}

#[test]
fn redact_for_storage_scrubs_json_escaped_multiline_private_key() {
    crate::run_isolated_test(
        "storage::redact_for_storage_scrubs_json_escaped_multiline_private_key_child",
    );
}

#[test]
#[ignore = "re-executed in an isolated environment process"]
fn redact_for_storage_scrubs_json_escaped_multiline_private_key_child() {
    // [ORB-14120] JSON serialization escapes the key's newlines, so a raw
    // substring match leaves every line in the audit blob. The trailing BEL
    // makes the JSON-string body differ from the Rust `Debug` body; dropping
    // the JSON form would leave the ASCII lines in place.
    let lines = [
        "-----BEGIN PRIVATE KEY-----",
        "ORB14120FIXTURELINEONEAAAAAAAA",
        "ORB14120FIXTURELINETWOBBBBBBBBB",
        "-----END PRIVATE KEY-----",
    ];
    // Trailing BEL is not part of a key line. It exists so the JSON-string
    // body differs from the Debug body; the lines themselves stay verbatim
    // inside the JSON encoding.
    let key = format!("{}\n\u{7}", lines.join("\n"));
    let _env = scoped([("GITHUB_APP_PRIVATE_KEY", Some(key.as_str()))]);
    let serialized = serde_json::to_vec(&serde_json::json!({"o": key})).expect("json");
    let dir = tempdir().expect("tempdir");
    let redacted = BlobStore::new(dir.path()).redact_for_storage(&serialized);
    let text = String::from_utf8(redacted).expect("redacted utf8");
    let json_body = json_string_body(&key);
    let debug_body = debug_string_body(&key);

    assert_ne!(
        json_body, debug_body,
        "fixture must make the JSON and Debug encodings differ"
    );
    assert!(
        text.contains("[REDACTED_ENV]"),
        "json-escaped private key was not redacted: {text}"
    );
    assert!(
        !text.contains(&json_body),
        "json-escaped private key survived blob redaction: {text}"
    );
    for line in lines {
        assert!(
            !text.contains(line),
            "private-key line survived JSON blob redaction: {line} in {text}"
        );
    }
}
