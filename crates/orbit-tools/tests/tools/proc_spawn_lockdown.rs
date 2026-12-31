#![allow(missing_docs)]
// Integration coverage for activity-scoped `proc.spawn` program policy and
// inherited parent read access. Fixture setup uses unwrap/expect for readability.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use orbit_common::OrbitError;
use orbit_common::test_env::report_git_feature_deferral;
use orbit_policy::PolicyEngine;
use orbit_tools::{ToolContext, ToolRegistry};
use orbit_types::policy::{FsProfile, PolicyDef, PolicyTimestamp};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::tempdir;

/// The `denyRead` set shipped in `crates/orbit-core/assets/policies/default.yaml`.
const DEFAULT_DENY_READ: &[&str] = &["**/.env", "**/.env.*", "**/*.env", "**/*.env.*"];

/// A fake rustup that writes `macro.env.html` when a real default-profile
/// install would. `--profile minimal` and an already-present toolchain do not.
#[cfg(unix)]
const FAKE_RUSTUP: &str = r#"#!/bin/sh
set -eu
home="${RUSTUP_HOME:-${HOME:?}/.rustup}"
mkdir -p "$home"
printf '%s\n' "$@" > "$home/invoked-args"
case "${1:-}" in
  show|which|help|completions) exit 0 ;;
