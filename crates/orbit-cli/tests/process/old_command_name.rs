//! Each renamed command, end to end: the old name does what the new one does
//! and warns once on stderr.
//!
//! Who may switch off or remove a shipped review under either name is covered
//! by `mcp_roundtrip::review_stop`.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Output;
use tempfile::TempDir;

/// Stands in for `launchctl` and `systemctl`; a file in the disposable `HOME`
/// says whether the clock is on.
const CLOCK_MANAGER: &str = r#"#!/bin/sh
on="$HOME/.fake-clock-on"
case "$*" in
  "list com.orbit.sweep")
    if [ -f "$on" ]; then exit 0; fi
    printf 'Could not find service "com.orbit.sweep"\n' >&2; exit 1 ;;
  *is-enabled*)
    if [ -f "$on" ]; then printf 'enabled\n'; exit 0; fi
    printf 'disabled\n' >&2; exit 1 ;;
  *"show orbit-sweep.service"*)
    printf 'ActiveState=inactive\nExecMainStartTimestampMonotonic=0\nResult=success\nTimeoutStartUSec=10min\nKillMode=mixed\n' ;;
  *"show orbit-sweep.timer"*)
    if [ -f "$on" ]; then
      printf 'LoadState=loaded\nActiveState=active\nNextElapseUSecMonotonic=999999999999999999\n'
    else
      printf 'LoadState=loaded\nActiveState=inactive\nNextElapseUSecMonotonic=\n'
    fi ;;
  unload*|*disable*) rm -f "$on" ;;
  load*|*enable*|*restart*) touch "$on" ;;
