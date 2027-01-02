//! End-to-end `orbit clock status` launch-environment readiness diagnostics.
//!
//! Covers the real CLI binary with a stubbed systemd user manager so the
//! scheduler fields (`enabled`, `running`, `schedulable`, `health_issue`) stay
//! honest while `launch_readiness` reports configured launch-env gaps, native
//! login exemptions, unreadable/empty `clock.env`, and unknown manager state
//! using variable names only (never secret values).

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const SECRET: &str = "sk-ant-oat01-e2e-never-print-482910";

const FAKE_SYSTEMCTL: &str = r#"#!/bin/sh
case "$*" in
  *is-enabled*)
    printf 'enabled\n'
    exit 0 ;;
  *"show orbit-sweep.service"*)
    printf 'ActiveState=inactive\nExecMainStartTimestampMonotonic=0\nResult=success\nTimeoutStartUSec=10min\nKillMode=mixed\n'
    exit 0 ;;
  *"show orbit-sweep.timer"*)
    printf 'LoadState=loaded\nActiveState=active\nNextElapseUSecMonotonic=999999999999999999\nLastTriggerUSec=2027-01-01 00:00:00 UTC\n'
    exit 0 ;;
  *"show-environment"*)
    if [ -f "$FAKE_SYSTEMD_UNAVAILABLE" ]; then
      printf 'Failed to connect to bus\n' >&2
      exit 1
    fi
    if [ -f "$FAKE_SYSTEMD_ENV" ]; then
      cat "$FAKE_SYSTEMD_ENV"
    else
      printf 'PATH=/usr/bin:/bin\n'
    fi
    exit 0 ;;
  *"--property=FragmentPath"*"orbit-sweep.service"*)
    printf 'FragmentPath=%s\n' "$FAKE_UNIT_PATH"
    printf 'Environment=%s\n' "${FAKE_UNIT_ENV:-}"
    printf 'EnvironmentFiles=%s\n' "${FAKE_UNIT_ENV_FILES:-}"
    printf '%s\n' "${FAKE_UNIT_PROPERTIES:-}"
    exit 0 ;;
  *"--property=MainPID"*"orbit-sweep.service"*)
    printf 'MainPID=0\nFragmentPath=%s\n' "$FAKE_UNIT_PATH"
    exit 0 ;;
