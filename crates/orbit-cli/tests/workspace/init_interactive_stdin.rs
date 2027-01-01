//! Binary coverage for interactive `orbit init` when stdin is a pipe or closed.
//!
//! The hang this guards is an *open* descriptor that never delivers data
//! (F2026-09-114): closed stdin was already handled. These tests drive the
//! real `orbit` binary so the bound sits at process stdin, not the in-memory
//! `BufRead` seam.

#![allow(missing_docs)]
#![cfg(unix)]
// Fixtures use expect/unwrap for concise failure diagnostics.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use orbit_common::test_env;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
use tempfile::{TempDir, tempdir};

/// Bounds every spawned `orbit init`. A first start on a loaded host can take
/// several seconds, and an open silent stdin adds the prompt's own 2 s limit,
/// so a slow start must finish inside this. A command that never ends is
/// killed at the deadline and its test fails.
const INIT_DEADLINE: Duration = Duration::from_secs(60);

const CLOSED_STDIN_PROMPT: &str = "stdin closed before an interactive prompt was answered";

const LINE_TOO_LONG_MESSAGE: &str = "stdin interactive prompt answer is too long";

struct IsolatedHome {
    _temp: TempDir,
    home: PathBuf,
    work: PathBuf,
    empty_path: PathBuf,
}

impl IsolatedHome {
    fn new() -> Self {
        let temp = tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let work = temp.path().join("work");
        let empty_path = temp.path().join("empty-path");
        fs::create_dir_all(&home).expect("create home");
        fs::create_dir_all(&empty_path).expect("create empty PATH");
        crate::git_repo::init(&work);
        Self {
            _temp: temp,
            home,
            work,
            empty_path,
        }
    }
}

fn orbit_init(home: &Path, work: &Path, path: &Path) -> Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("orbit"));
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(work)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("PATH", path)
        .env_remove("ORBIT_HOME")
        .arg("init");
    command
}

fn wait_with_deadline(child: &mut Child, deadline: Duration) -> Option<ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return Some(status);
        }
        if start.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn read_stdio(child: &mut Child) -> (String, String) {
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_string(&mut stdout);
    }
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    (stdout, stderr)
}

fn combined_output(stdout: &str, stderr: &str) -> String {
    format!("{stdout}{stderr}")
}

fn names_identity_flags(output: &str) -> bool {
    output.contains("--task-prefix")
        && output.contains("--machine-name")
        && output.contains("--non-interactive")
}

