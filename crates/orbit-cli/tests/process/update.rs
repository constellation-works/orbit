#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! Binary-level coverage for `orbit update`.
//!
//! Routing, `--check`, and admission are exercised below. Integrity — checksums,
//! signatures, archive shape, staged version checks, downgrade, the install
//! lock, and a stale writer — is exercised through the same binary in the
//! `integrity` module, and operator-built candidates in `local_candidate`.
//! `flow`, `bundled_bwrap` and `local_candidate_inputs` call `orbit_cmd::update`'s
//! exported entry points directly, against the shell-script installation and
//! signed mirror in `release_fixture`.

#[cfg(unix)]
mod bundled_bwrap;
#[cfg(unix)]
mod flow;
#[cfg(unix)]
mod integrity;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod local_candidate;
mod local_candidate_inputs;
#[cfg(unix)]
mod release_fixture;

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::tempdir;

// Integration-test crate roots resolve modules beside `tests/`, not in a
// directory named after the test file, so the path is explicit.

fn orbit(cwd: &Path, home: &Path, mirror: &Path) -> assert_cmd::Command {
    fixture_env(cargo_bin_cmd!("orbit"), cwd, home, mirror)
}

/// Run `executable`, a copy of the tested binary, as [`orbit`] runs the
/// original.
fn orbit_at(executable: &Path, cwd: &Path, home: &Path, mirror: &Path) -> assert_cmd::Command {
    fixture_env(assert_cmd::Command::new(executable), cwd, home, mirror)
}

fn fixture_env(
    mut command: assert_cmd::Command,
    cwd: &Path,
    home: &Path,
    mirror: &Path,
) -> assert_cmd::Command {
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("ORBIT_UPDATE_RELEASE_DIR", mirror)
        .env_remove("ORBIT_HOME")
        .env_remove("ORBIT_ROOT")
        .env_remove("ORBIT_INSTALL_DIR")
        .env_remove("ORBIT_INSTALL_REPO")
        .env_remove("ORBIT_REGISTRY_ROOT")
        .env_remove("ORBIT_WORKSPACE");
    command
}

fn mirror_publishing(version: &str) -> tempfile::TempDir {
    let mirror = tempdir().expect("mirror tempdir");
    std::fs::write(mirror.path().join("latest-version.txt"), version).expect("write latest");
    mirror
}

fn initialize_root(repo: &Path, home: &Path, mirror: &Path, root: &Path, suffix: &str) {
    let root = root.to_string_lossy();
    let machine_name = format!("update-{suffix}");
    orbit(repo, home, mirror)
        .args([
            "--root",
            root.as_ref(),
            "init",
            "--non-interactive",
            "--machine-name",
            &machine_name,
            "--task-prefix",
            "UP",
        ])
        .assert()
        .success();
    let workspace_name = format!("update-{suffix}");
    orbit(repo, home, mirror)
        .args([
            "--root",
            root.as_ref(),
            "workspace",
            "init",
            "--name",
            &workspace_name,
        ])
        .assert()
        .success();
    // The first open records the explicit root as its own authority, which
    // admits its later layout migrations.
    orbit(repo, home, mirror)
        .args(["--root", root.as_ref(), "task", "list"])
        .assert()
        .success();
}

/// Run a freshly copied test binary, absorbing the parallel-fork `ETXTBSY`
/// race described in [`orbit_common::test_process`].
fn output_of(command: &mut assert_cmd::Command) -> std::io::Result<std::process::Output> {
    #[cfg(target_os = "linux")]
    {
        orbit_common::test_process::retry_executable_busy(|| command.output())
    }
    #[cfg(not(target_os = "linux"))]
    {
        command.output()
    }
}

fn installed_orbit(
    executable: &Path,
    cwd: &Path,
    home: &Path,
    mirror: &Path,
) -> assert_cmd::Command {
    let mut command = assert_cmd::Command::new(executable);
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("ORBIT_UPDATE_RELEASE_DIR", mirror)
        .env(
            "ORBIT_INSTALL_DIR",
            executable.parent().expect("managed install directory"),
        )
        .env_remove("ORBIT_HOME")
        .env_remove("ORBIT_INSTALL_REPO");
    command
}

