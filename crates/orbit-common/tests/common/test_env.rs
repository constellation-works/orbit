//  Shared libtest re-exec guards at their public boundary. Ignored child entry
//  points live in this area binary beside the other orbit-common cases.

const fn contended_env() -> &'static str {
    "ORBIT_COMMON_CONTENDED_ENV_TEST"
}

#[test]
fn a_nested_test_env_guard_panics_within_a_bounded_time() {
    const NESTED_ENV_GUARD_CHILD: &str = "nested_env_guard_child";
    let dir = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args([
        "--exact",
        NESTED_ENV_GUARD_CHILD,
        "--ignored",
        "--nocapture",
    ]);
    let output = orbit_common::test_env::run_child_test_within(
        &mut command,
        NESTED_ENV_GUARD_CHILD,
        dir.path(),
        Duration::from_millis(500),
        Duration::from_secs(10),
    );
    assert_child_test_passed(
        NESTED_ENV_GUARD_CHILD,
        output.status,
        &output.stdout,
        &output.stderr,
    );
}

#[test]
#[ignore = "re-executed by the nested test_env guard regression"]
fn nested_env_guard_child() {
    let _ = std::io::Write::write_all(
        &mut std::io::stdout(),
        b"attempting a nested test_env guard\n",
    );
    let _first = orbit_common::test_env::scoped([("ORBIT_COMMON_NESTED_ENV_TEST", Some("first"))]);
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _second = orbit_common::test_env::unset(["ORBIT_COMMON_NESTED_ENV_TEST"]);
    }))
    .expect_err("a nested test_env guard must panic immediately");
    let message = panic_message(panic);
    assert!(
        message.contains("only one `ScopedEnv` may be held per scope")
            && message.contains("combine variables into one `scoped` call"),
        "the nested guard panic must explain the one-guard rule: {message}"
    );
}

#[test]
fn a_test_env_guard_on_another_thread_waits_and_restores_values() {
    const CONTENDED_ENV_GUARD_CHILD: &str = "contended_env_guard_child";
    let dir = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            CONTENDED_ENV_GUARD_CHILD,
            "--ignored",
            "--nocapture",
        ])
        .env(contended_env(), "baseline");
    let output = orbit_common::test_env::run_child_test_within(
        &mut command,
        CONTENDED_ENV_GUARD_CHILD,
        dir.path(),
        Duration::from_secs(2),
        Duration::from_secs(10),
    );
    assert_child_test_passed(
        CONTENDED_ENV_GUARD_CHILD,
        output.status,
        &output.stdout,
        &output.stderr,
    );
}

#[test]
#[ignore = "re-executed by the cross-thread test_env guard regression"]
fn contended_env_guard_child() {
    let first = orbit_common::test_env::scoped([(contended_env(), Some("outer"))]);
    assert_eq!(std::env::var(contended_env()).as_deref(), Ok("outer"));

    let (attempting_tx, attempting_rx) = std::sync::mpsc::channel();
    let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
    let other = std::thread::spawn(move || {
        attempting_tx.send(()).unwrap();
        let second = orbit_common::test_env::scoped([(contended_env(), Some("inner"))]);
        assert_eq!(std::env::var(contended_env()).as_deref(), Ok("inner"));
        acquired_tx.send(()).unwrap();
        drop(second);
        assert_eq!(std::env::var(contended_env()).as_deref(), Ok("baseline"));
    });

    attempting_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the other thread should attempt to acquire its guard");
    assert!(
        matches!(
            acquired_rx.recv_timeout(Duration::from_millis(100)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ),
        "the other thread must wait while the first guard is held"
    );
    drop(first);
    acquired_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the other thread should acquire its guard after the first drops");
    other
        .join()
        .expect("the other thread should restore the baseline value");
    assert_eq!(std::env::var(contended_env()).as_deref(), Ok("baseline"));
}

#[test]
fn reexec_guard_rejects_missing_ignored_and_failed_children() {
    const CHILD: &str = "guard_child";
    const MISSING: &str = "removed_child_entry_point";
    // ORB-13911: libtest exits zero when an exact filter no longer exists.
    for (name, ignored, fail, should_pass) in [
        (CHILD, true, false, true),
        (MISSING, true, false, false),
        (CHILD, false, false, false),
        (CHILD, true, true, false),
    ] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", name, "--nocapture"]);
        if ignored {
            command.arg("--ignored");
        }
        if fail {
            command.env("ORBIT_GUARD_CHILD_FAIL", "1");
        } else {
            command.env_remove("ORBIT_GUARD_CHILD_FAIL");
        }
        let output = command.output().unwrap();
        if !fail {
            assert!(
                output.status.success(),
                "libtest's zero-test run exits zero"
            );
        }
        let result = std::panic::catch_unwind(|| {
            assert_child_test_passed(name, output.status, &output.stdout, &output.stderr);
        });
        assert_eq!(result.is_ok(), should_pass, "child selection: {name}");
        if let Err(error) = result {
            assert!(
                panic_message(error).contains(name),
                "guard must name `{name}`"
            );
        }
    }

    assert_child_test_exists(CHILD);
    let error = std::panic::catch_unwind(|| assert_child_test_exists(MISSING)).unwrap_err();
    assert!(panic_message(error).contains(MISSING));
}