/// Fresh `orbit init` with no identity flags and no crew-backed CLI on PATH
/// asks nothing about crews and hits the host-name prompt first; the crew
/// prompts (`StdinPrompter`) share the same guarded read, so a silent open
/// pipe covers both.
fn silent_open_stdin_pipe_exits_instead_of_hanging() {
    let fixture = IsolatedHome::new();
    let mut child = orbit_init(&fixture.home, &fixture.work, &fixture.empty_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn orbit init");
    let child_stdin = child.stdin.take().expect("piped stdin stays open");

    let status = wait_with_deadline(&mut child, INIT_DEADLINE)
        .unwrap_or_else(|| panic!("orbit init blocked on an open silent stdin until killed"));
    drop(child_stdin);

    let (stdout, stderr) = read_stdio(&mut child);
    let output = combined_output(&stdout, &stderr);
    assert!(
        !status.success(),
        "silent stdin must fail\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        names_identity_flags(&output),
        "expected flags in the error, got stdout={stdout:?} stderr={stderr:?}"
    );
}

fn drip_writing_without_newline_expires_one_prompt_budget() {
    let fixture = IsolatedHome::new();
    let mut child = orbit_init(&fixture.home, &fixture.work, &fixture.empty_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn orbit init");
    let mut stdin = child.stdin.take().expect("piped stdin");
    let writer = std::thread::spawn(move || {
        loop {
            if stdin.write_all(b"x").is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    });

    let status = wait_with_deadline(&mut child, INIT_DEADLINE)
        .unwrap_or_else(|| panic!("partial input extended the prompt budget until killed"));
    writer.join().expect("writer thread");
    let (stdout, stderr) = read_stdio(&mut child);
    let output = combined_output(&stdout, &stderr);
    assert!(!status.success(), "drip input must fail: {output}");
    assert!(names_identity_flags(&output), "{output}");
}

fn invalid_piped_machine_name_is_asked_again_before_the_root_is_seeded() {
    let fixture = IsolatedHome::new();
    let mut child = orbit_init(&fixture.home, &fixture.work, &fixture.empty_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn orbit init");

    {
        let mut stdin = child.stdin.take().expect("piped stdin");
        // The first machine name is path-like, so the registry rejects it and
        // the prompt asks again; the second answer names the machine.
        stdin
            .write_all(b"dk/server\npipe-host\nZZ\n")
            .expect("write interactive answers");
    }

    let status = wait_with_deadline(&mut child, INIT_DEADLINE)
        .unwrap_or_else(|| panic!("orbit init with a rejected machine name did not finish"));
    let (stdout, stderr) = read_stdio(&mut child);
    assert!(
        status.success(),
        "a retried machine name must complete init\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let config = fs::read_to_string(fixture.home.join(".orbit").join("config.toml"))
        .expect("config.toml after interactive init");
    assert!(config.contains("name = \"pipe-host\""), "{config}");
    assert!(!config.contains("dk/server"), "{config}");
}

fn oversized_unterminated_pipe_answer_is_rejected() {
    let fixture = IsolatedHome::new();
    let mut child = orbit_init(&fixture.home, &fixture.work, &fixture.empty_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn orbit init");
    let mut stdin = child.stdin.take().expect("piped stdin");
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&vec![b'x'; 65 * 1024]);
    });

    let status = wait_with_deadline(&mut child, INIT_DEADLINE)
        .unwrap_or_else(|| panic!("oversized input blocked orbit init until killed"));
    writer.join().expect("writer thread");
    let (stdout, stderr) = read_stdio(&mut child);
    let output = combined_output(&stdout, &stderr);
    assert!(!status.success(), "oversized input must fail: {output}");
    assert!(output.contains(LINE_TOO_LONG_MESSAGE), "{output}");
}

fn closed_stdin_names_both_identity_flags_and_the_prefix_format() {
    let fixture = IsolatedHome::new();
    let mut child = orbit_init(&fixture.home, &fixture.work, &fixture.empty_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn orbit init");

    let status = wait_with_deadline(&mut child, INIT_DEADLINE)
        .unwrap_or_else(|| panic!("orbit init < /dev/null blocked until killed"));
    let (stdout, stderr) = read_stdio(&mut child);
    let output = combined_output(&stdout, &stderr);
    assert!(
        !status.success(),
        "closed stdin must fail\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    // Fresh-identity remedy: both flags, the prefix format, and --non-interactive
    // for the crew prompts. `--non-interactive` alone is not enough here.
    assert!(
        output.contains(CLOSED_STDIN_PROMPT)
            && names_identity_flags(&output)
            && output.contains("2-5 uppercase ASCII letters"),
        "closed stdin must name both identity flags and the prefix format, got stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        !fixture.home.join(".orbit").exists(),
        "closed stdin must leave the target root untouched (no .generation* or config.toml)"
    );
}

fn assert_dir_empty(root: &Path, context: &str) {
    let entries = fs::read_dir(root)
        .expect("read empty target root")
        .map(|entry| entry.expect("dir entry").file_name())
        .collect::<Vec<_>>();
    assert!(
        entries.is_empty(),
        "{context}: expected empty root {}, found {entries:?}",
        root.display()
    );
}

/// Regression check for pre-write `orbit init` failures in an already-existing
/// empty `--root`: closed stdin (both identity and crew prompts) and
/// `--non-interactive` missing identity flags must leave zero entries — no
/// `.generation*` files or directories and no `config.toml`.
fn pre_write_failures_leave_empty_root_clean() {
    let fixture = IsolatedHome::new();
    let empty_root = fixture._temp.path().join("empty-root");
    fs::create_dir_all(&empty_root).expect("create empty root");
    let root_arg = empty_root.to_str().expect("utf-8 root");

    let stub_path = fixture._temp.path().join("stub-bin");
    fs::create_dir_all(&stub_path).expect("create stub PATH");
    let stub_claude = stub_path.join("claude");
    fs::write(&stub_claude, "#!/bin/sh\nexit 0\n").expect("write stub claude");
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&stub_claude).expect("stat stub").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&stub_claude, perms).expect("chmod stub");
    }

    for (label, path, extra_args) in [
        (
            "closed stdin at identity prompt",
            &fixture.empty_path,
            &[][..],
        ),
        ("closed stdin at crew prompt", &stub_path, &[][..]),
        (
            "--non-interactive missing both flags",
            &fixture.empty_path,
            &["--non-interactive"][..],
        ),
        (
            "--non-interactive missing --task-prefix",
            &fixture.empty_path,
            &["--non-interactive", "--machine-name", "box"][..],
        ),
        (
            "--non-interactive missing --machine-name",
            &fixture.empty_path,
            &["--non-interactive", "--task-prefix", "ZZ"][..],
        ),
    ] {
        let mut child = orbit_init(&fixture.home, &fixture.work, path)
            .args(["--root", root_arg])
            .args(extra_args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|err| panic!("{label}: spawn failed: {err}"));
        let status = wait_with_deadline(&mut child, INIT_DEADLINE)
            .unwrap_or_else(|| panic!("{label}: orbit init did not finish"));
        let (stdout, stderr) = read_stdio(&mut child);
        assert!(
            !status.success(),
            "{label}: expected failure\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert_dir_empty(&empty_root, label);
    }
    assert!(
        !fixture.home.join(".orbit").exists(),
        "pre-write failures under --root must also leave HOME/.orbit untouched"
    );
}

fn piped_machine_name_and_task_prefix_still_complete_interactive_init() {
    let fixture = IsolatedHome::new();
    let mut child = orbit_init(&fixture.home, &fixture.work, &fixture.empty_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn orbit init");

    {
        let mut stdin = child.stdin.take().expect("piped stdin");
        // PATH has no provider CLIs, so no crew prompt runs [ORB-12719]; the
        // first answers are the identity prompts.
        stdin
            .write_all(b"pipe-host\nZZ\n")
            .expect("write interactive answers");
    }

    let status = wait_with_deadline(&mut child, INIT_DEADLINE)
        .unwrap_or_else(|| panic!("orbit init with a delivering pipe did not finish"));
    let (stdout, stderr) = read_stdio(&mut child);
    assert!(
        status.success(),
        "piped answers must complete init\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let config = fs::read_to_string(fixture.home.join(".orbit").join("config.toml"))
        .expect("config.toml after interactive init");
    assert!(config.contains("[machine]"), "{config}");
    assert!(config.contains("name = \"pipe-host\""), "{config}");
    assert!(config.contains("task_prefix = \"ZZ\""), "{config}");
}

#[test]
fn interactive_init_reports_only_crew_backed_agent_clis() {
    use std::os::unix::fs::PermissionsExt;

    for claude_present in [false, true] {
        let fixture = IsolatedHome::new();
        let programs: &[&str] = if claude_present {
            &["ollama", "claude"]
        } else {
            &["ollama"]
        };
        for program in programs {
            let path = fixture.empty_path.join(program);
            fs::write(&path, b"#!/bin/sh\nexit 0\n").expect("write fixture executable");
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))
                .expect("make fixture executable");
        }
        let mut child = orbit_init(&fixture.home, &fixture.work, &fixture.empty_path)
            .args([
                "--skip-host-prerequisites",
                "--machine-name",
                "detection-host",
                "--task-prefix",
                "ZZ",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start interactive init");
        let mut input = child.stdin.take().expect("piped stdin");
        if claude_present {
            input.write_all(b"\n").expect("accept recommended crew");
        }
        drop(input);
        let status = wait_with_deadline(&mut child, INIT_DEADLINE)
            .expect("interactive agent detection must finish");
        let (stdout, stderr) = read_stdio(&mut child);
        assert!(status.success(), "stdout={stdout} stderr={stderr}");
        let (_, detection) = stderr
            .split_once("Detected agents:\n")
            .unwrap_or_else(|| panic!("{stderr}"));
        let (agents, next_prompt) = detection
            .split_once("\n\n")
            .unwrap_or_else(|| panic!("{stderr}"));
        let expected = if claude_present { "found" } else { "not found" };
        let claude = agents
            .lines()
            .find_map(|line| line.trim().strip_prefix("Claude CLI"));
        assert_eq!(claude.map(str::trim), Some(expected), "{agents}");
        assert!(!agents.to_ascii_lowercase().contains("ollama"), "{agents}");
        if claude_present {
            assert!(
                next_prompt.contains("Use this default crew?"),
                "{next_prompt}"
            );
        } else {
            assert!(
                next_prompt.contains("No agent CLI Orbit ships a crew for was found"),
                "{next_prompt}"
            );
        }
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn host_prerequisites_only_reports_noop_without_initializing() {
    let fixture = IsolatedHome::new();
    let output = orbit_init(&fixture.home, &fixture.work, &fixture.empty_path)
        .args(["--host-prerequisites-only", "--non-interactive"])
        .stdin(Stdio::null())
        .output()
        .expect("run host prerequisites command");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(output.stdout.is_empty());
    let expected = format!(
        "Linux sandbox preparation is a no-op on {}; this host has no Linux sandbox prerequisites to prepare.",
        std::env::consts::OS
    );
    assert!(stderr.lines().any(|line| line == expected), "{stderr}");
    assert!(!fixture.home.join(".orbit").exists());
    assert!(!fixture.work.join(".orbit").exists());
}

/// Test fixtures initialize under an isolated HOME on machines whose sandbox
/// state they must not change. The opt-out completes init without the
/// privileged preparation path, and the installer entry point honors it too.
// Linux: init alone prepares Bubblewrap/AppArmor; both opt-outs must avoid privileged host changes.
#[cfg(target_os = "linux")]
#[test]
fn skipped_host_prerequisites_complete_init_without_preparing_the_host() {
    let fixture = IsolatedHome::new();
    let output = orbit_init(&fixture.home, &fixture.work, &fixture.empty_path)
        .args([
            "--non-interactive",
            "--machine-name",
            "skip-host",
            "--task-prefix",
            "SKP",
        ])
        .env("ORBIT_SKIP_HOST_PREREQUISITES", "1")
        .stdin(Stdio::null())
        .output()
        .expect("run orbit init");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "init must complete: {stderr}");
    assert!(stderr.contains("host preparation skipped"), "{stderr}");
    assert!(
        fixture.home.join(".orbit").join("config.toml").is_file(),
        "init must still seed the global root"
    );

    let output = orbit_init(&fixture.home, &fixture.work, &fixture.empty_path)
        .args(["--host-prerequisites-only", "--skip-host-prerequisites"])
        .env_remove("ORBIT_SKIP_HOST_PREREQUISITES")
        .stdin(Stdio::null())
        .output()
        .expect("run installer entry point");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("host preparation skipped"), "{stderr}");
}

#[test]
fn init_stdin_contracts_0() {
    for (name, check) in [
        (
            "silent_open_stdin_pipe_exits_instead_of_hanging",
            silent_open_stdin_pipe_exits_instead_of_hanging as fn(),
        ),
        (
            "drip_writing_without_newline_expires_one_prompt_budget",
            drip_writing_without_newline_expires_one_prompt_budget as fn(),
        ),
        (
            "invalid_piped_machine_name_is_asked_again_before_the_root_is_seeded",
            invalid_piped_machine_name_is_asked_again_before_the_root_is_seeded as fn(),
        ),
        (
            "oversized_unterminated_pipe_answer_is_rejected",
            oversized_unterminated_pipe_answer_is_rejected as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}

#[test]
fn init_stdin_contracts_1() {
    for (name, check) in [
        (
            "closed_stdin_names_both_identity_flags_and_the_prefix_format",
            closed_stdin_names_both_identity_flags_and_the_prefix_format as fn(),
        ),
        (
            "pre_write_failures_leave_empty_root_clean",
            pre_write_failures_leave_empty_root_clean as fn(),
        ),
        (
            "piped_machine_name_and_task_prefix_still_complete_interactive_init",
            piped_machine_name_and_task_prefix_still_complete_interactive_init as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}
