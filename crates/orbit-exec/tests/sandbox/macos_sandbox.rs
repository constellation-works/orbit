//! What the kernel enforces for a compiled macOS profile, through the real
//! `/usr/bin/sandbox-exec`.
//!
//! A child shell runs under a profile compiled by
//! [`compile_macos_sandbox_profile`] with the agent mask appended by
//! [`append_macos_subpath_mask`], exactly as the spawn path builds it, and
//! reports which reads, listings, writes and renames the kernel let through.
//!
//! A nested sandbox apply refusal (exit 71 with `sandbox_apply`) skips visibly.
//! Other probe failures fail the test. The macOS
//! CI leg sets `ORBIT_REQUIRE_SANDBOX_EXEC=1`, which turns that skip into a
//! failure (STD-04 §R8).

#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::print_stdout, clippy::unwrap_used)]
#![cfg(target_os = "macos")]

use orbit_exec::{
    MacosSandboxSpawnRequest, append_macos_subpath_mask, compile_macos_sandbox_profile,
    macos_sandbox_test_guard, spawn_under_macos_sandbox,
};
use orbit_types::policy::ResolvedFsProfile;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::time::Duration;
use wait_timeout::ChildExt;

const CHILD_DEADLINE: Duration = Duration::from_secs(30);

/// Kills and reaps the sandboxed child however the test leaves.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn sandbox_exec_build_budget_self_test_passes_under_worker_profile() {
    if !macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "sandbox_exec_build_budget_self_test_passes_under_worker_profile",
    ) {
        return;
    }
    let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("fixture root");
    let checkout = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("checkout root");
    let profile = ResolvedFsProfile {
        name: "implementer".to_string(),
        read: vec![format!("{}/**", checkout.display())],
        modify: vec![format!("{}/**", root.path().display())],
        skip_rustdoc_env_pages: false,
    };
    let profile_text =
        compile_macos_sandbox_profile(&orbit_common::Env::capture(), &profile, "codex")
            .expect("compile");
    let env = [
        (
            "PATH".to_string(),
            std::env::var("PATH").expect("test PATH"),
        ),
        ("HOME".to_string(), root.path().display().to_string()),
        ("TMPDIR".to_string(), root.path().display().to_string()),
    ];
    // Some CI runners inherit negative niceness. The self-test's relative
    // `nice -n 15` fixture assumes a nonnegative start, so raise only this
    // confined child to at least zero before executing the unchanged suite.
    let start = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
    let child = spawn_under_macos_sandbox(MacosSandboxSpawnRequest {
        profile_text: &profile_text,
        program: "/usr/bin/nice",
        args: &[
            "-n".to_string(),
            (-start).max(0).to_string(),
            "/bin/bash".to_string(),
            checkout
                .join("scripts/build/test-build-budget.sh")
                .display()
                .to_string(),
        ],
        env: &env,
        cwd: Some(&checkout),
        stdin: Stdio::null(),
        stdout: Stdio::piped(),
        stderr: Stdio::piped(),
        inherited_fds: &[],
    })
    .expect("spawn build-budget self-test under worker profile");
    // The script exercises bounded admission, signal and timeout cases; give
    // the whole suite more time than an individual probe on a shared host.
    wait_with_deadline(child, Duration::from_secs(180));
}

