//! `orbit --help` must not walk the JSONL log directory or open the active file.
#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use std::fs;
use tempfile::tempdir;

fn orbit_at_home(work: &std::path::Path, home: &std::path::Path) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(work)
        .env("HOME", home)
        .env("USERPROFILE", home);
    command
}

#[test]
fn orbit_help_does_not_create_or_open_the_jsonl_log() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    fs::create_dir_all(&work).expect("fixture work");

    let logs_dir = home.join(".orbit/state/logs");
    fs::create_dir_all(home.join(".orbit")).expect("orbit dir");
    fs::write(
        home.join(".orbit/config.toml"),
        "[retention]\naudit_days = 60\n",
    )
    .expect("seed config.toml so a regression that still parses it has a file to open");

    orbit_at_home(&work, &home).arg("--help").assert().success();

    assert!(
        !logs_dir.exists(),
        "orbit --help must not create the JSONL log directory"
    );
    assert!(
        !logs_dir.join("orbit.jsonl").exists(),
        "orbit --help must not open the JSONL log file"
    );
}

/// Beside a run's broker the run's host owns the log feed, and the process's
/// sandbox grants it no log directory: the same command that opens the feed
/// as an ordinary caller must not create or open it there.
#[test]
fn a_command_beside_a_run_broker_does_not_create_or_open_the_jsonl_log() {
    for beside_broker in [false, true] {
        let temp = tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let work = temp.path().join("work");
        fs::create_dir_all(home.join(".orbit")).expect("orbit dir");
        fs::create_dir_all(&work).expect("fixture work");
        let logs_dir = home.join(".orbit/state/logs");

        let mut command = orbit_at_home(&work, &home);
        // Debug events at startup, so an ordinary caller is sure to write.
        command.env("RUST_LOG", "debug");
        if beside_broker {
            command.env("ORBIT_PLUGIN_BROKER", temp.path().join("broker.sock"));
        }
        // Whether the read succeeds in an empty home is not the subject.
        let _ = command
            .args(["config", "path"])
            .output()
            .expect("run orbit");

        assert_eq!(
            logs_dir.join("orbit.jsonl").exists(),
            !beside_broker,
            "beside_broker={beside_broker}: only an ordinary caller opens the JSONL log"
        );
        assert_eq!(
            logs_dir.exists(),
            !beside_broker,
            "beside_broker={beside_broker}: only an ordinary caller creates the log directory"
        );
    }
}
