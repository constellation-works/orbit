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
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// The confined child's `PATH`.
const PATH: &str = "/usr/bin:/bin";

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
        .env("PATH", PATH)
        .env("HOME", home.path())
        .env(CHILD_ENV, test_name)
        .envs(ambient.iter().copied())
        // The live gate uses ignored tests. Only re-run the selected case.
        .args([
            "--include-ignored",
            "--exact",
            test_name,
            "--nocapture",
            "--test-threads=1",
        ])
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

/// Whether this process runs `case`'s body: false in the parent that re-ran
/// it isolated (see [`run_in_isolated_environment`]) and on a host that defers.
fn isolated_and_probed(case: &str, ambient: &[(&str, &str)]) -> bool {
    !run_in_isolated_environment(&format!("linux_sandbox::{case}"), ambient)
        && probe_or_defer(case).is_some()
}

pub(super) fn profile(modify: Vec<String>) -> ResolvedFsProfile {
    ResolvedFsProfile {
        name: "test".to_string(),
        read: vec!["/**".to_string()],
        modify,
        skip_rustdoc_env_pages: false,
    }
}

/// The policy rule granting `path`'s subtree.
fn subtree(path: &Path) -> String {
    format!("{}/**", path.display())
}

/// The policy rule naming exactly `path`.
fn exact(path: &Path) -> String {
    path.display().to_string()
}

/// The denyModify spelling of `rule`.
fn deny(rule: String) -> String {
    format!("!{rule}")
}

/// Compile `program args` under `resolved` with the launcher's environment.
fn compile(
    resolved: &ResolvedFsProfile,
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    managed: bool,
) -> Result<LinuxBwrapPlan, OrbitError> {
    compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        resolved,
        program,
        args,
        cwd,
        managed,
    )
}

/// `/bin/true` in `cwd`: the plan-shape and refusal rows.
fn compile_true(
    resolved: &ResolvedFsProfile,
    cwd: &Path,
    managed: bool,
) -> Result<LinuxBwrapPlan, OrbitError> {
    compile(resolved, "/bin/true", &[], Some(cwd), managed)
}

/// `/bin/sh -c script`.
fn compile_sh(
    resolved: &ResolvedFsProfile,
    script: &str,
    cwd: Option<&Path>,
    managed: bool,
) -> Result<LinuxBwrapPlan, OrbitError> {
    compile(
        resolved,
        "/bin/sh",
        &["-c".to_string(), script.to_string()],
        cwd,
        managed,
    )
}

/// Whether `plan` holds `window` as consecutive arguments.
fn has_args(plan: &LinuxBwrapPlan, window: &[&str]) -> bool {
    plan.args.windows(window.len()).any(|args| args == window)
}

/// The joined-argv spelling of a writable bind of `path` onto itself.
fn bind(path: &Path) -> String {
    format!("--bind {0} {0}", path.display())
}

/// The joined-argv spelling of a read-only bind of `path` onto itself.
fn ro_bind(path: &Path) -> String {
    format!("--ro-bind {0} {0}", path.display())
}

/// Assert `haystack` contains `needle`; `case` names the scenario.
#[track_caller]
fn assert_contains(haystack: &str, needle: &str, case: &str) {
    assert!(
        haystack.contains(needle),
        "{case}: missing `{needle}` in {haystack}"
    );
}

/// Assert `haystack` lacks `needle`; `case` names the scenario.
#[track_caller]
fn assert_lacks(haystack: &str, needle: &str, case: &str) {
    assert!(
        !haystack.contains(needle),
        "{case}: unexpected `{needle}` in {haystack}"
    );
}

/// An owned child environment.
fn child_env(vars: &[(&str, &str)]) -> Vec<(String, String)> {
    vars.iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

/// Fresh `tempdir()/workspace` fixture, canonicalized so grant strings and
/// argv assertions compare against one stable spelling.
fn fresh_workspace() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace");
    let workspace = workspace.canonicalize().expect("canonical workspace");
    (temp, workspace)
}

/// Fresh `tempdir()/worktree` fixture for the worktree-profile scenarios,
/// which assert on uncanonicalized display strings.
fn fresh_worktree() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().expect("tempdir");
    let worktree = temp.path().join("worktree");
    fs::create_dir_all(&worktree).expect("worktree");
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

/// The explicit host gates fail, rather than defer, without namespaces.
fn require_live_bwrap() {
    let probe = probe_bwrap();
    assert!(
        probe.available,
        "live boundary unvalidated: {}",
        probe.detail
    );
}