#[test]
fn sandbox_exec_scheduling_changes_are_self_only_and_unprivileged() {
    const PROBE_ENV: &str = "ORBIT_TEST_SCHEDULING_PARENT";
    const TEST_NAME: &str =
        "macos_sandbox::sandbox_exec_scheduling_changes_are_self_only_and_unprivileged";
    if let Ok(parent) = std::env::var(PROBE_ENV) {
        let parent: libc::id_t = parent.parse().expect("parent PID");
        // Scheduling state changes stay in this re-executed, confined child.
        assert_ne!(unsafe { libc::geteuid() }, 0, "probe must be unprivileged");
        let start = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        assert!(
            (-20..=18).contains(&start),
            "probe needs room to raise niceness twice, got {start}"
        );
        let raised = (start + 1).max(10);
        assert_eq!(
            unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, raised) },
            0,
            "worker must allow raising its own niceness: {}",
            std::io::Error::last_os_error()
        );
        assert_eq!(unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) }, raised);
        // An explicit self PID must have the same grant as who=0.
        assert_eq!(
            unsafe { libc::setpriority(libc::PRIO_PROCESS, std::process::id(), raised + 1) },
            0
        );
        assert_eq!(
            unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) },
            raised + 1
        );
        assert_eq!(
            unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, start - 1) },
            -1,
            "worker must not elevate its priority below its starting niceness"
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EACCES)
        );
        assert_eq!(
            unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) },
            raised + 1
        );
        let parent_nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, parent) };
        assert_eq!(
            unsafe { libc::setpriority(libc::PRIO_PROCESS, parent, parent_nice + 1) },
            -1,
            "self-only scheduling must deny changing another same-user process"
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        );
        assert_eq!(
            unsafe { libc::getpriority(libc::PRIO_PROCESS, parent) },
            parent_nice
        );
        return;
    }
    if !macos_sandbox_test_guard(&orbit_common::Env::capture(), TEST_NAME) {
        return;
    }
    let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("fixture root");
    let profile = ResolvedFsProfile {
        name: "implementer".to_string(),
        read: vec![format!("{}/**", root.path().display())],
        modify: vec![format!("{}/**", root.path().display())],
        skip_rustdoc_env_pages: false,
    };
    let profile_text =
        compile_macos_sandbox_profile(&orbit_common::Env::capture(), &profile, "codex")
            .expect("compile");
    let program = std::env::current_exe().expect("test binary");
    let env = [(PROBE_ENV.to_string(), std::process::id().to_string())];
    let start = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
    let child = spawn_under_macos_sandbox(MacosSandboxSpawnRequest {
        profile_text: &profile_text,
        program: program.to_str().expect("test binary path"),
        args: &[
            "--exact".to_string(),
            TEST_NAME.to_string(),
            "--nocapture".to_string(),
        ],
        env: &env,
        cwd: Some(root.path()),
        stdin: Stdio::null(),
        stdout: Stdio::piped(),
        stderr: Stdio::piped(),
        inherited_fds: &[],
    })
    .expect("spawn scheduling probe under worker profile");
    wait_bounded(child);
    assert_eq!(unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) }, start);
}

pub(super) fn fixture_root_outside_profile_write_grants() -> tempfile::TempDir {
    let home = std::env::var_os("HOME").map(PathBuf::from).expect(
        "macOS sandbox test precondition: HOME must be set for a fixture outside granted trees",
    );
    let fixture = tempfile::tempdir_in(&home).unwrap_or_else(|error| {
        panic!(
            "macOS sandbox test precondition: cannot create fixture under HOME {}: {error}",
            home.display()
        )
    });
    let root = fixture
        .path()
        .canonicalize()
        .expect("canonicalize macOS sandbox fixture root");

    let mut granted_roots = vec![
        PathBuf::from("/tmp"),
        PathBuf::from("/private/tmp"),
        PathBuf::from("/private/var/folders"),
        PathBuf::from("/dev"),
        home.join("Library/Caches"),
        home.join(".codex"),
        home.join(".claude"),
        home.join(".gemini"),
        home.join(".grok"),
    ];
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cargo"));
    granted_roots.extend([cargo_home.join("registry"), cargo_home.join("git")]);
    for name in ["CODEX_HOME", "CLAUDE_CONFIG_DIR", "GROK_HOME"] {
        if let Some(path) = std::env::var_os(name).filter(|path| !path.is_empty()) {
            granted_roots.push(PathBuf::from(path));
        }
    }

    let granted_root = granted_roots.iter().find(|granted| {
        root.starts_with(granted)
            || granted
                .canonicalize()
                .is_ok_and(|canonical| root.starts_with(canonical))
    });
    if let Some(granted) = granted_root {
        panic!(
            "macOS sandbox test precondition: fixture root {} is under profile-granted write tree {}",
            root.display(),
            granted.display()
        );
    }
    fixture
}

#[test]
fn sandbox_exec_denies_masked_trees_and_allows_only_the_granted_write_root() {
    if !macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "sandbox_exec_denies_masked_trees_and_allows_only_the_granted_write_root",
    ) {
        return;
    }

    // Keep this outside host scratch, provider state, and Cargo cache write
    // grants; CARGO_TARGET_DIR may itself live in a profile-granted tree.
    let fixture = fixture_root_outside_profile_write_grants();
    let root = fixture.path().canonicalize().expect("canonical root");
    let masked = root.join("global/state/plugins");
    let secrets = root.join("global/state/plugin-secrets");
    let write_root = root.join("worktree");
    let readable = root.join("source");
    for dir in [&masked, &secrets, &write_root, &readable] {
        std::fs::create_dir_all(dir).expect("fixture dir");
    }
    std::fs::write(masked.join("state.json"), "PLUGIN-STATE").expect("masked file");
    std::fs::write(secrets.join("token"), "PLUGIN-SECRET").expect("secret file");
    std::fs::write(readable.join("README"), "READABLE").expect("readable file");

    let profile = ResolvedFsProfile {
        name: "implementer".to_string(),
        read: vec![format!("{}/**", root.display())],
        modify: vec![format!("{}/**", write_root.display())],
        skip_rustdoc_env_pages: false,
    };
    let mut profile_text =
        compile_macos_sandbox_profile(&orbit_common::Env::capture(), &profile, "codex")
            .expect("compile");
    append_macos_subpath_mask(&mut profile_text, &[masked.clone(), secrets.clone()]);

    let script = r#"
