#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use assert_cmd::cargo::cargo_bin_cmd;
use chrono::{DateTime, Utc};
use orbit_common::test_env;
use orbit_types::workflow::{JobRunTrigger, PipelineState};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::{TempDir, tempdir};

use crate::git_repo::SeededRepo;

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    repo: PathBuf,
    root: PathBuf,
    routine_name: String,
}

impl Fixture {
    fn initialized() -> Self {
        let temp = tempdir().expect("tempdir");
        let home = temp.path().join("empty-home");
        let repo = temp.path().join("repo");
        let root = temp.path().join("custom-root");
        fs::create_dir_all(&home).expect("create empty home");
        fs::create_dir_all(&repo).expect("create repo");
        crate::git_repo::SeededRepo::new(&repo)
            .readme("# routine root test\n")
            .build();

        let root_arg = root.to_string_lossy().into_owned();
        run_success(
            &repo,
            &home,
            &[
                "--root",
                &root_arg,
                "init",
                "--non-interactive",
                "--machine-name",
                "routine-root-host",
                "--task-prefix",
                "RR",
            ],
            None,
        );
        run_success(
            &repo,
            &home,
            &[
                "--root",
                &root_arg,
                "workspace",
                "init",
                "--name",
                "routine-root",
            ],
            None,
        );
        assert_home_empty(&home);

        let list = run_json(
            &repo,
            &home,
            &["--root", &root_arg, "routine", "list", "--format", "json"],
            None,
        );
        let routine_name = list["routines"]
            .as_array()
            .and_then(|routines| routines.first())
            .and_then(|routine| routine["name"].as_str())
            .unwrap_or_else(|| panic!("seeded routine name in custom-root list: {list}"))
            .to_string();

        Self {
            _temp: temp,
            home,
            repo,
            root,
            routine_name,
        }
    }
}

/// The UTC reads taken just before and after one human-output run. The CLI
/// formats with its own clock somewhere inside this window.
type ClockWindow = (DateTime<Utc>, DateTime<Utc>);

#[test]
fn removed_checkout_validation_preserves_each_command_persistence_policy() {
    if crate::isolated_test::run_in_child(
        "routine_root::removed_checkout_validation_preserves_each_command_persistence_policy",
    ) {
        return;
    }
    let fixture = Fixture::initialized();
    let root = fixture.root.to_str().expect("root path");
    let registry_path = fixture.root.join("workspaces.json");
    let before = fs::read(&registry_path).expect("registry before checkout removal");
    fs::rename(&fixture.repo, fixture.repo.with_extension("removed")).expect("move checkout");

    let list = run_json(
        &fixture.root,
        &fixture.home,
        &["--root", root, "routine", "list", "--json"],
        None,
    );
    assert_eq!(list["routines"], serde_json::json!([]), "{list}");
    assert_eq!(fs::read(&registry_path).unwrap(), before);

    let listed = run_json(
        &fixture.root,
        &fixture.home,
        &["--root", root, "workspace", "list", "--json"],
        None,
    );
    assert_eq!(listed[0]["status"], "invalid", "{listed}");
    // Listing reports validation without persisting it.
    assert_eq!(fs::read(&registry_path).unwrap(), before);

    // Clock discovery persists validation even when no workspace can be swept.
    let sweep = run_json(
        &fixture.root,
        &fixture.home,
        &["--root", root, "clock", "tick", "--dry-run", "--json"],
        None,
    );
    assert_eq!(sweep["reports"], serde_json::json!([]), "{sweep}");
    let persisted: Value = serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    assert_eq!(persisted["workspaces"][0]["status"], "invalid");
}

#[test]
fn clock_tick_reports_where_the_pass_spent_its_time() {
    if crate::isolated_test::run_in_child(
        "routine_root::clock_tick_reports_where_the_pass_spent_its_time",
    ) {
        return;
    }
    let fixture = Fixture::initialized();
    let root = fixture.root.to_str().expect("root path");
    let tick = |args: &[&str]| {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&fixture.repo)
            .env("HOME", &fixture.home)
            .env("USERPROFILE", &fixture.home)
            .args(["--root", root, "clock", "tick"])
            .args(args)
            .output()
            .expect("run clock tick")
    };
    let timing_lines = |stdout: &[u8]| {
        String::from_utf8_lossy(stdout)
            .lines()
            .filter(|line| line.starts_with("clock tick timing: "))
            .count()
    };

    let plain = tick(&[]);
    assert!(plain.status.success(), "{plain:?}");
    assert_eq!(timing_lines(&plain.stdout), 1, "{plain:?}");

    let machine = tick(&["--json"]);
    assert!(machine.status.success(), "{machine:?}");
    let document: Value = serde_json::from_slice(&machine.stdout).expect("one JSON document");
    for field in ["wall_ms", "cpu_ms", "lock_wait_ms", "lock_records_ms"] {
        assert!(document["timing"][field].is_u64(), "{field}: {document}");
    }
    assert_eq!(document["timing"]["deferred_workspaces"], 0, "{document}");
    assert_eq!(
        document["timing"]["slowest_workspace"]["workspace"], "routine-root",
        "{document}"
    );
    assert!(document["timing"]["steps"].is_array(), "{document}");
    let routines: Vec<&Value> = document["reports"]
        .as_array()
        .expect("reports")
        .iter()
        .filter(|row| row["kind"] == "routine")
        .collect();
    assert!(!routines.is_empty(), "{document}");
    assert!(
        routines.iter().all(|row| row["elapsed_ms"].is_u64()),
        "{document}"
    );

    // A pass that fails once it has begun still says where its time went.
    orbit_common::fs::io::atomic_write_text(&fixture.root.join("clock.toml"), "not toml [")
        .expect("break clock settings");
    let failed = tick(&[]);
    assert!(!failed.status.success(), "{failed:?}");
    assert_eq!(timing_lines(&failed.stdout), 1, "{failed:?}");

    // In a machine mode stdout stays empty and stderr is the error object.
    let assert_machine_failure = |args: &[&str]| {
        let failed = tick(args);
        assert!(!failed.status.success(), "{args:?}: {failed:?}");
        assert!(failed.stdout.is_empty(), "{args:?}: {failed:?}");
        let error: Value = serde_json::from_slice(&failed.stderr)
            .unwrap_or_else(|err| panic!("{args:?}: one JSON object ({err}): {failed:?}"));
        assert!(error["code"].is_string(), "{args:?}: {error}");
        assert!(error["error"].is_string(), "{args:?}: {error}");
    };
    for args in [
        &["--json"][..],
        &["--format", "json"],
        &["--format", "ndjson"],
    ] {
        assert_machine_failure(args);
    }
    fs::remove_file(fixture.root.join("clock.toml")).expect("remove broken clock settings");
    assert_machine_failure(&["--workspace", "no-such-workspace", "--json"]);
}

fn routine_list_preserves_unchanged_registry_modification_time() {
    let fixture = Fixture::initialized();
    let root_arg = fixture.root.to_string_lossy().into_owned();
    let registry_path = fixture.root.join("workspaces.json");
    let contents = fs::read(&registry_path).expect("read initialized registry");
    // A rewrite must get a different timestamp, even on coarse-resolution filesystems.
    fs::File::options()
        .write(true)
        .open(&registry_path)
        .expect("open registry to set modification time")
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000))
        .expect("set registry modification time");
    let modified = fs::metadata(&registry_path)
        .expect("registry metadata before listing")
        .modified()
        .expect("registry modification time before listing");

    let list = run_json(
        &fixture.repo,
        &fixture.home,
        &["--root", &root_arg, "routine", "list", "--format", "json"],
        None,
    );

    assert!(
        list["routines"]
            .as_array()
            .is_some_and(|routines| !routines.is_empty()),
        "routine status discovery must visit the registered workspace: {list}"
    );
    assert_eq!(
        fs::metadata(&registry_path)
            .expect("registry metadata after listing")
            .modified()
            .expect("registry modification time after listing"),
        modified,
        "read-only routine discovery must preserve the registry runtime cache stamp"
    );
    assert_eq!(
        fs::read(&registry_path).expect("read registry after listing"),
        contents,
        "read-only routine discovery must preserve the registry contents"
    );
    assert_home_empty(&fixture.home);
}

