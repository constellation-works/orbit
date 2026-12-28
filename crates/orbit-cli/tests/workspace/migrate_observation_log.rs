//! `orbit migrate` on an up-to-date workspace prints only its report: the
//! main-file-only observation warning stays off stderr and reaches the JSONL
//! feed.

use serde_json::Value;
use std::fs;

use crate::isolated_cli_fixture::Fixture;

/// Tracing events on stderr render as `<timestamp>  <LEVEL> <target>: <message>`.
/// The report's own notices are not log lines and are not counted here.
fn log_lines(stderr: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter(|line| {
            matches!(
                line.split_whitespace().nth(1),
                Some("TRACE" | "DEBUG" | "INFO" | "WARN" | "ERROR")
            )
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn migrate_on_up_to_date_workspace_keeps_observation_warning_off_stderr() {
    let fixture = Fixture::new();

    let human = fixture
        .command(&["migrate"])
        .env_remove("RUST_LOG")
        .env_remove("ORBIT_FORMAT")
        .env_remove("ORBIT_LOG_PATH")
        .assert()
        .success()
        .get_output()
        .clone();
    assert!(
        log_lines(&human.stderr).is_empty(),
        "default human migrate must not write a log line to stderr: {:?}",
        String::from_utf8_lossy(&human.stderr)
    );

    let json = fixture
        .command(&["migrate", "--json"])
        .env_remove("RUST_LOG")
        .env_remove("ORBIT_FORMAT")
        .env_remove("ORBIT_LOG_PATH")
        .assert()
        .success()
        .get_output()
        .clone();
    let report: Value = serde_json::from_slice(&json.stdout).expect("migrate --json report");
    assert!(report.is_object(), "{report}");
    assert!(
        log_lines(&json.stderr).is_empty(),
        "default JSON migrate must not write a log line to stderr: {:?}",
        String::from_utf8_lossy(&json.stderr)
    );

    let log = fs::read_to_string(fixture.home.join(".orbit/state/logs/orbit.jsonl"))
        .expect("read operational feed");
    let observed = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("JSONL event"))
        .filter(|event| event["target"] == "orbit.common.sqlite.observation")
        .collect::<Vec<_>>();
    assert!(
        observed.iter().any(|event| event["level"] == "WARN"),
        "the observation warning must still reach the JSONL feed: {observed:?}"
    );
}
