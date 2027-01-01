#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! `orbit init --task-prefix` on a machine that already minted task ids.
//!
//! Tasks created before `orbit init` mint under the historical `ORB` prefix.
//! Writing an identity naming another prefix used to succeed and then fail
//! every later command at the allocator. Init must refuse first, writing
//! nothing, and leave the machine working.
//!
//! The same pre-write refusal covers a `--machine-name` the registry rejects
//! (a path-like name): it must fail before the global root is seeded.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use std::fs;
use std::path::Path;
use std::process::Output;
use tempfile::tempdir;

fn orbit_at_home(work: &Path, home: &Path) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(work)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("ORBIT_SKIP_HOST_PREREQUISITES", "1")
        // Nothing on PATH: init must never find, let alone launch, a real
        // agent CLI or `gh` while this fixture runs.
        .env("PATH", work.join("empty-path"))
        .env_remove("RUST_LOG");
    command
}

fn run(work: &Path, home: &Path, args: &[&str]) -> Output {
    orbit_at_home(work, home)
        .args(args)
        .output()
        .expect("run orbit")
}

#[test]
fn workspace_init_before_init_warns_creates_host_store_blocks_task_add_and_allows_init_prefix() {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    crate::git_repo::init(&work);

    let init = run(
        &work,
        &home,
        &[
            "workspace",
            "init",
            "--base-branch",
            "agent-main",
            "--ship-mode",
            "local",
            "--name",
            "pre-init",
        ],
    );
    assert!(init.status.success(), "workspace init: {init:?}");
    let stdout = String::from_utf8_lossy(&init.stdout);
    assert!(
        stdout.contains("warning:")
            && stdout.contains("[machine]")
            && stdout.contains("routine seeding")
            && stdout.contains("orbit init"),
        "workspace init must visibly warn about absent identity and skipped routines: {stdout}"
    );
    assert!(
        home.join(".orbit").join("orbit.db").is_file(),
        "workspace init must ensure orbit.db exists for doctor"
    );

    let doctor = run(&work, &home, &["doctor", "--problems"]);
    let doctor_out = format!(
        "{}\n{}",
        String::from_utf8_lossy(&doctor.stdout),
        String::from_utf8_lossy(&doctor.stderr)
    );
    assert!(
        !doctor_out.contains("orbit.db"),
        "orbit doctor right after workspace init must not fail on missing orbit.db: {doctor_out}"
    );

    let refused_add = run(
        &work,
        &home,
        &["task", "add", "--title", "first", "--complexity", "low"],
    );
    assert!(
        !refused_add.status.success(),
        "task add before orbit init must refuse: {refused_add:?}"
    );
    let add_stderr = String::from_utf8_lossy(&refused_add.stderr);
    assert!(
        add_stderr.contains("orbit init") && add_stderr.contains("ORB"),
        "refusal explains why and points to orbit init: {add_stderr}"
    );

    let created = run(
        &work,
        &home,
        &[
            "init",
            "--task-prefix",
            "SEC",
            "--machine-name",
            "second",
            "--non-interactive",
        ],
    );
    assert!(
        created.status.success(),
        "orbit init --task-prefix SEC must succeed after refused task add: {created:?}"
    );
    let add = run(
        &work,
        &home,
        &["task", "add", "--title", "first", "--complexity", "low"],
    );
    assert!(add.status.success(), "task add after init: {add:?}");
    assert!(
        String::from_utf8_lossy(&add.stdout).contains("SEC-"),
        "ids mint under the chosen prefix: {add:?}"
    );
}

#[test]
fn workspace_init_json_warns_only_when_machine_identity_is_absent() {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    crate::git_repo::init(&work);

    let before = run(
        &work,
        &home,
        &["workspace", "init", "--name", "json-warn", "--json"],
    );
    assert!(before.status.success(), "workspace init --json: {before:?}");
    let before_json: serde_json::Value =
        serde_json::from_slice(&before.stdout).expect("workspace init json");
    let warnings = before_json["warnings"]
        .as_array()
        .expect("warnings array when identity is absent");
    assert!(
        warnings.iter().any(|warning| warning
            .as_str()
            .is_some_and(|text| text.contains("orbit init") && text.contains("routine seeding"))),
        "missing warning in JSON: {before_json}"
    );

    let created = run(
        &work,
        &home,
        &[
            "init",
            "--task-prefix",
            "JW",
            "--machine-name",
            "box",
            "--non-interactive",
        ],
    );
    assert!(created.status.success(), "init: {created:?}");

    let after = run(
        &work,
        &home,
        &[
            "workspace",
            "init",
            "--name",
            "json-warn",
            "--force",
            "--json",
        ],
    );
    assert!(after.status.success(), "workspace init --force: {after:?}");
    let after_json: serde_json::Value =
        serde_json::from_slice(&after.stdout).expect("workspace init json after init");
    assert!(
        after_json.get("warnings").is_none(),
        "no missing-identity warning once initialized: {after_json}"
    );
}