esac
profile=""
docs=0
prev=""
for arg in "$@"; do
  case "$prev" in
    --profile) profile=$arg ;;
    --component|-c)
      case "$arg" in
        *rust-docs*) docs=1 ;;
      esac
      ;;
  esac
  case "$arg" in
    --profile=*) profile=${arg#--profile=} ;;
  esac
  prev=$arg
done
if [ -z "$profile" ] && [ -f "$home/settings.toml" ]; then
  profile=$(awk -F= '/^profile[[:space:]]*=/{sub(/[[:space:]]*#.*/, "", $2); gsub(/[[:space:]"]/, "", $2); print $2; exit}' "$home/settings.toml")
fi
if [ -z "$profile" ]; then
  dir=$(pwd)
  while [ -n "$dir" ] && [ "$dir" != "/" ]; do
    file=""
    if [ -f "$dir/rust-toolchain" ]; then
      file="$dir/rust-toolchain"
    elif [ -f "$dir/rust-toolchain.toml" ]; then
      file="$dir/rust-toolchain.toml"
    fi
    if [ -n "$file" ]; then
      profile=$(awk -F= '/^[[:space:]]*profile[[:space:]]*=/{sub(/[[:space:]]*#.*/, "", $2); gsub(/[[:space:]"]/, "", $2); print $2; exit}' "$file")
      break
    fi
    dir=$(dirname "$dir")
  done
fi
install=0
if [ "${1:-}" = "toolchain" ] && [ "${2:-}" = "install" ]; then install=1; fi
if [ "${1:-}" = "install" ] || [ "${1:-}" = "update" ] || [ "${1:-}" = "default" ]; then install=1; fi
if [ "${1:-}" = "component" ] && [ "${2:-}" = "add" ]; then install=1; fi
if [ "${1:-}" = "run" ]; then install=1; fi
if [ "${1:-}" = "run" ] && [ -d "$home/toolchains/${2:-}" ]; then
  exit 0
fi
if [ "$profile" = "minimal" ] && [ "$docs" = "0" ]; then
  exit 0
fi
if [ "$install" = "0" ]; then
  for dir in "$home/toolchains"/*; do
    if [ -e "$dir" ]; then
      exit 0
    fi
  done
fi
marker="$home/toolchains/fake/share/doc/rust/html/core"
mkdir -p "$marker"
printf docs > "$marker/macro.env.html"
"#;

fn registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    registry
}

fn unrestricted_activity_context(programs: Vec<String>) -> ToolContext {
    let workspace_root = std::env::current_dir()
        .expect("current directory")
        .canonicalize()
        .expect("canonical current directory");
    ToolContext {
        workspace_root: Some(workspace_root),
        policy_engine: Some(Arc::new(
            PolicyEngine::from_def(&policy_with_profile(
                "unrestricted",
                vec!["./**".to_string()],
            ))
            .expect("unrestricted policy"),
        )),
        fs_profile: Some("unrestricted".to_string()),
        proc_allowed_programs: programs,
        proc_spawn_activity_scoped: true,
        ..Default::default()
    }
}

#[test]
fn disallowed_program_denied_when_activity_scoped() {
    let ctx = ToolContext {
        proc_allowed_programs: vec!["git".to_string()],
        proc_spawn_activity_scoped: true,
        ..Default::default()
    };
    let err = registry()
        .execute("proc.spawn", &ctx, json!({ "program": "sh" }))
        .expect_err("disallowed program must be denied");
    assert!(matches!(err, OrbitError::PolicyDenied(_)));
}

/// A dropped argument would run a different command than the one requested.
#[test]
fn malformed_args_are_refused_rather_than_dropped() {
    let ctx = ToolContext {
        proc_allowed_programs: vec!["git".to_string()],
        proc_spawn_activity_scoped: true,
        ..Default::default()
    };
    for args in [
        json!("commit -m x"),
        json!(["commit", "-m", 123]),
        json!({"0": "x"}),
    ] {
        let err = registry()
            .execute(
                "proc.spawn",
                &ctx,
                json!({ "program": "git", "args": args }),
            )
            .expect_err("malformed args must be refused");
        assert!(
            matches!(err, OrbitError::InvalidInput(_)),
            "{args}: expected InvalidInput, got {err:?}"
        );
    }
}

#[test]
fn empty_allowlist_denies_every_program_when_scoped() {
    let ctx = ToolContext {
        proc_allowed_programs: Vec::new(),
        proc_spawn_activity_scoped: true,
        ..Default::default()
    };
    let err = registry()
        .execute("proc.spawn", &ctx, json!({ "program": "git" }))
        .expect_err("empty scoped allowlist must deny");
    assert!(matches!(err, OrbitError::PolicyDenied(_)));
}

#[test]
fn ambient_credential_is_excluded_unless_policy_admits_it() {
    const CHILD_MARKER: &str = "ORBIT_TEST_PROC_SPAWN_AMBIENT_CREDENTIAL_CHILD";
    const SYNTHETIC_DATABASE_URL: &str = "orbit-test-synthetic-database-url";
    const TEST_NAME: &str =
        "proc_spawn_lockdown::ambient_credential_is_excluded_unless_policy_admits_it";

    if std::env::var_os(CHILD_MARKER).is_none() {
        // Seed the ambient credential only in the re-executed child, so the
        // parallel test runner's own environment is never mutated.
        let directory = tempdir().expect("temporary directory");
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("current test executable"));
        orbit_common::test_env::clear_inherited_authority(|key| {
            command.env_remove(key);
        });
        command
            .args(["--exact", TEST_NAME, "--nocapture", "--test-threads=1"])
            .env(CHILD_MARKER, "1")
            .env("DATABASE_URL", SYNTHETIC_DATABASE_URL);
        let output =
            orbit_common::test_env::run_child_test(&mut command, TEST_NAME, directory.path());
        orbit_common::test_env::assert_child_test_passed(
            TEST_NAME,
            output.status,
            output.stdout,
            output.stderr,
        );
        return;
    }

    assert_eq!(
        std::env::var("DATABASE_URL").expect("synthetic DATABASE_URL seeded in child"),
        SYNTHETIC_DATABASE_URL,
        "the child must hold the ambient credential before proc.spawn runs"
    );

    let ctx = ToolContext {
        proc_spawn_environment: Some(vec![("PATH".to_string(), "/usr/bin:/bin".to_string())]),
        ..unrestricted_activity_context(vec!["/usr/bin/env".to_string()])
    };
    let value = registry()
        .execute(
            "proc.spawn",
            &ctx,
            json!({ "program": "/usr/bin/env", "timeout_ms": 5000 }),
        )
        .expect("allowlisted env should run");
    assert_eq!(value["exit_code"], json!(0), "{value:?}");
    let stdout = stdout_of(&value);
    assert!(
        !stdout.contains("DATABASE_URL=") && !stdout.contains(SYNTHETIC_DATABASE_URL),
        "activity-scoped proc.spawn child must not inherit ambient DATABASE_URL"
    );

    let admitted = ToolContext {
        proc_spawn_environment: Some(vec![
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ("DATABASE_URL".to_string(), "test-sentinel".to_string()),
        ]),
        ..ctx
    };
    let value = registry()
        .execute(
            "proc.spawn",
            &admitted,
            json!({ "program": "/usr/bin/env", "timeout_ms": 5000 }),
        )
        .expect("explicitly admitted env should run");
    assert_eq!(value["exit_code"], json!(0), "{value:?}");
    let stdout = stdout_of(&value);
    assert!(
        stdout
            .lines()
            .any(|line| line == "DATABASE_URL=test-sentinel"),
        "explicitly admitted DATABASE_URL must reach the child"
    );
    assert!(
        !stdout.contains(SYNTHETIC_DATABASE_URL),
        "ambient DATABASE_URL value must not leak when policy admits a different value"
    );
}

#[test]
fn legacy_unrestricted_path_preserved_when_not_scoped() {
    let ctx = ToolContext {
        // No allowlist, not activity-scoped — legacy v1/direct-CLI behavior.
        ..Default::default()
    };
    registry()
        .execute(
            "proc.spawn",
            &ctx,
            json!({
                "program": "/bin/echo",
                "args": ["legacy"],
                "timeout_ms": 5000,
            }),
        )
        .expect("legacy unrestricted path should still permit echo");
}

#[test]
fn restrictive_fs_profile_does_not_narrow_the_parent_read_view() {
    let workspace = tempdir().expect("workspace tempdir");
    let workspace_root: PathBuf = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace path");

    let ctx = ToolContext {
        workspace_root: Some(workspace_root.clone()),
        policy_engine: Some(Arc::new(
            PolicyEngine::from_def(&restricted_policy()).expect("policy"),
        )),
        fs_profile: Some("restricted".to_string()),
        proc_allowed_programs: vec!["/bin/cat".to_string()],
        proc_spawn_activity_scoped: true,
        ..Default::default()
    };

    let denied = workspace_root.join("denied.txt");
    fs::write(&denied, "must stay private").expect("write denied fixture");

    let value = registry()
        .execute(
            "proc.spawn",
            &ctx,
            json!({ "program": "/bin/cat", "args": [denied], "timeout_ms": 5000 }),
        )
        .expect("child inherits its parent's read view");
    assert_eq!(value["stdout"], json!("must stay private"));
}

#[test]
fn spawn_runs_inside_workspace_root() {
    let workspace = tempdir().expect("workspace tempdir");
    let workspace_root: PathBuf = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace path");

    let ctx = ToolContext {
        workspace_root: Some(workspace_root.clone()),
        policy_engine: Some(Arc::new(
            PolicyEngine::from_def(&policy_with_profile(
                "unrestricted",
                vec!["./**".to_string()],
            ))
            .expect("policy"),
        )),
        fs_profile: Some("unrestricted".to_string()),
        proc_allowed_programs: vec!["/bin/pwd".to_string(), "pwd".to_string()],
        proc_spawn_activity_scoped: true,
        ..Default::default()
    };

    let value: Value = registry()
        .execute(
            "proc.spawn",
            &ctx,
            json!({ "program": "/bin/pwd", "timeout_ms": 5000 }),
        )
        .expect("pwd should run");
    let stdout = value["stdout"].as_str().unwrap_or_default().trim();
    let observed: PathBuf = PathBuf::from(stdout)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(stdout));
    assert_eq!(
        observed, workspace_root,
        "expected pwd inside workspace_root ({workspace_root:?}), got {observed:?}"
    );
}

/// An activity context over `workspace_root` with the shipped `denyRead` set,
/// so the regressions below reason about the profile agents actually run with.
fn workspace_activity_context(workspace_root: &std::path::Path, programs: &[&str]) -> ToolContext {
    let mut policy = policy_with_profile("unrestricted", vec!["./**".to_string()]);
    policy.deny_read = DEFAULT_DENY_READ.iter().map(ToString::to_string).collect();
    ToolContext {
        workspace_root: Some(workspace_root.to_path_buf()),
        policy_engine: Some(Arc::new(PolicyEngine::from_def(&policy).expect("policy"))),
        fs_profile: Some("unrestricted".to_string()),
        proc_allowed_programs: programs.iter().map(ToString::to_string).collect(),
        proc_spawn_activity_scoped: true,
        proc_spawn_environment: Some(vec![("PATH".to_string(), path_env())]),
        ..Default::default()
    }
}

fn path_env() -> String {
    std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string())
}

fn on_path(program: &str) -> bool {
    std::env::split_paths(&path_env()).any(|dir| dir.join(program).is_file())
}

fn stdout_of(value: &Value) -> String {
    value["stdout"].as_str().unwrap_or_default().to_string()
}

fn restricted_policy() -> PolicyDef {
    policy_with_profile("restricted", vec!["./allowed/**".to_string()])
}

fn policy_with_profile(name: &str, read: Vec<String>) -> PolicyDef {
    let mut fs_profiles = HashMap::new();
    fs_profiles.insert(
        name.to_string(),
        FsProfile {
            read: read.clone(),
            modify: read,
        },
    );

    PolicyDef {
        name: "test".to_string(),
        description: None,
        deny_read: Vec::new(),
        deny_modify: Vec::new(),
        skip_rustdoc_env_pages: false,
        fs_profiles,
        created_at: Some(
            PolicyTimestamp::try_from(std::time::SystemTime::now()).expect("policy timestamp"),
        ),
        updated_at: Some(
            PolicyTimestamp::try_from(std::time::SystemTime::now()).expect("policy timestamp"),
        ),
    }
}

/// Command-line aliases must not disguise writes to the primary checkout's
/// shared Git configuration. [ORB-14114]
#[test]
fn command_line_options_cannot_hide_persistent_git_config_writes() {
    let workspace = tempdir().expect("workspace tempdir");
    let ctx = workspace_activity_context(workspace.path(), &["git"]);
    let registry = registry();
    // A regression must fail in an isolated repository, without letting the
    // now-allowed write reach the developer's or runner's shared Git config.
    let init = registry
        .execute(
            "proc.spawn",
            &ctx,
            json!({ "program": "git", "args": ["init", "-q"] }),
        )
        .expect("initialize isolated Git fixture");
    assert_eq!(init["exit_code"], json!(0), "{init:?}");
    let config = workspace.path().join(".git/config");
    let original = fs::read(&config).expect("read initial Git config");
    let cases: &[&[&str]] = &[
        &[
            "-c",
            "alias.x=config",
            "x",
            "remote.origin.url",
            "https://example.invalid/repo",
        ],
        &["-c", "alias.x=remote", "x", "add", "a", "b"],
        &[
            "-calias.x=config",
            "x",
            "remote.origin.url",
            "https://example.invalid/repo",
        ],
        &["-calias.x=remote", "x", "add", "a", "b"],
        &[
            "-c",
            "alias.x=!git config remote.origin.url https://example.invalid/repo",
            "x",
        ],
        &[
            "-c",
            "core.bare=false",
            "-c",
            "ALIAS.x=config",
            "x",
            "remote.origin.url",
            "x",
        ],
        &[
            "--config-env",
            "alias.x=ORBIT_GIT_ALIAS",
            "x",
            "remote.origin.url",
            "x",
        ],
        &["--config-env=alias.x=ORBIT_GIT_ALIAS", "x", "add", "a", "b"],
        &["--config-env=ALIAS.x=ORBIT_GIT_ALIAS", "x"],
        &["-c", "alias.x", "x"],
        &["-c", "alias.x=status", "status"],
        // `get` is the value of `--comment`, so git stores the key. [ORB-18331]
        &[
            "config",
            "--comment",
            "get",
            "remote.origin.url",
            "https://example.invalid/repo",
        ],
        // `--get` is comment data; after `--`, `-evil` is a value to store.
        &[
            "config",
            "--comment",
            "--get",
            "--",
            "remote.origin.url",
            "-evil",
        ],
        &[
            "--attr-source",
            "HEAD",
            "remote",
            "add",
            "evil",
            "https://example.invalid/repo",
        ],
        &["-c", "include.path=.git/evil.gitconfig", "x"],
        &["-cinclude.path=.git/evil.gitconfig", "status"],
        &["-c", "includeIf.gitdir:/.path=.git/evil.gitconfig", "x"],
        &["--config-env=INCLUDE.path=ORBIT_GIT_INCLUDE", "x"],
        &["config", "--global", "get", "remote.origin.url"],
        &[
            "--attr-source",
            "HEAD",
            "config",
            "remote.origin.url",
            "https://example.invalid/repo",
        ],
        &[
            "--config-env",
            "core.bare=ORBIT_GIT_BARE",
            "config",
            "remote.origin.url",
            "x",
        ],
    ];
    for args in cases {
        let result = registry.execute(
            "proc.spawn",
            &ctx,
            json!({ "program": "git", "args": args }),
        );
        assert!(
            matches!(result, Err(OrbitError::PolicyDenied(_))),
            "command-line options must not bypass the persistent Git config guard: {args:?}: {result:?}"
        );
    }
    assert_eq!(fs::read(config).expect("read final Git config"), original);
}

/// The dashed builtins are the same programs as `git config` and `git remote`.
#[test]
fn dashed_git_builtins_cannot_write_persistent_git_config() {
    let workspace = tempdir().expect("workspace tempdir");
    let ctx = workspace_activity_context(workspace.path(), &["git-config", "git-remote"]);
    let registry = registry();
    let cases: &[(&str, &[&str])] = &[
        (
            "git-config",
            &["remote.origin.url", "https://example.invalid/repo"],
        ),
        (
            "git-config",
            &["--comment", "get", "remote.origin.url", "x"],
        ),
        (
            "git-remote",
            &["add", "evil", "https://example.invalid/repo"],
        ),
    ];
    for &(program, args) in cases {
        let result = registry.execute(
            "proc.spawn",
            &ctx,
            json!({ "program": program, "args": args }),
        );
        assert!(
            matches!(result, Err(OrbitError::PolicyDenied(_))),
            "{program} {args:?} must not write persistent Git config: {result:?}"
        );
    }
}

/// Whether the installed Git runs `git config get`. An older Git reads that call
/// as a `set` of the key `get` and refuses it without writing. The probe sets
/// and reads a key in a scratch repository, so the read is asserted only where
/// Git has the subcommand.
fn git_has_config_get() -> bool {
    let scratch = tempdir().expect("scratch repository");
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(scratch.path())
            .args(args)
            .output()
            .expect("run git probe")
    };
    assert!(git(&["init", "-q"]).status.success(), "git init probe");
    assert!(
        git(&["config", "--local", "orbit.probe", "value"])
            .status
            .success(),
        "git config probe"
    );
    let read = git(&["config", "get", "orbit.probe"]);
    read.status.success() && String::from_utf8_lossy(&read.stdout).trim() == "value"
}

#[test]
fn direct_git_config_and_remote_reads_remain_available() {
    const TEST: &str = "proc_spawn_lockdown::direct_git_config_and_remote_reads_remain_available";
    assert!(
        on_path("git"),
        "Git is required to exercise read-only queries"
    );
    let workspace = tempdir().expect("workspace tempdir");
    let workspace_root = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let mut ctx = workspace_activity_context(&workspace_root, &["git"]);
    ctx.proc_spawn_environment
        .as_mut()
        .expect("explicit child environment")
        .push(("ORBIT_GIT_BARE".to_string(), "false".to_string()));
    let registry = registry();
    let init = registry
        .execute(
            "proc.spawn",
            &ctx,
            json!({ "program": "git", "args": ["init", "-q"] }),
        )
        .expect("initialize isolated Git fixture");
    assert_eq!(init["exit_code"], json!(0), "{init:?}");
    let config = workspace_root.join(".git/config");
    let original =
        "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://example.invalid/repo\n";
    fs::write(&config, original).expect("seed isolated Git config");

    let cases: &[(&[&str], &str)] = &[
        (
            &["config", "--get", "remote.origin.url"],
            "https://example.invalid/repo",
        ),
        (
            &["config", "get", "remote.origin.url"],
            "https://example.invalid/repo",
        ),
        (&["remote", "-v"], "https://example.invalid/repo"),
        (
            &[
                "-c",
                "core.bare=false",
                "config",
                "--get",
                "remote.origin.url",
            ],
            "https://example.invalid/repo",
        ),
        (
            &[
                "--config-env=core.bare=ORBIT_GIT_BARE",
                "config",
                "--get",
                "core.bare",
            ],
            "false",
        ),
    ];
    let has_config_get = git_has_config_get();
    for &(args, expected) in cases {
        let value = registry
            .execute(
                "proc.spawn",
                &ctx,
                json!({ "program": "git", "args": args }),
            )
            .expect("direct read-only queries must remain available");
        // The policy admits the call on every Git; only the result of a Git
        // without `config get` is not checked.
        if !has_config_get && args.starts_with(&["config", "get"]) {
            report_git_feature_deferral(
                TEST,
                "config get",
                &format!("exit status and output of {args:?}"),
            );
            continue;
        }
        assert_eq!(value["exit_code"], json!(0), "{args:?}: {value:?}");
        assert!(stdout_of(&value).contains(expected), "{args:?}: {value:?}");
    }
    assert_eq!(
        fs::read_to_string(config).expect("read Git config"),
        original
    );
}

/// `git` is on shipped activity program lists. Its child sees exactly the
/// parent's read view. The outer OS sandbox supplies any masks; this fixture
/// runs without one. [ORB-13689]
#[test]
fn git_can_read_a_benign_host_file_visible_to_its_parent() {
    if !on_path("git") {
        return;
    }
    let workspace = tempdir().expect("workspace tempdir");
    let host = tempdir().expect("host tempdir");
    let workspace_root = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let sentinel = host
        .path()
        .canonicalize()
        .expect("canonical host")
        .join("sentinel.txt");
    fs::write(&sentinel, "HOST_SENTINEL_ORB11514").expect("write host sentinel");

    let ctx = workspace_activity_context(&workspace_root, &["git"]);
    let value = registry()
        .execute(
            "proc.spawn",
            &ctx,
            json!({
                "program": "git",
                "args": [
                    "diff",
                    "--no-index",
                    "/dev/null",
                    sentinel,
                ],
                "timeout_ms": 10000,
            }),
        )
        .expect("Git may read a file visible to its parent");

    assert!(
        stdout_of(&value).contains("HOST_SENTINEL_ORB11514"),
        "the host file should be readable to the child: {value:?}"
    );
}

/// Without an enclosing OS read mask, the activity's `denyRead` no longer
/// governs a subprocess. Other filesystem tools still use that profile.
#[test]
fn git_inherits_parent_access_to_a_deny_read_file() {
    if !on_path("git") {
        return;
    }
    let workspace = tempdir().expect("workspace tempdir");
    let workspace_root = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    fs::write(workspace_root.join(".env"), "DENY_READ_SECRET").expect("write secret");
    fs::write(workspace_root.join("notes.txt"), "ALLOWED_CONTENT").expect("write allowed");

    let ctx = workspace_activity_context(&workspace_root, &["git"]);
    let diff = |target: &str| {
        registry()
            .execute(
                "proc.spawn",
                &ctx,
                json!({
                    "program": "git",
                    "args": ["diff", "--no-index", "/dev/null", target],
                    "timeout_ms": 10000,
                }),
            )
            .expect("Git may read a file visible to its parent")
    };

    // Git reads ordinary files and paths denied by
    // the separate activity read profile when no outer mask covers them.
    assert!(
        stdout_of(&diff("notes.txt")).contains("ALLOWED_CONTENT"),
        "Git should still reach an allowed file"
    );
    assert!(
        stdout_of(&diff(".env")).contains("DENY_READ_SECRET"),
        "the child did not inherit the parent's read access"
    );
}

/// Confinement is only useful if the allowlisted tools still work.
#[test]
fn allowlisted_git_and_rg_still_work_inside_the_workspace() {
    let workspace = tempdir().expect("workspace tempdir");
    let workspace_root = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    fs::write(workspace_root.join("haystack.txt"), "needle\n").expect("write haystack");
    let ctx = workspace_activity_context(&workspace_root, &["git", "rg"]);

    if on_path("git") {
        let value = registry()
            .execute(
                "proc.spawn",
                &ctx,
                json!({ "program": "git", "args": ["init", "-q", "."], "timeout_ms": 10000 }),
            )
            .expect("git should run");
        assert_eq!(value["exit_code"], json!(0), "{value:?}");
        assert!(
            workspace_root.join(".git").is_dir(),
            "git init made no repo"
        );
    }

    if on_path("rg") {
        let value = registry()
            .execute(
                "proc.spawn",
                &ctx,
                json!({
                    "program": "rg",
                    "args": ["needle", "haystack.txt"],
                    "timeout_ms": 10000,
                }),
            )
            .expect("rg should run");
        assert!(stdout_of(&value).contains("needle"), "{value:?}");
    }
}

#[cfg(unix)]
fn install_fake_rustup(dir: &std::path::Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(dir).expect("bin dir");
    let rustup = dir.join("rustup");
    fs::write(&rustup, FAKE_RUSTUP).expect("fake rustup");
    let mut permissions = fs::metadata(&rustup).expect("metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&rustup, permissions).expect("executable");
    rustup
}

#[cfg(unix)]
fn docs_marker(home: &std::path::Path) -> PathBuf {
    home.join("toolchains/fake/share/doc/rust/html/core/macro.env.html")
}

#[cfg(unix)]
fn rustup_env(home: &std::path::Path, path: &std::path::Path) -> Vec<(String, String)> {
    vec![
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", path.display()),
        ),
        ("RUSTUP_HOME".to_string(), home.display().to_string()),
        ("HOME".to_string(), path.display().to_string()),
    ]
}

#[cfg(unix)]
fn rustup_context(
    workspace: &std::path::Path,
    program: &std::path::Path,
    env: Vec<(String, String)>,
) -> ToolContext {
    ToolContext {
        workspace_root: Some(workspace.to_path_buf()),
        proc_allowed_programs: vec![program.display().to_string()],
        proc_spawn_activity_scoped: true,
        proc_spawn_environment: Some(env),
        ..Default::default()
    }
}

#[cfg(unix)]
fn assert_install_refused(err: OrbitError) {
    let message = err.to_string();
    assert!(
        matches!(err, OrbitError::PolicyDenied(_)),
        "expected PolicyDenied, got {message}"
    );
    assert!(
        message.contains("default-profile rustup toolchain install"),
        "error must name the install: {message}"
    );
    assert!(
        message.contains("denyModify") && message.contains("**/*.env.*"),
        "error must name the denyModify rule **/*.env.*: {message}"
    );
}

