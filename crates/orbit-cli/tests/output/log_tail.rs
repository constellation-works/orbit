//! Bound JSONL records and follow the public CLI through log rotations.

use orbit_common::test_env;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::git_repo::WorkCheckout;

/// How long a follower may take to emit an appended record. The wait ends as
/// soon as the record arrives; the ceiling only bounds a missing one. A fixed
/// five seconds was exceeded by the CLI's own startup on a saturated host.
const RECORD_WAIT: Duration = Duration::from_secs(60);

// A few MiB of fixture data exercise the production bound without a stress
// workload or an operator-configurable override of the memory safeguard.
const RECORD_LIMIT: usize = 1024 * 1024;

struct Follower {
    child: Child,
    lines: Receiver<String>,
    reader: Option<JoinHandle<()>>,
    stderr: File,
}

impl Follower {
    fn start(fixture: &crate::git_repo::WorkCheckout, path: &Path, json: bool) -> Self {
        let mut command = tail_command(fixture, path);
        let stderr = tempfile::tempfile().unwrap();
        command
            .args(["-f", "-n", "1", "--level", "warn", "--target", "orbit.test"])
            .stdout(Stdio::piped())
            .stderr(stderr.try_clone().unwrap());
        if json {
            command.arg("--json");
        }
        let mut child = command.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            lines,
            reader: Some(reader),
            stderr,
        }
    }

    fn expect_record(&self, expected: &str, json: bool) {
        let line = self.lines.recv_timeout(RECORD_WAIT).unwrap_or_else(|err| {
            let mut stderr = &self.stderr;
            let mut errors = String::new();
            use std::io::{Read, Seek, SeekFrom};
            stderr.seek(SeekFrom::Start(0)).unwrap();
            stderr.read_to_string(&mut errors).unwrap();
            panic!(
                "missing {expected} after {RECORD_WAIT:?} ({}): {err}; stderr: {errors}",
                test_env::host_load()
            );
        });
        if json {
            let value: Value = serde_json::from_str(&line).expect("JSONL output");
            assert_eq!(value["fields"]["message"], expected);
        } else {
            assert!(line.contains(expected), "formatted record: {line}");
            assert!(!line.starts_with('{'), "expected the formatted view");
            assert!(!line.contains('\u{1b}'), "NO_COLOR must survive reopen");
        }
    }

    fn expect_no_record(&self) {
        assert!(
            matches!(
                self.lines.recv_timeout(Duration::from_millis(150)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ),
            "partial and filtered records must not be emitted"
        );
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn event(message: &str, level: &str, target: &str) -> String {
    json!({
        "timestamp": "2026-10-07T07:00:00Z",
        "level": level,
        "target": target,
        "fields": {"message": message},
    })
    .to_string()
}

fn append(path: &Path, bytes: &[u8]) {
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

/// `orbit log --path <path>` in an isolated home, with no streaming flags.
fn tail_command(fixture: &crate::git_repo::WorkCheckout, path: &Path) -> Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("orbit"));
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(&fixture.work)
        .env("HOME", &fixture.home)
        .env("USERPROFILE", &fixture.home)
        .env_remove("ORBIT_FORMAT")
        .env_remove("ORBIT_LOG_PATH")
        .env("NO_COLOR", "1")
        .args(["log"])
        .arg("--path")
        .arg(path);
    command
}

#[test]
fn follow_rotation_drains_archive_then_preserves_filters_and_partial_records() {
    for json in [true, false] {
        let fixture = WorkCheckout::new();
        let path = fixture.work.join("orbit.jsonl");
        fs::write(&path, format!("{}\n", event("ready", "WARN", "orbit.test"))).unwrap();
        let follower = Follower::start(&fixture, &path, json);
        follower.expect_record("ready", json);

        let old = event("archive-rest", "ERROR", "orbit.test.child");
        let split = old.len() - 4;
        append(&path, &old.as_bytes()[..split]);
        follower.expect_no_record();
        let mut archive_writer = OpenOptions::new().append(true).open(&path).unwrap();
        fs::rename(&path, fixture.work.join("archive.jsonl")).unwrap();
        // The path stays absent for multiple polls. Complete the pending
        // record through the descriptor the writer kept across the rename.
        follower.expect_no_record();
        archive_writer.write_all(&old.as_bytes()[split..]).unwrap();
        writeln!(archive_writer).unwrap();
        follower.expect_record("archive-rest", json);
        archive_writer.write_all(b"{\"torn_archive\":").unwrap();
        follower.expect_no_record();

        fs::write(
            &path,
            format!(
                "{}\n{}\n{}\n",
                event("filtered-level", "INFO", "orbit.test"),
                event("filtered-target", "ERROR", "orbit.other"),
                event("replacement-start", "WARN", "orbit.test.child"),
            ),
        )
        .unwrap();
        follower.expect_record("replacement-start", json);

        let partial = event("completed-🌍", "WARN", "orbit.test");
        let split = partial.find('🌍').unwrap() + 1;
        append(&path, &partial.as_bytes()[..split]);
        follower.expect_no_record();
        append(&path, &partial.as_bytes()[split..]);
        follower.expect_no_record();
        append(&path, b"\n");
        follower.expect_record("completed-🌍", json);
        follower.expect_no_record();
    }
}

#[test]
fn follow_truncation_resets_offset_and_discards_the_previous_partial_record() {
    // The formatted follower stays covered by
    // `follow_rotation_drains_archive_then_preserves_filters_and_partial_records`.
    let json = true;
    let fixture = WorkCheckout::new();
    let path = fixture.work.join("orbit.jsonl");
    let ready = "r".repeat(1024);
    fs::write(&path, format!("{}\n", event(&ready, "WARN", "orbit.test"))).unwrap();
    let follower = Follower::start(&fixture, &path, json);
    follower.expect_record(&ready, json);
    append(&path, b"{\"old_partial\":");
    follower.expect_no_record();

    let replacement = event("after-truncate", "ERROR", "orbit.test");
    let split = replacement.len() / 2;
    fs::write(&path, &replacement.as_bytes()[..split]).unwrap();
    follower.expect_no_record();
    append(&path, &replacement.as_bytes()[split..]);
    append(&path, b"\n");
    follower.expect_record("after-truncate", json);
    follower.expect_no_record();
}

fn one_shot_tail(fixture: &crate::git_repo::WorkCheckout, path: &Path) -> Output {
    tail_command(fixture, path)
        .arg("--json")
        .output()
        .expect("log output")
}

fn padded_event(message: &str, bytes: usize) -> String {
    let record = event(message, "WARN", "orbit.test");
    format!("{}{record}", " ".repeat(bytes - record.len()))
}

#[test]
fn history_skips_oversized_records_and_bounds_delimiter_free_zero_history() {
    let fixture = WorkCheckout::new();
    // Exercise both the single-file and merged-feed entrypoints.
    for name in ["custom.jsonl", "orbit.jsonl"] {
        let path = fixture.work.join(name);
        let content = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}",
            event("before", "WARN", "orbit.test"),
            padded_event("at-limit", RECORD_LIMIT),
            padded_event("oversized-valid", RECORD_LIMIT + 1),
            "x".repeat(RECORD_LIMIT + 1),
            event("filtered", "INFO", "orbit.test"),
            event("after", "ERROR", "orbit.test.child"),
            // An oversized valid record without a delimiter must also be
            // discarded by the one-shot reader, including with no history.
            padded_event("oversized-eof", RECORD_LIMIT + 1),
        );
        fs::write(&path, content).unwrap();
        for lines in ["50", "0"] {
            let mut command = assert_cmd::Command::from_std(tail_command(&fixture, &path));
            command.timeout(test_env::FIXTURE_STEP_DEADLINE).args([
                "--json",
                "-n",
                lines,
                "--level",
                "warn",
                "--target",
                "orbit.test",
            ]);
            let started = std::time::Instant::now();
            let output = command.output().unwrap();
            test_env::assert_step_finished("log", started.elapsed(), &output.status);
            assert!(output.status.success(), "stderr: {:?}", output.stderr);
            let records: Vec<Value> = String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let messages: Vec<&str> = records
                .iter()
                .map(|record| record["fields"]["message"].as_str().unwrap())
                .collect();
            let expected = if lines == "0" {
                vec![]
            } else {
                vec!["before", "at-limit", "after"]
            };
            assert_eq!(messages, expected);
        }
    }
}