#[test]
fn inherited_authority_is_removed_from_a_child_command() {
    /// Every variable `clear_inherited_authority` removed when the claimed
    /// executor's affected gate stopped passing the worker-binding marker to test
    /// processes. Fixtures that spawn `orbit` still rely on this list; the gate
    /// change must not narrow it.
    const CLEARED_AUTHORITY: &[&str] = &[
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "ORBIT_ROOT",
        "ORBIT_REGISTRY_ROOT",
        "ORBIT_WORKSPACE",
        "ORBIT_WORKSPACE_CLAIM_TOKEN",
        "ORBIT_WORKTREE_ROOT",
        "ORBIT_JOB_DIR",
        "ORBIT_ACTIVITY_DIR",
        "ORBIT_MANAGED_RUN_CONTEXT",
        "ORBIT_WORKER_CONTEXT_REQUIRED",
        "ORBIT_RUN_ID",
        "ORBIT_TASK_ID",
        "ORBIT_ACTIVE_TASK_ID",
        "ORBIT_SESSION_ID",
        "ORBIT_ACTIVITY_ID",
        "ORBIT_STEP_INDEX",
        "ORBIT_AGENT_NAME",
        "ORBIT_AGENT_MODEL",
        "ORBIT_ACTOR",
        "ORBIT_OPERATOR",
        "ORBIT_TASK_ACTOR_KIND",
        "ORBIT_ACTIVITY_TOOLS",
        "ORBIT_ACTIVITY_TOOL_POLICY",
        "ORBIT_ACTIVITY_TOOLS_DENY",
        "ORBIT_ACTIVITY_NAME",
        "ORBIT_ACTIVITY_FS_PROFILE",
        "ORBIT_ACTIVITY_DEADLINE_UNIX_MS",
        "ORBIT_PROC_ALLOWED_PROGRAMS",
        "ORBIT_PROC_PROGRAM_POLICY",
        "ORBIT_PROC_DISALLOWED_PROGRAMS",
        "ORBIT_BIN",
        "ORBIT_PLUGIN_BROKER",
    ];

    let mut command = Command::new("true");
    for name in CLEARED_AUTHORITY {
        command.env(name, "inherited");
    }
    command.env("ORBIT_SCRATCH_DIR", "kept");
    clear_inherited_authority(|name| {
        command.env_remove(name);
    });

    let envs = command
        .get_envs()
        .map(|(name, value)| (name.to_string_lossy().into_owned(), value.is_some()))
        .collect::<std::collections::BTreeMap<_, _>>();
    for name in CLEARED_AUTHORITY {
        assert_eq!(
            envs.get(*name),
            Some(&false),
            "inherited authority `{name}` must not reach a fixture's child"
        );
    }
    assert_eq!(envs.get("ORBIT_SCRATCH_DIR"), Some(&true));
}

