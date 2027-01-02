#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! How a failed invocation reports itself (`docs/design/terminal-interface/
//! specs/output-modes.md` §5): the error goes to stderr and stdout stays empty;
//! in `json`/`ndjson` mode the error is one JSON object; a command failure —
//! a missing record included — exits `1`, and a usage error exits `2`.

use orbit_common::test_env;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Output;
use tempfile::{TempDir, tempdir};

const MISSING_TASK: &str = "ORB-99999999";

const MISSING_FRICTION: &str = "F2099-01-001";

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    work: PathBuf,
}

impl Fixture {
    /// An isolated HOME with no workspace: enough for argv that clap rejects.
    fn bare() -> Self {
        let temp = tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let work = home.join("work");
        crate::git_repo::init(&work);
        Self {
            _temp: temp,
            home,
            work,
        }
    }

    /// An isolated HOME with an initialized workspace, so a lookup reaches
    /// the store and misses there.
    fn workspace() -> Self {
        let fixture = Self::bare();
        let output = fixture.run(&["workspace", "init", "--name", "error-output-test"], &[]);
        assert!(
            output.status.success(),
            "workspace init failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        fixture
    }

    /// Two initialized workspaces sharing one HOME so re-homing can resolve
    /// the target workspace.
    fn two_workspaces() -> Self {
        let fixture = Self::workspace();
        let other_work = fixture.home.join("other_work");
        crate::git_repo::init(&other_work);
        let output = run_orbit(
            &other_work,
            &fixture.home,
            &["workspace", "init", "--name", "target-ws"],
            &[],
        );
        assert!(
            output.status.success(),
            "target workspace init failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        fixture
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        run_orbit(&self.work, &self.home, args, env)
    }

    #[cfg(unix)]
    fn run_closed_stdout(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        run_orbit_with_closed_stdout(&self.work, &self.home, args, env)
    }

    #[cfg(unix)]
    fn run_unwritable_stdout(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        run_orbit_with_unwritable_stdout(&self.work, &self.home, args, env)
    }
}

/// An argv clap rejects, and the environment it runs under.
type UsageCase<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)]);

fn orbit_command(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> std::process::Command {
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin!("orbit"));
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("ORBIT_FORMAT")
        .env_remove("RUST_LOG")
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("COLUMNS");
    for (key, value) in env {
        command.env(key, value);
    }
    command.args(args);
    command
}

fn run_orbit(cwd: &Path, home: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    orbit_command(cwd, home, args, env)
        .output()
        .expect("run orbit")
}

