#![allow(missing_docs)]
// Integration tests use unwrap/expect for fixture setup and print skip details.
#![allow(clippy::expect_used, clippy::print_stdout, clippy::unwrap_used)]
#![cfg(target_os = "linux")]

use orbit_common::OrbitError;
use orbit_exec::{
    BUNDLED_BWRAP_PATH, BwrapProbeOutcome, HOST_BWRAP_PATH, LINUX_STABLE_BUILD_MOUNT,
    LINUX_STABLE_WORKSPACE_MOUNT, LinuxBwrapCommand, LinuxBwrapMask, LinuxBwrapMountAuthority,
    LinuxBwrapPlan, LinuxBwrapPostRunGuard, LinuxBwrapScratchRemoval, LinuxBwrapSpawnRequest,
    WriteAnchorKind, bwrap_path, bwrap_program_for_audit, compile_linux_bwrap_argv,
    compile_linux_bwrap_argv_with_authority, existing_glob_matches,
    linux_bwrap_write_grant_diagnostic, linux_bwrap_write_grants, prepare_linux_bwrap_write_grants,
    probe_bwrap, spawn_under_linux_bwrap,
};
use orbit_types::policy::ResolvedFsProfile;
use orbit_types::workflow::{HostEvidenceReason, HostSandboxCommand, judge_host_test_output};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::symlink;
use std::process::Stdio;

/// Credential-mask compilation reads the launcher's HOME/CARGO_HOME, so an
/// in-process env guard cannot isolate it from parallel tests that only read
/// those variables. Re-execute exactly one fixture with its own home and env;
/// keep that home alive until the child (including its Bubblewrap child) exits.
fn run_in_isolated_environment(test_name: &str, ambient: &[(&str, &str)]) -> bool {
    const CHILD_ENV: &str = "ORBIT_BWRAP_FIXTURE_CHILD";
    if std::env::var(CHILD_ENV).as_deref() == Ok(test_name) {
        return false;
    }

    // A home under /tmp would disappear behind Bubblewrap's private tmpfs.
    let home = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("isolated home");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.path())
        .env(CHILD_ENV, test_name)
        .envs(ambient.iter().copied())
        .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
        .stdin(Stdio::null());
    let output = orbit_common::process::run_bounded_capped(
        &mut command,
        std::time::Duration::from_secs(30),
        1024 * 1024,
    )
    .expect("run isolated Bubblewrap fixture");
    orbit_common::test_env::assert_child_test_passed(
        test_name,
        output.status,
        output.stdout,
        output.stderr,
    );
    true
}

pub(super) fn profile(modify: Vec<String>) -> ResolvedFsProfile {
    ResolvedFsProfile {
        name: "test".to_string(),
        read: vec!["/**".to_string()],
        modify,
    }
}

/// Fresh `tempdir()/workspace` fixture, canonicalized so grant strings and
/// argv assertions compare against one stable spelling.
fn fresh_workspace() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let workspace = workspace.canonicalize().expect("canonical workspace");
    (temp, workspace)
}

/// Fresh `tempdir()/worktree` fixture for the worktree-profile scenarios,
/// which assert on uncanonicalized display strings.
fn fresh_worktree() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().expect("tempdir");
    let worktree = temp.path().join("worktree");
    std::fs::create_dir_all(&worktree).expect("worktree");
    (temp, worktree)
}

/// Probe Bubblewrap, reporting `case`'s deferral past output capture when
/// this host cannot create the namespaces. Call as
/// `let Some(probe) = probe_or_defer(case) else { return };`.
fn probe_or_defer(case: &str) -> Option<BwrapProbeOutcome> {
    let probe = probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(case, &probe.detail);
        return None;
    }
    Some(probe)
}

/// Spawn `plan` with piped stdout/stderr and wait for its captured output.
fn run_captured(
    plan: &LinuxBwrapPlan,
    env: &[(String, String)],
    cwd: Option<&std::path::Path>,
) -> std::process::Output {
    spawn_under_linux_bwrap(LinuxBwrapSpawnRequest {
        plan,
        env,
        cwd,
        stdin: Stdio::null(),
        stdout: Stdio::piped(),
        stderr: Stdio::piped(),
    })
    .expect("spawn")
    .wait_with_output()
    .expect("wait")
}

/// Spawn `plan` with discarded stdio and wait for its status.
fn run_status(
    plan: &LinuxBwrapPlan,
    env: &[(String, String)],
    cwd: Option<&std::path::Path>,
) -> std::process::ExitStatus {
    spawn_under_linux_bwrap(LinuxBwrapSpawnRequest {
        plan,
        env,
        cwd,
        stdin: Stdio::null(),
        stdout: Stdio::null(),
        stderr: Stdio::null(),
    })
    .expect("spawn")
    .wait()
    .expect("wait")
}

/// [ORB-10917] Bubblewrap forwards its own environment into the confined
/// program, so the launcher must hand it exactly the environment the
/// dispatcher composed. Ambient variables are injected into an isolated test
/// process rather than the parallel harness or read from the developer's shell.
#[test]
fn bwrap_child_gets_only_the_supplied_environment() {
    if run_in_isolated_environment(
        "linux_sandbox::bwrap_child_gets_only_the_supplied_environment",
        &[
            ("DATABASE_URL", "postgres://svc:hunter2@db.internal"),
            ("BILLING_ENDPOINT", "https://billing.internal.example"),
            ("ORB_10917_AMBIENT", "leaked"),
            ("ANTHROPIC_API_KEY", "[REDACTED]"),
        ],
    ) {
        return;
    }
    if probe_or_defer("bwrap_child_gets_only_the_supplied_environment").is_none() {
        return;
    }

    let (_temp, workspace) = fresh_workspace();
    let resolved = profile(vec![format!("{}/**", workspace.display())]);
    let plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &resolved,
        "/usr/bin/env",
        &[],
        Some(&workspace),
        false,
    )
    .expect("compile");

    let env = [
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("ORB_10917_SUPPLIED".to_string(), "present".to_string()),
    ];
    let output = run_captured(&plan, &env, Some(&workspace));
    let child_env = String::from_utf8_lossy(&output.stdout);

    assert!(
        child_env.contains("ORB_10917_SUPPLIED=present"),
        "supplied vars must reach the confined child: {child_env}"
    );
    for leaked in [
        "DATABASE_URL",
        "BILLING_ENDPOINT",
        "ORB_10917_AMBIENT",
        "ANTHROPIC_API_KEY",
    ] {
        assert!(
            !child_env.contains(leaked),
            "{leaked} must not reach a Bubblewrap-confined provider child: {child_env}"
        );
    }
}

/// The host filesystem stays readable under Bubblewrap, but the well-known
/// credential locations are masked: a confined child sees an empty `~/.ssh`,
/// no cargo token and no dashboard browser-session key (`~/.orbit/run`, which
/// a confined worker could otherwise exchange for a dashboard session) while
/// its worktree stays writable. The fake home lives
/// under the crate directory because the sandbox replaces `/tmp` with its own
/// tmpfs, which would hide a home created there and prove nothing.
#[test]
fn bwrap_child_cannot_read_credential_locations_but_writes_its_worktree() {
    if run_in_isolated_environment(
        "linux_sandbox::bwrap_child_cannot_read_credential_locations_but_writes_its_worktree",
        &[],
    ) {
        return;
    }
    if probe_or_defer("bwrap_child_cannot_read_credential_locations_but_writes_its_worktree")
        .is_none()
    {
        return;
    }

    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("isolated home"))
        .canonicalize()
        .expect("canonical home");
    std::fs::create_dir_all(home.join(".ssh")).expect("ssh dir");
    std::fs::create_dir_all(home.join(".cargo")).expect("cargo dir");
    std::fs::create_dir_all(home.join(".orbit/run")).expect("browser session dir");
    std::fs::write(home.join(".ssh/id_ed25519"), b"PRIVATE-KEY").expect("key");
    std::fs::write(home.join(".cargo/credentials.toml"), b"PUBLISH-TOKEN").expect("token");
    std::fs::write(home.join(".orbit/run/web-session.secret"), b"BROWSER-KEY")
        .expect("browser session key");
    let workspace_dir = tempfile::tempdir().expect("workspace tempdir");
    let workspace = workspace_dir
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let resolved = profile(vec![format!("{}/**", workspace.display())]);

    let script = format!(
        "cat '{home}/.ssh/id_ed25519' '{home}/.cargo/credentials.toml' \
         '{home}/.orbit/run/web-session.secret' 2>/dev/null; \
         echo \"ssh-listing:$(ls -A '{home}/.ssh')\"; \
         echo \"run-listing:$(ls -A '{home}/.orbit/run')\"; echo written > '{ws}/out.txt'",
        home = home.display(),
        ws = workspace.display()
    );
    let plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &resolved,
        "/bin/sh",
        &["-c".to_string(), script],
        Some(&workspace),
        false,
    )
    .expect("compile");
    let env = [("PATH".to_string(), "/usr/bin:/bin".to_string())];
    let output = run_captured(&plan, &env, Some(&workspace));
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        !stdout.contains("PRIVATE-KEY")
            && !stdout.contains("PUBLISH-TOKEN")
            && !stdout.contains("BROWSER-KEY"),
        "credential contents must not reach a confined child: {stdout}"
    );
    // `cat` names the path it could not open, so the listing is framed rather
    // than searched for the key's file name.
    assert!(
        stdout.lines().any(|line| line == "ssh-listing:"),
        "the masked ~/.ssh must list as empty: {stdout}"
    );
    assert!(
        stdout.lines().any(|line| line == "run-listing:"),
        "the masked ~/.orbit/run must list as empty: {stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("out.txt")).expect("worktree write"),
        "written\n",
        "the writable worktree must survive the credential masks"
    );
}

