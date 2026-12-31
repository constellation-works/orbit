#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
#[cfg(target_os = "linux")]
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

use crate::git_repo::SeededRepo;

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    repo: PathBuf,
    root: PathBuf,
}

impl Fixture {
    fn initialized() -> Self {
        let temp = tempdir().expect("tempdir");
        let home = temp.path().join("empty-home");
        let repo = temp.path().join("repo");
        let root = temp.path().join("custom-root");
        fs::create_dir_all(&home).expect("create empty home");
        fs::create_dir_all(&repo).expect("create repo");
        SeededRepo::new(&repo).readme("# sweep root test\n").build();

        let root_arg = root.to_string_lossy().into_owned();
        run_success(
            &repo,
            &home,
            &[
                "--root",
                &root_arg,
                "init",
                "--non-interactive",
                "--machine-name",
                "sweep-root-host",
                "--task-prefix",
                "SR",
            ],
            None,
        );
        run_success(
            &repo,
            &home,
            &[
                "--root",
                &root_arg,
                "workspace",
                "init",
                "--name",
                "sweep-root",
            ],
            None,
        );
        assert_home_empty(&home);

        Self {
            _temp: temp,
            home,
            repo,
            root,
        }
    }
}

fn sweep_honors_explicit_root_over_uninitialized_home() {
    let fixture = Fixture::initialized();
    let root_arg = fixture.root.to_string_lossy().into_owned();

    let outcome = run_json(
        &fixture.repo,
        &fixture.home,
        &[
            "clock",
            "tick",
            "--root",
            &root_arg,
            "--dry-run",
            "--format",
            "json",
        ],
        None,
    );

    assert_sweep_used_custom_root(&outcome);
    assert_home_empty(&fixture.home);
}

fn sweep_honors_orbit_root_over_uninitialized_home() {
    let fixture = Fixture::initialized();

    let outcome = run_json(
        &fixture.repo,
        &fixture.home,
        &["clock", "tick", "--dry-run", "--format", "json"],
        Some(&fixture.root),
    );

    assert_sweep_used_custom_root(&outcome);
    assert_home_empty(&fixture.home);
}

fn sweep_alias_and_clock_tick_have_identical_json_output() {
    let fixture = Fixture::initialized();
    let root_arg = fixture.root.to_string_lossy().into_owned();
    let shared = ["--root", root_arg.as_str(), "--dry-run", "--format", "json"];

    let sweep = run_json(
        &fixture.repo,
        &fixture.home,
        &[
            "sweep", shared[0], shared[1], shared[2], shared[3], shared[4],
        ],
        None,
    );
    let tick = run_json(
        &fixture.repo,
        &fixture.home,
        &[
            "clock", "tick", shared[0], shared[1], shared[2], shared[3], shared[4],
        ],
        None,
    );

    assert_eq!(without_durations(sweep), without_durations(tick));
}

