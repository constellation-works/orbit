//! Browser-kit CLI reports, onboarding and install recovery in a disposable
//! HOME. Fixtures lay out the kit and stub external installer commands;
//! nothing here downloads packages or runs a real browser.

#[cfg(target_os = "linux")]
mod verification_errors {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use super::*;

    /// Refuse process creation only in this CLI child. Threads remain available
    /// for logging; clone3 falls back to clone so its flags can be inspected.
    fn deny_probe_spawn(command: &mut Command) {
        let instruction = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
        let deny = libc::SECCOMP_RET_ERRNO | libc::EACCES as u32;
        let mut filter = vec![instruction(0x20, 0, 0, 0)]; // seccomp_data.nr
        #[cfg(target_arch = "x86_64")]
        for syscall in [libc::SYS_fork, libc::SYS_vfork] {
            filter.push(instruction(0x15, 0, 1, syscall as u32));
            filter.push(instruction(0x06, 0, 0, deny));
        }
        filter.extend([
            instruction(0x15, 0, 1, libc::SYS_clone3 as u32),
            instruction(0x06, 0, 0, libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32),
            instruction(0x15, 1, 0, libc::SYS_clone as u32),
            instruction(0x06, 0, 0, libc::SECCOMP_RET_ALLOW),
            instruction(0x20, 0, 0, 16), // low word of clone's flags
            instruction(0x45, 1, 0, libc::CLONE_THREAD as u32),
            instruction(0x06, 0, 0, deny),
            instruction(0x06, 0, 0, libc::SECCOMP_RET_ALLOW),
        ]);
        // SAFETY: only libc syscalls run after fork, and the kernel copies the
        // owned filter synchronously. Restrictions affect only this child.
        unsafe {
            command.pre_exec(move || {
                let program = libc::sock_fprog {
                    len: filter.len() as u16,
                    filter: filter.as_ptr().cast_mut(),
                };
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                    || libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    /// A failed spawn must revoke an earlier pass through the real CLI, and a
    /// subsequent successful smoke probe must restore the worker handoff.
    #[test]
    fn probe_spawn_error_revokes_previous_pass_and_success_restores_it() {
        if crate::isolated_test::run_in_child(
            "browser_kit::verification_errors::probe_spawn_error_revokes_previous_pass_and_success_restores_it",
        ) {
            return;
        }
        let fixture = WorkCheckout::new();
        fs::create_dir_all(&fixture.work).unwrap();
        let root = write_kit(
            &fixture.home,
            &FixtureKit {
                version: PLAYWRIGHT_VERSION,
                browser_installed: true,
                verified_version: Some(PLAYWRIGHT_VERSION),
            },
        );
        let bin = fixture.work.join("bin");
        fs::create_dir(&bin).unwrap();
        let node = bin.join("node");
        fs::write(
            &node,
            "#!/bin/sh\n: > \"$ORBIT_BROWSER_KIT_SCREENSHOT\"\nprintf '{\"text\":\"kit ok\",\"version\":\"fixture\",\"pngjs\":\"7.0.0\",\"pixels_ok\":true}\\n'\n",
        )
        .unwrap();
        fs::set_permissions(&node, fs::Permissions::from_mode(0o755)).unwrap();
        let status = || {
            let output = orbit(&fixture)
                .args(["config", "browser-kit", "status", "--json"])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            json_stdout(&output)
        };
        assert_eq!(status()["verified"], true);
        assert_eq!(
            orbit_core::bootstrap::browser_kit::worker_env_for_home(&fixture.home).len(),
            WORKER_ENV_NAMES.len()
        );

        let mut denied = Command::new(assert_cmd::cargo::cargo_bin!("orbit"));
        test_env::clear_inherited_authority(|name| {
            denied.env_remove(name);
        });
        denied
            .current_dir(&fixture.work)
            .env("HOME", &fixture.home)
            .env("USERPROFILE", &fixture.home)
            .env("PATH", &bin)
            .env("RUST_LOG", "off")
            .env_remove("ORBIT_FORMAT")
            .args(["config", "browser-kit", "verify", "--json"]);
        deny_probe_spawn(&mut denied);
        let output = assert_cmd::Command::from_std(denied)
            .timeout(test_env::FIXTURE_STEP_DEADLINE)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains(&std::io::Error::from_raw_os_error(libc::EACCES).to_string()),
            "the original spawn diagnostic must survive: {output:?}"
        );
        assert!(
            root.join("verify").is_dir(),
            "verification reached the probe"
        );
        assert!(
            !root.join("orbit-kit.json").exists(),
            "failed probe kept a pass"
        );
        let failed = status();
        assert_eq!(failed["state"], "unverified", "{failed}");
        assert_eq!(failed["verified"], false, "{failed}");
        assert_eq!(failed["worker_env"], json!([]), "{failed}");
        assert!(orbit_core::bootstrap::browser_kit::worker_env_for_home(&fixture.home).is_empty());

        let output = orbit(&fixture)
            .env("PATH", &bin)
            .args(["config", "browser-kit", "verify", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(json_stdout(&output)["passed"], true);
        let record: Value =
            serde_json::from_slice(&fs::read(root.join("orbit-kit.json")).unwrap()).unwrap();
        assert_eq!(record["playwright_version"], PLAYWRIGHT_VERSION);
        assert_eq!(record["chromium_revision"], REVISION);
        assert_eq!(record["browser_version"], "fixture");
        let passed = status();
        assert_eq!(passed["state"], "verified", "{passed}");
        assert_eq!(passed["worker_env"], json!(WORKER_ENV_NAMES), "{passed}");
        assert_eq!(
            orbit_core::bootstrap::browser_kit::worker_env_for_home(&fixture.home).len(),
            WORKER_ENV_NAMES.len()
        );
    }
}

#[cfg(target_os = "linux")]
mod library_recovery {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn executable(bin: &Path, name: &str, body: &str) {
        let path = bin.join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Real CLI installs with deterministic package-manager and Node stand-ins:
    /// cached downloads survive interruption/failure and only extracted packages
    /// enter the report. No network, system package manager or browser is run.
    #[test]
    fn install_recovers_cached_archives_and_reports_successful_extractions() {
        if crate::isolated_test::run_in_child(
            "browser_kit::library_recovery::install_recovers_cached_archives_and_reports_successful_extractions",
        ) {
            return;
        }
        let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
        if !release.lines().any(|line| {
            line.split_once('=').is_some_and(|(key, value)| {
                matches!(key, "ID" | "ID_LIKE")
                    && value
                        .trim_matches(['\"', '\''])
                        .split_whitespace()
                        .any(|id| matches!(id, "debian" | "ubuntu"))
            })
        }) {
            #[allow(
                clippy::print_stderr,
                reason = "the test gate must see when this host lacks the Debian/Ubuntu install path"
            )]
            {
                eprintln!("SKIP: no-root browser-kit package recovery requires Debian or Ubuntu");
            }
            return;
        }

        for case in [
            "cached",
            "failed-extraction",
            "fresh",
            "unavailable",
            "missing-browser",
        ] {
            let fixture = WorkCheckout::new();
            fs::create_dir_all(&fixture.work).unwrap();
            let root = write_kit(
                &fixture.home,
                &FixtureKit {
                    version: PLAYWRIGHT_VERSION,
                    browser_installed: true,
                    verified_version: None,
                },
            );
            let layout = KitLayout::for_home(&fixture.home);
            let shell = layout.browsers().join(format!(
                "chromium_headless_shell-{REVISION}/chrome-headless-shell-linux64"
            ));
            fs::create_dir_all(&shell).unwrap();
            write_headless_shell(&shell.join("chrome-headless-shell"));
            if case == "missing-browser" {
                fs::remove_file(shell.join("chrome-headless-shell")).unwrap();
                fs::remove_file(layout.browsers().join(format!(
                    "chromium_headless_shell-{REVISION}/chrome-headless-shell"
                )))
                .unwrap();
            }
            fs::create_dir_all(layout.debs()).unwrap();
            let archive = layout.debs().join("libneeded_1_amd64.deb");
            if case == "cached" {
                fs::write(&archive, "cached package\n").unwrap();
            }
            let unrelated = layout.debs().join("libunrelated_1_amd64.deb");
            fs::write(&unrelated, "unrelated cache\n").unwrap();
            let bin = fixture.work.join("bin");
            fs::create_dir(&bin).unwrap();
            executable(
                &bin,
                "node",
                r#"
case "$2" in
  install) [ "$5" = --force ] || exit 93
      echo browser >> "$KIT_TEST_ROOT/calls"
      : > "$PLAYWRIGHT_BROWSERS_PATH/chromium_headless_shell-1248/chrome-headless-shell"
      chmod 755 "$PLAYWRIGHT_BROWSERS_PATH/chromium_headless_shell-1248/chrome-headless-shell" ;;
  install-deps) printf 'Missing system dependencies (1):\n  libneeded\n' ;;
  -e) : > "$ORBIT_BROWSER_KIT_SCREENSHOT"
      printf '{"text":"kit ok","version":"fixture","pngjs":"7.0.0","pixels_ok":true}\n' ;;
  *) exit 90 ;;
esac"#,
            );
            executable(
                &bin,
                "apt-get",
                r#"
if [ "$1" = download ] && [ "${2:-}" = --print-uris ]; then
  [ "${3:-}" = libneeded ]
  printf '%s\n' "'http://fixture.invalid/libneeded_1_amd64.deb' libneeded_1_amd64.deb 1 MD5Sum:00"
  exit 0
fi
[ "$1" = download ] && [ "$2" = libneeded ]
echo download >> "$KIT_TEST_ROOT/calls"
[ "$KIT_TEST_CASE" != unavailable ] || exit 1
[ -f libneeded_1_amd64.deb ] || printf 'cached package\n' > libneeded_1_amd64.deb"#,
            );
            executable(
                &bin,
                "dpkg-deb",
                r#"
[ "$1" = -x ]
case "$2" in */libneeded_1_amd64.deb) ;; *) exit 91 ;; esac
echo extract >> "$KIT_TEST_ROOT/calls"
if [ "$KIT_TEST_FAIL" = 1 ]; then echo 'fixture extraction failed' >&2; exit 1; fi
mkdir -p "$3/usr/lib/x86_64-linux-gnu"
: > "$3/usr/lib/x86_64-linux-gnu/libneeded.so""#,
            );
            executable(
                &bin,
                "ldd",
                r#"
case ":${LD_LIBRARY_PATH:-}:" in
  *":$KIT_TEST_ROOT/root/usr/lib/x86_64-linux-gnu:"*)
    [ ! -f "$KIT_TEST_ROOT/root/usr/lib/x86_64-linux-gnu/libneeded.so" ] || exit 0 ;;
esac
echo 'libneeded.so => not found'"#,
            );
            executable(&bin, "fc-list", "echo fixture-font");
            executable(&bin, "dpkg-query", "exit 1");
            for name in ["npm", "sudo", "apt-cache"] {
                executable(
                    &bin,
                    name,
                    "echo unexpected >> \"$KIT_TEST_ROOT/calls\"; exit 92",
                );
            }
            let install = |fail: bool| {
                orbit(&fixture)
                    .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                    .env("KIT_TEST_ROOT", &root)
                    .env("KIT_TEST_CASE", case)
                    .env("KIT_TEST_FAIL", if fail { "1" } else { "0" })
                    .args(["config", "browser-kit", "install", "--json"])
                    .output()
                    .unwrap()
            };
            if case == "failed-extraction" {
                let failed = install(true);
                assert!(!failed.status.success(), "{case}: {failed:?}");
                assert!(
                    String::from_utf8_lossy(&failed.stderr).contains("fixture extraction failed"),
                    "{failed:?}"
                );
                assert!(!layout.verification_file().exists());
                assert!(
                    failed.stdout.is_empty(),
                    "failed extraction emits an error, not an install report: {failed:?}"
                );
                assert_eq!(fs::read_to_string(&archive).unwrap(), "cached package\n");
            }
            let output = install(false);
            let report = json_stdout(&output);
            if case == "unavailable" {
                assert!(!output.status.success(), "{case}: {output:?}");
                assert_eq!(report["libraries"]["unpacked_packages"], json!([]));
                assert_eq!(report["libraries"]["unresolved"], json!(["libneeded.so"]));
                assert_eq!(report["verification"], Value::Null);
            } else {
                assert!(output.status.success(), "{case}: {output:?}");
                assert_eq!(
                    report["libraries"]["unpacked_packages"],
                    json!(["libneeded"])
                );
                assert_eq!(report["libraries"]["unresolved"], json!([]));
                assert_eq!(report["status"]["verified"], true);
                assert_eq!(fs::read_to_string(&archive).unwrap(), "cached package\n");
                let calls = fs::read_to_string(root.join("calls")).unwrap();
                let expected = if case == "missing-browser" {
                    "browser\ndownload\nextract\n"
                } else if case == "failed-extraction" {
                    "download\nextract\ndownload\nextract\n"
                } else {
                    "download\nextract\n"
                };
                assert_eq!(calls, expected, "{case}");
                let adopted = install(false);
                assert!(adopted.status.success(), "{case}: {adopted:?}");
                assert_eq!(
                    json_stdout(&adopted)["libraries"]["unpacked_packages"],
                    json!([])
                );
                assert_eq!(
                    fs::read_to_string(root.join("calls")).unwrap(),
                    calls,
                    "ready kits skip package work"
                );
            }
            assert_eq!(fs::read_to_string(&unrelated).unwrap(), "unrelated cache\n");
            assert_eq!(
                fs::read_to_string(root.join("env.sh")).unwrap(),
                "# written by the operator\n"
            );
        }
    }

    /// A stale cached archive shares the selected package name. Install must
    /// unpack apt's current version only: a valid leftover must not replace
    /// that payload, and a corrupt leftover must not abort it.
    #[test]
    fn install_unpacks_the_selected_archive_not_a_stale_cached_version() {
        if crate::isolated_test::run_in_child(
            "browser_kit::library_recovery::install_unpacks_the_selected_archive_not_a_stale_cached_version",
        ) {
            return;
        }
        let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
        if !release.lines().any(|line| {
            line.split_once('=').is_some_and(|(key, value)| {
                matches!(key, "ID" | "ID_LIKE")
                    && value
                        .trim_matches(['\"', '\''])
                        .split_whitespace()
                        .any(|id| matches!(id, "debian" | "ubuntu"))
            })
        }) {
            #[allow(
                clippy::print_stderr,
                reason = "the test gate must see when this host lacks the Debian/Ubuntu install path"
            )]
            {
                eprintln!("SKIP: no-root browser-kit package recovery requires Debian or Ubuntu");
            }
            return;
        }

        for case in ["stale-valid", "corrupt-stale"] {
            let fixture = WorkCheckout::new();
            fs::create_dir_all(&fixture.work).unwrap();
            let root = write_kit(
                &fixture.home,
                &FixtureKit {
                    version: PLAYWRIGHT_VERSION,
                    browser_installed: true,
                    verified_version: None,
                },
            );
            let layout = KitLayout::for_home(&fixture.home);
            let shell = layout.browsers().join(format!(
                "chromium_headless_shell-{REVISION}/chrome-headless-shell-linux64"
            ));
            fs::create_dir_all(&shell).unwrap();
            write_headless_shell(&shell.join("chrome-headless-shell"));
            fs::create_dir_all(layout.debs()).unwrap();
            let stale = layout.debs().join("libneeded_1.9_amd64.deb");
            let stale_bytes = if case == "corrupt-stale" {
                "not a deb\n"
            } else {
                "stale 1.9\n"
            };
            fs::write(&stale, stale_bytes).unwrap();
            let selected = layout.debs().join("libneeded_1.10_amd64.deb");
            let unrelated = layout.debs().join("libunrelated_1_amd64.deb");
            fs::write(&unrelated, "unrelated cache\n").unwrap();
            let bin = fixture.work.join("bin");
            fs::create_dir(&bin).unwrap();
            executable(
                &bin,
                "node",
                r#"
case "$2" in
  install-deps) printf 'Missing system dependencies (1):\n  libneeded\n' ;;
  -e) : > "$ORBIT_BROWSER_KIT_SCREENSHOT"
      printf '{"text":"kit ok","version":"fixture","pngjs":"7.0.0","pixels_ok":true}\n' ;;
  *) exit 90 ;;