/// Default Linux browser profile roots are masked, while a file outside those
/// roots stays readable through the broad host read. The synthetic home lives
/// under the crate directory because Bubblewrap replaces `/tmp`.
///
/// Chrome, Chromium and Brave defaults are under `~/.config`. Firefox's
/// default is `~/.mozilla/firefox`. `XDG_CONFIG_HOME`, snap and flatpak copies
/// are outside this deny and are not what this fixture creates.
#[test]
fn bwrap_child_cannot_read_linux_browser_profiles_but_reads_a_workspace_file() {
    if run_in_isolated_environment(
        "linux_sandbox::bwrap_child_cannot_read_linux_browser_profiles_but_reads_a_workspace_file",
        &[],
    ) {
        return;
    }
    // Probe before creating the fixture. This lane bind-mounts the checkout at
    // a second path, and a credential directory created inside it is refused
    // as an alias before Bubblewrap starts. The owning host has no such alias.
    if probe_or_defer("bwrap_child_cannot_read_linux_browser_profiles_but_reads_a_workspace_file")
        .is_none()
    {
        return;
    }

    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("isolated home"))
        .canonicalize()
        .expect("canonical home");
    let profiles = [
        (
            ".config/google-chrome",
            "Default/Cookies",
            "CHROME-COOKIE-MARKER",
        ),
        (
            ".config/chromium",
            "Default/Cookies",
            "CHROMIUM-COOKIE-MARKER",
        ),
        (
            ".config/BraveSoftware/Brave-Browser",
            "Default/Cookies",
            "BRAVE-COOKIE-MARKER",
        ),
        (
            ".mozilla/firefox",
            "review.default/cookies.sqlite",
            "FIREFOX-COOKIE-MARKER",
        ),
    ];
    let mut marker_paths = Vec::new();
    for (root, relative, marker) in profiles {
        let path = home.join(root).join(relative);
        std::fs::create_dir_all(path.parent().expect("profile parent")).expect("browser profile");
        std::fs::write(&path, marker).expect("browser marker");
        marker_paths.push(path);
    }

    // Outside `/tmp` and outside the masked home, so the read-only bind of `/`
    // is what keeps this file visible. No write grant is required.
    let workspace_dir =
        tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("workspace tempdir");
    let workspace = workspace_dir
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let readable = workspace.join("readable.txt");
    std::fs::write(&readable, b"WORKSPACE-READABLE\n").expect("workspace file");
    let resolved = profile(vec![]);

    let script = format!(
        "cat {markers} '{readable}' 2>/dev/null; echo \"chrome-listing:$(ls -A '{chrome}')\"",
        markers = marker_paths
            .iter()
            .map(|path| format!("'{}'", path.display()))
            .collect::<Vec<_>>()
            .join(" "),
        readable = readable.display(),
        chrome = home.join(".config/google-chrome").display(),
    );
    let plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &resolved,
        "/bin/sh",
        &["-c".to_string(), script],
        Some(&workspace),
        false,
    )
    .expect("compile");
    for root in [
        ".config/google-chrome",
        ".config/chromium",
        ".config/BraveSoftware/Brave-Browser",
        ".mozilla/firefox",
    ] {
        let masked = home.join(root).display().to_string();
        assert!(
            plan.args
                .windows(2)
                .any(|pair| pair[0] == "--tmpfs" && pair[1] == masked),
            "the Linux browser root must be masked with --tmpfs: {masked} {:?}",
            plan.args
        );
    }

    let env = [("PATH".to_string(), "/usr/bin:/bin".to_string())];
    let output = run_captured(&plan, &env, Some(&workspace));
    let stdout = String::from_utf8_lossy(&output.stdout);

    for marker in [
        "CHROME-COOKIE-MARKER",
        "CHROMIUM-COOKIE-MARKER",
        "BRAVE-COOKIE-MARKER",
        "FIREFOX-COOKIE-MARKER",
    ] {
        assert!(
            !stdout.contains(marker),
            "browser profile contents must not reach a confined child ({marker}): {stdout}"
        );
    }
    assert!(
        stdout.contains("WORKSPACE-READABLE"),
        "a workspace file outside the browser roots must stay readable: {stdout}"
    );
    assert!(
        stdout.lines().any(|line| line == "chrome-listing:"),
        "the masked Chrome profile root must list as empty: {stdout}"
    );
}

/// A masked file (the clock credentials file) reads as empty from a confined
/// child while its siblings in the same directory stay readable, and a masked
/// file that does not exist yet is skipped rather than refusing the plan. The
/// fixture lives under the crate directory because the sandbox replaces
/// `/tmp` with its own tmpfs, which would hide the file and prove nothing.
#[test]
fn bwrap_child_cannot_read_a_masked_file_beside_readable_siblings() {
    if probe_or_defer("bwrap_child_cannot_read_a_masked_file_beside_readable_siblings").is_none() {
        return;
    }

    let global_dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("global root");
    let global = global_dir.path().canonicalize().expect("canonical global");
    let sentinel = global.join("state/plugin-broker/masked");
    std::fs::create_dir_all(&sentinel).expect("sentinel dir");
    let clock_env = global.join("clock.env");
    let absent = global.join("absent.env");
    std::fs::write(&clock_env, b"GITHUB_TOKEN=CLOCK-SECRET\n").expect("clock env");
    std::fs::write(global.join("clock.toml"), b"READABLE-SIBLING\n").expect("sibling");
    let workspace_dir = tempfile::tempdir().expect("workspace tempdir");
    let workspace = workspace_dir
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let mask = LinuxBwrapMask {
        sentinel,
        targets: Vec::new(),
        files: vec![clock_env.clone(), absent.clone()],
    };
    let script = format!(
        "cat '{global}/clock.env' '{global}/clock.toml'",
        global = global.display()
    );
    let plan = compile_linux_bwrap_argv_with_authority(
        &orbit_common::Env::capture(),
        &profile(vec![format!("{}/**", workspace.display())]),
        &LinuxBwrapCommand {
            program: "/bin/sh",
            args: &["-c".to_string(), script],
            cwd: Some(&workspace),
            managed_worktree: false,
        },
        Vec::new(),
        Some(&mask),
    )
    .expect("an absent masked file must not refuse the plan");
    assert!(
        !plan
            .args
            .iter()
            .any(|arg| arg == &absent.display().to_string()),
        "an absent masked file has nothing to mount over: {:?}",
        plan.args
    );
    let clock_env = clock_env.display().to_string();
    assert!(
        plan.args
            .windows(3)
            .any(|triple| triple == ["--dev-bind", "/dev/null", clock_env.as_str()]),
        "the present masked file must be covered by /dev/null: {:?}",
        plan.args
    );

    let env = [("PATH".to_string(), "/usr/bin:/bin".to_string())];
    let output = run_captured(&plan, &env, Some(&workspace));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // The /dev/null cover opens empty where bwrap may open device nodes, and
    // is refused where it binds without device access (the GitHub runner).
    // Both keep the contents out; anything else means the cover is missing.
    assert!(
        output.status.success() || stderr.contains("clock.env: Permission denied"),
        "the masked file must open empty or be refused: {output:?}"
    );
    assert!(
        !stdout.contains("CLOCK-SECRET"),
        "the masked file's contents must not reach a confined child: {stdout}"
    );
    assert!(
        stdout.contains("READABLE-SIBLING"),
        "a sibling of the masked file must stay readable: {stdout}"
    );
}

/// Explicit live regression for the validation-to-mount boundary. The host
/// name is replaced after its descriptor is opened; the child may modify only
/// that opened object, never the replacement now visible at the name.
#[test]
#[ignore = "requires a Linux host with working Bubblewrap user/mount namespaces"]
fn kernel_descriptor_mount_never_writes_the_replacement_object() {
    let probe = probe_bwrap();
    assert!(
        probe.available,
        "live boundary unvalidated: {}",
        probe.detail
    );
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    let target = root.join("orbit.db-wal");
    let original = root.join("original-wal");
    std::fs::write(&target, b"validated").expect("validated file");
    let source = std::fs::File::open(&target).expect("open validated authority");
    std::fs::rename(&target, &original).expect("move validated object");
    std::fs::write(&target, b"replacement").expect("replacement file");
    let resolved = profile(vec![target.display().to_string()]);
    let plan = compile_linux_bwrap_argv_with_authority(
        &orbit_common::Env::capture(),
        &resolved,
        &LinuxBwrapCommand {
            program: "/bin/sh",
            args: &[
                "-c".to_string(),
                format!("printf child > '{}'", target.display()),
            ],
            cwd: Some(&root),
            managed_worktree: false,
        },
        vec![LinuxBwrapMountAuthority {
            destination: target.clone(),
            source: std::sync::Arc::new(source),
        }],
        None,
    )
    .expect("compile descriptor plan");

    let status = run_status(&plan, &[], Some(&root));

    assert!(status.success());
    assert_eq!(std::fs::read(&original).expect("held object"), b"child");
    assert_eq!(std::fs::read(&target).expect("replacement"), b"replacement");
}

#[test]
fn trusted_resolution_never_consults_path() {
    let program = bwrap_program_for_audit();
    assert!(
        [HOST_BWRAP_PATH, BUNDLED_BWRAP_PATH].contains(&program),
        "the wrapper must be one of the two fixed trusted paths: {program}"
    );
    if let Some(path) = bwrap_path() {
        assert_eq!(path.to_string_lossy(), program);
    }
}