/// ORB-14818: a large fixture that overran its deadline printed only
/// `running 1 test`, so a slow seed could not be told from a slow measured
/// section. The overrun must name the fixture, its phase and the items done.
#[test]
fn a_fixture_overrun_names_its_phase_and_progress() {
    let mut progress = FixtureProgress::with_deadline("partition", Duration::from_millis(50));
    progress.phase("seed tasks", 5_000);
    for _ in 0..3 {
        progress.advance();
    }
    std::thread::sleep(Duration::from_millis(60));
    let error = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| progress.advance()))
        .expect_err("an advance past the deadline fails the fixture");
    let message = panic_message(error);
    for expected in ["fixture `partition`", "phase `seed tasks`", "4/5000 done"] {
        assert!(message.contains(expected), "{expected:?} in {message}");
    }
}

/// ORB-15293: a golden fixture slowed by write latency on a loaded host was
/// failed by a deadline measured from its start while it still advanced. The
/// deadline bounds the gap between items, not the fixture's total.
#[test]
fn a_fixture_that_keeps_advancing_outlives_its_stall_deadline() {
    let deadline = Duration::from_secs(2);
    let mut progress = FixtureProgress::with_deadline("slow cases", deadline);
    progress.phase("cases", 30);
    let started = std::time::Instant::now();
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(100));
        progress.advance();
    }
    assert!(
        started.elapsed() > deadline,
        "the fixture outran its deadline"
    );
    progress.finish();
}

/// ORB-39585: the plugin broker canonicalizes its global root before
/// checking the socket length, so a short `TMPDIR` alias to a long directory
/// must not pass the fixture's socket budget on its spelled length alone.
/// The directly long spelling (ORB-39575) must keep falling back too.
#[cfg(unix)]
#[test]
fn short_socket_temp_dir_budgets_the_resolved_tmpdir() {
    const CHILD: &str = "short_socket_temp_dir_child";
    let work = tempfile::tempdir().unwrap();
    let mut long_target = work.path().to_path_buf();
    while long_target.as_os_str().len() < 120 {
        long_target.push("orb39585-long-tmpdir-component");
    }
    std::fs::create_dir_all(&long_target).unwrap();
    std::os::unix::fs::symlink(&long_target, work.path().join("a")).unwrap();

    // Pass native paths so a non-UTF-8 TMPDIR parent survives unchanged.
    for (mode, tmpdir) in [
        ("alias", PathBuf::from("a")),
        ("direct", long_target.clone()),
    ] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", CHILD, "--ignored", "--nocapture"])
            .env("ORBIT_SHORT_SOCKET_MODE", mode)
            .env("ORBIT_SHORT_SOCKET_WORK", work.path())
            .env("TMPDIR", &tmpdir);
        let output = run_child_test(&mut command, CHILD, work.path());
        assert_child_test_passed(CHILD, output.status, &output.stdout, &output.stderr);
    }
}