esac"#,
            );
            executable(
                &bin,
                "apt-get",
                r#"
if [ "$1" = download ] && [ "${2:-}" = --print-uris ]; then
  [ "${3:-}" = libneeded ]
  printf '%s\n' "'http://fixture.invalid/libneeded_1.10_amd64.deb' libneeded_1.10_amd64.deb 1 MD5Sum:00"
  exit 0
fi
[ "$1" = download ] && [ "$2" = libneeded ]
echo download >> "$KIT_TEST_ROOT/calls"
[ -f libneeded_1.10_amd64.deb ] || printf 'selected 1.10\n' > libneeded_1.10_amd64.deb"#,
            );
            executable(
                &bin,
                "dpkg-deb",
                r#"
[ "$1" = -x ]
base=$(basename "$2")
echo "extract $base" >> "$KIT_TEST_ROOT/calls"
case "$base" in
  libneeded_1.10_amd64.deb)
    mkdir -p "$3/usr/lib/x86_64-linux-gnu"
    printf '1.10\n' > "$3/usr/lib/x86_64-linux-gnu/libneeded.so"
    ;;
  libneeded_1.9_amd64.deb)
    if [ "$KIT_TEST_CASE" = corrupt-stale ]; then
      echo 'corrupt stale archive' >&2
      exit 1
    fi
    mkdir -p "$3/usr/lib/x86_64-linux-gnu"
    printf '1.9\n' > "$3/usr/lib/x86_64-linux-gnu/libneeded.so"
    ;;
  *) echo "unexpected archive $base" >&2; exit 91 ;;
