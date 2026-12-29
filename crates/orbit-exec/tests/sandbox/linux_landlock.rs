#![allow(missing_docs)]
// Fixture setup uses unwrap/expect for readability; `println!` reports a skip
// on a kernel that cannot enforce the ruleset at all.
#![allow(clippy::expect_used, clippy::print_stdout, clippy::unwrap_used)]
#![cfg(target_os = "linux")]

//! Kernel-level behavior of the explicit Landlock boundary used by plugin backends.

use orbit_common::OrbitError;
use orbit_exec::{
    EnvironmentMode, ExecRequest, LandlockBoundary, LandlockPathGrant, NETWORK_LANDLOCK_ABI,
    StdinMode, WRITE_LANDLOCK_ABI, grants_read, linux_landlock_boundary_grants, probe_landlock,
    spawn_under_linux_landlock_boundary,
};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Fixture {
    workspace: tempfile::TempDir,
    host: tempfile::TempDir,
    environment: Vec<(String, String)>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            workspace: tempfile::tempdir().expect("workspace"),
            host: tempfile::tempdir().expect("host"),
            environment: vec![("PATH".to_string(), "/usr/bin:/bin".to_string())],
        }
    }

    fn with_env(mut self, name: &str, value: &Path) -> Self {
        self.environment
            .push((name.to_string(), value.display().to_string()));
        self
    }

    fn root(&self) -> PathBuf {
        self.workspace
            .path()
            .canonicalize()
            .expect("canonical root")
    }

    fn host_root(&self) -> PathBuf {
        self.host.path().canonicalize().expect("canonical host")
    }

    fn write(&self, relative: &str, contents: &str) -> PathBuf {
        let path = self.root().join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&path, contents).expect("write fixture file");
        path
    }
}

struct Output {
    succeeded: bool,
    stdout: String,
    stderr: String,
}

impl Output {
    fn of(child: std::process::Child) -> Self {
        let output = child.wait_with_output().expect("wait for confined child");
        Self {
            succeeded: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn assert_withheld(&self, sentinel: &str) {
        assert!(
            !self.stdout.contains(sentinel),
            "sentinel `{sentinel}` reached the caller: stdout={:?} stderr={:?}",
            self.stdout,
            self.stderr
        );
    }

    fn assert_returned(&self, sentinel: &str) {
        assert!(
            self.stdout.contains(sentinel),
            "expected `{sentinel}`: succeeded={} stdout={:?} stderr={:?}",
            self.succeeded,
            self.stdout,
            self.stderr
        );
    }
}

/// A `$HOME` holding `gh`'s sign-in and an `$ORBIT_ROOT` holding the plugin
/// secret store, both named by the child's environment. The host grants
/// follow that environment (`$GH_CONFIG_DIR` defaults under `$HOME`), so each
/// tree is reachable through a tool state grant unless the deny carves it.
struct HostToolState {
    fixture: Fixture,
    gh_token: PathBuf,
    plugin_secret: PathBuf,
    orbit_sibling: PathBuf,
    boundary: LandlockBoundary,
}

impl HostToolState {
    fn new() -> Self {
        let fixture = Fixture::new();
        let home = fixture.host_root().join("home");
        let orbit_root = fixture.host_root().join("orbit");
        let gh_token = home.join(".config/gh/hosts.yml");
        let plugin_secret = orbit_root.join("state/plugin-secrets/x");
        let orbit_sibling = orbit_root.join("bin/visible.txt");
        for (path, contents) in [
            (&gh_token, "GH_TOKEN_SENTINEL"),
            (&plugin_secret, "PLUGIN_SECRET_SENTINEL"),
            (&orbit_sibling, "ORBIT_SIBLING_SENTINEL"),
        ] {
            fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
            fs::write(path, contents).expect("write host file");
        }
        let fixture = fixture
            .with_env("HOME", &home)
            .with_env("ORBIT_ROOT", &orbit_root);
        let boundary = LandlockBoundary {
            read: vec![fixture.root()],
            read_denies: vec![
                home.join(".config/gh"),
                orbit_root.join("state/plugin-secrets"),
            ],
            read_exclusions: Vec::new(),
            write: vec![],
            write_files: vec![],
            deny_tcp: false,
        };
        Self {
            fixture,
            gh_token,
            plugin_secret,
            orbit_sibling,
            boundary,
        }
    }

    fn request(&self, script: &str) -> ExecRequest {
        ExecRequest {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            current_dir: Some(self.fixture.root().display().to_string()),
            timeout_ms: Some(10_000),
            stdin_mode: StdinMode::Null,
            environment_mode: EnvironmentMode::ClearAndSet(self.fixture.environment.clone()),
            debug: false,
        }
    }
}

fn on_path(program: &str, environment: &[(String, String)]) -> bool {
    let Some((_, search_path)) = environment.iter().find(|(name, _)| name == "PATH") else {
        return false;
    };
    std::env::split_paths(search_path).any(|dir| dir.join(program).is_file())
}

fn unenforceable() -> bool {
    let probe = probe_landlock();
    if !probe.available {
        println!("skipping: {}", probe.detail);
    }
    !probe.available
}

// ---------------------------------------------------------------------------
// The explicit boundary plugin backends run under (design plugins §4.3).
// ---------------------------------------------------------------------------

fn spawn_bounded(fixture: &Fixture, boundary: &LandlockBoundary, script: &str) -> Output {
    let request = ExecRequest {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), script.to_string()],
        current_dir: Some(fixture.root().display().to_string()),
        timeout_ms: Some(10_000),
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::ClearAndSet(fixture.environment.clone()),
        debug: false,
    };
    Output::of(
        spawn_under_linux_landlock_boundary(&orbit_common::Env::capture(), &request, boundary, &[])
            .expect("spawn bounded child"),
    )
}

#[test]
fn a_bounded_child_writes_only_inside_its_granted_roots() {
    if unenforceable() {
        return;
    }
    let fixture = Fixture::new();
    fixture.write("input.txt", "READABLE");
    let state = fixture.host_root().join("state");
    let boundary = LandlockBoundary {
        read_denies: Vec::new(),
        read_exclusions: Vec::new(),
        read: vec![fixture.root()],
        write: vec![state.clone()],
        write_files: vec![],
        deny_tcp: false,
    };
    assert!(
        !state.exists(),
        "the granted write directory is created at spawn, not by the fixture"
    );

    // Reads inside the read root work; a write there is refused.
    spawn_bounded(&fixture, &boundary, "cat input.txt").assert_returned("READABLE");
    let refused = spawn_bounded(
        &fixture,
        &boundary,
        "echo LEAK > input.txt && echo WROTE_READ_ROOT",
    );
    refused.assert_withheld("WROTE_READ_ROOT");
    assert_eq!(
        fs::read_to_string(fixture.root().join("input.txt")).expect("read back"),
        "READABLE",
        "a write outside the granted write roots must not reach the disk"
    );
    let refused = spawn_bounded(
        &fixture,
        &boundary,
        "touch created.txt && echo CREATED_IN_READ_ROOT",
    );
    refused.assert_withheld("CREATED_IN_READ_ROOT");
    assert!(!fixture.root().join("created.txt").exists());

    // Writes inside the granted write root work, including creating files.
    spawn_bounded(
        &fixture,
        &boundary,
        &format!(
            "echo saved > {}/out.txt && cat {}/out.txt",
            state.display(),
            state.display()
        ),
    )
    .assert_returned("saved");

    // `>/dev/null` is a write every shell script makes and is always allowed.
    spawn_bounded(
        &fixture,
        &boundary,
        "echo hidden >/dev/null && echo DEVNULL_OK",
    )
    .assert_returned("DEVNULL_OK");

    // Nothing outside the grants is readable, either.
    let secret = fixture.host_root().join("secret.txt");
    fs::write(&secret, "HOST_SENTINEL").expect("write host sentinel");
    spawn_bounded(&fixture, &boundary, &format!("cat {}", secret.display()))
        .assert_withheld("HOST_SENTINEL");
}

