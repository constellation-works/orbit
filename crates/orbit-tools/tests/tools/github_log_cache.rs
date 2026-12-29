//! The host-side GitHub run-log cache keeps no secret the response redactor
//! removes (ORB-25900).
//!
//! It persisted each completed log as GitHub served it, outside the agent's
//! bounded, redacted projection, and kept doing so in a directory no agent
//! sandbox masked. The registered `github.run.logs` tool runs here against a
//! stand-in `gh` in an isolated child, with its own `ORBIT_ROOT`.

use orbit_tools::github_cli::{MAX_EVIDENCE_LINES, StreamedLogCollector, strip_ansi_sequences};
use orbit_tools::{ToolContext, ToolRegistry};
use serde_json::json;
use std::path::Path;
use tempfile::TempDir;

const MARKER: &str = "ORBIT_TEST_GITHUB_LOG_CACHE_CHILD";

const TEST: &str = "github_log_cache::a_cached_log_keeps_no_secret_the_redactor_removes";

const RERUN_MARKER: &str = "ORBIT_TEST_GITHUB_LOG_CACHE_RERUN_CHILD";

const RERUN_TEST: &str =
    "github_log_cache::a_rerun_between_metadata_and_download_never_crosses_attempt_keys";

const STALLED_LOCK_MARKER: &str = "ORBIT_TEST_GITHUB_LOG_CACHE_STALLED_LOCK_CHILD";

const STALLED_LOCK_TEST: &str =
    "github_log_cache::a_stalled_cache_lock_skips_the_store_instead_of_hanging_the_read";

const ATTEMPT_MARKER: &str = "ORBIT_TEST_GITHUB_LOG_CACHE_ATTEMPT_CHILD";

const ATTEMPT_TEST: &str = "github_log_cache::each_chosen_attempt_reads_its_own_log";

const REFUSING_CLI_MARKER: &str = "ORBIT_TEST_GITHUB_LOG_CACHE_REFUSING_CLI_CHILD";

const REFUSING_CLI_TEST: &str =
    "github_log_cache::a_cli_that_refuses_escape_sequences_still_yields_a_clean_job_log";

const OLDER_CLI_MARKER: &str = "ORBIT_TEST_GITHUB_LOG_CACHE_OLDER_CLI_CHILD";

const OLDER_CLI_TEST: &str =
    "github_log_cache::a_cli_without_the_escape_flag_still_yields_a_clean_job_log";

/// The run is still in progress, so its failed job 9 serves its own log. As
/// GitHub CLI 2.108.0 does, the job log is printed only with the flag.
const GH_REFUSING_STUB: &str = r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls"
case "$*" in
  *actions/jobs/9/logs*)
    case "$*" in *--allow-escape-sequences*) /bin/cat "$dir/log"; exit 0 ;; esac
    echo 'the response contains terminal escape sequences; pass --allow-escape-sequences to output it anyway' >&2
    exit 1 ;;
  *actions/jobs/9*) printf '{"id":9,"run_id":123,"status":"completed","url":"https://api.github.com/repos/acme/orbit/actions/jobs/9"}\n'; exit 0 ;;
  "run view 123 "*"--json"*) printf '{"databaseId":123,"jobs":[{"databaseId":9,"name":"test","status":"completed","conclusion":"failure"}]}\n'; exit 0 ;;
  "run view 123 "*) echo 'run 123 is still in progress; logs will be available when it is complete' >&2; exit 1 ;;
esac
exit 1
"#;

/// The same run behind an earlier GitHub CLI, which refuses the unknown flag
/// and prints a log as it is.
const GH_OLDER_STUB: &str = r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls"
case "$*" in
  *--allow-escape-sequences*) echo 'unknown flag: --allow-escape-sequences' >&2; exit 1 ;;
  *actions/jobs/9/logs*) /bin/cat "$dir/log"; exit 0 ;;
  *actions/jobs/9*) printf '{"id":9,"run_id":123,"status":"completed","url":"https://api.github.com/repos/acme/orbit/actions/jobs/9"}\n'; exit 0 ;;
  "run view 123 "*"--json"*) printf '{"databaseId":123,"jobs":[{"databaseId":9,"name":"test","status":"completed","conclusion":"failure"}]}\n'; exit 0 ;;
  "run view 123 "*) echo 'run 123 is still in progress; logs will be available when it is complete' >&2; exit 1 ;;
