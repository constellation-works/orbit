use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::build_sandbox::supervise::{BuildLog, run};
use crate::build_sandbox::{BuildPhaseEnd, BuildPhaseNetwork, BuildPhaseRequest, BuildSandboxSpec};

#[cfg(target_os = "linux")]
const REQUIRE_LANDLOCK_RULESET_ENV: &str = "ORBIT_REQUIRE_LANDLOCK_RULESET";

#[cfg(target_os = "linux")]
const FETCH_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

#[cfg(target_os = "linux")]
const FETCH_PROBE_OUTPUT_LIMIT: usize = 64 * 1024;

fn request<'a>(
    build_dir: &'a Path,
    timeout: Duration,
    cap: u64,
    env: &'a [(String, String)],
) -> BuildPhaseRequest<'a> {
    BuildPhaseRequest {
        sandbox: BuildSandboxSpec {
            build_dir,
            readable: &[],
            home: None,
            network: BuildPhaseNetwork::None,
        },
        argv: &[],
        env,
        cwd: build_dir,
        timeout,
        build_dir_cap_bytes: cap,
    }
}

fn shell(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    command
}

fn path_env() -> Vec<(String, String)> {
    vec![("PATH".to_string(), "/usr/bin:/bin".to_string())]
}

#[cfg(unix)]
fn process_is_gone(pid: i32) -> bool {
    // SAFETY: signal 0 only checks for existence.
    unsafe { libc::kill(pid, 0) != 0 }
}

/// A phase that outlives its timeout is killed with everything in its
/// process group, including a background child it started.
#[cfg(unix)]
/// Unit admission: security invariant at the pre-namespace seam. The public
/// Linux build wrapper puts the child in a pid namespace, so its recorded
/// PID cannot certify host process-group reaping.
#[test]
fn a_timed_out_phase_takes_its_process_group_with_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Exercise a spaced path even when the caller's TMPDIR has no spaces; the
    // shell starts in `build_dir` and must write a relative filename instead of
    // interpolating a path into shell syntax.
    let build_dir = dir.path().join("spaced build dir");
    std::fs::create_dir(&build_dir).expect("spaced build dir");
    let pid_file: PathBuf = build_dir.join("background.pid");
    let env = path_env();
    let mut log = BuildLog::default();
    let started = Instant::now();
    let end = run(
        shell("sleep 30 & echo $! > background.pid; echo started; wait"),
        (),
        &request(&build_dir, Duration::from_millis(500), u64::MAX, &env),
        &mut log,
    )
    .expect("run");
    assert_eq!(end, BuildPhaseEnd::TimedOut);
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the timeout must bound the phase"
    );
    let background: i32 = std::fs::read_to_string(&pid_file)
        .expect("pid")
        .trim()
        .parse()
        .expect("pid number");
    assert!(
        process_is_gone(background),
        "a background child of a timed-out phase must not survive it"
    );
    assert!(String::from_utf8_lossy(&log.render()).contains("started"));
}

/// Writing past the build-directory cap kills the phase.
#[cfg(unix)]
#[test]
fn a_phase_that_outgrows_the_build_directory_cap_is_killed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let env = path_env();
    let mut log = BuildLog::default();
    let end = run(
        shell("head -c 8192 /dev/zero > big; sleep 30"),
        (),
        &request(dir.path(), Duration::from_secs(20), 4096, &env),
        &mut log,
    )
    .expect("run");
    assert_eq!(end, BuildPhaseEnd::BuildDirCapExceeded);
}

/// A phase that crosses the cap and exits before the first polling tick is
/// still refused; the cap cannot be evaded by a short write.
#[cfg(unix)]
#[test]
fn a_fast_phase_cannot_exit_with_an_oversized_build_directory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let env = path_env();
    let mut log = BuildLog::default();
    let end = run(
        shell("head -c 8192 /dev/zero > big"),
        (),
        &request(dir.path(), Duration::from_secs(20), 4096, &env),
        &mut log,
    )
    .expect("run");
    assert_eq!(end, BuildPhaseEnd::BuildDirCapExceeded);
}

/// A build cannot hide over-cap data behind directory permissions, either
/// while running or when it exits between size polls.
#[cfg(unix)]
#[test]
fn unreadable_build_content_fails_closed_during_and_after_a_phase() {
    use crate::build_sandbox::supervise::tree_exceeds;
    use std::os::unix::fs::PermissionsExt;

    let missing = tempfile::tempdir().expect("build dir");
    assert!(
        !tree_exceeds(&missing.path().join("deleted"), 0),
        "a path that no longer exists must not refuse a phase"
    );

    for tail in ["", "; sleep 30"] {
        let dir = tempfile::tempdir().expect("build dir");
        let hidden = dir.path().join("hidden");
        let env = path_env();
        let mut log = BuildLog::default();
        let end = run(
            shell(&format!(
                "mkdir hidden && head -c 8192 /dev/zero > hidden/big && chmod 000 hidden{tail}"
            )),
            (),
            &request(dir.path(), Duration::from_secs(20), 4096, &env),
            &mut log,
        );
        let read_error = std::fs::read_dir(&hidden).err().map(|error| error.kind());
        // Restore access before any assertions so TempDir can remove the data.
        std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o700))
            .expect("restore hidden directory permissions");
        // Root can read mode-000 directories; on ordinary hosts verify the
        // fixture actually reaches the permission-denied traversal path.
        // SAFETY: geteuid only reads the current process's effective uid.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(read_error, Some(std::io::ErrorKind::PermissionDenied));
        }
        assert!(std::fs::metadata(hidden.join("big")).expect("data").len() > 4096);
        assert_eq!(
            end.expect("run"),
            BuildPhaseEnd::BuildDirCapExceeded,
            "unreadable build content must refuse the phase (tail: {tail:?})"
        );
    }
}