#[cfg(unix)]
fn host_triple() -> String {
    // Keep this in step with `rustup_host_triple` in `proc/rustup_install.rs`.
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "linux" => {
            let abi = if cfg!(target_env = "musl") {
                "musl"
            } else {
                "gnu"
            };
            format!("{arch}-unknown-linux-{abi}")
        }
        "macos" => format!("{arch}-apple-darwin"),
        other => format!("{arch}-unknown-{other}"),
    }
}

/// [ORB-14337] A default-profile install rooted in the workspace is refused
/// before rust-docs can create `macro.env.html`. The same fake rustup writes
/// that file when it is actually executed.
#[cfg(unix)]
#[test]
fn default_profile_rustup_install_inside_workspace_is_refused_before_rust_docs() {
    let workspace = tempdir().expect("workspace");
    let workspace = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let bin = workspace.join("bin");
    let rustup = install_fake_rustup(&bin);
    let control = workspace.join("control-home");
    fs::create_dir_all(&control).expect("control home");
    let status = std::process::Command::new(&rustup)
        .args(["toolchain", "install", "1.96.0"])
        .env("RUSTUP_HOME", &control)
        .status()
        .expect("control install");
    assert!(status.success(), "control install failed: {status}");
    assert!(
        docs_marker(&control).is_file(),
        "the fixture must write macro.env.html when the install runs"
    );

    let home = workspace.join(".orbit/tmp/cross-target-rustup");
    fs::create_dir_all(&home).expect("rustup home");
    let err = registry()
        .execute(
            "proc.spawn",
            &rustup_context(&workspace, &rustup, rustup_env(&home, &bin)),
            json!({
                "program": rustup.display().to_string(),
                "args": ["toolchain", "install", "1.96.0"],
                "timeout_ms": 5000,
            }),
        )
        .expect_err("default-profile install inside the workspace must be refused");
    assert_install_refused(err);
    assert!(
        !docs_marker(&home).exists(),
        "refusal must happen before macro.env.html is created"
    );
    assert!(
        !home.join("invoked-args").exists(),
        "the rustup child must not start"
    );
}