#[cfg(unix)]
fn run_orbit_with_closed_stdout(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Output {
    use std::os::fd::FromRawFd;
    use std::process::Stdio;

    let mut command = orbit_command(cwd, home, args, env);
    let mut fds = [0i32; 2];
    let res = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(res, 0, "pipe creation failed");
    let (read_fd, write_fd) = (fds[0], fds[1]);
    unsafe {
        libc::close(read_fd);
    }
    let stdout = unsafe { Stdio::from_raw_fd(write_fd) };
    command.stdout(stdout).stderr(Stdio::piped());
    let child = command.spawn().expect("spawn orbit");
    child.wait_with_output().expect("wait with output")
}

#[cfg(unix)]
fn run_orbit_with_unwritable_stdout(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Output {
    use std::fs::File;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let unwritable = File::create(home.join("stdout-at-size-limit")).expect("stdout file");
    let mut command = orbit_command(cwd, home, args, env);
    // The child inherits RLIMIT_FSIZE, so keep its coverage profile off regular files.
    command.env("LLVM_PROFILE_FILE", "/dev/null");
    command
        .stdout(Stdio::from(unwritable))
        .stderr(Stdio::piped());
    // SAFETY: only async-signal-safe libc calls run between fork and exec.
    // The resource limit and signal disposition affect this isolated child.
    // Ignoring SIGXFSZ lets the renderer report EFBIG instead of dying by signal.
    unsafe {
        command.pre_exec(|| {
            if libc::signal(libc::SIGXFSZ, libc::SIG_IGN) == libc::SIG_ERR {
                return Err(std::io::Error::last_os_error());
            }
            let limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().expect("spawn orbit");
    child.wait_with_output().expect("wait with output")
}

fn describe(args: &[&str], output: &Output) -> String {
    format!(
        "`orbit {}` exited {:?}\nstdout:\n{}\nstderr:\n{}",
        args.join(" "),
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Assert the invocation failed with `exit_code`, printed nothing on stdout,
/// and reported one JSON error object on stderr; return that object.
fn json_failure(args: &[&str], output: &Output, exit_code: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(exit_code),
        "{}",
        describe(args, output)
    );
    assert!(
        output.stdout.is_empty(),
        "stdout must stay empty: {}",
        describe(args, output)
    );
    let error: Value = serde_json::from_slice(&output.stderr).unwrap_or_else(|err| {
        panic!(
            "stderr is one JSON document ({err}): {}",
            describe(args, output)
        )
    });
    assert!(
        error["error"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "the object carries a message: {}",
        describe(args, output)
    );
    assert!(
        error["code"].is_string(),
        "the object carries a code: {}",
        describe(args, output)
    );
    error
}

/// Assert the invocation failed with `exit_code`, printed nothing on stdout,
/// and reported a plain (non-JSON) message on stderr.
fn plain_failure(args: &[&str], output: &Output, exit_code: i32) {
    assert_eq!(
        output.status.code(),
        Some(exit_code),
        "{}",
        describe(args, output)
    );
    assert!(
        output.stdout.is_empty(),
        "stdout must stay empty: {}",
        describe(args, output)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("error: "),
        "a plain error is a labelled message: {}",
        describe(args, output)
    );
    assert!(
        serde_json::from_slice::<Value>(&output.stderr).is_err(),
        "a plain-mode error is not JSON: {}",
        describe(args, output)
    );
}

#[test]
fn a_missing_task_and_a_missing_friction_are_both_not_found_and_exit_1() {
    let fixture = Fixture::workspace();

    let task_args = ["task", "show", MISSING_TASK, "--json"];
    let task = json_failure(&task_args, &fixture.run(&task_args, &[]), 1);
    assert_eq!(task["code"], "task_not_found", "{task}");

    // Both spellings of JSON mode: the command's legacy flag and the global one.
    for friction_args in [
        ["friction", "show", MISSING_FRICTION, "--json"],
        ["friction", "show", MISSING_FRICTION, "--format=json"],
    ] {
        let friction = json_failure(&friction_args, &fixture.run(&friction_args, &[]), 1);
        assert_eq!(friction["code"], "friction_not_found", "{friction}");
    }

    let plain = ["friction", "show", MISSING_FRICTION];
    plain_failure(&plain, &fixture.run(&plain, &[]), 1);
}

#[test]
fn missing_values_name_their_listing_commands() {
    let fixture = Fixture::workspace();
    for (args, listing) in [
        (vec!["task", "show", MISSING_TASK], "orbit task list"),
        (vec!["run", "show", "missing-run"], "orbit run history"),
        (vec!["run", "show", "jrun-bogus"], "orbit run history"),
        (vec!["run", "logs", "missing-run"], "orbit run history"),
        (vec!["run", "job", "missing-job"], "orbit job list"),
        (vec!["tool", "show", "missing-tool"], "orbit tool list"),
        (
            vec!["decision", "show", "missing-request"],
            "orbit decision list",
        ),
        (
            vec!["--workspace", "missing-workspace", "task", "list"],
            "orbit workspace list",
        ),
    ] {
        let output = fixture.run(&args, &[]);
        plain_failure(&args, &output, 1);
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(message.contains(listing), "{}", describe(&args, &output));
        if args[0] == "task" || args[0] == "run" {
            assert!(
                !message.contains("orbit.task.") && !message.contains("orbit_task_"),
                "CLI recovery must use runnable CLI syntax: {message}"
            );
        }
        if args[0] == "run" && (args[2] == "missing-run" || args[2] == "jrun-bogus") {
            assert!(
                !message.contains("task show"),
                "run-not-found error for a non-task ID must not suggest task show: {message}"
            );
        }
        assert!(
            !message.starts_with("error: request_not_found:"),
            "{message}"
        );
    }
    let args = ["decision", "show", "missing-request", "--json"];
    let error = json_failure(&args, &fixture.run(&args, &[]), 1);
    assert_eq!(error["code"], "request_not_found", "{error}");
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("orbit decision list")
    );
}

#[test]
fn missing_domain_records_repeat_name_list_remedy_and_keep_codes() {
    let fixture = Fixture::workspace();
    for (args, expected_name, expected_code, expected_listing) in [
        (
            vec!["auto-task", "show", "nope"],
            "nope",
            "invalid_input",
            "orbit auto-task list",
        ),
        (
            vec!["auto-task", "enable", "nope"],
            "nope",
            "invalid_input",
            "orbit auto-task list",
        ),
        (
            vec!["auto-task", "enable", "nope", "--dry-run"],
            "nope",
            "invalid_input",
            "orbit auto-task list",
        ),
        (
            vec!["auto-task", "update", "nope", "--every-minutes", "5"],
            "nope",
            "invalid_input",
            "orbit auto-task list",
        ),
        (
            vec!["auto-task", "remove", "nope"],
            "nope",
            "invalid_input",
            "orbit auto-task list",
        ),
        (
            vec!["notice", "show", "ntc_x"],
            "ntc_x",
            "notice_not_found",
            "orbit notice list --status all",
        ),
        (
            vec!["notice", "close", "ntc_x", "--reason", "done"],
            "ntc_x",
            "notice_not_found",
            "orbit notice list",
        ),
        (
            vec!["experiment", "show", "nope"],
            "nope",
            "invalid_input",
            "orbit experiment list",
        ),
        (
            vec!["experiment", "readout", "nope"],
            "nope",
            "invalid_input",
            "orbit experiment list",
        ),
        (
            vec!["plugin", "show", "nope"],
            "nope",
            "invalid_input",
            "orbit plugin list",
        ),
        (
            vec!["friction", "show", MISSING_FRICTION],
            MISSING_FRICTION,
            "friction_not_found",
            "orbit friction list",
        ),
        (
            vec!["audit", "show", "999999"],
            "999999",
            "invalid_input",
            "orbit audit list",
        ),
        (
            vec!["run", "readiness", "UXS-99999"],
            "UXS-99999",
            "invalid_input",
            "orbit task list",
        ),
        (
            vec!["automation", "explain", "nope"],
            "nope",
            "invalid_input",
            "orbit routine list",
        ),
        (
            vec!["automation", "explain", "routine:nope"],
            "nope",
            "invalid_input",
            "orbit routine list",
        ),
        (
            vec!["automation", "explain", "auto-task:nope"],
            "nope",
            "invalid_input",
            "orbit auto-task list",
        ),
    ] {
        let env: &[(&str, &str)] = match args.as_slice() {
            ["auto-task", "remove", ..] | ["notice", "close", ..] => &[("ORBIT_OPERATOR", "1")],
            _ => &[],
        };
        let plain = fixture.run(&args, env);
        plain_failure(&args, &plain, 1);
        let stderr = String::from_utf8_lossy(&plain.stderr);
        assert!(
            stderr.contains(expected_name) && stderr.contains(expected_listing),
            "{}",
            describe(&args, &plain)
        );
        if args.as_slice() == ["automation", "explain", "nope"] {
            assert!(
                stderr.contains("orbit auto-task list"),
                "{}",
                describe(&args, &plain)
            );
        }

        let mut json_args = args.clone();
        json_args.push("--json");
        let error = json_failure(&json_args, &fixture.run(&json_args, env), 1);
        assert_eq!(error["code"], expected_code, "{json_args:?}: {error}");
        let message = error["error"].as_str().unwrap();
        assert!(
            message.contains(expected_name) && message.contains(expected_listing),
            "{json_args:?}: {error}"
        );
    }

    // `auto-task enable` and `auto-task update` give the same not-found guidance as
    // `auto-task show`.
    let show = json_failure(
        &["auto-task", "show", "nope", "--json"],
        &fixture.run(&["auto-task", "show", "nope", "--json"], &[]),
        1,
    );
    let toggle = json_failure(
        &["auto-task", "enable", "nope", "--json"],
        &fixture.run(&["auto-task", "enable", "nope", "--json"], &[]),
        1,
    );
    let update = json_failure(
        &[
            "auto-task",
            "update",
            "nope",
            "--every-minutes",
            "5",
            "--json",
        ],
        &fixture.run(
            &[
                "auto-task",
                "update",
                "nope",
                "--every-minutes",
                "5",
                "--json",
            ],
            &[],
        ),
        1,
    );
    assert_eq!(toggle["error"], show["error"]);
    assert_eq!(update["error"], show["error"]);
}

#[test]
fn implicit_run_on_an_empty_store_explains_that_no_runs_exist() {
    let fixture = Fixture::workspace();
    for args in [vec!["run", "show"], vec!["run", "logs"]] {
        let output = fixture.run(&args, &[]);
        plain_failure(&args, &output, 1);
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(message.contains("no job runs exist"), "{message}");
        assert!(!message.contains("latest"), "{message}");
        assert!(message.contains("orbit run history"), "{message}");
        let mut json_args = args.clone();
        json_args.push("--json");
        let error = json_failure(&json_args, &fixture.run(&json_args, &[]), 1);
        assert_eq!(error["code"], "job_run_not_found", "{error}");
    }
}

#[test]
fn friction_mutations_on_a_missing_record_are_not_found_and_exit_1() {
    let fixture = Fixture::two_workspaces();

    for args in [
        vec![
            "friction",
            "update",
            MISSING_FRICTION,
            "--status",
            "triaged",
            "--json",
        ],
        vec!["friction", "resolve", MISSING_FRICTION, "--json"],
        vec![
            "friction",
            "rehome",
            MISSING_FRICTION,
            "--to-workspace",
            "target-ws",
            "--json",
        ],
    ] {
        let error = json_failure(&args, &fixture.run(&args, &[]), 1);
        assert_eq!(error["code"], "friction_not_found", "{args:?}: {error}");
    }
}

#[test]
fn friction_mutations_with_malformed_id_or_invalid_field_return_invalid_input_and_exit_1() {
    let fixture = Fixture::two_workspaces();

    for args in [
        vec![
            "friction",
            "update",
            "malformed-id",
            "--status",
            "triaged",
            "--json",
        ],
        vec![
            "friction",
            "update",
            MISSING_FRICTION,
            "--status",
            "bogus-status",
            "--json",
        ],
        vec!["friction", "resolve", "malformed-id", "--json"],
        vec![
            "friction",
            "rehome",
            "malformed-id",
            "--to-workspace",
            "target-ws",
            "--json",
        ],
    ] {
        let error = json_failure(&args, &fixture.run(&args, &[]), 1);
        assert_eq!(error["code"], "invalid_input", "{args:?}: {error}");
    }
}

#[test]
fn a_usage_error_in_json_mode_is_a_json_object_and_exits_2() {
    let fixture = Fixture::bare();
    let cases: &[UsageCase] = &[
        (&["--format", "json", "friction", "show", "--bogus"], &[]),
        (
            &["friction", "show", "F2026-01-001", "--bogus", "--json"],
            &[],
        ),
        (&["friction", "show"], &[("ORBIT_FORMAT", "json")]),
        (
            &["friction", "show", "--bogus"],
            &[("ORBIT_FORMAT", "ndjson")],
        ),
    ];
    for (args, env) in cases {
        let error = json_failure(args, &fixture.run(args, env), 2);
        assert_eq!(error["code"], "usage_error", "{args:?} {env:?}: {error}");
    }
}

#[test]
fn a_usage_error_outside_json_mode_stays_plain_and_exits_2() {
    let fixture = Fixture::bare();
    for args in [
        &["friction", "show", "--bogus"][..],
        &["--format", "table", "friction", "show", "--bogus"][..],
        &["task", "list", "--format", "xml"][..],
    ] {
        plain_failure(args, &fixture.run(args, &[]), 2);
    }
}

/// `--help` is not an error: JSON mode does not turn it into one.
#[test]
fn help_in_json_mode_is_still_help_on_stdout() {
    let fixture = Fixture::bare();
    let args = ["friction", "show", "--help", "--format", "json"];
    let output = fixture.run(&args, &[]);
    assert!(output.status.success(), "{}", describe(&args, &output));
    assert!(output.stderr.is_empty(), "{}", describe(&args, &output));
    assert!(
        serde_json::from_slice::<Value>(&output.stdout).is_err(),
        "help stays help: {}",
        describe(&args, &output)
    );
}

/// A closed stdout pipe in `ndjson` mode is an early exit, not a command
/// failure (spec §5): exit 0 without a Broken pipe diagnostic on stderr.
/// Existing JSON and plain output modes also preserve exit 0 on closed stdout.
#[test]
#[cfg(unix)]
fn closed_stdout_pipe_in_ndjson_mode_exits_0_silently() {
    let fixture = Fixture::workspace();
    let init = fixture.run(
        &[
            "init",
            "--non-interactive",
            "--skip-host-prerequisites",
            "--machine-name",
            "error-output-host",
            "--task-prefix",
            "EO",
        ],
        &[],
    );
    assert!(
        init.status.success(),
        "orbit init failed: {}",
        describe(&["init"], &init)
    );
    let init_task = fixture.run(
        &[
            "task",
            "add",
            "--title",
            "Example task",
            "--complexity",
            "low",
            "--json",
        ],
        &[],
    );
    assert!(
        init_task.status.success(),
        "task add failed: {}",
        describe(&["task", "add"], &init_task)
    );

    for args in [
        vec!["task", "list", "--format", "ndjson"],
        vec!["tool", "list", "--format", "ndjson"],
        vec!["tool", "list", "--format", "json"],
        vec!["tool", "list"],
    ] {
        let output = fixture.run_closed_stdout(&args, &[]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "command must exit 0 when stdout pipe is closed early: {}",
            describe(&args, &output)
        );
        assert!(
            output.stderr.is_empty(),
            "stderr must stay empty (no Broken pipe diagnostic): {}",
            describe(&args, &output)
        );
    }
}

/// `completions` streams its raw script through the same stdout contract:
/// a closed pipe is an early exit (spec §5), not a command failure.
#[test]
#[cfg(unix)]
fn completions_with_closed_stdout_exits_0_silently() {
    let fixture = Fixture::bare();
    let args = ["completions", "bash"];
    let output = fixture.run_closed_stdout(&args, &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "completions must exit 0 when stdout pipe is closed early: {}",
        describe(&args, &output)
    );
    assert!(
        output.stderr.is_empty(),
        "stderr must stay empty (no Broken pipe diagnostic): {}",
        describe(&args, &output)
    );
}

/// A non-EPIPE stdout failure for `completions` still reports and exits 1.
#[test]
#[cfg(unix)]
fn non_epipe_stdout_write_failure_for_completions_remains_a_failure() {
    let fixture = Fixture::bare();
    let args = ["completions", "bash"];
    let output = fixture.run_unwritable_stdout(&args, &[]);
    plain_failure(&args, &output, 1);
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("could not write shell completion script"),
        "the diagnostic must name the failed write: {}",
        describe(&args, &output)
    );
}

/// A command failure still reports its error and exits nonzero even when
/// stdout is a closed pipe.
#[test]
#[cfg(unix)]
fn failing_command_with_closed_stdout_preserves_failure_exit_semantics() {
    let fixture = Fixture::workspace();
    let args = ["task", "show", MISSING_TASK, "--format", "ndjson"];
    let output = fixture.run_closed_stdout(&args, &[]);
    let error = json_failure(&args, &output, 1);
    assert_eq!(error["code"], "task_not_found", "{args:?}: {error}");
}

/// Non-EPIPE stdout write or flush failures remain failures and report on stderr.
#[test]
#[cfg(unix)]
fn non_epipe_stdout_write_failure_in_ndjson_mode_remains_a_failure() {
    let fixture = Fixture::bare();
    let args = ["tool", "list", "--format", "ndjson"];
    let output = fixture.run_unwritable_stdout(&args, &[]);
    let error = json_failure(&args, &output, 1);
    assert_eq!(error["code"], "execution_failed", "{args:?}: {error}");
    let message = error["error"].as_str().unwrap_or_default();
    assert!(
        message.contains("File too large") || message.contains("os error 27"),
        "error message should report the underlying write failure: {message}"
    );
}

/// Native EACCES at the layout marker is an access denial, not a failed
/// migration. Restore permissions before the disposable fixture is removed.
#[cfg(unix)]
#[test]
fn an_unreadable_layout_marker_reports_storage_access_denied() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::workspace();
    let marker = fixture.work.join(".orbit/state/layout.version");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, "0\n").unwrap();
    let original = std::fs::metadata(&marker).unwrap().permissions();
    std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o000)).unwrap();
    let args = ["tool", "run", "orbit.task.list", "--input", "{}"];
    let output = fixture.run(&args, &[]);
    std::fs::set_permissions(&marker, original).unwrap();
    let error = json_failure(&args, &output, 1);
    assert_eq!(error["code"], "storage_access_denied", "{error}");
}

/// A tracing warning logged during a refused machine-mode command stays out of
/// stderr so stderr carries exactly one JSON error object (STD-01 R19), while
/// the JSONL log file still records the warning. Plain failures and succeeding
/// machine-mode commands still release the warning to stderr.
#[test]
fn a_warning_during_a_refused_machine_command_stays_in_the_log_and_off_stderr() {
    let fixture = Fixture::workspace();
    let config_path = fixture.work.join(".orbit/config.toml");
    let mut stored = std::fs::read_to_string(&config_path).unwrap_or_default();
    stored.push_str("\n[retention]\nruns_days = 14\n");
    std::fs::write(&config_path, &stored).expect("seed retention warning");

    let log_path = fixture.home.join(".orbit/state/logs/orbit.jsonl");
    let reset_log = || {
        let _ = std::fs::remove_file(&log_path);
    };
    let read_log_events = || -> Vec<Value> {
        let text = std::fs::read_to_string(&log_path)
            .unwrap_or_else(|err| panic!("expected JSONL log at {}: {err}", log_path.display()));
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).expect("JSONL log event"))
            .collect()
    };

    struct WarningRefusalCase<'a> {
        args: &'a [&'a str],
        env: &'a [(&'a str, &'a str)],
        expected_code: &'a str,
    }

    let tool_input = format!("{{\"id\":\"{MISSING_TASK}\",\"title\":\"x\"}}");
    let cases = [
        WarningRefusalCase {
            args: &["friction", "resolve", MISSING_FRICTION, "--json"],
            env: &[],
            expected_code: "friction_not_found",
        },
        WarningRefusalCase {
            args: &["task", "update", MISSING_TASK, "--title", "x", "--json"],
            env: &[],
            expected_code: "task_not_found",
        },
        WarningRefusalCase {
            args: &[
                "task",
                "update",
                MISSING_TASK,
                "--title",
                "x",
                "--format",
                "json",
            ],
            env: &[],
            expected_code: "task_not_found",
        },
        WarningRefusalCase {
            args: &[
                "task",
                "update",
                MISSING_TASK,
                "--title",
                "x",
                "--format",
                "ndjson",
            ],
            env: &[],
            expected_code: "task_not_found",
        },
        WarningRefusalCase {
            args: &["task", "update", MISSING_TASK, "--title", "x"],
            env: &[("ORBIT_FORMAT", "json")],
            expected_code: "task_not_found",
        },
        WarningRefusalCase {
            args: &["tool", "run", "orbit.task.update", "--input", &tool_input],
            env: &[],
            expected_code: "task_not_found",
        },
    ];
    for case in &cases {
        reset_log();
        let output = fixture.run(case.args, case.env);
        let error = json_failure(case.args, &output, 1);
        assert_eq!(
            error["code"], case.expected_code,
            "{:?} {:?}: {error}",
            case.args, case.env
        );

        let events = read_log_events();
        assert!(
            events.iter().any(|event| {
                event["level"] == "WARN" && event["fields"]["key"] == "retention.runs_days"
            }),
            "warning must still reach {}: {events:?}",
            log_path.display()
        );
    }

    // Outside machine mode the same warning still prints ahead of the plain error.
    let plain_args = ["task", "update", MISSING_TASK, "--title", "x"];
    let plain = fixture.run(&plain_args, &[]);
    assert_eq!(
        plain.status.code(),
        Some(1),
        "{}",
        describe(&plain_args, &plain)
    );
    assert!(plain.stdout.is_empty(), "{}", describe(&plain_args, &plain));
    let plain_stderr = String::from_utf8_lossy(&plain.stderr);
    assert!(
        plain_stderr.contains("retention.runs_days"),
        "plain mode must still show the warning on stderr: {plain_stderr}"
    );
    assert!(
        plain_stderr.lines().any(|line| line.starts_with("error: ")),
        "plain mode must still print the labelled error: {plain_stderr}"
    );

    // On a succeeding machine-mode command the held warning is released to stderr (STD-01 R12).
    let list_args = ["task", "list", "--json"];
    let list = fixture.run(&list_args, &[]);
    assert!(list.status.success(), "{}", describe(&list_args, &list));
    let payload: Value =
        serde_json::from_slice(&list.stdout).expect("succeeding list stdout is JSON");
    assert!(payload.is_array(), "{payload}");
    let list_stderr = String::from_utf8_lossy(&list.stderr);
    assert!(
        list_stderr.contains("retention.runs_days"),
        "a succeeding --json command releases its held warning to stderr: {list_stderr}"
    );
}