/// Supervision preserves the child's exit status, including a signal with
/// no numeric exit code.
/// Unit admission: platform-kernel behavior at the pre-sandbox process seam;
/// the public sandbox boundary requires host-specific sandbox availability.
#[cfg(unix)]
#[test]
fn a_phase_reports_exit_codes_and_signals() {
    let dir = tempfile::tempdir().expect("build dir");
    let env = path_env();
    for (script, expected) in [
        ("exit 0", BuildPhaseEnd::Exited(0)),
        ("exit 23", BuildPhaseEnd::Exited(23)),
        ("kill -TERM $$", BuildPhaseEnd::Signaled(libc::SIGTERM)),
    ] {
        let mut log = BuildLog::default();
        let end = run(
            shell(script),
            (),
            &request(dir.path(), Duration::from_secs(20), u64::MAX, &env),
            &mut log,
        )
        .expect("run");
        assert_eq!(end, expected, "{script}");
    }
}

/// Both streams and successive phases contribute to the same cap, without
/// stopping a phase when the log fills. Joining the workers keeps all bytes
/// written before exit, including a fast phase's last output.
/// Unit admission: platform-kernel pipe draining and cross-phase capture at
/// the pre-sandbox seam, independent of host sandbox availability.
#[cfg(unix)]
#[test]
fn phase_output_shares_one_capped_log_across_streams_and_phases() {
    let dir = tempfile::tempdir().expect("build dir");
    let env = path_env();
    let mut log = BuildLog::with_cap(100);
    log.note("before");
    for byte in ['A', 'B'] {
        let end = run(
            shell(&format!(
                "head -c 1024 /dev/zero | tr '\\000' {byte}; \
                 head -c 1024 /dev/zero | tr '\\000' {byte} >&2"
            )),
            (),
            &request(dir.path(), Duration::from_secs(20), u64::MAX, &env),
            &mut log,
        )
        .expect("run");
        assert_eq!(end, BuildPhaseEnd::Exited(0));
    }
    let mut expected = b"[orbit] before\n".to_vec();
    let elided = expected.len() + 4 * 1024 - 100;
    expected.resize(50, b'A');
    expected.extend_from_slice(b"\n[orbit] ");
    expected.extend_from_slice(format!("… {elided} bytes of build output elided …\n").as_bytes());
    expected.extend_from_slice(&[b'B'; 50]);
    assert_eq!(log.render(), expected);

    // A build phase that fails to spawn keeps the build-sandbox diagnostic and
    // OS error without echoing command arguments.
    let secret = "build-spawn-secret-9e2a4c1b";
    let mut missing = Command::new("/orbit/nonexistent/build-wrapper");
    missing.arg(secret);
    let error = run(
        missing,
        (),
        &request(dir.path(), Duration::from_secs(20), u64::MAX, &env),
        &mut BuildLog::default(),
    )
    .expect_err("a missing build wrapper must fail to start")
    .to_string();
    assert!(
        error.contains("failed to start the build sandbox"),
        "build phase spawn failure must retain build-sandbox wording: {error}"
    );
    assert!(
        error.contains("No such file or directory") || error.contains("os error 2"),
        "build phase spawn failure must retain OS error detail: {error}"
    );
    assert!(
        !error.contains(secret),
        "build phase spawn failure must not echo command secrets: {error}"
    );
}

#[cfg(target_os = "linux")]
fn fetch_ruleset_skip_reason(abi: i64, bash_exists: bool) -> Option<String> {
    if abi < crate::NETWORK_LANDLOCK_ABI {
        return Some(format!(
            "Landlock ABI {abi} is below the required ABI {}; network Landlock is \
             unavailable or disabled on this kernel",
            crate::NETWORK_LANDLOCK_ABI
        ));
    }
    if !bash_exists {
        return Some("/bin/bash is missing; required for /dev/tcp fetch control".to_string());
    }
    None
}

#[cfg(target_os = "linux")]
fn fetch_ruleset_ready(
    abi: i64,
    bash_exists: bool,
    required: bool,
    out: &mut impl std::io::Write,
) -> Result<bool, String> {
    let Some(detail) = fetch_ruleset_skip_reason(abi, bash_exists) else {
        return Ok(true);
    };
    if required {
        return Err(format!("{REQUIRE_LANDLOCK_RULESET_ENV}=1: {detail}"));
    }
    let _ = writeln!(
        out,
        "SKIP: fetch ruleset regression: {detail}; set \
         {REQUIRE_LANDLOCK_RULESET_ENV}=1 to fail instead of skipping"
    );
    Ok(false)
}

