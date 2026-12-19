use orbit_common::OrbitError;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

use super::support::MockRunner;
use crate::converge::{
    ClockUnitConvergence, ClockUnitDrift, clock_unit_drift_warning_at, converge_clock_unit_with,
};
use crate::install::{write_launchd_unit, write_systemd_units};
use crate::manager::{ClockPlatform, ManagerCommandOutput};
use crate::path::clock_reload_pending_path;
use crate::program::discover_clock_unit_program;
use crate::settings::ClockSettings;

struct Case {
    platform: ClockPlatform,
    probes: Vec<Result<ManagerCommandOutput, OrbitError>>,
    runs: Vec<Result<bool, OrbitError>>,
    follow_up: bool,
}

struct DriftFixture {
    root: TempDir,
    home: TempDir,
    current: PathBuf,
}

impl DriftFixture {
    fn new(platform: ClockPlatform) -> Self {
        let root = tempfile::tempdir().expect("global root");
        let home = tempfile::tempdir().expect("home");
        let stale = home.path().join("missing-orbit-bin");
        let current = root.path().join("current-orbit-bin");
        fs::write(&current, b"orbit").expect("write running binary");
        match platform {
            ClockPlatform::Systemd => {
                write_systemd_units(path_text(&stale), ClockSettings::default(), home.path())
                    .expect("write stale systemd unit");
            }
            ClockPlatform::Launchd => {
                write_launchd_unit(
                    root.path(),
                    path_text(&stale),
                    ClockSettings::default(),
                    home.path(),
                )
                .expect("write stale launchd unit");
            }
        }
        Self {
            root,
            home,
            current,
        }
    }
}

/// An unqueryable manager is not a paused clock, and a recognized pause still is.
///
/// Guards the convergence path that used to treat every non-zero manager
/// status as paused: the unit file was rewritten, activation was skipped, and
/// the next repair reported the dead clock current. A bus failure shares
/// systemd's "No such file or directory" text with a missing unit, so the
/// transport diagnostic has to win.
#[test]
fn unqueryable_manager_leaves_follow_up_and_recognized_pause_does_not() {
    let cases = [
        Case {
            platform: ClockPlatform::Systemd,
            probes: vec![failed(
                "",
                "Failed to connect to bus: No such file or directory\n",
            )],
            runs: vec![Ok(false)],
            follow_up: true,
        },
        Case {
            platform: ClockPlatform::Systemd,
            probes: vec![failed("disabled\n", "")],
            runs: vec![Ok(false)],
            follow_up: false,
        },
        Case {
            platform: ClockPlatform::Launchd,
            probes: vec![failed("", ""), failed("", "")],
            runs: vec![Ok(false), Ok(false)],
            follow_up: true,
        },
        Case {
            platform: ClockPlatform::Launchd,
            probes: vec![failed(
                "",
                "Could not find service \"com.orbit.sweep\" in domain\n",
            )],
            runs: vec![Ok(false), Ok(false)],
            follow_up: false,
        },
    ];

    for case in cases {
        let fixture = DriftFixture::new(case.platform);
        let runner = MockRunner::with_probes(case.probes, case.runs);
        let convergence = converge_clock_unit_with(
            fixture.root.path(),
            &fixture.current,
            case.platform,
            &runner,
            fixture.home.path(),
        )
        .expect("classify the manager probe");

        let ClockUnitConvergence::Rewritten(rewrite) = &convergence else {
            panic!(
                "{:?}: drifted unit was not rewritten: {convergence:?}",
                case.platform
            );
        };
        assert!(
            matches!(rewrite.drift, ClockUnitDrift::ProgramMissing { .. }),
            "{:?}: installed program was not the missing binary",
            case.platform
        );
        assert!(
            !rewrite.reactivated,
            "{:?}: activation must fail closed in this fixture",
            case.platform
        );
        let installed = discover_clock_unit_program(fixture.home.path(), case.platform)
            .expect("unit stays installed")
            .expect("rewritten unit names a program");
        assert_eq!(
            installed.1, fixture.current,
            "{:?}: rewritten unit must name the running binary",
            case.platform
        );
        let marker = clock_reload_pending_path(fixture.root.path()).exists();
        assert_eq!(
            convergence.needs_follow_up(),
            case.follow_up,
            "{:?}: an unqueryable manager must not exit as a clean pause; a named disabled or not-loaded unit must stay paused",
            case.platform
        );
        assert_eq!(
            marker, case.follow_up,
            "{:?}: failed activation after an unqueryable manager must leave the reload marker",
            case.platform
        );
        assert_eq!(
            rewrite.manual_steps.is_empty(),
            !case.follow_up,
            "{:?}: manual steps follow a failed activation only",
            case.platform
        );
    }
}

fn failed(stdout: &str, stderr: &str) -> Result<ManagerCommandOutput, OrbitError> {
    Ok(ManagerCommandOutput {
        success: false,
        exit_code: Some(1),
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
    })
}

fn path_text(path: &Path) -> &str {
    path.to_str().expect("utf-8 temp path")
}

