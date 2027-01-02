#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! `orbit init --task-id-start` seeds this machine's task-id allocator.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use std::fs;
use std::path::Path;
use std::process::Output;
use tempfile::tempdir;

fn run(work: &Path, home: &Path, args: &[&str]) -> Output {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(work)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("ORBIT_SKIP_HOST_PREREQUISITES", "1")
        // Nothing on PATH: init must never find a real agent CLI or `gh`.
        .env("PATH", work.join("empty-path"))
        .args(args)
        .output()
        .expect("run orbit")
}

#[test]
fn init_task_id_start_seeds_sqlite_allocator_and_refuses_lowering() {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    crate::git_repo::init(&work);

    let bad_combo = run(
        &work,
        &home,
        &[
            "init",
            "--host-prerequisites-only",
            "--task-id-start",
            "10000",
        ],
    );
    assert!(
        !bad_combo.status.success(),
        "--host-prerequisites-only must refuse --task-id-start: {bad_combo:?}"
    );

    let init = run(
        &work,
        &home,
        &[
            "init",
            "--task-prefix",
            "QA",
            "--machine-name",
            "box",
            "--task-id-start",
            "10000",
            "--non-interactive",
            "--json",
        ],
    );
    assert!(init.status.success(), "init --task-id-start: {init:?}");
    let doc: serde_json::Value =
        serde_json::from_slice(&init.stdout).expect("parse init json output");
    assert_eq!(doc["allocator"]["next"], "QA-10000");
    assert_eq!(doc["allocator"]["changed"], true);

    let ws_init = run(&work, &home, &["workspace", "init", "--name", "seeded"]);
    assert!(ws_init.status.success(), "workspace init: {ws_init:?}");

    let add = run(
        &work,
        &home,
        &["task", "add", "--title", "first", "--complexity", "low"],
    );
    assert!(add.status.success(), "task add: {add:?}");
    let add_stdout = String::from_utf8_lossy(&add.stdout);
    assert!(
        add_stdout.contains("QA-10000"),
        "first task must mint at seeded floor QA-10000: {add_stdout}"
    );

    // Re-running init at the current allocator position succeeds (unchanged).
    let same = run(
        &work,
        &home,
        &[
            "init",
            "--task-id-start",
            "10001",
            "--non-interactive",
            "--json",
        ],
    );
    assert!(same.status.success(), "idempotent re-seed: {same:?}");
    let same_doc: serde_json::Value =
        serde_json::from_slice(&same.stdout).expect("parse re-seed json output");
    assert_eq!(same_doc["allocator"]["next"], "QA-10001");
    assert_eq!(same_doc["allocator"]["changed"], false);

    // Attempting to lower the allocator below 10001 is refused.
    let lowered = run(
        &work,
        &home,
        &["init", "--task-id-start", "500", "--non-interactive"],
    );
    assert!(
        !lowered.status.success(),
        "lowering allocator via init --task-id-start must fail: {lowered:?}"
    );
    let stderr = String::from_utf8_lossy(&lowered.stderr);
    assert!(
        stderr.contains("only moves forward"),
        "refusal explains forward-only allocator: {stderr}"
    );
}