/// The `fetch` ruleset refuses outbound TCP connections to any port other
/// than 443 (and all TCP binds), keeping non-443 loopback and LAN services
/// out of reach on Linux while still permitting TCP port 443.
#[cfg(target_os = "linux")]
/// Unit admission: security invariant at the private TCP-only ruleset seam.
/// The public fetch path also confines files and namespaces; the exported
/// plugin network boundary only exposes deny-all TCP.
#[test]
fn the_fetch_ruleset_refuses_tcp_to_any_port_but_443() {
    // Verify visible skip notices and required-mode failure deterministically
    // without leaking synthetic `SKIP:` lines onto stderr.
    let mut skip_buf = Vec::new();
    assert_eq!(
        fetch_ruleset_ready(crate::NETWORK_LANDLOCK_ABI - 1, true, false, &mut skip_buf),
        Ok(false)
    );
    let abi_notice = String::from_utf8(skip_buf).expect("utf8 abi notice");
    assert!(
        abi_notice.starts_with("SKIP: fetch ruleset regression:")
            && abi_notice.contains("Landlock ABI"),
        "{abi_notice}"
    );
    let mut bash_buf = Vec::new();
    assert_eq!(
        fetch_ruleset_ready(crate::NETWORK_LANDLOCK_ABI, false, false, &mut bash_buf),
        Ok(false)
    );
    let bash_notice = String::from_utf8(bash_buf).expect("utf8 bash notice");
    assert!(
        bash_notice.starts_with("SKIP: fetch ruleset regression:")
            && bash_notice.contains("/bin/bash"),
        "{bash_notice}"
    );
    let abi_err = fetch_ruleset_ready(crate::NETWORK_LANDLOCK_ABI - 1, true, true, &mut Vec::new())
        .expect_err("required mode must fail when Landlock ABI is below NETWORK_LANDLOCK_ABI");
    assert!(
        abi_err.contains(REQUIRE_LANDLOCK_RULESET_ENV) && abi_err.contains("Landlock ABI"),
        "{abi_err}"
    );
    let bash_err = fetch_ruleset_ready(crate::NETWORK_LANDLOCK_ABI, false, true, &mut Vec::new())
        .expect_err("required mode must fail when /bin/bash is missing");
    assert!(
        bash_err.contains(REQUIRE_LANDLOCK_RULESET_ENV) && bash_err.contains("/bin/bash"),
        "{bash_err}"
    );

    let required = std::env::var(REQUIRE_LANDLOCK_RULESET_ENV).as_deref() == Ok("1");
    let ready = fetch_ruleset_ready(
        crate::linux_landlock::abi_version(),
        Path::new("/bin/bash").exists(),
        required,
        &mut std::io::stderr(),
    )
    .unwrap_or_else(|detail| panic!("{detail}"));
    if !ready {
        return;
    }

    let run_probe = |command: &mut Command, deadline: Duration| {
        orbit_common::process::run_bounded_capped(command, deadline, FETCH_PROBE_OUTPUT_LIMIT)
    };

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    let port = listener.local_addr().expect("addr").port();
    let connect = |confined: bool| {
        let mut command = Command::new("/bin/bash");
        command.args(["-c", &format!("exec 3<>/dev/tcp/127.0.0.1/{port}")]);
        let _ruleset = confined.then(|| {
            crate::linux_landlock::restrict_child_tcp_connect_to_port(&mut command, 443)
                .expect("ruleset")
        });
        run_probe(&mut command, FETCH_PROBE_TIMEOUT)
            .expect("bounded bash probe")
            .status
            .success()
    };
    assert!(
        connect(false),
        "the unconfined control must reach the listener"
    );
    assert!(
        !connect(true),
        "a fetch phase must not reach a TCP port other than 443"
    );

    // Deterministic timeout handling: a stalled child run through the same
    // bounded helper times out promptly and leaves its process group reaped.
    let timeout_dir = tempfile::tempdir().expect("timeout tempdir");
    let pid_file = timeout_dir.path().join("stalled.pid");
    let mut stalled = Command::new("/bin/bash");
    stalled
        .current_dir(timeout_dir.path())
        .args(["-c", "echo $$ > stalled.pid; exec sleep 30"]);
    let started = Instant::now();
    let timeout_err = run_probe(&mut stalled, Duration::from_millis(400))
        .expect_err("a stalled fetch probe child must time out");
    assert!(
        matches!(timeout_err, orbit_common::OrbitError::ProcessTimeout { .. }),
        "expected ProcessTimeout, got {timeout_err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "timeout handling must complete promptly"
    );
    if let Ok(text) = std::fs::read_to_string(&pid_file)
        && let Ok(pid) = text.trim().parse::<i32>()
    {
        assert!(
            process_is_gone(pid),
            "a timed-out probe child must be reaped"
        );
    }
}