#[cfg(unix)]
#[test]
#[ignore = "re-executed by the short socket TMPDIR regression"]
fn short_socket_temp_dir_child() {
    const SUFFIX: &str = "global/state/plugin-broker/0123456789abcdef/broker.sock";
    let mode = std::env::var("ORBIT_SHORT_SOCKET_MODE").unwrap();
    let work = std::env::var_os("ORBIT_SHORT_SOCKET_WORK").unwrap();
    std::env::set_current_dir(&work).unwrap();
    let ambient = std::env::temp_dir();
    let resolved_ambient = std::fs::canonicalize(&ambient).unwrap();
    let ambient_budget = resolved_ambient.as_os_str().len() + 12 + SUFFIX.len();
    assert!(
        ambient_budget > 96,
        "precondition: the resolved TMPDIR socket budget {ambient_budget} \
         must exceed the helper bound 96 (ambient `{}`)",
        ambient.display()
    );
    let selected = orbit_common::test_env::short_socket_temp_dir(SUFFIX);
    let resolved_selected = std::fs::canonicalize(&selected)
        .unwrap_or_else(|_| panic!("selected parent `{}` must resolve", selected.display()));
    let selected_budget = resolved_selected.as_os_str().len() + 12 + SUFFIX.len();
    assert!(
        selected_budget <= 96,
        "mode={mode}: selected parent `{}` resolves to `{}` budgeting \
         {selected_budget} bytes, over the 96-byte helper bound",
        selected.display(),
        resolved_selected.display()
    );
    assert_ne!(
        std::fs::canonicalize(&selected).unwrap(),
        resolved_ambient,
        "mode={mode}: the over-budget resolved TMPDIR must not be selected"
    );
}

/// A relative `TMPDIR` alias to a short directory is stored by tempfile as
/// `current_dir().join(alias)`. From a deep working directory that absolute
/// spelling overflows `sun_path` even though the canonical target is short.
/// The selected parent must still create a `TempDir` and bind the fixture socket.
#[cfg(unix)]
#[test]
fn short_socket_temp_dir_binds_through_a_relative_alias_in_a_deep_directory() {
    const CHILD: &str = "short_socket_temp_dir_relative_alias_child";
    const SOCKET: &str = "holder.sock";
    // `sockaddr_un.sun_path` is 108 bytes on Linux and 104 on macOS, including
    // the trailing NUL. A path of this many bytes is rejected on both.
    const SUN_PATH_REJECTS_AT: usize = 108;
    let scratch = short_physical_scratch();
    let work = tempfile::tempdir().unwrap();
    // Deepen the canonical path. tempfile and the child both read `getcwd`,
    // which drops symlinks in the ambient temp directory.
    let mut deep = std::fs::canonicalize(work.path()).unwrap();
    let mut added = 0usize;
    while deep
        .join("a")
        .join(".tmpXXXXXX")
        .join(SOCKET)
        .as_os_str()
        .len()
        < SUN_PATH_REJECTS_AT
    {
        deep.push("deep-relative-tmpdir-component");
        added += 1;
        assert!(
            added < 64,
            "could not deepen {} past {SUN_PATH_REJECTS_AT} bytes",
            work.path().display()
        );
    }
    std::fs::create_dir_all(&deep).unwrap();
    std::os::unix::fs::symlink(&scratch, deep.join("a")).unwrap();

    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", CHILD, "--ignored", "--nocapture"])
        .env("ORBIT_SHORT_SOCKET_WORK", &deep)
        .env("TMPDIR", "a");
    let output = run_child_test(&mut command, CHILD, work.path());
    assert_child_test_passed(CHILD, output.status, &output.stdout, &output.stderr);
}