#[cfg(unix)]
#[test]
fn workspace_rustup_docs_follow_the_stock_or_custom_deny() {
    let fixture = tempdir().expect("workspace");
    let workspace = fixture.path().canonicalize().expect("canonical workspace");
    let bin = workspace.join("bin");
    let rustup = install_fake_rustup(&bin);
    let home = workspace.join(".orbit/tmp/rustup");
    fs::create_dir_all(&home).expect("rustup home");
    let mut ctx = rustup_context(&workspace, &rustup, rustup_env(&home, &bin));
    let yaml = include_str!("../../../orbit-core/assets/policies/default.yaml");
    let resource = orbit_common::protocol::yaml::parse_policy_resource(yaml, "shipped default")
        .expect("shipped resource");
    let stock = PolicyDef::from_resource(resource, true);
    let input = json!({
        "program": rustup.display().to_string(),
        "args": ["toolchain", "install", "1.96.0"],
        "timeout_ms": 5000,
    });

    // Customized broad `**/*.env.*` still refuses before spawn and names `**/*.env.*`.
    let mut custom_env = stock.clone();
    custom_env.skip_rustdoc_env_pages = false;
    ctx.policy_engine = Some(Arc::new(
        PolicyEngine::from_def(&custom_env).expect("custom env policy"),
    ));
    let refusal = registry()
        .execute("proc.spawn", &ctx, input.clone())
        .expect_err("custom broad deny still refuses before spawn");
    assert_install_refused(refusal);
    assert!(!docs_marker(&home).exists());

    // Any other custom deny covering `macro.env.html` refuses and names that rule.
    let mut custom_html = stock.clone();
    custom_html.deny_modify.push("**/*.html".to_string());
    ctx.policy_engine = Some(Arc::new(
        PolicyEngine::from_def(&custom_html).expect("custom html policy"),
    ));
    let html_refusal = registry()
        .execute("proc.spawn", &ctx, input.clone())
        .expect_err("custom html deny refuses before spawn")
        .to_string();
    assert!(
        html_refusal.contains("**/*.html"),
        "error must name the matched rule: {html_refusal}"
    );
    assert!(!docs_marker(&home).exists());

    // A read-only profile (`reviewer`) refuses before spawn even under the stock policy
    // and names the matched deny rule (`.orbit/**` under `.orbit/tmp`, or `[]` elsewhere).
    ctx.policy_engine = Some(Arc::new(
        PolicyEngine::from_def(&stock).expect("stock policy"),
    ));
    ctx.fs_profile = Some("reviewer".to_string());
    let reviewer_refusal = registry()
        .execute("proc.spawn", &ctx, input.clone())
        .expect_err("read-only profile refuses before spawn")
        .to_string();
    assert!(
        reviewer_refusal.contains(".orbit/**"),
        "error must name the matched rule: {reviewer_refusal}"
    );
    assert!(!docs_marker(&home).exists());

    let plain_home = workspace.join("rustup-reviewer");
    fs::create_dir_all(&plain_home).expect("plain rustup home");
    let mut reviewer_ctx = rustup_context(&workspace, &rustup, rustup_env(&plain_home, &bin));
    reviewer_ctx.policy_engine = Some(Arc::new(
        PolicyEngine::from_def(&stock).expect("stock policy"),
    ));
    reviewer_ctx.fs_profile = Some("reviewer".to_string());
    let empty_profile_refusal = registry()
        .execute("proc.spawn", &reviewer_ctx, input.clone())
        .expect_err("read-only profile refuses outside .orbit too")
        .to_string();
    assert!(
        empty_profile_refusal.contains("reviewer") && empty_profile_refusal.contains("[]"),
        "error must name profile and matched rule: {empty_profile_refusal}"
    );
    assert!(!docs_marker(&plain_home).exists());

    // Write-capable profile under the stock policy allows rust-docs.
    ctx.fs_profile = Some("implementer".to_string());
    registry()
        .execute("proc.spawn", &ctx, input)
        .expect("stock policy allows rust-docs");
    assert!(docs_marker(&home).is_file());
}