/// `/proc` as a whole is absent from the plugin Landlock host grants: neither
/// the child's own `/proc/self` / `/proc/<pid>` entry nor another process's
/// non-ptrace-gated `/proc/<pid>` entries (`status`, `cmdline`) may be read,
/// while the machine-wide `/proc` files in `RUNTIME_PROC_FILES` remain
/// readable.
#[test]
fn a_bounded_child_cannot_read_proc_pid_entries() {
    let fixture = Fixture::new();
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        ..LandlockBoundary::default()
    };
    // This process is spawned outside the confined child's Landlock domain.
    // Its guard keeps it alive through the read and kills/reaps it on drop,
    // including when an assertion fails.
    let sentinel = orbit_common::test_env::spawn_unrelated_process();
    let other_status_path = format!("/proc/{}/status", sentinel.pid());
    let other_cmdline_path = format!("/proc/{}/cmdline", sentinel.pid());
    let pid_field = format!("Pid:\t{}\n", sentinel.pid());
    let proc_version = Path::new("/proc/version");

    let grants = linux_landlock_boundary_grants(
        &orbit_common::Env::capture(),
        &fixture_request(&fixture),
        &boundary,
    )
    .expect("compile boundary");
    let assert_compiled_grants = || {
        for denied in [
            Path::new("/proc/self/stat"),
            Path::new(&other_status_path),
            Path::new(&other_cmdline_path),
        ] {
            assert!(
                !grants_read(&grants, denied),
                "plugin Landlock host grants must not expose `{}`: {grants:?}",
                denied.display()
            );
        }
        if proc_version.is_file() {
            assert!(
                grants_read(&grants, proc_version),
                "machine-wide /proc/version must stay readable: {grants:?}"
            );
        }
    };

    let probe = probe_landlock();
    if !probe.available || probe.abi < WRITE_LANDLOCK_ABI {
        assert_compiled_grants();
        println!(
            "skipping: plugin Landlock /proc isolation check requires ABI {WRITE_LANDLOCK_ABI} or later ({})",
            probe.detail
        );
        return;
    }

    // Confirm the unsandboxed parent can read the live sentinel's status and
    // cmdline so a failure inside the boundary proves confinement, not missing
    // procfs entries.
    let status = fs::read_to_string(&other_status_path).expect("read unsandboxed sentinel status");
    assert!(
        status.contains(&pid_field),
        "the unsandboxed read must identify the live sentinel"
    );
    // A just-forked sentinel that has not exec'd yet has an empty cmdline;
    // wait for `sleep` to exec before treating empty as a confinement signal.
    let cmdline = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let bytes = fs::read(&other_cmdline_path).expect("read unsandboxed sentinel cmdline");
            if !bytes.is_empty() || Instant::now() >= deadline {
                break bytes;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    assert!(
        !cmdline.is_empty(),
        "the unsandboxed read must expose the live sentinel's cmdline"
    );

    // Prove `cat` and the workspace read grant work inside the boundary before
    // asserting `/proc/<pid>` denials.
    fixture.write("visible.txt", "CAT_OK");
    spawn_bounded(&fixture, &boundary, "cat visible.txt").assert_returned("CAT_OK");
    if proc_version.is_file() {
        let expected_version =
            fs::read_to_string(proc_version).expect("read unsandboxed /proc/version");
        let version = spawn_bounded(&fixture, &boundary, "cat /proc/version");
        assert!(
            version.succeeded && version.stdout == expected_version,
            "machine-wide /proc/version must remain readable inside the boundary: succeeded={} stdout={:?} stderr={:?}",
            version.succeeded,
            version.stdout,
            version.stderr
        );
    }

    // Own `/proc/self` and numeric `/proc/<pid>` entries must be refused.
    for script in ["cat /proc/self/stat", "cat /proc/$$/stat"] {
        let output = spawn_bounded(&fixture, &boundary, script);
        assert!(
            !output.succeeded && output.stdout.is_empty(),
            "the confined child must not read its own /proc entry (`{script}`): succeeded={} stdout={:?} stderr={:?}",
            output.succeeded,
            output.stdout,
            output.stderr
        );
    }

    // Another process's non-ptrace-gated `/proc/<pid>` entries must be refused
    // too.
    let status_output = spawn_bounded(&fixture, &boundary, &format!("cat {other_status_path}"));
    status_output.assert_withheld(&pid_field);
    assert!(
        !status_output.succeeded && status_output.stdout.is_empty(),
        "the confined child must fail to read another process's status: succeeded={} stdout={:?} stderr={:?}",
        status_output.succeeded,
        status_output.stdout,
        status_output.stderr
    );

    let cmdline_output = spawn_bounded(&fixture, &boundary, &format!("cat {other_cmdline_path}"));
    assert!(
        !cmdline_output.succeeded && cmdline_output.stdout.is_empty(),
        "the confined child must fail to read another process's cmdline: succeeded={} stdout={:?} stderr={:?}",
        cmdline_output.succeeded,
        cmdline_output.stdout,
        cmdline_output.stderr
    );

    assert_compiled_grants();
}

#[test]
fn a_bounded_child_cannot_standalone_truncate_outside_write_roots() {
    let probe = probe_landlock();
    if probe.abi < WRITE_LANDLOCK_ABI {
        println!("skipping standalone truncate check: {}", probe.detail);
        return;
    }
    let fixture = Fixture::new();
    assert!(
        on_path("python3", &fixture.environment),
        "python3 is required for os.truncate"
    );
    let sentinel = fixture.write("sentinel.txt", "OUTSIDE_SENTINEL");
    let state = fixture.host_root().join("state");
    fs::create_dir(&state).expect("create granted write root");
    let allowed = state.join("allowed.txt");
    fs::write(&allowed, "BEFORE").expect("write allowed file");
    let fixture = fixture
        .with_env("SENTINEL", &sentinel)
        .with_env("ALLOWED", &allowed);
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        write: vec![state],
        ..LandlockBoundary::default()
    };

    // Python's pathname form of os.truncate issues truncate(2), without
    // opening the file for writing. O_TRUNC coverage alone cannot pass this.
    let refused = spawn_bounded(
        &fixture,
        &boundary,
        "if python3 -c 'import os; os.truncate(os.environ[\"SENTINEL\"], 0)'; \
         then echo TRUNCATED; else echo TRUNCATE_REFUSED; fi",
    );
    refused.assert_returned("TRUNCATE_REFUSED");
    refused.assert_withheld("TRUNCATED");
    assert_eq!(
        fs::read(&sentinel).expect("read sentinel"),
        b"OUTSIDE_SENTINEL"
    );

    spawn_bounded(
        &fixture,
        &boundary,
        "python3 -c 'import os; os.truncate(os.environ[\"ALLOWED\"], 0)' \
         && printf RESTORED > \"$ALLOWED\" && echo ALLOWED_WRITE",
    )
    .assert_returned("ALLOWED_WRITE");
    assert_eq!(fs::read(&allowed).expect("read allowed file"), b"RESTORED");
}

