//! The plugin broker sweep removes a run directory only when its owner is
//! confirmed gone and the directory holds nothing but Orbit's own names.

#![cfg(unix)]

use orbit_runtime::host::plugin::broker::sweep_orphaned;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A pid the kernel no longer has: a reaped child's.
fn reaped_pid() -> u32 {
    let mut child = Command::new("true").spawn().expect("spawn true");
    let pid = child.id();
    child.wait().expect("reap true");
    pid
}

/// `<root>/state/plugin-broker/<name>` with `owner` holding `record` and a
/// real socket bound as `broker.sock`.
fn run_dir(root: &Path, name: &str, record: &str) -> (PathBuf, UnixListener) {
    let dir = root.join("state/plugin-broker").join(name);
    fs::create_dir_all(&dir).expect("create run dir");
    fs::write(dir.join("owner"), record).expect("write owner");
    let listener = UnixListener::bind(dir.join("broker.sock")).expect("bind socket");
    (dir, listener)
}

#[test]
fn the_sweep_removes_only_run_directories_whose_owner_is_confirmed_gone() {
    // A short parent keeps the socket path under SUN_LEN; macOS's default
    // TMPDIR alone is long enough to overflow it.
    let temp = tempfile::Builder::new()
        .prefix("orbit-")
        .tempdir_in("/tmp")
        .expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    // The broker root as Orbit creates it; one others can enter is not swept.
    let broker_root = root.join("state/plugin-broker");
    fs::create_dir_all(&broker_root).expect("create broker root");
    fs::set_permissions(&broker_root, fs::Permissions::from_mode(0o700)).expect("private root");
    let gone = reaped_pid();

    let (removed, _a) = run_dir(&root, "gone", &format!("{gone} 1\n"));
    // A pid no process can have: whether its owner runs cannot be told.
    let (unknown, _b) = run_dir(&root, "unknown", "0 1\n");
    let (overflow, _c) = run_dir(&root, "overflow", "4294967295 1\n");
    let (trailing, _d) = run_dir(&root, "trailing", &format!("{gone} 1 extra\n"));
    let (unterminated, _e) = run_dir(&root, "unterminated", &format!("{gone} 1"));
    let (oversized, _oversized_socket) =
        run_dir(&root, "oversized", &format!("{gone} {}\n", "1".repeat(40)));
    let (linked, _linked_socket) = run_dir(&root, "linked", &format!("{gone} 1\n"));
    fs::rename(linked.join("owner"), root.join("owner-copy")).expect("move owner aside");
    std::os::unix::fs::symlink(root.join("owner-copy"), linked.join("owner")).expect("link owner");
    // The owner is gone, but `broker.sock` is not a socket.
    let wrong_type = root.join("state/plugin-broker/wrong-type");
    fs::create_dir_all(&wrong_type).expect("create wrong-type dir");
    fs::write(wrong_type.join("owner"), format!("{gone} 1\n")).expect("write owner");
    fs::write(wrong_type.join("broker.sock"), "not a socket").expect("write file");
    // The owner is gone, but the directory holds a name Orbit never creates.
    let (stranger, _f) = run_dir(&root, "stranger", &format!("{gone} 1\n"));
    fs::write(stranger.join("notes.txt"), "keep").expect("write stranger");

    sweep_orphaned(&root);

    assert!(
        !removed.exists(),
        "a confirmed-gone owner's directory is removed"
    );
    for (case, dir) in [
        ("owner lookup cannot tell", &unknown),
        ("pid out of range", &overflow),
        ("field after the start time", &trailing),
        ("record without its newline", &unterminated),
        ("record exceeds maximum size", &oversized),
        ("owner name is a symlink", &linked),
        ("socket name is a regular file", &wrong_type),
        ("a name Orbit never creates", &stranger),
    ] {
        assert!(
            dir.join("owner").is_file(),
            "{case}: the owner record stays"
        );
        assert!(
            dir.join("broker.sock").exists(),
            "{case}: the socket name stays"
        );
    }
    assert_eq!(
        fs::read_to_string(wrong_type.join("broker.sock")).expect("read file"),
        "not a socket"
    );
    assert!(stranger.join("notes.txt").is_file());
}
