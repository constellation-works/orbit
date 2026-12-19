//! Wildcard read exclusions: physical directory, glob tail, caller spelling.

use crate::linux_landlock::boundary::{read_exclusion_paths, resolve_wildcard_exclusion};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

#[test]
fn a_wildcard_exclusion_keeps_its_resolved_directory_as_a_path_and_its_tail_as_written() {
    let dir = tempfile::tempdir().expect("tempdir");
    let real = dir.path().join("star*dir");
    fs::create_dir_all(&real).expect("create real");
    let link = dir.path().join("link");
    symlink(&real, &link).expect("symlink");

    let rule = format!("{}/vault*/**", link.display());
    let (directory, tail) = resolve_wildcard_exclusion(&rule).expect("resolve");
    assert_eq!(directory, real.canonicalize().expect("canonical real"));
    assert_eq!(tail, "/vault*/**");

    let (root_directory, root_tail) = resolve_wildcard_exclusion("/*.env").expect("resolve root");
    assert_eq!(root_directory, PathBuf::from("/"));
    assert_eq!(root_tail, "/*.env");
}

#[test]
fn held_wildcard_exclusions_are_reported_as_the_caller_wrote_them() {
    let dir = tempfile::tempdir().expect("tempdir");
    let real = dir.path().join("real");
    fs::create_dir_all(&real).expect("create real");
    fs::write(real.join("token.env"), "SECRET").expect("write token");
    let link = dir.path().join("link");
    symlink(&real, &link).expect("symlink");

    let as_written = format!("{}/*.env", link.display());
    let unrelated = "/nonexistent-orbit-root/*.env".to_string();
    let rules = vec![as_written.clone(), unrelated];
    let granted = vec![real.canonicalize().expect("canonical real")];
    let (excluded, held) = read_exclusion_paths(&rules, &granted).expect("exclusions");

    assert_eq!(
        held,
        vec![as_written.as_str()],
        "only the overlapping rule, in its own spelling"
    );
    assert!(
        excluded.contains(
            &real
                .join("token.env")
                .canonicalize()
                .expect("canonical token")
        ),
        "{excluded:?}"
    );
}