esac
exit 0
"#;

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    work: PathBuf,
    path: String,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let work = temp.path().join("work");
        let bin = temp.path().join("bin");
        for dir in [&home, &work, &bin] {
            fs::create_dir_all(dir).expect("create fixture directory");
        }
        for name in ["launchctl", "systemctl"] {
            let program = bin.join(name);
            fs::write(&program, CLOCK_MANAGER).expect("write fake clock manager");
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
                .expect("make fake clock manager executable");
        }
        crate::git_repo::init(&work);
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").expect("PATH is set")
        );
        let fixture = Self {
            _temp: temp,
            home,
            work,
            path,
        };
        fixture.ok(&[
            "init",
            "--non-interactive",
            "--machine-name",
            "old-names",
            "--task-prefix",
            "ON",
        ]);
        fixture.ok(&["workspace", "init", "--name", "old-names"]);
        crate::fixture_crew::configure_sol(&fixture.home.join(".orbit"));
        fixture
    }

    /// Run as an operator, whom no governed command here refuses.
    fn run(&self, args: &[&str]) -> Output {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("PATH", &self.path)
            .env("ORBIT_SKIP_HOST_PREREQUISITES", "1")
            .env("ORBIT_OPERATOR", "1")
            .env_remove("ORBIT_FORMAT")
            .timeout(std::time::Duration::from_secs(120))
            .args(args)
            .output()
            .expect("run orbit")
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        text(&output.stdout)
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `output` warns once, naming both commands.
fn assert_warned(output: &Output, old: &str, new: &str) {
    let stderr = text(&output.stderr);
    let warning = format!(
        "warning: `orbit {old}` is now `orbit {new}`; the old name goes away in the next release"
    );
    assert_eq!(
        stderr.lines().filter(|line| *line == warning).count(),
        1,
        "`{old}` must print `{warning}` once: {output:?}"
    );
    assert_eq!(stderr.matches(" is now `orbit ").count(), 1, "{stderr}");
}

fn words(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

#[test]
fn an_old_name_prints_and_does_what_the_new_one_does() {
    let fixture = Fixture::new();
    let log = fixture.work.join("feed.jsonl");
    fs::write(
        &log,
        "{\"timestamp\":\"2026-04-27T01:00:00.000000000Z\",\"level\":\"INFO\",\
         \"target\":\"orbit.test\",\"fields\":{\"message\":\"one event\"}}\n",
    )
    .expect("write log feed");
    let log = log.to_str().expect("UTF-8 log path");
    fixture.ok(&["clock", "install"]);

    // The old and new names, the arguments both take after them, and what puts
    // the state back between the two runs.
    for (old, new, args, undo) in [
        ("routine init", "clock install --dry-run", "", ""),
        ("routine init --install-clock", "clock install", "", ""),
        ("clock pause", "clock disable", "", "clock enable"),
        (
            "auto-task toggle qa-sweep on",
            "auto-task enable qa-sweep",
            "",
            "auto-task disable qa-sweep",
        ),
        (
            "auto-task toggle qa-sweep off",
            "auto-task disable qa-sweep",
            "",
            "auto-task enable qa-sweep",
        ),
        (
            "auto-task delete",
            "auto-task remove",
            "friction-curation",
            "auto-task restore friction-curation",
        ),
        ("agents ci-failures", "agent ci-failures", "", ""),
        ("log tail", "log", "-n 1 --path", ""),
    ] {
        let mut old_args = words(old);
        let mut new_args = words(new);
        for line in [&mut old_args, &mut new_args] {
            line.extend(words(args));
            if args.ends_with("--path") {
                line.push(log);
            }
        }
        let expected = fixture.ok(&new_args);
        if !undo.is_empty() {
            fixture.ok(&words(undo));
        }
        let output = fixture.run(&old_args);
        assert!(output.status.success(), "`{old}`: {output:?}");
        assert_eq!(text(&output.stdout), expected, "`{old}` and `{new}`");
        let (old_name, new_name) = names(old, new);
        assert_warned(&output, &old_name, &new_name);
    }
    let status: Value = serde_json::from_str(&fixture.ok(&["clock", "status", "--json"]))
        .expect("clock status is JSON");
    assert_eq!(status["enabled"], false, "`clock pause` stopped the clock");
    let sweep: Value =
        serde_json::from_str(&fixture.ok(&["auto-task", "show", "qa-sweep", "--json"]))
            .expect("auto-task show is JSON");
    assert_eq!(sweep["enabled"], false, "`toggle off` disabled it");
}

/// The command names of a case, without the arguments its columns carry.
fn names(old: &str, new: &str) -> (String, String) {
    let name = |line: &str| {
        let words = words(line)
            .into_iter()
            .filter(|word| {
                !matches!(
                    *word,
                    "--install-clock" | "ci-failures" | "qa-sweep" | "on" | "off"
                )
            })
            .collect::<Vec<_>>();
        words.join(" ")
    };
    (name(old), name(new))
}

#[test]
fn an_old_name_runs_a_job_and_writes_an_experiment() {
    let fixture = Fixture::new();
    let jobs = fixture.home.join(".orbit/resources/jobs");
    fs::create_dir_all(&jobs).expect("create jobs directory");
    fs::write(
        jobs.join("nap.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: nap\nspec:\n  state: enabled\n\
         \x20 kind: workflow\n  steps:\n    - id: nap\n      default_input:\n        seconds: 0\n\
         \x20     spec:\n        type: deterministic\n        action: sleep\n        config: {}\n",
    )
    .expect("write job");
    let ran = fixture.run(&["job", "run", "nap", "--wait", "--json"]);
    assert!(ran.status.success(), "{ran:?}");
    assert_warned(&ran, "job run", "run job");
    let ran: Value = serde_json::from_slice(&ran.stdout).expect("job run prints JSON");
    assert_eq!(ran["state"], "success", "{ran}");

    let metric = ["--primary-metric", "cost_usd"];
    let created = fixture.run(&[&["experiment", "create", "renamed"][..], &metric].concat());
    assert!(created.status.success(), "{created:?}");
    assert_warned(&created, "experiment create", "experiment add");
    assert!(fixture.ok(&["experiment", "list"]).contains("renamed"));
    let deleted = fixture.run(&["experiment", "delete", "renamed", "--reason", "Done"]);
    assert!(deleted.status.success(), "{deleted:?}");
    assert_warned(&deleted, "experiment delete", "experiment remove");
    assert!(!fixture.ok(&["experiment", "list"]).contains("renamed"));
}

#[test]
fn an_old_name_keeps_help_usage_errors_and_the_one_json_error() {
    let fixture = Fixture::new();

    let help = fixture.run(&["job", "run", "--help"]);
    assert!(help.status.success(), "{help:?}");
    assert_eq!(text(&help.stdout), fixture.ok(&["run", "job", "--help"]));
    assert_warned(&help, "job run", "run job");

    let usage = fixture.run(&["agents", "show"]);
    assert_eq!(usage.status.code(), Some(2), "{usage:?}");
    assert_warned(&usage, "agents", "agent");

    // Root options may stand inside an old name, and `--` keeps its side.
    let placed = fixture.run(&[
        "--format=plain",
        "auto-task",
        "--workspace",
        "old-names",
        "toggle",
        "--",
        "qa-sweep",
        "off",
    ]);
    assert!(placed.status.success(), "{placed:?}");
    assert_warned(&placed, "auto-task toggle", "auto-task disable");
    // The last word is the state, also for a definition named like one.
    let named_on = fixture.run(&["auto-task", "toggle", "on", "off"]);
    assert_eq!(named_on.status.code(), Some(1), "{named_on:?}");
    assert_warned(&named_on, "auto-task toggle", "auto-task disable");
    let named_new = fixture.run(&["auto-task", "disable", "on"]);
    assert!(
        text(&named_on.stderr).ends_with(&text(&named_new.stderr)),
        "{named_on:?} and {named_new:?}"
    );
    // Without a readable state no command is guessed, and an old name's words
    // in a value are no old name.
    for args in [
        &["auto-task", "toggle", "qa-sweep"][..],
        &["auto-task", "toggle", "qa-sweep", "maybe"],
        &["experiment", "--unknown", "create", "delete"],
    ] {
        let output = fixture.run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(!text(&output.stderr).contains(" is now "), "{output:?}");
    }

    // A machine-mode failure owes stderr one JSON object, so it does not warn.
    for (args, code) in [
        (&["agents", "show", "--json"][..], 2),
        (&["auto-task", "toggle", "nope", "on", "--json"], 1),
    ] {
        let output = fixture.run(args);
        assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
        let error: Value = serde_json::from_slice(&output.stderr)
            .unwrap_or_else(|error| panic!("{args:?}: {error}: {output:?}"));
        assert!(error["error"].is_string(), "{args:?}: {error}");
    }
}