#[test]
fn same_binary_with_unsafe_recovery_settings_is_rewritten_and_stays_paused() {
    use crate::inspect::{ClockUnitVerdict, RunningBinary, inspect_clock_unit_at};
    let fixture = DriftFixture::new(ClockPlatform::Systemd);
    let dir = fixture.home.path().join(".config/systemd/user");
    fs::write(
        dir.join("orbit-sweep.service"),
        format!(
            "[Service]\nType=oneshot\nKillMode=process\nExecStart={} clock tick\n",
            fixture.current.display()
        ),
    )
    .unwrap();
    let runner = MockRunner::with_probes(vec![failed("disabled", "")], vec![]);
    let outcome = converge_clock_unit_with(
        fixture.root.path(),
        &fixture.current,
        ClockPlatform::Systemd,
        &runner,
        fixture.home.path(),
    )
    .unwrap();
    let ClockUnitConvergence::Rewritten(rewrite) = outcome else {
        panic!("unsafe same-binary unit must be repaired");
    };
    assert_eq!(rewrite.drift, ClockUnitDrift::SafetyStale);
    assert!(!rewrite.reactivated);
    assert!(rewrite.manual_steps.is_empty());
    let inspected = inspect_clock_unit_at(
        fixture.home.path(),
        ClockPlatform::Systemd,
        &RunningBinary {
            path: fixture.current.clone(),
            version: "1.0.0".into(),
        },
        |_| Ok("1.0.0".into()),
    );
    assert_eq!(inspected.verdict, ClockUnitVerdict::Matching);
    assert_same_path_legacy_unit_warns_and_repairs_while_preserving_paused_state();
}

fn write_legacy_unit(platform: ClockPlatform, home: &Path, program: &Path) {
    match platform {
        ClockPlatform::Systemd => {
            let dir = home.join(".config/systemd/user");
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("orbit-sweep.service"),
                format!(
                    "[Service]\nType=oneshot\nTimeoutStartSec=10min\nKillMode=mixed\nExecStart=\"{}\" sweep\n",
                    program.display()
                ),
            )
            .unwrap();
        }
        ClockPlatform::Launchd => {
            let dir = home.join("Library/LaunchAgents");
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("com.orbit.sweep.plist"),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                     <plist version=\"1.0\"><dict>\n\
                     <key>Label</key><string>com.orbit.sweep</string>\n\
                     <key>ProgramArguments</key><array><string>{}</string><string>sweep</string></array>\n\
                     </dict></plist>\n",
                    program.display()
                ),
            )
            .unwrap();
        }
    }
}

fn assert_same_path_legacy_unit_warns_and_repairs_while_preserving_paused_state() {
    use crate::inspect::{ClockUnitVerdict, RunningBinary, inspect_clock_unit_at};

    let cases = [
        (
            ClockPlatform::Systemd,
            false,
            failed("disabled\n", ""),
            vec![],
        ),
        (
            ClockPlatform::Systemd,
            true,
            Ok(ManagerCommandOutput {
                success: true,
                exit_code: Some(0),
                stdout: "enabled\n".to_string(),
                stderr: String::new(),
            }),
            vec![Ok(true), Ok(true)],
        ),
        (
            ClockPlatform::Launchd,
            false,
            failed("", "Could not find service \"com.orbit.sweep\" in domain\n"),
            vec![],
        ),
        (
            ClockPlatform::Launchd,
            true,
            Ok(ManagerCommandOutput {
                success: true,
                exit_code: Some(0),
                stdout: "com.orbit.sweep\n".to_string(),
                stderr: String::new(),
            }),
            vec![Ok(true), Ok(true)],
        ),
    ];

    for (platform, was_enabled, probe, runs) in cases {
        let fixture = DriftFixture::new(platform);
        write_legacy_unit(platform, fixture.home.path(), &fixture.current);

        let (unit_path, program, legacy_before) =
            discover_clock_unit_program(fixture.home.path(), platform)
                .expect("legacy unit installed")
                .expect("legacy unit parses");
        assert_eq!(program, fixture.current, "{platform:?}");
        assert!(legacy_before, "{platform:?}: expected legacy invocation");

        let warning = clock_unit_drift_warning_at(fixture.home.path(), platform, &fixture.current)
            .expect("same-path legacy unit must warn on manual tick");
        assert!(
            warning.contains("orbit sweep")
                && warning.contains("orbit clock tick")
                && warning.contains("orbit clock repair")
                && !warning.contains("not this binary"),
            "{platform:?}: unexpected drift warning: {warning}"
        );

        let runner = MockRunner::with_probes(vec![probe], runs);
        let outcome = converge_clock_unit_with(
            fixture.root.path(),
            &fixture.current,
            platform,
            &runner,
            fixture.home.path(),
        )
        .expect("converge legacy unit");
        let ClockUnitConvergence::Rewritten(rewrite) = outcome else {
            panic!("{platform:?}: legacy same-path unit must be rewritten: {outcome:?}");
        };
        assert_eq!(rewrite.drift, ClockUnitDrift::InvocationStale);
        assert_eq!(
            rewrite.reactivated, was_enabled,
            "{platform:?}: paused unit must stay paused; enabled unit must reload"
        );
        assert!(rewrite.manual_steps.is_empty(), "{platform:?}");

        let (_, rewritten_program, legacy_after) =
            discover_clock_unit_program(fixture.home.path(), platform)
                .expect("rewritten unit installed")
                .expect("rewritten unit parses");
        assert_eq!(rewritten_program, fixture.current, "{platform:?}");
        assert!(
            !legacy_after,
            "{platform:?}: rewritten unit must use clock tick"
        );

        let contents = fs::read_to_string(&unit_path).unwrap();
        assert!(
            contents.contains("clock") && contents.contains("tick"),
            "{platform:?}: rewritten unit must invoke clock tick:\n{contents}"
        );
        assert!(
            clock_unit_drift_warning_at(fixture.home.path(), platform, &fixture.current).is_none(),
            "{platform:?}: repaired unit must stop warning"
        );
        let inspected = inspect_clock_unit_at(
            fixture.home.path(),
            platform,
            &RunningBinary {
                path: fixture.current.clone(),
                version: "1.0.0".into(),
            },
            |_| Ok("1.0.0".into()),
        );
        assert_eq!(
            inspected.verdict,
            ClockUnitVerdict::Matching,
            "{platform:?}"
        );
    }
}
