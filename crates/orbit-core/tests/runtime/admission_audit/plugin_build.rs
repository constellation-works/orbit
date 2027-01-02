//! Install-time `spec.build` at the install boundary
//! (`docs/design/plugins/specs/install-time-build.md`): consent is refused
//! without the flag and in unattended processes, macOS refuses a `fetch`
//! phase, a pin never builds, a non-commit source must ship its outputs, and
//! an installed build's record is checked at load and by doctor, and sync
//! holds a drifted or freshly installed build to its pin.

use orbit_common::OrbitError;
use orbit_core::app::plugin::{
    PluginAddOptions, PluginUpgradeOptions, install_plugin, plugin_build_doctor, plugin_doctor,
    show_plugin, sync_plugins, upgrade_plugin,
};
use orbit_core::runtime::plugin::build_witness::{forget_build_witness, record_build_witness};
use orbit_core::runtime::plugin::paths::plugin_namespace_dir;
use orbit_tools::plugin::plugin_artifact_digest;
use orbit_types::plugin::{
    PLUGIN_BUILD_CONSENT_FLAG, PLUGIN_BUILD_PROFILE_LINUX, PluginBuildConsent,
    PluginBuildOutputRecord, PluginBuildRecord, PluginStatus,
};
use std::path::Path;

use super::plugin_fixture::PluginFixture;
use super::store_support;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// Names the probe diagnostic a child run reports instead of asking the host.
/// Only the deferral regression below sets it, so the real required-mode flag
/// and diagnostic handling run against a refusal the host cannot be made to
/// produce on demand.
#[cfg(target_os = "linux")]
const PROBE_DIAGNOSTIC_ENV: &str = "ORBIT_TEST_PLUGIN_BUILD_PROBE_DIAGNOSTIC";

/// The probe result on a host whose `/` is not root-owned, as inside a worker
/// sandbox that maps it to the worker's user: no plan can be compiled there.
#[cfg(target_os = "linux")]
const HOST_ROOT_REFUSAL: &str = "Bubblewrap capability probe could not execute: \
     sandbox host root must be root-owned and not writable by group or others";

fn commit_source() -> String {
    format!("git+https://example.test/demo.git#{COMMIT}")
}

/// A plugin whose backend only exists once `spec.build` has run.
const BUILD_MANIFEST: &str = r#"schemaVersion: 2
kind: Plugin
metadata:
  name: demo
  version: 1.2.3
  description: Built fixture.
spec:
  backend:
    type: exec
    command: bin/backend
  build:
    programs: [sh]
    command: [sh, -c, "mkdir -p {{build_dir}}/out && printf '#!/bin/sh\\n' > {{build_dir}}/out/backend && chmod 755 {{build_dir}}/out/backend"]
    outputs:
      - from: out/backend
        to: bin/backend
  tools:
    - name: hello
      description: Hello.
      execution_kind: read_only
"#;

/// A plugin that ships its backend and declares no `spec.build`.
const PREBUILT_MANIFEST: &str = r#"schemaVersion: 2
kind: Plugin
metadata:
  name: demo
  version: 1.2.3
  description: Prebuilt fixture.
spec:
  backend:
    type: exec
    command: bin/backend
  tools:
    - name: hello
      description: Hello.
      execution_kind: read_only
"#;

/// Re-run `test` with a `git` on `PATH` that "fetches" [`COMMIT`] into a
/// checkout holding `manifest`, plus `extra_env`.
#[cfg(unix)]
fn enter_fake_git_commit_child(test: &str, manifest: &str, extra_env: &[(&str, &str)]) -> bool {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let module = module_path!()
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(module_path!());
    let exact_test = format!("{module}::{test}");
    if std::env::var("ORBIT_TEST_PLUGIN_GIT_COMMIT_CHILD")
        .ok()
        .as_deref()
        == Some(&exact_test)
    {
        return true;
    }

    let temp = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("fake git directory");
    let manifest_path = temp.path().join("plugin.yaml");
    std::fs::write(&manifest_path, manifest).expect("write fixture manifest");
    let git = temp.path().join("git");
    std::fs::write(
        &git,
        format!(
            r#"#!/bin/sh
set -eu
while [ "$1" = "-c" ]; do shift 2; done
case "$1" in
  init) for arg in "$@"; do dir=$arg; done; mkdir -p "$dir/.git" ;;
  fetch) ;;
  checkout)
    mkdir -p .orbit-plugin && cp '{0}' .orbit-plugin/plugin.yaml
    # A manifest with no `spec.build` has to ship its backend.
    if ! grep -q 'build:' '{0}'; then
      mkdir -p .orbit-plugin/bin
      printf '#!/bin/sh\\n' > .orbit-plugin/bin/backend
      chmod 755 .orbit-plugin/bin/backend
    fi ;;
  rev-parse) echo {COMMIT} ;;
  show) echo 1700000000 ;;
  *) echo "unexpected git $*" >&2; exit 1 ;;
esac
"#,
            manifest_path.display()
        ),
    )
    .expect("write fake git");
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755))
        .expect("make fake git executable");
    let mut paths = vec![temp.path().to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let mut child = Command::new(std::env::current_exe().expect("test executable"));
    super::plugin_fixture::clear_child_authority(&mut child);
    let output = child
        .args(["--exact", &exact_test, "--nocapture"])
        .env("ORBIT_TEST_PLUGIN_GIT_COMMIT_CHILD", &exact_test)
        .env("PATH", std::env::join_paths(paths).expect("fake git PATH"))
        .envs(extra_env.iter().copied())
        .output()
        .expect("run isolated fake-git build test");
    super::plugin_fixture::assert_child_passed(&output, &exact_test);
    false
}

fn assert_nothing_installed(fixture: &PluginFixture) {
    assert!(
        store_support::plugins(&fixture.runtime)
            .read()
            .and_then(|snapshot| snapshot.plugin().list())
            .expect("list plugin rows")
            .is_empty(),
        "a refused build must leave no plugin row"
    );
    let namespace = plugin_namespace_dir(&fixture.global_root, "demo");
    assert!(
        std::fs::read_dir(&namespace).map_or(true, |mut entries| entries.next().is_none()),
        "a refused build must leave nothing under {}",
        namespace.display()
    );
}

