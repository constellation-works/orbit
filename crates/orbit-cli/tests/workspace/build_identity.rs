//! `orbit --version` and `orbit doctor` name the commit the binary was built
//! from, and the host descriptor reports the same one.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::fs;
use tempfile::tempdir;

fn orbit(home: &std::path::Path, work: &std::path::Path) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(work)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("ORBIT_FORMAT")
        .env("RUST_LOG", "off")
        .timeout(std::time::Duration::from_secs(30));
    command
}

/// The label the binary prints for its own build, derived from the same
/// registered identity `orbit run show` reads.
fn commit_line() -> String {
    // The test binary never registers a build, so read the embedded values the
    // shipped binary would: the build script gives every target in the package
    // the same ones.
    let commit = env!("ORBIT_BUILD_SOURCE_COMMIT");
    let dirty = env!("ORBIT_BUILD_DIRTY") != "false";
    orbit_types::workflow::OrbitBuild {
        version: env!("CARGO_PKG_VERSION").into(),
        source_commit: (!commit.is_empty()).then(|| commit.to_string()),
        dirty,
    }
    .source_label()
}

#[test]
fn version_names_the_build_commit_after_the_unchanged_first_line() {
    let temp = tempdir().expect("tempdir");
    let output = orbit(temp.path(), temp.path())
        .arg("--version")
        .output()
        .expect("run orbit --version");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = stdout.lines();
    // `orbit update` reads the last word of this line back from a candidate.
    assert_eq!(
        lines.next(),
        Some(format!("orbit {}", env!("CARGO_PKG_VERSION")).as_str())
    );
    assert_eq!(lines.next(), Some(commit_line().as_str()), "{stdout}");
    assert_eq!(lines.next(), None, "{stdout}");
}

#[test]
fn doctor_build_row_names_the_build_commit() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("create home");
    crate::git_repo::init(&work);
    orbit(&home, &work)
        .args(["workspace", "init", "--name", "build-identity"])
        .assert()
        .success();
    // The first store-opening command creates the stores doctor's report needs.
    orbit(&home, &work)
        .args(["task", "list"])
        .assert()
        .success();

    let output = orbit(&home, &work)
        .args(["doctor", "--check", "build", "--json"])
        .output()
        .expect("run doctor");
    let row: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "doctor JSON parse error: {err}; status {:?}; stderr:\n{}\nstdout:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(row["check"], "build", "{row}");
    assert_eq!(row["status"], "info", "{row}");
    let message = row["message"].as_str().expect("message");
    let commit = env!("ORBIT_BUILD_SOURCE_COMMIT");
    if commit.is_empty() {
        assert!(message.contains("does not know its commit"), "{message}");
    } else {
        assert!(message.contains(commit), "{message}");
        assert_eq!(
            message.contains("uncommitted changes"),
            env!("ORBIT_BUILD_DIRTY") != "false",
            "{message}"
        );
    }
}