#[cfg(unix)]
#[test]
#[ignore = "re-executed by the relative TMPDIR socket regression"]
fn short_socket_temp_dir_relative_alias_child() {
    const SOCKET: &str = "holder.sock";
    // Same bound as `short_socket_temp_dir`.
    const HELPER_BOUND: usize = 96;
    const SUN_PATH_REJECTS_AT: usize = 108;

    let work = std::env::var_os("ORBIT_SHORT_SOCKET_WORK").unwrap();
    std::env::set_current_dir(&work).unwrap();

    let ambient = std::env::temp_dir();
    assert!(
        !ambient.is_absolute(),
        "precondition: TMPDIR `{}` stays relative",
        ambient.display()
    );
    let spelled = std::env::current_dir().unwrap().join(&ambient);
    let overflow = spelled.join(".tmpXXXXXX").join(SOCKET);
    assert!(
        overflow.as_os_str().len() >= SUN_PATH_REJECTS_AT,
        "precondition: tempfile's absolute spelling `{}` is {} bytes, under the sun_path reject point {SUN_PATH_REJECTS_AT}",
        overflow.display(),
        overflow.as_os_str().len()
    );
    let resolved = std::fs::canonicalize(&ambient).unwrap_or_else(|error| {
        panic!(
            "relative TMPDIR `{}` must resolve: {error}",
            ambient.display()
        )
    });
    let resolved_budget = resolved.as_os_str().len() + 12 + SOCKET.len();
    assert!(
        resolved_budget <= HELPER_BOUND,
        "precondition: canonical target `{}` budgets {resolved_budget}, over {HELPER_BOUND}",
        resolved.display()
    );

    let selected = orbit_common::test_env::short_socket_temp_dir(SOCKET);
    let temp = tempfile::tempdir_in(&selected)
        .unwrap_or_else(|error| panic!("TempDir in `{}`: {error}", selected.display()));
    let socket = temp.path().join(SOCKET);
    assert!(
        socket.as_os_str().len() < SUN_PATH_REJECTS_AT,
        "stored socket `{}` is {} bytes",
        socket.display(),
        socket.as_os_str().len()
    );
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap_or_else(|error| {
        panic!(
            "bind `{}` ({} bytes): {error}",
            socket.display(),
            socket.as_os_str().len()
        )
    });
}

/// A writable `/tmp` or `/var/tmp` whose canonical path can hold `holder.sock`.
#[cfg(unix)]
fn short_physical_scratch() -> PathBuf {
    const SOCKET: &str = "holder.sock";
    for candidate in ["/tmp", "/var/tmp"] {
        let dir = Path::new(candidate);
        let probe = dir.join(format!(".orbit-short-socket-probe-{}", std::process::id()));
        if std::fs::create_dir(&probe).is_err() {
            continue;
        }
        assert!(
            std::fs::remove_dir(&probe).is_ok(),
            "remove probe {}",
            probe.display()
        );
        let resolved = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if resolved.as_os_str().len() + 12 + SOCKET.len() <= 96 {
            return dir.to_path_buf();
        }
    }
    panic!("no short writable scratch directory for a relative TMPDIR alias");
}

fn panic_message(error: Box<dyn std::any::Any + Send>) -> String {
    match error.downcast::<String>() {
        Ok(message) => *message,
        Err(error) => error
            .downcast::<&str>()
            .map(|message| message.to_string())
            .unwrap(),
    }
}

#[test]
#[ignore = "re-executed by the shared child-test guard regression"]
fn guard_child() {
    assert!(
        std::env::var_os("ORBIT_GUARD_CHILD_FAIL").is_none(),
        "deliberate child failure"
    );
}

/// ORB-14926: a test process launched from a managed run's shell inherits its
/// `ORBIT_*` authority. The scrub must remove it before any test runs, and
/// leave alone what a scrubbed parent exports to a child on purpose.
#[test]
fn managed_run_env_is_absent_in_a_test_process_the_parent_exported_it_to() {
    for (expect, preset_marker) in [("absent", false), ("kept", true)] {
        let dir = tempfile::tempdir().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "env_probe_child", "--ignored", "--nocapture"])
            .env("ORBIT_ISOLATION_EXPECT", expect);
        for name in INHERITED_AUTHORITY_ENV {
            command.env(name, "exported");
        }
        if preset_marker {
            command.env(SCRUBBED_MARKER_ENV, "1");
        } else {
            command.env_remove(SCRUBBED_MARKER_ENV);
        }
        let output = run_child_test(&mut command, "env_probe_child", dir.path());
        assert_child_test_passed(
            "env_probe_child",
            output.status,
            &output.stdout,
            &output.stderr,
        );
    }
}

#[test]
#[ignore = "re-executed by the managed-run environment regression"]
fn env_probe_child() {
    let expect = std::env::var("ORBIT_ISOLATION_EXPECT").unwrap();
    for name in INHERITED_AUTHORITY_ENV {
        assert_eq!(
            std::env::var_os(name).is_some(),
            expect == "kept",
            "`{name}` must be {expect} in a test process"
        );
    }
    for name in MANAGED_RUN_ENV {
        assert!(
            INHERITED_AUTHORITY_ENV.contains(name),
            "`{name}` unscrubbed"
        );
    }
}

