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
        &["task", "update", &id, "--not-before", "next tuesday"],
    );
    assert!(malformed.contains("`next tuesday`"), "{malformed}");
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