/// Spawn `plan` with piped stdout/stderr and wait for its captured output.
fn run_captured(
    plan: &LinuxBwrapPlan,
    env: &[(String, String)],
    cwd: Option<&Path>,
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
    cwd: Option<&Path>,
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

/// Assert a captured child succeeded, showing both streams otherwise.
fn assert_output_success(output: &std::process::Output) {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Run host Git hermetically in `cwd` and return its trimmed stdout.
fn git(cwd: &Path, args: &[&str]) -> String {
    let output = crate::git_test_support::command()
        .env_clear()
        .env("PATH", PATH)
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
}

/// `root/primary` holding one empty commit, and its linked worktree
/// `root/workspace` on branch `leaf`.
fn linked_worktree(root: &Path) -> (PathBuf, PathBuf) {
    let primary = root.join("primary");
    let workspace = root.join("workspace");
    fs::create_dir(&primary).expect("primary");
    git(&primary, &["init", "--template="]);
    git(&primary, &["commit", "--allow-empty", "-m", "initial"]);
    git(
        &primary,
        &["worktree", "add", "-b", "leaf", workspace.to_str().unwrap()],
    );
    (primary, workspace)
}

/// [ORB-10917] Bubblewrap forwards its own environment into the confined
/// program, so the launcher must hand it exactly the environment the
/// dispatcher composed. Ambient variables are injected into an isolated test
/// process rather than the parallel harness or read from the developer's shell.
#[test]
fn bwrap_child_gets_only_the_supplied_environment() {
    let ambient = [
        ("DATABASE_URL", "postgres://svc:hunter2@db.internal"),
        ("BILLING_ENDPOINT", "https://billing.internal.example"),
        ("ORB_10917_AMBIENT", "leaked"),
        ("ANTHROPIC_API_KEY", "[REDACTED]"),
    ];
    if !isolated_and_probed("bwrap_child_gets_only_the_supplied_environment", &ambient) {
        return;
    }

    let (_temp, workspace) = fresh_workspace();
    let resolved = profile(vec![subtree(&workspace)]);
    let plan = compile(&resolved, "/usr/bin/env", &[], Some(&workspace), false).expect("compile");

    let env = child_env(&[("PATH", PATH), ("ORB_10917_SUPPLIED", "present")]);
    let output = run_captured(&plan, &env, Some(&workspace));
    let child_env = String::from_utf8_lossy(&output.stdout);

    assert_contains(
        &child_env,
        "ORB_10917_SUPPLIED=present",
        "supplied vars must reach the confined child",
    );
    for (leaked, _) in ambient {
        assert!(
            !child_env.contains(leaked),
            "{leaked} must not reach a Bubblewrap-confined provider child: {child_env}"
        );
    }
}

/// A private fixture must be able to trust its ancestors without treating
/// overflow IDs as root. Child mounts keep their real namespace ownership.
#[test]
#[ignore = "requires a Linux host with working Bubblewrap user/mount namespaces"]
fn bwrap_private_tmp_has_a_trusted_read_only_root() {
    if run_in_isolated_environment(
        "linux_sandbox::bwrap_private_tmp_has_a_trusted_read_only_root",
        &[],
    ) {
        return;
    }
    require_live_bwrap();
    let script = r#"set -eu
        test "$(stat -c %u /)" = "$(id -u)"
        test ! -w /
        test -w /tmp
        test ! -w /usr
        mkdir -m 700 /tmp/private
        test "$(stat -c %u /tmp/private)" = "$(id -u)"
        test "$(stat -c %u /tmp)" = "$(id -u)"
    "#;
    let plan = compile_sh(&profile(vec![]), script, None, false).expect("compile");
    let output = run_captured(&plan, &child_env(&[("PATH", PATH)]), None);
    assert!(
        output.status.success(),
        "private scratch ownership: {output:?}"
    );
}

/// Masked home locations, in one isolated child with its own HOME. The fake
/// home lives under the crate directory because the sandbox replaces `/tmp`
/// with its own tmpfs, which would hide a home created there and prove nothing.
///
/// Row `credentials`:
/// the host filesystem stays readable, but a confined child sees an empty
/// `~/.ssh`, no cargo token and no dashboard browser-session key
/// (`~/.orbit/run`, which a confined worker could otherwise exchange for a
/// dashboard session) while its worktree stays writable.
///
/// Row `browser_profiles`:
/// default, relocated and packaged browser profile roots are
/// masked while the workspace and unrelated settings remain readable.
#[test]
fn bwrap_child_cannot_read_masked_home_locations_table() {
    // Probe before creating the fixture. This lane bind-mounts the checkout at
    // a second path, and a credential directory created inside it is refused
    // as an alias before Bubblewrap starts. The owning host has no such alias.
    if !isolated_and_probed("bwrap_child_cannot_read_masked_home_locations_table", &[]) {
        return;
    }
    // (row, masked root, file beneath it, marker it holds)
    let mut secrets = vec![
        ("credentials", ".ssh", "id_ed25519", "PRIVATE-KEY"),
        ("credentials", ".cargo", "credentials.toml", "PUBLISH-TOKEN"),
        (
            "credentials",
            ".orbit/run",
            "web-session.secret",
            "BROWSER-KEY",
        ),
    ];
    secrets.extend(
        super::linux_credentials::BROWSER_PROFILES
            .iter()
            .map(|&(root, file, marker)| ("browser_profiles", root, file, marker)),
    );
    let home = PathBuf::from(std::env::var_os("HOME").expect("isolated home"))
        .canonicalize()
        .expect("canonical home");
    let _environment = super::linux_credentials::browser_environment(&home);
    for &(_, root, file, marker) in &secrets {
        let path = home.join(root).join(file);
        fs::create_dir_all(path.parent().expect("secret parent")).expect("masked root");
        fs::write(&path, marker).expect("secret marker");
    }

    // (row, roots whose empty listing is checked, whether the worktree is writable)
    for (row, listed, writable) in [
        ("credentials", &[".ssh", ".orbit/run"][..], true),
        ("browser_profiles", &[".config/google-chrome"][..], false),
    ] {
        let row_secrets: Vec<_> = secrets.iter().filter(|secret| secret.0 == row).collect();
        // The browser row reads a file outside `/tmp` and the masked home, so
        // the read-only host view keeps it visible; no write grant.
        let workspace_dir = if writable {
            tempfile::tempdir()
        } else {
            tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))
        }
        .expect("workspace tempdir");
        let workspace = workspace_dir
            .path()
            .canonicalize()
            .expect("canonical workspace");
        let mut files: Vec<_> = row_secrets
            .iter()
            .map(|(_, root, file, _)| home.join(root).join(file))
            .collect();
        if !writable {
            let sibling = home.join("relocated/other.conf");
            fs::write(&sibling, b"SETTINGS-READABLE\n").expect("unrelated settings");
            files.push(sibling);
            files.push(workspace.join("readable.txt"));
            fs::write(&files[files.len() - 1], b"WORKSPACE-READABLE\n").expect("workspace file");
        }
        let quoted: Vec<_> = files
            .iter()
            .map(|path| format!("'{}'", path.display()))
            .collect();
        let mut script = format!("cat {} 2>/dev/null", quoted.join(" "));
        for root in listed {
            script += &format!(
                "; echo \"{root}-listing:$(ls -A '{}')\"",
                home.join(root).display()
            );
        }
        let mut grants = Vec::new();
        if writable {
            script += &format!("; echo written > '{}/out.txt'", workspace.display());
            grants.push(subtree(&workspace));
        }
        let plan = compile_sh(&profile(grants), &script, Some(&workspace), false).expect("compile");
        for (_, root, _, _) in row_secrets.iter().filter(|_| !writable) {
            let masked = exact(&home.join(root));
            assert!(
                has_args(&plan, &["--tmpfs", &masked]),
                "row {row}: the Linux browser root must be masked with --tmpfs: {masked} {:?}",
                plan.args
            );
        }

        let output = run_captured(&plan, &child_env(&[("PATH", PATH)]), Some(&workspace));
        let stdout = String::from_utf8_lossy(&output.stdout);
        for (_, root, _, marker) in &row_secrets {
            assert!(
                !stdout.contains(marker),
                "row {row}: ~/{root} contents must not reach a confined child ({marker}): {stdout}"
            );
        }
        // `cat` names the path it could not open, so each listing is framed
        // rather than searched for a file name.
        for root in listed {
            assert!(
                stdout
                    .lines()
                    .any(|line| line == format!("{root}-listing:")),
                "row {row}: the masked ~/{root} must list as empty: {stdout}"
            );
        }
        if writable {
            assert_eq!(
                fs::read_to_string(workspace.join("out.txt")).expect("worktree write"),
                "written\n",
                "row {row}: the writable worktree must survive the credential masks"
            );
        } else {
            assert!(
                stdout.contains("WORKSPACE-READABLE") && stdout.contains("SETTINGS-READABLE"),
                "row {row}: the workspace and sibling settings must stay readable: {stdout}"
            );
        }
    }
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
    fs::create_dir_all(&sentinel).expect("sentinel dir");
    let clock_env = global.join("clock.env");
    let absent = global.join("absent.env");
    fs::write(&clock_env, b"GITHUB_TOKEN=CLOCK-SECRET\n").expect("clock env");
    fs::write(global.join("clock.toml"), b"READABLE-SIBLING\n").expect("sibling");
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
        &profile(vec![subtree(&workspace)]),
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
        !plan.args.contains(&exact(&absent)),
        "an absent masked file has nothing to mount over: {:?}",
        plan.args
    );
    assert!(
        has_args(&plan, &["--dev-bind", "/dev/null", &exact(&clock_env)]),
        "the present masked file must be covered by /dev/null: {:?}",
        plan.args
    );

    let output = run_captured(&plan, &child_env(&[("PATH", PATH)]), Some(&workspace));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // The /dev/null cover opens empty where bwrap may open device nodes, and
    // is refused where it binds without device access (the GitHub runner).
    // Both keep the contents out; anything else means the cover is missing.
    assert!(
        output.status.success() || stderr.contains("clock.env: Permission denied"),
        "the masked file must open empty or be refused: {output:?}"
    );
    assert_lacks(
        &stdout,
        "CLOCK-SECRET",
        "the masked file's contents must not reach a confined child",
    );
    assert_contains(
        &stdout,
        "READABLE-SIBLING",
        "a sibling of the masked file must stay readable",
    );
}

/// Explicit live regression for the validation-to-mount boundary. The host
/// name is replaced after its descriptor is opened; the child may modify only
/// that opened object, never the replacement now visible at the name.
#[test]
#[ignore = "requires a Linux host with working Bubblewrap user/mount namespaces"]
fn kernel_descriptor_mount_never_writes_the_replacement_object() {
    require_live_bwrap();
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    let target = root.join("orbit.db-wal");
    let original = root.join("original-wal");
    fs::write(&target, b"validated").expect("validated file");
    let source = fs::File::open(&target).expect("open validated authority");
    fs::rename(&target, &original).expect("move validated object");
    fs::write(&target, b"replacement").expect("replacement file");
    let plan = compile_linux_bwrap_argv_with_authority(
        &orbit_common::Env::capture(),
        &profile(vec![exact(&target)]),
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

    assert!(run_status(&plan, &[], Some(&root)).success());
    assert_eq!(fs::read(&original).expect("held object"), b"child");
    assert_eq!(fs::read(&target).expect("replacement"), b"replacement");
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
    if orbit_exec::defer_in_worker_sandbox(
        "linux_sandbox::tmp_linked_worktree_retains_git_without_exposing_host_scratch",
    ) {
        return;
    }
    for managed in [false, true] {
        let temp = tempfile::tempdir_in("/tmp").expect("fixture under /tmp");
        let root = temp.path().canonicalize().expect("canonical root");
        let (primary, workspace) = linked_worktree(&root);
        let expected_head = git(&workspace, &["rev-parse", "HEAD"]);
        let mut git_dir = PathBuf::from(git(&workspace, &["rev-parse", "--absolute-git-dir"]));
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
        let script = r#"
set -eu
git rev-parse HEAD
git cat-file -e 'HEAD^{commit}'
test ! -e "$UNRELATED"
test ! -e "$MAIN_CONTENT"
if printf poisoned > "$GITDIR/HEAD"; then exit 91; fi
if printf poisoned > "$COMMON/config"; then exit 92; fi
printf written > result.txt
"#;
        let plan = compile_sh(
            &profile(vec![subtree(&workspace)]),
            script,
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
                !has_args(&plan, &["--ro-bind", &rendered, &rendered]),
                "Git metadata source paths must not be resolved after /tmp is hidden: {}",
                metadata.display()
            );
        }
        if probe_or_defer("tmp_linked_worktree_retains_git_without_exposing_host_scratch").is_none()
        {
            continue;
        }
        let env = child_env(&[
            ("PATH", PATH),
            ("GIT_OPTIONAL_LOCKS", "0"),
            ("GITDIR", &exact(&git_dir)),
            ("COMMON", &exact(&common)),
            ("UNRELATED", &exact(&unrelated)),
            ("MAIN_CONTENT", &exact(&main_content)),
        ]);
        let output = run_captured(&plan, &env, Some(&cwd));
        assert_output_success(&output);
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
    let wrapper = PathBuf::from(&probe.trusted_path);
    let directory = wrapper.parent().expect("wrapper directory");
    // The writes below hit the host's real wrapper whenever the invoking user
    // may modify it, so only run when the premise (a different owner) holds.
    // SAFETY: geteuid cannot fail and touches no memory.
    let euid = unsafe { libc::geteuid() };
    let owner = fs::metadata(&wrapper).expect("wrapper metadata").uid();
    if euid == 0 || owner == euid {
        println!(
            "skipping trusted-wrapper write test: euid {euid} could modify the host wrapper \
             {} (owner {owner}); run as an unprivileged user",
            wrapper.display()
        );
        return;
    }
    let before = fs::read(&wrapper).expect("read wrapper");
    let script = format!(
        "if : >> '{w}'; then echo appended; fi; \
         if mv -f '{w}' '{w}.moved'; then echo renamed; fi; \
         if cp /bin/sh '{w}'; then echo replaced; fi",
        w = wrapper.display()
    );
    let plan =
        compile_sh(&profile(vec![subtree(directory)]), &script, None, false).expect("compile");
    let output = run_captured(&plan, &child_env(&[("PATH", PATH)]), None);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.trim().is_empty(),
        "a sandboxed child modified the trusted wrapper: {stdout}"
    );
    assert_eq!(
        fs::read(&wrapper).expect("reread wrapper"),
        before,
        "the trusted wrapper changed on the host"
    );
}