esac"#,
            );
            executable(
                &bin,
                "ldd",
                r#"
case ":${LD_LIBRARY_PATH:-}:" in
  *":$KIT_TEST_ROOT/root/usr/lib/x86_64-linux-gnu:"*)
    [ ! -f "$KIT_TEST_ROOT/root/usr/lib/x86_64-linux-gnu/libneeded.so" ] || exit 0 ;;
esac
echo 'libneeded.so => not found'"#,
            );
            executable(&bin, "fc-list", "echo fixture-font");
            executable(&bin, "dpkg-query", "exit 1");
            for name in ["npm", "sudo", "apt-cache"] {
                executable(
                    &bin,
                    name,
                    "echo unexpected >> \"$KIT_TEST_ROOT/calls\"; exit 92",
                );
            }
            let output = orbit(&fixture)
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .env("KIT_TEST_ROOT", &root)
                .env("KIT_TEST_CASE", case)
                .args(["config", "browser-kit", "install", "--json"])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{case}: stale archive aborted or the install failed: {output:?}"
            );
            let report = json_stdout(&output);
            assert_eq!(
                report["libraries"]["unpacked_packages"],
                json!(["libneeded"]),
                "{case}"
            );
            assert_eq!(report["libraries"]["unresolved"], json!([]), "{case}");
            assert_eq!(report["status"]["verified"], true, "{case}: {report}");
            let payload = layout
                .unpacked_root()
                .join("usr/lib/x86_64-linux-gnu/libneeded.so");
            assert_eq!(fs::read_to_string(&payload).unwrap(), "1.10\n", "{case}");
            assert_eq!(
                fs::read_to_string(root.join("calls")).unwrap(),
                "download\nextract libneeded_1.10_amd64.deb\n",
                "{case}"
            );
            assert_eq!(fs::read_to_string(&stale).unwrap(), stale_bytes, "{case}");
            assert_eq!(
                fs::read_to_string(&selected).unwrap(),
                "selected 1.10\n",
                "{case}"
            );
            assert_eq!(fs::read_to_string(&unrelated).unwrap(), "unrelated cache\n");
            assert!(
                !String::from_utf8_lossy(&output.stderr).contains("corrupt stale archive"),
                "{case}: {output:?}"
            );
        }
    }
}

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use orbit_core::bootstrap::browser_kit::{
    KitLayout, PIXEL_HELPER_VERSION, PLAYWRIGHT_VERSION, WORKER_ENV_NAMES,
};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use crate::git_repo::WorkCheckout;

