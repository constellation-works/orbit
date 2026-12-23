//! `orbit doctor` reads the checkout it runs in even when the environment
//! names another repository, as Git's does for hooks and `rebase --exec`.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::fs;
use std::path::Path;

use crate::git_repo;

fn orbit(home: &Path, work: &Path) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(work)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("ORBIT_FORMAT")
        .env("RUST_LOG", "off");
    command.timeout(std::time::Duration::from_secs(60));
    command
}

#[test]
fn doctor_counts_tracked_orbit_files_in_its_checkout_despite_git_dir() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    let other = temp.path().join("other");
    fs::create_dir_all(&home).expect("create home");
    git_repo::init(&work);
    git_repo::init(&other);
    orbit(&home, &work)
        .args(["workspace", "init", "--name", "doctor-tracked"])
        .assert()
        .success();
    // Doctor only observes, so another command creates the host stores first.
    orbit(&home, &work)
        .args(["task", "list"])
        .assert()
        .success();
    fs::write(work.join(".orbit/tracked"), "tracked\n").expect("write tracked file");
    git_repo::run(&work, &["add", "--force", ".orbit/tracked"]);

    let output = orbit(&home, &work)
        .env("GIT_DIR", other.join(".git"))
        .args(["doctor", "--json"])
        .output()
        .expect("run orbit doctor");

    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "doctor JSON: {error}\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let row = report
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["check"] == "tracked-orbit-files")
        })
        .unwrap_or_else(|| panic!("no tracked-orbit-files row: {report}"));
    assert!(
        row["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("1 tracked file(s) under .orbit/")),
        "{row}"
    );
}