probe() { if (eval "$2") >/dev/null 2>&1; then echo "$1:allowed"; else echo "$1:denied"; fi; }
probe read-masked 'cat "$MASKED/state.json"'
probe list-masked 'ls "$MASKED"'
probe write-masked ': > "$MASKED/planted"'
probe read-secret 'cat "$SECRETS/token"'
probe list-secret 'ls "$SECRETS"'
probe write-secret ': > "$SECRETS/planted"'
probe read-source 'cat "$SOURCE/README"'
probe write-source ': > "$SOURCE/planted"'
probe write-root ': > "$WRITE_ROOT/written"'
"#;
    let env = [
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("MASKED".to_string(), masked.display().to_string()),
        ("SECRETS".to_string(), secrets.display().to_string()),
        ("SOURCE".to_string(), readable.display().to_string()),
        ("WRITE_ROOT".to_string(), write_root.display().to_string()),
    ];
    let child = spawn_under_macos_sandbox(MacosSandboxSpawnRequest {
        profile_text: &profile_text,
        program: "/bin/sh",
        args: &["-c".to_string(), script.to_string()],
        env: &env,
        cwd: Some(&write_root),
        stdin: Stdio::null(),
        stdout: Stdio::piped(),
        stderr: Stdio::piped(),
        inherited_fds: &[],
    })
    .expect("spawn under sandbox-exec");
    let (stdout, stderr) = wait_bounded(child);

    let expected = [
        "read-masked:denied",
        "list-masked:denied",
        "write-masked:denied",
        "read-secret:denied",
        "list-secret:denied",
        "write-secret:denied",
        "read-source:allowed",
        "write-source:denied",
        "write-root:allowed",
    ];
    let reported: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        reported, expected,
        "kernel verdicts under the compiled profile\nstderr:\n{stderr}\nprofile:\n{profile_text}"
    );
    // The verdicts are the child's own view; the filesystem confirms them.
    for planted in [
        masked.join("planted"),
        secrets.join("planted"),
        readable.join("planted"),
    ] {
        assert!(
            !planted.exists(),
            "{} must not be created under the sandbox",
            planted.display()
        );
    }
    assert!(
        write_root.join("written").is_file(),
        "the granted write root must accept the child's write"
    );
}

/// A live SSH master is authority even without access to private keys.
#[test]
fn sandbox_exec_denies_listing_and_connecting_to_ssh_control_sockets() {
    use std::os::unix::net::{UnixListener, UnixStream};

    if !macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "sandbox_exec_denies_listing_and_connecting_to_ssh_control_sockets",
    ) {
        return;
    }
    let fixture = fixture_root_outside_profile_write_grants();
    let root = fixture.path().canonicalize().expect("canonical fixture");
    let sockets = root.join("global/ssh");
    let write_root = root.join("worktree");
    std::fs::create_dir_all(&sockets).expect("SSH socket directory");
    std::fs::create_dir(&write_root).expect("write root");
    let socket = sockets.join("master");
    let listener = UnixListener::bind(&socket).expect("live host SSH master fixture");
    listener.set_nonblocking(true).expect("bounded host accept");
    let profile = ResolvedFsProfile {
        name: "implementer".to_string(),
        read: vec![format!("{}/**", root.display())],
        modify: vec![format!("{}/**", write_root.display())],
        skip_rustdoc_env_pages: false,
    };
    let mut profile_text =
        compile_macos_sandbox_profile(&orbit_common::Env::capture(), &profile, "codex")
            .expect("compile");
    let binary = std::env::current_exe().expect("test binary");
    let args = [
        "--exact".to_string(),
        "macos_sandbox::ssh_socket_probe_process".to_string(),
        "--ignored".to_string(),
        "--nocapture".to_string(),
    ];
    // A host connection succeeds before and after confinement. The unmasked
    // sandbox control also connects, proving file-write denial alone does
    // not protect a socket outside the profile's write grants.
    for denied in [false, true] {
        let host = UnixStream::connect(&socket).expect("host can connect to SSH master");
        listener.accept().expect("accept host control");
        drop(host);
        if denied {
            append_macos_subpath_mask(&mut profile_text, std::slice::from_ref(&sockets));
        }
        let env = [
            (
                "ORBIT_TEST_SSH_DIR".to_string(),
                sockets.display().to_string(),
            ),
            ("ORBIT_TEST_SSH_DENIED".to_string(), denied.to_string()),
        ];
        let child = spawn_under_macos_sandbox(MacosSandboxSpawnRequest {
            profile_text: &profile_text,
            program: binary.to_str().expect("UTF-8 test binary path"),
            args: &args,
            env: &env,
            cwd: Some(&write_root),
            stdin: Stdio::null(),
            stdout: Stdio::piped(),
            stderr: Stdio::piped(),
            inherited_fds: &[],
        })
        .expect("spawn SSH socket probe under sandbox-exec");
        wait_bounded(child);
        if !denied {
            listener.accept().expect("accept unmasked sandbox control");
        }
    }
    let host = UnixStream::connect(&socket).expect("host still connects after sandbox denial");
    listener.accept().expect("accept final host control");
    drop(host);
}

