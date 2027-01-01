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

fn add_through_the_tool(work: &Path, home: &Path) -> Output {
    run(
        work,
        home,
        &[
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            r#"{"title": "first", "description": "d", "complexity": "low", "workspace": "."}"#,
        ],
    )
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

/// The command line is one route of several into task creation; the generic
/// tool entry must refuse the same id.
#[test]
fn the_tool_route_refuses_the_first_id_without_an_identity_and_adds_after_init() {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    crate::git_repo::init(&work);
    let init = run(&work, &home, &["workspace", "init", "--name", "tool-route"]);
    assert!(init.status.success(), "workspace init: {init:?}");

    let refused = add_through_the_tool(&work, &home);
    assert!(
        !refused.status.success(),
        "the tool must refuse: {refused:?}"
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        text.contains("Run `orbit init` first"),
        "the refusal points to orbit init: {text}"
    );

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
    assert!(
        created.status.success(),
        "the refused add must leave the prefix open: {created:?}"
    );
    let added = add_through_the_tool(&work, &home);
    assert!(added.status.success(), "tool add after init: {added:?}");
    assert!(
        String::from_utf8_lossy(&added.stdout).contains("QA-00000"),
        "the refused add must not have used a number: {added:?}"
    );
}

/// MCP and the dashboard are long-running servers: each refuses the first id
/// while the machine has no identity, writes nothing, and adds the same task
/// once `orbit init` has run.
#[cfg(unix)]
#[test]
fn mcp_and_the_dashboard_refuse_the_first_id_without_an_identity_and_create_nothing() {
    use crate::host_dashboard::{Dashboard, ok};
    use crate::workspace_rename::McpStdioClient;
    use serde_json::{Value, json};

    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    crate::git_repo::init(&work);
    let init = run(&work, &home, &["workspace", "init", "--name", "servers"]);
    assert!(init.status.success(), "workspace init: {init:?}");

    let dashboard = || {
        Dashboard::serve(
            &|args| {
                let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_orbit"));
                test_env::clear_inherited_authority(|name| {
                    command.env_remove(name);
                });
                command
                    .current_dir(&work)
                    .env("HOME", &home)
                    .env("USERPROFILE", &home)
                    .env("RUST_LOG", "off")
                    .args(args);
                command
            },
            true,
        )
    };
    let add_over_mcp = || {
        let arguments = json!({
            "title": "first", "description": "d", "complexity": "low", "workspace": "servers",
        });
        McpStdioClient::start(&home, &work).request(
            "tools/call",
            json!({ "name": "orbit_task_add", "arguments": arguments }),
        )
    };
    let add_on_the_dashboard = |server: &Dashboard| {
        let body = json!({ "title": "first", "description": "d", "complexity": "low" });
        server.send("POST", "/api/tasks", Some(body))
    };
    let tasks = || -> Value {
        let list = run(&work, &home, &["task", "list", "--json"]);
        assert!(list.status.success(), "task list: {list:?}");
        serde_json::from_slice(&list.stdout).expect("task list json")
    };
    let none = tasks();

    // MCP stops earlier: a checkout without an identity holds no control plane.
    let over_mcp = add_over_mcp();
    assert_eq!(over_mcp["result"]["isError"], true, "{over_mcp}");
    assert_eq!(
        over_mcp["result"]["structuredContent"]["code"], "capability_refused",
        "{over_mcp}"
    );
    let (status, on_the_dashboard) = add_on_the_dashboard(&dashboard());
    assert_eq!(status, 400, "{on_the_dashboard}");
    assert!(
        on_the_dashboard
            .to_string()
            .contains("Run `orbit init` first"),
        "the refusal points to orbit init: {on_the_dashboard}"
    );
    assert_eq!(tasks(), none, "a refused add creates no task");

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
    assert!(
        created.status.success(),
        "the refused adds must leave the prefix open: {created:?}"
    );
    let over_mcp = add_over_mcp();
    assert!(
        over_mcp.to_string().contains("QA-00000"),
        "the refused adds must not have used a number: {over_mcp}"
    );
    let on_the_dashboard = ok(add_on_the_dashboard(&dashboard()));
    assert!(
        on_the_dashboard.to_string().contains("QA-00001"),
        "{on_the_dashboard}"
    );
}

/// Reserving IDs settles the prefix as surely as minting one, so neither the
/// flag nor the configured floor may do it before the machine has an identity.
#[test]
fn reserving_ids_before_an_identity_leaves_the_prefix_open() {
    for configured in [false, true] {
        let temp = tempdir().expect("fixture tempdir");
        let home = temp.path().join("home");
        let work = temp.path().join("work");
        fs::create_dir_all(home.join(".orbit")).expect("fixture home");
        crate::git_repo::init(&work);
        let init = ["workspace", "init", "--name", "early"];
        let reserve = ["--task-id-start", "7"];

        if configured {
            fs::write(home.join(".orbit/config.toml"), "[tasks]\nid_start = 7\n")
                .expect("configured floor");
        } else {
            let refused = run(&work, &home, &[&init[..], &reserve[..]].concat());
            let stderr = String::from_utf8_lossy(&refused.stderr);
            assert!(
                !refused.status.success() && stderr.contains("Run `orbit init` first"),
                "reserving IDs without an identity: {refused:?}"
            );
            assert!(
                !home.join(".orbit/workspaces.json").exists() && !work.join(".orbit").exists(),
                "the refusal registers nothing"
            );
        }

        let early = run(&work, &home, &[&init[..], &["--json"]].concat());
        assert!(early.status.success(), "workspace init: {early:?}");
        let report: serde_json::Value =
            serde_json::from_slice(&early.stdout).expect("workspace init json");
        let warning = report["warnings"][0].as_str().expect("identity warning");
        assert!(
            warning.contains("adding a first task requires `orbit init`"),
            "a new machine is not a legacy store: {warning}"
        );
        let listed = run(&work, &home, &["task", "list"]);
        assert!(listed.status.success(), "task list: {listed:?}");
        assert!(!add_through_the_tool(&work, &home).status.success());

        let identity = run(
            &work,
            &home,
            &[
                "init",
                "--task-prefix",
                "QA",
                "--machine-name",
                "qa-host",
                "--non-interactive",
            ],
        );
        assert!(
            identity.status.success(),
            "the prefix is still open (configured: {configured}): {identity:?}"
        );
        if !configured {
            let reserved = run(
                &work,
                &home,
                &[&init[..], &["--force"], &reserve[..]].concat(),
            );
            assert!(
                reserved.status.success(),
                "reserving after init: {reserved:?}"
            );
        }
        let added = add_through_the_tool(&work, &home);
        assert!(
            added.status.success() && String::from_utf8_lossy(&added.stdout).contains("QA-00007"),
            "the floor applies under the chosen prefix (configured: {configured}): {added:?}"
        );
    }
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
    let tool = add_through_the_tool(&work, &home);
    assert!(tool.status.success(), "tool add on existing ids: {tool:?}");
    assert!(
        String::from_utf8_lossy(&tool.stdout).contains("ORB-00008"),
        "the tool route continues it too: {tool:?}"
    );

    let again = run(
        &work,
        &home,
        &[
            "workspace",
            "init",
            "--name",
            "legacy",
            "--force",
            "--task-id-start",
            "20",
            "--json",
        ],
    );
    assert!(again.status.success(), "workspace init --force: {again:?}");
    let report: serde_json::Value =
        serde_json::from_slice(&again.stdout).expect("workspace init json");
    let warning = report["warnings"][0].as_str().expect("identity warning");
    assert!(
        warning.contains("cannot give it an identity") && !warning.contains("run `orbit init`"),
        "the warning must not send a fixed-prefix store to orbit init: {warning}"
    );

    // A lost registry had issued ids, and reserving is the documented recovery.
    for suffix in ["", "-wal", "-shm"] {
        let path = home
            .join(".orbit/tasks")
            .join(format!("index.sqlite{suffix}"));
        if path.exists() {
            fs::remove_file(&path).expect("lose the task registry");
        }
    }
    let recovered = run(
        &work,
        &home,
        &[
            "workspace",
            "init",
            "--name",
            "legacy",
            "--force",
            "--task-id-start",
            "50",
        ],
    );
    assert!(recovered.status.success(), "recovery seed: {recovered:?}");
    let next = add_through_the_tool(&work, &home);
    assert!(
        next.status.success() && String::from_utf8_lossy(&next.stdout).contains("ORB-00050"),
        "allocation resumes above the mark: {next:?}"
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