/// A private /tmp must preserve linked Git metadata without revealing the
/// primary checkout or unrelated scratch. Exercise ordinary absolute pointers
/// and relative pointers to a gitdir outside its common directory.
#[test]
fn tmp_linked_worktree_retains_git_without_exposing_host_scratch() {
    for managed in [false, true] {
        let temp = tempfile::tempdir_in("/tmp").expect("fixture under /tmp");
        let root = temp.path().canonicalize().expect("canonical root");
        let primary = root.join("primary");
        let workspace = root.join("workspace");
        fs::create_dir(&primary).expect("primary");
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = crate::git_test_support::command()
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .current_dir(cwd)
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "commit.gpgSign=false",
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.com",
                ])
                .args(args)
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout)
                .expect("git output")
                .trim()
                .to_string()
        };
        git(&primary, &["init", "--template="]);
        git(&primary, &["commit", "--allow-empty", "-m", "initial"]);
        git(
            &primary,
            &["worktree", "add", "-b", "leaf", workspace.to_str().unwrap()],
        );
        let expected_head = git(&workspace, &["rev-parse", "HEAD"]);
        let mut git_dir =
            std::path::PathBuf::from(git(&workspace, &["rev-parse", "--absolute-git-dir"]));
        let common = primary.join(".git");
        if managed {
            let relocated = root.join("detached-metadata");
            fs::rename(&git_dir, &relocated).expect("relocate per-worktree gitdir");
            fs::write(workspace.join(".git"), "gitdir: ../detached-metadata\n")
                .expect("relative gitdir");
            fs::write(relocated.join("commondir"), "../primary/.git\n")
                .expect("relative commondir");
            git_dir = relocated;
        }
        let unrelated = root.join("unrelated.txt");
        let main_content = primary.join("private.txt");
        fs::write(&unrelated, "host scratch").expect("unrelated file");
        fs::write(&main_content, "primary contents").expect("primary file");
        // Discover the checkout from a descendant, as Git itself does.
        let cwd = workspace.join("subdir");
        fs::create_dir(&cwd).expect("cwd");
        let resolved = profile(vec![format!("{}/**", workspace.display())]);
        let plan = compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved,
            "/bin/sh",
            &[
                "-c".to_string(),
                r#"
set -eu
git rev-parse HEAD
git cat-file -e 'HEAD^{commit}'
test ! -e "$UNRELATED"
test ! -e "$MAIN_CONTENT"
if printf poisoned > "$GITDIR/HEAD"; then exit 91; fi
if printf poisoned > "$COMMON/config"; then exit 92; fi
printf written > result.txt
"#
                .to_string(),
            ],
            Some(&cwd),
            managed,
        )
        .expect("compile linked-worktree plan");
        // This public-plan check runs even on a host without user namespaces.
        // It also covers independent gitdir/common-dir resolution above.
        for metadata in [&git_dir, &common] {
            let rendered = metadata.display().to_string();
            let bind = plan
                .args
                .windows(3)
                .find(|args| args[0] == "--ro-bind-fd" && args[2] == rendered)
                .expect("metadata source must use a descriptor-backed read-only bind");
            let fd = bind[1].parse::<i32>().expect("numeric metadata descriptor");
            assert!(
                unsafe { libc::fcntl(fd, libc::F_GETFD) } >= 0,
                "plan must retain Git metadata descriptor {fd}"
            );
            assert!(
                plan.args
                    .windows(2)
                    .position(|args| args == ["--tmpfs", "/tmp"])
                    .zip(
                        plan.args
                            .windows(3)
                            .position(|args| args[0] == "--ro-bind-fd" && args[2] == rendered)
                    )
                    .is_some_and(|(private_tmp, metadata_bind)| private_tmp < metadata_bind),
                "Git metadata must be rebound after the private /tmp"
            );
            assert!(
                !plan.args.windows(3).any(|args| {
                    args[0] == "--ro-bind" && args[1] == rendered && args[2] == rendered
                }),
                "Git metadata source paths must not be resolved after /tmp is hidden: {}",
                metadata.display()
            );
        }
        if probe_or_defer("tmp_linked_worktree_retains_git_without_exposing_host_scratch").is_none()
        {
            continue;
        }
        let output = run_captured(
            &plan,
            &[
                ("PATH".to_string(), "/usr/bin:/bin".to_string()),
                ("GIT_OPTIONAL_LOCKS".to_string(), "0".to_string()),
                ("GITDIR".to_string(), git_dir.display().to_string()),
                ("COMMON".to_string(), common.display().to_string()),
                ("UNRELATED".to_string(), unrelated.display().to_string()),
                (
                    "MAIN_CONTENT".to_string(),
                    main_content.display().to_string(),
                ),
            ],
            Some(&cwd),
        );
        assert!(
            output.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stdout)
                .expect("confined HEAD")
                .trim(),
            expected_head
        );
        assert_eq!(
            fs::read_to_string(cwd.join("result.txt")).expect("source write"),
            "written"
        );
        assert_eq!(
            git(&workspace, &["rev-parse", "HEAD"]),
            expected_head,
            "metadata must survive attempted writes"
        );
    }
}

/// The wrapper's trust rests on it being root-owned under root-owned
/// directories: the sandboxed agent runs as the invoking user, so even a
/// policy that binds the wrapper's own directory writable cannot let it
/// rewrite or replace the binary that confines the next dispatch.
#[test]
fn bwrap_child_cannot_modify_the_trusted_wrapper_even_with_its_directory_writable() {
    let Some(probe) = probe_or_defer(
        "bwrap_child_cannot_modify_the_trusted_wrapper_even_with_its_directory_writable",
    ) else {
        return;
    };
    let wrapper = std::path::PathBuf::from(&probe.trusted_path);
    let directory = wrapper.parent().expect("wrapper directory");
    // The writes below hit the host's real wrapper whenever the invoking user
    // may modify it, so only run when the premise (a different owner) holds.
    // SAFETY: geteuid cannot fail and touches no memory.
    let euid = unsafe { libc::geteuid() };
    let owner = std::fs::metadata(&wrapper).expect("wrapper metadata").uid();
    if euid == 0 || owner == euid {
        println!(
            "skipping trusted-wrapper write test: euid {euid} could modify the host wrapper \
             {} (owner {owner}); run as an unprivileged user",
            wrapper.display()
        );
        return;
    }
    let before = std::fs::read(&wrapper).expect("read wrapper");
    let resolved = profile(vec![format!("{}/**", directory.display())]);
    let script = format!(
        "if : >> '{w}'; then echo appended; fi; \
         if mv -f '{w}' '{w}.moved'; then echo renamed; fi; \
         if cp /bin/sh '{w}'; then echo replaced; fi",
        w = wrapper.display()
    );
    let plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &resolved,
        "/bin/sh",
        &["-c".to_string(), script],
        None,
        false,
    )
    .expect("compile");
    let output = run_captured(
        &plan,
        &[("PATH".to_string(), "/usr/bin:/bin".to_string())],
        None,
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.trim().is_empty(),
        "a sandboxed child modified the trusted wrapper: {stdout}"
    );
    assert_eq!(
        std::fs::read(&wrapper).expect("reread wrapper"),
        before,
        "the trusted wrapper changed on the host"
    );
}

/// A worktree-shaped profile: broad writable root, the blanket `.orbit` deny,
/// then whatever narrow re-allows the caller wants to exercise.
fn worktree_profile(worktree: &std::path::Path, reallows: Vec<String>) -> ResolvedFsProfile {
    let mut modify = vec![
        format!("{}/**", worktree.display()),
        format!("!{}/.orbit/**", worktree.display()),
    ];
    modify.extend(reallows);
    profile(modify)
}

#[test]
fn absent_anchor_kind_comes_from_rule_semantics_not_filename_shape() {
    let (_temp, worktree) = fresh_worktree();
    let orbit = worktree.join(".orbit");
    let resolved = worktree_profile(
        &worktree,
        vec![
            // Exact rules denote files, including extensionless names.
            orbit.join("config").display().to_string(),
            // Subtree rules denote directories, including dotted names.
            format!("{}/**", orbit.join("cache.v1").display()),
            // A file grant *beneath* a granted directory: the case the old
            // hardcoded `(path, kind)` table missed, because it matched the
            // directory entry by exact tuple and never created the parent.
            format!("{}/**", orbit.join("routines").display()),
        ],
    );

    let prepared =
        prepare_linux_bwrap_write_grants(&resolved, &worktree).expect("prepare policy grants");

    assert!(
        orbit.join("config").is_file(),
        "an absent extensionless exact grant must be materialized as a file"
    );
    assert!(
        orbit.join("cache.v1").is_dir(),
        "an absent dotted subtree grant must be materialized as a directory"
    );
    assert!(orbit.join("routines").is_dir());
    assert_eq!(prepared.created.len(), 3, "{:?}", prepared.created);
    assert!(
        prepared.unsatisfied.is_empty(),
        "{:?}",
        prepared.unsatisfied
    );

    // Every prepared anchor now mounts; nothing is dropped.
    let plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &resolved,
        "/bin/true",
        &[],
        Some(&worktree),
        true,
    )
    .expect("compile");
    assert!(plan.dropped_grants.is_empty(), "{:?}", plan.dropped_grants);
    let joined = plan.args.join(" ");
    for anchor in ["config", "cache.v1", "routines"] {
        assert!(
            joined.contains(&format!("--bind {0} {0}", orbit.join(anchor).display())),
            "missing re-allow mount for {anchor} in {joined}"
        );
    }
}

#[test]
fn ungranted_paths_are_never_materialized_and_report_the_deny_that_shadows_them() {
    let (_temp, worktree) = fresh_worktree();
    let orbit = worktree.join(".orbit");
    let resolved = worktree_profile(
        &worktree,
        vec![format!("{}/**", orbit.join("auto_tasks").display())],
    );

    prepare_linux_bwrap_write_grants(&resolved, &worktree).expect("prepare policy grants");

    // Granted sibling exists; the ungranted store does not, and preparation
    // must not invent it just because it sits under the same denied parent.
    assert!(orbit.join("auto_tasks").is_dir());
    assert!(
        !orbit.join("tasks").exists(),
        "a path the policy does not grant must never be materialized"
    );

    assert!(
        linux_bwrap_write_grant_diagnostic(&resolved, &orbit.join("auto_tasks/x.yaml"))
            .expect("diagnose granted path")
            .is_none()
    );
    let denied = linux_bwrap_write_grant_diagnostic(&resolved, &orbit.join("tasks/x.yaml"))
        .expect("diagnose ungranted path")
        .expect("ungranted path must be attributable");
    assert!(
        denied.contains("tasks/x.yaml") && denied.contains("denyModify rule"),
        "diagnostic must name the path and the deny that shadows it: {denied}"
    );
}

/// ADR-0286: auto-task *definitions* resolve through the runtime local root
/// (the worktree), while scheduler cursors and coordination state stay under
/// the shared root. Grant computation must keep those two roots apart: the
/// definition anchor is a narrow re-allow beneath the worktree's own `.orbit`
/// deny and is materialized here, while shared-root coordination state is a
/// host-owned broad root this layer never creates and never relocates into the
/// worktree.
#[test]
fn definition_and_cursor_roots_stay_separate_across_local_and_shared_orbit_dirs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let shared = temp.path().join("primary/.orbit");
    let worktree = shared.join("state/worktrees/orbit-jrun-test");
    std::fs::create_dir_all(&worktree).expect("worktree");
    let local_definitions = worktree.join(".orbit/auto_tasks");
    let shared_cursor_state = shared.join("state/auto-tasks.json");

    let resolved = worktree_profile(
        &worktree,
        vec![
            format!("{}/**", local_definitions.display()),
            shared_cursor_state.display().to_string(),
        ],
    );

    let grants = linux_bwrap_write_grants(&resolved).expect("derive grants");
    let definitions = grants
        .iter()
        .find(|grant| grant.anchor == local_definitions)
        .expect("definition grant resolves through the local root");
    assert_eq!(definitions.kind, WriteAnchorKind::Directory);

    assert!(
        grants
            .iter()
            .all(|grant| grant.anchor.starts_with(&worktree)),
        "cursor/coordination state under the shared root is never a worktree write grant: {grants:?}"
    );

    let prepared =
        prepare_linux_bwrap_write_grants(&resolved, &worktree).expect("prepare policy grants");

    assert_eq!(prepared.created, vec![local_definitions.clone()]);
    assert!(
        prepared.unsatisfied.is_empty(),
        "{:?}",
        prepared.unsatisfied
    );
    assert!(
        local_definitions.is_dir(),
        "definitions are materialized under the runtime local root"
    );
    assert!(
        !shared.join("auto_tasks").exists(),
        "the local-root definition grant must not reach into the shared root"
    );
    assert!(
        !shared_cursor_state.exists(),
        "shared-root coordination state is the host's to create, not the worktree preparer's"
    );

    // The cursor root is a broad host-owned root, not a narrow exception, so
    // compilation refuses to proceed until the host has materialized it. That
    // refusal is what keeps the two roots from collapsing into one.
    let error = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &resolved,
        "/bin/true",
        &[],
        Some(&worktree),
        true,
    )
    .expect_err("an absent host-owned root must fail closed");
    assert!(error.to_string().contains("auto-tasks.json"), "{error}");

    std::fs::write(&shared_cursor_state, "{}").expect("host materializes cursor state");
    let plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &resolved,
        "/bin/true",
        &[],
        Some(&worktree),
        true,
    )
    .expect("compile");
    let joined = plan.args.join(" ");
    assert!(joined.contains(&format!("--bind {0} {0}", shared_cursor_state.display())));
    assert!(joined.contains(&format!("--bind {0} {0}", local_definitions.display())));
}