/// §3.8: without `--allow-build` a building source is refused before any
/// phase runs, with the typed error and nothing written.
#[cfg(unix)]
#[test]
fn a_building_source_is_refused_without_consent() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "a_building_source_is_refused_without_consent",
    ) {
        return;
    }

    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "a_building_source_is_refused_without_consent",
    ) {
        return;
    }
    if !enter_fake_git_commit_child(
        "a_building_source_is_refused_without_consent",
        BUILD_MANIFEST,
        &[],
    ) {
        return;
    }
    let fixture = PluginFixture::new();

    let error = install_plugin(
        fixture.runtime.host(),
        &commit_source(),
        &PluginAddOptions::default(),
    )
    .expect_err("a build needs explicit consent");

    assert!(
        matches!(error, OrbitError::PluginBuildConsentRequired(_)),
        "unexpected refusal: {error:?}"
    );
    assert_nothing_installed(&fixture);
}

/// §3.8: a managed run cannot consent, even when it passes the flag.
#[cfg(unix)]
#[test]
fn consent_is_refused_inside_a_managed_run() {
    if !crate::admission_audit::isolate(module_path!(), "consent_is_refused_inside_a_managed_run") {
        return;
    }

    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "consent_is_refused_inside_a_managed_run",
    ) {
        return;
    }
    if !enter_fake_git_commit_child(
        "consent_is_refused_inside_a_managed_run",
        BUILD_MANIFEST,
        &[("ORBIT_RUN_ID", "run-under-test")],
    ) {
        return;
    }
    let fixture = PluginFixture::new();

    let error = install_plugin(
        fixture.runtime.host(),
        &commit_source(),
        &PluginAddOptions {
            allow_build: true,
            ..PluginAddOptions::default()
        },
    )
    .expect_err("a managed run is no operator");

    assert!(
        matches!(error, OrbitError::PluginBuildConsentUnavailable(_)),
        "unexpected refusal: {error:?}"
    );
    assert_nothing_installed(&fixture);
}

/// Consent is per command: neither reinstalling nor upgrading can borrow
/// consent from an existing host row, even at the same version and commit.
#[cfg(unix)]
#[test]
fn reinstall_and_upgrade_require_fresh_build_consent() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "reinstall_and_upgrade_require_fresh_build_consent",
    ) {
        return;
    }

    let test = "reinstall_and_upgrade_require_fresh_build_consent";
    if !super::plugin_fixture::enter_isolated_child(module_path!(), test)
        || !enter_fake_git_commit_child(test, BUILD_MANIFEST, &[])
    {
        return;
    }
    let fixture = PluginFixture::new();
    let source = write_build_source(&fixture, true);
    install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("source"),
        &PluginAddOptions::default(),
    )
    .expect("prebuilt install");
    let record = build_record(Vec::new());
    attach_build(&fixture, &record);
    let reinstall = install_plugin(
        fixture.runtime.host(),
        &commit_source(),
        &PluginAddOptions {
            force: true,
            ..PluginAddOptions::default()
        },
    )
    .expect_err("reinstall needs new consent");
    let upgrade = upgrade_plugin(
        fixture.runtime.host(),
        "demo",
        Some(&commit_source()),
        &PluginUpgradeOptions::default(),
    )
    .expect_err("upgrade needs new consent");
    for error in [reinstall, upgrade] {
        assert!(
            matches!(error, OrbitError::PluginBuildConsentRequired(_)),
            "{error:?}"
        );
    }
    assert_eq!(
        stored_build(&fixture),
        Some(record),
        "refused commands preserve the existing record"
    );
}

/// §3.3: macOS runs no network `fetch` phase, so a manifest declaring one is
/// refused with the typed error even with consent, before anything runs.
// macOS: install must refuse network fetch phases unsupported by the production build profile.
#[cfg(target_os = "macos")]
#[test]
fn a_fetch_phase_is_refused_on_macos() {
    if !crate::admission_audit::isolate(module_path!(), "a_fetch_phase_is_refused_on_macos") {
        return;
    }

    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "a_fetch_phase_is_refused_on_macos",
    ) {
        return;
    }
    let manifest = BUILD_MANIFEST.replace(
        "    programs: [sh]\n",
        "    programs: [sh]\n    fetch: [sh, -c, \"true\"]\n",
    );
    if !enter_fake_git_commit_child("a_fetch_phase_is_refused_on_macos", &manifest, &[]) {
        return;
    }
    let fixture = PluginFixture::new();

    let error = install_plugin(
        fixture.runtime.host(),
        &commit_source(),
        &PluginAddOptions {
            allow_build: true,
            ..PluginAddOptions::default()
        },
    )
    .expect_err("macOS refuses a fetch phase");

    assert!(
        matches!(error, OrbitError::PluginBuildFetchUnsupported(_)),
        "unexpected refusal: {error:?}"
    );
    assert_nothing_installed(&fixture);
}

/// §3.7: a pin whose source would build is reported unsatisfied
/// by sync, and nothing is built or installed.
#[cfg(unix)]
#[test]
fn a_pin_never_starts_a_build() {
    if !crate::admission_audit::isolate(module_path!(), "a_pin_never_starts_a_build") {
        return;
    }

    if !super::plugin_fixture::enter_isolated_child(module_path!(), "a_pin_never_starts_a_build") {
        return;
    }
    if !enter_fake_git_commit_child("a_pin_never_starts_a_build", BUILD_MANIFEST, &[]) {
        return;
    }
    let fixture = PluginFixture::new();
    write_pins(
        &fixture,
        &format!("  - name: demo\n    source: \"{}\"\n", commit_source()),
    );

    let outcomes = sync_plugins(fixture.runtime.host(), false, &[]).expect("sync");

    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, PluginStatus::Missing);
    assert_nothing_installed(&fixture);
}