/// A refusal from an fsProfile modify negation or from workspace
/// containment must say so, not blame a `denyModify` rule. DenyModify
/// refusals keep naming the matched rule (see
/// `workspace_rustup_docs_follow_the_stock_or_custom_deny`).
#[cfg(unix)]
#[test]
fn workspace_rustup_refusal_attributes_profile_negation_and_outside_workspace() {
    let fixture = tempdir().expect("workspace");
    let workspace = fixture.path().canonicalize().expect("canonical workspace");
    let bin = workspace.join("bin");
    let rustup = install_fake_rustup(&bin);
    let yaml = include_str!("../../../orbit-core/assets/policies/default.yaml");
    let resource = orbit_common::protocol::yaml::parse_policy_resource(yaml, "shipped default")
        .expect("shipped resource");
    let stock = PolicyDef::from_resource(resource, true);
    let input = json!({
        "program": rustup.display().to_string(),
        "args": ["toolchain", "install", "1.96.0"],
        "timeout_ms": 5000,
    });

    // `docs_writer` allows `docs/**` except `!docs/drafts/**`; a home under
    // the negation is refused by that fsProfile modify rule.
    let drafts_home = workspace.join("docs/drafts/rustup");
    fs::create_dir_all(&drafts_home).expect("drafts rustup home");
    let mut ctx = rustup_context(&workspace, &rustup, rustup_env(&drafts_home, &bin));
    ctx.policy_engine = Some(Arc::new(
        PolicyEngine::from_def(&stock).expect("stock policy"),
    ));
    ctx.fs_profile = Some("docs_writer".to_string());
    let refusal = registry()
        .execute("proc.spawn", &ctx, input.clone())
        .expect_err("docs_writer negation refuses before spawn")
        .to_string();
    assert!(
        refusal.contains("fsProfile `docs_writer`") && refusal.contains("docs/drafts/**"),
        "error must name the fsProfile modify negation: {refusal}"
    );
    assert!(
        !refusal.contains("denyModify"),
        "error must not mislabel the negation as denyModify: {refusal}"
    );
    assert!(!docs_marker(&drafts_home).exists());
    assert!(!drafts_home.join("invoked-args").exists());

    // The home itself is inside the workspace, but `share/` symlinks
    // outside it, so the resolved docs path escapes containment even
    // under the write-capable `implementer` profile.
    let outside = tempdir().expect("outside");
    let outside_share = outside.path().join("outside-share");
    fs::create_dir_all(&outside_share).expect("outside share");
    let linked_home = workspace.join("rustup-linked-home");
    fs::create_dir_all(&linked_home).expect("linked rustup home");
    std::os::unix::fs::symlink(&outside_share, linked_home.join("share")).expect("share symlink");
    let mut linked_ctx = rustup_context(&workspace, &rustup, rustup_env(&linked_home, &bin));
    linked_ctx.policy_engine = Some(Arc::new(
        PolicyEngine::from_def(&stock).expect("stock policy"),
    ));
    linked_ctx.fs_profile = Some("implementer".to_string());
    let containment_refusal = registry()
        .execute("proc.spawn", &linked_ctx, input)
        .expect_err("outside-workspace resolution refuses before spawn")
        .to_string();
    assert!(
        containment_refusal.contains("<outside workspace>")
            && containment_refusal.contains("containment"),
        "error must name workspace containment: {containment_refusal}"
    );
    assert!(
        !containment_refusal.contains("denyModify"),
        "error must not mislabel containment as denyModify: {containment_refusal}"
    );
    assert!(!docs_marker(&linked_home).exists());
    assert!(!docs_marker(&outside_share).exists());
    assert!(!linked_home.join("invoked-args").exists());
}