const REVISION: &str = "1248";

/// A kit on disk: the installed Playwright version, whether its browser
/// revision is downloaded, and the version a passing `verify` recorded.
struct FixtureKit {
    version: &'static str,
    browser_installed: bool,
    verified_version: Option<&'static str>,
}

fn write_kit(home: &Path, kit: &FixtureKit) -> PathBuf {
    let layout = KitLayout::for_home(home);
    let root = layout.root().to_path_buf();
    let package = root.join("kit/node_modules/playwright");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        package.join("package.json"),
        json!({ "name": "playwright", "version": kit.version }).to_string(),
    )
    .unwrap();
    fs::write(package.join("index.mjs"), "export {};\n").unwrap();
    let pixel_helper = root.join("kit/node_modules/pngjs");
    fs::create_dir_all(&pixel_helper).unwrap();
    fs::write(
        pixel_helper.join("package.json"),
        json!({ "name": "pngjs", "version": PIXEL_HELPER_VERSION }).to_string(),
    )
    .unwrap();
    let core = root.join("kit/node_modules/playwright-core");
    fs::create_dir_all(&core).unwrap();
    fs::write(
        core.join("browsers.json"),
        json!({ "browsers": [{ "name": "chromium-headless-shell", "revision": REVISION }] })
            .to_string(),
    )
    .unwrap();
    let browsers = root.join("browsers");
    fs::create_dir_all(&browsers).unwrap();
    if kit.browser_installed {
        let shell = browsers.join(format!("chromium_headless_shell-{REVISION}"));
        fs::create_dir_all(&shell).unwrap();
        fs::write(shell.join("INSTALLATION_COMPLETE"), "").unwrap();
        write_headless_shell(&shell.join("chrome-headless-shell"));
    }
    fs::write(root.join("env.sh"), "# written by the operator\n").unwrap();
    if let Some(version) = kit.verified_version {
        fs::write(
            root.join("orbit-kit.json"),
            json!({
                "schema_version": 1,
                "playwright_version": version,
                "chromium_revision": REVISION,
                "browser_version": "156.0.8078.4",
                "pixel_helper_version": PIXEL_HELPER_VERSION,
                "verified_at": "2026-10-18T00:00:00Z",
            })
            .to_string(),
        )
        .unwrap();
    }
    root
}

