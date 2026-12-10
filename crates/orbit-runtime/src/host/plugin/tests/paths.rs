//! Sibling tests for `paths.rs`: the pin file is read through a validated
//! root and a no-follow leaf.

use orbit_types::plugin::PIN_FILE_NAME;

use crate::host::plugin::paths::read_pin_file;

#[cfg(unix)]
#[test]
fn read_pin_file_does_not_follow_a_symlinked_leaf() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().expect("tempdir");
    let orbit_dir = root.path().join(".orbit");
    std::fs::create_dir(&orbit_dir).expect("create workspace state directory");
    let outside = root.path().join(PIN_FILE_NAME);
    std::fs::write(&outside, "schemaVersion: 1\nplugins: []\n").expect("write target pin file");
    symlink(&outside, orbit_dir.join(PIN_FILE_NAME)).expect("link pin file outside state root");

    let error = read_pin_file(&orbit_dir).expect_err("a symlinked pin file is refused");
    assert!(
        error.to_string().contains(PIN_FILE_NAME),
        "the refusal names the pin file: {error}"
    );
}

#[test]
fn read_pin_file_names_the_candidate_when_the_root_is_a_regular_file() {
    let root = tempfile::tempdir().expect("tempdir");
    let orbit_dir = root.path().join(".orbit");
    std::fs::write(&orbit_dir, "not a directory").expect("create regular file at root path");
    let resolved_candidate = orbit_dir
        .canonicalize()
        .expect("resolve existing root file")
        .join(PIN_FILE_NAME);

    let error = read_pin_file(&orbit_dir).expect_err("a regular file cannot be the pin root");
    let message = error.to_string();
    assert!(
        message.contains(&resolved_candidate.display().to_string()),
        "the error names the resolved pin candidate: {message}"
    );
    assert!(
        message.contains("not a directory"),
        "the error identifies the non-directory root: {message}"
    );
}

#[cfg(unix)]
#[test]
fn read_pin_file_names_requested_candidate_and_cause_when_root_cannot_be_resolved() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().expect("tempdir");
    let orbit_dir = root.path().join(".orbit");
    symlink(&orbit_dir, &orbit_dir).expect("create root symlink loop");
    let cause = orbit_dir
        .canonicalize()
        .expect_err("a symlink loop cannot be resolved")
        .to_string();
    let requested_candidate = orbit_dir.join(PIN_FILE_NAME);

    let error = read_pin_file(&orbit_dir).expect_err("a root canonicalization failure is an error");
    let message = error.to_string();
    assert!(
        message.contains(&requested_candidate.display().to_string()),
        "the error names the requested pin candidate: {message}"
    );
    assert!(
        message.contains(&cause),
        "the error preserves the underlying canonicalization cause: {message}"
    );
}

#[test]
fn read_pin_file_reports_an_unreadable_pin_file_not_no_pins() {
    let root = tempfile::tempdir().expect("tempdir");
    let orbit_dir = root.path().join(".orbit");
    assert_eq!(
        read_pin_file(&orbit_dir).expect("missing root reads as no pins"),
        None
    );
    std::fs::create_dir(&orbit_dir).expect("create workspace state directory");
    assert_eq!(
        read_pin_file(&orbit_dir).expect("missing pin file reads as no pins"),
        None
    );
    std::fs::create_dir(orbit_dir.join(PIN_FILE_NAME)).expect("directory at the pin path");

    let error = read_pin_file(&orbit_dir).expect_err("a non-file pin path is an error");
    assert!(
        error.to_string().contains(PIN_FILE_NAME),
        "the error names the pin file: {error}"
    );
}