esac
exit 1
"#;

/// Run 123 is at attempt 2, with job 91 in attempt 1. Run 125 writes no
/// run-scoped log for attempt 1, whose failed job 92 serves its own.
const GH_ATTEMPT_STUB: &str = r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls"
api=https://api.github.com/repos/acme/orbit/actions
case "$*" in
  *actions/runs/123/attempts/1*) printf '{"id":123,"status":"completed","run_attempt":1,"url":"%s/runs/123/attempts/1"}\n' "$api" ;;
  *actions/runs/123/attempts/2*) printf '{"id":123,"status":"completed","run_attempt":2,"url":"%s/runs/123"}\n' "$api" ;;
  *actions/runs/123*) printf '{"id":123,"status":"completed","run_attempt":2,"url":"%s/runs/123"}\n' "$api" ;;
  *actions/jobs/91*) printf '{"id":91,"run_id":123,"run_attempt":1,"status":"completed","url":"%s/jobs/91"}\n' "$api" ;;
  *actions/jobs/92/logs*) printf 'job 92 of attempt 1\n' ;;
  *actions/jobs/92*) printf '{"id":92,"run_id":125,"run_attempt":1,"status":"completed","url":"%s/jobs/92"}\n' "$api" ;;
  "run view 123 "*"--attempt 1 "*) printf 'run 123 attempt 1\n' ;;
  "run view 123 "*) printf 'run 123 attempt 2\n' ;;
  "run view 125 "*"--attempt 1 "*"--json"*) printf '{"databaseId":125,"jobs":[{"databaseId":92,"name":"test","status":"completed","conclusion":"failure"}]}\n' ;;
  "run view 125 "*"--attempt 1 "*) exit 0 ;;
  *) exit 1 ;;
esac
"#;

const GH_STUB: &str = r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls"
case "$*" in
  *actions/jobs/9*) printf '{"id":9,"run_id":123,"status":"completed","url":"https://api.github.com/repos/acme/orbit/actions/jobs/9"}\n'; exit 0 ;;
  *"run view"*)
    if [ -f "$dir/gate" ]; then
      printf 'ready\n' > "$dir/ready"
      read -r signal < "$dir/proceed"
      exit 1
    fi
    /bin/cat "$dir/log"; exit 0 ;;
esac
exit 1
"#;

const GH_RERUN_STUB: &str = r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls"
case "$*" in
  *actions/runs/123*)
    attempt=$(/bin/cat "$dir/attempt_123")
    printf '{"id":123,"status":"completed","run_attempt":%s,"url":"https://api.github.com/repos/acme/orbit/actions/runs/123"}\n' "$attempt"
    if [ -f "$dir/advance_123" ]; then
      /bin/rm -f "$dir/advance_123"
      printf '2' > "$dir/attempt_123"
    fi
    exit 0 ;;
  *actions/runs/124*)
    attempt=$(/bin/cat "$dir/attempt_124")
    printf '{"id":124,"status":"completed","run_attempt":%s,"url":"https://api.github.com/repos/acme/orbit/actions/runs/124"}\n' "$attempt"
    if [ -f "$dir/advance_124" ]; then
      /bin/rm -f "$dir/advance_124"
      printf '2' > "$dir/attempt_124"
    fi
    exit 0 ;;
  *"run view 123"*)
    attempt=$(/bin/cat "$dir/attempt_123")
    /bin/cat "$dir/log_123_attempt_${attempt}"
    exit 0 ;;
  *"run view 124"*)
    case "$*" in
      *"--attempt 1"*) /bin/cat "$dir/log_124_attempt_1" ;;
      *)
        attempt=$(/bin/cat "$dir/attempt_124")
        /bin/cat "$dir/log_124_attempt_${attempt}" ;;
    esac
    exit 0 ;;
esac
exit 1
"#;

fn secret() -> String {
    format!("ghp_{}", "Q7".repeat(18))
}

/// Every byte of every file under `dir`, recursively, as lossy text.
fn persisted_text(dir: &Path) -> String {
    let mut text = String::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            text.push_str(&persisted_text(&path));
        } else {
            text.push_str(&String::from_utf8_lossy(&std::fs::read(&path).unwrap()));
        }
    }
    text
}