/// §3.1: a source that never builds installs a `spec.build` manifest only
/// when every declared output already ships, and records no build.
#[test]
fn a_non_commit_source_needs_its_outputs_prebuilt() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "a_non_commit_source_needs_its_outputs_prebuilt",
    ) {
        return;
    }

    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "a_non_commit_source_needs_its_outputs_prebuilt",
    ) {
        return;
    }
    let fixture = PluginFixture::new();
    let source = write_build_source(&fixture, false);

    let error = install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("utf8 path"),
        &PluginAddOptions {
            allow_build: true,
            ..PluginAddOptions::default()
        },
    )
    .expect_err("the output is missing and a directory never builds");
    assert!(
        matches!(error, OrbitError::InvalidInput(_)),
        "unexpected refusal: {error:?}"
    );
    assert_nothing_installed(&fixture);

    write_prebuilt_backend(&source);
    let summary = install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("utf8 path"),
        &PluginAddOptions::default(),
    )
    .expect("a prebuilt tree installs without consent");
    assert_eq!(summary.build, None);
}

/// §3.2–§3.6 end to end: a consented build runs in the build sandbox, the
/// install keeps only the declared output, and the record and witness agree
/// so the plugin loads. Needs a host where the build profile can run.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_consented_build_installs_its_output_with_a_record() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "a_consented_build_installs_its_output_with_a_record",
    ) {
        return;
    }

    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "a_consented_build_installs_its_output_with_a_record",
    ) {
        assert_ne!(
            std::env::var("ORBIT_REQUIRE_PLUGIN_BUILD_SANDBOX").as_deref(),
            Ok("1"),
            "required live plugin build sandbox cannot skip a refused Seatbelt apply"
        );
        return;
    }
    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "a_consented_build_installs_its_output_with_a_record",
    ) {
        return;
    }
    if !enter_fake_git_commit_child(
        "a_consented_build_installs_its_output_with_a_record",
        BUILD_MANIFEST,
        &[],
    ) {
        return;
    }
    // A host that cannot apply the build profile refuses every build; the
    // probe reports the missing capability and the test runs nothing.
    if !build_profile_available("a_consented_build_installs_its_output_with_a_record") {
        return;
    }
    let fixture = PluginFixture::new();

    let summary = install_plugin(
        fixture.runtime.host(),
        &commit_source(),
        &PluginAddOptions {
            allow_build: true,
            enable: true,
            ..PluginAddOptions::default()
        },
    )
    .expect("a consented build installs");

    let build = summary.build.expect("the install records its build");
    assert_eq!(build.commit, COMMIT);
    assert_eq!(
        build.profile,
        if cfg!(target_os = "linux") {
            PLUGIN_BUILD_PROFILE_LINUX
        } else {
            orbit_types::plugin::PLUGIN_BUILD_PROFILE_MACOS
        }
    );
    assert_eq!(
        build
            .outputs
            .iter()
            .map(|output| (output.to.as_str(), output.mode))
            .collect::<Vec<_>>(),
        vec![("bin/backend", 0o755)]
    );
    assert_eq!(
        orbit_tools::plugin::installed_artifact_digest(
            Path::new(&summary.install_path),
            &build.outputs
        ),
        Ok(build.artifact_digest.clone()),
        "the recorded digest is the installed output's"
    );
    assert_eq!(
        show_plugin(fixture.reopen().host(), "demo")
            .expect("show")
            .status,
        PluginStatus::Active,
        "the row and its witness agree"
    );
}

/// A pin cannot publish bytes different from the artifact it names, even
/// when the operator explicitly consents to building the pinned commit.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_consented_build_with_a_different_pinned_digest_is_not_installed() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "a_consented_build_with_a_different_pinned_digest_is_not_installed",
    ) {
        return;
    }

    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "a_consented_build_with_a_different_pinned_digest_is_not_installed",
    ) {
        assert_ne!(
            std::env::var("ORBIT_REQUIRE_PLUGIN_BUILD_SANDBOX").as_deref(),
            Ok("1"),
            "required live plugin build sandbox cannot skip a refused Seatbelt apply"
        );
        return;
    }
    let test = "a_consented_build_with_a_different_pinned_digest_is_not_installed";
    if !super::plugin_fixture::enter_isolated_child(module_path!(), test)
        || !enter_fake_git_commit_child(test, BUILD_MANIFEST, &[])
        || !build_profile_available(test)
    {
        return;
    }
    let fixture = PluginFixture::new();
    write_pins(
        &fixture,
        &format!(
            "  - name: demo\n    source: \"{}\"\n    artifact_digest: \"sha256:{}\"\n",
            commit_source(),
            "f".repeat(64)
        ),
    );
    let error = install_plugin(
        fixture.runtime.host(),
        &commit_source(),
        &PluginAddOptions {
            allow_build: true,
            ..PluginAddOptions::default()
        },
    )
    .expect_err("different output bytes cannot satisfy an artifact pin");
    assert!(matches!(error, OrbitError::PolicyDenied(_)), "{error:?}");
    assert_nothing_installed(&fixture);
}

/// The build profile's availability on this host: the real probe, or on Linux
/// the diagnostic [`PROBE_DIAGNOSTIC_ENV`] names.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn probe_build_profile() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if let Ok(diagnostic) = std::env::var(PROBE_DIAGNOSTIC_ENV) {
        return Err(diagnostic);
    }
    orbit_exec::probe_build_sandbox(false).map(|_| ())
}

