//! Sibling tests for `paths.rs`: the pin file is read through a validated
//! root and a no-follow leaf.

use orbit_types::plugin::PIN_FILE_NAME;

use super::super::paths::read_pin_file;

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