/// Symlink-escape rows: preparation fails closed when the Orbit root, an
/// intermediate anchor, or the final anchor resolves through a symlink.
#[test]
fn write_grants_reject_symlink_escapes_table() {
    let temp = tempfile::tempdir().expect("tempdir");

    // Row: write_grant_preparation_rejects_symlink_escape.
    {
        let worktree = temp.path().join("escape-root");
        let outside = temp.path().join("escape-root-outside");
        std::fs::create_dir_all(&worktree).expect("worktree");
        std::fs::create_dir_all(&outside).expect("outside");
        symlink(&outside, worktree.join(".orbit")).expect("symlink Orbit root");
        let resolved = worktree_profile(
            &worktree,
            vec![worktree.join(".orbit/config.toml").display().to_string()],
        );

        let error = prepare_linux_bwrap_write_grants(&resolved, &worktree)
            .expect_err("row escape-root: symlink escape must fail closed");

        assert!(error.to_string().contains("resolves through symlink"));
        assert!(!outside.join("config.toml").exists());
    }

    // Row: existing_write_grant_rejects_intermediate_symlink_escape.
    {
        let worktree = temp.path().join("escape-intermediate");
        let outside = temp.path().join("escape-intermediate-outside");
        std::fs::create_dir_all(&worktree).expect("worktree");
        std::fs::create_dir_all(&outside).expect("outside");
        std::fs::write(outside.join("config.toml"), "outside").expect("outside target");
        symlink(&outside, worktree.join(".orbit")).expect("symlink Orbit root");
        let resolved = worktree_profile(
            &worktree,
            vec![worktree.join(".orbit/config.toml").display().to_string()],
        );

        let error = prepare_linux_bwrap_write_grants(&resolved, &worktree)
            .expect_err("row escape-intermediate: an existing target through an intermediate symlink must fail closed");

        let message = error.to_string();
        assert!(message.contains("config.toml"), "{message}");
        assert!(message.contains("resolves through symlink"), "{message}");
        assert_eq!(
            std::fs::read_to_string(outside.join("config.toml")).expect("outside unchanged"),
            "outside"
        );
    }

    // Row: existing_write_grant_rejects_final_symlink.
    {
        let worktree = temp.path().join("escape-final");
        let orbit = worktree.join(".orbit");
        let outside = temp.path().join("escape-final-outside.toml");
        std::fs::create_dir_all(&orbit).expect("Orbit root");
        std::fs::write(&outside, "outside").expect("outside target");
        symlink(&outside, orbit.join("config.toml")).expect("symlink final anchor");
        let resolved = worktree_profile(
            &worktree,
            vec![orbit.join("config.toml").display().to_string()],
        );

        let error = prepare_linux_bwrap_write_grants(&resolved, &worktree)
            .expect_err("row escape-final: a final symlink must fail closed");

        let message = error.to_string();
        assert!(message.contains("config.toml"), "{message}");
        assert!(message.contains("resolves through symlink"), "{message}");
    }
}

/// Argv-ordering rows: deterministic output with denies after the writable
/// parent, narrow re-allows after the `.orbit` deny, and last-match-wins
/// materialization of effective grants.
#[test]
fn argv_ordering_table() {
    let temp = tempfile::tempdir().expect("tempdir");

    // Row: argv_is_deterministic_and_orders_denies_after_writable_parent.
    {
        let workspace = temp.path().join("ordering-deterministic");
        let denied = workspace.join(".orbit");
        std::fs::create_dir_all(&denied).expect("create fixture");
        let resolved = profile(vec![
            format!("{}/**", workspace.display()),
            format!("!{}/**", denied.display()),
        ]);

        let plan = compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved,
            "/bin/true",
            &[],
            Some(&workspace),
            false,
        )
        .expect("compile");
        let joined = plan.args.join(" ");
        for required in [
            "--die-with-parent",
            "--new-session",
            "--unshare-all",
            "--share-net",
            "--ro-bind / /",
            "--dev /dev",
            "--proc /proc",
            "--tmpfs /tmp",
        ] {
            assert!(
                joined.contains(required),
                "row deterministic: missing `{required}` in {joined}"
            );
        }
        let writable = joined.find(&format!("--bind {0} {0}", workspace.display()));
        let readonly = joined.find(&format!("--ro-bind {0} {0}", denied.display()));
        assert!(writable.is_some_and(|index| readonly.is_some_and(|deny| index < deny)));

        let repeated = compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved,
            "/bin/true",
            &[],
            Some(&workspace),
            false,
        )
        .expect("compile twice");
        assert_eq!(plan, repeated);
    }

    // Row: argv_reallows_only_narrow_existing_paths_after_orbit_deny.
    {
        let workspace = temp.path().join("ordering-reallows");
        let orbit = workspace.join(".orbit");
        let resources = orbit.join("resources");
        let tasks = orbit.join("tasks");
        std::fs::create_dir_all(&resources).expect("create resources");
        std::fs::create_dir_all(&tasks).expect("create tasks");

        let resolved = profile(vec![
            format!("{}/**", workspace.display()),
            format!("!{}/**", orbit.display()),
            format!("{}/**", resources.display()),
            orbit.join("missing-config.toml").display().to_string(),
            // A later positive ancestor is not a narrow exception and must not
            // mask the read-only `.orbit` mount.
            format!("{}/**", workspace.display()),
            format!("{}/**", tasks.display()),
        ]);
        let plan = compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved,
            "/bin/true",
            &[],
            Some(&workspace),
            false,
        )
        .expect("compile");
        let joined = plan.args.join(" ");
        let orbit_readonly = joined
            .find(&format!("--ro-bind {0} {0}", orbit.display()))
            .expect("orbit deny mount");
        let resources_writable = joined
            .find(&format!("--bind {0} {0}", resources.display()))
            .expect("resources re-allow mount");
        let tasks_writable = joined
            .find(&format!("--bind {0} {0}", tasks.display()))
            .expect("trusted store re-allow mount");

        assert!(orbit_readonly < resources_writable);
        assert!(orbit_readonly < tasks_writable);
        assert!(
            !joined.contains("missing-config.toml"),
            "row reallows: a missing narrow exception is skipped instead of making every sandbox invocation fail"
        );
        let dropped = plan
            .dropped_grants
            .iter()
            .find(|grant| grant.anchor.ends_with("missing-config.toml"))
            .expect("a skipped narrow exception must be reported, never silently dropped");
        assert_eq!(
            dropped.rule,
            orbit.join("missing-config.toml").display().to_string()
        );
        assert_eq!(
            joined
                .match_indices(&format!("--bind {0} {0}", workspace.display()))
                .count(),
            2,
            "row reallows: both broad profile entries are emitted before the deny, never as a re-allow: {joined}"
        );
        let last_workspace = joined
            .rfind(&format!("--bind {0} {0}", workspace.display()))
            .expect("workspace bind");
        assert!(last_workspace < orbit_readonly);
    }

    // Row: materialization_uses_final_last_match_wins_decision.
    {
        let worktree = temp.path().join("ordering-materialization");
        let orbit = worktree.join(".orbit");
        std::fs::create_dir_all(&worktree).expect("worktree");
        let denied_file = orbit.join("workspace-denied");
        let partially_writable = orbit.join("cache.v1");
        let resolved = worktree_profile(
            &worktree,
            vec![
                denied_file.display().to_string(),
                format!("!{}", denied_file.display()),
                format!("{}/**", partially_writable.display()),
                format!("!{}/private/**", partially_writable.display()),
            ],
        );

        let grants = linux_bwrap_write_grants(&resolved).expect("derive effective grants");
        assert!(
            grants.iter().all(|grant| grant.anchor != denied_file),
            "row last-match: a later exact deny must remove the shadowed materialization candidate: {grants:?}"
        );
        assert!(
            grants
                .iter()
                .any(|grant| grant.anchor == partially_writable),
            "row last-match: a narrower child deny must preserve the writable remainder: {grants:?}"
        );

        let prepared = prepare_linux_bwrap_write_grants(&resolved, &worktree)
            .expect("prepare effective grants");
        assert!(!denied_file.exists());
        assert!(partially_writable.is_dir());
        assert_eq!(prepared.created, vec![partially_writable.clone()]);

        let plan = compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved,
            "/bin/true",
            &[],
            Some(&worktree),
            true,
        )
        .expect("compile");
        assert!(
            plan.dropped_grants
                .iter()
                .all(|grant| grant.anchor != denied_file),
            "row last-match: a finally denied rule is not an unsatisfied grant: {:?}",
            plan.dropped_grants
        );
    }
}