/// NEXT DUE and LAST FIRE read in the CLI's short UTC form whatever the host
/// zone, so one row never mixes zones [ORB-14709]. `routine show` of the same
/// routine reads its due, fire, pause and breaker instants the same way
/// [ORB-30444].
fn routine_list_prints_next_due_and_last_fire_in_one_zone() {
    let fixture = Fixture::initialized();
    let root_arg = fixture.root.to_string_lossy().into_owned();
    let args = ["--root", root_arg.as_str(), "routine", "list"];
    let list = run_json(
        &fixture.repo,
        &fixture.home,
        &[args.as_slice(), &["--format", "json"]].concat(),
        None,
    );
    let scheduled = list["routines"]
        .as_array()
        .and_then(|routines| {
            routines
                .iter()
                .find(|routine| routine["next_due"].is_string())
        })
        .unwrap_or_else(|| panic!("a cron-scheduled seeded routine: {list}"))["name"]
        .as_str()
        .expect("routine name")
        .to_string();
    let database =
        rusqlite::Connection::open(fixture.root.join("orbit.db")).expect("host database");
    database
        .execute(
            "INSERT INTO routine_fires (routine_name, slot, attempt, state, run_id, source_workspace, created_at, updated_at) \
             VALUES (?1, '2026-01-15T08:00:00+00:00', 1, 'succeeded', 'jrun-zone-fixture', 'routine-root', \
                     '2026-01-15T08:00:01+00:00', '2026-01-15T08:01:00+00:00')",
            [&scheduled],
        )
        .expect("record a UTC fire");
    drop(database);

    // The cron projects in the host zone, so the structured samples take the
    // text run's zone and compare the same occurrence.
    let list_before = run_json_with_env(
        &fixture.repo,
        &fixture.home,
        &[args.as_slice(), &["--format", "json"]].concat(),
        None,
        &[("TZ", "Asia/Kolkata")],
    );
    // A zone without daylight saving, so one offset names the whole row.
    let (text, text_clock) = timed(|| {
        run_text_with_env(
            &fixture.repo,
            &fixture.home,
            &args,
            None,
            &[("TZ", "Asia/Kolkata")],
        )
    });
    // The same list command after the human run brackets its due value.
    let list_after = run_json_with_env(
        &fixture.repo,
        &fixture.home,
        &[args.as_slice(), &["--format", "json"]].concat(),
        None,
        &[("TZ", "Asia/Kolkata")],
    );
    let row = text
        .lines()
        .find(|line| line.contains(&scheduled))
        .unwrap_or_else(|| panic!("a row for {scheduled}:\n{text}"));
    let last_fire = short_utc_forms("2026-01-15T08:00:00+00:00", text_clock);
    assert!(
        !regex::Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d")
            .expect("instant pattern")
            .is_match(row),
        "no full RFC 3339 instant in the human row:\n{row}"
    );
    let next_due = row.split('\t').nth(5).unwrap_or_default();
    assert!(
        regex::Regex::new(r"^(\d{4}-)?(\d\d-\d\d )?\d\d:\d\d$")
            .expect("short time pattern")
            .is_match(next_due),
        "NEXT DUE reads in short UTC:\n{row}"
    );
    assert_short_utc_due(
        next_due,
        &listed_next_due(&list_before, &scheduled),
        &listed_next_due(&list_after, &scheduled),
        text_clock,
        "NEXT DUE",
    );
    assert!(
        last_fire
            .iter()
            .any(|short| row.contains(&format!("succeeded @ {short}"))),
        "the UTC fire reads in short UTC whatever the host zone ({last_fire:?}):\n{row}"
    );

    // Each human due value must match a structured sample from the same
    // command, taken just before or after the human run. Separate subprocesses
    // can straddle a cron cutover, so either side passes, while a wall-clock
    // render in another zone matches neither. The fire, pause and breaker event
    // are fixed fixture instants; the token slot is not a time.
    let database =
        rusqlite::Connection::open(fixture.root.join("orbit.db")).expect("host database");
    database
        .execute(
            "INSERT INTO routine_breaker_events (routine_name, event, actor, detail, run_id, at) \
             VALUES (?1, 'tripped', 'sweep', 'timeout', 'jrun-zone-fixture', '2026-01-15T08:00:00+00:00')",
            [&scheduled],
        )
        .expect("record a breaker event");
    database
        .execute(
            "INSERT INTO routine_fires (routine_name, slot, attempt, state, run_id, source_workspace, created_at, updated_at) \
             VALUES (?1, 'manual-token', 1, 'succeeded', 'jrun-token-fixture', 'routine-root', \
                     '2026-01-15T08:02:00+00:00', '2026-01-15T08:02:00+00:00')",
            [&scheduled],
        )
        .expect("record a fire with a non-time slot");
    drop(database);
    run_success(
        &fixture.repo,
        &fixture.home,
        &["--root", &root_arg, "routine", "pause", &scheduled],
        None,
    );

    let show_args = [
        "--root",
        root_arg.as_str(),
        "routine",
        "show",
        scheduled.as_str(),
    ];
    let detail_json_before = run_json_with_env(
        &fixture.repo,
        &fixture.home,
        &[show_args.as_slice(), &["--format", "json"]].concat(),
        None,
        &[("TZ", "Asia/Kolkata")],
    );
    let (detail, detail_clock) = timed(|| {
        run_text_with_env(
            &fixture.repo,
            &fixture.home,
            &show_args,
            None,
            &[("TZ", "Asia/Kolkata")],
        )
    });
    // Keep the same non-UTC host zone for both output formats.
    let detail_json = run_json_with_env(
        &fixture.repo,
        &fixture.home,
        &[show_args.as_slice(), &["--format", "json"]].concat(),
        None,
        &[("TZ", "Asia/Kolkata")],
    );
    let detail_next_due_json = detail_json["next_due"]
        .as_str()
        .unwrap_or_else(|| panic!("a full next_due instant in the detail JSON: {detail_json}"));
    let paused_at = detail_json["paused_at"]
        .as_str()
        .unwrap_or_else(|| panic!("a full paused_at instant in the detail JSON: {detail_json}"));
    // The breaker event and the fire slot name the same fixed instant.
    let fixture_fire_short = short_utc_forms("2026-01-15T08:00:00+00:00", detail_clock);
    let detail_next_due = detail
        .lines()
        .find_map(|line| line.strip_prefix("Next due: "))
        .unwrap_or_else(|| panic!("detail's Next due line:\n{detail}"));
    assert!(
        regex::Regex::new(r"^(\d{4}-)?(\d\d-\d\d )?\d\d:\d\d$")
            .expect("short time pattern")
            .is_match(detail_next_due),
        "detail's Next due reads in short UTC:\n{detail}"
    );
    assert_short_utc_due(
        detail_next_due,
        detail_json_before["next_due"].as_str().unwrap_or_else(|| {
            panic!("a full next_due instant in the earlier detail JSON: {detail_json_before}")
        }),
        detail_next_due_json,
        detail_clock,
        "detail's Next due",
    );
    assert!(
        short_utc_forms(paused_at, detail_clock)
            .iter()
            .any(|short| detail.contains(&format!("Paused: yes (since {short})"))),
        "the pause reads in short UTC:\n{detail}"
    );
    assert!(
        fixture_fire_short
            .iter()
            .any(|short| detail.contains(&format!(
                "  [tripped] {short} by sweep (timeout) run jrun-zone-fixture"
            ))),
        "the breaker event reads in short UTC:\n{detail}"
    );
    assert!(
        fixture_fire_short
            .iter()
            .any(|short| detail.contains(&format!(
                "[succeeded] slot {short} attempt 1 run jrun-zone-fixture"
            ))),
        "the UTC fire reads in short UTC in the detail:\n{detail}"
    );
    assert!(
        detail.contains("[succeeded] slot manual-token attempt 1 run jrun-token-fixture"),
        "a non-time slot prints as recorded:\n{detail}"
    );
    assert!(
        regex::Regex::new(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d")
            .expect("full instant pattern")
            .is_match(detail_next_due_json),
        "structured next_due keeps the full instant: {detail_next_due_json}"
    );
    assert_eq!(
        detail_json["breaker_events"][0]["at"], "2026-01-15T08:00:00+00:00",
        "structured breaker event keeps the full instant"
    );
    let json_fires = detail_json["recent_fires"]
        .as_array()
        .expect("recent fires in the detail JSON");
    assert!(
        json_fires
            .iter()
            .any(|fire| fire["slot"] == "2026-01-15T08:00:00+00:00"),
        "structured recent fire keeps the full slot instant: {detail_json}"
    );
    assert!(
        json_fires.iter().any(|fire| fire["slot"] == "manual-token"),
        "structured recent fire keeps the non-time slot as recorded: {detail_json}"
    );
    assert_home_empty(&fixture.home);
}

fn routine_list_honors_explicit_root_over_uninitialized_home_and_environment() {
    let fixture = Fixture::initialized();
    let root_arg = fixture.root.to_string_lossy().into_owned();
    let uninitialized_env_root = fixture.home.join(".orbit");

    let list = run_json(
        &fixture.repo,
        &fixture.home,
        &["--root", &root_arg, "routine", "list", "--format", "json"],
        Some(&uninitialized_env_root),
    );

    assert_eq!(list["machine_name"], "routine-root-host");
    let routines = list["routines"].as_array().expect("routine list array");
    assert!(
        routines
            .iter()
            .any(|routine| routine["name"] == fixture.routine_name),
        "custom-root routine list omitted its fixture-captured seeded routine: {list}"
    );
    assert_home_empty(&fixture.home);
}

fn routine_list_workspace_selector_scopes_results_and_reports_empty_workspaces() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let root_repo = temp.path().join("root-repo");
    fs::create_dir_all(&home).expect("create isolated home");
    fs::create_dir_all(&root_repo).expect("create root repo");
    crate::git_repo::SeededRepo::new(&root_repo)
        .readme("# routine root test\n")
        .build();
    run_success(
        &root_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "routine-filter-host",
            "--task-prefix",
            "RF",
        ],
        None,
    );
    run_success(
        &root_repo,
        &home,
        &["workspace", "init", "--name", "routine-root"],
        None,
    );

    let other_repo = temp.path().join("other-repo");
    fs::create_dir_all(&other_repo).expect("create other repo");
    crate::git_repo::SeededRepo::new(&other_repo)
        .readme("# routine root test\n")
        .build();
    run_success(
        &other_repo,
        &home,
        &["workspace", "init", "--name", "other-workspace"],
        None,
    );
    let other_routines_dir = other_repo.join(".orbit/routines");
    let routine_paths = fs::read_dir(&other_routines_dir)
        .expect("read other workspace routines")
        .map(|entry| entry.expect("routine directory entry").path())
        .filter(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("yaml"))
        })
        .collect::<Vec<_>>();
    assert!(routine_paths.len() > 1, "fixture seeds multiple routines");
    for path in routine_paths.iter().skip(1) {
        fs::remove_file(path).expect("remove unrelated seeded routine");
    }

    let empty_repo = temp.path().join("empty-repo");
    fs::create_dir_all(&empty_repo).expect("create empty repo");
    crate::git_repo::SeededRepo::new(&empty_repo)
        .readme("# routine root test\n")
        .build();
    run_success(
        &empty_repo,
        &home,
        &["workspace", "init", "--name", "empty-workspace"],
        None,
    );
    let empty_routines_dir = empty_repo.join(".orbit/routines");
    if empty_routines_dir.exists() {
        fs::remove_dir_all(empty_routines_dir)
            .expect("remove the empty workspace's seeded routines");
    }

    let other_list = run_json(
        &root_repo,
        &home,
        &[
            "routine",
            "list",
            "--workspace",
            "other-workspace",
            "--format",
            "json",
        ],
        None,
    );
    let other_routines = other_list["routines"]
        .as_array()
        .expect("selected routine array");
    assert_eq!(other_routines.len(), 1, "{other_list}");
    assert_eq!(other_routines[0]["source"], "other-workspace");

    let empty_list = run_json(
        &root_repo,
        &home,
        &[
            "routine",
            "list",
            "--workspace",
            "empty-workspace",
            "--format",
            "json",
        ],
        None,
    );
    assert_eq!(empty_list["routines"], serde_json::json!([]));
    let empty_text = run_text(
        &root_repo,
        &home,
        &["routine", "list", "--workspace", "empty-workspace"],
        None,
    );
    assert!(
        empty_text.contains("no routines found in workspace 'empty-workspace'"),
        "{empty_text}"
    );
}