esac
exit 0
"#;

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    unit_path: PathBuf,
    bin_path: String,
    manager_env_path: PathBuf,
    unavailable_flag: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let orbit_dir = home.join(".orbit");
        let unit_dir = home.join(".config/systemd/user");
        let bin = temp.path().join("bin");
        for dir in [&home, &orbit_dir, &unit_dir, &bin] {
            fs::create_dir_all(dir).expect("create fixture directory");
        }
        let unit_path = unit_dir.join("orbit-sweep.service");
        fs::write(&unit_path, "[Unit]\nDescription=stub\n").expect("write unit file");
        let systemctl = bin.join("systemctl");
        fs::write(&systemctl, FAKE_SYSTEMCTL).expect("write fake systemctl");
        fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755))
            .expect("chmod fake systemctl");
        let bin_path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").expect("PATH is set")
        );
        Self {
            _temp: temp,
            home,
            unit_path,
            bin_path,
            manager_env_path: orbit_dir.join("fake-manager.env"),
            unavailable_flag: orbit_dir.join("fake-manager-unavailable"),
        }
    }

    fn write_config(&self, body: &str) {
        fs::write(self.home.join(".orbit/config.toml"), body).expect("write config.toml");
    }

    fn write_clock_env(&self, body: &str, mode: u32) {
        let path = self.home.join(".orbit/clock.env");
        fs::write(&path, body).expect("write clock.env");
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("chmod clock.env");
    }

    fn remove_clock_env(&self) {
        let _ = fs::remove_file(self.home.join(".orbit/clock.env"));
    }

    fn set_manager_env(&self, body: &str) {
        let _ = fs::remove_file(&self.unavailable_flag);
        fs::write(&self.manager_env_path, body).expect("write fake manager env");
    }

    fn set_manager_unavailable(&self, unavailable: bool) {
        if unavailable {
            fs::write(&self.unavailable_flag, "").expect("write unavailable flag");
        } else {
            let _ = fs::remove_file(&self.unavailable_flag);
        }
    }

    fn run_status(&self, args: &[&str], extra_env: &[(&str, &str)]) -> (String, String) {
        let _guard = test_env::scoped([("ORBIT_ROOT", None)]);
        let mut command = cargo_bin_cmd!("orbit");
        command
            .args(args)
            .env("HOME", &self.home)
            .env("PATH", &self.bin_path)
            .env("FAKE_UNIT_PATH", &self.unit_path)
            .env("FAKE_SYSTEMD_ENV", &self.manager_env_path)
            .env("FAKE_SYSTEMD_UNAVAILABLE", &self.unavailable_flag)
            .env("FAKE_UNIT_ENV", "")
            .env("FAKE_UNIT_ENV_FILES", "");
        for (key, value) in extra_env {
            command.env(key, value);
        }
        let output = command.output().expect("run orbit clock status");
        assert!(
            output.status.success(),
            "orbit {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        (
            String::from_utf8(output.stdout).expect("utf8 stdout"),
            String::from_utf8(output.stderr).expect("utf8 stderr"),
        )
    }

    fn status_json(&self, extra_env: &[(&str, &str)]) -> (Value, String, String) {
        let (stdout, stderr) = self.run_status(&["clock", "status", "--json"], extra_env);
        let parsed: Value = serde_json::from_str(&stdout).expect("parse status json");
        (parsed, stdout, stderr)
    }

    fn assert_scheduler_honest(&self, doc: &Value) {
        assert_eq!(doc["state"], "enabled", "{doc}");
        assert_eq!(doc["enabled"], true, "{doc}");
        assert_eq!(doc["running"], true, "{doc}");
        assert_eq!(doc["schedulable"], true, "{doc}");
        assert!(doc["health_issue"].is_null(), "{doc}");
    }
}

fn write_env_file(path: &Path, body: &str) {
    fs::write(path, body).expect("write env file");
}