/// A nested namespace refusal or a refused host root may be deferred when live
/// execution is optional; every other unavailable prerequisite fails, as does
/// any required probe.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn build_profile_available(test: &str) -> bool {
    match probe_build_profile() {
        Ok(()) => true,
        Err(reason) => {
            #[cfg(target_os = "macos")]
            panic!("Seatbelt apply succeeded but the build profile failed ({test}): {reason}");
            #[cfg(not(target_os = "macos"))]
            {
                handle_unavailable_build_profile(
                    test,
                    &reason,
                    std::env::var("ORBIT_REQUIRE_PLUGIN_BUILD_SANDBOX").as_deref() == Ok("1"),
                )
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn handle_unavailable_build_profile(test: &str, reason: &str, required: bool) -> bool {
    // The probe's detail follows the build profile's own wrapping text.
    let refusal = reason
        .split_once(": ")
        .is_some_and(|(_, detail)| orbit_exec::is_nested_sandbox_refusal(detail));
    assert!(
        !required && refusal,
        "plugin build sandbox is unavailable ({test}): {reason}"
    );
    orbit_exec::report_bwrap_deferral(test, reason);
    false
}

/// A live plugin-build test run on a host whose probe refuses: only a nested
/// namespace refusal reported by the capability probe, or the probe's host root
/// refusal, defers, and only while `ORBIT_REQUIRE_PLUGIN_BUILD_SANDBOX` is
/// unset. Each case runs the real
/// `a_consented_build_installs_its_output_with_a_record` in a child process
/// with the real flag and the diagnostic shape the Linux probe wraps.
#[cfg(target_os = "linux")]
#[test]
fn build_profile_defers_only_optional_host_refusals() {
    use orbit_exec::{BUNDLED_BWRAP_PATH, HOST_BWRAP_PATH};

    const LIVE_TEST: &str = "a_consented_build_installs_its_output_with_a_record";
    let wrapped = |detail: String| {
        format!("the {PLUGIN_BUILD_PROFILE_LINUX} build profile needs Bubblewrap: {detail}")
    };
    // (diagnostic, whether it is a deferrable refusal when optional)
    let cases = [
        (
            wrapped(
                "Bubblewrap capability probe failed: bwrap: Creating new namespace failed: \
                 Operation not permitted"
                    .to_string(),
            ),
            true,
        ),
        (
            wrapped(
                "Bubblewrap capability probe failed: bwrap: Creating new namespace failed: \
                 Permission denied"
                    .to_string(),
            ),
            true,
        ),
        (
            wrapped(
                "Bubblewrap capability probe failed: bwrap: No permissions to create a new \
                 namespace, likely because the kernel does not allow non-privileged user \
                 namespaces."
                    .to_string(),
            ),
            true,
        ),
        (wrapped(HOST_ROOT_REFUSAL.to_string()), true),
        (
            wrapped(
                "Bubblewrap capability probe could not execute: sandbox host root symlink must \
                 be root-owned"
                    .to_string(),
            ),
            false,
        ),
        (
            wrapped(format!(
                "trusted Bubblewrap not available at {HOST_BWRAP_PATH}, and no bundled \
                 Bubblewrap is installed at {BUNDLED_BWRAP_PATH}"
            )),
            false,
        ),
        (
            wrapped(format!(
                "Bubblewrap at {HOST_BWRAP_PATH} does not support the required --bind-fd and \
                 --ro-bind-fd object-authority mounts, and no bundled Bubblewrap is installed at \
                 {BUNDLED_BWRAP_PATH}"
            )),
            false,
        ),
        (
            wrapped(
                "Bubblewrap capability probe could not execute: Permission denied (os error 13)"
                    .to_string(),
            ),
            false,
        ),
        // A spawn failure whose text happens to quote a refusal never defers.
        (
            wrapped(
                "Bubblewrap capability probe could not execute: bwrap: No permissions to create \
                 new namespace"
                    .to_string(),
            ),
            false,
        ),
        (
            wrapped(
                "Bubblewrap capability probe failed: bwrap: setting up uid map: Operation not \
                 permitted"
                    .to_string(),
            ),
            false,
        ),
        (
            wrapped(
                "Bubblewrap capability probe failed: bwrap: Can't mount proc on /newroot/proc: \
                 Invalid argument"
                    .to_string(),
            ),
            false,
        ),
    ];

    let module = module_path!()
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(module_path!());
    let exact_test = format!("{module}::{LIVE_TEST}");
    for (diagnostic, refusal) in &cases {
        for required in [false, true] {
            let logs = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
                .expect("probe fixture logs");
            let mut command =
                std::process::Command::new(std::env::current_exe().expect("test binary"));
            command
                .args(["--exact", &exact_test, "--nocapture"])
                .env(PROBE_DIAGNOSTIC_ENV, diagnostic);
            if required {
                command.env("ORBIT_REQUIRE_PLUGIN_BUILD_SANDBOX", "1");
            } else {
                command.env_remove("ORBIT_REQUIRE_PLUGIN_BUILD_SANDBOX");
            }
            let output =
                orbit_common::test_env::run_child_test(&mut command, &exact_test, logs.path());
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let deferred = *refusal && !required;
            let case = format!("required={required} diagnostic={diagnostic}\n{combined}");
            assert_eq!(output.status.success(), deferred, "{case}");
            assert_eq!(
                combined.contains(orbit_types::workflow::BUBBLEWRAP_DEFERRAL_PREFIX),
                deferred,
                "{case}"
            );
            if !deferred {
                assert!(
                    combined.contains(&format!(
                        "plugin build sandbox is unavailable ({LIVE_TEST}): {diagnostic}"
                    )),
                    "{case}"
                );
            }
        }
    }
}

/// §3.6 and §3.9: an enabled row's build record must match its witness, or
/// it registers inactive; doctor shows the build and flags outputs changed
/// since it, and a pin naming a different artifact digest.
#[test]
fn an_installed_build_record_is_checked_at_load_and_by_doctor() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "an_installed_build_record_is_checked_at_load_and_by_doctor",
    ) {
        return;
    }

    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "an_installed_build_record_is_checked_at_load_and_by_doctor",
    ) {
        return;
    }
    let fixture = PluginFixture::new();
    let source = write_build_source(&fixture, true);
    install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("utf8 path"),
        &PluginAddOptions {
            enable: true,
            ..PluginAddOptions::default()
        },
    )
    .expect("install the prebuilt plugin");

    // Stand in for a build that ran: a record with no outputs digests to a
    // value the installed tree reproduces.
    let record = build_record(Vec::new());
    attach_build(&fixture, &record);
    let runtime = fixture.reopen();
    assert_eq!(
        show_plugin(runtime.host(), "demo").expect("show").status,
        PluginStatus::Active
    );
    let rows = plugin_doctor(runtime.host()).expect("doctor");
    assert!(
        rows.iter()
            .any(|row| row.plugin == "demo" && row.intentional),
        "a built plugin gets an informational row: {rows:?}"
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.plugin == "demo" && !row.intentional && !row.message.is_empty()),
        "an intact build is no finding: {rows:?}"
    );

    // Outputs that no longer hash to the recorded digest are a finding.
    let tampered = build_record(vec![PluginBuildOutputRecord {
        to: "bin/backend".to_string(),
        mode: 0o755,
        sha256: "0".repeat(64),
    }]);
    attach_build(&fixture, &tampered);
    let runtime = fixture.reopen();
    assert_eq!(
        build_findings(&runtime),
        1,
        "the modified output is reported"
    );

    // A pin expecting other bytes is a finding, and sync leaves it
    // unsatisfied rather than rebuilding.
    attach_build(&fixture, &record);
    write_pins(
        &fixture,
        &format!(
            "  - name: demo\n    source: \"{}\"\n    artifact_digest: \"sha256:{}\"\n",
            commit_source(),
            "f".repeat(64)
        ),
    );
    let runtime = fixture.reopen();
    assert_eq!(build_findings(&runtime), 1, "the pin drift is reported");
    let outcomes = sync_plugins(runtime.host(), false, &[]).expect("sync");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        stored_build(&fixture),
        Some(record.clone()),
        "sync must not rebuild or rewrite an installed build"
    );

    // A record whose witness is gone is refused at load.
    forget_build_witness(&fixture.global_root, "demo");
    let runtime = fixture.reopen();
    assert_eq!(
        show_plugin(runtime.host(), "demo").expect("show").status,
        PluginStatus::Inactive
    );
    assert!(
        plugin_build_doctor(runtime.host())
            .expect("main doctor's build section")
            .iter()
            .any(|row| row.plugin == "demo" && !row.intentional),
        "a missing witness must reach orbit doctor as well as plugin doctor"
    );
}