#[test]
fn a_cached_log_keeps_no_secret_the_redactor_removes() {
    if std::env::var_os(MARKER).is_none() {
        run_isolated(MARKER, TEST, GH_STUB);
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let root = home.join("orbit-root");
    let secret = secret();
    let mut log: String = (1..=40)
        .map(|line| format!("build\tTest\t2026-11-20T02:00:00.0000000Z line {line}\n"))
        .collect();
    log.push_str(&format!(
        "build\tTest\t2026-11-20T02:00:00.0000000Z token {secret} leaked\n"
    ));
    std::fs::write(home.join("bin/log"), &log).unwrap();
    // What an earlier release left: a raw entry and its lock.
    let legacy = root.join("cache/github-run-logs");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("0123.log"), &log).unwrap();
    std::fs::write(root.join("cache/github-run-logs.lock"), "").unwrap();

    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let read = || {
        registry
            .execute(
                "github.run.logs",
                &ToolContext {
                    env: orbit_common::Env::capture(),
                    ..ToolContext::default()
                },
                json!({"run": "123", "job": "9", "scope": "all", "repo": "acme/orbit"}),
            )
            .unwrap()
    };
    let cold = read();
    let warm = read();

    let calls = std::fs::read_to_string(home.join("bin/calls")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|call| call.contains("run view"))
            .count(),
        1,
        "the completed log is downloaded once and then served from the cache: {calls}"
    );
    for output in [&cold, &warm] {
        let text = output["log"].as_str().unwrap();
        assert!(
            !text.contains(&secret),
            "the response leaks the secret: {text}"
        );
        assert!(
            text.contains("leaked"),
            "the secret's line is returned: {text}"
        );
        assert_eq!(
            output["total_bytes"].as_u64().unwrap(),
            log.len() as u64,
            "coordinates stay those of the source log"
        );
    }
    assert_eq!(cold, warm, "a warm read matches the cold one");

    let cache = root.join(orbit_tools::GITHUB_RUN_LOG_CACHE_DIR);
    assert!(
        std::fs::read_dir(&cache).unwrap().next().is_some(),
        "the completed log is cached"
    );
    assert!(
        !persisted_text(&root).contains(&secret),
        "the cache persisted the secret"
    );
    assert!(!legacy.exists(), "the unredacted legacy cache is removed");
    assert!(!root.join("cache/github-run-logs.lock").exists());
}

fn sample_attempt_log(run: &str, attempt: u64) -> String {
    (1..=40)
        .map(|line| {
            format!("build\tTest\t2026-11-20T02:00:00.0000000Z run {run} attempt {attempt} line {line}\n")
        })
        .collect()
}

fn cache_entry_count(cache_dir: &Path) -> usize {
    std::fs::read_dir(cache_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "log"))
        .count()
}