/// Stable-mount rows: managed worktrees bind the stable workspace and build
/// mounts for the writable root, and a subdirectory grant never exposes
/// ungranted roots through those aliases.
/// [ORB-11259] Managed worktrees get stable `/tmp` workspace and build mounts
/// so compiler caches can key on path-independent prefixes.
#[test]
fn stable_mount_table() {
    let temp = tempfile::tempdir().expect("tempdir");

    // Row: managed_worktree_argv_binds_stable_workspace_and_build_mounts.
    {
        let workspace = temp.path().join("stable-managed");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        let resolved = profile(vec![format!("{}/**", workspace.display())]);

        let reviewer = profile(Vec::new());
        // Neither a direct invocation nor a read-only managed profile may
        // grow the stable toolchain mounts.
        for (case, profile, managed) in
            [("direct", &resolved, false), ("reviewer", &reviewer, true)]
        {
            let plan = compile_linux_bwrap_argv(
                &orbit_common::Env::capture(),
                profile,
                "/bin/true",
                &[],
                Some(&workspace),
                managed,
            )
            .unwrap_or_else(|error| panic!("compile {case} without stable mounts: {error}"));
            let joined = plan.args.join(" ");
            assert!(
                !joined.contains(LINUX_STABLE_WORKSPACE_MOUNT),
                "row stable ({case}): must not grow the stable toolchain mounts: {joined}"
            );
        }

        let managed = compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved,
            "/bin/true",
            &[],
            Some(&workspace),
            true,
        )
        .expect("compile managed");
        let joined = managed.args.join(" ");
        let cwd = workspace.canonicalize().expect("canonical workspace");
        let target = cwd.join("target");
        assert!(target.is_dir(), "managed compile must create target/");
        assert!(
            joined.contains(&format!("--dir {LINUX_STABLE_WORKSPACE_MOUNT}")),
            "row stable: missing workspace mount dir in {joined}"
        );
        assert!(
            joined.contains(&format!(
                "--bind {} {LINUX_STABLE_WORKSPACE_MOUNT}",
                cwd.display()
            )),
            "row stable: missing workspace bind in {joined}"
        );
        let build_fd = managed.args.windows(3).find_map(|args| {
            (args[0] == "--bind-fd" && args[2] == LINUX_STABLE_BUILD_MOUNT).then_some(&args[1])
        });
        let source = fs::metadata(format!(
            "/proc/self/fd/{}",
            build_fd.expect("build bind fd")
        ))
        .expect("retained build bind source");
        let target = fs::metadata(target).expect("build cache directory");
        assert_eq!((source.dev(), source.ino()), (target.dev(), target.ino()));
        assert!(
            joined.contains(&format!("--chdir {}", cwd.display())),
            "row stable: provider agent cwd must stay on the worktree, not the stable alias: {joined}"
        );
        assert!(
            !joined.contains(&format!("--chdir {LINUX_STABLE_WORKSPACE_MOUNT}")),
            "row stable: do not remap provider agent cwd onto the stable workspace mount: {joined}"
        );
    }

    // Row: managed_worktree_subdirectory_grant_does_not_expose_writable_stable_aliases.
    {
        let workspace = temp.path().join("stable-subdirectory");
        let docs = workspace.join("docs");
        let drafts = docs.join("drafts");
        std::fs::create_dir_all(&drafts).expect("create docs fixture");
        std::fs::create_dir_all(workspace.join("src")).expect("create ungranted source directory");
        std::fs::create_dir_all(workspace.join("target"))
            .expect("create ungranted build directory");
        let workspace = workspace.canonicalize().expect("canonical workspace");
        let docs = workspace.join("docs").display().to_string();
        let drafts = workspace.join("docs/drafts").display().to_string();
        let resolved = profile(vec![format!("{docs}/**"), format!("!{drafts}/**")]);

        let plan = compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved,
            "/bin/true",
            &[],
            Some(&workspace),
            true,
        )
        .expect("compile subdirectory-only managed profile");
        assert!(
            plan.args
                .windows(3)
                .any(|args| args == ["--bind", &docs, &docs]),
            "row subdirectory: the granted docs directory must stay writable: {:?}",
            plan.args
        );
        assert!(
            plan.args
                .windows(3)
                .any(|args| args == ["--ro-bind", &drafts, &drafts]),
            "row subdirectory: the explicit drafts deny must remain read-only: {:?}",
            plan.args
        );
        for alias in [LINUX_STABLE_WORKSPACE_MOUNT, LINUX_STABLE_BUILD_MOUNT] {
            assert!(
                !plan.args.iter().any(|arg| arg == alias),
                "row subdirectory: a subdirectory grant must not expose ungranted src/ or target/ through {alias}: {:?}",
                plan.args
            );
        }

        let nested_cwd = workspace.join("docs");
        let nested_plan = compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved,
            "/bin/true",
            &[],
            Some(&nested_cwd),
            true,
        )
        .expect("compile cwd inside the writable root");
        for alias in [LINUX_STABLE_WORKSPACE_MOUNT, LINUX_STABLE_BUILD_MOUNT] {
            assert!(
                nested_plan.args.iter().any(|arg| arg == alias),
                "row subdirectory: a cwd inside the granted subtree must retain {alias}: {:?}",
                nested_plan.args
            );
        }
    }
}

/// Direct-invocation policy rows: absent denies fail closed, existing denies
/// mount read-only while absent denies outside the write root need nothing,
/// and a crafted `commondir` pointing at host `/tmp` is refused the same way.
/// (The no-modify no-bind row lives in the dotenv kernel test; the
/// overlapping-deny refusal there is identical to the removed fails_closed
/// row.)
#[test]
fn direct_invocation_policy_table() {
    let (temp, workspace) = fresh_workspace();

    // Row direct_invocation_fails_closed_for_overlapping_non_subtree_deny is not
    // repeated here: its profile and refusal are identical to the unsafe-profile
    // check in kernel_enforces_existing_and_new_protected_env_paths (strict
    // subset, same "non-subtree denyModify" refusal without bwrap).
    // Row: direct_invocation_refuses_absent_exact_and_subtree_denies_under_writable_root.
    // Runs before the mounts row creates these paths.
    for denied in [
        workspace.join("Cargo.lock").display().to_string(),
        format!("{}/**", workspace.join("secrets").display()),
    ] {
        let resolved = profile(vec![
            format!("{}/**", workspace.display()),
            format!("!{denied}"),
        ]);
        let error = compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved,
            "/bin/true",
            &[],
            Some(&workspace),
            false,
        )
        .expect_err(
            "row refuses_absent: an absent deny beneath a writable root must refuse before spawn",
        );
        assert!(matches!(error, OrbitError::PolicyDenied(_)), "{error}");
        assert!(
            !workspace.join("Cargo.lock").exists() && !workspace.join("secrets").exists(),
            "row refuses_absent: compilation must not create denied paths"
        );

        let mut managed = compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved,
            "/bin/true",
            &[],
            Some(&workspace),
            true,
        )
        .expect("row refuses_absent: managed worktree retains the post-run guard");
        assert!(managed.take_post_run_guard().is_some());
    }

    // Row: direct_invocation_mounts_existing_denies_and_allows_nonoverlapping_absent_denies.
    let outside = temp.path().join("outside");
    let secrets = workspace.join("secrets");
    let lock = workspace.join("Cargo.lock");
    std::fs::create_dir_all(&secrets).expect("existing subtree");
    std::fs::create_dir_all(&outside).expect("outside root");
    std::fs::write(&lock, "locked").expect("existing file");
    let resolved = profile(vec![
        format!("{}/**", workspace.display()),
        format!("!{}/**", secrets.display()),
        format!("!{}", lock.display()),
        format!("!{}/**", outside.join("absent").display()),
        format!("!{}", outside.join("absent.lock").display()),
    ]);
    let mut plan = compile_linux_bwrap_argv(&orbit_common::Env::capture(), &resolved, "/bin/true", &[], Some(&workspace), false)
        .expect(
            "row mounts_existing: existing denies mount and absent denies outside the write root need no mount",
        );
    let mounts: Vec<_> = plan
        .args
        .windows(3)
        .filter(|args| args[0] == "--ro-bind")
        .collect();
    for path in [&secrets, &lock] {
        let rendered = path.display().to_string();
        assert!(
            mounts
                .iter()
                .any(|args| args[1] == rendered && args[2] == rendered),
            "row mounts_existing: missing read-only deny mount for {}",
            path.display()
        );
    }
    assert_eq!(plan.take_post_run_guard(), None);

    let simple = profile(vec![format!("{}/**", workspace.display())]);
    compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &simple,
        "/bin/true",
        &[],
        Some(&workspace),
        false,
    )
    .expect("row mounts_existing: a direct writable plan without denies remains supported");

    // Row: git_metadata_pointer_cannot_restore_host_tmp_wholesale.
    let fixture = tempfile::tempdir_in("/tmp").expect("fixture");
    let pointer_workspace = fixture.path().join("workspace");
    let pointer_git = fixture.path().join("metadata");
    std::fs::create_dir(&pointer_workspace).expect("workspace");
    std::fs::create_dir(&pointer_git).expect("metadata");
    std::fs::write(pointer_workspace.join(".git"), "gitdir: ../metadata\n").expect("gitdir");
    std::fs::write(pointer_git.join("commondir"), "/tmp\n").expect("commondir");
    let error = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &profile(Vec::new()),
        "/bin/true",
        &[],
        Some(&pointer_workspace),
        false,
    )
    .expect_err("row git_pointer: a crafted common directory must not reveal all host scratch");
    assert!(matches!(error, OrbitError::PolicyDenied(_)), "{error}");
}

/// [ORB-24174] Exact-file sqlite grants under the workspace (the resident
/// cycle's `semantic.db` bind-fd grants) cannot create a `.env`, so a direct
/// invocation under the shipped `**/.env` denies compiles; a directory grant
/// under the same prefix, or an exact grant of a `.env` file itself, still
/// refuses.
#[test]
fn direct_invocation_allows_exact_file_grants_but_refuses_directory_grants() {
    let (_temp, workspace) = fresh_workspace();
    let state = workspace.join(".orbit/state");
    std::fs::create_dir_all(&state).expect("create state dir");
    let mut modify: Vec<String> = Vec::new();
    for name in ["semantic.db", "semantic.db-wal", "semantic.db-shm"] {
        let file = state.join(name);
        std::fs::write(&file, "db").expect("create semantic grant file");
        modify.push(file.display().to_string());
    }
    for deny in ["**/.env", "**/.env.*", "**/*.env", "**/*.env.*"] {
        modify.push(format!("!{}/{deny}", workspace.display()));
    }
    compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &profile(modify.clone()),
        "/bin/true",
        &[],
        Some(&workspace),
        false,
    )
    .expect("exact-file semantic.db grants must not trip the non-subtree .env deny");

    // A directory/subtree grant under the workspace can create a `.env`.
    let mut dir_modify = modify.clone();
    dir_modify.push(format!("{}/**", state.display()));
    let error = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &profile(dir_modify),
        "/bin/true",
        &[],
        Some(&workspace),
        false,
    )
    .expect_err("directory grant under the deny prefix must still refuse");
    assert!(
        error.to_string().contains("non-subtree denyModify"),
        "{error}"
    );

    // An exact grant of a `.env` file itself can modify a denied path.
    let env_file = workspace.join(".env");
    std::fs::write(&env_file, "secret").expect("create .env file");
    let mut env_modify = modify;
    env_modify.push(env_file.display().to_string());
    let error = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &profile(env_modify),
        "/bin/true",
        &[],
        Some(&workspace),
        false,
    )
    .expect_err("exact .env grant must still refuse");
    assert!(
        error.to_string().contains("non-subtree denyModify"),
        "{error}"
    );

    // A hard link gives the exact sqlite grant another name at the denied
    // path. Path matching alone cannot establish that the writable inode is
    // separate from a protected `.env` file, so this must fail closed too.
    let database = state.join("semantic.db");
    std::fs::remove_file(&database).expect("remove standalone semantic database");
    std::fs::hard_link(&env_file, &database).expect("link semantic grant to denied .env");
    let mut hard_link_modify = vec![database.display().to_string()];
    for name in ["semantic.db-wal", "semantic.db-shm"] {
        hard_link_modify.push(state.join(name).display().to_string());
    }
    for deny in ["**/.env", "**/.env.*", "**/*.env", "**/*.env.*"] {
        hard_link_modify.push(format!("!{}/{deny}", workspace.display()));
    }
    let error = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &profile(hard_link_modify),
        "/bin/true",
        &[],
        Some(&workspace),
        false,
    )
    .expect_err("a hard-linked exact grant must not write through a denied .env path");
    assert!(
        error.to_string().contains("non-subtree denyModify"),
        "{error}"
    );
}