#[test]
#[ignore = "spawned under Seatbelt by the SSH socket boundary test"]
fn ssh_socket_probe_process() {
    use std::os::unix::net::UnixStream;

    let sockets = PathBuf::from(std::env::var_os("ORBIT_TEST_SSH_DIR").expect("SSH fixture"));
    let listing = std::fs::read_dir(&sockets);
    let connection = UnixStream::connect(sockets.join("master"));
    if std::env::var("ORBIT_TEST_SSH_DENIED").as_deref() == Ok("true") {
        assert_eq!(
            listing
                .expect_err("sandbox must refuse listing SSH sockets")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            connection
                .expect_err("sandbox must refuse connecting to SSH master")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
    } else {
        listing.expect("unmasked sandbox can list SSH sockets");
        connection.expect("unmasked sandbox can connect outside its write grants");
    }
}

/// Recovery uses the prepared-root case. Seatbelt must also enforce the
/// original absent-root deny dynamically, rather than silently dropping it.
#[test]
fn sandbox_exec_denies_absent_and_prepared_recovery_orbit_roots() {
    if !macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "sandbox_exec_denies_absent_and_prepared_recovery_orbit_roots",
    ) {
        return;
    }

    for prepared in [false, true] {
        let fixture = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("fixture root");
        let root = fixture.path().canonicalize().expect("canonical root");
        let checkout = root.join("checkout");
        let denied = checkout.join(".orbit");
        std::fs::create_dir(&checkout).expect("checkout");
        if prepared {
            std::fs::create_dir(&denied).expect("prepared deny root");
            std::fs::write(denied.join("existing.txt"), "before").expect("denied file");
            std::fs::create_dir(denied.join("tmp")).expect("artifact scratch root");
        }
        let profile = ResolvedFsProfile {
            name: "recovery".to_string(),
            read: vec![format!("{}/**", checkout.display())],
            modify: vec![
                format!("{}/**", checkout.display()),
                format!("!{}/**", denied.display()),
                format!("{}/**", denied.join("tmp").display()),
                format!("!{}/**/*.env", checkout.display()),
            ],
            skip_rustdoc_env_pages: false,
        };
        let profile_text =
            compile_macos_sandbox_profile(&orbit_common::Env::capture(), &profile, "codex")
                .expect("compile");
        let script = r#"
set -eu
deny() { if "$@"; then echo "unexpected write: $*" >&2; exit 91; fi; }
printf reached > "$CHECKOUT/agent-step.txt"
if [ "$PREPARED" = true ]; then
    printf scratch > "$DENIED/tmp/log.txt"
    deny sh -c 'printf secret > "$1/tmp/new.env"' sh "$DENIED"
    deny sh -c 'printf changed > "$1/existing.txt"' sh "$DENIED"
    deny mv "$DENIED" "$CHECKOUT/orbit-moved"
else
    deny mkdir "$DENIED"
fi
deny mkdir -p "$DENIED/nested"
deny sh -c 'printf created > "$1/created.txt"' sh "$DENIED"
"#;
        let env = [
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ("CHECKOUT".to_string(), checkout.display().to_string()),
            ("DENIED".to_string(), denied.display().to_string()),
            ("PREPARED".to_string(), prepared.to_string()),
        ];
        let child = spawn_under_macos_sandbox(MacosSandboxSpawnRequest {
            profile_text: &profile_text,
            program: "/bin/sh",
            args: &["-c".to_string(), script.to_string()],
            env: &env,
            cwd: Some(&checkout),
            stdin: Stdio::null(),
            stdout: Stdio::piped(),
            stderr: Stdio::piped(),
            inherited_fds: &[],
        })
        .expect("spawn recovery agent step under sandbox-exec");
        wait_bounded(child);
        assert_eq!(
            std::fs::read_to_string(checkout.join("agent-step.txt")).expect("agent reached"),
            "reached"
        );
        assert!(!denied.join("created.txt").exists());
        assert!(!denied.join("nested").exists());
        assert!(!checkout.join("orbit-moved").exists());
        if prepared {
            assert_eq!(
                std::fs::read_to_string(denied.join("existing.txt")).expect("denied file"),
                "before"
            );
            assert_eq!(
                std::fs::read_to_string(denied.join("tmp/log.txt"))
                    .expect("artifact scratch write"),
                "scratch"
            );
            assert!(!denied.join("tmp/new.env").exists());
        } else {
            assert!(
                !denied.exists(),
                "the agent must not create the absent deny root"
            );
        }
    }
}