/// The report without the two fields that measure the run itself.
fn without_durations(mut report: Value) -> Value {
    let document = report.as_object_mut().expect("report object");
    assert!(document.remove("timing").is_some(), "a pass is timed");
    for row in document["reports"].as_array_mut().expect("reports") {
        row.as_object_mut().expect("row").remove("elapsed_ms");
    }
    report
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn same_path_legacy_unit_ticks_and_warns_to_repair() {
    let fixture = Fixture::initialized();
    let program = env!("CARGO_BIN_EXE_orbit");
    let unit_invocation = write_same_path_legacy_unit(&fixture.home, program);
    assert_eq!(unit_invocation, "sweep");

    let root_arg = fixture.root.to_string_lossy().into_owned();
    let legacy_args = [
        unit_invocation.as_str(),
        "--root",
        root_arg.as_str(),
        "--dry-run",
        "--format",
        "json",
    ];
    let legacy_output = command(&fixture.repo, &fixture.home, &legacy_args, None)
        .args(legacy_args)
        .assert()
        .success()
        .get_output()
        .clone();
    let legacy_json: Value = serde_json::from_slice(&legacy_output.stdout).unwrap_or_else(|e| {
        panic!(
            "parse legacy sweep JSON: {e}\nstdout:\n{}",
            String::from_utf8_lossy(&legacy_output.stdout)
        )
    });
    assert_sweep_used_custom_root(&legacy_json);
    let legacy_stderr = String::from_utf8_lossy(&legacy_output.stderr);
    assert!(
        legacy_stderr.contains("orbit sweep")
            && legacy_stderr.contains("orbit clock repair")
            && !legacy_stderr.contains("not this binary"),
        "expected InvocationStale warning on legacy unit tick stderr, got: {legacy_stderr}"
    );

    let tick_args = [
        "clock",
        "tick",
        "--root",
        root_arg.as_str(),
        "--dry-run",
        "--format",
        "json",
    ];
    let tick_output = command(&fixture.repo, &fixture.home, &tick_args, None)
        .args(tick_args)
        .assert()
        .success()
        .get_output()
        .clone();
    let tick_json: Value = serde_json::from_slice(&tick_output.stdout).unwrap_or_else(|e| {
        panic!(
            "parse clock tick JSON: {e}\nstdout:\n{}",
            String::from_utf8_lossy(&tick_output.stdout)
        )
    });
    assert_eq!(without_durations(legacy_json), without_durations(tick_json));
    let tick_stderr = String::from_utf8_lossy(&tick_output.stderr);
    assert!(
        tick_stderr.contains("orbit sweep")
            && tick_stderr.contains("orbit clock repair")
            && !tick_stderr.contains("not this binary"),
        "expected InvocationStale warning on manual clock tick stderr, got: {tick_stderr}"
    );
}

/// A machine-mode pass that fails writes one JSON object to stderr even beside
/// a drifted unit; a table-mode failure, and a successful pass in any mode,
/// still show the drift warning.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn failed_pass_beside_drifted_unit_keeps_machine_stderr_to_one_object() {
    let fixture = Fixture::initialized();
    let unit_invocation = write_same_path_legacy_unit(&fixture.home, env!("CARGO_BIN_EXE_orbit"));
    // An existing directory that is not an Orbit workspace fails the pass after
    // the drift check, as an installed unit's tick would.
    let not_orbit = tempdir().expect("tempdir");
    let root_arg = not_orbit.path().to_string_lossy().into_owned();
    let root = root_arg.as_str();

    let machine_cases: [&[&str]; 4] = [
        &["clock", "tick", "--root", root, "--json"],
        &["clock", "tick", "--root", root, "--format", "json"],
        &["clock", "tick", "--root", root, "--format", "ndjson"],
        &[unit_invocation.as_str(), "--root", root, "--format", "json"],
    ];
    for args in machine_cases {
        let failed = command(&fixture.repo, &fixture.home, args, None)
            .args(args)
            .output()
            .expect("run orbit");
        assert!(!failed.status.success(), "{args:?}: {failed:?}");
        assert!(failed.stdout.is_empty(), "{args:?}: {failed:?}");
        let error: Value = serde_json::from_slice(&failed.stderr).unwrap_or_else(|err| {
            panic!(
                "{args:?}: stderr must be one JSON object ({err}):\n{}",
                String::from_utf8_lossy(&failed.stderr)
            )
        });
        assert!(error["error"].is_string(), "{args:?}: {error}");
    }

    let table_args = ["clock", "tick", "--root", root];
    let failed = command(&fixture.repo, &fixture.home, &table_args, None)
        .args(table_args)
        .output()
        .expect("run orbit");
    assert!(!failed.status.success(), "{failed:?}");
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        stderr.contains("orbit clock repair") && stderr.contains("error:"),
        "table failure keeps the drift warning and its error line: {stderr}"
    );

    // A successful pass keeps the warning in every output mode.
    let ok_root = fixture.root.to_string_lossy().into_owned();
    for format in ["json", "ndjson", "table", "plain"] {
        let args = [
            "clock",
            "tick",
            "--root",
            ok_root.as_str(),
            "--dry-run",
            "--format",
            format,
        ];
        let ok = command(&fixture.repo, &fixture.home, &args, None)
            .args(args)
            .output()
            .expect("run orbit");
        assert!(ok.status.success(), "{format}: {ok:?}");
        let stderr = String::from_utf8_lossy(&ok.stderr);
        assert!(
            stderr.contains("orbit clock repair"),
            "{format}: a successful pass keeps the drift warning: {stderr}"
        );
    }
}