/// [ORB-11257] A read-only direct invocation can compile default dotenv glob
/// denials. Live Bubblewrap must leave an existing match intact and refuse a
/// newly created matching path; a write-capable sibling still fails closed.
/// Also hosts the allows row (fewer-denies no-bind) and the fails_closed
/// refusal, whose profile and message are identical to the unsafe check here.
#[test]
fn kernel_enforces_existing_and_new_protected_env_paths_for_read_only_direct_invocation() {
    let (_temp, workspace) = fresh_workspace();
    let existing = workspace.join(".env");
    let created = workspace.join("new.env");
    std::fs::write(&existing, "secret").expect("write existing protected path");
    let read_only = profile(vec![
        format!("!{}/**/.env", workspace.display()),
        format!("!{}/**/.env.*", workspace.display()),
        format!("!{}/**/*.env", workspace.display()),
        format!("!{}/**/*.env.*", workspace.display()),
    ]);
    let unsafe_profile = profile(vec![
        format!("{}/**", workspace.display()),
        format!("!{}/**/*.env", workspace.display()),
    ]);
    let error = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &unsafe_profile,
        "/bin/true",
        &[],
        None,
        false,
    )
    .expect_err("direct invocation must fail closed for unsafe profiles");
    assert!(error.to_string().contains("non-subtree denyModify"));

    let script = format!(
        "! printf overwritten > '{existing}'; ! printf created > '{created}'; test -r '{existing}'",
        existing = existing.display(),
        created = created.display()
    );
    let plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &read_only,
        "/bin/sh",
        &["-c".to_string(), script],
        Some(&workspace),
        false,
    )
    .expect("compile read-only direct invocation");
    assert!(
        !plan.args.iter().any(|arg| arg == "--bind"),
        "a no-modify profile must not gain a writable bind: {:?}",
        plan.args
    );
    // Row direct_invocation_allows_non_subtree_denies_without_writable_roots:
    // the same no-bind property with fewer denies.
    let narrow = profile(vec![
        format!("!{}/**/.env", workspace.display()),
        format!("!{}/**/*.env", workspace.display()),
    ]);
    let narrow_plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &narrow,
        "/bin/true",
        &[],
        None,
        false,
    )
    .expect("row allows: a read-only direct invocation needs no mount-based write exclusion");
    assert!(
        !narrow_plan.args.iter().any(|arg| arg == "--bind"),
        "row allows: a no-modify profile must not gain a writable bind: {:?}",
        narrow_plan.args
    );

    if probe_or_defer(
        "kernel_enforces_existing_and_new_protected_env_paths_for_read_only_direct_invocation",
    )
    .is_none()
    {
        return;
    }
    let status = run_status(&plan, &[], Some(&workspace));
    assert!(status.success());
    assert_eq!(
        std::fs::read_to_string(&existing).expect("read existing protected path"),
        "secret"
    );
    assert!(
        !created.exists(),
        "newly created matching protected path must stay absent"
    );
}

/// Row driver for [`absent_deny_enforcement_table`]: a child-created subtree
/// root or exact file is refused by the post-run guard.
fn assert_absent_deny_enforced(
    case: &str,
    workspace: &std::path::Path,
    modify: Vec<String>,
    script: &str,
    created: &std::path::Path,
) {
    let resolved = profile(modify);
    let guard = LinuxBwrapPostRunGuard::capture(&resolved).expect("capture");

    let probe = probe_bwrap();
    if probe.available {
        let plan = compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved,
            "/bin/sh",
            &["-c".to_string(), script.to_string()],
            Some(workspace),
            true,
        )
        .expect("compile");
        let _ = run_status(&plan, &[], Some(workspace));
    } else {
        orbit_exec::report_bwrap_deferral(
            case,
            &format!(
                "{}; applying the child script on the host instead",
                probe.detail
            ),
        );
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir(workspace)
            .status()
            .expect("host script");
        assert!(status.success(), "[{case}] host script failed: {status}");
    }

    let write_blocked = !created.exists();
    match guard {
        Some(guard) => match guard.verify(None) {
            Ok(_) => assert!(
                write_blocked,
                "[{case}] child created {} and the post-run guard accepted it",
                created.display()
            ),
            Err(OrbitError::PolicyDenied(message)) => {
                assert!(
                    message.contains("before commit"),
                    "[{case}] PolicyDenied must name the post-run check: {message}"
                );
            }
            Err(other) => panic!("[{case}] expected PolicyDenied, got {other}"),
        },
        None => assert!(
            write_blocked,
            "[{case}] no post-run guard and the child created {}",
            created.display()
        ),
    }
}

/// Absent-deny rows: a child-created subtree root and a child-created exact
/// file are both refused by the post-run guard.
#[test]
fn absent_deny_enforcement_table() {
    for case in ["subtree", "exact"] {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        let (modify, script, created) = if case == "subtree" {
            assert!(!workspace.join("secrets").exists());
            (
                vec![
                    format!("{}/**", workspace.display()),
                    format!("!{}/secrets/**", workspace.display()),
                ],
                "mkdir -p secrets && touch secrets/x",
                workspace.join("secrets/x"),
            )
        } else {
            let created = workspace.join("Cargo.lock");
            assert!(!created.exists());
            (
                vec![
                    format!("{}/**", workspace.display()),
                    format!("!{}", created.display()),
                ],
                "touch Cargo.lock",
                created,
            )
        };
        assert_absent_deny_enforced(
            &format!("absent_deny/{case}"),
            &workspace,
            modify,
            script,
            &created,
        );
    }
}

#[test]
fn kernel_enforces_allowed_outside_and_subtree_writes_when_available() {
    if probe_or_defer("kernel_enforces_allowed_outside_and_subtree_writes_when_available").is_none()
    {
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let denied = workspace.join(".orbit");
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&denied).expect("create denied root");
    std::fs::create_dir_all(&outside).expect("create outside root");
    let allowed_file = workspace.join("allowed.txt");
    let outside_file = outside.join("outside.txt");
    let denied_file = denied.join("denied.txt");
    let existing_file = denied.join("existing.txt");
    std::fs::write(&existing_file, "before").expect("existing denied file");
    std::fs::create_dir(denied.join("tmp")).expect("artifact scratch root");
    let resolved = profile(vec![
        format!("{}/**", workspace.display()),
        format!("!{}/**", denied.display()),
        format!("{}/**", denied.join("tmp").display()),
    ]);
    // Recovery seeds this ignored root before launch. A direct invocation has
    // no post-run guard: the kernel must refuse both new and existing writes,
    // including moving the deny root aside to plant a replacement.
    let script = r#"
set -eu
deny() { if "$@"; then echo "unexpected write: $*" >&2; exit 91; fi; }
printf allowed > "$WORKSPACE/allowed.txt"
printf scratch > "$DENIED/tmp/log.txt"
deny sh -c 'printf outside > "$1/outside.txt"' sh "$OUTSIDE"
deny sh -c 'printf denied > "$1/denied.txt"' sh "$DENIED"
deny sh -c 'printf changed > "$1/existing.txt"' sh "$DENIED"
deny mkdir "$DENIED/nested"
deny mv "$DENIED" "$WORKSPACE/orbit-moved"
"#;
    let mut plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &resolved,
        "/bin/sh",
        &["-c".to_string(), script.to_string()],
        Some(&workspace),
        false,
    )
    .expect("compile");
    assert!(
        plan.take_post_run_guard().is_none(),
        "this is a direct invocation"
    );
    let status = run_status(
        &plan,
        &[
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ("WORKSPACE".to_string(), workspace.display().to_string()),
            ("OUTSIDE".to_string(), outside.display().to_string()),
            ("DENIED".to_string(), denied.display().to_string()),
        ],
        Some(&workspace),
    );
    assert!(status.success());
    assert_eq!(
        std::fs::read_to_string(allowed_file).expect("allowed write"),
        "allowed"
    );
    assert!(!outside_file.exists());
    assert!(!denied_file.exists());
    assert_eq!(
        std::fs::read_to_string(existing_file).expect("unchanged denied file"),
        "before"
    );
    assert!(!denied.join("nested").exists());
    assert!(!workspace.join("orbit-moved").exists());
    assert_eq!(
        std::fs::read_to_string(denied.join("tmp/log.txt")).expect("artifact scratch write"),
        "scratch"
    );
}

#[test]
fn kernel_enforces_versioned_orbit_exceptions_and_protected_stores_when_available() {
    if probe_or_defer(
        "kernel_enforces_versioned_orbit_exceptions_and_protected_stores_when_available",
    )
    .is_none()
    {
        return;
    }

    let (_temp, workspace) = fresh_workspace();
    let orbit = workspace.join(".orbit");
    for directory in [
        "resources",
        "state",
        "tasks",
        "adrs",
        "frictions",
        "future-store",
    ] {
        std::fs::create_dir_all(orbit.join(directory)).expect("create Orbit fixture directory");
    }
    for file in [
        "config.yaml",
        "orbit.db",
        "config.lock",
        "state/run.json",
        "tasks/task.yaml",
        "adrs/adr.yaml",
        "frictions/friction.md",
        "future-store/record.json",
        "resources/private.env",
    ] {
        std::fs::write(orbit.join(file), "before").expect("create Orbit fixture file");
    }

    let resolved = profile(vec![
        format!("{}/**", workspace.display()),
        format!("!{}/**", orbit.display()),
        format!("{}/**", orbit.join("auto_tasks").display()),
        format!("{}/**", orbit.join("routines").display()),
        orbit.join("config.yaml").display().to_string(),
        orbit.join("config.toml").display().to_string(),
        format!("{}/**", orbit.join("resources").display()),
        format!("!{}/**/*.env", workspace.display()),
    ]);
    assert!(!orbit.join("config.toml").exists());
    assert!(!orbit.join("routines").exists());
    assert!(!orbit.join("auto_tasks").exists());
    prepare_linux_bwrap_write_grants(&resolved, &workspace)
        .expect("trusted setup prepares absent granted anchors");
    assert_eq!(
        std::fs::read_to_string(orbit.join("config.toml")).expect("prepared empty config"),
        ""
    );
    assert!(orbit.join("routines").is_dir());
    assert!(orbit.join("auto_tasks").is_dir());
    // Ungranted paths under the same denied parent stay absent and unwritable.
    assert!(!orbit.join("state/new.json").exists());
    assert!(!orbit.join("future-store-new").exists());
    assert!(!orbit.join("resources/new.env").exists());
    let allowed = [
        orbit.join("routines/new.yaml"),
        orbit.join("auto_tasks/new.yaml"),
        orbit.join("config.toml"),
    ];
    let denied = [
        orbit.join("state/run.json"),
        orbit.join("tasks/task.yaml"),
        orbit.join("adrs/adr.yaml"),
        orbit.join("frictions/friction.md"),
        orbit.join("orbit.db"),
        orbit.join("config.lock"),
        orbit.join("future-store/record.json"),
        orbit.join("resources/private.env"),
    ];
    let script = allowed
        .iter()
        .map(|path| format!("printf allowed > '{}'", path.display()))
        .chain(
            denied
                .iter()
                .map(|path| format!("! printf denied > '{}'", path.display())),
        )
        .collect::<Vec<_>>()
        .join("; ");
    let plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &resolved,
        "/bin/sh",
        &["-c".to_string(), script],
        Some(&workspace),
        true,
    )
    .expect("compile");
    let status = run_status(&plan, &[], Some(&workspace));
    assert!(status.success());

    for path in allowed {
        assert_eq!(
            std::fs::read_to_string(path).expect("allowed write"),
            "allowed"
        );
    }
    for path in denied {
        assert_eq!(
            std::fs::read_to_string(path).expect("denied fixture"),
            "before"
        );
    }
}