#[test]
fn a_bounded_child_with_deny_tcp_cannot_connect() {
    if unenforceable() {
        return;
    }
    let fixture = Fixture::new();
    let boundary = LandlockBoundary {
        read_denies: Vec::new(),
        read_exclusions: Vec::new(),
        read: vec![fixture.root()],
        write: vec![],
        write_files: vec![],
        deny_tcp: true,
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a local listener");
    let port = listener.local_addr().expect("local addr").port();
    if probe_landlock().abi < NETWORK_LANDLOCK_ABI {
        let request = ExecRequest {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "true".to_string()],
            current_dir: None,
            timeout_ms: Some(1_000),
            stdin_mode: StdinMode::Null,
            environment_mode: EnvironmentMode::ClearAndSet(fixture.environment.clone()),
            debug: false,
        };
        let error = spawn_under_linux_landlock_boundary(
            &orbit_common::Env::capture(),
            &request,
            &boundary,
            &[],
        )
        .expect_err("an older ABI fails closed instead of spawning");
        assert!(error.to_string().contains("Landlock ABI"), "{error}");
        return;
    }
    if !on_path("python3", &fixture.environment) {
        println!("skipping the connect half: python3 is not on the child PATH");
        return;
    }
    let script = format!(
        "python3 -c \"import socket\ns = socket.socket()\ntry:\n    s.connect(('127.0.0.1', {port}))\n    print('CONNECTED')\nexcept OSError as error:\n    print('REFUSED', error.errno)\n\""
    );
    let output = spawn_bounded(&fixture, &boundary, &script);
    output.assert_withheld("CONNECTED");
    output.assert_returned("REFUSED");
}

fn skip_write_boundary() -> bool {
    if unenforceable() {
        return true;
    }
    let probe = probe_landlock();
    if probe.abi < WRITE_LANDLOCK_ABI {
        println!("skipping write-boundary read carve: {}", probe.detail);
        return true;
    }
    false
}

/// `data/public.txt` beside `data/private/key`, under one write root.
fn write_root_over_secret(fixture: &Fixture) -> PathBuf {
    let data = fixture.root().join("data");
    fs::create_dir_all(data.join("private")).expect("create private dir");
    fs::write(data.join("public.txt"), "PUBLIC_SENTINEL").expect("write public");
    fs::write(data.join("private").join("key"), "SECRET_SENTINEL").expect("write secret");
    data
}

fn assert_secret_stays_unreadable(fixture: &Fixture, boundary: &LandlockBoundary, data: &Path) {
    let secret = data.join("private").join("key");
    spawn_bounded(fixture, boundary, &format!("cat {}", secret.display()))
        .assert_withheld("SECRET_SENTINEL");

    // A sibling in the same write root still reads and writes.
    let public = data.join("public.txt");
    spawn_bounded(
        fixture,
        boundary,
        &format!(
            "cat {p} && echo MORE >> {p} && cat {p}",
            p = public.display()
        ),
    )
    .assert_returned("MORE");
    assert!(
        fs::read_to_string(&public)
            .expect("read sibling back")
            .contains("MORE"),
        "a permitted write in the carved root must reach the disk"
    );

    // A name created inside the restricted directory after spawn is not
    // readable either. The write itself is allowed: a read deny is not a
    // modify deny, and the ancestor keeps its write rights.
    let fresh = data.join("private").join("fresh");
    spawn_bounded(
        fixture,
        boundary,
        &format!(
            "echo NEW_SECRET > {} && cat {}",
            fresh.display(),
            fresh.display()
        ),
    )
    .assert_withheld("NEW_SECRET");
    assert!(
        fs::read_to_string(&fresh)
            .expect("read fresh secret from the parent")
            .contains("NEW_SECRET"),
        "the restricted subtree stays writable"
    );
}

/// A write-tree grant includes read rights. Those rights must not undo a
/// read deny that sits beneath the write root.
#[test]
fn a_write_root_above_a_read_deny_cannot_read_the_denied_file() {
    if skip_write_boundary() {
        return;
    }
    let fixture = Fixture::new();
    let data = write_root_over_secret(&fixture);
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        read_denies: vec![data.join("private")],
        read_exclusions: Vec::new(),
        write: vec![data.clone()],
        write_files: vec![],
        deny_tcp: false,
    };
    assert_secret_stays_unreadable(&fixture, &boundary, &data);

    // The same deny holds for a directory that does not exist until the
    // child creates it.
    let later = data.join("later");
    let boundary = LandlockBoundary {
        read_denies: vec![later.clone()],
        ..boundary
    };
    let created = later.join("key");
    spawn_bounded(
        &fixture,
        &boundary,
        &format!(
            "mkdir -p {} && echo LATER_SECRET > {} && cat {}",
            later.display(),
            created.display(),
            created.display()
        ),
    )
    .assert_withheld("LATER_SECRET");
    assert!(
        fs::read_to_string(&created)
            .expect("read later secret from the parent")
            .contains("LATER_SECRET")
    );
}

/// Caller read exclusions are carved the same way. The directory that holds
/// the excluded path stays writable; the file does not become readable
/// through the write root.
#[test]
fn a_write_root_above_a_caller_read_exclusion_cannot_read_the_excluded_file() {
    if skip_write_boundary() {
        return;
    }
    let fixture = Fixture::new();
    let data = write_root_over_secret(&fixture);
    let exclusion = format!("{}/private/**", data.display());
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        read_denies: Vec::new(),
        read_exclusions: vec![exclusion],
        write: vec![data.clone()],
        write_files: vec![],
        deny_tcp: false,
    };
    assert_secret_stays_unreadable(&fixture, &boundary, &data);
}

/// A single-file write grant includes read. Naming the denied file itself
/// must not hand that read back. A write path nested strictly inside a
/// broader deny is read-write only beneath a read root that re-allows it,
/// the way a plugin's own state directory stays readable under
/// `state/plugins`.
#[test]
fn a_write_file_at_a_read_deny_cannot_read_that_file() {
    if skip_write_boundary() {
        return;
    }
    let fixture = Fixture::new();
    let data = write_root_over_secret(&fixture);
    let secret = data.join("private").join("key");
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        read_denies: vec![secret.clone()],
        read_exclusions: Vec::new(),
        write: vec![],
        write_files: vec![secret.clone()],
        deny_tcp: false,
    };
    spawn_bounded(&fixture, &boundary, &format!("cat {}", secret.display()))
        .assert_withheld("SECRET_SENTINEL");
    spawn_bounded(
        &fixture,
        &boundary,
        &format!(
            "echo OVERWRITE > {} && cat {}",
            secret.display(),
            secret.display()
        ),
    )
    .assert_withheld("OVERWRITE");
    assert!(
        fs::read_to_string(&secret)
            .expect("read overwritten secret from the parent")
            .contains("OVERWRITE"),
        "the named write file stays writable"
    );
}