#[test]
fn clock_status_reports_launch_readiness_without_conflating_scheduler_or_leaking_secrets() {
    let fixture = Fixture::new();

    // (a1) Enabled & ticking clock with configured token missing from clock.env
    // and service launch env, even when exported in the calling CLI shell.
    fixture.write_config(
        r#"
[execution.env]
pass = ["HOME", "PATH", "CLAUDE_CODE_OAUTH_TOKEN"]
"#,
    );
    fixture.set_manager_env("PATH=/usr/bin:/bin\n");
    let shell_env = [("CLAUDE_CODE_OAUTH_TOKEN", SECRET)];
    let (doc, raw_json, stderr) = fixture.status_json(&shell_env);
    fixture.assert_scheduler_honest(&doc);
    assert_eq!(doc["launch_readiness"]["status"], "degraded");
    assert_eq!(doc["launch_readiness"]["clock_env"]["status"], "missing");
    assert_eq!(
        doc["launch_readiness"]["missing_env_vars"],
        serde_json::json!(["CLAUDE_CODE_OAUTH_TOKEN"])
    );
    assert!(!raw_json.contains(SECRET) && !stderr.contains(SECRET));

    let (text, text_err) = fixture.run_status(&["clock", "status"], &shell_env);
    assert!(text.starts_with("clock: enabled |"), "{text}");
    assert!(
        text.contains("\nlaunch readiness: degraded — ")
            && text.contains("CLAUDE_CODE_OAUTH_TOKEN"),
        "{text}"
    );
    assert!(!text.contains(SECRET) && !text_err.contains(SECRET));

    // (a2) Comment-only 0600 clock.env (no recognizable assignments) -> degraded.
    fixture.write_clock_env("# CLAUDE_CODE_OAUTH_TOKEN=\n", 0o600);
    let (doc, raw_json, _) = fixture.status_json(&shell_env);
    fixture.assert_scheduler_honest(&doc);
    assert_eq!(doc["launch_readiness"]["status"], "degraded");
    assert_eq!(doc["launch_readiness"]["clock_env"]["status"], "empty");
    assert!(!raw_json.contains(SECRET));

    // (a3) Routed crew env source missing from clock.env & service env -> degraded.
    fixture.remove_clock_env();
    fixture.write_config(
        r#"
[crews.worker]
provider = "claude"
model = "sonnet"
env = ["CLAUDE_CODE_OAUTH_TOKEN=WORKER_CLAUDE_TOKEN"]

[workflow]
default_crew = "worker"
"#,
    );
    let (doc, raw_json, _) = fixture.status_json(&[("WORKER_CLAUDE_TOKEN", SECRET)]);
    fixture.assert_scheduler_honest(&doc);
    assert_eq!(doc["launch_readiness"]["status"], "degraded");
    assert_eq!(
        doc["launch_readiness"]["missing_env_vars"],
        serde_json::json!(["WORKER_CLAUDE_TOKEN"])
    );
    assert!(!raw_json.contains(SECRET));

    // (a4) World-readable clock.env holding secret -> degraded without leaking value.
    fixture.write_config(
        r#"
[execution.env]
pass = ["HOME", "PATH"]
"#,
    );
    fixture.write_clock_env(&format!("CLAUDE_CODE_OAUTH_TOKEN={SECRET}\n"), 0o644);
    let (doc, raw_json, _) = fixture.status_json(&[]);
    fixture.assert_scheduler_honest(&doc);
    assert_eq!(doc["launch_readiness"]["status"], "degraded");
    assert_eq!(doc["launch_readiness"]["clock_env"]["status"], "unreadable");
    assert!(!raw_json.contains(SECRET));

    // (b1) Declared native login exempts Claude credentials even if listed in pass.
    fixture.remove_clock_env();
    fixture.write_config(
        r#"
[execution.env]
pass = ["HOME", "PATH", "CLAUDE_CODE_OAUTH_TOKEN"]
login_auth = ["claude"]
"#,
    );
    let (doc, _, _) = fixture.status_json(&[]);
    fixture.assert_scheduler_honest(&doc);
    assert_eq!(doc["launch_readiness"]["status"], "ready");
    assert_eq!(
        doc["launch_readiness"]["login_auth_providers"],
        serde_json::json!(["claude"])
    );
    assert_eq!(
        doc["launch_readiness"]["checked_env_vars"],
        serde_json::json!([])
    );

    // (b2) Omitted optional env on a routed Claude crew -> ready.
    fixture.write_config(
        r#"
[crews.native]
provider = "claude"
model = "sonnet"

[workflow]
default_crew = "native"
"#,
    );
    let (doc, _, _) = fixture.status_json(&[]);
    fixture.assert_scheduler_honest(&doc);
    assert_eq!(doc["launch_readiness"]["status"], "ready");

    // (b3) Valid 0600 clock.env supplies configured token even if manager unavailable.
    fixture.write_config(
        r#"
[execution.env]
pass = ["HOME", "PATH", "CLAUDE_CODE_OAUTH_TOKEN"]
"#,
    );
    fixture.set_manager_unavailable(true);
    fixture.write_clock_env(&format!("CLAUDE_CODE_OAUTH_TOKEN={SECRET}\n"), 0o600);
    let (doc, raw_json, _) = fixture.status_json(&[]);
    fixture.assert_scheduler_honest(&doc);
    assert_eq!(doc["launch_readiness"]["status"], "ready");
    assert_eq!(
        doc["launch_readiness"]["clock_env"]["present_names"],
        serde_json::json!(["CLAUDE_CODE_OAUTH_TOKEN"])
    );
    assert!(!raw_json.contains(SECRET));

    // (c) Missing clock.env + unavailable service manager -> unknown (never ready).
    fixture.remove_clock_env();
    let (doc, _, _) = fixture.status_json(&[]);
    fixture.assert_scheduler_honest(&doc);
    assert_eq!(doc["launch_readiness"]["status"], "unknown");
    assert_eq!(
        doc["launch_readiness"]["unverified_env_vars"],
        serde_json::json!(["CLAUDE_CODE_OAUTH_TOKEN"])
    );

    // (b4) Service manager env supplies configured token -> ready, no secret leaked.
    fixture.set_manager_env(&format!(
        "PATH=/usr/bin:/bin\nCLAUDE_CODE_OAUTH_TOKEN={SECRET}\n"
    ));
    let (doc, raw_json, _) = fixture.status_json(&[]);
    fixture.assert_scheduler_honest(&doc);
    assert_eq!(doc["launch_readiness"]["status"], "ready");
    assert_eq!(
        doc["launch_readiness"]["service_env"]["present_names"],
        serde_json::json!(["CLAUDE_CODE_OAUTH_TOKEN"])
    );
    assert!(!raw_json.contains(SECRET));

    // (d) Unit Environment= unsetting a manager variable -> degraded.
    let (doc, raw_json, _) = fixture.status_json(&[(
        "FAKE_UNIT_ENV",
        r#"CLAUDE_CODE_OAUTH_TOKEN="" OTHER="hello world""#,
    )]);
    fixture.assert_scheduler_honest(&doc);
    assert_eq!(doc["launch_readiness"]["status"], "degraded");
    assert_eq!(
        doc["launch_readiness"]["missing_env_vars"],
        serde_json::json!(["CLAUDE_CODE_OAUTH_TOKEN"])
    );
    assert!(!raw_json.contains(SECRET));

    // (e) Unit EnvironmentFiles= supplying token -> ready, no secret leaked.
    fixture.set_manager_env("PATH=/usr/bin:/bin\n");
    let dropin_env = fixture.home.join("service.env");
    write_env_file(&dropin_env, &format!("CLAUDE_CODE_OAUTH_TOKEN={SECRET}\n"));
    let env_files_prop = format!("{} (ignore_errors=no)", dropin_env.display());
    let (doc, raw_json, _) = fixture.status_json(&[("FAKE_UNIT_ENV_FILES", &env_files_prop)]);
    fixture.assert_scheduler_honest(&doc);
    assert_eq!(doc["launch_readiness"]["status"], "ready");
    assert_eq!(
        doc["launch_readiness"]["service_env"]["present_names"],
        serde_json::json!(["CLAUDE_CODE_OAUTH_TOKEN"])
    );
    assert!(!raw_json.contains(SECRET));
}

