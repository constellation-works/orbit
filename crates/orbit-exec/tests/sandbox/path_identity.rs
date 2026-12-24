#![cfg(unix)]
//! A granted path is resolved once, and the directory a rule binds to is the
//! one that resolution named, through exported boundary grant compilation.

use orbit_exec::{
    EnvironmentMode, ExecRequest, LandlockBoundary, StdinMode, linux_landlock_boundary_grants,
};

#[cfg(unix)]
#[test]
fn a_granted_write_root_behind_a_link_is_refused() {
    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path().canonicalize().expect("canonical base");
    std::fs::create_dir(base.join("other")).expect("folder");
    let root = base.join("root");
    std::os::unix::fs::symlink(base.join("other"), &root).expect("symlink");

    let error = grants_for(root).expect_err("a write root is given by its resolved path");
    assert!(error.contains("now resolves to"), "{error}");
    grants_for(base.join("other")).expect("the folder itself");
}

#[cfg(unix)]
#[test]
fn a_granted_write_root_standing_as_a_dangling_symlink_is_refused() {
    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path().join("base");
    std::fs::create_dir_all(&base).expect("base");
    let root = base.join("dangling");
    std::os::unix::fs::symlink(temp.path().join("nowhere"), &root).expect("symlink");

    let error = grants_for(root)
        .expect_err("a link standing where a directory is granted must not be followed");
    assert!(error.contains("symbolic link"), "{error}");
}

fn grants_for(write_root: std::path::PathBuf) -> Result<(), String> {
    linux_landlock_boundary_grants(
        &orbit_common::EnvSnapshot::capture(),
        &ExecRequest {
            program: "/bin/true".to_string(),
            args: vec![],
            current_dir: None,
            timeout_ms: None,
            stdin_mode: StdinMode::Null,
            environment_mode: EnvironmentMode::ClearAndSet(vec![]),
            debug: false,
        },
        &LandlockBoundary {
            write: vec![write_root],
            ..Default::default()
        },
    )
    .map(drop)
    .map_err(|error| error.to_string())
}
