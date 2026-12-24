//! Git safety shared by fixtures that publish to disposable bare repositories.

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_engine::{ExecutionSettings, git};
use orbit_exec::git::Outcome;
use std::fs;
use std::path::Path;
use std::process::Command;

// Seed preparation must wait for automatic maintenance, including receive-pack
// in the bare remote. Git 2.55 transfers temporary locks to detached children;
// waiting only for the original Git command does not make its files immutable.
// Keep maintenance, locking and durability enabled, but finish them foreground.
pub(super) const ISOLATED_GIT_CONFIG: &str = concat!(
    "[protocol]\n\tallow = never\n[protocol \"file\"]\n\tallow = always\n",
    "[maintenance]\n\tautoDetach = false\n[gc]\n\tautoDetach = false\n",
);

/// Whether the filesystem takes names that are not UTF-8. APFS refuses them
/// (EILSEQ), and Git keeps a branch as a file of its name.
#[cfg(unix)]
pub(crate) const RAW_NAMES: bool = !cfg!(target_os = "macos");

/// Only fixtures exercising local owner delivery opt into this adapter.
pub(crate) struct LocalIntegration;

impl git::Integrator for LocalIntegration {
    fn integrate(
        &self,
        request: git::IntegrationRequest<'_>,
    ) -> Result<Outcome<String>, OrbitError> {
        let settings = ExecutionSettings::resolve(&EnvSnapshot::capture());
        request.execute(settings.delivery_environment())
    }
}

/// `stem` ending in a byte that is not UTF-8, or in `x` without [`RAW_NAMES`],
/// so a case that also checks other behavior still runs on macOS.
#[cfg(unix)]
pub(crate) fn raw_name(stem: &str) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;

    let mut name = stem.as_bytes().to_vec();
    name.push(if RAW_NAMES { 0xff } else { b'x' });
    std::ffi::OsString::from_vec(name)
}

/// Copy a pristine family fixture, keeping independent files and Git objects.
/// Only repository configuration embeds the template's disposable root.
pub(super) fn copy_template(source: &Path, destination: &Path) {
    fn copy(source: &Path, destination: &Path, old_root: &str, new_root: &str) {
        fs::create_dir_all(destination).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let target = destination.join(entry.file_name());
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                copy(&entry.path(), &target, old_root, new_root);
            } else {
                assert!(
                    kind.is_file(),
                    "pristine fixture must contain regular files"
                );
                fs::copy(entry.path(), &target).unwrap_or_else(|error| {
                    panic!(
                        "pristine fixture copy {} -> {} failed: {error}; source metadata: {:?}; source parent: {:?}; destination parent: {:?}",
                        entry.path().display(),
                        target.display(),
                        fs::symlink_metadata(entry.path()),
                        fs::symlink_metadata(source),
                        fs::symlink_metadata(destination),
                    )
                });
                if entry.file_name() == "config" {
                    let config = fs::read_to_string(&target).unwrap();
                    fs::write(&target, config.replace(old_root, new_root)).unwrap();
                }
            }
        }
    }
    copy(
        source,
        destination,
        source.to_str().unwrap(),
        destination.to_str().unwrap(),
    );
}

pub(super) fn configure_child(command: &mut Command, home: &Path, sandbox: &Path) {
    // Engine VCS children drop GIT_DIR and GIT_CONFIG* (keeping an exact
    // GIT_CONFIG_NOSYSTEM=1), keep other GIT_* variables and retain HOME. Both
    // layers must enforce the policy, including calls through the real
    // provider.
    fs::write(home.join(".gitconfig"), ISOLATED_GIT_CONFIG).unwrap();
    command
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_CEILING_DIRECTORIES", sandbox);
}