/// The generation-hold summary is printed once and cleared, so a failed
/// machine-mode pass must not print it beside its error object: a later
/// successful tick still reports it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn failed_machine_pass_keeps_generation_hold_out_of_stderr() {
    let fixture = Fixture::initialized();
    let root_arg = fixture.root.to_string_lossy().into_owned();
    let root = root_arg.as_str();
    let digest =
        orbit_common::fs::generation::executable_generation(Path::new(env!("CARGO_BIN_EXE_orbit")))
            .expect("digest of the orbit binary under test");
    orbit_common::fs::generation::record_clock_generation_hold(
        &fixture.root,
        &digest,
        chrono::Utc::now(),
    )
    .expect("seed a clock generation hold for this binary");

    // A workspace selector naming no workspace fails the pass after the clock
    // has pinned its generation, the point where the summary would print.
    let failed_args = [
        "clock",
        "tick",
        "--root",
        root,
        "--workspace",
        "no-such-workspace",
        "--json",
    ];
    let failed = command(&fixture.repo, &fixture.home, &failed_args, None)
        .args(failed_args)
        .output()
        .expect("run orbit");
    assert!(!failed.status.success(), "{failed:?}");
    assert!(failed.stdout.is_empty(), "{failed:?}");
    let _: Value = serde_json::from_slice(&failed.stderr).unwrap_or_else(|err| {
        panic!(
            "failed machine pass: stderr must be one JSON object ({err}):\n{}",
            String::from_utf8_lossy(&failed.stderr)
        )
    });

    let later_args = [
        "clock",
        "tick",
        "--root",
        root,
        "--dry-run",
        "--format",
        "json",
    ];
    let later = command(&fixture.repo, &fixture.home, &later_args, None)
        .args(later_args)
        .output()
        .expect("run orbit");
    assert!(later.status.success(), "{later:?}");
    let stderr = String::from_utf8_lossy(&later.stderr);
    assert!(
        stderr.contains("clock executable generation changed"),
        "the hold summary survives the failed pass and prints on the next success: {stderr}"
    );
}

