//! Bounded child execution and per-row isolation for PR landing.

use orbit_common::process::run_bounded_capped;
use orbit_common::test_env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::checkout::path_str;
use crate::git_fixture;

const CHILD_ENV: &str = "ORBIT_PR_LANDING_CHILD";

/// The parent-owned directory holding the substitute `gh` and its pointer to the forge state of the
/// case being run.
const SANDBOX_ENV: &str = "ORBIT_PR_LANDING_SANDBOX";

const CHILD_DEADLINE: Duration = orbit_common::test_env::CHILD_TEST_DEADLINE;

/// The substitute forge handles provider calls over one pull request (#42).
const FAKE_GH: &str = include_str!("gh.sh");

type Scenario = fn(&Path);

/// Run `body` in a copy of this test binary whose `PATH` starts with the substitute `gh`, and fail
/// if it fails or outlives [`CHILD_DEADLINE`].
pub(super) fn isolated(module: &str, test: &str, body: impl FnOnce(&Path)) {
    if std::env::var_os(CHILD_ENV).is_some() {
        let sandbox = PathBuf::from(std::env::var_os(SANDBOX_ENV).unwrap());
        if std::env::var(CHILD_ENV).as_deref() == Ok(test) {
            orbit_engine::test_support::with_vcs_retry_wait(|_| {}, || body(&sandbox));
        } else {
            in_fresh_row(&sandbox, body);
        }
        return;
    }
    let sandbox = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let home = sandbox.path().join("home");
    let tmp = sandbox.path().join("tmp");
    let bin = sandbox.path().join("bin");
    for dir in [&home, &tmp, &bin] {
        fs::create_dir_all(dir).unwrap();
    }
    let path = install_forge(sandbox.path(), bin);
    // libtest names a test by its module path below the crate root.
    let qualified = format!("{}::{test}", module.split_once("::").unwrap().1);
    let mut command = Command::new(std::env::current_exe().unwrap());
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        if name.starts_with("ORBIT_") || name.starts_with("GIT_") || name.starts_with("GH_") {
            command.env_remove(name.as_ref());
        }
    }
    git_fixture::configure_child(&mut command, &home, sandbox.path());
    command
        .args([&qualified, "--exact", "--nocapture", "--test-threads=1"])
        .current_dir(sandbox.path())
        .env_remove("GITHUB_TOKEN")
        .env_remove("GITHUB_ENTERPRISE_TOKEN")
        .env(CHILD_ENV, test)
        .env(SANDBOX_ENV, sandbox.path())
        .env("PATH", path)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("TMPDIR", &tmp)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    let output = run_bounded_capped(&mut command, CHILD_DEADLINE, 256 * 1024)
        .unwrap_or_else(|error| panic!("{test} did not finish in its isolated child: {error}"));
    test_env::assert_child_test_passed(&qualified, output.status, &output.stdout, &output.stderr);
}

/// The bounded child runs exactly one libtest thread. Change its environment only between completed
/// rows, and restore it and cwd on return or unwind.
pub(super) fn in_fresh_row(parent: &Path, body: impl FnOnce(&Path)) {
    struct RestoreCwd(PathBuf);
    impl Drop for RestoreCwd {
        fn drop(&mut self) {
            std::env::set_current_dir(&self.0).unwrap();
        }
    }
    let row = tempfile::tempdir_in(parent).unwrap();
    let home = row.path().join("home");
    let bin = row.path().join("bin");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&bin).unwrap();
    fs::write(home.join(".gitconfig"), git_fixture::ISOLATED_GIT_CONFIG).unwrap();
    let path = install_forge(row.path(), bin);
    let xdg = home.join(".config");
    let _env = test_env::scoped([
        (SANDBOX_ENV, Some(path_str(row.path()))),
        ("HOME", Some(path_str(&home))),
        ("XDG_CONFIG_HOME", Some(path_str(&xdg))),
        ("PATH", Some(path.to_str().unwrap())),
        // The capture-stop row deliberately lowers this process-global ceiling. Restore it before a
        // truncated-but-bounded output row runs.
        ("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES", None),
    ]);
    let _cwd = RestoreCwd(std::env::current_dir().unwrap());
    std::env::set_current_dir(row.path()).unwrap();
    // TMPDIR stays at the parent-owned child root: a cached immutable Git seed must outlive the
    // row. Each scenario still owns separate TempDirs.
    orbit_engine::test_support::with_vcs_retry_wait(|_| {}, || body(row.path()));
}

/// Run each scenario in its own fresh row under `parent` (the isolated child's sandbox), recording
/// each pass by name as `run_scenarios` does.
pub(super) fn run_rows(parent: &Path, rows: &[(&str, Scenario)]) {
    for (name, scenario) in rows {
        run_named_row(parent, name, scenario);
    }
}

#[allow(
    clippy::print_stderr,
    reason = "the isolated row log reads the scenario name from stderr before the row body runs"
)]
pub(super) fn run_named_row(parent: &Path, name: &str, scenario: impl FnOnce(&Path)) {
    eprintln!("scenario: {name}");
    in_fresh_row(parent, scenario);
    test_env::record_scenario_pass(name);
}

fn install_forge(sandbox: &Path, bin: PathBuf) -> std::ffi::OsString {
    let gh = bin.join("gh");
    fs::write(&gh, FAKE_GH.replace("__SANDBOX__", path_str(sandbox))).unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = vec![bin];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(path).unwrap()
}