/// systemd applies `Environment=`, then every `EnvironmentFile=`, then
/// `UnsetEnvironment=`, so the last of them to name a variable decides whether
/// the service holds it. A wrong answer about a credential is worse than none,
/// so a unit whose effect cannot be read from names alone is `unknown`.
#[test]
fn clock_status_applies_unit_environment_directives_in_systemd_order() {
    let fixture = Fixture::new();
    fixture.write_config(
        r#"
[execution.env]
pass = ["HOME", "PATH", "TOKEN"]
"#,
    );
    fixture.set_manager_env("PATH=/usr/bin:/bin\n");
    let set = format!("TOKEN={SECRET}");
    let file = |name: &str, body: &str| {
        let path = fixture.home.join(name);
        write_env_file(&path, body);
        format!("EnvironmentFiles={} (ignore_errors=no)\n", path.display())
    };
    let sets = file("sets.env", &format!("{set}\n"));
    let clears = file("clears.env", "TOKEN=\n");
    let long = format!("{set}\n#{}\n", "x".repeat(64 * 1024));
    let absent = "EnvironmentFiles=/nonexistent/unit.env";

    for (case, properties, expected) in [
        (
            "a file clears",
            format!("Environment={set}\n{clears}"),
            "degraded",
        ),
        (
            "a file sets",
            format!("Environment=TOKEN=\n{sets}"),
            "ready",
        ),
        ("last file wins", format!("{sets}{clears}"), "degraded"),
        (
            "every file counts",
            sets.clone() + &file("a.env", "; x\nA=b\"c\n"),
            "ready",
        ),
        (
            "unset is last",
            format!("{sets}UnsetEnvironment=A TOKEN"),
            "degraded",
        ),
        (
            "unset of another",
            format!("{sets}UnsetEnvironment=A=1"),
            "ready",
        ),
        ("quoted nothing", file("b.env", "TOKEN=\"\"\n"), "degraded"),
        ("quoted parts", file("c.env", "TOKEN='' \"a\"\n"), "ready"),
        (
            "optional file",
            format!("Environment={set}\n{absent} (ignore_errors=yes)"),
            "ready",
        ),
        (
            "required file",
            format!("Environment={set}\n{absent} (ignore_errors=no)"),
            "unknown",
        ),
        (
            "pattern",
            "EnvironmentFiles=/etc/*.env (ignore_errors=yes)".into(),
            "unknown",
        ),
        ("over 64 KiB", file("d.env", &long), "unknown"),
        (
            "open quote",
            sets.clone() + &file("e.env", "A=\"b\nTOKEN=\n"),
            "unknown",
        ),
        (
            "continued line",
            sets.clone() + &file("f.env", "A=b\\\nTOKEN=\n"),
            "unknown",
        ),
        (
            "unset of one value",
            format!("{sets}UnsetEnvironment=TOKEN=1"),
            "unknown",
        ),
        ("passed on", "PassEnvironment=TOKEN".into(), "unknown"),
    ] {
        let (doc, raw_json, stderr) = fixture.status_json(&[("FAKE_UNIT_PROPERTIES", &properties)]);
        fixture.assert_scheduler_honest(&doc);
        assert_eq!(doc["launch_readiness"]["status"], expected, "{case}");
        assert!(
            !raw_json.contains(SECRET) && !stderr.contains(SECRET),
            "{case}"
        );
    }
}