/// §3.7: a drifted build is unsatisfied and never switched on, but a pin's
/// `enabled: false` still switches the plugin off in this workspace.
#[test]
fn a_drifted_pin_still_applies_enabled_false() {
    if !crate::admission_audit::isolate(module_path!(), "a_drifted_pin_still_applies_enabled_false")
    {
        return;
    }

    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "a_drifted_pin_still_applies_enabled_false",
    ) {
        return;
    }
    let fixture = PluginFixture::new();
    let source = write_build_source(&fixture, true);
    install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("utf8 path"),
        &PluginAddOptions {
            enable: true,
            ..PluginAddOptions::default()
        },
    )
    .expect("install the prebuilt plugin");
    attach_build(&fixture, &build_record(Vec::new()));
    let other_commit = "f".repeat(40);
    let pin = |enabled: bool| {
        format!(
            "  - name: demo\n    source: \"git+https://example.test/demo.git#{other_commit}\"\n    \
             enabled: {enabled}\n"
        )
    };

    // `enabled: true` on a drifted build stays unsatisfied, and the final
    // status says so rather than reporting the host-enabled row as active.
    write_pins(&fixture, &pin(true));
    let outcomes = sync_plugins(fixture.reopen().host(), false, &[]).expect("sync");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, PluginStatus::Inactive, "{outcomes:?}");
    assert!(
        outcomes[0]
            .message
            .contains("does not match the pinned commit"),
        "{outcomes:?}"
    );
    assert!(
        workspace_plugin_toggles(&fixture.reopen())
            .expect("toggles")
            .is_empty(),
        "an unsatisfied pin writes no toggle"
    );

    write_pins(&fixture, &pin(false));
    let dry = sync_plugins(fixture.reopen().host(), true, &[]).expect("dry-run sync");
    assert!(
        dry[0]
            .message
            .contains("would switch off in this workspace"),
        "{dry:?}"
    );
    assert!(
        workspace_plugin_toggles(&fixture.reopen())
            .expect("toggles")
            .is_empty(),
        "a dry run writes nothing"
    );

    let outcomes = sync_plugins(fixture.reopen().host(), false, &[]).expect("sync");
    assert_eq!(outcomes[0].status, PluginStatus::Disabled, "{outcomes:?}");
    assert!(
        outcomes[0]
            .message
            .contains("does not match the pinned commit")
            && outcomes[0]
                .message
                .contains("switched off in this workspace"),
        "{outcomes:?}"
    );
    assert_eq!(
        workspace_plugin_toggles(&fixture.reopen())
            .expect("toggles")
            .get("demo"),
        Some(&false)
    );
    let installed = store_support::plugins(&fixture.runtime)
        .read()
        .and_then(|snapshot| snapshot.plugin().get("demo"))
        .expect("read the row")
        .expect("still installed");
    assert!(installed.enabled, "the host row is never touched by a pin");

    let again = sync_plugins(fixture.reopen().host(), false, &[]).expect("repeat sync");
    assert_eq!(again[0].status, PluginStatus::Disabled, "{again:?}");
}