fn install_test_binary(directory: &Path) -> PathBuf {
    fs::create_dir_all(directory).expect("create managed install directory");
    let executable = directory.join("orbit");
    fs::copy(env!("CARGO_BIN_EXE_orbit"), &executable).expect("copy tested Orbit binary");
    executable
}

/// A copy of the tested binary at a `cargo build` output path under
/// `checkout`. The suite's own binary lives wherever `CARGO_TARGET_DIR`
/// points, and a directory with no `target` component (a baseline replay's
/// `.orbit/tmp/base-target`, say) is rightly not a local build, so fixtures
/// about checkout builds run this copy instead.
fn checkout_build(checkout: &Path) -> PathBuf {
    install_test_binary(&checkout.join("target").join("debug"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn update_preserves_explicit_and_environment_roots_from_another_checkout(executable: &Path) {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let checkout_b = temp.path().join("checkout-b");
    let root_a = temp.path().join("root-a");
    let root_b = temp.path().join("root-b");
    fs::create_dir_all(&home).expect("create home");
    crate::git_repo::SeededRepo::new(&checkout_b)
        .host_default_branch()
        .readme("# update root test\n")
        .build();
    let mirror = mirror_publishing(env!("CARGO_PKG_VERSION"));
    initialize_root(&checkout_b, &home, mirror.path(), &root_a, "a");
    initialize_root(&checkout_b, &home, mirror.path(), &root_b, "b");

    let marker_a = root_a.join("state/layout.version");
    let marker_b = root_b.join("state/layout.version");
    fs::write(&marker_a, "1\n").expect("make root A migration pending");
    fs::write(&marker_b, "99\n").expect("make root B incompatible");
    let managed_a = root_a.join("auto_tasks/code-review.yaml");
    let managed_b = root_b.join("auto_tasks/code-review.yaml");
    fs::remove_file(&managed_a).expect("remove root A managed asset");
    fs::remove_file(&managed_b).expect("remove root B managed asset");

    let root_a_arg = root_a.to_string_lossy();
    let output = output_of(
        installed_orbit(executable, &checkout_b, &home, mirror.path())
            .env("ORBIT_ROOT", &root_b)
            .args(["update", "--root", root_a_arg.as_ref(), "--json"]),
    )
    .expect("run update with explicit root A");
    assert!(
        output.status.success(),
        "explicit-root update failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("parse update report");
    assert_eq!(report["workspace_root"], root_a.to_string_lossy().as_ref());
    assert_eq!(report["steps"][0]["command"], "migrate --confirm");
    assert_eq!(report["steps"][0]["status"], "succeeded");
    assert_eq!(report["steps"][1]["command"], "workspace sync");
    assert_eq!(report["steps"][1]["status"], "succeeded");
    assert_ne!(
        fs::read_to_string(&marker_a).expect("read migrated root A marker"),
        "1\n"
    );
    assert_eq!(
        fs::read_to_string(&marker_b).expect("read untouched root B marker"),
        "99\n"
    );
    assert!(managed_a.exists(), "sync did not restore root A asset");
    assert!(!managed_b.exists(), "sync unexpectedly touched root B");

    let compatibility = output_of(
        installed_orbit(executable, &checkout_b, &home, mirror.path())
            .env("ORBIT_ROOT", &root_b)
            .args([
                "migrate",
                "--dry-run",
                "--root",
                root_a_arg.as_ref(),
                "--json",
            ]),
    )
    .expect("run downgrade compatibility inspection against root A");
    assert!(
        compatibility.status.success(),
        "root A compatibility inspection failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&compatibility.stdout),
        String::from_utf8_lossy(&compatibility.stderr)
    );
    let compatibility: Value =
        serde_json::from_slice(&compatibility.stdout).expect("parse compatibility report");
    assert_eq!(
        compatibility["orbit_dir"],
        root_a.to_string_lossy().as_ref()
    );
    assert_eq!(
        fs::read_to_string(&marker_b).expect("reread untouched root B marker"),
        "99\n"
    );

    fs::remove_file(&managed_a).expect("remove root A asset for environment-only retry");
    let retry = output_of(
        installed_orbit(executable, &checkout_b, &home, mirror.path())
            .env("ORBIT_ROOT", &root_a)
            .args(["update", "--json"]),
    )
    .expect("run update with environment root A");
    assert!(
        retry.status.success(),
        "environment-root update failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&retry.stdout),
        String::from_utf8_lossy(&retry.stderr)
    );
    assert!(managed_a.exists(), "environment-only root did not reach A");
    assert!(!managed_b.exists(), "environment-only update touched B");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn update_without_a_root_override_retains_default_workspace_routing(executable: &Path) {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(&home).expect("create home");
    crate::git_repo::SeededRepo::new(&repo)
        .host_default_branch()
        .readme("# update root test\n")
        .build();
    let mirror = mirror_publishing(env!("CARGO_PKG_VERSION"));
    orbit(&repo, &home, mirror.path())
        .args([
            "init",
            "--non-interactive",
            "--machine-name",
            "update-default",
            "--task-prefix",
            "UD",
        ])
        .assert()
        .success();
    orbit(&repo, &home, mirror.path())
        .args(["workspace", "init", "--name", "update-default"])
        .assert()
        .success();

    let workspace_root = repo.join(".orbit");
    let managed = workspace_root.join("auto_tasks/code-review.yaml");
    fs::remove_file(&managed).expect("remove default-root managed asset");
    let output = output_of(
        installed_orbit(executable, &repo, &home, mirror.path()).args(["update", "--json"]),
    )
    .expect("run default-root update");
    assert!(
        output.status.success(),
        "default-root update failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("parse update report");
    assert_eq!(
        report["workspace_root"],
        workspace_root
            .canonicalize()
            .expect("canonical workspace root")
            .to_string_lossy()
            .as_ref()
    );
    assert!(
        managed.exists(),
        "default routing did not sync the workspace"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn update_and_preflight_admit_against_the_same_overridden_root(executable: &Path) {
    use orbit_common::fs::generation::{GenerationGuard, executable_generation};

    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let scratch = temp.path().join("scratch");
    fs::create_dir_all(&home).expect("create home");
    crate::git_repo::SeededRepo::new(&repo)
        .host_default_branch()
        .readme("# update root test\n")
        .build();
    // Keep cwd lookup local without adding an initialized workspace authority
    // to the host-global preflight below.
    fs::create_dir_all(repo.join(".orbit")).expect("uninitialized lookup boundary");
    let mirror = mirror_publishing("99.0.0");
    initialize_root(&repo, &home, mirror.path(), &scratch, "scratch");

    let digest = executable_generation(executable).expect("installed digest");
    let _client = GenerationGuard::acquire(&orbit_common::Env::capture(), &scratch, &digest)
        .expect("live pin on override");
    let before = fs::read(executable).expect("installed bytes");
    let scratch_arg = scratch.to_string_lossy();

    let preflight = output_of(
        installed_orbit(executable, &repo, &home, mirror.path()).args([
            "update",
            "--preflight",
            "--json",
            "--root",
            scratch_arg.as_ref(),
        ]),
    )
    .expect("preflight against overridden root");
    assert_admission_refused(&preflight, "preflight --root");

    // Request the installed version: the update downloads nothing and goes
    // straight to the admission it takes before converging.
    let update = output_of(
        installed_orbit(executable, &repo, &home, mirror.path()).args([
            "update",
            "--version",
            env!("CARGO_PKG_VERSION"),
            "--json",
            "--root",
            scratch_arg.as_ref(),
        ]),
    )
    .expect("update against overridden root");
    assert_admission_refused(&update, "update --root");
    assert_eq!(
        fs::read(executable).expect("installed bytes"),
        before,
        "overridden-root update replaced the binary under a live pin"
    );

    let env_preflight = output_of(
        installed_orbit(executable, &repo, &home, mirror.path())
            .env("ORBIT_ROOT", &scratch)
            .args(["update", "--preflight", "--json"]),
    )
    .expect("preflight against ORBIT_ROOT");
    assert_admission_refused(&env_preflight, "preflight ORBIT_ROOT");

    let env_update = output_of(
        installed_orbit(executable, &repo, &home, mirror.path())
            .env("ORBIT_ROOT", &scratch)
            .args(["update", "--version", env!("CARGO_PKG_VERSION"), "--json"]),
    )
    .expect("update against ORBIT_ROOT");
    assert_admission_refused(&env_update, "update ORBIT_ROOT");
    assert_eq!(
        fs::read(executable).expect("installed bytes"),
        before,
        "ORBIT_ROOT update replaced the binary under a live pin"
    );

    let host_preflight = output_of(
        installed_orbit(executable, &repo, &home, mirror.path()).args([
            "update",
            "--preflight",
            "--json",
        ]),
    )
    .expect("host-global preflight");
    assert!(
        host_preflight.status.success(),
        "host-global preflight should ignore a pin on --root\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&host_preflight.stdout),
        String::from_utf8_lossy(&host_preflight.stderr)
    );
    let report: Value =
        serde_json::from_slice(&host_preflight.stdout).expect("host-global preflight JSON");
    assert_eq!(report["admitted"], true);
    assert_eq!(
        report["global_root"],
        home.join(".orbit").to_string_lossy().as_ref()
    );
    assert_eq!(
        report["admission_roots"],
        serde_json::json!([home.join(".orbit").to_string_lossy()]),
        "without an override the host-global root is the only authority"
    );
}

/// A root override moves neither the replaced executable nor the clients that
/// pin the host-global root, so the host-global pin has to refuse the upgrade
/// through both spellings of the override — and preflight has to name the same
/// pair of authorities the update will lock.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn a_live_host_global_pin_refuses_an_overridden_root_update_in_either_spelling(executable: &Path) {
    use orbit_common::fs::generation::{GenerationGuard, executable_generation};

    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let scratch = temp.path().join("scratch");
    fs::create_dir_all(&home).expect("create home");
    crate::git_repo::SeededRepo::new(&repo)
        .host_default_branch()
        .readme("# update root test\n")
        .build();
    let mirror = mirror_publishing("99.0.0");
    initialize_root(&repo, &home, mirror.path(), &scratch, "scratch");

    let scratch_arg = scratch.to_string_lossy();
    let host_global = home.join(".orbit");

    // Quiet: the override preflight still reports the host-global authority.
    let preflight = output_of(
        installed_orbit(executable, &repo, &home, mirror.path()).args([
            "update",
            "--preflight",
            "--json",
            "--root",
            scratch_arg.as_ref(),
        ]),
    )
    .expect("preflight against overridden root");
    assert!(
        preflight.status.success(),
        "quiet preflight failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&preflight.stdout),
        String::from_utf8_lossy(&preflight.stderr)
    );
    let report: Value = serde_json::from_slice(&preflight.stdout).expect("preflight JSON");
    assert_eq!(report["global_root"], scratch_arg.as_ref());
    assert_eq!(
        report["admission_roots"],
        serde_json::json!([scratch_arg.as_ref(), host_global.to_string_lossy()]),
        "an override must not drop the host-global authority from the report"
    );

    let digest = executable_generation(executable).expect("installed digest");
    let _client = GenerationGuard::acquire(&orbit_common::Env::capture(), &host_global, &digest)
        .expect("live host-global pin");
    let before = fs::read(executable).expect("installed bytes");

    // Request the installed version: the update downloads nothing and goes
    // straight to the admission it takes before converging.
    let root_update = output_of(
        installed_orbit(executable, &repo, &home, mirror.path()).args([
            "update",
            "--version",
            env!("CARGO_PKG_VERSION"),
            "--json",
            "--root",
            scratch_arg.as_ref(),
        ]),
    )
    .expect("update against overridden root");
    assert_admission_refused(&root_update, "update --root under a host-global pin");
    assert_eq!(
        fs::read(executable).expect("installed bytes"),
        before,
        "--root update replaced the binary under a live host-global pin"
    );

    let env_update = output_of(
        installed_orbit(executable, &repo, &home, mirror.path())
            .env("ORBIT_ROOT", &scratch)
            .args(["update", "--version", env!("CARGO_PKG_VERSION"), "--json"]),
    )
    .expect("update against ORBIT_ROOT");
    assert_admission_refused(&env_update, "update ORBIT_ROOT under a host-global pin");
    assert_eq!(
        fs::read(executable).expect("installed bytes"),
        before,
        "ORBIT_ROOT update replaced the binary under a live host-global pin"
    );

    let refused_preflight = output_of(
        installed_orbit(executable, &repo, &home, mirror.path())
            .env("ORBIT_ROOT", &scratch)
            .args(["update", "--preflight", "--json"]),
    )
    .expect("preflight against ORBIT_ROOT");
    assert_admission_refused(
        &refused_preflight,
        "preflight ORBIT_ROOT under a host-global pin",
    );
}

fn assert_admission_refused(output: &std::process::Output, label: &str) {
    assert_eq!(
        output.status.code(),
        Some(1),
        "{label} should refuse admission\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("upgrade admission refused"),
        "{label} stderr: {stderr}"
    );
}

fn help_documents_both_latest_and_explicit_version_selection() {
    let home = tempdir().expect("home");
    let mirror = mirror_publishing("9.9.9");
    let output = orbit(home.path(), home.path(), mirror.path())
        .args(["update", "--help"])
        .output()
        .expect("run update --help");

    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("latest published Orbit release"), "{help}");
    assert!(help.contains("--version <VERSION>"), "{help}");
    assert!(help.contains("--check"), "{help}");
    assert!(help.contains("--allow-downgrade"), "{help}");
}

fn check_reports_the_available_release_and_exits_three() {
    let home = tempdir().expect("home");
    let mirror = mirror_publishing("9.9.9");
    let executable = checkout_build(home.path());
    let output = output_of(
        orbit_at(&executable, home.path(), home.path(), mirror.path())
            .args(["update", "--check", "--json"]),
    )
    .expect("run update --check");

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let report: Value =
        serde_json::from_slice(&output.stdout).expect("check report is machine-readable");
    assert_eq!(report["outcome"], "update_available");
    assert_eq!(report["target_version"], "9.9.9");
    assert_eq!(report["current_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(report["replaced"], false);
    // A checkout build's report names the channel and the command that
    // actually upgrades it.
    assert_eq!(report["install_channel"], "local-build");
    assert_eq!(report["updatable"], false);
    assert!(
        report["remediation"]
            .as_str()
            .expect("remediation")
            .contains("make install"),
        "{report}"
    );
    assert!(
        !report["remediation"]
            .as_str()
            .expect("remediation")
            .contains("invalid input: "),
        "{report}"
    );
    // These read-only views and the refusal use one assessed image. The
    // parser, channel classification, output and exit paths still run through
    // the real binary; no replacement or handover fixture shares this image.
    check_renders_a_prefix_free_remediation_sentence(&executable, home.path(), mirror.path());
    applying_an_update_to_a_checkout_build_is_refused_with_the_command_that_works(
        &executable,
        home.path(),
        mirror.path(),
    );
    orbit_common::test_env::record_scenario_pass(
        "applying_an_update_to_a_checkout_build_is_refused_with_the_command_that_works",
    );
}

fn check_renders_a_prefix_free_remediation_sentence(executable: &Path, home: &Path, mirror: &Path) {
    let output = output_of(orbit_at(executable, home, home, mirror).args(["update", "--check"]))
        .expect("run update --check");

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("An update is available, but cannot update '")
            && text.contains(
                "in place: this is a local build inside a checkout; update the checkout and rebuild (`git pull && make install`)."
            ),
        "{text}"
    );
    assert!(!text.contains("invalid input: "), "{text}");
}

fn check_is_quiet_and_succeeds_when_the_installed_release_is_current() {
    let home = tempdir().expect("home");
    let mirror = mirror_publishing(env!("CARGO_PKG_VERSION"));
    let output = orbit(home.path(), home.path(), mirror.path())
        .args(["update", "--check", "--json"])
        .output()
        .expect("run update --check");

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).expect("check report");
    assert_eq!(report["outcome"], "already_current");
}

fn check_succeeds_without_recommending_an_update_when_the_published_release_is_older() {
    let home = tempdir().expect("home");
    let mirror = mirror_publishing("0.0.0");
    let output = orbit(home.path(), home.path(), mirror.path())
        .args(["update", "--check", "--json"])
        .output()
        .expect("check an older published release");

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).expect("check report");
    assert_eq!(report["outcome"], "already_current");
    assert_eq!(report["current_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(report["target_version"], "0.0.0");
    assert_eq!(report["replaced"], false);
    assert_eq!(report["steps"], serde_json::json!([]));

    let output = orbit(home.path(), home.path(), mirror.path())
        .args(["update", "--check"])
        .output()
        .expect("render a check of an older published release");

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(!text.contains("An update is available"), "{text}");
    assert!(!text.contains("`orbit update`"), "{text}");
}

fn applying_an_update_to_a_checkout_build_is_refused_with_the_command_that_works(
    executable: &Path,
    home: &Path,
    mirror: &Path,
) {
    let output =
        output_of(orbit_at(executable, home, home, mirror).arg("update")).expect("run update");

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot update"), "{stderr}");
    assert!(stderr.contains("make install"), "{stderr}");
    assert!(
        output.stdout.is_empty(),
        "a failed command emits no payload"
    );
}

/// The update remediation may only name verified install routes: no fetched
/// script piped into a shell, and the npm route at the target version present.
/// `npx` runs a package without installing it, so it is not one of them.
fn assert_remediation_names_verified_routes_only(remediation: &str) {
    assert!(
        !remediation.contains("install.sh")
            && !remediation.contains("| sh")
            && !remediation.contains("|sh")
            && !remediation.contains("| bash")
            && !remediation.contains("|bash")
            && !remediation.contains("curl"),
        "remediation pipes a fetched script into a shell: {remediation}"
    );
    assert!(
        !remediation.contains("npx"),
        "remediation presents a one-off run as an install: {remediation}"
    );
    assert!(
        remediation.contains("npm install -g @orbit-tools/cli@9.9.9"),
        "remediation does not name the verified npm route: {remediation}"
    );
}

/// Only a `target/{debug,release}` build output is a checkout build. The same
/// binary installed by an installer, or somewhere no installer owns, is
/// never offered the local-build remediation, and an unknown location is
/// refused in place.
fn installed_and_unknown_location_binaries_are_not_checkout_builds() {
    let home = tempdir().expect("home");
    let mirror = mirror_publishing("9.9.9");
    let check = |executable: &Path| -> Value {
        let output = output_of(
            orbit_at(executable, home.path(), home.path(), mirror.path())
                .args(["update", "--check", "--json"]),
        )
        .expect("run update --check");
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        serde_json::from_slice(&output.stdout).expect("check report")
    };

    let unknown = install_test_binary(&home.path().join("tools"));
    let report = check(&unknown);
    assert_eq!(report["install_channel"], "unknown", "{report}");
    assert_eq!(report["updatable"], false, "{report}");
    let remediation = report["remediation"].as_str().expect("remediation");
    assert!(
        remediation.contains("does not recognize the installer")
            && !remediation.contains("make install"),
        "{report}"
    );
    assert_remediation_names_verified_routes_only(remediation);
    let output =
        output_of(orbit_at(&unknown, home.path(), home.path(), mirror.path()).arg("update"))
            .expect("run update");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot update") && !stderr.contains("make install"),
        "{stderr}"
    );
    assert_remediation_names_verified_routes_only(&stderr);

    // All children have exited before a rename. Assessment follows the file,
    // while each next process still classifies its actual executable path.
    let cargo = home.path().join(".cargo/bin/orbit");
    fs::create_dir_all(cargo.parent().unwrap()).expect("cargo bin directory");
    fs::rename(&unknown, &cargo).expect("move assessed image to cargo channel");
    let report = check(&cargo);
    assert_eq!(report["install_channel"], "cargo", "{report}");
    assert_eq!(report["updatable"], false, "{report}");
    let remediation = report["remediation"].as_str().expect("remediation");
    assert_remediation_names_verified_routes_only(remediation);
    assert!(
        remediation.contains("cargo uninstall orbit-cli"),
        "switching from a cargo copy removes it first: {remediation}"
    );

    let managed = home.path().join(".orbit/bin/orbit");
    fs::create_dir_all(managed.parent().unwrap()).expect("managed bin directory");
    fs::rename(&cargo, &managed).expect("move assessed image to managed channel");
    let report = check(&managed);
    assert_eq!(report["install_channel"], "managed", "{report}");
    assert_eq!(report["updatable"], true, "{report}");
}

fn markdown_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read shipped surface directory") {
        let path = entry.expect("shipped surface entry").path();
        if path.is_dir() {
            markdown_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "md") {
            out.push(path);
        }
    }
}

/// No shipped skill or runbook may recommend piping Orbit's own `install.sh`
/// into a shell. Third-party installers' pipes are out of scope: only a line
/// naming the `constellation-works/orbit` repository counts.
fn shipped_surfaces_do_not_pipe_orbit_install_sh_to_a_shell() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for surface in [
        "plugin/skills",
        "crates/orbit-core/assets/skills",
        "docs/runbooks",
    ] {
        markdown_files(&root.join(surface), &mut files);
    }
    let mut violations = Vec::new();
    for path in &files {
        let text = fs::read_to_string(path).expect("read shipped surface");
        for (index, line) in text.lines().enumerate() {
            let pipes_to_shell = ["| sh", "|sh", "| bash", "|bash", "| /bin/sh"]
                .iter()
                .any(|pipe| line.contains(pipe));
            if line.contains("constellation-works/orbit")
                && line.contains("install.sh")
                && pipes_to_shell
            {
                violations.push(format!("{}:{}: {line}", path.display(), index + 1));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "shipped surfaces pipe Orbit's install.sh into a shell:\n{}",
        violations.join("\n")
    );
}

fn an_unparseable_requested_version_is_rejected_before_any_network_or_disk_work() {
    let home = tempdir().expect("home");
    // No mirror content at all: the version is rejected before it is consulted.
    let mirror = tempdir().expect("mirror");
    let output = orbit(home.path(), home.path(), mirror.path())
        .args(["update", "--version", "latest"])
        .output()
        .expect("run update");

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("MAJOR.MINOR.PATCH"), "{stderr}");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn update_command_contracts_0() {
    if crate::isolated_test::run_in_child("update::update_command_contracts_0") {
        return;
    }
    // These rows only converge an equal-version installation or refuse an
    // update. Share its immutable image, while each row still owns independent
    // HOME, configuration, workspace and generation state.
    let image = tempdir().expect("read-only updater image fixture");
    let executable = install_test_binary(&image.path().join("managed-bin"));
    let before = fs::read(&executable).expect("read-only updater image");
    for (name, check) in [
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (
            "update_preserves_explicit_and_environment_roots_from_another_checkout",
            update_preserves_explicit_and_environment_roots_from_another_checkout as fn(&Path),
        ),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (
            "update_without_a_root_override_retains_default_workspace_routing",
            update_without_a_root_override_retains_default_workspace_routing as fn(&Path),
        ),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (
            "update_and_preflight_admit_against_the_same_overridden_root",
            update_and_preflight_admit_against_the_same_overridden_root as fn(&Path),
        ),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (
            "a_live_host_global_pin_refuses_an_overridden_root_update_in_either_spelling",
            a_live_host_global_pin_refuses_an_overridden_root_update_in_either_spelling
                as fn(&Path),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check(&executable);
        orbit_common::test_env::record_scenario_pass(name);
        assert_eq!(
            fs::read(&executable).expect("read-only updater image after row"),
            before,
            "no-swap row {name} changed the shared executable",
        );
    }
}

#[test]
fn update_command_contracts_1() {
    for (name, check) in [
        (
            "help_documents_both_latest_and_explicit_version_selection",
            help_documents_both_latest_and_explicit_version_selection as fn(),
        ),
        (
            "check_reports_the_available_release_and_exits_three",
            check_reports_the_available_release_and_exits_three as fn(),
        ),
        (
            "check_is_quiet_and_succeeds_when_the_installed_release_is_current",
            check_is_quiet_and_succeeds_when_the_installed_release_is_current as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}

#[test]
fn update_command_contracts_2() {
    for (name, check) in [
        (
            "check_succeeds_without_recommending_an_update_when_the_published_release_is_older",
            check_succeeds_without_recommending_an_update_when_the_published_release_is_older
                as fn(),
        ),
        (
            "installed_and_unknown_location_binaries_are_not_checkout_builds",
            installed_and_unknown_location_binaries_are_not_checkout_builds as fn(),
        ),
        (
            "shipped_surfaces_do_not_pipe_orbit_install_sh_to_a_shell",
            shipped_surfaces_do_not_pipe_orbit_install_sh_to_a_shell as fn(),
        ),
        (
            "an_unparseable_requested_version_is_rejected_before_any_network_or_disk_work",
            an_unparseable_requested_version_is_rejected_before_any_network_or_disk_work as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}
