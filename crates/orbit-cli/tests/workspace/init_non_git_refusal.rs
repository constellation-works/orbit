//! `orbit workspace init` must refuse non-git subdirectories beneath an
//! initialized Orbit workspace (whether or not the parent is a Git repository)
//! and standalone non-git directories without walking up to an ancestor
//! `.orbit/config.yaml` or suggesting `--force`.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use std::fs;
use std::path::Path;
use std::process::Output;
use std::time::SystemTime;
use tempfile::tempdir_in;

fn orbit(cwd: &Path, home: &Path, args: &[&str]) -> Output {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("ORBIT_SKIP_HOST_PREREQUISITES", "1")
        .env_remove("RUST_LOG")
        .env_remove("ORBIT_HOME")
        .args(args)
        .output()
        .expect("run orbit")
}

fn config_stamp(path: &Path) -> (Vec<u8>, SystemTime) {
    let bytes = fs::read(path).expect("read config.yaml");
    let modified = fs::metadata(path)
        .expect("stat config.yaml")
        .modified()
        .expect("mtime config.yaml");
    (bytes, modified)
}

fn assert_refused_without_force(cwd: &Path, home: &Path, ancestor_config: Option<&Path>) {
    let before = ancestor_config.map(config_stamp);
    for args in [
        &["workspace", "init"][..],
        &["workspace", "init", "--force"][..],
    ] {
        let output = orbit(cwd, home, args);
        assert!(
            !output.status.success(),
            "orbit {args:?} in {} must fail\nstdout: {}\nstderr: {}",
            cwd.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("--force"),
            "orbit {args:?} must not suggest --force:\n{stderr}"
        );
        assert!(
            stderr.contains("Git repository root") && stderr.contains("git init"),
            "orbit {args:?} must tell the user to run inside a Git repository root or initialize Git first:\n{stderr}"
        );
        if let Some(config_path) = ancestor_config {
            assert!(
                !stderr.contains("config.yaml"),
                "orbit {args:?} must not walk up to ancestor config.yaml:\n{stderr}"
            );
            assert_eq!(
                config_stamp(config_path),
                *before.as_ref().expect("baseline stamp"),
                "orbit {args:?} must leave ancestor config.yaml untouched"
            );
        }
        assert!(
            !cwd.join(".orbit").exists(),
            "refused orbit {args:?} must not create .orbit/ in {}",
            cwd.display()
        );
    }
}

#[test]
fn workspace_init_refuses_non_git_subdirectory_under_initialized_workspace() {
    let temp = tempdir_in(test_env::unenclosed_temp_dir()).expect("unenclosed tempdir");
    let home = temp.path().join("home");
    fs::create_dir_all(&home).expect("create home");

    // 1. Standalone non-git directory.
    let standalone = temp.path().join("standalone");
    fs::create_dir_all(&standalone).expect("create standalone");
    assert_refused_without_force(&standalone, &home, None);

    // 2. Non-git subdirectory beneath an initialized Git Orbit workspace.
    let git_parent = temp.path().join("git-parent");
    crate::git_repo::init(&git_parent);
    let init = orbit(
        &git_parent,
        &home,
        &["workspace", "init", "--name", "git-parent"],
    );
    assert!(
        init.status.success(),
        "parent workspace init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let git_parent_config = git_parent.join(".orbit/config.yaml");
    let git_subdir = git_parent.join("empty-subdir");
    fs::create_dir_all(&git_subdir).expect("create git_subdir");
    assert_refused_without_force(&git_subdir, &home, Some(&git_parent_config));

    // 3. Non-git subdirectory beneath an initialized non-git registered Orbit
    // workspace (matching the constellation layout).
    let plain_parent = temp.path().join("plain-parent");
    crate::git_repo::init(&plain_parent);
    let init = orbit(
        &plain_parent,
        &home,
        &["workspace", "init", "--name", "plain-parent"],
    );
    assert!(
        init.status.success(),
        "plain parent workspace init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    fs::remove_dir_all(plain_parent.join(".git")).expect("remove .git to model non-git workspace");
    let plain_parent_config = plain_parent.join(".orbit/config.yaml");
    let plain_subdir = plain_parent.join("empty-subdir");
    fs::create_dir_all(&plain_subdir).expect("create plain_subdir");
    assert_refused_without_force(&plain_subdir, &home, Some(&plain_parent_config));
}