/// §3.7: a fresh install whose recorded build cannot satisfy the pin is
/// reported unsatisfied and is neither enabled, toggled on nor seeded.
#[cfg(unix)]
#[test]
fn a_fresh_install_that_does_not_satisfy_its_pin_is_not_enabled() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "a_fresh_install_that_does_not_satisfy_its_pin_is_not_enabled",
    ) {
        return;
    }

    let test = "a_fresh_install_that_does_not_satisfy_its_pin_is_not_enabled";
    if !super::plugin_fixture::enter_isolated_child(module_path!(), test)
        || !enter_fake_git_commit_child(test, PREBUILT_MANIFEST, &[])
    {
        return;
    }
    let fixture = PluginFixture::new();
    // The manifest has no `spec.build`, so the install records no build that
    // could ever carry the pinned digest.
    write_pins(
        &fixture,
        &format!(
            "  - name: demo\n    source: \"{}\"\n    artifact_digest: \"sha256:{}\"\n",
            commit_source(),
            "f".repeat(64)
        ),
    );

    let outcomes = sync_plugins(fixture.runtime.host(), false, &[]).expect("sync");

    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, PluginStatus::Inactive, "{outcomes:?}");
    assert!(
        outcomes[0].message.contains("records no build"),
        "{outcomes:?}"
    );
    let installed = store_support::plugins(&fixture.runtime)
        .read()
        .and_then(|snapshot| snapshot.plugin().get("demo"))
        .expect("read the row")
        .expect("the source installed");
    assert!(!installed.enabled, "an unsatisfied pin never enables");
    assert!(
        workspace_plugin_toggles(&fixture.reopen())
            .expect("toggles")
            .is_empty(),
        "an unsatisfied pin writes no toggle"
    );
    assert!(
        !fixture.workspace_root.join("config.toml").exists()
            || !std::fs::read_to_string(fixture.workspace_root.join("config.toml"))
                .expect("read config")
                .contains("demo"),
        "an unsatisfied pin leaves no workspace entry"
    );

    let again = sync_plugins(fixture.reopen().host(), false, &[]).expect("repeat sync");
    assert_eq!(again[0].status, PluginStatus::Inactive, "{again:?}");
}

fn build_findings(runtime: &orbit_core::runtime::Run) -> usize {
    plugin_doctor(runtime.host())
        .expect("doctor")
        .iter()
        .filter(|row| row.plugin == "demo" && !row.intentional && !row.message.is_empty())
        .count()
}

fn write_pins(fixture: &PluginFixture, entries: &str) {
    std::fs::write(
        fixture.runtime.base().shared_root().join("plugins.yaml"),
        format!("schemaVersion: 1\nplugins:\n{entries}"),
    )
    .expect("write the pin file");
}

/// A directory source declaring [`BUILD_MANIFEST`], with or without its
/// output already in place.
fn write_build_source(fixture: &PluginFixture, prebuilt: bool) -> std::path::PathBuf {
    let source = fixture.sources.join("demo");
    let root = orbit_types::plugin::plugin_root_in(&source);
    std::fs::create_dir_all(&root).expect("create plugin root");
    std::fs::write(root.join("plugin.yaml"), BUILD_MANIFEST).expect("write manifest");
    if prebuilt {
        write_prebuilt_backend(&source);
    }
    source
}

fn write_prebuilt_backend(source: &Path) {
    let bin = orbit_types::plugin::plugin_root_in(source).join("bin");
    std::fs::create_dir_all(&bin).expect("create bin");
    let backend = bin.join("backend");
    std::fs::write(&backend, "#!/bin/sh\n").expect("write backend");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
            .expect("chmod backend");
    }
}

pub(super) fn build_record(outputs: Vec<PluginBuildOutputRecord>) -> PluginBuildRecord {
    PluginBuildRecord {
        source: commit_source(),
        commit: COMMIT.to_string(),
        fetch: None,
        command: vec!["sh".to_string(), "-c".to_string(), "true".to_string()],
        programs: Vec::new(),
        toolchain_roots: Vec::new(),
        profile: PLUGIN_BUILD_PROFILE_LINUX.to_string(),
        landlock_abi: None,
        artifact_digest: plugin_artifact_digest(&outputs),
        outputs,
        consent: PluginBuildConsent {
            at: "2026-10-04T00:00:00Z".to_string(),
            os_user: "operator".to_string(),
            orbit_version: env!("CARGO_PKG_VERSION").to_string(),
            flag: PLUGIN_BUILD_CONSENT_FLAG.to_string(),
        },
        log: String::new(),
    }
}

fn stored_build(fixture: &PluginFixture) -> Option<PluginBuildRecord> {
    store_support::plugins(&fixture.runtime)
        .read()
        .and_then(|snapshot| snapshot.plugin().get("demo"))
        .expect("read the row")
        .and_then(|installed| installed.build)
}

/// Record `build` on the row and in its witness, as a consented install does.
pub(super) fn attach_build(fixture: &PluginFixture, build: &PluginBuildRecord) {
    let mut installed = store_support::plugins(&fixture.runtime)
        .read()
        .and_then(|snapshot| snapshot.plugin().get("demo"))
        .expect("read the row")
        .expect("the plugin is installed");
    installed.build = Some(build.clone());
    record_build_witness(&fixture.global_root, "demo", Some(build)).expect("write the witness");
    store_support::plugins(&fixture.runtime)
        .write(|tx| tx.plugin().put(&installed))
        .expect("record the build");
}

fn workspace_plugin_toggles(
    runtime: &orbit_core::runtime::Run,
) -> Result<std::collections::BTreeMap<String, bool>, OrbitError> {
    orbit_config::load_workspace_plugin_enablement(&orbit_config::ConfigRoots::new(
        runtime.base().global_root(),
        runtime.base().shared_root(),
    ))
}

fn extract_backtick_command<'a>(message: &'a str, prefix: &str) -> &'a str {
    let start = message
        .find(prefix)
        .unwrap_or_else(|| panic!("expected `{prefix}` in message: {message}"));
    let rest = &message[start..];
    let end = rest
        .find('`')
        .unwrap_or_else(|| panic!("expected closing backtick in message: {message}"));
    &rest[..end]
}

#[cfg(unix)]
fn assert_shell_command_passes_literal_args(
    parent: &Path,
    command: &str,
    expected_args: &[&str],
    forbidden_marker: &Path,
) {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir_in(parent).expect("shell capture dir");
    let capture = temp.path().join("argv");
    let fake_orbit = temp.path().join("orbit");
    std::fs::write(
        &fake_orbit,
        "#!/bin/sh\nset -eu\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\"; done > \"$ORBIT_TEST_CAPTURE\"\n",
    )
    .expect("write fake orbit");
    std::fs::set_permissions(&fake_orbit, std::fs::Permissions::from_mode(0o755))
        .expect("chmod fake orbit");

    let path_env = format!("{}:/bin:/usr/bin", temp.path().display());
    let output = std::process::Command::new("sh")
        .args(["-c", command])
        .env("PATH", path_env)
        .env("ORBIT_TEST_CAPTURE", &capture)
        .output()
        .expect("run rendered command in sh");
    assert!(
        output.status.success(),
        "rendered command `{command}` failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !forbidden_marker.exists(),
        "shell metacharacters executed side effect via `{command}`"
    );
    let captured = std::fs::read_to_string(&capture).expect("read captured argv");
    let actual_args: Vec<&str> = captured.lines().collect();
    assert_eq!(actual_args, expected_args, "command: {command}");
}

