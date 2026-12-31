//! `orbit doctor` with an unwritable GitHub quota record says so once, in
//! plain words: no raw log line repeats per GitHub read on stderr, the JSON
//! payload and exit code are unchanged, and the JSONL feed still carries
//! exactly one warning per process [ORB-44561].

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

use crate::isolated_cli_fixture::Fixture;

/// Tracing events on stderr render as `<timestamp>  <LEVEL> <target>: <message>`.
fn is_raw_log_line(line: &str) -> bool {
    matches!(
        line.split_whitespace().nth(1),
        Some("TRACE" | "DEBUG" | "INFO" | "WARN" | "ERROR")
    )
}

fn find_named(base: &Path, name: &str) -> Option<PathBuf> {
    let mut stack = vec![base.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.file_name().is_some_and(|found| found == name) {
                return Some(path);
            }
            if path.is_dir() {
                stack.push(path);
            }
        }
    }
    None
}

fn find_quota_dir(base: &Path) -> Option<PathBuf> {
    find_named(base, "github-quota")
}

fn quota_record_events(fixture: &Fixture) -> usize {
    // The feed opens lazily on its first event, so a quiet warm-up leaves
    // no file yet.
    let Some(log_path) = find_named(&fixture.home, "orbit.jsonl")
        .or_else(|| find_named(&fixture.root, "orbit.jsonl"))
    else {
        return 0;
    };
    let log = fs::read_to_string(&log_path).expect("read operational feed");
    log.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| {
            event["target"] == "orbit_tools::github_quota::record" && event["level"] == "WARN"
        })
        .count()
}

#[cfg(unix)]
#[test]
fn doctor_states_unwritable_quota_record_once_in_plain_words() {
    use std::os::unix::fs::PermissionsExt;

    struct RestorePermissions<'a>(&'a Path);
    impl Drop for RestorePermissions<'_> {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    let fixture = Fixture::new();
    // The github-auth row probes GitHub only for a github.com origin.
    let remote = std::process::Command::new("git")
        .args(["remote", "add", "origin", "git@github.com:acme/orbit.git"])
        .current_dir(&fixture.repo)
        .status()
        .expect("git remote add");
    assert!(remote.success());
    let doctor = |args: &[&str]| {
        let mut command = fixture.command(args);
        command
            .env("ORBIT_OPERATOR", "1")
            .env_remove("RUST_LOG")
            .env_remove("ORBIT_FORMAT")
            .env_remove("ORBIT_LOG_PATH");
        command.assert().get_output().clone()
    };

    // A warm-up run creates the quota record (and directory) the same way a
    // first GitHub read in a fresh install would.
    let warm = doctor(&["doctor"]);
    let quota_dir = find_quota_dir(&fixture.root)
        .or_else(|| find_quota_dir(&fixture.home))
        .expect("doctor created a github-quota directory");
    assert!(
        fs::read_dir(&quota_dir).unwrap().next().is_some(),
        "quota directory holds a record after the warm-up"
    );

    let _restore = RestorePermissions(&quota_dir);
    fs::set_permissions(&quota_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    assert!(
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(quota_dir.join("probe.lock"))
            .is_err(),
        "requires an unwritable quota directory"
    );

    let before = quota_record_events(&fixture);
    let human = doctor(&["doctor"]);
    let human_stderr = String::from_utf8_lossy(&human.stderr).into_owned();
    let mentions: Vec<&str> = human_stderr
        .lines()
        .filter(|line| line.contains("GitHub quota record"))
        .collect();
    assert_eq!(
        mentions.len(),
        1,
        "doctor states the read-only quota record once: {:?}",
        String::from_utf8_lossy(&human.stderr)
    );
    assert!(
        !is_raw_log_line(mentions[0]),
        "the one statement is plain words, not a raw log record: {}",
        mentions[0]
    );
    assert_eq!(
        quota_record_events(&fixture),
        before + 1,
        "exactly one warning reaches the JSONL feed per process"
    );

    let json = doctor(&["doctor", "--json"]);
    assert_eq!(
        json.status.code(),
        human.status.code(),
        "JSON mode keeps the human mode's exit code"
    );
    let rows: Value = serde_json::from_slice(&json.stdout).expect("doctor --json rows");
    assert!(rows.is_array(), "{rows}");
    assert!(
        !String::from_utf8_lossy(&json.stderr).contains("GitHub quota record"),
        "--json states the quota record nowhere: {:?}",
        String::from_utf8_lossy(&json.stderr)
    );
    assert_eq!(
        quota_record_events(&fixture),
        before + 2,
        "the JSON process also logs the condition exactly once"
    );
    let _ = warm;
}