fn routine_commands_honor_orbit_root_and_mutate_only_the_selected_root() {
    let fixture = Fixture::initialized();
    let root_arg = fixture.root.to_string_lossy().into_owned();

    let list = run_json(
        &fixture.repo,
        &fixture.home,
        &["routine", "list", "--format", "json"],
        Some(&fixture.root),
    );
    assert_eq!(list["machine_name"], "routine-root-host");

    run_success(
        &fixture.repo,
        &fixture.home,
        &[
            "--root",
            &root_arg,
            "routine",
            "pause",
            &fixture.routine_name,
        ],
        None,
    );
    let paused = run_json(
        &fixture.repo,
        &fixture.home,
        &["routine", "show", &fixture.routine_name, "--format", "json"],
        Some(&fixture.root),
    );
    assert!(
        paused["paused_at"].is_string(),
        "routine was not paused: {paused}"
    );

    run_success(
        &fixture.repo,
        &fixture.home,
        &["routine", "resume", &fixture.routine_name],
        Some(&fixture.root),
    );
    let resumed = run_json(
        &fixture.repo,
        &fixture.home,
        &[
            "--root",
            &root_arg,
            "routine",
            "show",
            &fixture.routine_name,
            "--format",
            "json",
        ],
        None,
    );
    assert!(
        resumed["paused_at"].is_null(),
        "routine stayed paused: {resumed}"
    );
    assert_home_empty(&fixture.home);
}

fn routine_pause_rejects_unknown_names_and_reports_json_for_known_ones() {
    let fixture = Fixture::initialized();
    let root_arg = fixture.root.to_string_lossy().into_owned();

    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(&fixture.repo)
        .env("HOME", &fixture.home)
        .env("USERPROFILE", &fixture.home)
        .args(["--root", &root_arg, "routine", "pause", "no-such-routine"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "no routine named 'no-such-routine'",
        ));

    let paused = run_json(
        &fixture.repo,
        &fixture.home,
        &[
            "--root",
            &root_arg,
            "routine",
            "pause",
            &fixture.routine_name,
            "--format",
            "json",
        ],
        None,
    );
    assert_eq!(paused["routine"], fixture.routine_name.as_str());
    assert_eq!(paused["paused"], true);
    assert_eq!(paused["changed"], true);

    let resumed = run_json(
        &fixture.repo,
        &fixture.home,
        &[
            "--root",
            &root_arg,
            "routine",
            "resume",
            &fixture.routine_name,
            "--format",
            "json",
        ],
        None,
    );
    assert_eq!(resumed["paused"], false);
    assert_eq!(resumed["changed"], true);

    // Each control row names the routine it was asked about.
    let rows = run_json(
        &fixture.repo,
        &fixture.home,
        &["--root", &root_arg, "audit", "list", "--json"],
        None,
    );
    let controls: Vec<_> = rows
        .as_array()
        .expect("audit rows")
        .iter()
        .filter(|row| {
            row["command"] == "routine"
                && row["status"] == "success"
                && (row["subcommand"] == "pause" || row["subcommand"] == "resume")
        })
        .map(|row| (row["subcommand"].clone(), row["target_id"].clone()))
        .collect();
    let name = serde_json::json!(fixture.routine_name);
    assert_eq!(
        controls,
        [
            ("resume".into(), name.clone()),
            ("pause".into(), name.clone())
        ],
        "{rows}"
    );
    assert_home_empty(&fixture.home);
}

/// A pause or resume whose audit row the store refuses still succeeds with its
/// own result, and stderr names the failed audit write as other commands do. A
/// refused pause in a machine mode leaves stderr one JSON error object that
/// carries the failed write as `audit_warning` (STD-01 R19).
fn routine_pause_and_resume_warn_when_their_audit_row_cannot_be_written() {
    let fixture = Fixture::initialized();
    let root_arg = fixture.root.to_string_lossy().into_owned();
    let database = orbit_config::resolved_audit_db_path(
        &orbit_common::Env::capture(),
        &orbit_config::ConfigRoots::global_only(&fixture.root),
    )
    .expect("audit database path");
    rusqlite::Connection::open(database)
        .expect("open audit database")
        .execute_batch(
            "CREATE TRIGGER injected_routine_control_audit_failure
             BEFORE INSERT ON audit_events
             WHEN NEW.command = 'routine'
               AND NEW.subcommand IN ('pause', 'resume')
             BEGIN
                 SELECT RAISE(ABORT, 'injected audit write failure');
             END;",
        )
        .expect("install audit failure trigger");

    // The same managed-run routing `run_json` gives `--root`: the global root,
    // where the runtime-free audit row goes, is the fixture root.
    let routed = |command: &mut assert_cmd::Command| {
        command
            .current_dir(&fixture.repo)
            .env("HOME", &fixture.home)
            .env("USERPROFILE", &fixture.home)
            .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
            .env("ORBIT_RUN_ID", "routine-root-test")
            .env("ORBIT_REGISTRY_ROOT", &fixture.root);
    };
    for (subcommand, paused, format) in [
        ("pause", true, "json"),
        ("resume", false, "json"),
        ("pause", true, "table"),
    ] {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        routed(&mut command);
        let output = command
            .args([
                "--root",
                &root_arg,
                "routine",
                subcommand,
                &fixture.routine_name,
                "--format",
                format,
            ])
            .assert()
            .success()
            .get_output()
            .clone();
        if format == "json" {
            let result: Value =
                serde_json::from_slice(&output.stdout).expect("routine control JSON");
            assert_eq!(result["paused"], paused, "{subcommand}: {result}");
            assert_eq!(result["changed"], true, "{subcommand}: {result}");
        } else {
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.contains(&format!("paused '{}' on this host", fixture.routine_name)),
                "`routine {subcommand}` in {format} mode keeps its result on stdout:\n{stdout}"
            );
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("warning: failed to write audit event")
                && stderr.contains("injected audit write failure"),
            "`routine {subcommand}` must warn about its unwritten audit row:\n{stderr}"
        );
    }

    // A refused control still fails with its own error, and its audit row is
    // reported the same way.
    let mut refused = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        refused.env_remove(name);
    });
    routed(&mut refused);
    refused
        .args(["--root", &root_arg, "routine", "pause", "no-such-routine"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "no routine named 'no-such-routine'",
        ))
        .stderr(predicates::str::contains(
            "warning: failed to write audit event",
        ));

    // In a machine mode the same refusal leaves stdout empty and stderr one
    // JSON error object, with the failed audit write as `audit_warning`.
    for format in ["json", "ndjson"] {
        let mut refused_machine = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            refused_machine.env_remove(name);
        });
        routed(&mut refused_machine);
        let output = refused_machine
            .args([
                "--root",
                &root_arg,
                "routine",
                "pause",
                "no-such-routine",
                "--format",
                format,
            ])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(
            output.stdout.is_empty(),
            "{format}: stdout must stay empty:\n{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let error: Value = serde_json::from_slice(&output.stderr).unwrap_or_else(|parse| {
            panic!(
                "{format}: stderr must be one JSON object ({parse}):\n{}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
        assert!(
            error["error"]
                .as_str()
                .is_some_and(|message| message.contains("no routine named 'no-such-routine'")),
            "{format}: {error}"
        );
        assert!(
            error["audit_warning"].as_str().is_some_and(|warning| {
                warning.contains("failed to write audit event")
                    && warning.contains("injected audit write failure")
            }),
            "{format}: the audit write failure must be in audit_warning: {error}"
        );
    }
}