#[test]
fn a_rerun_between_metadata_and_download_never_crosses_attempt_keys() {
    if std::env::var_os(RERUN_MARKER).is_none() {
        run_isolated(RERUN_MARKER, RERUN_TEST, GH_RERUN_STUB);
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let bin = home.join("bin");
    let root = home.join("orbit-root");
    let cache = root.join(orbit_tools::GITHUB_RUN_LOG_CACHE_DIR);

    for run in ["123", "124"] {
        std::fs::write(bin.join(format!("attempt_{run}")), "1").unwrap();
        std::fs::write(bin.join(format!("advance_{run}")), "").unwrap();
        std::fs::write(
            bin.join(format!("log_{run}_attempt_1")),
            sample_attempt_log(run, 1),
        )
        .unwrap();
        std::fs::write(
            bin.join(format!("log_{run}_attempt_2")),
            sample_attempt_log(run, 2),
        )
        .unwrap();
    }

    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let read_run = |run: &str| {
        registry
            .execute(
                "github.run.logs",
                &ToolContext {
                    env: orbit_common::Env::capture(),
                    ..ToolContext::default()
                },
                json!({"run": run, "scope": "all", "repo": "acme/orbit"}),
            )
            .unwrap()
    };
    let run_view_calls = |run: &str| -> Vec<String> {
        std::fs::read_to_string(bin.join("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.starts_with(&format!("run view {run} ")))
            .map(ToString::to_string)
            .collect()
    };

    // Run 123: metadata observes attempt 1, then a rerun advances to attempt 2
    // before download; even if `gh` ignores `--attempt` and returns attempt 2
    // bytes, post-download verification sees attempt 2 != 1 and stores nothing
    // under attempt 1's key.
    let _raced = read_run("123");
    assert_eq!(
        cache_entry_count(&cache),
        0,
        "raced read must not persist attempt 2 bytes under attempt 1's key"
    );
    let calls_123 = run_view_calls("123");
    assert_eq!(calls_123.len(), 1);
    assert!(
        calls_123[0].contains("--attempt 1"),
        "download must bind to the observed attempt: {calls_123:?}"
    );

    // An overlapping caller still observing attempt 1 must miss (never served
    // attempt 2's bytes from cache) and populate attempt 1's key with attempt 1.
    std::fs::write(bin.join("attempt_123"), "1").unwrap();
    let attempt_1 = read_run("123");
    let text_1 = attempt_1["log"].as_str().unwrap();
    assert!(text_1.contains("run 123 attempt 1 line 1"), "{text_1}");
    assert!(!text_1.contains("attempt 2"), "{text_1}");
    assert_eq!(cache_entry_count(&cache), 1);

    // Once the rerun completes at attempt 2, it misses attempt 1's cache entry,
    // downloads attempt 2 once, and caches it separately.
    std::fs::write(bin.join("attempt_123"), "2").unwrap();
    let cold_2 = read_run("123");
    let warm_2 = read_run("123");
    for output in [&cold_2, &warm_2] {
        let text = output["log"].as_str().unwrap();
        assert!(text.contains("run 123 attempt 2 line 1"), "{text}");
        assert!(!text.contains("attempt 1"), "{text}");
    }
    assert_eq!(cold_2, warm_2);
    assert_eq!(cache_entry_count(&cache), 2);
    assert_eq!(
        run_view_calls("123").len(),
        3,
        "warm attempt 2 read hits cache without another download: {:?}",
        run_view_calls("123")
    );

    // Run 124: metadata observes attempt 1, rerun advances to attempt 2 before
    // download, and `gh` honors `--attempt 1`: the read returns attempt 1's
    // bytes, never attempt 2's, and never crosses attempt keys.
    let raced_bound = read_run("124");
    let bound_text = raced_bound["log"].as_str().unwrap();
    assert!(
        bound_text.contains("run 124 attempt 1 line 1"),
        "{bound_text}"
    );
    assert!(!bound_text.contains("attempt 2"), "{bound_text}");
    assert_eq!(
        cache_entry_count(&cache),
        2,
        "raced run 124 must not write a cache entry after attempt advanced"
    );

    let run_124_cold_2 = read_run("124");
    let run_124_warm_2 = read_run("124");
    for output in [&run_124_cold_2, &run_124_warm_2] {
        let text = output["log"].as_str().unwrap();
        assert!(text.contains("run 124 attempt 2 line 1"), "{text}");
        assert!(!text.contains("attempt 1"), "{text}");
    }
    assert_eq!(run_124_cold_2, run_124_warm_2);
    assert_eq!(cache_entry_count(&cache), 3);
    let calls_124 = run_view_calls("124");
    assert_eq!(calls_124.len(), 2, "{calls_124:?}");
    assert!(calls_124[0].contains("--attempt 1"), "{calls_124:?}");
    assert!(calls_124[1].contains("--attempt 2"), "{calls_124:?}");
}

#[test]
fn each_chosen_attempt_reads_its_own_log() {
    if std::env::var_os(ATTEMPT_MARKER).is_none() {
        run_isolated(ATTEMPT_MARKER, ATTEMPT_TEST, GH_ATTEMPT_STUB);
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let calls = home.join("bin/calls");

    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let read = |mut input: serde_json::Value| {
        input["repo"] = json!("acme/orbit");
        registry.execute(
            "github.run.logs",
            &ToolContext {
                env: orbit_common::Env::capture(),
                ..ToolContext::default()
            },
            input,
        )
    };
    let text = |input: serde_json::Value| read(input).unwrap()["log"].clone();
    let downloads = || {
        std::fs::read_to_string(&calls)
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("run view "))
            .count()
    };

    // Each order: cold, then again after the other attempt was read.
    for attempt in [2, 1, 2, 1] {
        assert_eq!(
            text(json!({"run": "123", "attempt": attempt})),
            format!("run 123 attempt {attempt}\n")
        );
    }
    assert_eq!(text(json!({"run": "123"})), "run 123 attempt 2\n");
    assert_eq!(downloads(), 2, "each attempt is downloaded once");

    assert_eq!(
        text(json!({"run": "123", "job": "91", "attempt": 1})),
        "run 123 attempt 1\n"
    );
    let before = downloads();
    let refused = read(json!({"run": "123", "job": "91", "attempt": 2})).unwrap_err();
    assert!(
        matches!(refused, orbit_common::OrbitError::InvalidInput(_)),
        "{refused}"
    );
    assert_eq!(downloads(), before, "a mismatched job downloads nothing");

    // The job-log recovery takes its jobs from the chosen attempt.
    let recovered = read(json!({"run": "125", "attempt": 1})).unwrap();
    assert_eq!(recovered["log"], "job 92 of attempt 1\n");
    assert_eq!(recovered["source"], "job_api_log");
}

#[test]
fn a_stalled_cache_lock_skips_the_store_instead_of_hanging_the_read() {
    if std::env::var_os(STALLED_LOCK_MARKER).is_none() {
        run_isolated(STALLED_LOCK_MARKER, STALLED_LOCK_TEST, GH_STUB);
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let root = home.join("orbit-root");
    let log: String = (1..=40)
        .map(|line| format!("build\tTest\t2026-11-20T02:00:00.0000000Z line {line}\n"))
        .collect();
    std::fs::write(home.join("bin/log"), &log).unwrap();

    // Prime a matching entry and expire it before another holder takes the lock.
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let read = || {
        registry.execute(
            "github.run.logs",
            &ToolContext {
                env: orbit_common::Env::capture(),
                ..ToolContext::default()
            },
            json!({"run": "123", "job": "9", "scope": "all", "repo": "acme/orbit"}),
        )
    };
    read().unwrap();
    let cache = root.join(orbit_tools::GITHUB_RUN_LOG_CACHE_DIR);
    let entry = std::fs::read_dir(&cache)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::File::options()
        .write(true)
        .open(&entry)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::UNIX_EPOCH))
        .unwrap();

    // Another holder owns the cache's publish/remove lock throughout refresh.
    let lock = root.join("state/github-run-logs.lock");
    let _stalled = orbit_common::fs::io::acquire_exclusive_file_lock(
        &lock,
        "stalled holder",
        orbit_common::fs::io::FileLockOptions::default(),
    )
    .unwrap();

    let started = std::time::Instant::now();
    let output = read().unwrap();

    assert!(
        started.elapsed() < std::time::Duration::from_millis(3500),
        "the read waited on the stalled cache lock for {:?}",
        started.elapsed()
    );
    assert_eq!(
        output["total_bytes"].as_u64().unwrap(),
        log.len() as u64,
        "the read still returns the log it downloaded"
    );
    assert_eq!(
        cache_entry_count(&cache),
        1,
        "a contended refresh leaves the expired entry untouched"
    );
    let calls = std::fs::read_to_string(home.join("bin/calls")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.contains("run view"))
            .count(),
        2
    );

    // Pause a download after the expired lookup, publish a replacement while
    // holding the lock, and make the download fail before the next warm read.
    let bin = home.join("bin");
    for name in ["ready", "proceed"] {
        assert!(
            std::process::Command::new("mkfifo")
                .arg(bin.join(name))
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(bin.join("gate"), "").unwrap();
    std::thread::scope(|scope| {
        let reader = scope.spawn(read);
        let mut signal = String::new();
        std::io::Read::read_to_string(
            &mut std::fs::File::open(bin.join("ready")).unwrap(),
            &mut signal,
        )
        .unwrap();
        assert_eq!(signal, "ready\n");
        let replacement = cache.join("replacement");
        std::fs::write(&replacement, &log).unwrap();
        std::fs::rename(replacement, &entry).unwrap();
        std::fs::write(bin.join("proceed"), "continue\n").unwrap();
        let _ = reader.join().unwrap();
    });
    std::fs::remove_file(bin.join("gate")).unwrap();
    drop(_stalled);
    let calls_before = std::fs::read_to_string(bin.join("calls")).unwrap();
    let fresh = read().unwrap();
    assert_eq!(fresh["total_bytes"].as_u64().unwrap(), log.len() as u64);
    let calls_after = std::fs::read_to_string(bin.join("calls")).unwrap();
    assert_eq!(
        calls_before
            .lines()
            .filter(|line| line.contains("run view"))
            .count(),
        calls_after
            .lines()
            .filter(|line| line.contains("run view"))
            .count(),
        "the refreshed entry survives and is reused"
    );
}

/// Colour, cursor, title, hyperlink and clipboard sequences in both their
/// 7-bit and C1 forms, stray control characters, one sequence left open, and a
/// secret that a colour change splits.
fn styled_log() -> String {
    let secret = secret();
    let (head, tail) = secret.split_at(10);
    format!(
        "\x1b[36;1mcargo test\x1b[0m\n\
         \x1b]0;title\x07\x1b]8;;https://example.test\x1b\\link\x1b]8;;\x1b\\ \x1b(Bdone\n\
         \u{9b}31mred\u{9d}52;c;Zm9v\x07 caf\u{e9} \u{a9}\x08\x07\x1b[2J\n\
         token {head}\x1b[0m{tail} leaked\r\n\
         \x1b]0;never closed\n\
         error: assertion failed\n"
    )
}

/// Read [`styled_log`] twice through the job-log recovery, cold then cached,
/// and check what was returned and what was stored.
fn read_styled_job_log_cleanly() -> Vec<String> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let root = home.join("orbit-root");
    std::fs::write(home.join("bin/log"), styled_log()).unwrap();

    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let read = || {
        registry
            .execute(
                "github.run.logs",
                &ToolContext {
                    env: orbit_common::Env::capture(),
                    ..ToolContext::default()
                },
                json!({"run": "123", "repo": "acme/orbit"}),
            )
            .unwrap()
    };

    let cold = read();
    assert_eq!(cold["source"], "job_api_log", "{cold}");
    let log = cold["log"].as_str().unwrap();
    assert!(
        log.starts_with("cargo test\nlink done\nred caf\u{e9} \u{a9}\ntoken "),
        "{log:?}"
    );
    assert!(
        log.ends_with(" leaked\r\n\nerror: assertion failed\n"),
        "{log:?}"
    );
    assert!(!log.contains(&secret()), "{log:?}");
    assert_eq!(read()["log"], cold["log"], "the cached read matches");

    let stored = persisted_text(&root);
    assert!(stored.contains("error: assertion failed"), "{stored:?}");
    assert!(!stored.contains(&secret()), "{stored:?}");
    for text in [log, stored.as_str()] {
        assert!(
            !text
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n')),
            "{text:?}"
        );
    }

    std::fs::read_to_string(home.join("bin/calls"))
        .unwrap()
        .lines()
        .filter(|call| call.contains("actions/jobs/9/logs"))
        .map(ToString::to_string)
        .collect()
}

#[test]
fn a_cli_that_refuses_escape_sequences_still_yields_a_clean_job_log() {
    if std::env::var_os(REFUSING_CLI_MARKER).is_none() {
        run_isolated(REFUSING_CLI_MARKER, REFUSING_CLI_TEST, GH_REFUSING_STUB);
        return;
    }
    assert_eq!(
        read_styled_job_log_cleanly(),
        ["api --method GET --allow-escape-sequences repos/acme/orbit/actions/jobs/9/logs"]
    );
}

#[test]
fn a_cli_without_the_escape_flag_still_yields_a_clean_job_log() {
    if std::env::var_os(OLDER_CLI_MARKER).is_none() {
        run_isolated(OLDER_CLI_MARKER, OLDER_CLI_TEST, GH_OLDER_STUB);
        return;
    }
    assert_eq!(
        read_styled_job_log_cleanly(),
        [
            "api --method GET --allow-escape-sequences repos/acme/orbit/actions/jobs/9/logs",
            "api --method GET repos/acme/orbit/actions/jobs/9/logs",
        ]
    );
}

#[test]
fn c1_string_terminator_ends_control_strings_and_preserves_following_text() {
    // Whole-buffer `strip_ansi_sequences`: every C1 control-string introducer
    // terminated by C1 ST (U+009C), plus a non-ST `0xc2 0xa9` inside a string.
    for (input, expected) in [
        (
            "\u{9d}0;title\u{9c}FAIL [0.1s] crate test\n",
            "FAIL [0.1s] crate test\n",
        ),
        (
            "\x1b]8;;https://example.test\u{9c}link\x1b]8;;\u{9c} done\n",
            "link done\n",
        ),
        ("\u{90}dcs\u{9c}after-dcs\n", "after-dcs\n"),
        ("\u{98}sos\u{9c}after-sos\n", "after-sos\n"),
        ("\u{9e}pm\u{9c}after-pm\n", "after-pm\n"),
        ("\u{9f}apc\u{9c}after-apc\n", "after-apc\n"),
        ("\u{9d}title \u{a9} inside\u{9c}visible\n", "visible\n"),
    ] {
        assert_eq!(strip_ansi_sequences(input), expected, "{input:?}");
    }

    let collect = |bytes: &[u8], chunk: usize| {
        let mut collector = StreamedLogCollector::new(4096, MAX_EVIDENCE_LINES);
        bytes.chunks(chunk).for_each(|piece| collector.push(piece));
        let log = collector.finish();
        (log.text, log.total_bytes)
    };

    // Whole-buffer and byte-by-byte streamed reads agree, and a `0xc2`/`0x9c`
    // pair split between chunks still terminates the string. A non-ST
    // `0xc2 0xa9` inside the string stays stripped with it.
    let styled = "\u{9d}0;title\u{9c}FAIL [0.1s] crate test\n\
                  \x1b]8;;https://example.test\u{9c}link\x1b]8;;\u{9c} done\n\
                  \u{90}dcs\u{9c}after-dcs\n\
                  \u{98}sos\u{9c}after-sos\n\
                  \u{9e}pm\u{9c}after-pm\n\
                  \u{9f}apc\u{9c}after-apc\n\
                  \u{9d}title \u{a9} inside\u{9c}visible\n";
    let expected = "FAIL [0.1s] crate test\nlink done\nafter-dcs\nafter-sos\nafter-pm\n\
                    after-apc\nvisible\n";
    let whole = collect(styled.as_bytes(), usize::MAX);
    assert_eq!(whole.0, expected, "{whole:?}");
    assert_eq!(collect(styled.as_bytes(), 1), whole);

    // Raw bytes: a lone `0xc2` inside a control string followed by `\n`
    // terminates the string, preserves the newline, and leaks no lead byte.
    let raw: &[u8] = b"\xc2\x9d0;title\xc2\nnext line\n\xc2\x9d0;again\xc2\xa9more\xc2\x9cshown\n";
    let raw_whole = collect(raw, usize::MAX);
    assert_eq!(raw_whole.0, "\nnext line\nshown\n", "{raw_whole:?}");
    assert_eq!(collect(raw, 1), raw_whole);

    // `0xc2` and `0x9c` in separate chunks.
    let mut collector = StreamedLogCollector::new(4096, MAX_EVIDENCE_LINES);
    collector.push(b"\xc2\x9d0;title\xc2");
    collector.push(b"\x9cFAIL\n");
    assert_eq!(collector.finish().text, "FAIL\n");
}

#[test]
fn sequences_split_between_reads_are_removed_like_whole_ones() {
    let collect = |chunk: usize| {
        let mut collector = StreamedLogCollector::new(4096, MAX_EVIDENCE_LINES);
        styled_log()
            .as_bytes()
            .chunks(chunk)
            .for_each(|piece| collector.push(piece));
        let log = collector.finish();
        (log.text, log.total_bytes)
    };
    let whole = collect(usize::MAX);
    assert!(!whole.0.contains(['\x1b', '\u{9b}', '\u{9d}']), "{whole:?}");
    assert_eq!(collect(1), whole);
}

fn run_isolated(marker: &str, test_name: &str, gh_stub: &str) {
    let home = TempDir::new().unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let program = bin.join("gh");
    std::fs::write(&program, gh_stub).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
        .env(marker, "1")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("ORBIT_ROOT", home.path().join("orbit-root"))
        .env("PATH", path)
        .current_dir(home.path());
    let output = orbit_common::test_env::run_child_test(&mut command, test_name, home.path());
    orbit_common::test_env::assert_child_test_passed(
        test_name,
        output.status,
        output.stdout,
        output.stderr,
    );
}