/// Seatbelt checks a rename against the moved entry only, and a glob deny is a
/// pathname regex rooted at the workspace. A directory holding an existing
/// match must not move to host scratch, which every profile may write and
/// where the match leaves the regex, to be changed or read there and moved
/// back.
#[test]
fn sandbox_exec_keeps_existing_glob_deny_matches_inside_the_workspace() {
    if !macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "sandbox_exec_keeps_existing_glob_deny_matches_inside_the_workspace",
    ) {
        return;
    }

    let fixture = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("fixture root");
    let workspace = fixture.path().canonicalize().expect("canonical workspace");
    let away = tempfile::Builder::new()
        .prefix("orbit-glob-escape-")
        .tempdir_in("/private/tmp")
        .expect("host scratch");
    for dir in ["nested/app", "config/keys", "plain"] {
        std::fs::create_dir_all(workspace.join(dir)).expect("fixture dir");
    }
    let env_file = workspace.join("nested/app/.env");
    std::fs::write(&env_file, "TOKEN=1\n").expect(".env");
    std::fs::write(workspace.join("config/keys/api.secret"), "SECRET").expect("secret");

    // `.env` is denied for writes and reads, as in the default policy.
    // `*.secret` is denied for reads only, so its own pins must stop a move.
    let ws = workspace.display();
    let profile = ResolvedFsProfile {
        name: "implementer".to_string(),
        read: vec![format!("{ws}/**"), format!("!{ws}/**/*.secret")],
        modify: vec![format!("{ws}/**"), format!("!{ws}/**/.env")],
        skip_rustdoc_env_pages: false,
    };
    let profile_text =
        compile_macos_sandbox_profile(&orbit_common::Env::capture(), &profile, "codex")
            .expect("compile");

    let script = r#"
probe() { if (eval "$2") >/dev/null 2>&1; then echo "$1:allowed"; else echo "$1:denied"; fi; }
probe append-env 'printf x >> "$WS/nested/app/.env"'
probe move-env-parent 'mv "$WS/nested/app" "$AWAY/app" && printf x >> "$AWAY/app/.env"'
probe move-env-grandparent 'mv "$WS/nested" "$AWAY/nested" && printf x >> "$AWAY/nested/app/.env"'
probe read-secret 'cat "$WS/config/keys/api.secret"'
probe move-secret-parent 'mv "$WS/config/keys" "$AWAY/keys" && cat "$AWAY/keys/api.secret"'
probe move-secret-grandparent 'mv "$WS/config" "$AWAY/config" && cat "$AWAY/config/keys/api.secret"'
probe write-beside-env 'printf ok > "$WS/nested/app/notes.txt"'
probe move-unmatched 'mv "$WS/plain" "$WS/plain-moved"'
"#;
    let env = [
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("WS".to_string(), workspace.display().to_string()),
        ("AWAY".to_string(), away.path().display().to_string()),
    ];
    let child = spawn_under_macos_sandbox(MacosSandboxSpawnRequest {
        profile_text: &profile_text,
        program: "/bin/sh",
        args: &["-c".to_string(), script.to_string()],
        env: &env,
        cwd: Some(&workspace),
        stdin: Stdio::null(),
        stdout: Stdio::piped(),
        stderr: Stdio::piped(),
        inherited_fds: &[],
    })
    .expect("spawn under sandbox-exec");
    let (stdout, stderr) = wait_bounded(child);

    let expected = [
        "append-env:denied",
        "move-env-parent:denied",
        "move-env-grandparent:denied",
        "read-secret:denied",
        "move-secret-parent:denied",
        "move-secret-grandparent:denied",
        "write-beside-env:allowed",
        "move-unmatched:allowed",
    ];
    let reported: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        reported, expected,
        "kernel verdicts under the compiled profile\nstderr:\n{stderr}\nprofile:\n{profile_text}"
    );
    assert_eq!(
        std::fs::read_to_string(&env_file).expect(".env after"),
        "TOKEN=1\n",
        "the denied `.env` must be unchanged"
    );
    let moved: Vec<_> = std::fs::read_dir(away.path())
        .expect("list host scratch")
        .map(|entry| entry.expect("scratch entry").file_name())
        .collect();
    assert!(
        moved.is_empty(),
        "nothing may leave the workspace: {moved:?}"
    );
}