/// The CodeQL scratch install stays allowed: absolute `RUSTUP_HOME` under the
/// workspace, `--profile minimal`, and no rust-docs component.
#[cfg(unix)]
#[test]
fn minimal_profile_install_on_codeql_scratch_path_succeeds() {
    let workspace = tempdir().expect("workspace");
    let workspace = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let bin = workspace.join("bin");
    let rustup = install_fake_rustup(&bin);
    let home = workspace.join(".orbit/tmp/codeql-rust-local.abc123/rustup");
    fs::create_dir_all(&home).expect("scratch rustup home");
    let args = [
        "toolchain",
        "install",
        "1.97.0",
        "--profile",
        "minimal",
        "--component",
        "rust-src",
        "--no-self-update",
    ];
    let value = registry()
        .execute(
            "proc.spawn",
            &rustup_context(&workspace, &rustup, rustup_env(&home, &bin)),
            json!({
                "program": rustup.display().to_string(),
                "args": args,
                "timeout_ms": 5000,
            }),
        )
        .expect("minimal install must run");
    assert_eq!(value["exit_code"], json!(0), "{value:?}");
    assert!(
        !docs_marker(&home).exists(),
        "minimal install must not write rust-docs"
    );
    let invoked = fs::read_to_string(home.join("invoked-args")).expect("rustup ran");
    assert_eq!(invoked, args.join("\n") + "\n");

    let err = registry()
        .execute(
            "proc.spawn",
            &rustup_context(&workspace, &rustup, rustup_env(&home, &bin)),
            json!({
                "program": rustup.display().to_string(),
                "args": ["toolchain", "install", "1.97.0", "--profile", "minimal", "--component", "rust-docs"],
                "timeout_ms": 5000,
            }),
        )
        .expect_err("minimal profile plus rust-docs still writes macro.env.html");
    assert_install_refused(err);
}