/// Even a warning logged during pre-dispatch plugin CLI discovery stays off
/// stderr when parsing ends in a JSON usage error, while remaining in the
/// JSONL log feed.
#[test]
fn a_parse_time_warning_during_a_json_usage_error_stays_in_the_log_and_off_stderr() {
    let fixture = Fixture::bare();
    std::fs::create_dir_all(fixture.home.join(".orbit/plugins")).expect("plugins dir");
    std::fs::write(fixture.home.join(".orbit/orbit.db"), b"not a sqlite db")
        .expect("corrupt host db");

    let log_path = fixture.home.join(".orbit/state/logs/orbit.jsonl");
    let args = ["--format", "json", "friction", "show", "--bogus"];
    let output = fixture.run(&args, &[]);
    let error = json_failure(&args, &output, 2);
    assert_eq!(error["code"], "usage_error", "{error}");

    let text = std::fs::read_to_string(&log_path)
        .unwrap_or_else(|err| panic!("expected JSONL log at {}: {err}", log_path.display()));
    let events: Vec<Value> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).expect("JSONL log event"))
        .collect();
    assert!(
        events
            .iter()
            .any(|event| event["level"] == "WARN" && event["target"] == "orbit.cli.plugin"),
        "parse-time plugin warning must reach {}: {events:?}",
        log_path.display()
    );
}