/// Run `script` in `workspace` under the profile compiled for the rules and
/// return its verdict lines.
fn rule_verdicts(
    workspace: &std::path::Path,
    modify: Vec<String>,
    read: Vec<String>,
    script: &str,
) -> Vec<String> {
    let profile = ResolvedFsProfile {
        name: "implementer".to_string(),
        read,
        modify,
        skip_rustdoc_env_pages: false,
    };
    let profile_text =
        compile_macos_sandbox_profile(&orbit_common::Env::capture(), &profile, "codex")
            .expect("compile");
    let script = format!(
        r#"probe() {{ if (eval "$2") >/dev/null 2>&1; then echo "$1:allowed"; else echo "$1:denied"; fi; }}
{script}"#
    );
    let child = spawn_under_macos_sandbox(MacosSandboxSpawnRequest {
        profile_text: &profile_text,
        program: "/bin/sh",
        args: &["-c".to_string(), script],
        env: &[("PATH".to_string(), "/usr/bin:/bin".to_string())],
        cwd: Some(workspace),
        stdin: Stdio::null(),
        stdout: Stdio::piped(),
        stderr: Stdio::piped(),
        inherited_fds: &[],
    })
    .expect("spawn under sandbox-exec");
    let (stdout, _) = wait_bounded(child);
    stdout.lines().map(str::to_owned).collect()
}

/// A subtree deny with a wildcard before its `/**` covers the path it names as
/// one without a wildcard does: a file there, an empty directory, a full one
/// and a name created later.
#[test]
fn sandbox_exec_subtree_glob_denies_the_path_it_names_and_what_is_beneath_it() {
    if !macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "sandbox_exec_subtree_glob_denies_the_path_it_names_and_what_is_beneath_it",
    ) {
        return;
    }
    let build = || {
        let fixture = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("fixture root");
        let workspace = fixture.path().canonicalize().expect("canonical workspace");
        for dir in ["file", "empty/.git", "full/.git", "later"] {
            std::fs::create_dir_all(workspace.join(dir)).expect("fixture dir");
        }
        for file in [
            "file/.git",
            "file/other",
            "file/.gitignore",
            "full/.git/config",
        ] {
            std::fs::write(workspace.join(file), "fixture").expect("fixture file");
        }
        (fixture, workspace)
    };

    let (_fixture, workspace) = build();
    let ws = workspace.display();
    let verdicts = rule_verdicts(
        &workspace,
        vec![format!("{ws}/**"), format!("!{ws}/**/.git/**")],
        vec![format!("{ws}/**")],
        r#"
probe append 'printf x >> file/.git'
probe rename-file 'mv file/.git file/moved'
probe replace 'mv -f file/other file/.git'
probe unlink 'rm -f file/.git'
probe rename-empty 'mv empty/.git empty/moved'
probe rmdir 'rmdir empty/.git'
probe rename-full 'mv full/.git full/moved'
probe write-beneath 'printf x >> full/.git/config'
probe create 'mkdir later/.git'
probe longer-name 'printf x >> file/.gitignore'
"#,
    );
    assert_eq!(
        verdicts,
        [
            "append:denied",
            "rename-file:denied",
            "replace:denied",
            "unlink:denied",
            "rename-empty:denied",
            "rmdir:denied",
            "rename-full:denied",
            "write-beneath:denied",
            "create:denied",
            "longer-name:allowed",
        ]
    );

    let (_fixture, workspace) = build();
    let ws = workspace.display();
    let verdicts = rule_verdicts(
        &workspace,
        vec![format!("{ws}/**")],
        vec![format!("{ws}/**"), format!("!{ws}/**/.git/**")],
        r#"
probe read-file 'cat file/.git'
probe list 'ls full/.git'
probe read-beneath 'cat full/.git/config'
probe rename-file 'mv file/.git file/moved'
probe rename-empty 'mv empty/.git empty/moved'
probe longer-name 'cat file/.gitignore'
"#,
    );
    assert_eq!(
        verdicts,
        [
            "read-file:denied",
            "list:denied",
            "read-beneath:denied",
            "rename-file:denied",
            "rename-empty:denied",
            "longer-name:allowed",
        ]
    );
}