/// An upgrade admission refusal (`Incompatible`) leaves stderr as one JSON
/// error object in machine modes without the plain-text banner, while still
/// recording the refusal and keeping the banner in table mode.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn upgrade_refusal_keeps_machine_stderr_to_one_json_object() {
    use orbit_common::fs::generation::{
        Access, CompatibilityIdentity, GenerationGuard, LedgerCompatibility, Participant,
        ParticipantRole,
    };

    let fixture = Fixture::initialized();
    let root_arg = fixture.root.to_string_lossy().into_owned();
    let root = root_arg.as_str();

    // Hold a live v2 generation whose store schema is strictly newer than this
    // binary's, so admission refuses every clock tick immediately as Incompatible.
    let incompatible_ledger = LedgerCompatibility {
        version: 999_999,
        writer_floor: 999_999,
        reader_floor: 999_999,
    };
    let identity = CompatibilityIdentity {
        store_schema: incompatible_ledger,
        task_registry: LedgerCompatibility::default(),
        workspace_layout: LedgerCompatibility::default(),
        features: Default::default(),
        feature_floors: Default::default(),
    };
    let foreign_digest = "a".repeat(64);
    let participant = Participant {
        digest: &foreign_digest,
        identity: &identity,
        role: ParticipantRole::McpServe,
        access: Access::Write,
        in_activity: false,
        handover: None,
    };
    let _guard = GenerationGuard::join(
        &fixture.root,
        &participant,
        std::time::Duration::from_secs(5),
        || Ok(0),
    )
    .expect("hold incompatible live generation");

    let machine_cases: [&[&str]; 4] = [
        &["clock", "tick", "--root", root, "--json"],
        &["clock", "tick", "--root", root, "--format", "json"],
        &["clock", "tick", "--root", root, "--format", "ndjson"],
        &["sweep", "--root", root, "--format", "json"],
    ];
    for args in machine_cases {
        let failed = command(&fixture.repo, &fixture.home, args, None)
            .args(args)
            .output()
            .expect("run orbit");
        assert!(!failed.status.success(), "{args:?}: {failed:?}");
        assert!(failed.stdout.is_empty(), "{args:?}: {failed:?}");
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert!(
            !stderr.contains("clock tick refused by upgrade admission"),
            "{args:?}: plain-text banner leaked into machine stderr: {stderr}"
        );
        let error: Value = serde_json::from_slice(&failed.stderr).unwrap_or_else(|err| {
            panic!("{args:?}: stderr must be one JSON object ({err}):\n{stderr}")
        });
        assert!(error["error"].is_string(), "{args:?}: {error}");
    }

    let hold = orbit_common::fs::generation::clock_generation_hold(&fixture.root)
        .expect("read clock hold")
        .expect("upgrade refusal must be recorded even in machine modes");
    assert_eq!(hold.refused_ticks, machine_cases.len() as u64);
    assert!(hold.refusal.is_some(), "refusal reason must be recorded");

    let table_args = ["clock", "tick", "--root", root];
    let failed = command(&fixture.repo, &fixture.home, &table_args, None)
        .args(table_args)
        .output()
        .expect("run orbit");
    assert!(!failed.status.success(), "{failed:?}");
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        stderr.contains("clock tick refused by upgrade admission") && stderr.contains("error:"),
        "table failure keeps the refusal banner and error line: {stderr}"
    );
}

#[cfg(target_os = "linux")]
fn write_same_path_legacy_unit(home: &Path, program: &str) -> String {
    let unit_dir = home.join(".config/systemd/user");
    fs::create_dir_all(&unit_dir).unwrap();
    let escaped = program.replace('\\', "\\\\").replace('"', "\\\"");
    let contents = format!(
        "[Service]\nType=oneshot\nTimeoutStartSec=10min\nKillMode=mixed\nExecStart=\"{escaped}\" sweep\n"
    );
    let unit_path = unit_dir.join("orbit-sweep.service");
    fs::write(&unit_path, contents).unwrap();
    let written = fs::read_to_string(&unit_path).unwrap();
    let exec_line = written
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart="))
        .expect("ExecStart line");
    exec_line
        .rsplit_once(' ')
        .expect("legacy subcommand argument")
        .1
        .to_string()
}

#[cfg(target_os = "macos")]
fn write_same_path_legacy_unit(home: &Path, program: &str) -> String {
    let unit_dir = home.join("Library/LaunchAgents");
    fs::create_dir_all(&unit_dir).unwrap();
    let escaped = program
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let contents = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>com.orbit.sweep</string>\n\
         <key>ProgramArguments</key><array><string>{escaped}</string><string>sweep</string></array>\n\
         </dict></plist>\n"
    );
    let unit_path = unit_dir.join("com.orbit.sweep.plist");
    fs::write(&unit_path, contents).unwrap();
    let written = fs::read_to_string(&unit_path).unwrap();
    let array = written
        .split("<array>")
        .nth(1)
        .and_then(|rest| rest.split("</array>").next())
        .expect("ProgramArguments array");
    array
        .split("<string>")
        .nth(2)
        .and_then(|rest| rest.split("</string>").next())
        .expect("legacy subcommand argument")
        .to_string()
}

