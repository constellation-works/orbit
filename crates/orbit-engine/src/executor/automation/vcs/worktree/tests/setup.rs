#![allow(missing_docs)]

use orbit_common::OrbitError;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

use super::support::*;
use crate::executor::automation::vcs::worktree::setup::ensure_worktree;

#[test]
fn non_empty_unregistered_dir_under_worktree_root_is_quarantined_and_worktree_added() {
    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let worktrees_dir = repo.join(".orbit/state/worktrees");
    let worktree = worktrees_dir.join("orbit-jrun-quarantine");
    fs::create_dir_all(worktree.join("nested")).unwrap();
    fs::write(worktree.join("keep.txt"), "preexisting\n").unwrap();
    fs::write(worktree.join("nested/note.txt"), "nested content\n").unwrap();

    let branch = ensure_worktree(
        &env_without_worktree_root(),
        &repo,
        &worktree,
        "HEAD",
        "orbit/quarantine",
    )
    .expect("non-empty unregistered directory under worktree root should be quarantined");

    assert_eq!(branch, "orbit/quarantine");
    assert!(worktree.join("base.txt").is_file());
    assert!(!worktree.join("keep.txt").exists());
    assert!(!worktree.join("nested").exists());
    assert!(
        listed_worktrees(&repo).contains("orbit-jrun-quarantine"),
        "new worktree must be registered"
    );

    let quarantined = quarantine_entries(&worktrees_dir, "orbit-jrun-quarantine");
    assert_eq!(quarantined.len(), 1, "{quarantined:?}");
    let name = quarantined[0].file_name().unwrap().to_str().unwrap();
    assert!(!name.starts_with(".trash-"), "{name}");
    assert_eq!(
        fs::read_to_string(quarantined[0].join("keep.txt")).unwrap(),
        "preexisting\n"
    );
    assert_eq!(
        fs::read_to_string(quarantined[0].join("nested/note.txt")).unwrap(),
        "nested content\n"
    );
}

#[test]
fn non_empty_unregistered_dir_outside_worktree_root_is_refused() {
    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let outside_parent = temp.path().join("outside");
    let worktree = outside_parent.join("orbit-jrun-outside");
    fs::create_dir_all(&worktree).unwrap();
    fs::write(worktree.join("keep.txt"), "do not move\n").unwrap();

    let error = ensure_worktree(
        &env_without_worktree_root(),
        &repo,
        &worktree,
        "HEAD",
        "orbit/outside",
    )
    .expect_err("non-empty unregistered directory outside worktree root must be refused");

    assert!(
        matches!(error, OrbitError::Execution(_))
            && error
                .to_string()
                .contains("exists but is not a worktree of this repository"),
        "unexpected error: {error}"
    );
    assert_eq!(
        fs::read_to_string(worktree.join("keep.txt")).unwrap(),
        "do not move\n"
    );
    assert!(quarantine_entries(&outside_parent, "orbit-jrun-outside").is_empty());
}

fn env_without_worktree_root() -> orbit_common::Env {
    let vars = orbit_common::Env::capture()
        .vars()
        .filter(|(name, _)| {
            !name.to_str().is_some_and(|key| {
                key.eq_ignore_ascii_case(orbit_common::env_vars::ORBIT_WORKTREE_ROOT)
            })
        })
        .map(|(name, value)| (name.to_os_string(), value.to_os_string()))
        .collect::<Vec<_>>();
    orbit_common::Env::from_vars(vars)
}

fn quarantine_entries(parent: &Path, dir_name: &str) -> Vec<std::path::PathBuf> {
    let prefix = format!(".quarantine-{dir_name}-");
    fs::read_dir(parent)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect()
}