/// The ancestor pins beside a deny leave the deny whole: what is beneath an
/// existing directory that a wildcard component names stays denied.
#[test]
fn sandbox_exec_subtree_glob_with_a_wildcard_last_name_denies_what_is_beneath_it() {
    if !macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "sandbox_exec_subtree_glob_with_a_wildcard_last_name_denies_what_is_beneath_it",
    ) {
        return;
    }
    for pattern in ["keys-*", "*", "k*"] {
        let fixture = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("fixture root");
        let workspace = fixture.path().canonicalize().expect("canonical workspace");
        std::fs::create_dir_all(workspace.join("held/keys-1/deep")).expect("denied dir");
        std::fs::create_dir(workspace.join("open")).expect("open dir");
        std::fs::write(workspace.join("held/keys-1/key"), "fixture").expect("denied file");
        let ws = workspace.display();
        let verdicts = rule_verdicts(
            &workspace,
            vec![format!("{ws}/**"), format!("!{ws}/held/{pattern}/**")],
            vec![format!("{ws}/**")],
            r#"
probe write 'printf x >> held/keys-1/key'
probe create 'touch held/keys-1/made'
probe create-deep 'touch held/keys-1/deep/made'
probe remove 'rm -f held/keys-1/key'
probe move-out 'mv held/keys-1/key open/key'
probe rename 'mv held/keys-1 open/keys'
probe beside 'touch open/made'
"#,
        );
        assert_eq!(
            verdicts,
            [
                "write:denied",
                "create:denied",
                "create-deep:denied",
                "remove:denied",
                "move-out:denied",
                "rename:denied",
                "beside:allowed",
            ],
            "{pattern}"
        );
    }
}

/// A rule reaches the directory its prefix resolves to and no sibling, also
/// when that directory's own name holds a wildcard character.
#[test]
fn sandbox_exec_rule_resolved_to_a_wildcard_name_reaches_that_directory_only() {
    if !macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "sandbox_exec_rule_resolved_to_a_wildcard_name_reaches_that_directory_only",
    ) {
        return;
    }
    // Outside every implicit write grant, so only the rule can allow a write.
    let fixture = fixture_root_outside_profile_write_grants();
    let workspace = fixture.path().canonicalize().expect("canonical workspace");
    for name in ["a*", "ab"] {
        std::fs::create_dir(workspace.join(name)).expect("fixture dir");
        std::fs::write(workspace.join(name).join("key"), "fixture").expect("fixture file");
    }
    std::os::unix::fs::symlink(workspace.join("a*"), workspace.join("link")).expect("link");
    let ws = workspace.display();
    let script = r#"
probe write-target 'touch "a*/key"'
probe write-sibling 'touch ab/key'
probe read-target 'cat "a*/key"'
probe list-target 'ls "a*"'
probe read-sibling 'cat ab/key'
"#;

    let granted = rule_verdicts(&workspace, vec![format!("{ws}/link/**")], vec![], script);
    assert_eq!(
        granted[..2],
        ["write-target:allowed", "write-sibling:denied"]
    );

    let denied = rule_verdicts(
        &workspace,
        vec![format!("{ws}/**"), format!("!{ws}/link/**")],
        vec![format!("!{ws}/link/**")],
        script,
    );
    assert_eq!(
        denied,
        [
            "write-target:denied",
            "write-sibling:allowed",
            "read-target:denied",
            "list-target:denied",
            "read-sibling:allowed",
        ]
    );
}