fn routine_clock_is_not_a_compatibility_alias() {
    let fixture = Fixture::initialized();

    command(&fixture.repo, &fixture.home, &["routine", "clock"], None)
        .args(["routine", "clock"])
        .assert()
        .failure();
}

#[cfg(target_os = "linux")]
fn doctor_flags_an_installed_clock_without_deadline_or_descendant_cleanup() {
    let fixture = Fixture::initialized();
    let unit_dir = fixture.home.join(".config/systemd/user");
    fs::create_dir_all(&unit_dir).unwrap();
    // A healthy timer on PATH, so a missing host timer cannot satisfy this
    // check. The warning has to name the unit file's deadline and cleanup.
    let stub_dir = install_healthy_user_timer_stub(&fixture.home);
    let program = env!("CARGO_BIN_EXE_orbit")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    for settings in ["", "TimeoutStartSec=infinity\nKillMode=process\n"] {
        fs::write(
            unit_dir.join("orbit-sweep.service"),
            format!("[Service]\nType=oneshot\n{settings}ExecStart=\"{program}\" clock tick\n"),
        )
        .unwrap();
        let root_arg = fixture.root.to_string_lossy();
        let args = ["--root", root_arg.as_ref(), "doctor", "--format", "json"];
        let output = command(&fixture.repo, &fixture.home, &args, None)
            .env("PATH", path_with_stub(&stub_dir))
            .args(args)
            .output()
            .unwrap();
        let rows: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "doctor output: {error}; {}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
        let clock = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["check"] == "clock-unit")
            .expect("doctor includes installed clock check");
        assert_eq!(
            clock["status"], "warning",
            "unsafe unit must be actionable: {clock}"
        );
        let message = clock["message"].as_str().unwrap_or("");
        assert!(
            message.contains("cannot recover safely from a hung tick")
                && message.contains("missing finite TimeoutStartSec")
                && message.contains("missing KillMode=mixed"),
            "unsafe unit must name the missing deadline and descendant cleanup, independent of the host timer: {clock}"
        );
        let remediation = clock["remediation"].as_str().unwrap_or("");
        assert!(
            remediation.contains("TimeoutStartSec") && remediation.contains("KillMode=mixed"),
            "unsafe unit must offer the deadline and descendant-cleanup repair: {clock}"
        );
    }
}

/// `systemctl` that reports an enabled, active user timer and a service that
/// already has a finite start timeout and mixed kill mode.
#[cfg(target_os = "linux")]
fn install_healthy_user_timer_stub(home: &Path) -> PathBuf {
    let bin = home.join("stub-bin");
    fs::create_dir_all(&bin).unwrap();
    let script = bin.join("systemctl");
    fs::write(
        &script,
        r#"#!/bin/sh
# Healthy user timer. Doctor warnings then come from the unit file, not
# from this host's real systemd.
unit=
for arg in "$@"; do
  case "$arg" in
    *.timer|*.service) unit=$arg ;;
  esac
done
case " $* " in
  *" is-enabled "*)
    echo enabled
    exit 0
    ;;
esac
case "$unit" in
  *.timer)
    printf '%s\n' \
      LoadState=loaded \
      ActiveState=active \
      'NextElapseUSecRealtime=Thu 2030-01-01 00:00:00 UTC' \
      NextElapseUSecMonotonic=1d \
      'LastTriggerUSec=Wed 2020-01-01 00:00:00 UTC'
    exit 0
    ;;
  *.service)
    printf '%s\n' \
      ActiveState=inactive \
      ExecMainStartTimestampMonotonic=0 \
      Result=success \
      TimeoutStartUSec=10min \
      KillMode=mixed
    exit 0
    ;;
esac
echo "fixture systemctl stub has no reply for: $*" >&2
exit 1
"#,
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions).unwrap();
    bin
}