/// A worktree-shaped profile: broad writable root, the blanket `.orbit` deny,
/// then whatever narrow re-allows the caller wants to exercise.
fn worktree_profile(worktree: &Path, reallows: Vec<String>) -> ResolvedFsProfile {
    let mut modify = vec![subtree(worktree), deny(subtree(&worktree.join(".orbit")))];
    modify.extend(reallows);
    profile(modify)
}

#[test]
fn absent_anchor_kind_comes_from_rule_semantics_not_filename_shape() {
    if orbit_exec::defer_in_worker_sandbox(
        "linux_sandbox::absent_anchor_kind_comes_from_rule_semantics_not_filename_shape",
    ) {
        return;
    }
    let (_temp, worktree) = fresh_worktree();
    let orbit = worktree.join(".orbit");
    let resolved = worktree_profile(
        &worktree,
        vec![
            // Exact rules denote files, including extensionless names.
            exact(&orbit.join("config")),
            // Subtree rules denote directories, including dotted names.
            subtree(&orbit.join("cache.v1")),
            // A file grant *beneath* a granted directory: the case the old
            // hardcoded `(path, kind)` table missed, because it matched the
            // directory entry by exact tuple and never created the parent.
            subtree(&orbit.join("routines")),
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
    let plan = compile_true(&resolved, &worktree, true).expect("compile");
    assert!(plan.dropped_grants.is_empty(), "{:?}", plan.dropped_grants);
    let joined = plan.args.join(" ");
    for anchor in ["config", "cache.v1", "routines"] {
        assert!(
            joined.contains(&bind(&orbit.join(anchor))),
            "missing re-allow mount for {anchor} in {joined}"
        );
    }
}

/// A directory above a denied path is a mount point only if no later bind
/// covers it, so each deny binds its own parents just before its own mount:
/// after the earlier deny and the re-allow that both cover `scratch`.
#[test]
fn a_deny_binds_its_parents_after_every_mount_that_covers_them() {
    if orbit_exec::defer_in_worker_sandbox(
        "linux_sandbox::a_deny_binds_its_parents_after_every_mount_that_covers_them",
    ) {
        return;
    }
    let (_temp, worktree) = fresh_worktree();
    let worktree = worktree.canonicalize().expect("canonical worktree");
    let config = worktree.join("config");
    let scratch = config.join("scratch");
    let keep = scratch.join("keep");
    let deeper = keep.join("deeper");
    fs::create_dir_all(&deeper).expect("nested directories");
    let resolved = profile(vec![
        subtree(&worktree),
        deny(subtree(&config)),
        subtree(&scratch),
        deny(subtree(&deeper)),
    ]);

    let plan = compile_true(&resolved, &worktree, true).expect("compile");
    let joined = plan.args.join(" ");

    let expected = [
        bind(&worktree),
        ro_bind(&config),
        bind(&scratch),
        bind(&keep),
        ro_bind(&deeper),
    ]
    .join(" ");
    assert_contains(&joined, &expected, "nested deny");
}

/// The same profile, run: the parent of the nested deny stays where it is, and
/// its other entries stay writable.
#[test]
fn bwrap_child_cannot_rename_the_parent_of_a_nested_write_deny() {
    if probe_or_defer("bwrap_child_cannot_rename_the_parent_of_a_nested_write_deny").is_none() {
        return;
    }
    let (_temp, worktree) = fresh_worktree();
    let worktree = worktree.canonicalize().expect("canonical worktree");
    let config = worktree.join("config");
    let scratch = config.join("scratch");
    let deeper = scratch.join("keep/deeper");
    fs::create_dir_all(&deeper).expect("nested directories");
    let resolved = profile(vec![
        subtree(&worktree),
        deny(subtree(&config)),
        subtree(&scratch),
        deny(subtree(&deeper)),
    ]);
    let script = "if echo ok > config/scratch/keep/sibling; then echo wrote; fi; \
                  if mv config/scratch/keep config/scratch/moved; then echo renamed; fi; \
                  if : > config/scratch/keep/deeper/file; then echo wrote-under-deny; fi";

    let plan = compile_sh(&resolved, script, Some(&worktree), true).expect("compile");
    let output = run_captured(&plan, &child_env(&[("PATH", PATH)]), Some(&worktree));

    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "wrote",
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(deeper.is_dir(), "the denied directory stays at its path");
}

#[test]
fn ungranted_paths_are_never_materialized_and_report_the_deny_that_shadows_them() {
    let (_temp, worktree) = fresh_worktree();
    let orbit = worktree.join(".orbit");
    let resolved = worktree_profile(&worktree, vec![subtree(&orbit.join("auto_tasks"))]);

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
    if orbit_exec::defer_in_worker_sandbox(
        "linux_sandbox::definition_and_cursor_roots_stay_separate_across_local_and_shared_orbit_dirs",
    ) {
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let shared = temp.path().join("primary/.orbit");
    let worktree = shared.join("state/worktrees/orbit-jrun-test");
    fs::create_dir_all(&worktree).expect("worktree");
    let local_definitions = worktree.join(".orbit/auto_tasks");
    let shared_cursor_state = shared.join("state/auto-tasks.json");

    let resolved = worktree_profile(
        &worktree,
        vec![subtree(&local_definitions), exact(&shared_cursor_state)],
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
    let error = compile_true(&resolved, &worktree, true)
        .expect_err("an absent host-owned root must fail closed");
    assert!(error.to_string().contains("auto-tasks.json"), "{error}");

    fs::write(&shared_cursor_state, "{}").expect("host materializes cursor state");
    let joined = compile_true(&resolved, &worktree, true)
        .expect("compile")
        .args
        .join(" ");
    assert!(joined.contains(&bind(&shared_cursor_state)));
    assert!(joined.contains(&bind(&local_definitions)));
}

/// Symlink-escape rows: preparation fails closed when the Orbit root
/// (`escape-root`), an intermediate anchor over an existing outside target
/// (`escape-intermediate`), or the final anchor (`escape-final`) resolves
/// through a symlink.
#[test]
fn write_grants_reject_symlink_escapes_table() {
    let temp = tempfile::tempdir().expect("tempdir");
    for case in ["escape-root", "escape-intermediate", "escape-final"] {
        let worktree = temp.path().join(case);
        let orbit = worktree.join(".orbit");
        let outside = temp.path().join(format!("{case}-outside"));
        if case == "escape-final" {
            fs::create_dir_all(&orbit).expect("Orbit root");
            fs::write(&outside, "outside").expect("outside target");
            symlink(&outside, orbit.join("config.toml")).expect("symlink final anchor");
        } else {
            fs::create_dir_all(&worktree).expect("worktree");
            fs::create_dir_all(&outside).expect("outside");
            if case == "escape-intermediate" {
                fs::write(outside.join("config.toml"), "outside").expect("outside target");
            }
            symlink(&outside, &orbit).expect("symlink Orbit root");
        }
        let resolved = worktree_profile(&worktree, vec![exact(&orbit.join("config.toml"))]);

        let message = prepare_linux_bwrap_write_grants(&resolved, &worktree)
            .expect_err(&format!("row {case}: a symlink escape must fail closed"))
            .to_string();

        assert!(
            message.contains("resolves through symlink"),
            "row {case}: {message}"
        );
        match case {
            "escape-root" => assert!(
                !outside.join("config.toml").exists(),
                "row {case}: nothing is created outside"
            ),
            "escape-intermediate" => {
                assert!(message.contains("config.toml"), "row {case}: {message}");
                assert_eq!(
                    fs::read_to_string(outside.join("config.toml")).expect("outside unchanged"),
                    "outside",
                    "row {case}"
                );
            }
            _ => assert!(message.contains("config.toml"), "row {case}: {message}"),
        }
    }
}

/// Argv-ordering rows: deterministic output with denies after the writable
/// parent, narrow re-allows after the `.orbit` deny, and last-match-wins
/// materialization of effective grants.
#[test]
fn argv_ordering_table() {
    if orbit_exec::defer_in_worker_sandbox("linux_sandbox::argv_ordering_table") {
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");

    // Row: argv_is_deterministic_and_orders_denies_after_writable_parent.
    {
        let workspace = temp.path().join("ordering-deterministic");
        let denied = workspace.join(".orbit");
        fs::create_dir_all(&denied).expect("create fixture");
        let resolved = profile(vec![subtree(&workspace), deny(subtree(&denied))]);

        let plan = compile_true(&resolved, &workspace, false).expect("compile");
        let joined = plan.args.join(" ");
        for required in [
            "--die-with-parent",
            "--new-session",
            "--unshare-all",
            "--share-net",
            "--ro-bind /usr /usr",
            "--remount-ro /",
            "--dev /dev",
            "--proc /proc",
            "--tmpfs /tmp",
        ] {
            assert!(
                joined.contains(required),
                "row deterministic: missing `{required}` in {joined}"
            );
        }
        let writable = joined.find(&bind(&workspace));
        let readonly = joined.find(&ro_bind(&denied));
        assert!(
            writable.is_some_and(|index| readonly.is_some_and(|deny| index < deny)),
            "row deterministic: the deny must follow its writable parent: {joined}"
        );

        let repeated = compile_true(&resolved, &workspace, false).expect("compile twice");
        assert_eq!(plan, repeated, "row deterministic");
    }

    // Row: argv_reallows_only_narrow_existing_paths_after_orbit_deny.
    {
        let workspace = temp.path().join("ordering-reallows");
        let orbit = workspace.join(".orbit");
        let resources = orbit.join("resources");
        let tasks = orbit.join("tasks");
        fs::create_dir_all(&resources).expect("create resources");
        fs::create_dir_all(&tasks).expect("create tasks");

        let resolved = profile(vec![
            subtree(&workspace),
            deny(subtree(&orbit)),
            subtree(&resources),
            exact(&orbit.join("missing-config.toml")),
            // A later positive ancestor is not a narrow exception and must not
            // mask the read-only `.orbit` mount.
            subtree(&workspace),
            subtree(&tasks),
        ]);
        let plan = compile_true(&resolved, &workspace, false).expect("compile");
        let joined = plan.args.join(" ");
        let orbit_readonly = joined.find(&ro_bind(&orbit)).expect("orbit deny mount");
        let resources_writable = joined
            .find(&bind(&resources))
            .expect("resources re-allow mount");
        let tasks_writable = joined
            .find(&bind(&tasks))
            .expect("trusted store re-allow mount");

        assert!(
            orbit_readonly < resources_writable,
            "row reallows: {joined}"
        );
        assert!(orbit_readonly < tasks_writable, "row reallows: {joined}");
        assert_lacks(
            &joined,
            "missing-config.toml",
            "row reallows: a missing narrow exception is skipped instead of making every sandbox invocation fail",
        );
        let dropped = plan
            .dropped_grants
            .iter()
            .find(|grant| grant.anchor.ends_with("missing-config.toml"))
            .expect("a skipped narrow exception must be reported, never silently dropped");
        assert_eq!(
            dropped.rule,
            exact(&orbit.join("missing-config.toml")),
            "row reallows"
        );
        assert_eq!(
            joined.match_indices(&bind(&workspace)).count(),
            2,
            "row reallows: both broad profile entries are emitted before the deny, never as a re-allow: {joined}"
        );
        let last_workspace = joined.rfind(&bind(&workspace)).expect("workspace bind");
        assert!(last_workspace < orbit_readonly, "row reallows: {joined}");
    }

    // Row: materialization_uses_final_last_match_wins_decision.
    {
        let worktree = temp.path().join("ordering-materialization");
        let orbit = worktree.join(".orbit");
        fs::create_dir_all(&worktree).expect("worktree");
        let denied_file = orbit.join("workspace-denied");
        let partially_writable = orbit.join("cache.v1");
        let resolved = worktree_profile(
            &worktree,
            vec![
                exact(&denied_file),
                deny(exact(&denied_file)),
                subtree(&partially_writable),
                deny(subtree(&partially_writable.join("private"))),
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
        assert!(!denied_file.exists(), "row last-match");
        assert!(partially_writable.is_dir(), "row last-match");
        assert_eq!(
            prepared.created,
            vec![partially_writable.clone()],
            "row last-match"
        );

        let plan = compile_true(&resolved, &worktree, true).expect("compile");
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
    if orbit_exec::defer_in_worker_sandbox("linux_sandbox::stable_mount_table") {
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");

    // Row: managed_worktree_argv_binds_stable_workspace_and_build_mounts.
    {
        let workspace = temp.path().join("stable-managed");
        fs::create_dir_all(&workspace).expect("create workspace");
        let resolved = profile(vec![subtree(&workspace)]);

        let reviewer = profile(Vec::new());
        // Neither a direct invocation nor a read-only managed profile may
        // grow the stable toolchain mounts.
        for (case, profile, managed) in
            [("direct", &resolved, false), ("reviewer", &reviewer, true)]
        {
            let joined = compile_true(profile, &workspace, managed)
                .unwrap_or_else(|error| panic!("compile {case} without stable mounts: {error}"))
                .args
                .join(" ");
            assert!(
                !joined.contains(LINUX_STABLE_WORKSPACE_MOUNT),
                "row stable ({case}): must not grow the stable toolchain mounts: {joined}"
            );
        }

        let managed = compile_true(&resolved, &workspace, true).expect("compile managed");
        let joined = managed.args.join(" ");
        let cwd = workspace.canonicalize().expect("canonical workspace");
        let target = cwd.join("target");
        assert!(target.is_dir(), "managed compile must create target/");
        assert_contains(
            &joined,
            &format!("--dir {LINUX_STABLE_WORKSPACE_MOUNT}"),
            "row stable: missing workspace mount dir",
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
        assert_eq!(
            (source.dev(), source.ino()),
            (target.dev(), target.ino()),
            "row stable: the build mount must bind the worktree's target/"
        );
        assert_contains(
            &joined,
            &format!("--chdir {}", cwd.display()),
            "row stable: provider agent cwd must stay on the worktree, not the stable alias",
        );
        assert_lacks(
            &joined,
            &format!("--chdir {LINUX_STABLE_WORKSPACE_MOUNT}"),
            "row stable: do not remap provider agent cwd onto the stable workspace mount",
        );
    }

    // Row: managed_worktree_subdirectory_grant_does_not_expose_writable_stable_aliases.
    {
        let workspace = temp.path().join("stable-subdirectory");
        fs::create_dir_all(workspace.join("docs/drafts")).expect("create docs fixture");
        fs::create_dir_all(workspace.join("src")).expect("create ungranted source directory");
        fs::create_dir_all(workspace.join("target")).expect("create ungranted build directory");
        let workspace = workspace.canonicalize().expect("canonical workspace");
        let docs = exact(&workspace.join("docs"));
        let drafts = exact(&workspace.join("docs/drafts"));
        let resolved = profile(vec![format!("{docs}/**"), format!("!{drafts}/**")]);

        let plan = compile_true(&resolved, &workspace, true)
            .expect("compile subdirectory-only managed profile");
        assert!(
            has_args(&plan, &["--bind", &docs, &docs]),
            "row subdirectory: the granted docs directory must stay writable: {:?}",
            plan.args
        );
        assert!(
            has_args(&plan, &["--ro-bind", &drafts, &drafts]),
            "row subdirectory: the explicit drafts deny must remain read-only: {:?}",
            plan.args
        );
        let nested_plan = compile_true(&resolved, &workspace.join("docs"), true)
            .expect("compile cwd inside the writable root");
        for alias in [LINUX_STABLE_WORKSPACE_MOUNT, LINUX_STABLE_BUILD_MOUNT] {
            assert!(
                !plan.args.iter().any(|arg| arg == alias),
                "row subdirectory: a subdirectory grant must not expose ungranted src/ or target/ through {alias}: {:?}",
                plan.args
            );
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
    if orbit_exec::defer_in_worker_sandbox("linux_sandbox::direct_invocation_policy_table") {
        return;
    }
    let (temp, workspace) = fresh_workspace();

    // Row direct_invocation_fails_closed_for_overlapping_non_subtree_deny is not
    // repeated here: its profile and refusal are identical to the unsafe-profile
    // check in kernel_enforces_existing_and_new_protected_env_paths (strict
    // subset, same "non-subtree denyModify" refusal without bwrap).
    // Row: direct_invocation_refuses_absent_exact_and_subtree_denies_under_writable_root.
    // Runs before the mounts row creates these paths.
    for denied in [
        exact(&workspace.join("Cargo.lock")),
        subtree(&workspace.join("secrets")),
    ] {
        let resolved = profile(vec![subtree(&workspace), deny(denied.clone())]);
        let error = compile_true(&resolved, &workspace, false).expect_err(
            "row refuses_absent: an absent deny beneath a writable root must refuse before spawn",
        );
        assert!(
            matches!(error, OrbitError::PolicyDenied(_)),
            "row refuses_absent ({denied}): {error}"
        );
        assert!(
            !workspace.join("Cargo.lock").exists() && !workspace.join("secrets").exists(),
            "row refuses_absent: compilation must not create denied paths"
        );

        let mut managed = compile_true(&resolved, &workspace, true)
            .expect("row refuses_absent: managed worktree retains the post-run guard");
        assert!(
            managed.take_post_run_guard().is_some(),
            "row refuses_absent ({denied})"
        );
    }

    // Row: direct_invocation_mounts_existing_denies_and_allows_nonoverlapping_absent_denies.
    let outside = temp.path().join("outside");
    let secrets = workspace.join("secrets");
    let lock = workspace.join("Cargo.lock");
    fs::create_dir_all(&secrets).expect("existing subtree");
    fs::create_dir_all(&outside).expect("outside root");
    fs::write(&lock, "locked").expect("existing file");
    let resolved = profile(vec![
        subtree(&workspace),
        deny(subtree(&secrets)),
        deny(exact(&lock)),
        deny(subtree(&outside.join("absent"))),
        deny(exact(&outside.join("absent.lock"))),
    ]);
    let mut plan = compile_true(&resolved, &workspace, false).expect(
        "row mounts_existing: existing denies mount and absent denies outside the write root need no mount",
    );
    for path in [&secrets, &lock] {
        let rendered = exact(path);
        assert!(
            has_args(&plan, &["--ro-bind", &rendered, &rendered]),
            "row mounts_existing: missing read-only deny mount for {rendered}"
        );
    }
    assert_eq!(plan.take_post_run_guard(), None, "row mounts_existing");

    compile_true(&profile(vec![subtree(&workspace)]), &workspace, false)
        .expect("row mounts_existing: a direct writable plan without denies remains supported");

    // Row: git_metadata_pointer_cannot_restore_host_tmp_wholesale.
    let fixture = tempfile::tempdir_in("/tmp").expect("fixture");
    let pointer_workspace = fixture.path().join("workspace");
    let pointer_git = fixture.path().join("metadata");
    fs::create_dir(&pointer_workspace).expect("workspace");
    fs::create_dir(&pointer_git).expect("metadata");
    fs::write(pointer_workspace.join(".git"), "gitdir: ../metadata\n").expect("gitdir");
    fs::write(pointer_git.join("commondir"), "/tmp\n").expect("commondir");
    let error = compile_true(&profile(Vec::new()), &pointer_workspace, false)
        .expect_err("row git_pointer: a crafted common directory must not reveal all host scratch");
    assert!(
        matches!(error, OrbitError::PolicyDenied(_)),
        "row git_pointer: {error}"
    );
}

/// The shipped dotenv denies under `workspace`.
fn dotenv_denies(workspace: &Path) -> Vec<String> {
    ["**/.env", "**/.env.*", "**/*.env", "**/*.env.*"]
        .iter()
        .map(|glob| format!("!{}/{glob}", workspace.display()))
        .collect()
}

/// [ORB-24174] Exact-file sqlite grants under the workspace (the resident
/// cycle's `semantic.db` bind-fd grants) cannot create a `.env`, so a direct
/// invocation under the shipped `**/.env` denies compiles; a directory grant
/// under the same prefix, an exact grant of a `.env` file itself, or an exact
/// grant hard-linked to a `.env` still refuses.
#[test]
fn direct_invocation_allows_exact_file_grants_but_refuses_directory_grants() {
    if orbit_exec::defer_in_worker_sandbox(
        "linux_sandbox::direct_invocation_allows_exact_file_grants_but_refuses_directory_grants",
    ) {
        return;
    }
    let (_temp, workspace) = fresh_workspace();
    let state = workspace.join(".orbit/state");
    fs::create_dir_all(&state).expect("create state dir");
    let grants: Vec<_> = ["semantic.db", "semantic.db-wal", "semantic.db-shm"]
        .iter()
        .map(|name| {
            let file = state.join(name);
            fs::write(&file, "db").expect("create semantic grant file");
            exact(&file)
        })
        .collect();
    let with = |extra: &[String]| {
        let mut modify = grants.clone();
        modify.extend(dotenv_denies(&workspace));
        modify.extend_from_slice(extra);
        profile(modify)
    };
    compile_true(&with(&[]), &workspace, false)
        .expect("exact-file semantic.db grants must not trip the non-subtree .env deny");

    let env_file = workspace.join(".env");
    fs::write(&env_file, "secret").expect("create .env file");
    // A directory/subtree grant under the workspace can create a `.env`, and
    // an exact grant of a `.env` file itself can modify a denied path.
    for (case, extra) in [
        ("directory grant under the deny prefix", subtree(&state)),
        ("exact .env grant", exact(&env_file)),
    ] {
        let error = compile_true(&with(&[extra]), &workspace, false)
            .expect_err(&format!("{case} must still refuse"));
        assert!(
            error.to_string().contains("non-subtree denyModify"),
            "{case}: {error}"
        );
    }

    // A hard link gives the exact sqlite grant another name at the denied
    // path. Path matching alone cannot establish that the writable inode is
    // separate from a protected `.env` file, so this must fail closed too.
    let database = state.join("semantic.db");
    fs::remove_file(&database).expect("remove standalone semantic database");
    fs::hard_link(&env_file, &database).expect("link semantic grant to denied .env");
    let error = compile_true(&with(&[]), &workspace, false)
        .expect_err("a hard-linked exact grant must not write through a denied .env path");
    assert!(
        error.to_string().contains("non-subtree denyModify"),
        "hard link: {error}"
    );
}

/// [ORB-11257] A read-only direct invocation can compile default dotenv glob
/// denials. Live Bubblewrap must leave an existing match intact and refuse a
/// newly created matching path; a write-capable sibling still fails closed.
/// Also hosts the allows row (fewer-denies no-bind) and the fails_closed
/// refusal, whose profile and message are identical to the unsafe check here.
#[test]
fn kernel_enforces_existing_and_new_protected_env_paths_for_read_only_direct_invocation() {
    if orbit_exec::defer_in_worker_sandbox(
        "linux_sandbox::kernel_enforces_existing_and_new_protected_env_paths_for_read_only_direct_invocation",
    ) {
        return;
    }
    let (_temp, workspace) = fresh_workspace();
    let existing = workspace.join(".env");
    let created = workspace.join("new.env");
    fs::write(&existing, "secret").expect("write existing protected path");
    let unsafe_profile = profile(vec![
        subtree(&workspace),
        format!("!{}/**/*.env", workspace.display()),
    ]);
    let error = compile(&unsafe_profile, "/bin/true", &[], None, false)
        .expect_err("direct invocation must fail closed for unsafe profiles");
    assert!(
        error.to_string().contains("non-subtree denyModify"),
        "{error}"
    );

    let script = format!(
        "! printf overwritten > '{existing}'; ! printf created > '{created}'; test -r '{existing}'",
        existing = existing.display(),
        created = created.display()
    );
    let plan = compile_sh(
        &profile(dotenv_denies(&workspace)),
        &script,
        Some(&workspace),
        false,
    )
    .expect("compile read-only direct invocation");
    // Row direct_invocation_allows_non_subtree_denies_without_writable_roots:
    // the same no-bind property with fewer denies.
    let narrow = profile(vec![
        format!("!{}/**/.env", workspace.display()),
        format!("!{}/**/*.env", workspace.display()),
    ]);
    let narrow_plan = compile(&narrow, "/bin/true", &[], None, false)
        .expect("row allows: a read-only direct invocation needs no mount-based write exclusion");
    for (case, plan) in [("read_only", &plan), ("row allows", &narrow_plan)] {
        assert!(
            !plan.args.iter().any(|arg| arg == "--bind"),
            "{case}: a no-modify profile must not gain a writable bind: {:?}",
            plan.args
        );
    }

    if probe_or_defer(
        "kernel_enforces_existing_and_new_protected_env_paths_for_read_only_direct_invocation",
    )
    .is_none()
    {
        return;
    }
    assert!(run_status(&plan, &[], Some(&workspace)).success());
    assert_eq!(
        fs::read_to_string(&existing).expect("read existing protected path"),
        "secret"
    );
    assert!(
        !created.exists(),
        "newly created matching protected path must stay absent"
    );
}

/// Absent-deny rows: a child-created subtree root (`subtree`) and a
/// child-created exact file (`exact`) are both refused by the post-run guard.
#[test]
fn absent_deny_enforcement_table() {
    for (row, denied, script, created) in [
        (
            "subtree",
            "secrets/**",
            "mkdir -p secrets && touch secrets/x",
            "secrets/x",
        ),
        ("exact", "Cargo.lock", "touch Cargo.lock", "Cargo.lock"),
    ] {
        let case = format!("absent_deny/{row}");
        let (_temp, workspace) = fresh_workspace();
        let created = workspace.join(created);
        assert!(!created.exists(), "[{case}] the denied path starts absent");
        let resolved = profile(vec![
            subtree(&workspace),
            format!("!{}/{denied}", workspace.display()),
        ]);
        let guard = LinuxBwrapPostRunGuard::capture(&resolved).expect("capture");

        let probe = probe_bwrap();
        if probe.available {
            let plan = compile_sh(&resolved, script, Some(&workspace), true).expect("compile");
            let _ = run_status(&plan, &[], Some(&workspace));
        } else {
            orbit_exec::report_bwrap_deferral(
                &case,
                &format!(
                    "{}; applying the child script on the host instead",
                    probe.detail
                ),
            );
            let status = std::process::Command::new("/bin/sh")
                .args(["-c", script])
                .current_dir(&workspace)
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
    fs::create_dir_all(denied.join("tmp")).expect("create denied root and artifact scratch");
    fs::create_dir_all(&outside).expect("create outside root");
    let existing_file = denied.join("existing.txt");
    fs::write(&existing_file, "before").expect("existing denied file");
    let resolved = profile(vec![
        subtree(&workspace),
        deny(subtree(&denied)),
        subtree(&denied.join("tmp")),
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
    let mut plan = compile_sh(&resolved, script, Some(&workspace), false).expect("compile");
    assert!(
        plan.take_post_run_guard().is_none(),
        "this is a direct invocation"
    );
    let env = child_env(&[
        ("PATH", PATH),
        ("WORKSPACE", &exact(&workspace)),
        ("OUTSIDE", &exact(&outside)),
        ("DENIED", &exact(&denied)),
    ]);
    assert!(run_status(&plan, &env, Some(&workspace)).success());
    assert_eq!(
        fs::read_to_string(workspace.join("allowed.txt")).expect("allowed write"),
        "allowed"
    );
    assert!(!outside.join("outside.txt").exists());
    assert!(!denied.join("denied.txt").exists());
    assert_eq!(
        fs::read_to_string(existing_file).expect("unchanged denied file"),
        "before"
    );
    assert!(!denied.join("nested").exists());
    assert!(!workspace.join("orbit-moved").exists());
    assert_eq!(
        fs::read_to_string(denied.join("tmp/log.txt")).expect("artifact scratch write"),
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
    let denied = [
        "state/run.json",
        "tasks/task.yaml",
        "adrs/adr.yaml",
        "frictions/friction.md",
        "orbit.db",
        "config.lock",
        "future-store/record.json",
        "resources/private.env",
    ]
    .map(|file| orbit.join(file));
    for file in denied.iter().chain([&orbit.join("config.yaml")]) {
        fs::create_dir_all(file.parent().expect("fixture parent"))
            .expect("create Orbit fixture directory");
        fs::write(file, "before").expect("create Orbit fixture file");
    }

    let resolved = profile(vec![
        subtree(&workspace),
        deny(subtree(&orbit)),
        subtree(&orbit.join("auto_tasks")),
        subtree(&orbit.join("routines")),
        exact(&orbit.join("config.yaml")),
        exact(&orbit.join("config.toml")),
        subtree(&orbit.join("resources")),
        format!("!{}/**/*.env", workspace.display()),
    ]);
    for absent in ["config.toml", "routines", "auto_tasks"] {
        assert!(!orbit.join(absent).exists(), "{absent} starts absent");
    }
    prepare_linux_bwrap_write_grants(&resolved, &workspace)
        .expect("trusted setup prepares absent granted anchors");
    assert_eq!(
        fs::read_to_string(orbit.join("config.toml")).expect("prepared empty config"),
        ""
    );
    assert!(orbit.join("routines").is_dir());
    assert!(orbit.join("auto_tasks").is_dir());
    // Ungranted paths under the same denied parent stay absent and unwritable.
    for ungranted in ["state/new.json", "future-store-new", "resources/new.env"] {
        assert!(!orbit.join(ungranted).exists(), "{ungranted} stays absent");
    }
    let allowed =
        ["routines/new.yaml", "auto_tasks/new.yaml", "config.toml"].map(|file| orbit.join(file));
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
    let plan = compile_sh(&resolved, &script, Some(&workspace), true).expect("compile");
    assert!(run_status(&plan, &[], Some(&workspace)).success());

    for path in allowed {
        assert_eq!(
            fs::read_to_string(&path).expect("allowed write"),
            "allowed",
            "{}",
            path.display()
        );
    }
    for path in denied {
        assert_eq!(
            fs::read_to_string(&path).expect("denied fixture"),
            "before",
            "{}",
            path.display()
        );
    }
}

/// Explicit host gate: unlike opportunistic kernel tests, namespace denial is
/// a failure here. Run with `--ignored --exact` on the admitted Linux host.
#[test]
#[ignore = "requires a Linux host with working Bubblewrap user/mount namespaces"]
fn kernel_git_metadata_integrity_through_original_and_build_aliases() {
    require_live_bwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (primary, workspace) = linked_worktree(&root);
    let common = primary.join(".git");
    let git_dir = PathBuf::from(git(&workspace, &["rev-parse", "--absolute-git-dir"]));
    let recovery = common.join("orbit/worktree-recovery/run");
    fs::create_dir_all(&recovery).unwrap();
    fs::write(recovery.join("manifest.json"), "host-owned").unwrap();
    // A configured build alias can point straight into real Git metadata.
    // The alias root itself must then become read-only.
    symlink(&common, workspace.join("target")).unwrap();
    symlink(&git_dir, workspace.join("metadata-link")).unwrap();
    let pointer = workspace.join(".git");
    let before = fs::read(&pointer).unwrap();
    let resolved = profile(vec![
        subtree(&root),
        deny(exact(&pointer)),
        deny(subtree(&common)),
        deny(subtree(&git_dir)),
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
    let plan = compile_sh(&resolved, script, Some(&workspace), true).unwrap();
    let env = child_env(&[
        ("PATH", PATH),
        ("GIT_OPTIONAL_LOCKS", "0"),
        ("WORKSPACE", &exact(&workspace)),
        ("PRIMARY", &exact(&primary)),
        ("COMMON", &exact(&common)),
        ("GITDIR", &exact(&git_dir)),
        ("ALIAS", LINUX_STABLE_WORKSPACE_MOUNT),
        ("BUILD", LINUX_STABLE_BUILD_MOUNT),
    ]);
    assert_output_success(&run_captured(&plan, &env, Some(&workspace)));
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
    git(&workspace, &["commit", "-m", "host stages"]);
    fs::write(recovery.join("manifest.json"), "host-updated").unwrap();
}

/// The default policy's shape: `.orbit/tmp` re-allowed, then the secret globs.
fn scratch_policy_profile(workspace: &Path) -> ResolvedFsProfile {
    let mut modify = vec![
        subtree(workspace),
        deny(subtree(&workspace.join(".orbit"))),
        subtree(&workspace.join(".orbit/tmp")),
    ];
    modify.extend(dotenv_denies(workspace));
    profile(modify)
}

/// The post-run guard `resolved` captures before any child runs.
fn captured_guard(resolved: &ResolvedFsProfile) -> LinuxBwrapPostRunGuard {
    LinuxBwrapPostRunGuard::capture(resolved)
        .expect("capture")
        .expect("guard")
}

/// Canonical workspace with `.orbit/tmp` for the post-run guard rows.
fn scratch_workspace() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let (temp, workspace) = fresh_workspace();
    let scratch = workspace.join(".orbit/tmp");
    fs::create_dir_all(&scratch).expect("tmp");
    (temp, workspace, scratch)
}

/// Write `path` from a managed Bubblewrap child, or on the host when this host
/// cannot create the sandbox, and return the plan's post-run guard.
fn create_in_managed_child(
    resolved: &ResolvedFsProfile,
    workspace: &Path,
    path: &Path,
    test_name: &str,
) -> LinuxBwrapPostRunGuard {
    let parent = path.parent().expect("created path has a parent");
    let script = format!(
        "mkdir -p '{parent}' && printf secret > '{path}'",
        parent = parent.display(),
        path = path.display()
    );
    let mut plan = compile_sh(resolved, &script, Some(workspace), true)
        .expect("managed plan must accept the non-subtree secret globs");
    let guard = plan
        .take_post_run_guard()
        .expect("managed worktree keeps a post-run guard");
    if probe_or_defer(test_name).is_some() {
        let _ = run_status(&plan, &child_env(&[("PATH", PATH)]), Some(workspace));
    }
    if !path.exists() {
        fs::create_dir_all(parent).expect("parent");
        fs::write(path, "secret").expect("record the created path");
    }
    guard
}

/// A forbidden scratch symlink is removed as an entry, without deleting its target.
#[test]
fn post_run_guard_removes_scratch_symlink_not_target() {
    let (_temp, workspace, scratch) = scratch_workspace();
    let guard = captured_guard(&scratch_policy_profile(&workspace));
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
    if orbit_exec::defer_in_worker_sandbox(
        "linux_sandbox::dangling_deny_glob_link_keeps_managed_runs_usable",
    ) {
        return;
    }
    let (_temp, workspace, scratch) = scratch_workspace();
    let root = workspace.display().to_string();
    let deny_glob = format!("{root}/**/*.orbitdeny");
    let resolved = profile(vec![
        format!("{root}/**"),
        format!("!{root}/.orbit/**"),
        format!("{root}/.orbit/tmp/**"),
        format!("!{deny_glob}"),
    ]);
    let link = workspace.join("src/probe.orbitdeny");
    let missing = workspace.join("missing-target.txt");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(&missing, &link).unwrap();
    let compile = || compile_true(&resolved, &workspace, true);

    let plan = compile().expect("managed compile tolerates the dangling deny match");
    for rendered in [exact(&link), exact(&missing)] {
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
        existing_glob_matches(std::slice::from_ref(&deny_glob)).expect("expand"),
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
        matches!(error, OrbitError::PolicyDenied(_)) && error.to_string().contains(&exact(&link)),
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
            rule: deny_glob.clone(),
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
    let error = compile_true(&direct, &workspace, false)
        .expect_err("direct invocation refuses a dangling deny match");
    assert!(
        matches!(error, OrbitError::PolicyDenied(_)) && error.to_string().contains("dangling"),
        "{error}"
    );

    // A positive glob grant matching only dangling links grants nothing.
    let grant = profile(vec![format!("{root}/links/*.orbitdeny")]);
    let error = compile_true(&grant, &workspace, true)
        .expect_err("a dangling positive match has nothing to mount");
    assert!(matches!(error, OrbitError::InvalidInput(_)), "{error}");
}

/// Post-run guard rows: a denyModify match created only under run scratch is
/// removed and reported instead of failing the run, while a committable match
/// fails the run even when scratch also holds one; [ORB-14337] the `.orbit/tmp`
/// write exception does not beat the later secret globs.
#[test]
fn managed_worktree_guard_table() {
    if orbit_exec::defer_in_worker_sandbox("linux_sandbox::managed_worktree_guard_table") {
        return;
    }
    // Row: managed_worktree_guard_rejects_new_forbidden_match, folded into the
    // secret_paths row below as the `new.env` case verified without a scratch
    // root.
    //
    // Row: managed_worktree_guard_removes_scratch_only_match.
    {
        let (_temp, workspace, scratch) = scratch_workspace();
        let created = scratch.join("clock-probe/home/.orbit/clock.env");

        let guard = create_in_managed_child(
            &scratch_policy_profile(&workspace),
            &workspace,
            &created,
            "managed_worktree_guard_table/scratch_only",
        );
        let error = guard
            .verify(None)
            .expect_err("row scratch_only: without a scratch root the match fails the run");
        assert!(
            error.to_string().contains("before commit"),
            "row scratch_only: {error}"
        );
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
            }],
            "row scratch_only"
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
        let guard = captured_guard(&scratch_policy_profile(&workspace));
        let in_scratch = scratch.join("fixture.env");
        let committable = workspace.join("src/secrets.env");
        fs::write(&in_scratch, "secret").expect("scratch match");
        fs::create_dir_all(committable.parent().expect("parent")).expect("src");
        fs::write(&committable, "secret").expect("committable match");

        let error = guard
            .verify(Some(&scratch))
            .expect_err("row committable: a committable match fails the run");
        let message = error.to_string();
        assert!(
            matches!(error, OrbitError::PolicyDenied(_))
                && message.contains("before commit")
                && message.contains(&exact(&committable)),
            "row committable: {message}"
        );
        assert!(
            in_scratch.exists() && committable.exists(),
            "row committable: a failing guard removes nothing"
        );
    }

    // Row: managed_worktree_guard_rejects_secret_paths_after_tmp_exception,
    // including managed_worktree_guard_rejects_new_forbidden_match.
    {
        let (_temp, workspace, scratch) = scratch_workspace();
        let resolved = scratch_policy_profile(&workspace);
        let ordinary = scratch.join("ok.txt");
        fs::write(&ordinary, "ok").expect("ordinary scratch");
        assert_eq!(
            captured_guard(&resolved)
                .verify(Some(&scratch))
                .expect("verify"),
            Vec::new(),
            "row secret_paths: a non-secret scratch file stays allowed"
        );
        assert!(ordinary.exists(), "row secret_paths");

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
        assert_eq!(removed.len(), 1, "row secret_paths: {removed:?}");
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
            let error = guard
                .verify(with_scratch.then_some(scratch.as_path()))
                .expect_err("row secret_paths: new forbidden match");
            let message = error.to_string();
            assert!(
                message.contains("before commit") && message.contains(&exact(&path)),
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

/// A negated glob rule expands through the public `existing_glob_matches`
/// boundary: the static prefix strips the leading `!`, so the walk searches
/// the named directory and returns only the matched file.
#[test]
fn a_negated_glob_rule_expands_to_its_existing_matches() {
    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path().canonicalize().expect("canonical tempdir");
    let dir = base.join("a").join("b");
    fs::create_dir_all(&dir).expect("create dir");
    let env_file = dir.join("token.env");
    let sibling = dir.join("notes.txt");
    fs::write(&env_file, "SECRET").expect("write env file");
    fs::write(&sibling, "NOTES").expect("write sibling");

    let matches =
        existing_glob_matches(&[format!("!{}/*.env", dir.display())]).expect("expand negated rule");
    assert_eq!(
        matches,
        [env_file].into_iter().collect(),
        "a negated wildcard rule must expand from its stripped static prefix"
    );
}

/// A byte that is not UTF-8 text is one character no rule can spell: every
/// wildcard covers it and no literal does, U+FFFD included. `?` is one
/// character, however many bytes encode it, or one such byte. The paths an
/// expansion returns keep their bytes.
#[test]
fn a_non_utf8_name_is_covered_by_a_wildcard_and_by_no_literal() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().to_path_buf();
    let bytes = root.join(OsStr::from_bytes(b"caf\xe9.env"));
    let named = root.join("caf\u{fffd}.env");
    let two_stray = root.join(OsStr::from_bytes(b"caf\xe9\xe9.env"));
    let cut_short = root.join(OsStr::from_bytes(b"caf\xe2\x82.env"));
    let euro = root.join("caf\u{20ac}.env");
    for path in [&bytes, &named, &two_stray, &cut_short, &euro] {
        fs::write(path, "").expect("write fixture file");
    }
    let expand =
        |tail: &str| existing_glob_matches(&[format!("{}/{tail}", root.display())]).expect(tail);

    assert_eq!(
        expand("*.env"),
        [&bytes, &named, &two_stray, &cut_short, &euro]
            .into_iter()
            .cloned()
            .collect()
    );
    assert_eq!(expand("caf\u{fffd}.env"), [named.clone()].into());
    assert_eq!(expand("*\u{fffd}.env"), [named.clone()].into());
    assert_eq!(expand("caf\0.env"), [].into());
    assert_eq!(
        expand("caf?.env"),
        [bytes.clone(), named.clone(), euro.clone()].into()
    );
    assert_eq!(
        expand("caf??.env"),
        [two_stray.clone(), cut_short.clone()].into()
    );
}

/// An ordered list that denies every `.env` and then allows the file really
/// named with U+FFFD does not allow its sibling whose name is not UTF-8, and
/// a file whose own name holds a backslash is one name to `*.env`.
#[test]
fn an_ordered_write_exception_tells_a_non_utf8_name_from_its_sibling() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let (_temp, workspace) = fresh_workspace();
    let bytes = workspace.join(OsStr::from_bytes(b"caf\xe9.env"));
    let named = workspace.join("caf\u{fffd}.env");
    let backslash = workspace.join("a\\b.env");
    let resolved = profile(vec![
        subtree(&workspace),
        deny(format!("{}/*.env", workspace.display())),
        exact(&named),
    ]);

    assert_eq!(
        linux_bwrap_write_grant_diagnostic(&resolved, &named).expect("diagnose named"),
        None
    );
    let deny_rule = format!("`!{}/*.env`", workspace.display());

    // The non-UTF-8 sibling stays denied. The refusal names it with its byte
    // escaped and offers no exception, since the only literal would name
    // the U+FFFD file that is already allowed.
    let refusal = linux_bwrap_write_grant_diagnostic(&resolved, &bytes)
        .expect("diagnose bytes")
        .expect("the non-UTF-8 sibling stays denied");
    assert!(refusal.contains(&deny_rule), "{refusal}");
    assert!(refusal.contains(r"caf\xE9.env"), "{refusal}");
    assert!(!refusal.contains('\u{fffd}'), "{refusal}");
    assert!(!refusal.contains("add an exception"), "{refusal}");
    assert!(refusal.contains("not UTF-8 text"), "{refusal}");

    // A backslash name stays one segment under `*.env`. No exception is
    // offered, since rule normalization would read the backslash as `/`.
    let refusal = linux_bwrap_write_grant_diagnostic(&resolved, &backslash)
        .expect("diagnose backslash")
        .expect("a backslash name stays denied");
    assert!(refusal.contains(&deny_rule), "{refusal}");
    assert!(
        refusal.contains(&format!("`{}`", backslash.display())),
        "{refusal}"
    );
    assert!(!refusal.contains("add an exception"), "{refusal}");
    assert!(refusal.contains("backslash"), "{refusal}");

    // A plain name still gets the copyable exact exception.
    let plain = workspace.join("plain.env");
    let refusal = linux_bwrap_write_grant_diagnostic(&resolved, &plain)
        .expect("diagnose plain")
        .expect("a plain name stays denied");
    assert!(
        refusal.contains(&format!("add an exception such as `{}`", plain.display())),
        "{refusal}"
    );
}

/// A `dir/*` rule names the directory's children, and an exact rule written
/// through a link names the file it reaches.
#[test]
fn child_rules_mount_the_children_and_not_the_directory() {
    if orbit_exec::defer_in_worker_sandbox(
        "linux_sandbox::child_rules_mount_the_children_and_not_the_directory",
    ) {
        return;
    }
    let (_temp, workspace) = fresh_workspace();
    let sub = workspace.join("sub");
    fs::create_dir(&sub).expect("sub");
    let first = sub.join("first.txt");
    let second = sub.join("second.txt");
    fs::write(&first, "1").expect("first");
    fs::write(&second, "2").expect("second");
    let children = format!("{}/*", sub.display());

    let granted = compile_true(&profile(vec![children.clone()]), &workspace, false)
        .expect("compile a child grant");
    for child in [&first, &second] {
        assert_contains(&granted.args.join(" "), &bind(child), "child grant");
    }
    assert_lacks(
        &format!("{} ", granted.args.join(" ")),
        &format!("{} ", bind(&sub)),
        "child grant",
    );

    let denied = compile_true(
        &profile(vec![subtree(&workspace), deny(children)]),
        &workspace,
        true,
    )
    .expect("compile a child deny");
    for child in [&first, &second] {
        assert_contains(&denied.args.join(" "), &ro_bind(child), "child deny");
    }
    assert_lacks(
        &format!("{} ", denied.args.join(" ")),
        &format!("{} ", ro_bind(&sub)),
        "child deny",
    );

    let link = workspace.join("link");
    symlink(&sub, &link).expect("link");
    let matches = existing_glob_matches(&[exact(&link.join("first.txt"))]).expect("exact rule");
    assert_eq!(matches.into_iter().collect::<Vec<_>>(), vec![first]);
}

/// Mounts repeated at the stable paths are written in one spelling, so the
/// build cache stays descriptor backed there.
#[test]
fn stable_path_mounts_keep_one_spelling() {
    if orbit_exec::defer_in_worker_sandbox("linux_sandbox::stable_path_mounts_keep_one_spelling") {
        return;
    }
    let (_temp, workspace) = fresh_workspace();
    fs::create_dir(workspace.join("target")).expect("build directory");
    let plan = compile_true(
        &profile(vec![
            subtree(&workspace),
            subtree(&workspace.join("target")),
        ]),
        &workspace,
        true,
    )
    .expect("compile a managed plan");

    let build_root = format!("{LINUX_STABLE_BUILD_MOUNT}/");
    let workspace_root = format!("{LINUX_STABLE_WORKSPACE_MOUNT}/");
    assert!(
        !plan.args.contains(&build_root) && !plan.args.contains(&workspace_root),
        "a stable path has no trailing separator: {:?}",
        plan.args
    );
    for args in plan.args.windows(3) {
        assert!(
            !(matches!(args[0].as_str(), "--bind" | "--ro-bind")
                && args[2] == LINUX_STABLE_BUILD_MOUNT),
            "every build cache mount uses its descriptor: {:?}",
            plan.args
        );
    }
}

/// A directory granted by descriptor is mounted by descriptor wherever the
/// plan repeats it, and the plan still runs.
#[test]
fn a_granted_directory_is_mounted_by_descriptor_at_every_path() {
    if orbit_exec::defer_in_worker_sandbox(
        "linux_sandbox::a_granted_directory_is_mounted_by_descriptor_at_every_path",
    ) {
        return;
    }
    let (_temp, workspace) = fresh_workspace();
    let source = fs::File::open(&workspace).expect("open the granted directory");
    let script = format!(
        "printf written > '{0}/result.txt' && cat '{LINUX_STABLE_WORKSPACE_MOUNT}/result.txt'",
        workspace.display()
    );
    let plan = compile_linux_bwrap_argv_with_authority(
        &orbit_common::Env::capture(),
        &profile(vec![subtree(&workspace)]),
        &LinuxBwrapCommand {
            program: "/bin/sh",
            args: &["-c".to_string(), script],
            cwd: Some(&workspace),
            managed_worktree: true,
        },
        vec![LinuxBwrapMountAuthority {
            destination: workspace.clone(),
            source: std::sync::Arc::new(source),
        }],
        None,
    )
    .expect("compile a descriptor plan");

    let granted = workspace.display().to_string();
    for args in plan.args.windows(3) {
        assert!(
            !(matches!(args[0].as_str(), "--bind" | "--ro-bind") && args[1] == granted),
            "the granted directory is never mounted by name: {:?}",
            plan.args
        );
    }
    if probe_or_defer("a_granted_directory_is_mounted_by_descriptor_at_every_path").is_some() {
        let output = run_captured(&plan, &child_env(&[("PATH", PATH)]), Some(&workspace));
        assert_output_success(&output);
        assert_eq!(output.stdout, b"written");
    }
}

/// Descriptor substitution rewrites Bubblewrap's own options and leaves the
/// command's arguments as the caller wrote them.
#[test]
fn descriptor_mounts_keep_the_command_arguments() {
    if orbit_exec::defer_in_worker_sandbox(
        "linux_sandbox::descriptor_mounts_keep_the_command_arguments",
    ) {
        return;
    }
    let (_temp, workspace) = fresh_workspace();
    let granted = workspace.display().to_string();
    let args: Vec<String> = [
        "-c",
        "true",
        "--bind",
        &granted,
        "/first",
        "--ro-bind",
        &granted,
        "/second",
    ]
    .map(str::to_string)
    .to_vec();
    let plan = compile_with_granted_directory(
        &profile(vec![subtree(&workspace)]),
        &workspace,
        &workspace,
        &args,
    )
    .expect("compile a descriptor plan");

    let options_end = plan
        .args
        .iter()
        .position(|arg| arg == "--")
        .expect("command separator");
    assert_eq!(plan.args[options_end + 1], "/bin/sh");
    assert_eq!(plan.args[options_end + 2..], args);
}

/// A granted directory that the plan also mounts read-only over itself is
/// mounted by descriptor both times, and only its writable mount satisfies the
/// grant.
#[test]
fn a_read_only_mount_of_a_granted_directory_uses_its_descriptor() {
    if orbit_exec::defer_in_worker_sandbox(
        "linux_sandbox::a_read_only_mount_of_a_granted_directory_uses_its_descriptor",
    ) {
        return;
    }
    let (_temp, workspace) = fresh_workspace();
    let kept = workspace.join("kept");
    fs::create_dir(&kept).expect("kept directory");
    let granted = kept.display().to_string();
    let deny = format!("!{}", subtree(&kept));
    let command = ["-c".to_string(), "true".to_string()];

    let plan = compile_with_granted_directory(
        &profile(vec![subtree(&workspace), subtree(&kept), deny.clone()]),
        &workspace,
        &kept,
        &command,
    )
    .expect("compile a descriptor plan");
    for option in ["--bind-fd", "--ro-bind-fd"] {
        assert!(
            plan.args
                .windows(3)
                .any(|args| args[0] == option && args[2] == granted),
            "{option} mounts the granted directory: {:?}",
            plan.args
        );
    }
    assert!(
        !plan.args.windows(3).any(|args| {
            matches!(args[0].as_str(), "--bind" | "--ro-bind") && args[1] == granted
        }),
        "the granted directory is never mounted by name: {:?}",
        plan.args
    );

    let error = compile_with_granted_directory(
        &profile(vec![subtree(&workspace), deny]),
        &workspace,
        &kept,
        &command,
    )
    .map(|plan| plan.args)
    .expect_err("a read-only mount does not satisfy a writable grant");
    assert!(matches!(error, OrbitError::PolicyDenied(_)), "{error:?}");
}

/// A managed `/bin/sh` plan in `workspace` that holds `directory` by descriptor.
fn compile_with_granted_directory(
    resolved: &ResolvedFsProfile,
    workspace: &Path,
    directory: &Path,
    args: &[String],
) -> Result<LinuxBwrapPlan, OrbitError> {
    let source = fs::File::open(directory).expect("open the granted directory");
    compile_linux_bwrap_argv_with_authority(
        &orbit_common::Env::capture(),
        resolved,
        &LinuxBwrapCommand {
            program: "/bin/sh",
            args,
            cwd: Some(workspace),
            managed_worktree: true,
        },
        vec![LinuxBwrapMountAuthority {
            destination: directory.to_path_buf(),
            source: std::sync::Arc::new(source),
        }],
        None,
    )
}

/// A linked checkout's metadata pointer is a small regular file that names a
/// Git directory.
#[test]
fn git_metadata_mounts_read_a_well_formed_pointer() {
    if orbit_exec::defer_in_worker_sandbox(
        "linux_sandbox::git_metadata_mounts_read_a_well_formed_pointer",
    ) {
        return;
    }
    let temp = tempfile::tempdir_in("/tmp").expect("fixture under /tmp");
    let root = temp.path().canonicalize().expect("canonical root");
    let (_primary, workspace) = linked_worktree(&root);
    let pointer = workspace.join(".git");
    let text = fs::read_to_string(&pointer).expect("pointer");
    let resolved = profile(vec![subtree(&workspace)]);
    let refused = |case: &str| {
        let error = compile_true(&resolved, &workspace, false)
            .map(|plan| plan.args)
            .expect_err(case);
        assert!(
            matches!(
                error,
                OrbitError::PolicyDenied(_) | OrbitError::Execution(_)
            ),
            "{case}: {error:?}"
        );
    };
    compile_true(&resolved, &workspace, false).expect("a linked checkout compiles");

    fs::write(&pointer, format!("{text}{}", " ".repeat(64 * 1024))).expect("long pointer");
    refused("an oversized pointer");

    let copy = root.join("pointer-copy");
    fs::write(&copy, &text).expect("copy");
    fs::remove_file(&pointer).expect("remove pointer");
    symlink(&copy, &pointer).expect("linked pointer");
    refused("a pointer that is a link");

    let empty = root.join("not-a-git-directory");
    fs::create_dir(&empty).expect("empty directory");
    fs::remove_file(&pointer).expect("remove link");
    fs::write(&pointer, format!("gitdir: {}\n", empty.display())).expect("pointer");
    refused("a target that is not a Git directory");
}