#[test]
fn genuine_child_skip_notice_is_relayed_and_deliberate_notice_is_filtered() {
    const RELAY_PARENT: &str = "genuine_skip_relay_parent_child";
    for mode in ["unfiltered", "filtered"] {
        let dir = tempfile::tempdir().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", RELAY_PARENT, "--ignored", "--nocapture"])
            .env("ORBIT_TEST_SKIP_RELAY_MODE", mode);
        let output = run_child_test(&mut command, RELAY_PARENT, dir.path());
        orbit_common::test_env::assert_child_test_passed_filtering(
            RELAY_PARENT,
            output.status,
            &output.stdout,
            &output.stderr,
            |line| !line.starts_with("SKIP:"),
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        let relayed: Vec<&str> = stderr
            .lines()
            .filter(|line| line.starts_with("SKIP:"))
            .collect();
        let expected = if mode == "unfiltered" {
            vec![
                "SKIP: deliberate negative-control skip",
                "SKIP: genuine host coverage gap",
            ]
        } else {
            vec!["SKIP: genuine host coverage gap"]
        };
        assert_eq!(relayed, expected, "mode={mode}, stderr:\n{stderr}");
    }
}

#[test]
#[ignore = "re-executed by the child SKIP relay and filter regression"]
fn genuine_skip_relay_parent_child() {
    const SKIP_CHILD: &str = "genuine_skip_notice_child";
    let mode = std::env::var("ORBIT_TEST_SKIP_RELAY_MODE").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", SKIP_CHILD, "--ignored", "--nocapture"]);
    let output = run_child_test(&mut command, SKIP_CHILD, dir.path());
    if mode == "unfiltered" {
        assert_child_test_passed(SKIP_CHILD, output.status, &output.stdout, &output.stderr);
    } else {
        orbit_common::test_env::assert_child_test_passed_filtering(
            SKIP_CHILD,
            output.status,
            &output.stdout,
            &output.stderr,
            |line| line != "SKIP: deliberate negative-control skip",
        );
    }
}

#[test]
#[ignore = "re-executed by the child SKIP relay and filter regression"]
fn genuine_skip_notice_child() {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "SKIP: deliberate negative-control skip");
    let _ = writeln!(std::io::stderr(), "SKIP: genuine host coverage gap");
}

#[test]
fn git_feature_deferral_notice_uses_test_note_prefix_and_names_context() {
    let notice = orbit_common::test_env::git_feature_deferral_notice(
        "git version 2.43.0",
        "proc_spawn_lockdown::direct_git_config_and_remote_reads_remain_available",
        "config get",
        "exit status and output of [\"config\", \"get\", \"remote.origin.url\"]",
    );
    assert!(
        notice.starts_with(orbit_types::workflow::GIT_FEATURE_NOTE_PREFIX),
        "{notice}"
    );
    assert!(orbit_types::workflow::is_git_feature_note(&notice));
    assert!(!orbit_types::workflow::is_git_feature_note(
        "test-note: unrelated diagnostic"
    ));
    assert!(
        !notice.starts_with(orbit_types::workflow::HOST_TEST_DEFERRED_PREFIX)
            && !notice.starts_with("SKIP:")
            && !notice.starts_with("skipping:")
            && !notice.starts_with("skipping "),
        "git-feature diagnostic must not collide with sandbox deferral prefixes: {notice}"
    );
    for expected in [
        "git version 2.43.0",
        "lacks config get",
        "proc_spawn_lockdown::direct_git_config_and_remote_reads_remain_available",
        "exit status and output of [\"config\", \"get\", \"remote.origin.url\"] skipped",
    ] {
        assert!(
            notice.contains(expected),
            "missing `{expected}` in {notice}"
        );
    }
}
