//! `orbit workspace init` must refuse non-git subdirectories beneath an
//! initialized Orbit workspace (whether or not the parent is a Git repository)
//! and standalone non-git directories without walking up to an ancestor
//! `.orbit/config.yaml` or suggesting `--force`. At the root of an
//! already-initialized non-git workspace itself, `--force` reconciliation and
//! post-`remove` re-registration by `--name` must succeed instead.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use std::fs;
use std::path::Path;
use std::process::Output;
use std::time::SystemTime;
use tempfile::tempdir_in;

fn orbit(cwd: &Path, home: &Path, args: &[&str]) -> Output {
    orbit_with_operator(cwd, home, args, false)
}

fn orbit_as_operator(cwd: &Path, home: &Path, args: &[&str]) -> Output {
    orbit_with_operator(cwd, home, args, true)
}

fn orbit_with_operator(cwd: &Path, home: &Path, args: &[&str], operator: bool) -> Output {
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
        .args(args);
    if operator {
        command.env("ORBIT_OPERATOR", "1");
    }
    command.output().expect("run orbit")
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

fn registry_workspace_names(home: &Path) -> Vec<String> {
    let registry: serde_json::Value = serde_json::from_slice(
        &fs::read(home.join(".orbit/workspaces.json")).expect("read workspace registry"),
    )
    .expect("parse workspace registry");
    registry["workspaces"]
        .as_array()
        .expect("workspace array")
        .iter()
        .filter_map(|workspace| workspace["name"].as_str().map(str::to_string))
        .collect()
}

fn registry_checkout_roots(home: &Path) -> Vec<String> {
    let registry: serde_json::Value = serde_json::from_slice(
        &fs::read(home.join(".orbit/workspaces.json")).expect("read workspace registry"),
    )
    .expect("parse workspace registry");
    registry["checkouts"]
        .as_array()
        .expect("checkout array")
        .iter()
        .filter_map(|checkout| checkout["repo_root"].as_str().map(str::to_string))
        .collect()
}

fn assert_registered(home: &Path, name: &str, checkout: &Path) {
    let canonical = fs::canonicalize(checkout).expect("canonical checkout");
    assert!(
        registry_workspace_names(home).iter().any(|n| n == name),
        "global registry must name workspace '{name}'"
    );
    assert!(
        registry_checkout_roots(home)
            .iter()
            .any(|root| root == &canonical.to_string_lossy()),
        "global registry must register checkout '{}'",
        canonical.display()
    );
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

    // 4. Standalone non-git directory holding only an empty, uninitialized
    // `.orbit/` stays refused: an empty directory is not an initialized
    // workspace, so the root exemption must not apply.
    let empty_orbit_standalone = temp.path().join("empty-orbit-standalone");
    let empty_orbit_dir = empty_orbit_standalone.join(".orbit");
    fs::create_dir_all(&empty_orbit_dir).expect("create empty .orbit");
    for args in [
        &["workspace", "init"][..],
        &["workspace", "init", "--force"][..],
    ] {
        let output = orbit(&empty_orbit_standalone, &home, args);
        assert!(
            !output.status.success(),
            "orbit {args:?} in {} must fail\nstdout: {}\nstderr: {}",
            empty_orbit_standalone.display(),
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
        assert!(
            !empty_orbit_dir.join("config.yaml").exists(),
            "refused orbit {args:?} must not initialize the empty .orbit/"
        );
    }

    // 5. At the root of the initialized non-git workspace itself, `--force`
    // reconciles its global registration without `--root`/`ORBIT_ROOT`.
    let reconcile = orbit(&plain_parent, &home, &["workspace", "init", "--force"]);
    assert!(
        reconcile.status.success(),
        "orbit workspace init --force at the non-git workspace root failed: {}",
        String::from_utf8_lossy(&reconcile.stderr)
    );
    assert_registered(&home, "plain-parent", &plain_parent);

    // 6. After `orbit workspace remove`, re-registration by `--name` at the
    // same non-git root succeeds and restores the global registration.
    let removed = orbit_as_operator(&git_parent, &home, &["workspace", "remove", "plain-parent"]);
    assert!(
        removed.status.success(),
        "orbit workspace remove plain-parent failed: {}\n{}",
        String::from_utf8_lossy(&removed.stdout),
        String::from_utf8_lossy(&removed.stderr)
    );
    assert!(
        !registry_workspace_names(&home)
            .iter()
            .any(|name| name == "plain-parent"),
        "remove must drop 'plain-parent' from the global registry"
    );
    let reregister = orbit(
        &plain_parent,
        &home,
        &["workspace", "init", "--name", "plain-parent"],
    );
    assert!(
        reregister.status.success(),
        "orbit workspace init --name plain-parent at the non-git workspace root failed: {}",
        String::from_utf8_lossy(&reregister.stderr)
    );
    assert_registered(&home, "plain-parent", &plain_parent);
}