/// `routine pause` and `resume` given `--root` or `ORBIT_ROOT` audit their
/// rows in the store they changed, whether or not the invoking HOME has a
/// database, and a refused pause records its failure in that same store.
/// Without either override each row stays where it is written today: the HOME
/// store for an unmanaged call, the registry root for a managed run.
#[test]
fn routine_pause_and_resume_audit_the_store_that_root_selects() {
    if crate::isolated_test::run_in_child(
        "routine_root::routine_pause_and_resume_audit_the_store_that_root_selects",
    ) {
        return;
    }
    for home_has_store in [false, true] {
        let fixture = Fixture::initialized();
        let root_arg = fixture.root.to_string_lossy().into_owned();
        let name = fixture.routine_name.clone();
        let home_store = fixture.home.join(".orbit");
        if home_has_store {
            run_success(
                &fixture.repo,
                &fixture.home,
                &[
                    "init",
                    "--non-interactive",
                    "--machine-name",
                    "routine-root-home",
                    "--task-prefix",
                    "RH",
                ],
                None,
            );
        }
        assert_eq!(
            home_store.join("orbit.db").exists(),
            home_has_store,
            "the HOME store must exist exactly when this case sets it up"
        );

        let (repo, home) = (&fixture.repo, &fixture.home);
        assert_success(
            &run_unmanaged(
                repo,
                home,
                &["--root", &root_arg, "routine", "pause", &name],
                &[],
            ),
            "pause with --root",
        );
        assert_success(
            &run_unmanaged(
                repo,
                home,
                &["--root", &root_arg, "routine", "resume", &name],
                &[],
            ),
            "resume with --root",
        );
        let refused = run_unmanaged(
            repo,
            home,
            &["--root", &root_arg, "routine", "pause", "no-such-routine"],
            &[],
        );
        assert!(
            !refused.status.success(),
            "a pause of an unknown routine must be refused"
        );
        // A managed worker beside its run's broker cannot resume a host routine:
        // the refusal comes before any row is written, so the store is unchanged.
        let beside_broker = run_unmanaged(
            repo,
            home,
            &["--root", &root_arg, "routine", "resume", &name],
            &[
                ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
                ("ORBIT_RUN_ID", "routine-root-test"),
                ("ORBIT_REGISTRY_ROOT", root_arg.as_str()),
                ("ORBIT_PLUGIN_BROKER", "relay.sock"),
            ],
        );
        assert!(
            !beside_broker.status.success(),
            "a managed worker beside its run broker must refuse a routine resume"
        );

        let rows = routine_audit_rows(&fixture.root);
        let shape: Vec<(&str, &str)> = rows
            .iter()
            .map(|(subcommand, status)| (subcommand.as_str(), status.as_str()))
            .collect();
        assert_eq!(
            shape,
            [
                ("pause", "success"),
                ("resume", "success"),
                ("pause", "failure"),
            ],
            "--root must audit each routine row in the store it changed (HOME store: {home_has_store})"
        );
        assert!(
            routine_audit_rows(&home_store).is_empty(),
            "--root routine rows reached the HOME store (HOME store: {home_has_store})"
        );

        let orbit_root_env = [("ORBIT_ROOT", root_arg.as_str())];
        assert_success(
            &run_unmanaged(repo, home, &["routine", "pause", &name], &orbit_root_env),
            "pause with ORBIT_ROOT",
        );
        assert_success(
            &run_unmanaged(repo, home, &["routine", "resume", &name], &orbit_root_env),
            "resume with ORBIT_ROOT",
        );
        let refused_env = run_unmanaged(
            repo,
            home,
            &["routine", "pause", "no-such-routine"],
            &orbit_root_env,
        );
        assert!(
            !refused_env.status.success(),
            "a pause of an unknown routine with ORBIT_ROOT must be refused"
        );
        let rows = routine_audit_rows(&fixture.root);
        let shape: Vec<(&str, &str)> = rows
            .iter()
            .map(|(subcommand, status)| (subcommand.as_str(), status.as_str()))
            .collect();
        assert_eq!(
            shape,
            [
                ("pause", "success"),
                ("resume", "success"),
                ("pause", "failure"),
                ("pause", "success"),
                ("resume", "success"),
                ("pause", "failure"),
            ],
            "ORBIT_ROOT must audit each routine row in the store it changed (HOME store: {home_has_store})"
        );
        assert!(
            routine_audit_rows(&home_store).is_empty(),
            "ORBIT_ROOT routine rows reached the HOME store (HOME store: {home_has_store})"
        );
        assert_eq!(
            home_store.join("orbit.db").exists(),
            home_has_store,
            "ORBIT_ROOT must not create a HOME store when none existed"
        );

        if !home_has_store {
            continue;
        }
        // Without `--root` or `ORBIT_ROOT`, the HOME store is the one the
        // command changes and audits, so the routine is seeded in a workspace
        // registered there.
        let home_repo = fixture._temp.path().join("home-repo");
        fs::create_dir_all(&home_repo).expect("create HOME workspace repo");
        SeededRepo::new(&home_repo)
            .readme("# home routine test\n")
            .build();
        run_success(
            &home_repo,
            home,
            &["workspace", "init", "--name", "home-routine-workspace"],
            None,
        );
        fs::write(
            home_repo.join(".orbit/routines/home-routine.yaml"),
            "schemaVersion: 1\nname: home-routine\nenabled: false\ntrigger:\n  \
             cron: \"17 5 * * 1\"\n  missed_run: skip\ntarget: job:store_gc_pipeline\n",
        )
        .expect("write the HOME workspace routine");
        assert_success(
            &run_unmanaged(&home_repo, home, &["routine", "pause", "home-routine"], &[]),
            "pause without --root",
        );
        assert_eq!(
            routine_audit_rows(&home_store),
            [("pause".to_string(), "success".to_string())],
            "a call without --root must audit in the HOME store"
        );
        assert_eq!(
            routine_audit_rows(&fixture.root).len(),
            6,
            "a call without --root or ORBIT_ROOT must not add rows to the selected store"
        );
        // A managed run without `--root` keeps its registry root as the audit
        // store, as it does today.
        assert_success(
            &run_unmanaged(
                &home_repo,
                home,
                &["routine", "resume", "home-routine"],
                &[
                    ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
                    ("ORBIT_RUN_ID", "routine-root-test"),
                    ("ORBIT_REGISTRY_ROOT", root_arg.as_str()),
                ],
            ),
            "managed resume without --root",
        );
        assert_eq!(
            routine_audit_rows(&fixture.root).last(),
            Some(&("resume".to_string(), "success".to_string())),
            "a managed run without --root must audit in its registry root"
        );
    }
}