#[cfg(unix)]
#[test]
fn build_doctor_and_pin_drift_quote_metacharacters_and_neutralize_controls() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "build_doctor_and_pin_drift_quote_metacharacters_and_neutralize_controls",
    ) {
        return;
    }

    let test = "build_doctor_and_pin_drift_quote_metacharacters_and_neutralize_controls";
    if !super::plugin_fixture::enter_isolated_child(module_path!(), test) {
        return;
    }
    let fixture = PluginFixture::new();
    let source = write_build_source(&fixture, true);
    let installed = install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("utf8 path"),
        &PluginAddOptions::default(),
    )
    .expect("install prebuilt plugin");

    let marker = fixture._root.path().join("build-pwned");
    let crafted_build_source = format!(
        "git+https://example.test/demo.git?x=$(touch {});'q'#{COMMIT}",
        marker.display()
    );
    let mut record = build_record(vec![PluginBuildOutputRecord {
        to: "bin/backend".to_string(),
        mode: 0o755,
        sha256: "0".repeat(64),
    }]);
    record.source = crafted_build_source.clone();
    attach_build(&fixture, &record);

    // 1. `build_rows`: modified build output renders POSIX-quoted upgrade command.
    let rows = plugin_doctor(fixture.reopen().host()).expect("doctor");
    let modified = rows
        .iter()
        .find(|row| row.plugin == "demo" && row.message.contains("was modified after its build"))
        .unwrap_or_else(|| panic!("expected modified-build row: {rows:?}"));
    assert_shell_command_passes_literal_args(
        fixture._root.path(),
        extract_backtick_command(&modified.message, "orbit plugin upgrade "),
        &[
            "plugin",
            "upgrade",
            "demo",
            &crafted_build_source,
            "--allow-build",
        ],
        &marker,
    );

    // 2. `build_rows` and `verify_build_record`: control/ESC bytes in stored build.source are
    // neutralized and presented separately from `<source>`.
    let mut esc_record = record.clone();
    esc_record.source = format!("git+https://example.test/demo.git?x=\x1b[31mpwn#{COMMIT}");
    attach_build(&fixture, &esc_record);
    let rows = plugin_doctor(fixture.reopen().host()).expect("doctor");
    let esc_row = rows
        .iter()
        .find(|row| row.plugin == "demo" && row.message.contains("was modified after its build"))
        .unwrap_or_else(|| panic!("expected modified-build row: {rows:?}"));
    assert!(
        !esc_row.message.contains('\x1b')
            && esc_row
                .message
                .contains("orbit plugin upgrade demo <source> --allow-build")
            && esc_row.message.contains("\\u{1b}[31mpwn"),
        "control bytes must be separated and escaped: {:?}",
        esc_row.message
    );

    // 3. `build_pin_drift`: drifted pin source quotes metacharacters and passes ordinary sources.
    std::fs::remove_file(Path::new(&installed.install_path).join("bin/backend")).ok();
    attach_build(&fixture, &build_record(Vec::new()));
    let other_commit = "f".repeat(40);
    let crafted_pin_source = format!(
        "git+https://example.test/demo.git?x=$(touch {});'q'#{other_commit}",
        marker.display()
    );
    write_pins(
        &fixture,
        &format!("  - name: demo\n    source: \"{crafted_pin_source}\"\n"),
    );
    let outcomes = sync_plugins(fixture.reopen().host(), false, &[]).expect("sync");
    assert_shell_command_passes_literal_args(
        fixture._root.path(),
        extract_backtick_command(&outcomes[0].message, "orbit plugin upgrade "),
        &[
            "plugin",
            "upgrade",
            "demo",
            &crafted_pin_source,
            "--allow-build",
        ],
        &marker,
    );
    let doctor_rows = plugin_doctor(fixture.reopen().host()).expect("doctor");
    let drift_row = doctor_rows
        .iter()
        .find(|row| {
            row.plugin == "demo" && row.message.contains("does not match the pinned commit")
        })
        .unwrap_or_else(|| panic!("expected pin-drift doctor row: {doctor_rows:?}"));
    assert_shell_command_passes_literal_args(
        fixture._root.path(),
        extract_backtick_command(&drift_row.message, "orbit plugin upgrade "),
        &[
            "plugin",
            "upgrade",
            "demo",
            &crafted_pin_source,
            "--allow-build",
        ],
        &marker,
    );

    let ordinary_pin_source = format!("git+https://example.test/demo.git#{other_commit}");
    write_pins(
        &fixture,
        &format!("  - name: demo\n    source: \"{ordinary_pin_source}\"\n"),
    );
    let outcomes = sync_plugins(fixture.reopen().host(), false, &[]).expect("sync");
    assert_shell_command_passes_literal_args(
        fixture._root.path(),
        extract_backtick_command(&outcomes[0].message, "orbit plugin upgrade "),
        &[
            "plugin",
            "upgrade",
            "demo",
            &ordinary_pin_source,
            "--allow-build",
        ],
        &marker,
    );

    // 4. `build_pin_drift` via pin file with ESC byte is rejected without raw ESC in output.
    write_pins(
        &fixture,
        &format!(
            "  - name: demo\n    source: \
             \"git+https://example.test/demo.git?x=\\u001b[31mpwn#{other_commit}\"\n"
        ),
    );
    let err = sync_plugins(fixture.reopen().host(), false, &[]).unwrap_err();
    assert!(!err.to_string().contains('\x1b'), "{err}");
    let doctor_rows = plugin_doctor(fixture.reopen().host()).expect("doctor");
    assert!(
        doctor_rows.iter().any(|row| row.plugin == "pin file"),
        "{doctor_rows:?}"
    );
    for row in &doctor_rows {
        assert!(!row.message.contains('\x1b'), "{row:?}");
    }
}