#[test]
fn follow_discards_oversized_initial_and_growing_partials_through_the_delimiter() {
    for (name, prefix_len) in [
        ("custom.jsonl", RECORD_LIMIT / 2),
        ("orbit.jsonl", RECORD_LIMIT + 1),
    ] {
        let fixture = WorkCheckout::new();
        let path = fixture.work.join(name);
        fs::write(
            &path,
            format!(
                "{}\n{}",
                event("ready", "WARN", "orbit.test"),
                " ".repeat(prefix_len)
            ),
        )
        .unwrap();
        let follower = Follower::start(&fixture, &path, true);
        // Initial history is emitted only after reading to EOF, so readiness
        // proves this partial was read before any of the following appends.
        follower.expect_record("ready", true);
        append(&path, " ".repeat(RECORD_LIMIT + 1 - prefix_len).as_bytes());
        append(
            &path,
            format!(
                "{}\n{}\n{}\n{}\n",
                event("discard-this-suffix", "WARN", "orbit.test"),
                event("filtered-level", "INFO", "orbit.test"),
                event("filtered-target", "WARN", "orbit.other"),
                event("after-oversized", "ERROR", "orbit.test.child"),
            )
            .as_bytes(),
        );
        // If discard state were lost at EOF, the JSON suffix would be
        // emitted instead. Positive delivery also proves delimiter recovery.
        follower.expect_record("after-oversized", true);
        append(
            &path,
            format!("{}\n", padded_event("oversized-live", RECORD_LIMIT + 1)).as_bytes(),
        );
        let partial = event("completed-🌍", "WARN", "orbit.test");
        let split = partial.find('🌍').unwrap() + 1;
        append(&path, &partial.as_bytes()[..split]);
        follower.expect_no_record();
        append(&path, &partial.as_bytes()[split..]);
        append(&path, b"\n");
        follower.expect_record("completed-🌍", true);
    }
}