/// `routine enable`/`disable` select a routine host-wide but audit under the
/// workspace the command runs in, so a routine of another workspace is refused
/// without a write and a routine of the invoking workspace is audited there.
#[test]
fn routine_toggle_edits_and_audits_only_the_invoking_workspace() {
    if crate::isolated_test::run_in_child(
        "routine_root::routine_toggle_edits_and_audits_only_the_invoking_workspace",
    ) {
        return;
    }
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    fs::create_dir_all(&home).expect("create isolated home");
    let mut repos = Vec::new();
    for (index, workspace) in ["toggle-a", "toggle-b"].into_iter().enumerate() {
        let repo = temp.path().join(workspace);
        fs::create_dir_all(&repo).expect("create repo");
        crate::git_repo::SeededRepo::new(&repo)
            .readme("# routine toggle test\n")
            .build();
        if index == 0 {
            run_success(
                &repo,
                &home,
                &[
                    "init",
                    "--non-interactive",
                    "--machine-name",
                    "routine-toggle-host",
                    "--task-prefix",
                    "RT",
                ],
                None,
            );
        }
        run_success(
            &repo,
            &home,
            &["workspace", "init", "--name", workspace],
            None,
        );
        let routine = format!("resident-cycle-{}", &workspace[7..]);
        fs::write(
            repo.join(format!(".orbit/routines/{routine}.yaml")),
            format!(
                "schemaVersion: 1\nname: {routine}\nenabled: false\ntrigger:\n  \
                 cron: \"17 5 * * 1\"\n  missed_run: skip\ntarget: job:store_gc_pipeline\n"
            ),
        )
        .expect("write the workspace's own routine");
        repos.push((workspace, repo, routine));
    }
    let (name_a, repo_a, routine_a) = &repos[0];
    let (name_b, repo_b, routine_b) = &repos[1];
    let definition = |repo: &Path, routine: &str| {
        fs::read_to_string(repo.join(format!(".orbit/routines/{routine}.yaml")))
            .expect("read routine definition")
    };
    let applied_toggles = |workspace_repo: &Path| -> Vec<String> {
        let id = workspace_id(workspace_repo);
        run_json(
            workspace_repo,
            &home,
            &["audit", "list", "--workspace-id", &id, "--json"],
            None,
        )
        .as_array()
        .expect("audit rows")
        .iter()
        // A refused attempt is audited as a failure under the invoking workspace.
        .filter(|row| row["command"] == "routine" && row["status"] == "success")
        .map(|row| {
            format!(
                "{}:{}",
                row["subcommand"].as_str().unwrap_or_default(),
                row["target_id"].as_str().unwrap_or_default()
            )
        })
        .collect()
    };
    // The toggle verbs are operator-only; the override is recorded in the audit.
    let operator = |cwd: &Path, args: &[&str]| {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(cwd)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("ORBIT_OPERATOR", "1")
            .args(args)
            .assert()
    };
    let refuse = |cwd: &Path, args: &[&str]| {
        let output = operator(cwd, args).failure().get_output().clone();
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    let (before_a, before_b) = (definition(repo_a, routine_a), definition(repo_b, routine_b));

    // An explicit selector for A cannot reach B's routine, in either direction.
    let stderr = refuse(
        repo_a,
        &["--workspace", name_a, "routine", "enable", routine_b],
    );
    assert!(
        stderr.contains("workspace_mismatch:")
            && stderr.contains(name_b)
            && stderr.contains("--workspace"),
        "mismatch carries the shared code and names the routine's workspace: {stderr}"
    );
    // An unlisted name is the shared `routine_not_found` refusal.
    let stderr = refuse(repo_a, &["routine", "enable", "no-such-routine"]);
    assert!(
        stderr.contains("routine_not_found: routine 'no-such-routine' was not found"),
        "unlisted routine reports the shared refusal: {stderr}"
    );
    // Neither does the cwd: running from A cannot enable B's routine.
    refuse(repo_a, &["routine", "enable", routine_b]);
    refuse(
        repo_b,
        &["--workspace", name_b, "routine", "disable", routine_a],
    );
    assert_eq!(
        (definition(repo_a, routine_a), definition(repo_b, routine_b)),
        (before_a.clone(), before_b.clone()),
        "a refused toggle changes neither definition"
    );

    // Selecting the routine's own workspace works from any cwd, and the audit
    // row lands under that workspace rather than the cwd's.
    for (verb, enabled) in [("enable", true), ("disable", false)] {
        let stdout = operator(
            repo_a,
            &["--workspace", name_b, "routine", verb, routine_b, "--json"],
        )
        .success()
        .get_output()
        .stdout
        .clone();
        let out: Value = serde_json::from_slice(&stdout).expect("toggle JSON");
        assert_eq!(out["enabled"], enabled, "{out}");
        assert_eq!(out["changed"], true, "{out}");
        assert_eq!(
            definition(repo_b, routine_b).contains("enabled: true"),
            enabled,
            "B's definition follows `{verb}`"
        );
        assert_eq!(definition(repo_a, routine_a), before_a, "A is untouched");
    }
    operator(repo_a, &["routine", "enable", routine_a]).success();
    assert!(definition(repo_a, routine_a).contains("enabled: true"));
    // Re-enabling reports the shared outcome's `changed: false`.
    let stdout = operator(repo_a, &["routine", "enable", routine_a, "--json"])
        .success()
        .get_output()
        .stdout
        .clone();
    let out: Value = serde_json::from_slice(&stdout).expect("toggle JSON");
    assert_eq!(out["changed"], false, "{out}");
    assert_eq!(
        definition(repo_b, routine_b),
        before_b,
        "B is back to its disabled definition"
    );

    assert_eq!(
        applied_toggles(repo_b),
        [
            format!("disable:{routine_b}"),
            format!("enable:{routine_b}")
        ],
        "B's audit holds exactly the toggles applied to B, newest first"
    );
    assert_eq!(
        applied_toggles(repo_a),
        [format!("enable:{routine_a}"), format!("enable:{routine_a}")],
        "A's audit holds only the toggles applied to A (the second unchanged), not the ones aimed at B"
    );
}

/// Disabling the last enabled preparation routine prints what changes for
/// admission and enabling one ends the off state; any other routine prints
/// neither.
#[test]
fn routine_toggle_names_the_task_pilot_switch() {
    if crate::isolated_test::run_in_child(
        "routine_root::routine_toggle_names_the_task_pilot_switch",
    ) {
        return;
    }
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("pilot-switch");
    fs::create_dir_all(&home).expect("create isolated home");
    fs::create_dir_all(&repo).expect("create repo");
    crate::git_repo::SeededRepo::new(&repo)
        .readme("# pilot switch\n")
        .build();
    run_success(
        &repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "pilot-switch-host",
            "--task-prefix",
            "PS",
        ],
        None,
    );
    run_success(
        &repo,
        &home,
        &["workspace", "init", "--name", "pilot-switch"],
        None,
    );
    let other = "other-routine";
    fs::write(
        repo.join(format!(".orbit/routines/{other}.yaml")),
        format!(
            "schemaVersion: 1\nname: {other}\nenabled: false\ntrigger:\n  \
             cron: \"17 5 * * 1\"\n  missed_run: skip\ntarget: job:store_gc_pipeline\n"
        ),
    )
    .expect("write another routine");
    let toggle = |verb: &str, name: &str| -> String {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        let stdout = command
            .current_dir(&repo)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("ORBIT_OPERATOR", "1")
            .args(["routine", verb, name])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8_lossy(&stdout).into_owned()
    };
    let pilot = "task-pilot-pilot-switch";
    let off = "Task pilot is off";
    let on = "Task pilot is on";

    for verb in ["enable", "disable"] {
        let text = toggle(verb, other);
        assert!(!text.contains(off) && !text.contains(on), "{text}");
    }
    let disabled = toggle("disable", pilot);
    assert!(disabled.contains(off), "{disabled}");
    assert!(disabled.contains("without file locks"), "{disabled}");
    // Already off: nothing changed, so nothing to announce.
    let again = toggle("disable", pilot);
    assert!(!again.contains(off) && !again.contains(on), "{again}");
    let enabled = toggle("enable", pilot);
    assert!(enabled.contains(on), "{enabled}");
    assert!(
        enabled.contains("footprint and complexity rules"),
        "{enabled}"
    );
    let again = toggle("enable", pilot);
    assert!(!again.contains(off) && !again.contains(on), "{again}");
}

fn workspace_id(repo: &Path) -> String {
    let config: serde_yaml::Value = serde_yaml::from_slice(
        &fs::read(repo.join(".orbit/config.yaml")).expect("read workspace config"),
    )
    .expect("parse workspace config");
    config["workspace_id"]
        .as_str()
        .expect("workspace_id")
        .to_owned()
}

fn run_success(cwd: &Path, home: &Path, args: &[&str], orbit_root: Option<&Path>) {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home);
    if let Some(root) = orbit_root {
        command.env("ORBIT_ROOT", root);
    }
    if let Some(root) = managed_registry_root(args, orbit_root) {
        command
            .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
            .env("ORBIT_RUN_ID", "routine-root-test")
            .env("ORBIT_REGISTRY_ROOT", root);
    }
    command.args(args).assert().success();
}

fn run_json(cwd: &Path, home: &Path, args: &[&str], orbit_root: Option<&Path>) -> Value {
    run_json_with_env(cwd, home, args, orbit_root, &[])
}

fn run_json_with_env(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    orbit_root: Option<&Path>,
    envs: &[(&str, &str)],
) -> Value {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .envs(envs.iter().copied());
    if let Some(root) = orbit_root {
        command.env("ORBIT_ROOT", root);
    }
    if let Some(root) = managed_registry_root(args, orbit_root) {
        command
            .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
            .env("ORBIT_RUN_ID", "routine-root-test")
            .env("ORBIT_REGISTRY_ROOT", root);
    }
    let output = command
        .args(args)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&output).unwrap_or_else(|error| {
        panic!(
            "parse JSON from `orbit {}`: {error}\nstdout:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&output)
        )
    })
}

fn run_text(cwd: &Path, home: &Path, args: &[&str], orbit_root: Option<&Path>) -> String {
    run_text_with_env(cwd, home, args, orbit_root, &[])
}