#[cfg(target_os = "linux")]
fn path_with_stub(stub_dir: &Path) -> std::ffi::OsString {
    let mut paths = vec![stub_dir.to_path_buf()];
    if let Some(path) = env::var_os("PATH") {
        paths.extend(env::split_paths(&path));
    }
    env::join_paths(paths).expect("join PATH")
}

fn assert_sweep_used_custom_root(outcome: &Value) {
    assert_eq!(outcome["machine_name"], "sweep-root-host");
    assert_eq!(outcome["dry_run"], true);
    assert!(
        outcome["reports"]
            .as_array()
            .is_some_and(|reports| !reports.is_empty()),
        "expected seeded routines from the custom root: {outcome}"
    );
}

fn run_success(cwd: &Path, home: &Path, args: &[&str], orbit_root: Option<&Path>) {
    command(cwd, home, args, orbit_root)
        .args(args)
        .assert()
        .success();
}

fn run_json(cwd: &Path, home: &Path, args: &[&str], orbit_root: Option<&Path>) -> Value {
    let output = command(cwd, home, args, orbit_root)
        .args(args)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&output).unwrap_or_else(|error| {
        panic!(
            "parse JSON from `orbit {}`: {error}\nstdout:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&output)
        )
    })
}

fn command(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    orbit_root: Option<&Path>,
) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home);
    if let Some(root) = orbit_root {
        command.env("ORBIT_ROOT", root);
    }
    if let Some(root) = managed_registry_root(args, orbit_root) {
        command
            .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
            .env("ORBIT_RUN_ID", "sweep-root-test")
            .env("ORBIT_REGISTRY_ROOT", root);
    }
    command
}

fn managed_registry_root(args: &[&str], orbit_root: Option<&Path>) -> Option<PathBuf> {
    args.windows(2)
        .find_map(|pair| (pair[0] == "--root").then(|| PathBuf::from(pair[1])))
        .or_else(|| orbit_root.map(Path::to_path_buf))
}

fn assert_home_empty(home: &Path) {
    let entries = crate::isolated_home::isolated_home_entries(home);
    assert!(
        entries.is_empty(),
        "sweep touched isolated HOME at {}; found:\n{}",
        home.display(),
        entries.join("\n")
    );
}

#[test]
fn sweep_command_contracts_0() {
    for (name, check) in [
        (
            "sweep_honors_explicit_root_over_uninitialized_home",
            sweep_honors_explicit_root_over_uninitialized_home as fn(),
        ),
        (
            "sweep_honors_orbit_root_over_uninitialized_home",
            sweep_honors_orbit_root_over_uninitialized_home as fn(),
        ),
        (
            "sweep_alias_and_clock_tick_have_identical_json_output",
            sweep_alias_and_clock_tick_have_identical_json_output as fn(),
        ),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (
            "same_path_legacy_unit_ticks_and_warns_to_repair",
            same_path_legacy_unit_ticks_and_warns_to_repair as fn(),
        ),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (
            "failed_pass_beside_drifted_unit_keeps_machine_stderr_to_one_object",
            failed_pass_beside_drifted_unit_keeps_machine_stderr_to_one_object as fn(),
        ),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (
            "failed_machine_pass_keeps_generation_hold_out_of_stderr",
            failed_machine_pass_keeps_generation_hold_out_of_stderr as fn(),
        ),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (
            "upgrade_refusal_keeps_machine_stderr_to_one_json_object",
            upgrade_refusal_keeps_machine_stderr_to_one_json_object as fn(),
        ),
        (
            "routine_clock_is_not_a_compatibility_alias",
            routine_clock_is_not_a_compatibility_alias as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn sweep_command_contracts_1() {
    tracing::info!(
        case = "doctor_flags_an_installed_clock_without_deadline_or_descendant_cleanup",
        "CLI contract row"
    );
    doctor_flags_an_installed_clock_without_deadline_or_descendant_cleanup();
}
