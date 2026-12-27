#![cfg(target_os = "linux")]

use orbit_common::OrbitError;
use orbit_exec::{
    LINUX_STABLE_WORKSPACE_MOUNT, LinuxBwrapCommand, LinuxBwrapMask, LinuxBwrapPlan,
    bwrap_program_for_audit, compile_linux_bwrap_argv_with_authority, probe_bwrap,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::linux_sandbox::profile;

/// Names the fixture root for the run that sits behind the added mounts.
const MOUNTED_ROOT: &str = "ORBIT_EXEC_MASK_MOUNTS_ROOT";

#[cfg(target_os = "linux")]
struct MaskFixture {
    _temp: tempfile::TempDir,
    workspace: PathBuf,
    sentinel: PathBuf,
}

/// A mount the fixture adds to the table the plan compiler reads. Paths are
/// relative to the fixture root.
enum HostMount {
    Bind(&'static str, &'static str),
    Tmpfs(&'static str),
}

#[cfg(target_os = "linux")]
fn mask_fixture() -> MaskFixture {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    let workspace = root.join("workspace");
    let sentinel = root.join("global/state/plugin-broker/masked");
    let targets = vec![
        root.join("global/state/plugins"),
        root.join("global/state/plugin-secrets"),
    ];
    for dir in [&workspace, &sentinel, &workspace.join("target")]
        .into_iter()
        .chain(&targets)
    {
        fs::create_dir_all(dir).expect("create dir");
    }
    fs::write(sentinel.join(".orbit-brokered"), b"masked").expect("sentinel file");
    MaskFixture {
        _temp: temp,
        workspace,
        sentinel,
    }
}

/// A tree inside the managed worktree is reachable again through the stable
/// `/tmp/orbit-workspace` alias, so one mount cannot hide it.
#[cfg(target_os = "linux")]
#[test]
fn mask_refuses_a_tree_the_plan_aliases_elsewhere() {
    if orbit_exec::defer_in_worker_sandbox(
        "linux_masks::mask_refuses_a_tree_the_plan_aliases_elsewhere",
    ) {
        return;
    }
    if super::audit_support::run_isolated(
        "linux_masks::mask_refuses_a_tree_the_plan_aliases_elsewhere",
    ) {
        return;
    }
    let fixture = mask_fixture();
    let inside = fixture.workspace.join("state/plugins");
    fs::create_dir_all(&inside).expect("tree in worktree");
    let resolved = profile(vec![format!("{}/**", fixture.workspace.display())]);
    let mask = LinuxBwrapMask {
        sentinel: fixture.sentinel.clone(),
        targets: vec![inside],
        files: Vec::new(),
    };

    let error = compile_linux_bwrap_argv_with_authority(
        &orbit_common::Env::capture(),
        &resolved,
        &LinuxBwrapCommand {
            program: "/bin/true",
            args: &[],
            cwd: Some(&fixture.workspace),
            managed_worktree: true,
        },
        Vec::new(),
        Some(&mask),
    )
    .expect_err("aliased tree must refuse the plan");

    let OrbitError::PolicyDenied(message) = error else {
        panic!("expected a policy refusal, got {error:?}");
    };
    assert!(
        message.contains(&format!("{LINUX_STABLE_WORKSPACE_MOUNT}/state/plugins")),
        "the refusal names the alias: {message}"
    );
}

/// The fixture root, in a process whose mount table holds `mounts`.
///
/// Real mounts need their own namespace, so the parent lays out the fixture and
/// runs `test` again behind Bubblewrap. It returns `None` there, and on a host
/// that cannot create the namespaces.
fn behind_host_mounts(
    test: &str,
    dirs: &[&str],
    files: &[&str],
    mounts: &[HostMount],
) -> Option<PathBuf> {
    if let Some(root) = std::env::var_os(MOUNTED_ROOT) {
        return Some(PathBuf::from(root));
    }
    let probe = probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(test, &probe.detail);
        return None;
    }
    // Outside `/tmp`, like the other live fixtures.
    let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    for dir in dirs.iter().chain(&["home", "workspace", "sentinel"]) {
        fs::create_dir_all(root.join(dir)).expect("create dir");
    }
    for file in files {
        fs::write(root.join(file), b"fixture").expect("create file");
    }

    let mut command = Command::new(bwrap_program_for_audit());
    // The mapped user owns the new root and its links, which the compiler
    // requires to be root-owned.
    command.args([
        "--die-with-parent",
        "--unshare-user",
        "--unshare-pid",
        "--uid",
        "0",
        "--gid",
        "0",
    ]);
    for entry in fs::read_dir("/").expect("read /") {
        let path = entry.expect("root entry").path();
        if path == Path::new("/proc") {
            command.arg("--proc").arg(&path);
        } else if path.is_symlink() {
            let link = fs::read_link(&path).expect("root link");
            command.arg("--symlink").arg(link).arg(&path);
        } else {
            command.arg("--dev-bind").arg(&path).arg(&path);
        }
    }
    for mount in mounts {
        match mount {
            HostMount::Bind(source, destination) => {
                command
                    .arg("--bind")
                    .arg(root.join(source))
                    .arg(root.join(destination));
            }
            HostMount::Tmpfs(destination) => {
                command.arg("--tmpfs").arg(root.join(destination));
            }
        }
    }
    command
        .arg("--")
        .arg(std::env::current_exe().expect("test binary"))
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env(MOUNTED_ROOT, &root)
        .stdin(Stdio::null());
    let output = orbit_common::process::run_bounded_capped(
        &mut command,
        Duration::from_secs(30),
        1024 * 1024,
    )
    .expect("run the fixture behind its mounts");
    orbit_common::test_env::assert_child_test_passed(
        test,
        output.status,
        output.stdout,
        output.stderr,
    );
    None
}

/// Compile a plan that masks `targets` and `files` under the fixture root.
fn compile_masked(
    root: &Path,
    targets: &[&str],
    files: &[&str],
) -> Result<LinuxBwrapPlan, OrbitError> {
    let workspace = root.join("workspace");
    let mask = LinuxBwrapMask {
        sentinel: root.join("sentinel"),
        targets: targets.iter().map(|path| root.join(path)).collect(),
        files: files.iter().map(|path| root.join(path)).collect(),
    };
    compile_linux_bwrap_argv_with_authority(
        &orbit_common::Env::capture(),
        &profile(vec![format!("{}/**", workspace.display())]),
        &LinuxBwrapCommand {
            program: "/bin/true",
            args: &[],
            cwd: Some(&workspace),
            managed_worktree: false,
        },
        Vec::new(),
        Some(&mask),
    )
}

#[track_caller]
fn assert_refused_naming(result: Result<LinuxBwrapPlan, OrbitError>, alias: &Path) {
    let error = result.expect_err("content reachable elsewhere must refuse the plan");
    let OrbitError::PolicyDenied(message) = error else {
        panic!("expected a policy refusal, got {error:?}");
    };
    assert!(
        message.contains(&format!("`{}`", alias.display())),
        "the refusal names the other path {}: {message}",
        alias.display()
    );
}

#[test]
fn mask_refuses_mounted_content_reachable_outside_the_masked_directory() {
    let Some(root) = behind_host_mounts(
        "linux_masks::mask_refuses_mounted_content_reachable_outside_the_masked_directory",
        &["masked/nested", "vault/nested"],
        &[],
        &[HostMount::Bind("vault/nested", "masked/nested")],
    ) else {
        return;
    };

    assert_refused_naming(
        compile_masked(&root, &["masked"], &[]),
        &root.join("vault/nested"),
    );
}

#[test]
fn mask_checks_a_listed_file_beneath_a_masked_directory() {
    let Some(root) = behind_host_mounts(
        "linux_masks::mask_checks_a_listed_file_beneath_a_masked_directory",
        &["masked", "vault"],
        &["masked/listed", "vault/listed"],
        &[HostMount::Bind("vault/listed", "masked/listed")],
    ) else {
        return;
    };

    assert_refused_naming(
        compile_masked(&root, &["masked"], &["masked/listed"]),
        &root.join("vault/listed"),
    );
}

#[test]
fn mask_refuses_a_path_also_mounted_elsewhere() {
    let Some(root) = behind_host_mounts(
        "linux_masks::mask_refuses_a_path_also_mounted_elsewhere",
        &["plain", "elsewhere", "dir", "dir-elsewhere"],
        &["plain/single", "elsewhere/single"],
        &[
            HostMount::Bind("plain/single", "elsewhere/single"),
            HostMount::Bind("dir", "dir-elsewhere"),
        ],
    ) else {
        return;
    };

    assert_refused_naming(
        compile_masked(&root, &[], &["plain/single"]),
        &root.join("elsewhere/single"),
    );
    assert_refused_naming(
        compile_masked(&root, &["dir"], &[]),
        &root.join("dir-elsewhere"),
    );
}

#[test]
fn mask_refuses_a_nested_file_mount_also_mounted_elsewhere() {
    // The source is covered afterwards, so the two file mounts are the only
    // paths to it.
    let Some(root) = behind_host_mounts(
        "linux_masks::mask_refuses_a_nested_file_mount_also_mounted_elsewhere",
        &["masked", "elsewhere", "vault"],
        &["masked/inner", "elsewhere/single", "vault/single"],
        &[
            HostMount::Bind("vault/single", "masked/inner"),
            HostMount::Bind("vault/single", "elsewhere/single"),
            HostMount::Tmpfs("vault"),
        ],
    ) else {
        return;
    };

    assert_refused_naming(
        compile_masked(&root, &["masked"], &[]),
        &root.join("elsewhere/single"),
    );
}

#[test]
fn credential_mask_refuses_a_file_also_mounted_elsewhere() {
    let Some(root) = behind_host_mounts(
        "linux_masks::credential_mask_refuses_a_file_also_mounted_elsewhere",
        &["home/.cargo", "elsewhere"],
        &["home/.cargo/credentials.toml", "elsewhere/copy"],
        &[HostMount::Bind(
            "home/.cargo/credentials.toml",
            "elsewhere/copy",
        )],
    ) else {
        return;
    };

    assert_refused_naming(
        compile_masked(&root, &[], &[]),
        &root.join("elsewhere/copy"),
    );
}

#[test]
fn mask_accepts_a_mount_with_no_other_path() {
    let Some(root) = behind_host_mounts(
        "linux_masks::mask_accepts_a_mount_with_no_other_path",
        &[
            "masked/scratch",
            "masked/source",
            "masked/again",
            "masked/covered",
            "vault",
        ],
        &["masked/file", "masked/file-again"],
        &[
            HostMount::Tmpfs("masked/scratch"),
            HostMount::Bind("masked/source", "masked/again"),
            HostMount::Bind("masked/file", "masked/file-again"),
            // Covered again at once, so the other path shows something else.
            HostMount::Bind("vault", "masked/covered"),
            HostMount::Tmpfs("masked/covered"),
        ],
    ) else {
        return;
    };

    let plan = compile_masked(&root, &["masked"], &["masked/file-again"])
        .expect("nothing is reachable elsewhere");

    let masked = root.join("masked").display().to_string();
    assert!(
        plan.args.contains(&masked),
        "the directory is still masked: {:?}",
        plan.args
    );
}

#[test]
fn credential_mask_refuses_mounted_content_reachable_elsewhere() {
    let Some(root) = behind_host_mounts(
        "linux_masks::credential_mask_refuses_mounted_content_reachable_elsewhere",
        &["home/.ssh/nested", "vault/nested"],
        &[],
        &[HostMount::Bind("vault/nested", "home/.ssh/nested")],
    ) else {
        return;
    };

    assert_refused_naming(compile_masked(&root, &[], &[]), &root.join("vault/nested"));
}