/// Explicit host gate: unlike opportunistic kernel tests, namespace denial is
/// a failure here. Run with `--ignored --exact` on the admitted Linux host.
#[test]
#[ignore = "requires a Linux host with working Bubblewrap user/mount namespaces"]
fn kernel_git_metadata_integrity_through_original_and_build_aliases() {
    let probe = probe_bwrap();
    assert!(
        probe.available,
        "live boundary unvalidated: {}",
        probe.detail
    );
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let primary = root.join("primary");
    let workspace = root.join("workspace");
    fs::create_dir(&primary).unwrap();
    let git = |cwd: &std::path::Path, args: &[&str]| {
        let output = crate::git_test_support::command()
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&primary, &["init"]);
    git(
        &primary,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    );
    git(
        &primary,
        &["worktree", "add", "-b", "leaf", workspace.to_str().unwrap()],
    );
    let common = primary.join(".git");
    let git_dir = std::path::PathBuf::from(git(&workspace, &["rev-parse", "--absolute-git-dir"]));
    let recovery = common.join("orbit/worktree-recovery/run");
    fs::create_dir_all(&recovery).unwrap();
    fs::write(recovery.join("manifest.json"), "host-owned").unwrap();
    // A configured build alias can point straight into real Git metadata.
    // The alias root itself must then become read-only.
    std::os::unix::fs::symlink(&common, workspace.join("target")).unwrap();
    std::os::unix::fs::symlink(&git_dir, workspace.join("metadata-link")).unwrap();
    let pointer = workspace.join(".git");
    let before = fs::read(&pointer).unwrap();
    let resolved = profile(vec![
        format!("{}/**", root.display()),
        format!("!{}", pointer.display()),
        format!("!{}/**", common.display()),
        format!("!{}/**", git_dir.display()),
    ]);
    let script = r#"
set -eu
deny() { if "$@"; then echo "unexpected write: $*" >&2; exit 91; fi; }
for pointer in "$WORKSPACE/.git" "$ALIAS/.git"; do
    deny sh -c 'printf poisoned > "$1"' sh "$pointer"
    deny cp "$WORKSPACE/source.txt" "$pointer"
    deny unlink "$pointer"
    deny mv "$pointer" "$pointer.old"
    deny ln -sf "$WORKSPACE/copy-git" "$pointer"
done
for metadata in "$COMMON" "$GITDIR" "$WORKSPACE/metadata-link" "$ALIAS/metadata-link" "$BUILD"; do
    deny sh -c 'printf poisoned > "$1/HEAD"' sh "$metadata"
    deny cp "$WORKSPACE/source.txt" "$metadata/HEAD"
    deny unlink "$metadata/HEAD"
    deny mv "$metadata/HEAD" "$metadata/HEAD.old"
    deny ln -sf "$WORKSPACE/source.txt" "$metadata/HEAD"
done
for directory in "$COMMON" "$GITDIR" "$BUILD"; do
    deny mv "$directory" "$directory.old"
done
for tips in "$COMMON/orbit/worktree-recovery" "$BUILD/orbit/worktree-recovery"; do
    deny sh -c 'printf poisoned > "$1/run/manifest.json"' sh "$tips"
    deny mv "$tips" "$tips.old"
done
deny mv "$PRIMARY" "$PRIMARY.old"
git -C "$WORKSPACE" status --short
git -C "$ALIAS" rev-parse HEAD
cp -a "$GITDIR" "$WORKSPACE/copy-git"
printf 'source edit\n' > "$ALIAS/source.txt"
"#;
    fs::write(workspace.join("source.txt"), "before\n").unwrap();
    let plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &resolved,
        "/bin/sh",
        &["-c".to_string(), script.to_string()],
        Some(&workspace),
        true,
    )
    .unwrap();
    let env = [
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("GIT_OPTIONAL_LOCKS".to_string(), "0".to_string()),
        ("WORKSPACE".to_string(), workspace.display().to_string()),
        ("PRIMARY".to_string(), primary.display().to_string()),
        ("COMMON".to_string(), common.display().to_string()),
        ("GITDIR".to_string(), git_dir.display().to_string()),
        (
            "ALIAS".to_string(),
            LINUX_STABLE_WORKSPACE_MOUNT.to_string(),
        ),
        ("BUILD".to_string(), LINUX_STABLE_BUILD_MOUNT.to_string()),
    ];
    let output = run_captured(&plan, &env, Some(&workspace));
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&pointer).unwrap(), before);
    assert_eq!(
        fs::read_to_string(recovery.join("manifest.json")).unwrap(),
        "host-owned"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("source.txt")).unwrap(),
        "source edit\n"
    );
    // The namespace restriction does not change host permissions or ownership.
    git(&workspace, &["add", "source.txt"]);
    git(
        &workspace,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "-m",
            "host stages",
        ],
    );
    fs::write(recovery.join("manifest.json"), "host-updated").unwrap();
}

/// The default policy's shape: `.orbit/tmp` re-allowed, then the secret globs.
fn scratch_policy_profile(workspace: &std::path::Path) -> ResolvedFsProfile {
    let root = workspace.display().to_string();
    profile(vec![
        format!("{root}/**"),
        format!("!{root}/.orbit/**"),
        format!("{root}/.orbit/tmp/**"),
        format!("!{root}/**/.env"),
        format!("!{root}/**/.env.*"),
        format!("!{root}/**/*.env"),
        format!("!{root}/**/*.env.*"),
    ])
}

/// Canonical workspace with `.orbit/tmp` for the post-run guard rows.
fn scratch_workspace() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(workspace.join(".orbit/tmp")).expect("tmp");
    let workspace = workspace.canonicalize().expect("canonical workspace");
    let scratch = workspace.join(".orbit/tmp");
    (temp, workspace, scratch)
}

/// Write `path` from a managed Bubblewrap child, or on the host when this host
/// cannot create the sandbox, and return the plan's post-run guard.
fn create_in_managed_child(
    resolved: &ResolvedFsProfile,
    workspace: &std::path::Path,
    path: &std::path::Path,
    test_name: &str,
) -> LinuxBwrapPostRunGuard {
    let parent = path.parent().expect("created path has a parent");
    let script = format!(
        "mkdir -p '{parent}' && printf secret > '{path}'",
        parent = parent.display(),
        path = path.display()
    );
    let mut plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        resolved,
        "/bin/sh",
        &["-c".to_string(), script],
        Some(workspace),
        true,
    )
    .expect("managed plan must accept the non-subtree secret globs");
    let guard = plan
        .take_post_run_guard()
        .expect("managed worktree keeps a post-run guard");
    if probe_or_defer(test_name).is_some() {
        let _ = run_status(
            &plan,
            &[("PATH".to_string(), "/usr/bin:/bin".to_string())],
            Some(workspace),
        );
    }
    if !path.exists() {
        std::fs::create_dir_all(parent).expect("parent");
        std::fs::write(path, "secret").expect("record the created path");
    }
    guard
}

/// A forbidden scratch symlink is removed as an entry, without deleting its target.
#[test]
fn post_run_guard_removes_scratch_symlink_not_target() {
    let (_temp, workspace, scratch) = scratch_workspace();
    let guard = LinuxBwrapPostRunGuard::capture(&scratch_policy_profile(&workspace))
        .expect("capture")
        .expect("guard");
    let target = scratch.join("allowed.txt");
    let link = scratch.join("forbidden.env");
    fs::write(&target, "keep").unwrap();
    symlink(&target, &link).unwrap();
    let removed = guard.verify(Some(&scratch)).unwrap();
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].path, link);
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
    assert!(fs::symlink_metadata(&link).is_err());
    assert!(guard.verify(Some(&scratch)).unwrap().is_empty());

    let outside = workspace.join("outside.txt");
    fs::write(&outside, "keep outside").unwrap();
    symlink(&outside, &link).unwrap();
    assert!(guard.verify(Some(&scratch)).is_err());
    assert!(fs::symlink_metadata(&link).is_ok());
    assert_eq!(fs::read_to_string(outside).unwrap(), "keep outside");
}