/// `vault/data/key` under a caller read exclusion on `vault/**`: what a
/// brokered backend sees when the agent may modify `vault/data` but not read
/// it.
fn vault_under_caller_exclusion(fixture: &Fixture) -> (PathBuf, LandlockBoundary) {
    let data = fixture.root().join("vault/data");
    fs::create_dir_all(&data).expect("create vault data");
    fs::write(data.join("key"), "VAULT_SENTINEL").expect("write vault key");
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        read_denies: Vec::new(),
        read_exclusions: vec![format!("{}/vault/**", fixture.root().display())],
        write: vec![],
        write_files: vec![],
        deny_tcp: false,
    };
    (data, boundary)
}

/// A write directory strictly inside a caller read exclusion keeps its write
/// rights only. Its grant must not reopen what the caller may not read: the
/// file already there, or one the child creates after spawn [ORB-20350].
#[test]
fn a_write_root_inside_a_caller_read_exclusion_cannot_read_the_excluded_tree() {
    let fixture = Fixture::new();
    let (data, boundary) = vault_under_caller_exclusion(&fixture);
    let boundary = LandlockBoundary {
        write: vec![data.clone()],
        ..boundary
    };
    let key = data.join("key");
    let grants = linux_landlock_boundary_grants(
        &orbit_common::Env::capture(),
        &fixture_request(&fixture),
        &boundary,
    )
    .expect("compile boundary");
    assert!(
        !grants_read(&grants, &key),
        "a write root inside a caller read exclusion must not grant read: {grants:?}"
    );
    if skip_write_boundary() {
        return;
    }
    spawn_bounded(&fixture, &boundary, &format!("cat {}", key.display()))
        .assert_withheld("VAULT_SENTINEL");
    let fresh = data.join("fresh");
    spawn_bounded(
        &fixture,
        &boundary,
        &format!("echo FRESH_VAULT > {f} && cat {f}", f = fresh.display()),
    )
    .assert_withheld("FRESH_VAULT");
    assert!(
        fs::read_to_string(&fresh)
            .expect("read the created file from the parent")
            .contains("FRESH_VAULT"),
        "a permitted write inside the excluded write root must reach the disk"
    );
}

/// The same for a single write file strictly inside a caller read exclusion
/// [ORB-20350].
#[test]
fn a_write_file_inside_a_caller_read_exclusion_cannot_read_that_file() {
    let fixture = Fixture::new();
    let (data, boundary) = vault_under_caller_exclusion(&fixture);
    let key = data.join("key");
    let boundary = LandlockBoundary {
        write_files: vec![key.clone()],
        ..boundary
    };
    let grants = linux_landlock_boundary_grants(
        &orbit_common::Env::capture(),
        &fixture_request(&fixture),
        &boundary,
    )
    .expect("compile boundary");
    assert!(
        !grants_read(&grants, &key),
        "a write file inside a caller read exclusion must not grant read: {grants:?}"
    );
    if skip_write_boundary() {
        return;
    }
    spawn_bounded(&fixture, &boundary, &format!("cat {}", key.display()))
        .assert_withheld("VAULT_SENTINEL");
    spawn_bounded(
        &fixture,
        &boundary,
        &format!("echo OVERWRITE > {k} && cat {k}", k = key.display()),
    )
    .assert_withheld("OVERWRITE");
    assert!(
        fs::read_to_string(&key)
            .expect("read the overwritten file from the parent")
            .contains("OVERWRITE"),
        "the named write file stays writable"
    );
}

/// A write root nested strictly inside a read deny is read-write only where a
/// read root names it inside that deny, the way a plugin's own state is
/// re-allowed under `state/plugins`. Any other nested root keeps its write
/// rights and no read [ORB-20350].
#[test]
fn a_write_root_inside_a_read_deny_reads_only_where_a_read_root_reallows_it() {
    let fixture = Fixture::new();
    let plugins = fixture.root().join("state/plugins");
    let own = plugins.join("own");
    let other = plugins.join("other");
    for (dir, sentinel) in [(&own, "OWN_SENTINEL"), (&other, "OTHER_SENTINEL")] {
        fs::create_dir_all(dir).expect("create plugin state");
        fs::write(dir.join("data"), sentinel).expect("write plugin state");
    }
    let boundary = LandlockBoundary {
        read: vec![fixture.root(), own.clone()],
        read_denies: vec![plugins.clone()],
        read_exclusions: Vec::new(),
        write: vec![own.clone(), other.clone()],
        write_files: vec![],
        deny_tcp: false,
    };
    let grants = linux_landlock_boundary_grants(
        &orbit_common::Env::capture(),
        &fixture_request(&fixture),
        &boundary,
    )
    .expect("compile boundary");
    assert!(
        grants_read(&grants, &own.join("data")),
        "the re-allowed state tree stays readable: {grants:?}"
    );
    assert!(
        !grants_read(&grants, &other.join("data")),
        "a write root inside the deny with no read re-allow must not grant read: {grants:?}"
    );
    if skip_write_boundary() {
        return;
    }
    spawn_bounded(
        &fixture,
        &boundary,
        &format!(
            "echo MORE >> {d} && cat {d}",
            d = own.join("data").display()
        ),
    )
    .assert_returned("MORE");
    spawn_bounded(
        &fixture,
        &boundary,
        &format!("cat {}", other.join("data").display()),
    )
    .assert_withheld("OTHER_SENTINEL");
    spawn_bounded(
        &fixture,
        &boundary,
        &format!("echo WRITTEN > {}", other.join("new").display()),
    );
    assert!(
        fs::read_to_string(other.join("new"))
            .expect("read the written file from the parent")
            .contains("WRITTEN"),
        "the nested write root stays writable"
    );
}

fn fixture_request(fixture: &Fixture) -> ExecRequest {
    ExecRequest {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), "true".to_string()],
        current_dir: Some(fixture.root().display().to_string()),
        timeout_ms: Some(10_000),
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::ClearAndSet(fixture.environment.clone()),
        debug: false,
    }
}

/// Grants are a union: a host tool state grant on `$GH_CONFIG_DIR` or
/// `$ORBIT_ROOT` would reopen a tree the boundary denies unless the deny is
/// carved out of the host grants too. The rest of the tree stays readable.
#[test]
fn a_read_deny_is_carved_out_of_the_host_tool_state_grants() {
    let state = HostToolState::new();
    let grants = linux_landlock_boundary_grants(
        &orbit_common::Env::capture(),
        &state.request("true"),
        &state.boundary,
    )
    .expect("compile boundary");

    assert!(
        !grants_read(&grants, &state.gh_token),
        "the gh sign-in under a denied `$HOME/.config/gh` must not be granted: {grants:?}"
    );
    assert!(
        !grants_read(&grants, &state.plugin_secret),
        "the plugin secret store under `$ORBIT_ROOT` must not be granted: {grants:?}"
    );
    assert!(
        grants_read(&grants, &state.orbit_sibling),
        "the rest of `$ORBIT_ROOT` keeps its host grant: {grants:?}"
    );
}