#[test]
fn follow_rotation_and_truncation_reset_oversized_partial_discard_state() {
    for rotate in [true, false] {
        let fixture = WorkCheckout::new();
        let path = fixture.work.join("orbit.jsonl");
        fs::write(
            &path,
            format!(
                "{}\n{}",
                event("ready", "WARN", "orbit.test"),
                " ".repeat(RECORD_LIMIT + 1)
            ),
        )
        .unwrap();
        let follower = Follower::start(&fixture, &path, true);
        follower.expect_record("ready", true);
        if rotate {
            fs::rename(&path, fixture.work.join("archive.jsonl")).unwrap();
        }
        fs::write(
            &path,
            format!(
                "{}\n{}\n{}\n",
                event("replacement", "ERROR", "orbit.test"),
                event("filtered", "INFO", "orbit.test"),
                event("replacement-sentinel", "WARN", "orbit.test"),
            ),
        )
        .unwrap();
        // The first replacement record must not inherit the old discard flag.
        follower.expect_record("replacement", true);
        follower.expect_record("replacement-sentinel", true);
    }
}

#[test]
fn one_shot_tail_with_neither_split_feed_fails_naming_the_operational_path() {
    let fixture = WorkCheckout::new();
    let path = fixture.work.join("orbit.jsonl");
    let output = one_shot_tail(&fixture, &path);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a missing log must not look like an empty one; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains(&format!("orbit log file not found: {}", path.display())),
        "stderr: {stderr}"
    );
}

#[test]
fn one_shot_tail_fails_when_only_the_agent_feed_exists() {
    let fixture = WorkCheckout::new();
    let path = fixture.work.join("orbit.jsonl");
    fs::write(
        fixture.work.join("orbit-agent.jsonl"),
        format!("{}\n", event("agent-only", "WARN", "orbit.test")),
    )
    .unwrap();
    let output = one_shot_tail(&fixture, &path);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "orbit log must not read orbit-agent.jsonl when orbit.jsonl is absent; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains(&format!("orbit log file not found: {}", path.display())),
        "stderr: {stderr}"
    );
}

#[test]
fn tail_reads_and_follows_operational_feed_only_when_both_feeds_are_filled() {
    let fixture = WorkCheckout::new();
    let path = fixture.work.join("orbit.jsonl");
    let agent = fixture.work.join("orbit-agent.jsonl");
    fs::write(
        &path,
        format!("{}\n", event("operational", "WARN", "orbit.test")),
    )
    .unwrap();
    fs::write(
        &agent,
        format!("{}\n", event("agent-history", "WARN", "orbit.test")),
    )
    .unwrap();

    // One-shot tail reads operational only.
    let one_shot = one_shot_tail(&fixture, &path);
    assert!(
        one_shot.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&one_shot.stderr)
    );
    let stdout = String::from_utf8_lossy(&one_shot.stdout);
    assert!(stdout.contains("operational"), "stdout: {stdout}");
    assert!(
        !stdout.contains("agent-history"),
        "agent lines must not appear in orbit log: {stdout}"
    );

    // Follow tail reads and follows operational only.
    let follower = Follower::start(&fixture, &path, true);
    follower.expect_record("operational", true);
    append(
        &agent,
        format!("{}\n", event("agent-live", "WARN", "orbit.test")).as_bytes(),
    );
    fs::rename(&agent, fixture.work.join("orbit-agent.jsonl.old")).unwrap();
    fs::write(
        &agent,
        format!("{}\n", event("agent-rotated", "WARN", "orbit.test")),
    )
    .unwrap();
    follower.expect_no_record();
    append(
        &path,
        format!("{}\n", event("operational-live", "WARN", "orbit.test")).as_bytes(),
    );
    follower.expect_record("operational-live", true);
    follower.expect_no_record();
}