#[test]
fn clock_status_checks_purpose_and_type_complexity_crew_env_sources() {
    let fixture = Fixture::new();
    fixture.set_manager_env("PATH=/usr/bin:/bin\n");

    let base_config = r#"
[crews.default_worker]
provider = "claude"
model = "sonnet"

[crews.routed]
provider = "claude"
model = "sonnet"
env = ["CLAUDE_CODE_OAUTH_TOKEN=ROUTED_TOKEN"]

[crews.parked]
provider = "claude"
model = "sonnet"
env = ["CLAUDE_CODE_OAUTH_TOKEN=PARKED_TOKEN"]

[[workflow.auto_effort.bands.routed]]
effort = "low"
complexity = ["low"]

[[workflow.auto_effort.bands.routed]]
effort = "high"
complexity = ["medium", "hard", "xhard"]

[[workflow.task_types]]
name = "ui"
tags = ["ui"]

[workflow]
default_crew = "default_worker"
"#;

    let shell_env = [("ROUTED_TOKEN", SECRET), ("PARKED_TOKEN", SECRET)];

    let cases = [
        (
            "purpose_review_auto",
            "purpose_crews.review = [\"routed@auto:100\", \"parked:0\"]\n",
            true,
            false,
        ),
        (
            "purpose_pre_landing_review_auto",
            "purpose_crews.pre_landing_review = [\"routed@auto:100\", \"parked:0\"]\n",
            false,
            true,
        ),
        (
            "purpose_final_recovery",
            "purpose_crews.final_recovery = [\"routed:100\", \"parked:0\"]\n",
            true,
            false,
        ),
        (
            "purpose_task_pilot_auto",
            "purpose_crews.task_pilot = [\"routed@auto:100\", \"parked:0\"]\n",
            true,
            false,
        ),
        (
            "purpose_failure_recovery",
            "purpose_crews.failure_recovery = [\"routed:100\", \"parked:0\"]\n",
            false,
            false,
        ),
        (
            "purpose_auto_fix",
            "purpose_crews.auto_fix = [\"routed:100\", \"parked:0\"]\n",
            false,
            false,
        ),
        (
            "purpose_baseline_red_repair",
            "purpose_crews.baseline_red_repair = [\"routed:100\", \"parked:0\"]\n",
            false,
            false,
        ),
        (
            "purpose_sweep_tasks",
            "purpose_crews.sweep_tasks = [\"routed:100\", \"parked:0\"]\n",
            false,
            false,
        ),
        (
            "purpose_pilot_warning_triage",
            "purpose_crews.pilot_warning_triage = [\"routed:100\", \"parked:0\"]\n",
            false,
            false,
        ),
        (
            "type_complexity_auto",
            "\n[workflow.type_complexity_crews.ui]\nmedium = [\"routed@auto:100\"]\n",
            true,
            true,
        ),
    ];

    for (case, routing_toml, check_clock_env_present, check_service_env_present) in cases {
        fixture.remove_clock_env();
        fixture.set_manager_env("PATH=/usr/bin:/bin\n");
        fixture.write_config(&format!("{base_config}{routing_toml}"));

        // Missing from both clock.env and service env (even when set in shell) -> degraded.
        let (doc, raw_json, stderr) = fixture.status_json(&shell_env);
        fixture.assert_scheduler_honest(&doc);
        assert_eq!(doc["launch_readiness"]["status"], "degraded", "{case}");
        assert_eq!(
            doc["launch_readiness"]["checked_env_vars"],
            serde_json::json!(["ROUTED_TOKEN"]),
            "{case}"
        );
        assert_eq!(
            doc["launch_readiness"]["missing_env_vars"],
            serde_json::json!(["ROUTED_TOKEN"]),
            "{case}"
        );
        assert!(
            !raw_json.contains(SECRET) && !stderr.contains(SECRET),
            "{case}"
        );

        let (text, text_err) = fixture.run_status(&["clock", "status"], &shell_env);
        assert!(
            text.contains("\nlaunch readiness: degraded — ")
                && text.contains("ROUTED_TOKEN")
                && !text.contains("PARKED_TOKEN"),
            "{case}: {text}"
        );
        assert!(
            !text.contains(SECRET) && !text_err.contains(SECRET),
            "{case}"
        );

        if check_clock_env_present {
            fixture.write_clock_env(&format!("ROUTED_TOKEN={SECRET}\n"), 0o600);
            let (doc, raw_json, stderr) = fixture.status_json(&[]);
            fixture.assert_scheduler_honest(&doc);
            assert_eq!(
                doc["launch_readiness"]["status"], "ready",
                "{case} clock.env"
            );
            assert_eq!(
                doc["launch_readiness"]["checked_env_vars"],
                serde_json::json!(["ROUTED_TOKEN"]),
                "{case} clock.env"
            );
            assert_eq!(
                doc["launch_readiness"]["clock_env"]["present_names"],
                serde_json::json!(["ROUTED_TOKEN"]),
                "{case} clock.env"
            );
            assert!(
                !raw_json.contains(SECRET) && !stderr.contains(SECRET),
                "{case} clock.env"
            );
            fixture.remove_clock_env();
        }

        if check_service_env_present {
            fixture.set_manager_env(&format!("PATH=/usr/bin:/bin\nROUTED_TOKEN={SECRET}\n"));
            let (doc, raw_json, stderr) = fixture.status_json(&[]);
            fixture.assert_scheduler_honest(&doc);
            assert_eq!(
                doc["launch_readiness"]["status"], "ready",
                "{case} service_env"
            );
            assert_eq!(
                doc["launch_readiness"]["checked_env_vars"],
                serde_json::json!(["ROUTED_TOKEN"]),
                "{case} service_env"
            );
            assert_eq!(
                doc["launch_readiness"]["service_env"]["present_names"],
                serde_json::json!(["ROUTED_TOKEN"]),
                "{case} service_env"
            );
            assert!(
                !raw_json.contains(SECRET) && !stderr.contains(SECRET),
                "{case} service_env"
            );
        }
    }
}