#[test]
fn a_bounded_child_cannot_read_a_denied_tree_through_a_host_tool_state_grant() {
    if skip_write_boundary() {
        return;
    }
    let state = HostToolState::new();
    for (path, sentinel) in [
        (&state.gh_token, "GH_TOKEN_SENTINEL"),
        (&state.plugin_secret, "PLUGIN_SECRET_SENTINEL"),
    ] {
        spawn_bounded(
            &state.fixture,
            &state.boundary,
            &format!("cat {}", path.display()),
        )
        .assert_withheld(sentinel);
    }
    spawn_bounded(
        &state.fixture,
        &state.boundary,
        &format!("cat {}", state.orbit_sibling.display()),
    )
    .assert_returned("ORBIT_SIBLING_SENTINEL");
}

/// A caller wildcard exclusion that names a path only under a host tool state
/// grant, with no explicit root beside it, still binds that grant: the
/// matching file is withheld and its siblings stay readable. One boundary
/// also carries a write root nested inside a caller exclusion, so both read
/// carves hold together [ORB-20350].
#[test]
fn a_host_only_wildcard_exclusion_is_carved_out_of_the_tool_state_grants() {
    let fixture = Fixture::new();
    let rustup = fixture.host_root().join("rustup");
    fs::create_dir_all(&rustup).expect("create tool state");
    let private = rustup.join("private-key");
    let sibling = rustup.join("settings.toml");
    fs::write(&private, "TOOL_SECRET_SENTINEL").expect("write private");
    fs::write(&sibling, "TOOL_SIBLING_SENTINEL").expect("write sibling");
    let fixture = fixture.with_env("RUSTUP_HOME", &rustup);
    let (data, vault) = vault_under_caller_exclusion(&fixture);
    let request = fixture_request(&fixture);

    // Control: an exact exclusion of the same file is held.
    let exact = LandlockBoundary {
        read: vec![fixture.root()],
        read_exclusions: vec![private.display().to_string()],
        ..LandlockBoundary::default()
    };
    let grants = linux_landlock_boundary_grants(&orbit_common::Env::capture(), &request, &exact)
        .expect("compile boundary");
    assert!(
        !grants_read(&grants, &private),
        "an exact exclusion carves the tool state grant: {grants:?}"
    );

    let mut exclusions = vault.read_exclusions.clone();
    exclusions.push(format!("{}/private*", rustup.display()));
    let boundary = LandlockBoundary {
        read_exclusions: exclusions,
        write: vec![data.clone()],
        ..vault
    };
    let grants = linux_landlock_boundary_grants(&orbit_common::Env::capture(), &request, &boundary)
        .expect("compile boundary");
    assert!(
        !grants_read(&grants, &private),
        "a wildcard exclusion under a host tool state grant must be carved: {grants:?}"
    );
    assert!(
        grants_read(&grants, &sibling),
        "the rest of the tool state keeps its host grant: {grants:?}"
    );
    assert!(
        !grants_read(&grants, &data.join("key")),
        "the nested write root stays unreadable beside the host carve: {grants:?}"
    );
    if skip_write_boundary() {
        return;
    }
    spawn_bounded(&fixture, &boundary, &format!("cat {}", private.display()))
        .assert_withheld("TOOL_SECRET_SENTINEL");
    spawn_bounded(
        &fixture,
        &boundary,
        &format!("cat {}", data.join("key").display()),
    )
    .assert_withheld("VAULT_SENTINEL");
    spawn_bounded(&fixture, &boundary, &format!("cat {}", sibling.display()))
        .assert_returned("TOOL_SIBLING_SENTINEL");
}

/// A wildcard read exclusion written through a symbolic link must be resolved
/// physically before the overlap check against granted roots and before glob
/// expansion, so its existing matches are carved out while siblings stay
/// readable.
#[test]
fn a_wildcard_read_exclusion_through_a_symlink_prefix_is_carved() {
    let fixture = Fixture::new();
    let real_root = fixture.root().join("real");
    let link_root = fixture.root().join("link");
    let secrets = real_root.join("secrets");
    let vault = real_root.join("vault-a");
    let public = real_root.join("public");
    fs::create_dir_all(&secrets).expect("create secrets");
    fs::create_dir_all(&vault).expect("create vault");
    fs::create_dir_all(&public).expect("create public");

    let secret_env = secrets.join("token.env");
    let secret_note = secrets.join("notes.txt");
    let vault_key = vault.join("key");
    let public_file = public.join("readme.txt");
    fs::write(&secret_env, "SECRET_TOKEN").expect("write secret env");
    fs::write(&secret_note, "NOTES").expect("write secret notes");
    fs::write(&vault_key, "VAULT_KEY").expect("write vault key");
    fs::write(&public_file, "PUBLIC").expect("write public");
    symlink(&real_root, &link_root).expect("symlink root");

    let boundary = LandlockBoundary {
        read: vec![real_root.clone()],
        read_exclusions: vec![
            format!("{}/secrets/*.env", link_root.display()),
            format!("{}/vault*/**", link_root.display()),
        ],
        ..LandlockBoundary::default()
    };
    let grants = linux_landlock_boundary_grants(
        &orbit_common::Env::capture(),
        &fixture_request(&fixture),
        &boundary,
    )
    .expect("compile boundary");

    assert!(
        !grants_read(&grants, &secret_env),
        "symlink-prefixed wildcard exclusion must carve matched file: {grants:?}"
    );
    assert!(
        !grants_read(&grants, &vault_key),
        "symlink-prefixed wildcard subtree exclusion must carve matched subtree: {grants:?}"
    );
    assert!(
        grants_read(&grants, &secret_note),
        "unmatched sibling in the same directory stays readable: {grants:?}"
    );
    assert!(
        grants_read(&grants, &public_file),
        "unrelated directory stays readable: {grants:?}"
    );
}

/// A wildcard read exclusion beneath a regular file has no descendants to
/// carve, so it must not prevent the remaining boundary grants from compiling.
#[test]
fn a_wildcard_read_exclusion_beneath_a_regular_file_has_no_matches() {
    let fixture = Fixture::new();
    let regular_file = fixture.write("regular-file", "FILE");
    let unrelated = fixture.write("unrelated.txt", "UNRELATED");
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        read_exclusions: vec![format!("{}/missing/*.env", regular_file.display())],
        ..LandlockBoundary::default()
    };

    let grants = linux_landlock_boundary_grants(
        &orbit_common::Env::capture(),
        &fixture_request(&fixture),
        &boundary,
    )
    .expect("a wildcard below a regular file has no matches");

    assert!(
        grants_read(&grants, &unrelated),
        "an unrelated file under the granted root stays readable: {grants:?}"
    );
}