#[test]
fn tail_and_follow_skip_pre_split_supervisor_agent_output_rows_in_operational_log() {
    let fixture = WorkCheckout::new();
    let path = fixture.work.join("orbit.jsonl");
    let pre_split_stdout = json!({
        "timestamp": "2026-10-07T07:00:00Z",
        "level": "INFO",
        "target": "orbit_engine::activity_job::cli_runner::supervisor",
        "fields": {
            "provider": "claude",
            "stream": "stdout",
            "job_run_id": "jrun-1",
            "line": "pre-split-agent-stdout-secret",
        },
    });
    let pre_split_flagged = json!({
        "timestamp": "2026-10-07T07:00:01Z",
        "level": "WARN",
        "target": "orbit_engine::activity_job::cli_runner::supervisor",
        "fields": {
            "agent_output": true,
            "provider": "codex",
            "stream": "stderr",
            "job_run_id": "jrun-1",
            "line": "pre-split-agent-stderr-secret",
        },
    });
    let operational_initial = event("operational-snapshot", "WARN", "orbit.test");
    fs::write(
        &path,
        format!("{pre_split_stdout}\n{pre_split_flagged}\n{operational_initial}\n"),
    )
    .unwrap();

    // One-shot human and JSON tails skip pre-split agent relay rows.
    for json_mode in [false, true] {
        let mut command = tail_command(&fixture, &path);
        if json_mode {
            command.arg("--json");
        }
        let output = command.output().expect("log output");
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("operational-snapshot"),
            "operational row must appear (json={json_mode}): {stdout}"
        );
        assert!(
            !stdout.contains("pre-split-agent-stdout-secret")
                && !stdout.contains("pre-split-agent-stderr-secret"),
            "pre-split agent relay rows must not appear (json={json_mode}): {stdout}"
        );
    }

    // Follow `--json` with no target filter also skips appended pre-split agent relays.
    let mut command = tail_command(&fixture, &path);
    let stderr = tempfile::tempfile().unwrap();
    command
        .args(["-f", "-n", "10", "--json"])
        .stdout(Stdio::piped())
        .stderr(stderr.try_clone().unwrap());
    let mut child = command.spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, lines) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let follower = Follower {
        child,
        lines,
        reader: Some(reader),
        stderr,
    };
    follower.expect_record("operational-snapshot", true);
    append(
        &path,
        format!(
            "{pre_split_stdout}\n{pre_split_flagged}\n{}\n",
            event("operational-follow", "WARN", "orbit.test")
        )
        .as_bytes(),
    );
    follower.expect_record("operational-follow", true);
    follower.expect_no_record();
}

#[test]
fn one_shot_tail_labels_a_double_colon_target_by_its_last_segment() {
    let fixture = WorkCheckout::new();
    let path = fixture.work.join("orbit.jsonl");
    let record = event(
        "qualified",
        "INFO",
        "orbit_engine::activity_job::step_runner",
    );
    fs::write(&path, format!("{record}\n")).unwrap();
    let output = tail_command(&fixture, &path).output().expect("log output");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let words: Vec<&str> = stdout.split_whitespace().collect();
    assert_eq!(
        &words[words.len() - 3..],
        ["step_runner", "INF", "qualified"],
        "a `::` target must show the same source label as the dashboard: {stdout}"
    );
}

#[test]
fn one_shot_tail_shows_lines_of_the_older_and_the_present_form_alike() {
    let fixture = WorkCheckout::new();
    let path = fixture.work.join("orbit.jsonl");
    let older = json!({
        "timestamp": "2026-10-07T07:00:00Z", "level": "WARN", "target": "orbit.test.form",
        "fields": {
            "message": "retrying", "trace_id": "tr_0123456789abcdef01234567",
            "task_id": "ORB-1", "job_run_id": "jrun-1", "step_id": "implement",
        },
    });
    let present = json!({
        "timestamp": "2026-10-07T07:00:00Z", "level": "WARN", "host": "machine-a",
        "source": "dashboard", "target": "orbit.test.form", "message": "retrying",
        "trace_id": "tr_0123456789abcdef01234567", "task_id": "ORB-1", "run_id": "jrun-1",
        "fields": {"step_id": "implement"},
    });
    let shown = [older, present].map(|record| {
        fs::write(&path, format!("{record}\n")).unwrap();
        let output = tail_command(&fixture, &path).output().expect("log output");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "stderr: {stderr}");
        let stdout = String::from_utf8(output.stdout).expect("utf8 output");
        for word in ["retrying", "ORB-1", "jrun-1", "implement"] {
            assert!(stdout.contains(word), "`{word}` is not shown: {stdout}");
        }
        // The order of the pairs follows the record; the pairs do not.
        let mut words: Vec<String> = stdout.split_whitespace().map(str::to_string).collect();
        words.sort();
        words
    });
    assert_eq!(shown[0], shown[1]);
}