/// Beside a run's broker (`ORBIT_PLUGIN_BROKER` set without a diverting
/// explicit root), the run's host owns the JSONL feed and the process installs
/// stderr only. A refused machine-mode command drops its held warnings with no
/// log copy so stderr stays one JSON object (STD-01 R19) and opens no log file.
/// Plain mode, succeeding machine-mode commands, and an explicit `RUST_LOG`
/// still surface the warning on stderr without opening a log file.
#[test]
fn a_warning_during_a_refused_machine_command_beside_a_run_broker_is_dropped_with_no_log_file() {
    let fixture = Fixture::workspace();
    // Create the host/workspace stores from writable storage first so
    // observation-only reads beside a broker reach the store and load
    // `.orbit/config.toml` instead of failing on a missing `orbit.db`.
    let warm = fixture.run(&["task", "list"], &[]);
    assert!(
        warm.status.success(),
        "store warm-up failed: {}",
        describe(&["task", "list"], &warm)
    );
    let config_path = fixture.work.join(".orbit/config.toml");
    let mut stored = std::fs::read_to_string(&config_path).unwrap_or_default();
    stored.push_str("\n[retention]\nruns_days = 14\n");
    std::fs::write(&config_path, &stored).expect("seed retention warning");

    let logs_dir = fixture.home.join(".orbit/state/logs");
    let log_path = logs_dir.join("orbit.jsonl");
    let _ = std::fs::remove_dir_all(&logs_dir);

    let broker_socket = fixture.home.join("nonexistent-broker.sock");
    let broker_value = broker_socket.to_str().expect("utf-8 broker path");

    struct WarningRefusalCase<'a> {
        args: &'a [&'a str],
        env: &'a [(&'a str, &'a str)],
        expected_code: &'a str,
    }

    let cases = [
        WarningRefusalCase {
            args: &["friction", "show", MISSING_FRICTION, "--json"],
            env: &[("ORBIT_PLUGIN_BROKER", broker_value)],
            expected_code: "friction_not_found",
        },
        WarningRefusalCase {
            args: &["friction", "show", MISSING_FRICTION, "--format", "json"],
            env: &[("ORBIT_PLUGIN_BROKER", broker_value)],
            expected_code: "friction_not_found",
        },
        WarningRefusalCase {
            args: &["friction", "show", MISSING_FRICTION, "--format", "ndjson"],
            env: &[("ORBIT_PLUGIN_BROKER", broker_value)],
            expected_code: "friction_not_found",
        },
        WarningRefusalCase {
            args: &["friction", "show", MISSING_FRICTION],
            env: &[
                ("ORBIT_PLUGIN_BROKER", broker_value),
                ("ORBIT_FORMAT", "json"),
            ],
            expected_code: "friction_not_found",
        },
        WarningRefusalCase {
            args: &["task", "show", MISSING_TASK, "--json"],
            env: &[("ORBIT_PLUGIN_BROKER", broker_value)],
            expected_code: "task_not_found",
        },
    ];

    for case in &cases {
        let output = fixture.run(case.args, case.env);
        let error = json_failure(case.args, &output, 1);
        assert_eq!(
            error["code"], case.expected_code,
            "{:?} {:?}: {error}",
            case.args, case.env
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("retention.runs_days"),
            "held warning must be dropped beside a broker before the JSON error: {stderr}"
        );
        assert!(
            !log_path.exists(),
            "refused command beside a broker must not open {}: {:?}",
            log_path.display(),
            case.args
        );
        assert!(
            !logs_dir.exists(),
            "refused command beside a broker must not create {}: {:?}",
            logs_dir.display(),
            case.args
        );
    }

    // Prove the same command beside the broker actually emits the warning:
    // plain mode releases it ahead of the plain error, still without opening a log file.
    let plain_args = ["friction", "show", MISSING_FRICTION];
    let plain = fixture.run(&plain_args, &[("ORBIT_PLUGIN_BROKER", broker_value)]);
    assert_eq!(
        plain.status.code(),
        Some(1),
        "{}",
        describe(&plain_args, &plain)
    );
    assert!(plain.stdout.is_empty(), "{}", describe(&plain_args, &plain));
    let plain_stderr = String::from_utf8_lossy(&plain.stderr);
    assert!(
        plain_stderr.contains("retention.runs_days"),
        "plain mode beside a broker must still surface the warning: {plain_stderr}"
    );
    assert!(
        plain_stderr.lines().any(|line| line.starts_with("error: ")),
        "plain mode beside a broker must still print the labelled error: {plain_stderr}"
    );
    assert!(
        !logs_dir.exists(),
        "plain mode beside a broker must not create {}",
        logs_dir.display()
    );

    // An explicit valid RUST_LOG bypasses the hold even on a refused --json command.
    let rust_log_args = ["friction", "show", MISSING_FRICTION, "--json"];
    let with_rust_log = fixture.run(
        &rust_log_args,
        &[("ORBIT_PLUGIN_BROKER", broker_value), ("RUST_LOG", "warn")],
    );
    assert_eq!(
        with_rust_log.status.code(),
        Some(1),
        "{}",
        describe(&rust_log_args, &with_rust_log)
    );
    assert!(
        with_rust_log.stdout.is_empty(),
        "{}",
        describe(&rust_log_args, &with_rust_log)
    );
    let rust_log_stderr = String::from_utf8_lossy(&with_rust_log.stderr);
    assert!(
        rust_log_stderr.contains("retention.runs_days"),
        "explicit RUST_LOG beside a broker must bypass the hold: {rust_log_stderr}"
    );
    assert!(
        !logs_dir.exists(),
        "explicit RUST_LOG beside a broker must not create {}",
        logs_dir.display()
    );

    // A succeeding machine-mode command beside the broker still releases the
    // held warning to stderr without opening a log file.
    let list_args = ["task", "list", "--json"];
    let list = fixture.run(&list_args, &[("ORBIT_PLUGIN_BROKER", broker_value)]);
    assert!(list.status.success(), "{}", describe(&list_args, &list));
    let payload: Value =
        serde_json::from_slice(&list.stdout).expect("succeeding list stdout is JSON");
    assert!(payload.is_array(), "{payload}");
    let list_stderr = String::from_utf8_lossy(&list.stderr);
    assert!(
        list_stderr.contains("retention.runs_days"),
        "succeeding --json command beside a broker must release held warning: {list_stderr}"
    );
    assert!(
        !logs_dir.exists(),
        "succeeding --json command beside a broker must not create {}",
        logs_dir.display()
    );
}