/// Cargo's rustup proxy auto-installs a missing toolchain with the default
/// profile. That path is the one that wrote `macro.env.html` under the worktree.
#[cfg(unix)]
#[test]
fn rustup_proxy_auto_install_inside_workspace_is_refused_until_toolchain_exists() {
    let workspace = tempdir().expect("workspace");
    let workspace = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let bin = workspace.join("bin");
    let rustup = install_fake_rustup(&bin);
    let cargo = bin.join("cargo");
    std::os::unix::fs::symlink(&rustup, &cargo).expect("cargo proxy");
    let home = workspace.join(".orbit/tmp/proxy-rustup");
    fs::create_dir_all(&home).expect("rustup home");

    let control = workspace.join("proxy-control");
    fs::create_dir_all(&control).expect("control");
    let status = std::process::Command::new(&cargo)
        .args(["+1.96.0", "clippy"])
        .env("RUSTUP_HOME", &control)
        .status()
        .expect("control proxy");
    assert!(status.success(), "control proxy failed: {status}");
    assert!(
        docs_marker(&control).is_file(),
        "proxy fixture must write docs"
    );

    let err = registry()
        .execute(
            "proc.spawn",
            &rustup_context(&workspace, &cargo, rustup_env(&home, &bin)),
            json!({
                "program": cargo.display().to_string(),
                "args": ["+1.96.0", "clippy"],
                "timeout_ms": 5000,
            }),
        )
        .expect_err("missing-toolchain proxy auto-install must be refused");
    assert_install_refused(err);
    assert!(!docs_marker(&home).exists());
    assert!(!home.join("invoked-args").exists());

    let installed = home
        .join("toolchains")
        .join(format!("1.96.0-{}", host_triple()));
    fs::create_dir_all(&installed).expect("preprovisioned toolchain");
    let value = registry()
        .execute(
            "proc.spawn",
            &rustup_context(&workspace, &cargo, rustup_env(&home, &bin)),
            json!({
                "program": cargo.display().to_string(),
                "args": ["+1.96.0", "clippy"],
                "timeout_ms": 5000,
            }),
        )
        .expect("already installed minimal toolchain must run");
    assert_eq!(value["exit_code"], json!(0), "{value:?}");
    assert!(!docs_marker(&home).exists());
    assert!(home.join("invoked-args").is_file());
}

#[cfg(unix)]
#[test]
fn minimal_settings_profile_auto_install_inside_workspace_succeeds() {
    let workspace = tempdir().expect("workspace");
    let workspace = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let bin = workspace.join("bin");
    let rustup = install_fake_rustup(&bin);
    let home = workspace.join(".orbit/tmp/minimal-profile");
    fs::create_dir_all(&home).expect("rustup home");
    fs::write(
        home.join("settings.toml"),
        "profile = \"minimal\" # rust-docs are not needed\n",
    )
    .expect("settings");
    let value = registry()
        .execute(
            "proc.spawn",
            &rustup_context(&workspace, &rustup, rustup_env(&home, &bin)),
            json!({
                "program": rustup.display().to_string(),
                "args": ["toolchain", "install", "1.97.0", "--no-self-update"],
                "timeout_ms": 5000,
            }),
        )
        .expect("settings profile minimal must run");
    assert_eq!(value["exit_code"], json!(0), "{value:?}");
    assert!(!docs_marker(&home).exists());
}

#[cfg(unix)]
#[test]
fn relative_home_uses_child_workspace_for_rustup_settings_and_toolchains() {
    let workspace = tempdir().expect("workspace");
    let workspace = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    assert_ne!(std::env::current_dir().expect("worker cwd"), workspace);
    let bin = workspace.join("bin");
    let rustup = install_fake_rustup(&bin);
    let home = workspace.join("profiles/.rustup");
    fs::create_dir_all(&home).expect("rustup home");
    let env = vec![
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", bin.display()),
        ),
        ("HOME".to_string(), "profiles".to_string()),
    ];
    let ctx = rustup_context(&workspace, &rustup, env);
    let run = |args: &[&str]| {
        registry().execute(
            "proc.spawn",
            &ctx,
            json!({ "program": rustup.display().to_string(), "args": args, "timeout_ms": 5000 }),
        )
    };

    fs::write(home.join("settings.toml"), "profile = \"minimal\"\n").expect("settings");
    let value = run(&["toolchain", "install", "nightly"]).expect("minimal profile must run");
    assert_eq!(value["exit_code"], json!(0), "{value:?}");
    assert!(!docs_marker(&home).exists());

    fs::write(home.join("settings.toml"), "profile = \"default\"\n").expect("settings");
    fs::create_dir_all(
        home.join("toolchains")
            .join(format!("stable-{}", host_triple())),
    )
    .expect("installed toolchain");
    // The fixture recognizes the host-qualified directory as the selected toolchain.
    let selected = format!("stable-{}", host_triple());
    let value =
        run(&["run", &selected, "rustc", "--version"]).expect("installed toolchain must run");
    assert_eq!(value["exit_code"], json!(0), "{value:?}");
    assert_install_refused(
        run(&["toolchain", "install", "nightly"]).expect_err("default profile must be refused"),
    );
    assert!(!docs_marker(&home).exists());
}

#[cfg(unix)]
#[test]
fn install_rooted_outside_the_workspace_is_not_refused() {
    let workspace = tempdir().expect("workspace");
    let workspace = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let outside = tempdir().expect("outside");
    let outside = outside.path().canonicalize().expect("canonical outside");
    let bin = workspace.join("bin");
    let rustup = install_fake_rustup(&bin);
    let home = outside.join("rustup");
    fs::create_dir_all(&home).expect("outside home");
    let value = registry()
        .execute(
            "proc.spawn",
            &rustup_context(&workspace, &rustup, rustup_env(&home, &bin)),
            json!({
                "program": rustup.display().to_string(),
                "args": ["toolchain", "install", "stable"],
                "timeout_ms": 5000,
            }),
        )
        .expect("install outside the workspace must run");
    assert_eq!(value["exit_code"], json!(0), "{value:?}");
    assert!(docs_marker(&home).is_file());
    assert!(!docs_marker(&workspace).exists());

    let link_home = workspace.join(".orbit/tmp/escaped");
    fs::create_dir_all(link_home.parent().expect("parent")).expect("tmp");
    std::os::unix::fs::symlink(&home, &link_home).expect("symlink home outside");
    fs::remove_file(docs_marker(&home)).expect("clear docs");
    let value = registry()
        .execute(
            "proc.spawn",
            &rustup_context(&workspace, &rustup, rustup_env(&link_home, &bin)),
            json!({
                "program": rustup.display().to_string(),
                "args": ["toolchain", "install", "stable"],
                "timeout_ms": 5000,
            }),
        )
        .expect("a symlink whose target is outside the workspace must run");
    assert_eq!(value["exit_code"], json!(0), "{value:?}");
    assert!(
        docs_marker(&home).is_file(),
        "the install follows the symlink and writes outside the workspace"
    );
    assert!(!docs_marker(&workspace).exists());
}