/// A wildcard exclusion with an unresolvable directory still fails closed.
#[test]
fn a_wildcard_read_exclusion_beneath_a_symlink_loop_is_refused() {
    let fixture = Fixture::new();
    let loop_path = fixture.root().join("loop");
    symlink("loop", &loop_path).expect("create symlink loop");
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        read_exclusions: vec![format!("{}/*.env", loop_path.display())],
        ..LandlockBoundary::default()
    };

    let error = linux_landlock_boundary_grants(
        &orbit_common::Env::capture(),
        &fixture_request(&fixture),
        &boundary,
    )
    .expect_err("an unresolved wildcard directory must be refused");

    assert!(
        matches!(error, OrbitError::InvalidInput(_)),
        "expected InvalidInput for the symlink loop, got: {error:?}"
    );
    assert!(
        error
            .to_string()
            .contains("must exist and resolve canonically"),
        "the error should preserve the canonicalization failure: {error}"
    );
}

/// A wildcard exclusion whose prefix has no `/` before its first wildcard
/// must be refused with a typed error instead of panicking.
#[test]
fn a_wildcard_read_exclusion_without_slash_before_wildcard_is_refused() {
    let fixture = Fixture::new();
    let request = fixture_request(&fixture);
    for rule in ["*.env", "dir*.env"] {
        let boundary = LandlockBoundary {
            read_exclusions: vec![rule.to_string()],
            ..LandlockBoundary::default()
        };
        let error =
            linux_landlock_boundary_grants(&orbit_common::Env::capture(), &request, &boundary)
                .expect_err("rule without slash before wildcard must be refused");
        assert!(
            matches!(error, OrbitError::InvalidInput(_)),
            "expected InvalidInput for `{rule}`, got: {error:?}"
        );
        assert!(
            error.to_string().contains(rule),
            "error should name the offending rule `{rule}`: {error}"
        );
    }
}

/// A wildcard read exclusion reached through a link walks the resolved
/// directory as a path: a `*`, `?`, `[` or byte that is not UTF-8 in its
/// name is itself, so the directory's match is carved and the sibling that
/// name would match as a pattern, or that its lossy rendering would name,
/// stays readable.
#[test]
fn a_linked_wildcard_exclusion_walks_its_resolved_directory_as_a_path() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let cases: [(&str, &[u8], &[u8]); 4] = [
        ("literal star", b"star*dir", b"starXdir"),
        ("literal question mark", b"q?dir", b"qXdir"),
        ("literal bracket", b"br[a]dir", b"bradir"),
        // The replacement character a lossy rendering would put in its place.
        ("non-UTF-8 name", b"bad\xff", "bad\u{fffd}".as_bytes()),
    ];
    for (name, target, sibling) in cases {
        let fixture = Fixture::new();
        let target = fixture.root().join(OsStr::from_bytes(target));
        let sibling = fixture.root().join(OsStr::from_bytes(sibling));
        let link = fixture.root().join("link");
        fs::create_dir_all(&target).expect("create target");
        fs::create_dir_all(&sibling).expect("create sibling");
        let matched = target.join("token.env");
        let kept = target.join("notes.txt");
        let sibling_file = sibling.join("token.env");
        fs::write(&matched, "MATCHED").expect("write matched");
        fs::write(&kept, "KEPT").expect("write kept");
        fs::write(&sibling_file, "SIBLING").expect("write sibling");
        symlink(&target, &link).expect("symlink target");

        let boundary = LandlockBoundary {
            read: vec![fixture.root()],
            read_exclusions: vec![format!("{}/*.env", link.display())],
            ..LandlockBoundary::default()
        };
        let grants = linux_landlock_boundary_grants(
            &orbit_common::Env::capture(),
            &fixture_request(&fixture),
            &boundary,
        )
        .expect(name);
        assert!(
            !grants_read(&grants, &matched),
            "{name}: the linked directory's match must be carved: {grants:?}"
        );
        assert!(
            grants_read(&grants, &kept),
            "{name}: an unmatched file beside it stays readable: {grants:?}"
        );
        assert!(
            grants_read(&grants, &sibling_file),
            "{name}: the sibling its name would match as a pattern stays readable: {grants:?}"
        );
    }
}

/// A wildcard exclusion covers a name that holds a backslash, and a name that
/// is not UTF-8. A rule that holds U+FFFD names only the file really called
/// that, and leaves its sibling whose name is not UTF-8 readable.
#[test]
fn a_wildcard_exclusion_covers_backslash_and_non_utf8_names_and_tells_siblings_apart() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let fixture = Fixture::new();
    let app = fixture.root().join("app");
    fs::create_dir_all(&app).expect("create app");
    let backslash = app.join("a\\b.env");
    let bytes = app.join(OsStr::from_bytes(b"caf\xe9.env"));
    let named = app.join("caf\u{fffd}.env");
    let code = app.join("main.rs");
    for (path, body) in [
        (&backslash, "BACKSLASH"),
        (&bytes, "BYTES"),
        (&named, "NAMED"),
        (&code, "CODE"),
    ] {
        fs::write(path, body).expect("write fixture file");
    }
    let excluding = |tail: &str| {
        let boundary = LandlockBoundary {
            read: vec![fixture.root()],
            read_exclusions: vec![format!("{}/{tail}", app.display())],
            ..LandlockBoundary::default()
        };
        linux_landlock_boundary_grants(
            &orbit_common::Env::capture(),
            &fixture_request(&fixture),
            &boundary,
        )
        .expect(tail)
    };

    let every = excluding("*.env");
    for carved in [&backslash, &bytes, &named] {
        assert!(!grants_read(&every, carved), "{carved:?}: {every:?}");
    }
    assert!(grants_read(&every, &code), "{every:?}");

    let one = excluding("*\u{fffd}.env");
    assert!(!grants_read(&one, &named), "{one:?}");
    assert!(grants_read(&one, &bytes), "{one:?}");
}

/// `XDG_CONFIG_HOME` in the child's environment decides where git's tool state
/// is granted. Relative, it is refused at the boundary entry before any grant
/// is compiled from it. Absolute, the git state beneath it is granted and the
/// default `$HOME/.config` is not. Unset, the default is granted.
#[test]
fn a_relative_xdg_config_home_is_refused_and_absolute_or_unset_grant_git_state() {
    let fixture = Fixture::new();
    let home = fixture.host_root().join("home");
    let xdg = fixture.host_root().join("xdg");
    let xdg_git = xdg.join("git/config");
    let default_git = home.join(".config/git/config");
    for path in [&xdg_git, &default_git] {
        fs::create_dir_all(path.parent().expect("parent")).expect("create git state");
        fs::write(path, "GIT_STATE_SENTINEL").expect("write git state");
    }
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        ..LandlockBoundary::default()
    };
    let compile = |xdg_config_home: Option<&str>| {
        let mut environment = vec![
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ("HOME".to_string(), home.display().to_string()),
        ];
        if let Some(value) = xdg_config_home {
            environment.push(("XDG_CONFIG_HOME".to_string(), value.to_string()));
        }
        let request = ExecRequest {
            environment_mode: EnvironmentMode::ClearAndSet(environment),
            ..fixture_request(&fixture)
        };
        linux_landlock_boundary_grants(&orbit_common::Env::capture(), &request, &boundary)
    };

    let error = compile(Some("relative/xdg")).expect_err("a relative XDG_CONFIG_HOME is refused");
    assert!(
        matches!(error, OrbitError::InvalidInput(_)),
        "expected InvalidInput for a relative XDG_CONFIG_HOME, got: {error:?}"
    );
    assert!(
        error.to_string().contains("XDG_CONFIG_HOME") && error.to_string().contains("relative/xdg"),
        "the refusal should name the variable and its value: {error}"
    );

    let grants = compile(Some(&xdg.display().to_string())).expect("absolute XDG_CONFIG_HOME");
    assert!(
        grants_read(&grants, &xdg_git),
        "git state under an absolute XDG_CONFIG_HOME is granted: {grants:?}"
    );
    assert!(
        !grants_read(&grants, &default_git),
        "an absolute XDG_CONFIG_HOME replaces the default `$HOME/.config`: {grants:?}"
    );

    let grants = compile(None).expect("unset XDG_CONFIG_HOME");
    assert!(
        grants_read(&grants, &default_git),
        "an unset XDG_CONFIG_HOME grants git state under `$HOME/.config`: {grants:?}"
    );
}

