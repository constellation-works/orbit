//! `orbit task add|update --not-before` through the real binary: a local
//! `YYYY-MM-DDTHH:MM` input is interpreted in the host zone (`TZ` here), while
//! add/update confirm with one short UTC stamp; JSON retains the RFC 3339 UTC
//! value. A malformed time is refused naming it, `--clear-not-before`
//! clears it, and an explicit CLI `orbit run ship` overrides the schedule
//! (unlike tool-level ship, which refuses with `task_scheduled`) before
//! reaching the missing-forge-remote error.

use serde_json::Value;

use crate::isolated_cli_fixture::Fixture;

/// A zone without daylight saving, so the conversion is fixed.
const ZONE: &str = "Asia/Tokyo";

fn run(fixture: &Fixture, args: &[&str]) -> std::process::Output {
    fixture
        .command(args)
        .env("TZ", ZONE)
        .output()
        .expect("spawn orbit")
}

/// Every stored file of task `id` (bundle files carry the id in their path),
/// with its bytes.
fn stored(fixture: &Fixture, id: &str) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    fn walk(dir: &std::path::Path, id: &str, out: &mut Vec<(std::path::PathBuf, Vec<u8>)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, id, out);
            } else if path.to_string_lossy().contains(id) {
                out.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut files = Vec::new();
    walk(&fixture.root, id, &mut files);
    walk(&fixture.repo.join(".orbit"), id, &mut files);
    files.sort();
    files
}