#[test]
fn init_refuses_a_prefix_that_contradicts_minted_ids_and_writes_no_identity() {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    crate::git_repo::init(&work);

    let init = run(&work, &home, &["workspace", "init", "--name", "minted"]);
    assert!(init.status.success(), "workspace init: {init:?}");
    // Simulate a task store that already minted under the historical ORB
    // default before this guard existed.
    let registry_path = home.join(".orbit").join("tasks").join("index.sqlite");
    let conn = rusqlite::Connection::open(&registry_path).expect("open task registry");
    conn.execute(
        "UPDATE allocator_state SET next_number = 1 WHERE authority = 'local'",
        [],
    )
    .expect("seed minted allocator state");
    drop(conn);

    let refused = run(
        &work,
        &home,
        &[
            "init",
            "--task-prefix",
            "QA",
            "--machine-name",
            "box",
            "--non-interactive",
        ],
    );
    assert!(!refused.status.success(), "init must refuse: {refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("already minted") && stderr.contains("Nothing was written"),
        "the refusal explains the fixed prefix: {stderr}"
    );

    let config = fs::read_to_string(home.join(".orbit").join("config.toml")).unwrap_or_default();
    assert!(
        !config.contains("[machine]"),
        "no machine identity may be written by a refused init:\n{config}"
    );
    let list = run(&work, &home, &["task", "list"]);
    assert!(
        list.status.success(),
        "the machine keeps working after the refusal: {list:?}"
    );
}

/// A store that minted under `ORB` before machine identities existed can never
/// be given one, so refusing its task adds would leave it unusable.
#[test]
fn a_store_with_existing_ids_and_no_identity_still_adds_tasks() {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    crate::git_repo::init(&work);

    let init = run(&work, &home, &["workspace", "init", "--name", "legacy"]);
    assert!(init.status.success(), "workspace init: {init:?}");
    let registry_path = home.join(".orbit").join("tasks").join("index.sqlite");
    let conn = rusqlite::Connection::open(&registry_path).expect("open task registry");
    conn.execute(
        "UPDATE allocator_state SET next_number = 7 WHERE authority = 'local'",
        [],
    )
    .expect("seed minted allocator state");
    drop(conn);

    let add = run(
        &work,
        &home,
        &["task", "add", "--title", "next", "--complexity", "low"],
    );
    assert!(add.status.success(), "task add on existing ids: {add:?}");
    assert!(
        String::from_utf8_lossy(&add.stdout).contains("ORB-00007"),
        "the next id continues the existing sequence: {add:?}"
    );

    let again = run(
        &work,
        &home,
        &["workspace", "init", "--name", "legacy", "--force", "--json"],
    );
    assert!(again.status.success(), "workspace init --force: {again:?}");
    let report: serde_json::Value =
        serde_json::from_slice(&again.stdout).expect("workspace init json");
    let warning = report["warnings"][0].as_str().expect("identity warning");
    assert!(
        warning.contains("cannot give it an identity") && !warning.contains("run `orbit init`"),
        "the warning must not send a fixed-prefix store to orbit init: {warning}"
    );
}

#[test]
fn init_on_a_machine_with_no_minted_ids_still_creates_the_identity() {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    crate::git_repo::init(&work);

    let init = run(&work, &home, &["workspace", "init", "--name", "fresh"]);
    assert!(init.status.success(), "workspace init: {init:?}");
    let created = run(
        &work,
        &home,
        &[
            "init",
            "--task-prefix",
            "QA",
            "--machine-name",
            "box",
            "--non-interactive",
        ],
    );
    assert!(created.status.success(), "init: {created:?}");
    let add = run(
        &work,
        &home,
        &["task", "add", "--title", "first", "--complexity", "low"],
    );
    assert!(add.status.success(), "task add: {add:?}");
    assert!(
        String::from_utf8_lossy(&add.stdout).contains("QA-"),
        "ids mint under the chosen prefix: {add:?}"
    );
}

#[test]
fn init_refuses_a_path_like_machine_name_before_seeding_the_root() {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    crate::git_repo::init(&work);

    let refused = run(
        &work,
        &home,
        &[
            "init",
            "--task-prefix",
            "DK",
            "--machine-name",
            "dk/server",
            "--non-interactive",
        ],
    );
    assert!(!refused.status.success(), "init must refuse: {refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("machine_name"), "{stderr}");
    let orbit_root = home.join(".orbit");
    assert!(
        !orbit_root.exists(),
        "a refused init must leave the target root untouched (no .generation* or seeded state)"
    );
}