/// [F2026-10-712] A dangling link matching a deny glob, already present at
/// compile and capture, no longer fails every managed invocation in the
/// worktree; it mounts nothing, and creating its target or retargeting it is
/// still a new forbidden match.
#[test]
fn dangling_deny_glob_link_keeps_managed_runs_usable() {
    let (_temp, workspace, scratch) = scratch_workspace();
    let root = workspace.display().to_string();
    let deny = format!("{root}/**/*.orbitdeny");
    let resolved = profile(vec![
        format!("{root}/**"),
        format!("!{root}/.orbit/**"),
        format!("{root}/.orbit/tmp/**"),
        format!("!{deny}"),
    ]);
    let link = workspace.join("src/probe.orbitdeny");
    let missing = workspace.join("missing-target.txt");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(&missing, &link).unwrap();
    let compile = || {
        compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved,
            "/bin/true",
            &[],
            Some(&workspace),
            true,
        )
    };

    let plan = compile().expect("managed compile tolerates the dangling deny match");
    for rendered in [link.display().to_string(), missing.display().to_string()] {
        assert!(
            !plan.args.contains(&rendered),
            "the dangling entry and its unresolved target are never mounted: {:?}",
            plan.args
        );
    }
    // Independent plans own different descriptors for the same mount sources.
    let mount_args = |plan: &LinuxBwrapPlan| {
        let mut args = plan.args.clone();
        for (index, pair) in plan.args.windows(2).enumerate() {
            if matches!(pair[0].as_str(), "--bind-fd" | "--ro-bind-fd") {
                args[index + 1] = fs::read_link(format!("/proc/self/fd/{}", pair[1]))
                    .expect("live mount source")
                    .to_string_lossy()
                    .into_owned();
            }
        }
        args
    };
    assert_eq!(
        mount_args(&compile().expect("repeat compile")),
        mount_args(&plan)
    );
    assert_eq!(
        existing_glob_matches(std::slice::from_ref(&deny)).expect("expand"),
        [link.clone()].into_iter().collect(),
        "Landlock and broker exclusions keep the dangling entry itself"
    );

    let guard = LinuxBwrapPostRunGuard::capture(&resolved)
        .expect("capture tolerates the dangling deny match")
        .expect("guard");
    let mut compiled = compile().expect("compile");
    let spawn_guard = compiled.take_post_run_guard().expect("managed guard");
    for guard in [&guard, &spawn_guard] {
        assert_eq!(guard.verify(Some(&scratch)).expect("verify"), Vec::new());
        assert_eq!(guard.verify(Some(&scratch)).expect("repeat"), Vec::new());
    }
    assert!(fs::symlink_metadata(&link).is_ok(), "the entry is kept");

    // Creating the target writes through the denied entry.
    fs::write(&missing, "written through").unwrap();
    let error = guard
        .verify(Some(&scratch))
        .expect_err("target creation is a new forbidden match");
    assert!(
        matches!(error, OrbitError::PolicyDenied(_))
            && error.to_string().contains(&link.display().to_string()),
        "{error}"
    );
    assert_eq!(fs::read_to_string(&missing).unwrap(), "written through");
    fs::remove_file(&missing).unwrap();
    assert_eq!(
        guard.verify(Some(&scratch)).expect("dangling again"),
        Vec::new()
    );

    // Retargeting the entry, even to another missing path inside scratch,
    // modifies a denied entry outside scratch.
    fs::remove_file(&link).unwrap();
    symlink(scratch.join("elsewhere.txt"), &link).unwrap();
    let error = guard
        .verify(Some(&scratch))
        .expect_err("a retargeted dangling entry is a new forbidden match");
    assert!(matches!(error, OrbitError::PolicyDenied(_)), "{error}");
    assert!(
        fs::symlink_metadata(&link).is_ok(),
        "a failing guard removes nothing"
    );

    // A new dangling match under scratch is removed as an entry.
    let scratch_link = scratch.join("fresh.orbitdeny");
    symlink(&missing, &scratch_link).unwrap();
    fs::remove_file(&link).unwrap();
    symlink(&missing, &link).unwrap();
    let removed = guard
        .verify(Some(&scratch))
        .expect("scratch-only dangling match");
    assert_eq!(
        removed,
        vec![LinuxBwrapScratchRemoval {
            path: scratch_link.clone(),
            rule: deny.clone(),
        }]
    );
    assert!(fs::symlink_metadata(&scratch_link).is_err() && !missing.exists());

    // A direct invocation has no post-run guard, so a dangling match whose
    // target a writable root could hold still refuses the plan.
    let links = workspace.join("links");
    fs::create_dir_all(&links).unwrap();
    symlink(
        workspace.join("work/created.txt"),
        links.join("a.orbitdeny"),
    )
    .unwrap();
    fs::create_dir_all(workspace.join("work")).unwrap();
    let direct = profile(vec![
        format!("{root}/work/**"),
        format!("!{root}/links/*.orbitdeny"),
    ]);
    let error = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &direct,
        "/bin/true",
        &[],
        Some(&workspace),
        false,
    )
    .expect_err("direct invocation refuses a dangling deny match");
    assert!(
        matches!(error, OrbitError::PolicyDenied(_)) && error.to_string().contains("dangling"),
        "{error}"
    );

    // A positive glob grant matching only dangling links grants nothing.
    let grant = profile(vec![format!("{root}/links/*.orbitdeny")]);
    let error = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &grant,
        "/bin/true",
        &[],
        Some(&workspace),
        true,
    )
    .expect_err("a dangling positive match has nothing to mount");
    assert!(matches!(error, OrbitError::InvalidInput(_)), "{error}");
}

/// Post-run guard rows: a denyModify match created only under run scratch is
/// removed and reported instead of failing the run, while a committable match
/// fails the run even when scratch also holds one; [ORB-14337] the `.orbit/tmp`
/// write exception does not beat the later secret globs.
#[test]
fn managed_worktree_guard_table() {
    // Row: managed_worktree_guard_rejects_new_forbidden_match, folded into the
    // committable row below as the `new.env` case verified without a scratch
    // root.
    //
    // Row: managed_worktree_guard_removes_scratch_only_match.
    {
        let (_temp, workspace, scratch) = scratch_workspace();
        let resolved = scratch_policy_profile(&workspace);
        let created = scratch.join("clock-probe/home/.orbit/clock.env");

        let guard = create_in_managed_child(
            &resolved,
            &workspace,
            &created,
            "managed_worktree_guard_table/scratch_only",
        );
        let error = guard
            .verify(None)
            .expect_err("row scratch_only: without a scratch root the match fails the run");
        assert!(error.to_string().contains("before commit"), "{error}");
        assert!(
            created.exists(),
            "row scratch_only: a failing guard removes nothing"
        );

        let removed = guard
            .verify(Some(&scratch))
            .expect("row scratch_only: a scratch-only match does not fail the run");
        assert_eq!(
            removed,
            vec![LinuxBwrapScratchRemoval {
                path: created.clone(),
                rule: format!("{}/**/*.env", workspace.display()),
            }]
        );
        assert!(
            !created.exists(),
            "row scratch_only: the scratch match is removed"
        );
        assert!(
            created.parent().expect("parent").is_dir(),
            "row scratch_only: only the matched path is removed"
        );
        assert_eq!(
            guard.verify(Some(&scratch)).expect("verify again"),
            Vec::new(),
            "row scratch_only: nothing forbidden is left behind"
        );
    }

    // Row: managed_worktree_guard_rejects_committable_match_beside_scratch_match.
    {
        let (_temp, workspace, scratch) = scratch_workspace();
        let guard = LinuxBwrapPostRunGuard::capture(&scratch_policy_profile(&workspace))
            .expect("capture")
            .expect("guard");
        let in_scratch = scratch.join("fixture.env");
        let committable = workspace.join("src/secrets.env");
        std::fs::write(&in_scratch, "secret").expect("scratch match");
        std::fs::create_dir_all(committable.parent().expect("parent")).expect("src");
        std::fs::write(&committable, "secret").expect("committable match");

        let error = guard
            .verify(Some(&scratch))
            .expect_err("row committable: a committable match fails the run");
        let message = error.to_string();
        assert!(
            matches!(error, OrbitError::PolicyDenied(_))
                && message.contains("before commit")
                && message.contains(&committable.display().to_string()),
            "{message}"
        );
        assert!(in_scratch.exists() && committable.exists());
    }

    // Row: managed_worktree_guard_rejects_secret_paths_after_tmp_exception,
    // including managed_worktree_guard_rejects_new_forbidden_match.
    {
        let (_temp, workspace, scratch) = scratch_workspace();
        let resolved = scratch_policy_profile(&workspace);
        let ordinary = scratch.join("ok.txt");
        std::fs::write(&ordinary, "ok").expect("ordinary scratch");
        assert_eq!(
            LinuxBwrapPostRunGuard::capture(&resolved)
                .expect("capture")
                .expect("guard")
                .verify(Some(&scratch))
                .expect("verify"),
            Vec::new(),
            "row secret_paths: a non-secret scratch file stays allowed"
        );
        assert!(ordinary.exists());

        let docs = scratch.join(
            "toolchains/1.96.0-x86_64-unknown-linux-gnu/share/doc/rust/html/core/macro.env.html",
        );
        let removed = create_in_managed_child(
            &resolved,
            &workspace,
            &docs,
            "managed_worktree_guard_table/secret_paths",
        )
        .verify(Some(&scratch))
        .expect("row secret_paths: a scratch-only match is removed");
        assert_eq!(removed.len(), 1, "{removed:?}");
        assert!(
            !docs.exists(),
            "row secret_paths: the `*.env.*` rule still applies under scratch"
        );

        // (path relative to the workspace, scratch root for verification):
        // `new.env` is the rejects_new_forbidden_match row and is verified
        // without a scratch root exactly as that scenario did.
        for (relative, with_scratch) in [
            ("new.env", false),
            (".env", true),
            (".env.local", true),
            ("secrets.env", true),
        ] {
            let path = workspace.join(relative);
            let guard = create_in_managed_child(
                &resolved,
                &workspace,
                &path,
                "managed_worktree_guard_table/secret_paths",
            );
            let scratch_root = with_scratch.then_some(scratch.as_path());
            let error = guard
                .verify(scratch_root)
                .expect_err("row secret_paths: new forbidden match");
            let message = error.to_string();
            assert!(
                message.contains("before commit") && message.contains(&path.display().to_string()),
                "row secret_paths: post-run guard must fail the managed run for {}: {message}",
                path.display()
            );
        }
    }
}

/// A Bubblewrap-gated test that defers says so in the output of a plain
/// `cargo test` run, past libtest's output capture, and host evidence never
/// reads that run as executing the confined path [ORB-14334].
#[test]
fn a_deferred_bwrap_test_reports_its_deferral_past_output_capture() {
    const CHILD_ENV: &str = "ORBIT_BWRAP_DEFERRAL_FIXTURE_CHILD";
    const DETAIL: &str = "fixture host\nwithout namespaces";
    if std::env::var_os(CHILD_ENV).is_some() {
        orbit_exec::report_bwrap_deferral("deferral_fixture", DETAIL);
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "linux_sandbox::a_deferred_bwrap_test_reports_its_deferral_past_output_capture",
            "--test-threads=1",
        ])
        .env(CHILD_ENV, "1")
        .output()
        .expect("rerun this test as the deferring child");
    assert!(output.status.success(), "{output:?}");
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let notice = orbit_exec::bwrap_deferral_notice("deferral_fixture", DETAIL);
    assert_eq!(
        notice,
        "DEFERRED: agent lane sandbox cannot nest Bubblewrap: deferral_fixture: \
         fixture host without namespaces"
    );
    assert!(
        text.lines().any(|line| line == notice),
        "a passing test's deferral must reach captured output on one line: {text}"
    );
    let command =
        HostSandboxCommand::admit("cargo test -p orbit-exec --test sandbox", &[]).expect("admit");
    assert_eq!(
        judge_host_test_output(&command, true, false, &text).map_err(|refusal| refusal.reason),
        Err(HostEvidenceReason::SelfSkipped),
        "the child passed one test, which executed nothing confined: {text}"
    );
}