/// A stand-in headless shell a worker could launch: a regular file with its
/// execute bits set, as the installer leaves it.
fn write_headless_shell(path: &Path) {
    fs::write(path, "fixture").unwrap();
    set_mode(path, 0o755);
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(not(unix))]
fn set_mode(_: &Path, _: u32) {}

fn orbit(fixture: &WorkCheckout) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(&fixture.work)
        .env("HOME", &fixture.home)
        .env("USERPROFILE", &fixture.home)
        .env_remove("ORBIT_FORMAT")
        .env("RUST_LOG", "off");
    command
}

fn json_stdout(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("JSON stdout: {error}; {output:?}"))
}

fn doctor_row(fixture: &WorkCheckout) -> Value {
    // Doctor audits stores a writable command created; it never creates them.
    orbit(fixture).args(["task", "list"]).output().unwrap();
    let output = orbit(fixture).args(["doctor", "--json"]).output().unwrap();
    let rows = json_stdout(&output);
    rows.as_array()
        .and_then(|rows| rows.iter().find(|row| row["check"] == "browser-kit"))
        .cloned()
        .unwrap_or_else(|| panic!("browser-kit doctor row: {rows}"))
}

/// A stale pass and installation marker cannot admit a missing browser.
#[test]
fn missing_executable_invalidates_a_recorded_pass() {
    let fixture = WorkCheckout::new();
    fs::create_dir_all(&fixture.work).unwrap();
    let root = write_kit(
        &fixture.home,
        &FixtureKit {
            version: PLAYWRIGHT_VERSION,
            browser_installed: true,
            verified_version: Some(PLAYWRIGHT_VERSION),
        },
    );
    fs::remove_file(root.join(format!(
        "browsers/chromium_headless_shell-{REVISION}/chrome-headless-shell"
    )))
    .unwrap();
    let layout = KitLayout::for_home(&fixture.home);
    let inspection = orbit_core::bootstrap::browser_kit::KitInspection::inspect(&layout);
    assert!(inspection.browser_installed);
    assert!(!inspection.is_verified());
    assert!(inspection.worker_env(&layout).is_empty());
    let output = orbit(&fixture)
        .args(["config", "browser-kit", "status", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let status = json_stdout(&output);
    assert_eq!(status["state"], "incomplete");
    assert_eq!(status["verified"], false);
    assert_eq!(status["worker_env"], json!([]));
    assert!(
        status["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|problem| problem["fix"] == "orbit config browser-kit install")
    );
    assert_eq!(doctor_row(&fixture)["status"], "warning");
}

/// A recorded pass cannot admit a shell that lost its execute bits: status,
/// worker exports and doctor drop it, and restoring them restores the kit.
#[cfg(unix)]
#[test]
fn a_non_executable_shell_invalidates_a_recorded_pass() {
    let fixture = WorkCheckout::new();
    fs::create_dir_all(&fixture.work).unwrap();
    let root = write_kit(
        &fixture.home,
        &FixtureKit {
            version: PLAYWRIGHT_VERSION,
            browser_installed: true,
            verified_version: Some(PLAYWRIGHT_VERSION),
        },
    );
    let shell = root.join(format!(
        "browsers/chromium_headless_shell-{REVISION}/chrome-headless-shell"
    ));
    let layout = KitLayout::for_home(&fixture.home);
    let status = || {
        let output = orbit(&fixture)
            .args(["config", "browser-kit", "status", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        json_stdout(&output)
    };
    let healthy = orbit_core::bootstrap::browser_kit::KitInspection::inspect(&layout);
    assert!(healthy.is_verified(), "an executable shell passes");
    assert_eq!(healthy.worker_env(&layout).len(), WORKER_ENV_NAMES.len());
    assert_eq!(status()["verified"], true);

    // Root may execute a file with any execute bit, so use none for that case.
    // SAFETY: geteuid has no preconditions and cannot fail.
    let denied_mode = if unsafe { libc::geteuid() } == 0 {
        0o000
    } else {
        0o001
    };
    set_mode(&shell, denied_mode);
    let inspection = orbit_core::bootstrap::browser_kit::KitInspection::inspect(&layout);
    assert!(inspection.browser_installed);
    assert_eq!(inspection.executable, None);
    assert!(!inspection.is_verified());
    assert!(inspection.worker_env(&layout).is_empty());
    assert!(orbit_core::bootstrap::browser_kit::worker_env_for_home(&fixture.home).is_empty());
    let report = status();
    assert_eq!(report["verified"], false);
    assert_eq!(report["worker_env"], json!([]));
    assert_eq!(doctor_row(&fixture)["status"], "warning");

    set_mode(&shell, 0o755);
    assert_eq!(status()["verified"], true);
}

/// Each kit state reaches `status` and `doctor` with the command that fixes
/// it, and only a kit verified at its installed version is handed to workers.
#[test]
fn status_and_doctor_report_each_kit_state_with_its_fix() {
    struct Case {
        name: &'static str,
        kit: Option<FixtureKit>,
        state: &'static str,
        fixes: &'static [&'static str],
        doctor: &'static str,
    }
    let cases = [
        Case {
            name: "absent",
            kit: None,
            state: "not_installed",
            fixes: &[],
            doctor: "info",
        },
        Case {
            name: "pinned and verified",
            kit: Some(FixtureKit {
                version: PLAYWRIGHT_VERSION,
                browser_installed: true,
                verified_version: Some(PLAYWRIGHT_VERSION),
            }),
            state: "verified",
            fixes: &[],
            doctor: "ok",
        },
        Case {
            name: "pinned, never verified",
            kit: Some(FixtureKit {
                version: PLAYWRIGHT_VERSION,
                browser_installed: true,
                verified_version: None,
            }),
            state: "unverified",
            fixes: &["orbit config browser-kit verify"],
            doctor: "warning",
        },
        Case {
            name: "mismatched version, verification from the old version",
            kit: Some(FixtureKit {
                version: "1.0.0",
                browser_installed: true,
                verified_version: Some(PLAYWRIGHT_VERSION),
            }),
            state: "unverified",
            fixes: &["orbit config browser-kit install"],
            doctor: "warning",
        },
        Case {
            name: "missing browser revision",
            kit: Some(FixtureKit {
                version: PLAYWRIGHT_VERSION,
                browser_installed: false,
                verified_version: Some(PLAYWRIGHT_VERSION),
            }),
            state: "incomplete",
            fixes: &["orbit config browser-kit install"],
            doctor: "warning",
        },
    ];
    for case in cases {
        let name = case.name;
        let fixture = WorkCheckout::new();
        fs::create_dir_all(&fixture.work).unwrap();
        if let Some(kit) = &case.kit {
            write_kit(&fixture.home, kit);
        }

        let output = orbit(&fixture)
            .args(["config", "browser-kit", "status", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{name}: {output:?}");
        let status = json_stdout(&output);
        assert_eq!(status["state"], case.state, "{name}: {status}");
        let verified = case.state == "verified";
        assert_eq!(status["verified"], verified, "{name}: {status}");
        let worker_env: Vec<&str> = if verified {
            WORKER_ENV_NAMES.to_vec()
        } else {
            Vec::new()
        };
        assert_eq!(status["worker_env"], json!(worker_env), "{name}: {status}");
        let problems = status["problems"].as_array().expect("problems");
        assert_eq!(
            problems.is_empty(),
            case.fixes.is_empty(),
            "{name}: {status}"
        );
        for fix in case.fixes {
            assert!(
                problems
                    .iter()
                    .any(|problem| problem["fix"].as_str().is_some_and(|f| f.starts_with(fix))),
                "{name}: expected the fix `{fix}`: {status}"
            );
        }

        let row = doctor_row(&fixture);
        assert_eq!(row["status"], case.doctor, "{name}: {row}");
        let remediation = row["remediation"].as_str().unwrap_or_default();
        if case.kit.is_none() {
            assert!(
                remediation.contains("orbit config browser-kit install"),
                "{name}: {row}"
            );
        }
        for fix in case.fixes {
            assert!(remediation.contains(fix), "{name}: {row}");
        }
    }
}

/// The install, verify and remove steps refuse to run inside a worker, before
/// touching the kit or the network.
#[test]
fn kit_changes_are_refused_inside_a_worker() {
    let fixture = WorkCheckout::new();
    fs::create_dir_all(&fixture.work).unwrap();
    let root = write_kit(
        &fixture.home,
        &FixtureKit {
            version: PLAYWRIGHT_VERSION,
            browser_installed: true,
            verified_version: None,
        },
    );
    for args in [
        &["config", "browser-kit", "install"][..],
        &["config", "browser-kit", "verify"],
        &["config", "browser-kit", "remove", "--confirm"],
    ] {
        let output = orbit(&fixture)
            .env("ORBIT_WORKER_CONTEXT_REQUIRED", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("never inside a worker"),
            "{args:?}: {output:?}"
        );
    }
    assert!(root.join("env.sh").is_file(), "the kit is untouched");
    assert!(
        !root.join("orbit-kit.json").exists(),
        "nothing was verified"
    );
}

/// Onboarding a repository with a web UI offers the kit but, with no
/// terminal and no `--install-browser-kit`, installs nothing; a verified kit
/// is reported ready.
#[test]
fn workspace_init_offers_the_kit_for_a_web_ui_without_installing_it() {
    if crate::isolated_test::run_in_child(
        "browser_kit::workspace_init_offers_the_kit_for_a_web_ui_without_installing_it",
    ) {
        return;
    }
    let init = |fixture: &WorkCheckout| {
        let output = orbit(fixture)
            .args(["workspace", "init", "--name", "kit-offer", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        json_stdout(&output)["browser_kit"].clone()
    };

    let plain = WorkCheckout::new();
    crate::git_repo::init(&plain.work);
    assert_eq!(init(&plain)["status"], "no_web_ui");

    let web = WorkCheckout::new();
    crate::git_repo::init(&web.work);
    fs::create_dir_all(web.work.join("site")).unwrap();
    fs::write(web.work.join("site/index.html"), "<h1>hi</h1>\n").unwrap();
    let offer = init(&web);
    assert_eq!(offer["status"], "offered", "{offer}");
    assert_eq!(offer["web_ui"], "site/index.html", "{offer}");
    assert_eq!(offer["next"], "orbit config browser-kit install", "{offer}");
    assert!(
        !KitLayout::for_home(&web.home).root().exists(),
        "init installed a kit nobody asked for"
    );

    let ready = WorkCheckout::new();
    crate::git_repo::init(&ready.work);
    fs::write(
        ready.work.join("package.json"),
        json!({ "name": "web-app", "dependencies": { "react": "^18.0.0" } }).to_string(),
    )
    .unwrap();
    write_kit(
        &ready.home,
        &FixtureKit {
            version: PLAYWRIGHT_VERSION,
            browser_installed: true,
            verified_version: Some(PLAYWRIGHT_VERSION),
        },
    );
    let kit = init(&ready);
    assert_eq!(kit["status"], "ready", "{kit}");
    assert_eq!(kit["web_ui"], "package.json", "{kit}");
}

/// Plain CLI, library and backend `package.json` files do not trigger the
/// browser-kit offer; frontend dependencies and HTML files still do.
#[test]
fn web_ui_marker_ignores_cli_and_library_package_json() {
    use orbit_core::app::host::browser_kit::web_ui_marker;

    let temp = tempfile::tempdir().unwrap();
    let check = |name: &str, package_json: &str, html: Option<&str>, expected: Option<&str>| {
        let dir = temp.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("package.json"), package_json).unwrap();
        if let Some(rel) = html {
            let path = dir.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "<h1>hi</h1>\n").unwrap();
        }
        assert_eq!(
            web_ui_marker(&dir).as_deref(),
            expected,
            "case {name}: {package_json}"
        );
    };

    check(
        "cli-only",
        r#"{"name":"my-cli","bin":{"my-cli":"index.js"}}"#,
        None,
        None,
    );
    check(
        "node-library",
        r#"{
            "name":"my-lib",
            "main":"dist/index.js",
            "exports":{".":"./dist/index.js"},
            "dependencies":{"commander":"^12.0.0","express":"^5.0.0"},
            "devDependencies":{"typescript":"^5.0.0","esbuild":"^0.25.0","vitest":"^3.0.0","@types/react":"^18.0.0"},
            "peerDependencies":{"react":">=18"}
        }"#,
        None,
        None,
    );
    check("empty-object", "{}", None, None);
    check("invalid-json", "{not json", None, None);
    check("oversized", &"x".repeat(1024 * 1024 + 1), None, None);
    check(
        "cli-with-html-fallback",
        r#"{"name":"my-cli","bin":{"my-cli":"index.js"}}"#,
        Some("site/index.html"),
        Some("site/index.html"),
    );
    check(
        "react-dependency",
        r#"{"name":"app","dependencies":{"react":"^18.0.0"}}"#,
        None,
        Some("package.json"),
    );
    check(
        "vite-dev-dependency",
        r#"{"name":"app","devDependencies":{"vite":"^6.0.0"}}"#,
        None,
        Some("package.json"),
    );
    check(
        "scoped-framework",
        r#"{"name":"app","devDependencies":{"@sveltejs/kit":"^2.0.0"}}"#,
        None,
        Some("package.json"),
    );
    check(
        "qwik-prefix",
        r#"{"name":"app","dependencies":{"@builder.io/qwik":"^1.0.0"}}"#,
        None,
        Some("package.json"),
    );
    check(
        "bin-plus-react-dom",
        r#"{"name":"fullstack","bin":{"fs":"cli.js"},"dependencies":{"react-dom":"^18.0.0"}}"#,
        None,
        Some("package.json"),
    );
}

/// CLI-only `package.json` reports `no_web_ui`, and a web-UI repository never
/// hangs when `orbit workspace init` runs with closed stdin, an open silent
/// stdin pipe, or `--non-interactive`.
#[test]
fn workspace_init_skips_cli_package_json_and_never_hangs_on_non_interactive_stdin() {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    if crate::isolated_test::run_in_child(
        "browser_kit::workspace_init_skips_cli_package_json_and_never_hangs_on_non_interactive_stdin",
    ) {
        return;
    }

    let run_bounded = |fixture: &WorkCheckout, extra_args: &[&str], open_silent_stdin: bool| {
        let mut command = Command::new(assert_cmd::cargo::cargo_bin!("orbit"));
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&fixture.work)
            .env("HOME", &fixture.home)
            .env("USERPROFILE", &fixture.home)
            .env_remove("ORBIT_FORMAT")
            .env("RUST_LOG", "off")
            .args([
                "workspace",
                "init",
                "--name",
                "kit-non-interactive",
                "--json",
            ])
            .args(extra_args)
            .stdin(if open_silent_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let held_stdin = child.stdin.take();
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if start.elapsed() >= test_env::FIXTURE_STEP_DEADLINE {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "orbit workspace init hung with args={extra_args:?} open_silent_stdin={open_silent_stdin}"
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        drop(held_stdin);
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut stdout)
            .unwrap();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_end(&mut stderr)
            .unwrap();
        assert!(
            status.success(),
            "args={extra_args:?} open_silent_stdin={open_silent_stdin}: status={status:?} stdout={} stderr={}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr),
        );
        serde_json::from_slice::<Value>(&stdout).unwrap()["browser_kit"].clone()
    };

    let cli = WorkCheckout::new();
    crate::git_repo::init(&cli.work);
    fs::write(
        cli.work.join("package.json"),
        r#"{"name":"my-cli","bin":{"my-cli":"index.js"}}"#,
    )
    .unwrap();
    let cli_outcome = run_bounded(&cli, &[], false);
    assert_eq!(cli_outcome["status"], "no_web_ui", "{cli_outcome}");
    assert!(!KitLayout::for_home(&cli.home).root().exists());

    for (label, extra_args, open_silent_stdin) in [
        ("closed-stdin", &[][..], false),
        ("open-silent-pipe", &[][..], true),
        ("non-interactive-flag", &["--non-interactive"][..], true),
    ] {
        let web = WorkCheckout::new();
        crate::git_repo::init(&web.work);
        fs::write(
            web.work.join("package.json"),
            r#"{"name":"web-app","dependencies":{"react":"^18.0.0"}}"#,
        )
        .unwrap();
        let outcome = run_bounded(&web, extra_args, open_silent_stdin);
        assert_eq!(outcome["status"], "offered", "{label}: {outcome}");
        assert_eq!(outcome["web_ui"], "package.json", "{label}: {outcome}");
        assert_eq!(
            outcome["next"], "orbit config browser-kit install",
            "{label}: {outcome}"
        );
        assert!(
            !KitLayout::for_home(&web.home).root().exists(),
            "{label}: init installed a kit nobody asked for"
        );
    }
}