/// The disposable `HOME` of an isolated fixture child; removed when dropped.
///
/// Linux Bubblewrap masks `$HOME/.orbit/run` and refuses the plan when another
/// mount of the same filesystem also reaches it. A full-sweep harness nests
/// `TMPDIR` inside a managed checkout whose mount has an outer alias, so a home
/// under that `TMPDIR` is reachable at a second path and the real mask check
/// rejects it. Put the Linux home on `/dev/shm`, outside the checkout, when it
/// is writable; the mask enforcement itself stays untouched. Any other host
/// keeps the home inside the fixture's own disposable root.
pub(super) fn isolated_home(sandbox: &Path) -> tempfile::TempDir {
    #[cfg(target_os = "linux")]
    if let Ok(home) = tempfile::Builder::new()
        .prefix("ohome")
        .tempdir_in("/dev/shm")
    {
        return home;
    }
    tempfile::Builder::new()
        .prefix("home")
        .tempdir_in(sandbox)
        .expect("isolated fixture home")
}

/// Isolate fixture environment and process-global caches under parallel libtest.
pub(super) fn isolated(module: &str, test: &str, body: impl FnOnce()) {
    isolated_with_timezone(module, test, None, body);
}

/// Run a fixture with an optional timezone set only on its disposable child.
pub(super) fn isolated_with_timezone(
    module: &str,
    test: &str,
    timezone: Option<&str>,
    body: impl FnOnce(),
) {
    const CHILD_ENV: &str = "ORBIT_GIT_FIXTURE_CHILD";
    let qualified = format!("{}::{test}", module.split_once("::").unwrap().1);
    if std::env::var_os(CHILD_ENV).is_some() {
        body();
        return;
    }
    let sandbox = tempfile::tempdir_in(orbit_common::test_env::canonical_temp_dir()).unwrap();
    let home_guard = isolated_home(sandbox.path());
    let home = home_guard.path().to_path_buf();
    let tmp = sandbox.path().join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        if name.starts_with("ORBIT_") || name.starts_with("GIT_") || name.starts_with("GH_") {
            command.env_remove(name.as_ref());
        }
    }
    configure_child(&mut command, &home, sandbox.path());
    command
        .args([&qualified, "--exact", "--nocapture", "--test-threads=1"])
        .current_dir(sandbox.path())
        .env(CHILD_ENV, &qualified)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("TMPDIR", &tmp)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    if let Some(timezone) = timezone {
        command.env("TZ", timezone);
    }
    let output = orbit_common::test_env::run_child_test(&mut command, &qualified, sandbox.path());
    orbit_common::test_env::assert_child_test_passed(
        &qualified,
        output.status,
        output.stdout,
        output.stderr,
    );
}

/// Retain each row's name in captured failure output; execute every assertion.
#[allow(clippy::print_stderr)]
pub(super) fn run_scenarios(rows: &[(&str, fn())]) {
    for (name, scenario) in rows {
        eprintln!("scenario: {name}");
        scenario();
        orbit_common::test_env::record_scenario_pass(name);
    }
}

pub(super) fn assert_local_push_remote(repo: &Path) {
    // get-url expands insteadOf/pushInsteadOf and --all includes every
    // pushurl, so checking only remote.origin.url cannot admit a second URL.
    let urls = run(repo, &["remote", "get-url", "--push", "--all", "origin"]);
    assert!(!urls.is_empty(), "fixture origin has no push URL");
    for url in urls.lines() {
        assert!(
            Path::new(url).is_absolute() && !url.starts_with("//") && !url.starts_with("\\\\"),
            "refusing fixture push to non-local origin: {url}"
        );
    }
}

pub(super) fn run(repo: &Path, args: &[&str]) -> String {
    if args.first() == Some(&"push") {
        assert_local_push_remote(repo);
    }
    let output = crate::git_test_support::command()
        .args(args)
        .env("GIT_ALLOW_PROTOCOL", "file")
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {} failed in {} ({}):\n{}",
        args.join(" "),
        repo.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

pub(super) fn init(repo: &Path) {
    // Name the destination explicitly and verify ownership before any writes
    // or pushes. An absent .git must never discover the surrounding checkout.
    run(repo, &["init", "--template=", "."]);
    assert_eq!(
        Path::new(&run(repo, &["rev-parse", "--show-toplevel"]))
            .canonicalize()
            .unwrap(),
        repo.canonicalize().unwrap(),
        "fixture Git setup escaped its disposable repository"
    );
}