#[cfg(unix)]
#[test]
fn prepare_build_and_sync_consent_quote_metacharacters_and_neutralize_controls() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "prepare_build_and_sync_consent_quote_metacharacters_and_neutralize_controls",
    ) {
        return;
    }

    let test = "prepare_build_and_sync_consent_quote_metacharacters_and_neutralize_controls";
    if !super::plugin_fixture::enter_isolated_child(module_path!(), test)
        || !enter_fake_git_commit_child(test, BUILD_MANIFEST, &[])
    {
        return;
    }
    let fixture = PluginFixture::new();
    let marker = fixture._root.path().join("prepare-pwned");

    // 1. `sync_plugins` `PluginBuildConsentRequired`: quotes metacharacters in `pin.source`.
    let crafted_pin_source = format!(
        "git+https://example.test/demo.git?x=$(touch {});'q'#{COMMIT}",
        marker.display()
    );
    write_pins(
        &fixture,
        &format!("  - name: demo\n    source: \"{crafted_pin_source}\"\n"),
    );
    let outcomes = sync_plugins(fixture.runtime.host(), false, &[]).expect("sync");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, PluginStatus::Missing);
    assert_shell_command_passes_literal_args(
        fixture._root.path(),
        extract_backtick_command(&outcomes[0].message, "orbit plugin add "),
        &["plugin", "add", &crafted_pin_source, "--allow-build"],
        &marker,
    );

    // Ordinary `git+<url>#<commit>` pin renders a runnable command.
    let ordinary_pin_source = commit_source();
    write_pins(
        &fixture,
        &format!("  - name: demo\n    source: \"{ordinary_pin_source}\"\n"),
    );
    let outcomes = sync_plugins(fixture.runtime.host(), false, &[]).expect("sync");
    assert_shell_command_passes_literal_args(
        fixture._root.path(),
        extract_backtick_command(&outcomes[0].message, "orbit plugin add "),
        &["plugin", "add", &ordinary_pin_source, "--allow-build"],
        &marker,
    );

    // 2. `prepare_build`: SCP-style `git+` source preserves metacharacters without redacting,
    // and both `orbit plugin add` and `orbit plugin upgrade` consent commands must quote it.
    let crafted_scp_source = format!(
        "git+git@example.test:demo.git?x=$(touch {});'q'#{COMMIT}",
        marker.display()
    );
    let error = install_plugin(
        fixture.runtime.host(),
        &crafted_scp_source,
        &PluginAddOptions::default(),
    )
    .expect_err("build needs explicit consent");
    let OrbitError::PluginBuildConsentRequired(message) = error else {
        panic!("expected PluginBuildConsentRequired, got {error:?}");
    };
    let add_line = message
        .lines()
        .find(|line| line.trim_start().starts_with("orbit plugin add "))
        .unwrap_or_else(|| panic!("expected add consent line: {message}"))
        .trim();
    assert_shell_command_passes_literal_args(
        fixture._root.path(),
        add_line,
        &["plugin", "add", &crafted_scp_source, "--allow-build"],
        &marker,
    );
    assert_shell_command_passes_literal_args(
        fixture._root.path(),
        extract_backtick_command(&message, "orbit plugin upgrade "),
        &[
            "plugin",
            "upgrade",
            "demo",
            &crafted_scp_source,
            "--allow-build",
        ],
        &marker,
    );

    // 3. Control / ESC bytes in `orbit plugin add` source are rejected before running `git`
    // and never emit raw ESC bytes.
    let esc_source = format!("git+git@example.test:demo.git?x=\x1b[31mpwn#{COMMIT}");
    let esc_err = install_plugin(
        fixture.runtime.host(),
        &esc_source,
        &PluginAddOptions::default(),
    )
    .expect_err("ESC source must be rejected");
    assert!(
        !esc_err.to_string().contains('\x1b'),
        "consent/source error must not contain raw ESC: {esc_err}"
    );
}

/// Sync takes each row's status and diagnostic from the plugin loader, so an
/// enabled plugin whose installed files changed since its grant is reported
/// inactive with the loader's diagnostic rather than active.
#[test]
fn sync_reports_changed_installed_files_as_inactive_with_loader_diagnostic() {
    let test = "sync_reports_changed_installed_files_as_inactive_with_loader_diagnostic";
    if !crate::admission_audit::isolate(module_path!(), test) {
        return;
    }
    if !super::plugin_fixture::enter_isolated_child(module_path!(), test) {
        return;
    }
    let fixture = PluginFixture::new();
    let source = write_build_source(&fixture, true);
    let installed = install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("utf8 path"),
        &PluginAddOptions {
            enable: true,
            ..PluginAddOptions::default()
        },
    )
    .expect("install and enable plugin");
    write_pins(&fixture, "  - name: demo\n    enabled: true\n");

    let install_root = Path::new(&installed.install_path);
    let granted = orbit_tools::plugin::plugin_tree_digest(install_root).expect("granted digest");
    std::fs::write(
        install_root.join("bin/backend"),
        "#!/bin/sh\necho changed\n",
    )
    .expect("modify installed backend");
    let changed = orbit_tools::plugin::plugin_tree_digest(install_root).expect("changed digest");

    let shown = show_plugin(fixture.reopen().host(), "demo").expect("show");
    assert_eq!(shown.status, PluginStatus::Inactive);
    let loader_diagnostic = shown.diagnostic.expect("loader diagnostic");

    let outcomes = sync_plugins(fixture.reopen().host(), false, &[]).expect("sync");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].name, "demo");
    assert_eq!(outcomes[0].status, PluginStatus::Inactive, "{outcomes:?}");
    assert!(
        outcomes[0].message.contains(&loader_diagnostic)
            && outcomes[0].message.contains(&granted)
            && outcomes[0].message.contains(&changed),
        "sync must include the loader diagnostic: {outcomes:?}; expected: {loader_diagnostic}"
    );
}

// Related boundary scenarios share the isolated table fixture.