fn json(fixture: &Fixture, args: &[&str]) -> Value {
    let output = run(fixture, args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("JSON output")
}

fn refusal(fixture: &Fixture, args: &[&str]) -> String {
    let output = run(fixture, args);
    assert!(!output.status.success(), "{args:?} unexpectedly succeeded");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_local_schedule_is_converted_echoed_cleared_and_overridden_by_ship() {
    let fixture = Fixture::new();
    let listed = json(&fixture, &["task", "list", "--json"]);
    let untouched = listed[0]["id"].as_str().unwrap().to_string();
    let before = stored(&fixture, &untouched);
    assert!(!before.is_empty(), "the fixture task is stored");
    let added = run(
        &fixture,
        &[
            "task",
            "add",
            "--title",
            "Scheduled fixture",
            "--complexity",
            "low",
            "--acceptance-criteria",
            "Starts after its time",
            "--not-before",
            "2099-01-01T18:00",
        ],
    );
    assert!(added.status.success(), "{added:?}");
    let id = String::from_utf8_lossy(&added.stdout).trim().to_string();
    assert!(
        String::from_utf8_lossy(&added.stderr).contains("Not before: 2099-01-01 09:00"),
        "{added:?}"
    );
    let shown = json(&fixture, &["task", "show", &id, "--json"]);
    assert_eq!(shown["not_before"], "2099-01-01T09:00:00Z", "{shown}");

    let malformed = refusal(
        &fixture,
        &["task", "update", &id, "--not-before", "2027-01-01"],
    );
    assert!(malformed.contains("--not-before"), "{malformed}");
    assert!(malformed.contains("RFC 3339"), "{malformed}");
    assert!(malformed.contains("`YYYY-MM-DDTHH:MM`"), "{malformed}");
    assert!(malformed.contains("`2026-11-06T09:00:00Z`"), "{malformed}");
    assert!(malformed.contains("`2027-01-01`"), "{malformed}");
    let both = refusal(
        &fixture,
        &[
            "task",
            "update",
            &id,
            "--not-before",
            "2099-01-02T09:00:00Z",
            "--clear-not-before",
        ],
    );
    assert!(both.contains("--clear-not-before"), "{both}");

    json(&fixture, &["task", "update", &id, "--approve", "--json"]);
    // An explicit operator ship overrides the not_before hold (ORB-25082). The
    // fixture has no Git remote, so the ship stops later, at PR delivery, and
    // never with the schedule refusal.
    let ship = run(&fixture, &["run", "ship", &id, "--json"]);
    assert!(!ship.status.success(), "{ship:?}");
    let error: Value = serde_json::from_slice(&ship.stderr)
        .unwrap_or_else(|_| panic!("one JSON error: {}", String::from_utf8_lossy(&ship.stderr)));
    assert_eq!(error["code"], "pr_forge_remote_missing", "{error}");

    let updated = run(
        &fixture,
        &["task", "update", &id, "--not-before", "2099-02-01T09:30"],
    );
    assert!(
        String::from_utf8_lossy(&updated.stdout).contains("Not before: 2099-02-01 00:30"),
        "{updated:?}"
    );
    let cleared = json(
        &fixture,
        &["task", "update", &id, "--clear-not-before", "--json"],
    );
    assert!(cleared.get("not_before").is_none(), "{cleared}");
    for (path, bytes) in stored(&fixture, &id) {
        assert!(
            !String::from_utf8_lossy(&bytes).contains("not_before"),
            "a cleared schedule is not written: {}",
            path.display()
        );
    }
    assert_eq!(
        stored(&fixture, &untouched),
        before,
        "a record without a schedule round-trips byte-identical"
    );
}

#[test]
fn task_add_shares_hold_tags_schedule_defaults_and_refusals() {
    let fixture = Fixture::new();
    let initial_count = json(&fixture, &["task", "list", "--json"])
        .as_array()
        .expect("task list")
        .len();

    // Valid hold plus an unrelated explicit tag appends `no-drain` while keeping the tag.
    let held = json(
        &fixture,
        &[
            "task",
            "add",
            "--title",
            "Held CLI task",
            "--complexity",
            "low",
            "--tag",
            "docs",
            "--hold-reason",
            "Waiting for upstream",
            "--hold-until",
            "Upstream merges",
            "--json",
        ],
    );
    let held_id = held["id"].as_str().expect("held task id").to_string();
    let shown = json(&fixture, &["task", "show", &held_id, "--json"]);
    let tags: Vec<&str> = shown["tags"]
        .as_array()
        .expect("tags array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(tags.contains(&"docs"), "{shown}");
    assert!(tags.contains(&"no-drain"), "{shown}");
    assert_eq!(shown["hold"]["reason"], "Waiting for upstream", "{shown}");
    assert_eq!(shown["hold"]["until"], "Upstream merges", "{shown}");
    assert_eq!(shown["priority"], "medium", "{shown}");
    assert_eq!(shown["status"], "proposed", "{shown}");
    assert_eq!(shown["description"], "", "{shown}");

    // Local convenience and explicit RFC 3339 offset persist the same UTC instant.
    let local_scheduled = json(
        &fixture,
        &[
            "task",
            "add",
            "--title",
            "Local CLI schedule",
            "--complexity",
            "low",
            "--not-before",
            "2099-01-01T18:00",
            "--status",
            "backlog",
            "--json",
        ],
    );
    let offset_scheduled = json(
        &fixture,
        &[
            "task",
            "add",
            "--title",
            "Offset CLI schedule",
            "--complexity",
            "low",
            "--not-before",
            "2099-01-01T11:00:00+02:00",
            "--status",
            "someday",
            "--json",
        ],
    );
    assert_eq!(
        local_scheduled["not_before"], "2099-01-01T09:00:00Z",
        "{local_scheduled}"
    );
    assert_eq!(
        offset_scheduled["not_before"], local_scheduled["not_before"],
        "{offset_scheduled}"
    );
    assert_eq!(local_scheduled["status"], "backlog", "{local_scheduled}");
    assert_eq!(offset_scheduled["status"], "someday", "{offset_scheduled}");

    let count_before_refusals = json(&fixture, &["task", "list", "--json"])
        .as_array()
        .expect("task list")
        .len();
    assert_eq!(count_before_refusals, initial_count + 3);

    // Invalid holds and malformed schedules refuse without writing a task.
    for args in [
        &[
            "task",
            "add",
            "--title",
            "Blank hold",
            "--complexity",
            "low",
            "--hold-reason",
            " ",
            "--hold-until",
            "tomorrow",
        ][..],
        &[
            "task",
            "add",
            "--title",
            "Half hold",
            "--complexity",
            "low",
            "--hold-reason",
            "waiting",
        ][..],
        &[
            "task",
            "add",
            "--title",
            "Bad schedule",
            "--complexity",
            "low",
            "--not-before",
            "next tuesday",
        ][..],
    ] {
        let error = refusal(&fixture, args);
        assert!(!error.is_empty(), "{args:?}");
    }

    // A date-only `--not-before` on add names the flag, both accepted
    // forms, and the value (the reported reproduction).
    let bad_add = refusal(
        &fixture,
        &[
            "task",
            "add",
            "--title",
            "Bad schedule",
            "--complexity",
            "low",
            "--not-before",
            "2027-01-01",
        ],
    );
    assert!(bad_add.contains("--not-before"), "{bad_add}");
    assert!(bad_add.contains("RFC 3339"), "{bad_add}");
    assert!(bad_add.contains("`YYYY-MM-DDTHH:MM`"), "{bad_add}");
    assert!(bad_add.contains("`2027-01-01`"), "{bad_add}");

    // An unauthorized agent caller cannot pass `--granted-tools`.
    let denied = fixture
        .command(&[
            "task",
            "add",
            "--title",
            "Unauthorized CLI grant",
            "--complexity",
            "low",
            "--granted-tools",
            "orbit.decision:list",
        ])
        .env("TZ", ZONE)
        .env("ORBIT_AGENT_MODEL", "codex")
        .env("ORBIT_MANAGED_RUN_ID", "jrun-cli-unauth-grant")
        .output()
        .expect("spawn unauthorized grant");
    assert!(!denied.status.success(), "{denied:?}");

    let count_after_refusals = json(&fixture, &["task", "list", "--json"])
        .as_array()
        .expect("task list")
        .len();
    assert_eq!(
        count_after_refusals, count_before_refusals,
        "refused creates must not write tasks"
    );
}

#[test]
fn task_update_shares_complexity_hold_force_and_tool_only_rules() {
    let fixture = Fixture::new();
    let created = json(
        &fixture,
        &[
            "task",
            "add",
            "--title",
            "CLI update parity",
            "--complexity",
            "medium",
            "--status",
            "backlog",
            "--json",
        ],
    );
    let id = created["id"].as_str().expect("task id").to_string();

    // Native CLI `--complexity` accepts assessed enum values; `orbit tool run`
    // accepts complexity aliases and refuses `unassessed` via shared assembly.
    let cli_complexity = json(
        &fixture,
        &["task", "update", &id, "--complexity", "hard", "--json"],
    );
    assert_eq!(cli_complexity["complexity"], "hard", "{cli_complexity}");
    for (alias, expected) in [
        ("easy", "low"),
        ("small", "low"),
        ("trivial", "low"),
        ("large", "hard"),
        ("big", "hard"),
    ] {
        let updated = json(
            &fixture,
            &[
                "tool",
                "run",
                "orbit.task.update",
                "--input",
                &serde_json::json!({ "id": id, "complexity": alias }).to_string(),
                "--json",
            ],
        );
        assert_eq!(updated["complexity"], expected, "{alias}: {updated}");
    }
    let unassessed = refusal(
        &fixture,
        &[
            "tool",
            "run",
            "orbit.task.update",
            "--input",
            &serde_json::json!({ "id": id, "complexity": "unassessed" }).to_string(),
        ],
    );
    assert!(unassessed.contains("unassessed"), "{unassessed}");

    // Hold sets and releases cleanly; invalid hold object/array shapes via
    // tool run share the task-app refusal.
    let held = json(
        &fixture,
        &[
            "task",
            "update",
            &id,
            "--hold-reason",
            "Waiting for upstream",
            "--hold-until",
            "Upstream merges",
            "--json",
        ],
    );
    assert_eq!(held["hold"]["reason"], "Waiting for upstream", "{held}");
    assert_eq!(held["hold"]["until"], "Upstream merges", "{held}");
    let released = json(
        &fixture,
        &["task", "update", &id, "--release-hold", "--json"],
    );
    assert!(released.get("hold").is_none(), "{released}");

    let bad_hold_obj = refusal(
        &fixture,
        &[
            "tool",
            "run",
            "orbit.task.update",
            "--input",
            &serde_json::json!({ "id": id, "hold": { "reason": "only" } }).to_string(),
        ],
    );
    assert!(
        bad_hold_obj.contains("hold must be an object with string fields reason and until"),
        "{bad_hold_obj}"
    );
    let array_hold = refusal(
        &fixture,
        &[
            "tool",
            "run",
            "orbit.task.update",
            "--input",
            &serde_json::json!({ "id": id, "hold": ["waiting", "tomorrow"] }).to_string(),
        ],
    );
    assert!(!array_hold.is_empty(), "{array_hold}");

    // `--force` without `--status` uses the converged task-app message (same as HTTP 400).
    let force_only = refusal(&fixture, &["task", "update", &id, "--force"]);
    assert!(
        force_only.contains(
            "`force` overrides the lifecycle table for a status change, so it requires \
             `status`; send the target status or drop `force`"
        ),
        "{force_only}"
    );

    if crate::confined_answer::defer_confined_answer(
        "scheduled_task_cli::task_update_shares_complexity_hold_force_and_tool_only_rules",
    ) {
        return;
    }

    // `--force` with `--status` applies a forced transition; `--type` and
    // tool-only `source_task_id` work.
    let forced = fixture.json_as_operator(&[
        "task", "update", &id, "--status", "done", "--force", "--type", "bug", "--json",
    ]);
    assert_eq!(forced["status"], "done", "{forced}");
    assert_eq!(forced["type"], "bug", "{forced}");
    let reopened = fixture.json_as_operator(&[
        "task", "update", &id, "--status", "backlog", "--force", "--json",
    ]);
    assert_eq!(reopened["status"], "backlog", "{reopened}");
    // This host's OS is its implicit label; a fixed `linux` label is
    // unservable on a macOS host, so require the label this host serves.
    let host_label = orbit_types::task::HostOs::current()
        .expect("supported test host")
        .as_str();
    let sourced = json(
        &fixture,
        &[
            "tool",
            "run",
            "orbit.task.update",
            "--input",
            &serde_json::json!({
                "id": id,
                "source_task_id": "TST-1",
                "requires_labels": [host_label],
            })
            .to_string(),
            "--json",
        ],
    );
    assert_eq!(sourced["source_task_id"], "TST-1", "{sourced}");
    assert_eq!(
        sourced["requires_labels"],
        serde_json::json!([host_label]),
        "{sourced}"
    );
}