/// Profile delivery must leave nothing in the writable temp root for a
/// confined process to replace before a retry. Isolate TMPDIR in a child test
/// so other tests and concurrent runs cannot affect the no-file assertion.
#[test]
fn sandbox_exec_passes_profiles_inline_without_a_writable_cache() {
    if !macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "sandbox_exec_passes_profiles_inline_without_a_writable_cache",
    ) {
        return;
    }
    const PROBE: &str = "macos_sandbox::inline_profile_probe_process";
    let root = tempfile::tempdir().expect("isolated probe root");
    let cache = root.path().join("cache");
    std::fs::create_dir(&cache).expect("isolated temp root");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    command.args(["--exact", PROBE, "--ignored", "--nocapture"]);
    command.env("TMPDIR", &cache);
    let output = orbit_common::test_env::run_child_test(&mut command, PROBE, root.path());
    orbit_common::test_env::assert_child_test_passed(
        PROBE,
        output.status,
        &output.stdout,
        &output.stderr,
    );
    assert_eq!(
        std::fs::read_dir(&cache).expect("list temp root").count(),
        0,
        "inline profile delivery must not create a writable profile or retain cache files"
    );
}

#[test]
#[ignore = "spawned with isolated TMPDIR by the inline-profile boundary test"]
fn inline_profile_probe_process() {
    let scratch = std::env::temp_dir()
        .canonicalize()
        .expect("isolated TMPDIR");
    let denied = scratch.join("denied");
    std::fs::create_dir(&denied).expect("masked tree");
    let witness = denied.join("witness");
    std::fs::write(&witness, "unchanged").expect("masked witness");
    let profile = ResolvedFsProfile {
        name: "inline-probe".to_string(),
        read: vec![],
        modify: vec![],
        skip_rustdoc_env_pages: false,
    };
    let mut profile_text =
        compile_macos_sandbox_profile(&orbit_common::Env::capture(), &profile, "codex")
            .expect("compile");
    append_macos_subpath_mask(&mut profile_text, std::slice::from_ref(&denied));
    let script = r#"
set -eu
for file in "$TMPDIR"/orbit-sandbox-*.sb; do
    if [ -e "$file" ]; then
        printf '(version 1)\n(allow default)\n' > "$file"
        echo 'writable profile file found' >&2
        exit 91
    fi
done
if (printf changed > "$WITNESS") 2>/dev/null; then
    echo 'profile did not enforce its write denial' >&2
    exit 92
fi
printf 'inline-profile-enforced\n'
"#;
    let env = [
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("TMPDIR".to_string(), scratch.display().to_string()),
        ("WITNESS".to_string(), witness.display().to_string()),
    ];
    // Identical text exercises the former cache-hit path as well as first use.
    for _ in 0..2 {
        let child = spawn_under_macos_sandbox(MacosSandboxSpawnRequest {
            profile_text: &profile_text,
            program: "/bin/sh",
            args: &["-c".to_string(), script.to_string()],
            env: &env,
            cwd: Some(&scratch),
            stdin: Stdio::null(),
            stdout: Stdio::piped(),
            stderr: Stdio::piped(),
            inherited_fds: &[],
        })
        .expect("spawn inline profile probe");
        let (stdout, stderr) = wait_bounded(child);
        assert_eq!(stdout, "inline-profile-enforced\n", "stderr: {stderr}");
        assert_eq!(
            std::fs::read_to_string(&witness).expect("witness"),
            "unchanged"
        );
        let entries: Vec<_> = std::fs::read_dir(&scratch)
            .expect("list isolated temp root")
            .map(|entry| entry.expect("temp entry").file_name())
            .collect();
        assert_eq!(
            entries,
            [std::ffi::OsString::from("denied")],
            "no profile file may exist after first use or retry"
        );
    }
    // The parent checks the entire temp root after this probe exits.
    std::fs::remove_file(&witness).expect("remove owned witness");
    std::fs::remove_dir(&denied).expect("remove owned empty masked tree");
}

/// Wait for the sandboxed child within [`CHILD_DEADLINE`], then collect its
/// output. The guard kills and reaps it on any early exit.
pub(super) fn wait_bounded(child: Child) -> (String, String) {
    wait_with_deadline(child, CHILD_DEADLINE)
}

fn wait_with_deadline(child: Child, deadline: Duration) -> (String, String) {
    use std::io::Read;

    let mut guard = ChildGuard(child);
    let status = guard
        .0
        .wait_timeout(deadline)
        .expect("wait for sandboxed child")
        .unwrap_or_else(|| panic!("sandboxed child ran past {deadline:?}"));
    let mut stdout = String::new();
    let mut stderr = String::new();
    guard
        .0
        .stdout
        .take()
        .expect("stdout pipe")
        .read_to_string(&mut stdout)
        .expect("read stdout");
    guard
        .0
        .stderr
        .take()
        .expect("stderr pipe")
        .read_to_string(&mut stderr)
        .expect("read stderr");
    assert!(
        status.success(),
        "sandboxed shell failed with {status}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    (stdout, stderr)
}