/// `HOME` and `CARGO_HOME` in the child's environment decide where tool state
/// is granted, so a relative one is refused at the boundary entry. Absolute,
/// the state beneath each is granted. Unset or empty, `CARGO_HOME` defaults to
/// `$HOME/.cargo`, and without a `HOME` there is no default at all.
#[test]
fn a_relative_home_or_cargo_home_is_refused_and_absolute_or_unset_keep_their_grants() {
    let fixture = Fixture::new();
    let home = fixture.host_root().join("home");
    let cargo = fixture.host_root().join("cargo");
    let named_state = cargo.join("config.toml");
    let default_state = home.join(".cargo/config.toml");
    for path in [&named_state, &default_state] {
        fs::create_dir_all(path.parent().expect("parent")).expect("create tool state");
        fs::write(path, "TOOL_STATE_SENTINEL").expect("write tool state");
    }
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        ..LandlockBoundary::default()
    };
    let compile = |variables: &[(&str, &Path)]| {
        let mut environment = vec![("PATH".to_string(), "/usr/bin:/bin".to_string())];
        environment.extend(
            variables
                .iter()
                .map(|(name, value)| (name.to_string(), value.display().to_string())),
        );
        let request = ExecRequest {
            environment_mode: EnvironmentMode::ClearAndSet(environment),
            ..fixture_request(&fixture)
        };
        linux_landlock_boundary_grants(&orbit_common::Env::capture(), &request, &boundary)
    };

    for variable in ["HOME", "CARGO_HOME"] {
        let error = compile(&[(variable, Path::new("relative/state"))])
            .expect_err("a relative value is refused");
        assert!(
            matches!(error, OrbitError::InvalidInput(_)),
            "expected InvalidInput for a relative {variable}, got: {error:?}"
        );
        assert!(
            error.to_string().contains(variable) && error.to_string().contains("relative/state"),
            "the refusal should name the variable and its value: {error}"
        );
    }

    for (label, variables, named, default) in [
        (
            "both absolute",
            vec![("HOME", home.as_path()), ("CARGO_HOME", cargo.as_path())],
            true,
            false,
        ),
        (
            "CARGO_HOME unset",
            vec![("HOME", home.as_path())],
            false,
            true,
        ),
        (
            "CARGO_HOME empty",
            vec![("HOME", home.as_path()), ("CARGO_HOME", Path::new(""))],
            false,
            true,
        ),
        (
            "HOME unset",
            vec![("CARGO_HOME", cargo.as_path())],
            true,
            false,
        ),
        ("both unset", Vec::new(), false, false),
    ] {
        let grants = compile(&variables).expect(label);
        assert_eq!(
            grants_read(&grants, &named_state),
            named,
            "{label}: {grants:?}"
        );
        assert_eq!(
            grants_read(&grants, &default_state),
            default,
            "{label}: {grants:?}"
        );
    }
}

/// The same refusal holds at the spawn entry: a relative value returns an error
/// and no child is ever started.
#[test]
fn a_relative_state_root_refuses_the_spawn_before_a_child_starts() {
    if unenforceable() {
        return;
    }
    let fixture = Fixture::new();
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        ..LandlockBoundary::default()
    };
    for variable in ["HOME", "CARGO_HOME", "XDG_CONFIG_HOME"] {
        let request = ExecRequest {
            environment_mode: EnvironmentMode::ClearAndSet(vec![
                ("PATH".to_string(), "/usr/bin:/bin".to_string()),
                (variable.to_string(), "relative/state".to_string()),
            ]),
            ..fixture_request(&fixture)
        };

        let error = spawn_under_linux_landlock_boundary(
            &orbit_common::Env::capture(),
            &request,
            &boundary,
            &[],
        )
        .expect_err("a relative value refuses the spawn");
        assert!(
            matches!(error, OrbitError::InvalidInput(_)),
            "expected InvalidInput before any {variable} child starts, got: {error:?}"
        );
    }
}

/// Grants for a child whose environment is `variables`, with only the
/// workspace in the boundary, so any other read comes from a host grant.
fn grants_for(
    fixture: &Fixture,
    variables: &[(&str, String)],
) -> Result<Vec<LandlockPathGrant>, OrbitError> {
    let request = ExecRequest {
        program: "sentinel-tool".to_string(),
        environment_mode: EnvironmentMode::ClearAndSet(
            variables
                .iter()
                .map(|(name, value)| (name.to_string(), value.clone()))
                .collect(),
        ),
        ..fixture_request(fixture)
    };
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        ..LandlockBoundary::default()
    };
    linux_landlock_boundary_grants(&orbit_common::Env::capture(), &request, &boundary)
}

/// `path` as this process's working directory would spell it.
fn relative_to_working_directory(path: &Path) -> String {
    let depth = std::env::current_dir()
        .expect("working directory")
        .components()
        .count()
        - 1;
    let from_root = path.strip_prefix("/").expect("absolute path");
    format!("{}{}", "../".repeat(depth), from_root.display())
}

#[test]
fn a_relative_path_entry_yields_no_grant_and_the_child_still_starts() {
    let mut fixture = Fixture::new();
    let tools = fixture.host_root().join("tools");
    let tool = tools.join("sentinel-tool");
    fs::create_dir_all(&tools).expect("create tools");
    fs::write(&tool, "#!/bin/sh\n").expect("write tool");
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).expect("make executable");
    let search_path = format!("{}:/usr/bin:/bin", relative_to_working_directory(&tools));

    let grants = grants_for(&fixture, &[("PATH", search_path.clone())])
        .expect("a relative entry is skipped");
    assert!(!grants_read(&grants, &tool), "{grants:?}");

    let absolute = format!("{}:/usr/bin:/bin", tools.display());
    let grants = grants_for(&fixture, &[("PATH", absolute)]).expect("compile");
    assert!(grants_read(&grants, &tool), "{grants:?}");

    if unenforceable() {
        return;
    }
    fixture.environment = vec![("PATH".to_string(), search_path)];
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        ..LandlockBoundary::default()
    };
    let output = spawn_bounded(&fixture, &boundary, "echo STARTED");
    output.assert_returned("STARTED");
}