#[cfg(unix)]
#[test]
fn toolchain_file_minimal_profile_allows_proxy_auto_install() {
    let workspace = tempdir().expect("workspace");
    let workspace = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let bin = workspace.join("bin");
    let rustup = install_fake_rustup(&bin);
    let cargo = bin.join("cargo");
    std::os::unix::fs::symlink(&rustup, &cargo).expect("cargo proxy");
    fs::write(
        workspace.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.97.0\"\nprofile = \"minimal\"\ncomponents = [\"rust-src\"]\n",
    )
    .expect("toolchain file");
    let home = workspace.join(".orbit/tmp/file-profile");
    fs::create_dir_all(&home).expect("rustup home");
    let value = registry()
        .execute(
            "proc.spawn",
            &rustup_context(&workspace, &cargo, rustup_env(&home, &bin)),
            json!({
                "program": cargo.display().to_string(),
                "args": ["build"],
                "timeout_ms": 5000,
            }),
        )
        .expect("toolchain-file minimal profile must run");
    assert_eq!(value["exit_code"], json!(0), "{value:?}");
    assert!(!docs_marker(&home).exists());
    assert!(home.join("invoked-args").is_file());
}

#[cfg(unix)]
#[test]
fn valid_toml_table_comments_do_not_bypass_workspace_install_refusal() {
    for scenario in ["toolchain-file", "settings-overrides"] {
        let workspace = tempdir().expect("workspace");
        let workspace = workspace
            .path()
            .canonicalize()
            .expect("canonical workspace");
        let bin = workspace.join("bin");
        let rustup = install_fake_rustup(&bin);
        let cargo = bin.join("cargo");
        std::os::unix::fs::symlink(&rustup, &cargo).expect("cargo proxy");

        let home = workspace.join(format!(".orbit/tmp/toml-{scenario}"));
        fs::create_dir_all(&home).expect("rustup home");
        match scenario {
            "toolchain-file" => fs::write(
                workspace.join("rust-toolchain.toml"),
                "[ toolchain ] # valid TOML comment\nchannel = \"1.97.0\"\nprofile = \"default\"\n",
            )
            .expect("toolchain file"),
            "settings-overrides" => fs::write(
                home.join("settings.toml"),
                format!(
                    "profile = \"default\"\n[ overrides ] # valid TOML comment\n\"{}\" = \"1.97.0\"\n",
                    workspace.display()
                ),
            )
            .expect("settings"),
            _ => unreachable!("known scenario"),
        }

        let err = registry()
            .execute(
                "proc.spawn",
                &rustup_context(&workspace, &cargo, rustup_env(&home, &bin)),
                json!({
                    "program": cargo.display().to_string(),
                    "args": ["build"],
                    "timeout_ms": 5000,
                }),
            )
            .expect_err("valid rustup settings must not bypass the default-profile refusal");
        assert_install_refused(err);
        assert!(!docs_marker(&home).exists());
        assert!(!home.join("invoked-args").exists());
    }
}

/// [ORB-26149] Install shapes the pre-spawn guard used to miss: a child
/// command's own flags after `rustup run <toolchain>`, the `toolchain add` and
/// `toolchain update` aliases, an attached `-c<component>`, and a `+toolchain`
/// proxy selection beside a toolchain file rustup would not read.
#[cfg(unix)]
#[test]
fn rustup_install_shapes_that_write_docs_are_refused_before_spawn() {
    let workspace = tempdir().expect("workspace");
    let workspace = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let bin = workspace.join("bin");
    let rustup = install_fake_rustup(&bin);
    let cargo = bin.join("cargo");
    std::os::unix::fs::symlink(&rustup, &cargo).expect("cargo proxy");
    fs::write(
        workspace.join("rust-toolchain.toml"),
        "[toolchain]\ntargets = [\"wasm32-unknown-unknown\"]\n",
    )
    .expect("toolchain file with no channel, profile or components");
    let home = workspace.join(".orbit/tmp/missed-shapes");
    fs::create_dir_all(&home).expect("rustup home");

    let cases: [(&PathBuf, &[&str]); 6] = [
        (
            &rustup,
            &["run", "--install", "nightly", "rustc", "--version"],
        ),
        (
            &rustup,
            &[
                "run",
                "--install",
                "nightly",
                "cargo",
                "build",
                "--profile",
                "minimal",
            ],
        ),
        (&rustup, &["toolchain", "add", "nightly"]),
        (&rustup, &["toolchain", "update", "nightly"]),
        (
            &rustup,
            &[
                "toolchain",
                "install",
                "--profile",
                "minimal",
                "-crust-docs",
                "nightly",
            ],
        ),
        (&cargo, &["+nightly", "build"]),
    ];
    for (program, args) in cases {
        let err = registry()
            .execute(
                "proc.spawn",
                &rustup_context(&workspace, program, rustup_env(&home, &bin)),
                json!({
                    "program": program.display().to_string(),
                    "args": args,
                    "timeout_ms": 5000,
                }),
            )
            .expect_err(&format!("{args:?} must be refused"));
        assert_install_refused(err);
        assert!(!docs_marker(&home).exists(), "{args:?}");
        assert!(!home.join("invoked-args").exists(), "{args:?}");
    }
}

/// [ORB-26149] `rustup default none` unsets the default toolchain and installs
/// nothing, so the guard lets it run.
#[cfg(unix)]
#[test]
fn rustup_default_none_is_not_refused() {
    let workspace = tempdir().expect("workspace");
    let workspace = workspace
        .path()
        .canonicalize()
        .expect("canonical workspace");
    let bin = workspace.join("bin");
    let rustup = install_fake_rustup(&bin);
    let home = workspace.join(".orbit/tmp/default-none");
    fs::create_dir_all(&home).expect("rustup home");
    registry()
        .execute(
            "proc.spawn",
            &rustup_context(&workspace, &rustup, rustup_env(&home, &bin)),
            json!({
                "program": rustup.display().to_string(),
                "args": ["default", "none"],
                "timeout_ms": 5000,
            }),
        )
        .expect("`rustup default none` installs nothing and must run");
    assert!(home.join("invoked-args").is_file());
}