fn run_text_with_env(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    orbit_root: Option<&Path>,
    envs: &[(&str, &str)],
) -> String {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .envs(envs.iter().copied());
    if let Some(root) = orbit_root {
        command.env("ORBIT_ROOT", root);
    }
    if let Some(root) = managed_registry_root(args, orbit_root) {
        command
            .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
            .env("ORBIT_RUN_ID", "routine-root-test")
            .env("ORBIT_REGISTRY_ROOT", root);
    }
    let output = command.args(args).assert().success().get_output().clone();
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The structured `next_due` of the named routine in a `routine list` document.
fn listed_next_due(list: &Value, name: &str) -> String {
    list["routines"]
        .as_array()
        .and_then(|routines| routines.iter().find(|routine| routine["name"] == name))
        .and_then(|routine| routine["next_due"].as_str())
        .unwrap_or_else(|| panic!("a next_due for {name} in the list JSON: {list}"))
        .to_string()
}

/// Runs `run` between two UTC clock reads, so its output's clock is bracketed.
fn timed<T>(run: impl FnOnce() -> T) -> (T, ClockWindow) {
    let start = Utc::now();
    let value = run();
    (value, (start, Utc::now()))
}

/// The short UTC forms `instant` can print when the CLI reads its clock inside
/// `clock`. The form depends only on the UTC date of that read, and a run lasts
/// far less than a day, so the two ends bound every form it can print.
fn short_utc_forms(instant: &str, clock: ClockWindow) -> Vec<String> {
    [clock.0, clock.1]
        .into_iter()
        .map(|now| crate::short_time::short_utc_str_at(instant, now))
        .collect()
}

fn short_utc_due_forms(dues: [&str; 2], clock: ClockWindow) -> Vec<String> {
    dues.into_iter()
        .flat_map(|due| short_utc_forms(due, clock))
        .collect()
}

/// `human` must be the short UTC form of one of the two structured due values
/// (`before`, `after`) that its own command reported around the human run.
/// A wall-clock render in another zone has the same shape but matches neither.
fn assert_short_utc_due(human: &str, before: &str, after: &str, clock: ClockWindow, surface: &str) {
    let expected = short_utc_due_forms([before, after], clock);
    assert!(
        expected.iter().any(|short| short == human),
        "{surface} must be the short UTC of the due instant its command reported just before \
         or just after the human run ({expected:?}), not {human:?}"
    );
}

fn instant(raw: &str) -> DateTime<Utc> {
    crate::short_time::parse_rfc3339(raw).expect("fixed RFC 3339 instant")
}

/// The short UTC form stays valid on both sides of a UTC midnight and of a UTC
/// new year. The instants are fixed, so this never waits on the wall clock.
#[test]
fn short_utc_due_forms_cover_a_utc_midnight_and_a_new_year() {
    let due = "2026-11-30T00:35:00+00:00";
    let midnight = (
        instant("2026-11-29T23:59:59+00:00"),
        instant("2026-11-30T00:00:01+00:00"),
    );
    let forms = short_utc_forms(due, midnight);
    assert_eq!(forms, ["11-30 00:35", "00:35"]);
    assert_short_utc_due("11-30 00:35", due, due, midnight, "before UTC midnight");
    assert_short_utc_due("00:35", due, due, midnight, "after UTC midnight");
    // The same instant on the +05:30 wall clock is 06:05: never a UTC form.
    assert!(
        !forms.iter().any(|short| short == "06:05"),
        "a wall-clock render in another zone must match neither form"
    );

    let due = "2027-01-01T00:35:00+00:00";
    let new_year = (
        instant("2026-12-31T23:59:59+00:00"),
        instant("2027-01-01T00:00:01+00:00"),
    );
    assert_eq!(
        short_utc_forms(due, new_year),
        ["2027-01-01 00:35", "00:35"]
    );
    assert_short_utc_due(
        "2027-01-01 00:35",
        due,
        due,
        new_year,
        "before the UTC new year",
    );
    assert_short_utc_due("00:35", due, due, new_year, "after the UTC new year");
}

fn managed_registry_root(args: &[&str], orbit_root: Option<&Path>) -> Option<PathBuf> {
    args.windows(2)
        .find_map(|pair| (pair[0] == "--root").then(|| PathBuf::from(pair[1])))
        .or_else(|| orbit_root.map(Path::to_path_buf))
}

fn assert_home_empty(home: &Path) {
    let entries = crate::isolated_home::isolated_home_entries(home);
    assert!(
        entries.is_empty(),
        "routine command touched isolated HOME at {}; found:\n{}",
        home.display(),
        entries.join("\n")
    );
}

/// A routine and an auto-task seeded by a plugin this host never enabled are
/// hidden from both listings (JSON and text), listed marked inactive on
/// request, and still resolve through `show` with the reason.
fn plugin_seeded_definitions_whose_plugin_is_off_are_hidden_but_still_shown_by_name() {
    let fixture = Fixture::initialized();
    let root_arg = fixture.root.to_string_lossy().into_owned();
    let orbit = |args: &[&str]| {
        let mut full = vec!["--root", root_arg.as_str()];
        full.extend_from_slice(args);
        full.into_iter().map(str::to_string).collect::<Vec<_>>()
    };
    let json = |args: &[&str]| {
        let args = orbit(args);
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        run_json(&fixture.repo, &fixture.home, &args, None)
    };
    let text = |args: &[&str]| {
        let args = orbit(args);
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        run_text(&fixture.repo, &fixture.home, &args, None)
    };

    let seeded_routine = json(&["routine", "show", &fixture.routine_name, "--format", "json"]);
    let routines_dir = PathBuf::from(seeded_routine["path"].as_str().expect("routine path"))
        .parent()
        .expect("routines dir")
        .to_path_buf();
    fs::write(
        routines_dir.join("ghost-refresh.yaml"),
        "# provenance: plugin:ghost@1.0.0\nschemaVersion: 1\nname: ghost-refresh\n\
         trigger: { cron: \"* * * * *\" }\ntarget: job:ghost_refresh_pipeline\n",
    )
    .expect("write seeded routine");
    // Copy a shipped auto-task under the plugin's name and provenance.
    let defaults = json(&["auto-task", "list", "--format", "json"]);
    let template = defaults
        .as_array()
        .and_then(|items| items.first())
        .and_then(|item| item["name"].as_str())
        .unwrap_or_else(|| panic!("a default auto-task: {defaults}"))
        .to_string();
    let shown = json(&["auto-task", "show", &template, "--format", "json"]);
    let source = PathBuf::from(
        shown["definition_source"]["path"]
            .as_str()
            .expect("definition path"),
    );
    let body = fs::read_to_string(&source).expect("read default auto-task");
    fs::write(
        source.with_file_name("ghost-reindex.yaml"),
        format!(
            "# provenance: plugin:ghost@1.0.0\n{}",
            body.replace(&format!("name: {template}"), "name: ghost-reindex")
        ),
    )
    .expect("write seeded auto-task");

    let names = |value: &Value, key: Option<&str>| -> Vec<String> {
        key.map_or(value, |key| &value[key])
            .as_array()
            .expect("array")
            .iter()
            .filter_map(|item| item["name"].as_str().map(str::to_string))
            .collect()
    };

    // Default listings hide both, in JSON and in text.
    let auto_tasks = json(&["auto-task", "list", "--format", "json"]);
    assert!(!names(&auto_tasks, None).contains(&"ghost-reindex".to_string()));
    assert!(names(&auto_tasks, None).contains(&template));
    assert!(!text(&["auto-task", "list"]).contains("ghost-reindex"));
    let routines = json(&["routine", "list", "--format", "json"]);
    assert!(!names(&routines, Some("retired")).contains(&"ghost-refresh".to_string()));
    assert!(!names(&routines, Some("routines")).contains(&"ghost-refresh".to_string()));
    assert!(!text(&["routine", "list"]).contains("ghost-refresh"));

    // The opt-in lists them, marked inactive with the reason.
    let all = json(&[
        "auto-task",
        "list",
        "--include-inactive-plugins",
        "--format",
        "json",
    ]);
    let ghost = all
        .as_array()
        .expect("array")
        .iter()
        .find(|item| item["name"] == "ghost-reindex")
        .unwrap_or_else(|| panic!("listed on request: {all}"));
    assert_eq!(ghost["plugin_inactive"], true);
    assert!(
        ghost["skipped_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("orbit plugin enable ghost")),
        "{ghost}"
    );
    let listed = text(&["auto-task", "list", "--all"]);
    assert!(
        listed.contains("ghost-reindex") && listed.contains("inactive"),
        "{listed}"
    );
    let all_routines = json(&["routine", "list", "--all", "--format", "json"]);
    let parked = all_routines["retired"]
        .as_array()
        .expect("retired")
        .iter()
        .find(|item| item["name"] == "ghost-refresh")
        .unwrap_or_else(|| panic!("listed on request: {all_routines}"));
    assert_eq!(parked["plugin_inactive"], true);
    assert!(
        parked["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("plugin:ghost@1.0.0")),
        "{parked}"
    );

    // `show` resolves each by name and says why it is inactive.
    let auto_task = json(&["auto-task", "show", "ghost-reindex", "--format", "json"]);
    assert_eq!(auto_task["plugin_inactive"], true);
    assert!(auto_task["skipped_reason"].is_string(), "{auto_task}");
    assert!(
        text(&["auto-task", "show", "ghost-reindex"]).contains("inactive: seeded by plugin:ghost")
    );
    let routine = json(&["routine", "show", "ghost-refresh", "--format", "json"]);
    assert_eq!(routine["plugin_inactive"], true);
    assert_eq!(routine["effective"], false);
    assert!(
        text(&["routine", "show", "ghost-refresh"]).contains("Inactive: seeded by plugin:ghost")
    );
    assert_home_empty(&fixture.home);
}

/// STD-01 R31: a read-only routine command must not create the scheduler
/// database on a host whose store is absent. It fails with the setup remedy
/// and leaves the root tree unchanged, including when the root is unwritable.
#[test]
fn routine_status_reads_fail_without_creating_missing_scheduler_database() {
    if crate::isolated_test::run_in_child(
        "routine_root::routine_status_reads_fail_without_creating_missing_scheduler_database",
    ) {
        return;
    }
    let fixture = Fixture::initialized();
    let root = fixture.root.to_str().expect("root path");
    let database = fixture.root.join("orbit.db");
    assert!(
        database.exists(),
        "init must create the scheduler database this regression removes"
    );
    fs::remove_file(&database).expect("remove scheduler database to model a missing store");
    let before = tree_entries(&fixture.root);

    for args in [
        vec!["--root", root, "routine", "list", "--format", "json"],
        vec![
            "--root",
            root,
            "routine",
            "show",
            fixture.routine_name.as_str(),
        ],
    ] {
        let stderr = run_failure(&fixture.repo, &fixture.home, &args, None);
        assert!(
            stderr.contains("orbit init"),
            "`orbit {}` must name the setup remedy for a missing store: {stderr}",
            args.join(" ")
        );
        assert!(
            !database.exists(),
            "`orbit {}` created the scheduler database during observation",
            args.join(" ")
        );
        assert_eq!(
            tree_entries(&fixture.root),
            before,
            "`orbit {}` changed the root tree",
            args.join(" ")
        );
        assert_home_empty(&fixture.home);
    }

    #[cfg(unix)]
    assert_unwritable_root_read_fails_without_writes(&fixture, &database, &before);
}

/// Unwritable storage must fail the same way: the read reports the setup
/// requirement instead of attempting a write.
#[cfg(unix)]
fn assert_unwritable_root_read_fails_without_writes(
    fixture: &Fixture,
    database: &Path,
    before: &[String],
) {
    use std::os::unix::fs::PermissionsExt;

    let root = fixture.root.to_str().expect("root path");
    let mut permissions = fs::metadata(&fixture.root)
        .expect("root metadata")
        .permissions();
    let writable = permissions.clone();
    permissions.set_mode(0o555);
    fs::set_permissions(&fixture.root, permissions).expect("make root unwritable");
    let stderr = run_failure(
        &fixture.repo,
        &fixture.home,
        &["--root", root, "routine", "list", "--format", "json"],
        None,
    );
    fs::set_permissions(&fixture.root, writable).expect("restore root permissions");
    assert!(
        stderr.contains("orbit init"),
        "unwritable missing-store list must name the setup remedy: {stderr}"
    );
    assert!(
        !database.exists(),
        "unwritable list created the scheduler database"
    );
    assert_eq!(tree_entries(&fixture.root), before);
}

/// The durable entries under `root`. `.generation-participants/` is excluded:
/// every CLI process records a process-admission entry there, and one that
/// exits through an error path leaves it behind. It holds no routine state.
fn tree_entries(root: &Path) -> Vec<String> {
    let mut entries = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("read directory") {
            let entry = entry.expect("directory entry");
            let path = entry.path();
            if path
                .file_name()
                .is_some_and(|name| name == ".generation-participants")
            {
                continue;
            }
            let is_dir = entry.file_type().expect("entry type").is_dir();
            let relative = path.strip_prefix(root).expect("relative path");
            entries.push(format!("{} dir={is_dir}", relative.display()));
            if is_dir {
                pending.push(path);
            }
        }
    }
    entries.sort();
    entries
}

fn run_failure(cwd: &Path, home: &Path, args: &[&str], orbit_root: Option<&Path>) -> String {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home);
    if let Some(root) = orbit_root {
        command.env("ORBIT_ROOT", root);
    }
    let output = command.args(args).assert().failure().get_output().clone();
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Runs `orbit` without the managed-run registry root that the other helpers
/// add for any `--root` argument, so the arguments and `envs` alone decide
/// which store the command selects.
fn run_unmanaged(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
) -> std::process::Output {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .envs(envs.iter().copied());
    command.args(args).assert().get_output().clone()
}

fn assert_success(output: &std::process::Output, what: &str) {
    assert!(
        output.status.success(),
        "{what} failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The `routine` audit rows in the store under `global_root`, as
/// `(subcommand, status)` in write order. An absent store has none.
fn routine_audit_rows(global_root: &Path) -> Vec<(String, String)> {
    let database = orbit_config::resolved_audit_db_path(
        &orbit_common::Env::capture(),
        &orbit_config::ConfigRoots::global_only(global_root),
    )
    .expect("audit database path");
    if !database.exists() {
        return Vec::new();
    }
    let connection = rusqlite::Connection::open(&database).expect("open audit database");
    let mut statement = connection
        .prepare(
            "SELECT COALESCE(subcommand, ''), status FROM audit_events
             WHERE command = 'routine' ORDER BY id",
        )
        .expect("prepare routine audit query");
    statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .expect("query routine audit rows")
        .map(|row| row.expect("routine audit row"))
        .collect()
}

#[test]
fn routine_show_includes_automation_admitted_runs_and_cron_retries() {
    if crate::isolated_test::run_in_child(
        "routine_root::routine_show_includes_automation_admitted_runs_and_cron_retries",
    ) {
        return;
    }
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(&home).expect("create home");
    fs::create_dir_all(&repo).expect("create repo");
    crate::git_repo::SeededRepo::new(&repo)
        .readme("# routine show test\n")
        .build();
    run_success(
        &repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "routine-show-host",
            "--task-prefix",
            "RS",
        ],
        None,
    );
    run_success(
        &repo,
        &home,
        &["workspace", "init", "--name", "routine-show"],
        None,
    );
    let list = run_json(&repo, &home, &["routine", "list", "--format", "json"], None);
    let cron_routine = list["routines"]
        .as_array()
        .and_then(|routines| {
            routines
                .iter()
                .find(|routine| routine["next_due"].is_string())
        })
        .and_then(|routine| routine["name"].as_str())
        .unwrap_or_else(|| panic!("seeded cron routine in list: {list}"))
        .to_string();

    let workspace = workspace_id(&repo);
    let global_root = home.join(".orbit");
    let runtime =
        orbit_core::composition::from_roots(&global_root, &repo.join(".orbit")).expect("runtime");
    let database = rusqlite::Connection::open(global_root.join("orbit.db")).expect("host db");

    let seed_run = |run_id: &str, job_id: &str, state: &str, created_at: &str, trigger| {
        database
            .execute(
                "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, scheduled_at, started_at, finished_at, created_at) \
                 VALUES (?1, ?2, ?3, 1, ?4, ?5, ?5, ?5, ?5)",
                rusqlite::params![run_id, &workspace, job_id, state, created_at],
            )
            .expect("insert automation job run");
        let mut pipeline = PipelineState::new(run_id.to_string(), job_id.to_string(), json!({}));
        pipeline.trigger = Some(trigger);
        orbit_core::app::run::write_run_state(runtime.stored(), run_id, &pipeline)
            .expect("write automation run trigger");
    };

    // 1. State-triggered routine with automation-admitted runs and no cron fires.
    let state_routine = "task-pilot-routine-show";
    seed_run(
        "jrun-state-older",
        "task_pilot_pipeline",
        "failed",
        "2026-12-03T10:00:00+00:00",
        JobRunTrigger::state_routine(state_routine, "state-consumer"),
    );
    seed_run(
        "jrun-state-newer",
        "task_pilot_pipeline",
        "success",
        "2026-12-04T04:35:10.835243948+00:00",
        JobRunTrigger::state_routine(state_routine, "state-consumer"),
    );
    let state_list = run_json(&repo, &home, &["routine", "list", "--format", "json"], None);
    let listed_state = state_list["routines"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == state_routine))
        .unwrap_or_else(|| panic!("state routine in list: {state_list}"));
    let state_json = run_json(
        &repo,
        &home,
        &["routine", "show", state_routine, "--format", "json"],
        None,
    );
    let state_fires = state_json["recent_fires"]
        .as_array()
        .expect("state recent_fires");
    assert_eq!(state_fires.len(), 2, "{state_json}");
    assert_eq!(state_fires[0]["run_id"], "jrun-state-newer");
    assert_eq!(
        state_fires[0]["slot"],
        "2026-12-04T04:35:10.835243948+00:00"
    );
    assert_eq!(state_fires[0]["state"], "succeeded");
    assert_eq!(state_fires[1]["run_id"], "jrun-state-older");
    assert_eq!(state_fires[1]["state"], "failed");
    assert_eq!(
        state_fires[0]["run_id"], listed_state["last_fire"]["run_id"],
        "show matches list last_fire"
    );
    let (state_text, state_clock) =
        timed(|| run_text(&repo, &home, &["routine", "show", state_routine], None));
    assert!(!state_text.contains("Recent fires: none"), "{state_text}");
    let newer_pos = state_text
        .find("run jrun-state-newer")
        .unwrap_or_else(|| panic!("newer state run in text:\n{state_text}"));
    let older_pos = state_text
        .find("run jrun-state-older")
        .unwrap_or_else(|| panic!("older state run in text:\n{state_text}"));
    assert!(
        newer_pos < older_pos,
        "text lists newest automation fire first:\n{state_text}"
    );
    assert!(
        short_utc_forms("2026-12-04T04:35:10.835243948+00:00", state_clock)
            .iter()
            .any(|short| state_text.contains(&format!(
                "  [succeeded] slot {short} attempt 1 run jrun-state-newer"
            ))),
        "automation fire formats in short UTC:\n{state_text}"
    );

    // 2. Delivery-triggered routine with older cron-era retry attempts plus newer automation runs.
    let routines_dir = repo.join(".orbit/routines");
    let delivery_routine = "delivery-show";
    fs::write(
        routines_dir.join("delivery-show.yaml"),
        "schemaVersion: 1\nname: delivery-show\nenabled: true\ntarget: job:store_gc_pipeline\n\
         trigger:\n  deliveries_landed: {branch: main, threshold: 1, max_wait_minutes: 10, \
         coverage: landed_code_review_v1, max_items: 20, retries: 0}\n",
    )
    .expect("write delivery routine");
    for (attempt, state, run_id) in [
        (1, "failed", "jrun-delivery-cron-1"),
        (2, "succeeded", "jrun-delivery-cron-2"),
    ] {
        database
            .execute(
                "INSERT INTO routine_fires (routine_name, slot, attempt, state, run_id, source_workspace, created_at, updated_at) \
                 VALUES (?1, '2026-09-20T23:00:00+00:00', ?2, ?3, ?4, 'routine-show', \
                         '2026-09-20T23:00:01+00:00', '2026-09-20T23:01:00+00:00')",
                rusqlite::params![delivery_routine, attempt, state, run_id],
            )
            .expect("insert cron-era fire");
    }
    seed_run(
        "jrun-delivery-auto-1",
        "store_gc_pipeline",
        "failed",
        "2026-12-04T01:00:00+00:00",
        JobRunTrigger::state_routine(delivery_routine, "delivery-consumer"),
    );
    seed_run(
        "jrun-delivery-auto-2",
        "store_gc_pipeline",
        "success",
        "2026-12-04T02:00:00+00:00",
        JobRunTrigger::state_routine(delivery_routine, "delivery-consumer"),
    );
    let delivery_json = run_json(
        &repo,
        &home,
        &["routine", "show", delivery_routine, "--format", "json"],
        None,
    );
    let delivery_fires = delivery_json["recent_fires"]
        .as_array()
        .expect("delivery recent_fires");
    let delivery_ids: Vec<_> = delivery_fires
        .iter()
        .map(|fire| (fire["run_id"].as_str(), fire["attempt"].as_u64()))
        .collect();
    assert_eq!(
        delivery_ids,
        [
            (Some("jrun-delivery-auto-2"), Some(1)),
            (Some("jrun-delivery-auto-1"), Some(1)),
            (Some("jrun-delivery-cron-2"), Some(2)),
            (Some("jrun-delivery-cron-1"), Some(1)),
        ],
        "newer automation runs precede older cron attempts with retries preserved: {delivery_json}"
    );
    let delivery_text = run_text(&repo, &home, &["routine", "show", delivery_routine], None);
    let auto_pos = delivery_text.find("run jrun-delivery-auto-2").unwrap();
    let cron_retry_pos = delivery_text.find("run jrun-delivery-cron-2").unwrap();
    let cron_first_pos = delivery_text.find("run jrun-delivery-cron-1").unwrap();
    assert!(auto_pos < cron_retry_pos && cron_retry_pos < cron_first_pos);

    // When 10+ newer automation runs exist, stale cron-era fires drop out of the 10-entry window.
    for index in 3..=10 {
        seed_run(
            &format!("jrun-delivery-auto-{index}"),
            "store_gc_pipeline",
            "success",
            &format!("2026-12-04T{index:02}:00:00+00:00"),
            JobRunTrigger::state_routine(delivery_routine, "delivery-consumer"),
        );
    }
    let saturated_json = run_json(
        &repo,
        &home,
        &["routine", "show", delivery_routine, "--format", "json"],
        None,
    );
    let saturated_fires = saturated_json["recent_fires"]
        .as_array()
        .expect("saturated recent_fires");
    assert_eq!(saturated_fires.len(), 10, "{saturated_json}");
    assert_eq!(saturated_fires[0]["run_id"], "jrun-delivery-auto-10");
    assert_eq!(saturated_fires[9]["run_id"], "jrun-delivery-auto-1");

    // 3. Condition-triggered routine with an admitted run.
    let cond_routine = "cond-show";
    fs::write(
        routines_dir.join("cond-show.yaml"),
        "schemaVersion: 1\nname: cond-show\nenabled: true\ntarget: job:store_gc_pipeline\n\
         trigger:\n  condition:\n    scope: task\n    when: \"task.status == 'done'\"\n",
    )
    .expect("write condition routine");
    seed_run(
        "jrun-cond-1",
        "store_gc_pipeline",
        "success",
        "2026-12-04T06:00:00+00:00",
        JobRunTrigger::condition_routine(cond_routine, "cond-consumer", "fire-1"),
    );
    let cond_json = run_json(
        &repo,
        &home,
        &["routine", "show", cond_routine, "--format", "json"],
        None,
    );
    assert_eq!(
        cond_json["recent_fires"][0]["run_id"], "jrun-cond-1",
        "{cond_json}"
    );
    let cond_text = run_text(&repo, &home, &["routine", "show", cond_routine], None);
    assert!(cond_text.contains("run jrun-cond-1"), "{cond_text}");

    // 4. Cron-only routine preserves retry attempts and non-time slots.
    for (slot, attempt, state, run_id, created_at) in [
        (
            "2026-11-10T08:00:00+00:00",
            1,
            "failed",
            "jrun-cron-retry-1",
            "2026-11-10T08:00:01+00:00",
        ),
        (
            "2026-11-10T08:00:00+00:00",
            2,
            "succeeded",
            "jrun-cron-retry-2",
            "2026-11-10T08:05:01+00:00",
        ),
        (
            "manual-token",
            1,
            "succeeded",
            "jrun-cron-manual",
            "2026-11-09T08:00:00+00:00",
        ),
    ] {
        database
            .execute(
                "INSERT INTO routine_fires (routine_name, slot, attempt, state, run_id, source_workspace, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 'routine-show', ?6, ?6)",
                rusqlite::params![&cron_routine, slot, attempt, state, run_id, created_at],
            )
            .expect("insert cron retry fire");
    }
    let cron_json = run_json(
        &repo,
        &home,
        &["routine", "show", &cron_routine, "--format", "json"],
        None,
    );
    let cron_fires = cron_json["recent_fires"]
        .as_array()
        .expect("cron recent_fires");
    let cron_ids: Vec<_> = cron_fires
        .iter()
        .map(|fire| {
            (
                fire["slot"].as_str(),
                fire["attempt"].as_u64(),
                fire["run_id"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        cron_ids,
        [
            (
                Some("2026-11-10T08:00:00+00:00"),
                Some(2),
                Some("jrun-cron-retry-2")
            ),
            (
                Some("2026-11-10T08:00:00+00:00"),
                Some(1),
                Some("jrun-cron-retry-1")
            ),
            (Some("manual-token"), Some(1), Some("jrun-cron-manual")),
        ],
        "{cron_json}"
    );
    let (cron_text, cron_clock) =
        timed(|| run_text(&repo, &home, &["routine", "show", &cron_routine], None));
    assert!(
        short_utc_forms("2026-11-10T08:00:00+00:00", cron_clock)
            .iter()
            .any(|short| {
                cron_text.contains(&format!(
                    "[succeeded] slot {short} attempt 2 run jrun-cron-retry-2"
                )) && cron_text.contains(&format!(
                    "[failed] slot {short} attempt 1 run jrun-cron-retry-1"
                ))
            }),
        "cron retries format in short UTC:\n{cron_text}"
    );
    assert!(
        cron_text.contains("[succeeded] slot manual-token attempt 1 run jrun-cron-manual"),
        "non-time slot preserved in text:\n{cron_text}"
    );
}

#[test]
fn routine_command_contracts_0() {
    for (name, check) in [
        (
            "routine_list_preserves_unchanged_registry_modification_time",
            routine_list_preserves_unchanged_registry_modification_time as fn(),
        ),
        (
            "routine_list_prints_next_due_and_last_fire_in_one_zone",
            routine_list_prints_next_due_and_last_fire_in_one_zone as fn(),
        ),
        (
            "routine_list_honors_explicit_root_over_uninitialized_home_and_environment",
            routine_list_honors_explicit_root_over_uninitialized_home_and_environment as fn(),
        ),
        (
            "routine_list_workspace_selector_scopes_results_and_reports_empty_workspaces",
            routine_list_workspace_selector_scopes_results_and_reports_empty_workspaces as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}

#[test]
fn routine_command_contracts_1() {
    for (name, check) in [
        (
            "routine_commands_honor_orbit_root_and_mutate_only_the_selected_root",
            routine_commands_honor_orbit_root_and_mutate_only_the_selected_root as fn(),
        ),
        (
            "routine_pause_rejects_unknown_names_and_reports_json_for_known_ones",
            routine_pause_rejects_unknown_names_and_reports_json_for_known_ones as fn(),
        ),
        (
            "routine_pause_and_resume_warn_when_their_audit_row_cannot_be_written",
            routine_pause_and_resume_warn_when_their_audit_row_cannot_be_written as fn(),
        ),
        (
            "plugin_seeded_definitions_whose_plugin_is_off_are_hidden_but_still_shown_by_name",
            plugin_seeded_definitions_whose_plugin_is_off_are_hidden_but_still_shown_by_name
                as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}