#[test]
fn a_relative_temporary_directory_or_tool_state_variable_is_refused() {
    let fixture = Fixture::new();
    for variable in [
        "TMPDIR",
        "RUSTUP_HOME",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GH_CONFIG_DIR",
        "SSL_CERT_FILE",
        "NVM_DIR",
        "NPM_CONFIG_PREFIX",
        "VIRTUAL_ENV",
        "ORBIT_ROOT",
        "ORBIT_REGISTRY_ROOT",
        "ORBIT_BIN",
    ] {
        let error =
            grants_for(&fixture, &[(variable, "relative/state".to_string())]).expect_err(variable);
        assert!(
            matches!(&error, OrbitError::InvalidInput(message) if message.contains(variable)),
            "expected {variable} to be refused by name, got: {error:?}"
        );
        grants_for(&fixture, &[(variable, String::new())]).expect("an empty value is unset");
    }
}

#[test]
fn a_host_grant_is_judged_on_the_path_it_resolves_to() {
    let fixture = Fixture::new();
    let home = fixture.host_root().join("home");
    let secret = home.join(".ssh/id_ed25519");
    let beside_home = fixture.host_root().join("elsewhere/notes");
    let narrow = fixture.host_root().join("narrow/config");
    for path in [&secret, &beside_home, &narrow] {
        fs::create_dir_all(path.parent().expect("parent")).expect("create directory");
        fs::write(path, "SENTINEL").expect("write file");
    }
    fs::create_dir(home.join("sub")).expect("create sub");
    let link = |name: &str, target: &Path| {
        let link = fixture.host_root().join(name);
        symlink(target, &link).expect("create link");
        link.display().to_string()
    };
    let broad = [
        format!("{}/sub/..", home.display()),
        format!("{}/elsewhere/..", fixture.host_root().display()),
        link("home-link", &home),
        link("root-link", Path::new("/")),
    ];
    let narrow_link = link("narrow-link", narrow.parent().expect("parent"));
    let home = ("HOME", home.display().to_string());

    for value in &broad {
        for variable in ["PATH", "CARGO_HOME", "TMPDIR"] {
            let grants =
                grants_for(&fixture, &[home.clone(), (variable, value.clone())]).expect("compile");
            assert!(
                !grants_read(&grants, &secret) && !grants_read(&grants, &beside_home),
                "{variable}={value}: {grants:?}"
            );
        }
    }
    for variable in ["PATH", "CARGO_HOME", "TMPDIR"] {
        let grants = grants_for(&fixture, &[home.clone(), (variable, narrow_link.clone())])
            .expect("compile");
        assert!(grants_read(&grants, &narrow), "{variable}: {grants:?}");
    }
}

#[test]
fn a_directory_list_variable_skips_relative_entries_and_grants_the_narrow_ones() {
    let fixture = Fixture::new();
    let home = fixture.host_root().join("home");
    let secret = home.join(".ssh/id_ed25519");
    let skipped = fixture.host_root().join("skipped/module");
    let first = fixture.host_root().join("first/module");
    let second = fixture.host_root().join("second/module");
    for path in [&secret, &skipped, &first, &second] {
        fs::create_dir_all(path.parent().expect("parent")).expect("create directory");
        fs::write(path, "SENTINEL").expect("write file");
    }
    let list = [
        relative_to_working_directory(skipped.parent().expect("parent")),
        first.parent().expect("parent").display().to_string(),
        home.display().to_string(),
        second.parent().expect("parent").display().to_string(),
    ]
    .join(":");
    let home = ("HOME", home.display().to_string());

    for variable in ["NODE_PATH", "SSL_CERT_DIR"] {
        let grants = grants_for(&fixture, &[home.clone(), (variable, list.clone())])
            .expect("a list is never refused");
        assert!(
            grants_read(&grants, &first) && grants_read(&grants, &second),
            "{variable}: {grants:?}"
        );
        assert!(
            !grants_read(&grants, &skipped) && !grants_read(&grants, &secret),
            "{variable}: {grants:?}"
        );
    }
}

#[test]
fn a_bare_orbit_bin_is_neither_refused_nor_granted() {
    let fixture = Fixture::new();
    // A file of that name in this process's working directory.
    let beside_orbit = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("Cargo.toml")
        .canonicalize()
        .expect("manifest");

    let grants = grants_for(&fixture, &[("ORBIT_BIN", "Cargo.toml".to_string())])
        .expect("a bare program name is not a path");
    assert!(!grants_read(&grants, &beside_orbit), "{grants:?}");

    let grants = grants_for(
        &fixture,
        &[("ORBIT_BIN", beside_orbit.display().to_string())],
    )
    .expect("an absolute path");
    assert!(grants_read(&grants, &beside_orbit), "{grants:?}");

    let error = grants_for(&fixture, &[("ORBIT_BIN", "./Cargo.toml".to_string())])
        .expect_err("a relative path is refused");
    assert!(
        matches!(&error, OrbitError::InvalidInput(message) if message.contains("ORBIT_BIN")),
        "{error:?}"
    );
}

#[test]
fn a_relative_program_path_is_refused() {
    let fixture = Fixture::new();
    let request = ExecRequest {
        program: "bin/tool".to_string(),
        ..fixture_request(&fixture)
    };

    let error = linux_landlock_boundary_grants(
        &orbit_common::Env::capture(),
        &request,
        &LandlockBoundary::default(),
    )
    .expect_err("a relative program path is refused");
    assert!(
        matches!(&error, OrbitError::InvalidInput(message) if message.contains("bin/tool")),
        "{error:?}"
    );
}

/// The file that starts is the one that was granted, not what `exec` would find
/// by searching the child's `PATH` from its working directory.
#[test]
fn a_bare_program_starts_from_an_absolute_path_entry() {
    if unenforceable() {
        return;
    }
    let fixture = Fixture::new();
    for name in ["uname", "only-in-workspace"] {
        let path = fixture.write(name, "#!/bin/sh\necho FROM_WORKSPACE\n");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make executable");
    }
    let boundary = LandlockBoundary {
        read: vec![fixture.root()],
        ..LandlockBoundary::default()
    };
    let spawn = |program: &str| {
        let request = ExecRequest {
            program: program.to_string(),
            args: Vec::new(),
            environment_mode: EnvironmentMode::ClearAndSet(vec![(
                "PATH".to_string(),
                ".:/usr/bin:/bin".to_string(),
            )]),
            ..fixture_request(&fixture)
        };
        spawn_under_linux_landlock_boundary(&orbit_common::Env::capture(), &request, &boundary, &[])
    };

    let output = Output::of(spawn("uname").expect("spawn"));
    output.assert_returned("Linux");
    output.assert_withheld("FROM_WORKSPACE");

    let error = spawn("only-in-workspace").expect_err("no absolute entry holds it");
    assert!(matches!(error, OrbitError::InvalidInput(_)), "{error:?}");
}
