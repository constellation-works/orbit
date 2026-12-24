//! A pass-listed variable or crew `env` source the effective environment does not
//! hold is reported at drain, ship and job start, on the run, and by
//! `orbit doctor` [ORB-14777].
//!
//! The 2026-10-08 incident: a worker OAuth token named in `execution.env.pass`
//! was missing from the shell that started the drain, nothing said so, and
//! agents fell back to the desktop login. A warning is the contract: starting
//! still succeeds, the names (never values) are in a drain or ship receipt's
//! `warning` (stderr for a job start) and on the run record.

mod cleanup;
mod crew_readiness;

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::process::Output;
use tempfile::{TempDir, tempdir};
use toml_edit::{Array, DocumentMut, value};

use crate::{fixture_crew, git_repo};

const UNSET: &str = "FIXTURE_WORKER_TOKEN_UNSET";

const SET: &str = "FIXTURE_WORKER_TOKEN_SET";

const MACOS_TEMPLATE_VAR: &str = "__CF_USER_TEXT_ENCODING";

const SECRET: &str = "secret-value-that-must-never-be-printed";

#[cfg(unix)]
const AMBIENT_SECRET: &str = "ambient-secret-that-must-never-be-printed";

const NOT_PASSED: &str = "FIXTURE_NOT_PASS_LISTED";

const EMPTY: &str = "FIXTURE_EMPTY_TOKEN";

const JOB: &str = "env_pass_fixture";

const CREW_SOURCE: &str = "FIXTURE_CREW_ENV_SOURCE";

struct Fixture {
    _temp: Option<TempDir>,
    home: PathBuf,
    repo: PathBuf,
    submitted: Cell<bool>,
    terminal_worker_observed: Option<std::sync::mpsc::SyncSender<()>>,
}

impl Fixture {
    fn new() -> Self {
        Self::build(true)
    }

    #[cfg(target_os = "linux")]
    fn new_with_template_defaults() -> Self {
        Self::build(false)
    }

    fn build(override_pass_list: bool) -> Self {
        let temp = tempdir().expect("fixture root");
        let home = temp.path().join("home");
        let repo = temp.path().join("repo");
        fs::create_dir_all(&home).expect("home");
        git_repo::init(&repo);
        let fixture = Self {
            _temp: Some(temp),
            home,
            repo,
            submitted: Cell::new(false),
            terminal_worker_observed: None,
        };
        fixture
            .command(&[])
            .args([
                "init",
                "--non-interactive",
                "--skip-host-prerequisites",
                "--machine-name",
                "env-pass",
                "--task-prefix",
                "EP",
            ])
            .assert()
            .success();
        fixture
            .command(&[])
            .args(["workspace", "init", "--name", "env-pass"])
            .assert()
            .success();
        let root = fixture.home.join(".orbit");
        fixture_crew::configure_sol(&root);
        if override_pass_list {
            fixture.pass_list(&["HOME", "PATH", UNSET, SET]);
        }
        let jobs = root.join("resources/jobs");
        fs::create_dir_all(&jobs).expect("job catalog");
        for name in [JOB, "workspace_auto_pipeline", "task_auto_pipeline"] {
            fs::write(
                jobs.join(format!("{name}.yaml")),
                format!(
                    "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {name}\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: nap\n      default_input:\n        seconds: 1\n      spec:\n        type: deterministic\n        action: sleep\n        config: {{}}\n"
                ),
            )
            .expect("fixture job");
        }
        fixture
    }

    fn pass_list(&self, names: &[&str]) {
        // Workspace init freezes replace-only security keys. Keep the same
        // fixture policy for workspace workers and global-only loader checks.
        for path in [
            self.home.join(".orbit/config.toml"),
            self.repo.join(".orbit/config.toml"),
        ] {
            let mut config: DocumentMut = fs::read_to_string(&path)
                .expect("read config")
                .parse()
                .expect("parse config");
            let mut pass = Array::new();
            for name in names {
                pass.push(*name);
            }
            config["execution"]["env"]["pass"] = value(pass);
            fs::write(&path, config.to_string()).expect("write config");
        }
    }

    /// Set `execution.env.login_auth` in the global and workspace configs.
    fn config_login_auth(&self, providers: &[&str]) {
        for path in [
            self.home.join(".orbit/config.toml"),
            self.repo.join(".orbit/config.toml"),
        ] {
            let mut config: DocumentMut = fs::read_to_string(&path)
                .expect("read config")
                .parse()
                .expect("parse config");
            let mut list = Array::new();
            for provider in providers {
                list.push(*provider);
            }
            config["execution"]["env"]["login_auth"] = value(list);
            fs::write(&path, config.to_string()).expect("write config");
        }
    }

    /// Add a global `[crews.<name>]` on the fixture's provider whose `env`
    /// holds `entry`.
    fn crew_env(&self, name: &str, entry: &str) {
        let path = self.home.join(".orbit/config.toml");
        let mut config: DocumentMut = fs::read_to_string(&path)
            .expect("read config")
            .parse()
            .expect("parse config");
        config["crews"][name]["provider"] = value("codex");
        config["crews"][name]["model"] = value("gpt-6-sol");
        let mut env = Array::new();
        env.push(entry);
        config["crews"][name]["env"] = value(env);
        fs::write(&path, config.to_string()).expect("write config");
    }

    /// `set` names the pass-listed variables the launching shell holds.
    fn command(&self, set: &[(&str, &str)]) -> assert_cmd::Command {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env_remove(UNSET)
            .env_remove(SET)
            .env_remove(NOT_PASSED)
            .env_remove(EMPTY)
            .env_remove(CREW_SOURCE);
        for (name, secret) in set {
            command.env(name, secret);
        }
        command
    }

    fn start(&self, set: &[(&str, &str)], args: &[&str]) -> (Value, String) {
        // Arm cleanup before spawning, including a failed CLI or malformed JSON.
        self.submitted.set(true);
        let output = self.command(set).args(args).output().expect("spawn orbit");
        assert!(output.status.success(), "{args:?} failed: {output:?}");
        let stderr = String::from_utf8(output.stderr.clone()).expect("stderr");
        assert!(
            !stderr.contains(SECRET) && !String::from_utf8_lossy(&output.stdout).contains(SECRET),
            "a pass-listed value reached the output of {args:?}"
        );
        (
            serde_json::from_slice(&output.stdout).expect("start JSON"),
            stderr,
        )
    }

    fn show(&self, run_id: &str) -> Output {
        self.command(&[(SET, SECRET)])
            .args(["run", "show", run_id, "--json", "--no-reconcile"])
            .output()
            .expect("run show")
    }

    fn doctor_row(&self, set: &[(&str, &str)]) -> Value {
        // `doctor` exits nonzero while unrelated rows (provider CLIs) fail in
        // a scratch home; its JSON still lists every row.
        let output = self
            .command(set)
            .env_remove(MACOS_TEMPLATE_VAR)
            .args(["doctor", "--json"])
            .output()
            .expect("doctor");
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains(SECRET),
            "doctor printed a pass-listed value"
        );
        let rows: Value = serde_json::from_slice(&output.stdout).expect("doctor JSON");
        rows.as_array()
            .expect("doctor rows")
            .iter()
            .find(|row| row["check"] == "env-pass")
            .cloned()
            .unwrap_or_else(|| panic!("no env-pass row: {rows}"))
    }
}

#[cfg(unix)]
impl Fixture {
    fn clock_env(&self, contents: &str, mode: u32) {
        use std::os::unix::fs::PermissionsExt;

        let path = self.home.join(".orbit/clock.env");
        fs::write(&path, contents).expect("write clock.env");
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("chmod clock.env");
    }

    fn tick_with(&self, set: &[(&str, &str)], dry_run: bool) -> (Value, String) {
        if !dry_run {
            self.submitted.set(true);
        }
        let mut command = self.command(set);
        command.args(["clock", "tick", "--json"]);
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.output().expect("clock tick");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            output.status.success(),
            "clock tick failed: {stdout}{stderr}"
        );
        assert!(
            [SECRET, AMBIENT_SECRET]
                .iter()
                .all(|secret| { !stdout.contains(secret) && !stderr.contains(secret) }),
            "clock tick printed a clock.env value: {stdout}{stderr}"
        );
        (serde_json::from_str(&stdout).expect("tick JSON"), stderr)
    }

    fn tick(&self) -> (Value, String) {
        self.tick_with(&[], false)
    }

    fn clock_probe(&self) {
        use std::os::unix::fs::PermissionsExt;

        // This fixed executor checks its actual environment after both detached
        // worker and provider dispatch. It emits only boolean results.
        let provider = self.home.join("codex");
        fs::write(&provider, format!(
            "#!/bin/sh\ncat >/dev/null\n\
             file=false; ambient=false; empty=false; filtered=false\n\
             [ \"${{{UNSET}-}}\" = '{SECRET}' ] && file=true\n\
             [ \"${{{SET}-}}\" = '{AMBIENT_SECRET}' ] && ambient=true\n\
             [ \"${{{EMPTY}-}}\" = '{SECRET}' ] && empty=true\n\
             [ \"${{{NOT_PASSED}+present}}\" != present ] && filtered=true\n\
             printf '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{\"file\":%s,\"ambient\":%s,\"empty\":%s,\"filtered\":%s}},\"error\":null}}\\n' \"$file\" \"$ambient\" \"$empty\" \"$filtered\"\n"
        )).expect("write credential probe");
        fs::set_permissions(&provider, fs::Permissions::from_mode(0o755)).unwrap();
        let root = self.home.join(".orbit");
        fs::write(
            root.join("resources/executors/codex.yaml"),
            serde_json::json!({
                "schemaVersion": 2, "kind": "Executor", "metadata": {"name": "codex"},
                "spec": {"executor_type": "direct_agent", "command": provider,
                    "args": [], "sandbox": "off", "env": {}}
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            root.join(format!("resources/jobs/{JOB}.yaml")),
            serde_json::json!({
                "schemaVersion": 2, "kind": "Job", "metadata": {"name": JOB},
                "spec": {"state": "enabled", "kind": "workflow", "steps": [{
                    "id": "probe", "spec": {"type": "agent_loop", "provider": "codex",
                        "backend": "cli", "description": "Probe the child environment",
                        "instruction": "Return the fixed fixture response",
                        "wall_clock_timeout_seconds": 10}
                }]}
            })
            .to_string(),
        )
        .unwrap();
        fs::write(self.repo.join(".orbit/routines/clock-env-fixture.yaml"), format!(
            "schemaVersion: 1\nname: clock-env-fixture\nenabled: true\ntrigger: {{ cron: '* * * * *' }}\ntarget: job:{JOB}\n"
        )).unwrap();
    }
}

fn warning_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|line| line.contains("execution.env.pass"))
        .collect()
}

fn assert_warning_has_no_repeated_spaces(warning: &str) {
    assert!(
        !warning.as_bytes().windows(2).any(|spaces| spaces == b"  "),
        "unset env.pass warning contains consecutive spaces: {warning}"
    );
}

fn assert_recorded(fixture: &Fixture, started: &Value, unset: &[&str]) {
    let run_id = started["run_id"].as_str().expect("run id");
    let shown = fixture.show(run_id);
    let text = String::from_utf8_lossy(&shown.stdout);
    assert!(
        !text.contains(SECRET),
        "run show printed a pass-listed value"
    );
    let shown: Value = serde_json::from_str(&text).expect("run show JSON");
    assert_eq!(shown["run"]["env_pass_unset"], serde_json::json!(unset));
    assert_eq!(
        shown["pipeline_state"]["env_pass_unset"]
            .as_array()
            .map_or(0, Vec::len),
        unset.len(),
        "the run's persisted state lists the unset names"
    );
}

fn job_start_warns_once_naming_only_the_unset_variable_and_records_it() {
    let fixture = Fixture::new();
    let (started, stderr) = fixture.start(&[(SET, SECRET)], &["run", "job", JOB, "--json"]);
    let warnings = warning_lines(&stderr);
    assert_eq!(warnings.len(), 1, "one warning per start: {stderr}");
    assert!(warnings[0].contains(UNSET), "{stderr}");
    assert_warning_has_no_repeated_spaces(warnings[0]);
    assert!(
        !warnings[0].contains(SET),
        "the set variable is not named as unset: {stderr}"
    );
    assert_recorded(&fixture, &started, &[UNSET]);

    let text = fixture
        .command(&[(SET, SECRET)])
        .args(["run", "show", started["run_id"].as_str().unwrap()])
        .output()
        .expect("run show text");
    assert!(
        String::from_utf8_lossy(&text.stdout).contains(&format!("Unset env: {UNSET}")),
        "run show names the unset variable: {text:?}"
    );
}

/// A drain or ship start reports the unset name with its other notices: in
/// the JSON receipt's `warning`, and as a `Warning:` line in text, never as a
/// bare stderr line.
fn drain_and_ship_starts_report_the_unset_variable_and_record_it() {
    let fixture = Fixture::new();
    // Both CLI workflow entry points launch the worker from the installed
    // binary, so install the tested one the way the detached-worker tests do.
    let installed = fixture.home.join(".orbit/bin/orbit");
    fs::create_dir_all(installed.parent().unwrap()).expect("installation directory");
    fs::copy(env!("CARGO_BIN_EXE_orbit"), &installed).expect("install tested binary");

    let (started, stderr) = fixture.start(&[(SET, SECRET)], &["run", "auto", "--json"]);
    assert!(warning_lines(&stderr).is_empty(), "{stderr}");
    let receipt = started["warning"].as_str().unwrap_or_default();
    let warnings = warning_lines(receipt);
    assert_eq!(warnings.len(), 1, "one warning per start: {started}");
    assert!(warnings[0].contains(UNSET), "{started}");
    assert!(
        !warnings[0].contains(SET),
        "the set variable is not named as unset: {started}"
    );
    assert_warning_has_no_repeated_spaces(warnings[0]);
    assert_recorded(&fixture, &started, &[UNSET]);

    fixture.submitted.set(true);
    let output = fixture
        .command(&[(SET, SECRET)])
        .args(["run", "ship", "--mode", "local"])
        .output()
        .expect("spawn orbit");
    assert!(output.status.success(), "ship failed: {output:?}");
    let stdout = String::from_utf8(output.stdout).expect("stdout");
    let stderr = String::from_utf8(output.stderr).expect("stderr");
    assert!(warning_lines(&stderr).is_empty(), "{stderr}");
    assert!(!stdout.contains(SECRET), "ship printed a pass-listed value");
    let warnings = warning_lines(&stdout);
    assert!(
        warnings.len() == 1 && warnings[0].starts_with("Warning: ") && warnings[0].contains(UNSET),
        "the unset name is a `Warning:` line with the ship's notices: {stdout}"
    );
    let run_id = stdout
        .lines()
        .find_map(|line| line.strip_prefix("Run ID: "))
        .unwrap_or_else(|| panic!("ship names its run: {stdout}"));
    assert_recorded(&fixture, &serde_json::json!({ "run_id": run_id }), &[UNSET]);
}

fn start_with_every_pass_listed_variable_set_is_silent_and_records_nothing() {
    let fixture = Fixture::new();
    let (started, stderr) = fixture.start(
        &[(SET, SECRET), (UNSET, SECRET)],
        &["run", "job", JOB, "--json"],
    );
    assert!(warning_lines(&stderr).is_empty(), "{stderr}");
    assert_recorded(&fixture, &started, &[]);
}

fn doctor_warns_for_an_unset_pass_listed_variable_and_is_ok_when_all_are_set() {
    let fixture = Fixture::new();
    let unset = fixture.doctor_row(&[(SET, SECRET)]);
    assert_eq!(unset["status"], "warning", "{unset}");
    assert!(
        unset["message"].as_str().unwrap().contains(UNSET),
        "{unset}"
    );
    assert!(
        !unset["message"].as_str().unwrap().contains(SET),
        "the set variable is not reported: {unset}"
    );
    let hint = unset["remediation"].as_str().unwrap_or_default();
    assert!(
        hint.contains("login shell"),
        "doctor hints at the cause: {unset}"
    );

    let ok = fixture.doctor_row(&[(SET, SECRET), (UNSET, SECRET)]);
    assert_eq!(ok["status"], "ok", "{ok}");
}

/// `clock.env` counts as held for `env-pass` [ORB-25291]: evaluated without the
/// variable in-process while `clock.env` names it, doctor no longer reports it;
/// a name absent from both is still reported. Values never reach the output.
#[cfg(unix)]
#[test]
fn doctor_treats_clock_env_supplied_names_as_held() {
    let fixture = Fixture::new();
    fixture.clock_env(&format!("{UNSET}={SECRET}\n"), 0o600);

    // UNSET is absent from this process but held in clock.env, so clock-started
    // runs receive it. An `ok` here is also no `host_unhealthy` item for
    // attention, which only reports `warning`/`error` rows.
    let row = fixture.doctor_row(&[(SET, SECRET)]);
    assert_eq!(row["status"], "ok", "clock.env supplies {UNSET}: {row}");
    let message = row["message"].as_str().unwrap_or_default();
    let remediation = row["remediation"].as_str().unwrap_or_default();
    assert!(
        !message.contains(UNSET),
        "a clock-supplied name is not reported as unset: {row}"
    );
    assert!(
        !message.contains(SECRET) && !remediation.contains(SECRET),
        "a clock.env value reached the row: {row}"
    );

    // A name absent from both the process and clock.env is still reported.
    fixture.pass_list(&["HOME", "PATH", UNSET, SET, EMPTY]);
    let row = fixture.doctor_row(&[(SET, SECRET)]);
    assert_eq!(
        row["status"], "warning",
        "a name missing everywhere warns: {row}"
    );
    let message = row["message"].as_str().unwrap_or_default();
    let remediation = row["remediation"].as_str().unwrap_or_default();
    assert!(message.contains(EMPTY), "{row}");
    assert!(
        !message.contains(UNSET),
        "the clock-supplied name stays held while the missing one warns: {row}"
    );
    assert!(
        !message.contains(SECRET) && !remediation.contains(SECRET),
        "a clock.env value reached the row: {row}"
    );
    assert!(
        remediation.contains("clock.env") && remediation.contains("evaluating process"),
        "the remediation names the judged environment: {row}"
    );
}

/// `execution.env.login_auth` names providers authenticated by their CLI login
/// [ORB-25799]: doctor skips those providers' pass-listed credential variables
/// and still warns for every other unset name. Orbit reads no credential.
#[test]
fn doctor_skips_login_authenticated_provider_credentials() {
    const CLAUDE_VARS: [&str; 2] = ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"];
    let fixture = Fixture::new();
    fixture.pass_list(&["HOME", "PATH", CLAUDE_VARS[0], CLAUDE_VARS[1]]);
    let row = |fixture: &Fixture| {
        let output = fixture
            .command(&[])
            .env_remove(MACOS_TEMPLATE_VAR)
            .env_remove(CLAUDE_VARS[0])
            .env_remove(CLAUDE_VARS[1])
            .args(["doctor", "--json"])
            .output()
            .expect("doctor");
        let rows: Value = serde_json::from_slice(&output.stdout).expect("doctor JSON");
        rows.as_array()
            .expect("doctor rows")
            .iter()
            .find(|row| row["check"] == "env-pass")
            .cloned()
            .unwrap_or_else(|| panic!("no env-pass row: {rows}"))
    };

    let unset = row(&fixture);
    assert_eq!(
        unset["status"], "warning",
        "key unset warns as before: {unset}"
    );
    let message = unset["message"].as_str().unwrap_or_default();
    assert!(
        CLAUDE_VARS.iter().all(|name| message.contains(name)),
        "{unset}"
    );

    fixture.config_login_auth(&["claude"]);
    let covered = row(&fixture);
    assert_eq!(
        covered["status"], "ok",
        "claude login covers both: {covered}"
    );

    // A provider the key does not name keeps warning for its variables.
    fixture.config_login_auth(&["codex"]);
    let other = row(&fixture);
    assert_eq!(other["status"], "warning", "{other}");
    assert!(
        other["message"]
            .as_str()
            .unwrap_or_default()
            .contains(CLAUDE_VARS[0]),
        "{other}"
    );
}

/// A crew whose `env` source the effective environment lacks is named
/// (crew and source, never a value) at a job start and on the run, a drain's
/// window excludes it, and `orbit doctor` reports it until the source is set.
fn crew_env_source_unset_is_warned_recorded_excluded_and_reported() {
    let fixture = Fixture::new();
    let entry = format!("OPENAI_API_KEY={CREW_SOURCE}");
    fixture.crew_env("sol-credits", &entry);
    let pass_set = [(SET, SECRET), (UNSET, SECRET)];

    let (started, stderr) = fixture.start(&pass_set, &["run", "job", JOB, "--json"]);
    let warnings: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains("sol-credits"))
        .collect();
    assert_eq!(warnings.len(), 1, "one crew warning per start: {stderr}");
    assert!(
        warnings[0].contains(CREW_SOURCE) && warnings[0].contains("OPENAI_API_KEY"),
        "the warning names the source and the variable it feeds: {stderr}"
    );
    let shown = fixture.show(started["run_id"].as_str().expect("run id"));
    let shown: Value = serde_json::from_slice(&shown.stdout).expect("run show JSON");
    assert_eq!(
        shown["run"]["crew_env_unset"],
        serde_json::json!([{ "crew": "sol-credits", "env": [entry] }]),
        "the run records the crew and its unset entry, names only"
    );

    #[cfg(unix)]
    {
        let supplied = Fixture::new();
        supplied.crew_env("sol-credits", &format!("OPENAI_API_KEY={CREW_SOURCE}"));
        supplied.clock_env(&format!("{CREW_SOURCE}={SECRET}\n"), 0o600);
        let (job, stderr) = supplied.start(&pass_set, &["run", "job", JOB, "--json"]);
        assert!(!stderr.contains(CREW_SOURCE));
        let output = supplied.show(job["run_id"].as_str().unwrap());
        assert!(!String::from_utf8_lossy(&output.stdout).contains(SECRET));
        let shown: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(shown["run"]["crew_env_unset"], serde_json::json!([]));
    }

    let installed = fixture.home.join(".orbit/bin/orbit");
    fs::create_dir_all(installed.parent().unwrap()).expect("installation directory");
    fs::copy(env!("CARGO_BIN_EXE_orbit"), &installed).expect("install tested binary");
    let (drain, _) = fixture.start(&pass_set, &["run", "auto", "--json"]);
    assert!(
        drain["warning"]
            .as_str()
            .is_some_and(|warning| warning.contains("sol-credits")),
        "the drain receipt names the excluded crew: {drain}"
    );
    let shown = fixture.show(drain["run_id"].as_str().expect("drain run id"));
    let shown: Value = serde_json::from_slice(&shown.stdout).expect("drain show JSON");
    let window: Vec<&str> = shown["run"]["input"]["allowed_crews"]
        .as_array()
        .map(|crews| crews.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    assert!(
        window.contains(&"sol") && !window.contains(&"sol-credits"),
        "the drain's window excludes only the crew whose source is unset: {window:?}"
    );

    let unset = fixture.doctor_row(&pass_set);
    assert_eq!(unset["status"], "warning", "{unset}");
    assert!(
        unset["message"]
            .as_str()
            .is_some_and(|message| message.contains("sol-credits") && message.contains(CREW_SOURCE)),
        "{unset}"
    );
    let ok = fixture.doctor_row(&[(SET, SECRET), (UNSET, SECRET), (CREW_SOURCE, SECRET)]);
    assert_eq!(ok["status"], "ok", "{ok}");
}

#[cfg(target_os = "linux")]
#[test]
fn doctor_does_not_warn_for_unset_template_defaults_after_fresh_init() {
    let fixture = Fixture::new_with_template_defaults();
    let row = fixture.doctor_row(&[]);
    assert_eq!(
        row["status"], "ok",
        "template defaults should not warn: {row}"
    );
    assert!(
        !row["message"]
            .as_str()
            .unwrap_or_default()
            .contains(MACOS_TEMPLATE_VAR),
        "the macOS-only template name is absent on Linux: {row}"
    );
}

#[cfg(unix)]
fn set_worker_containment(fixture: &Fixture, enabled: bool) {
    let path = fixture.home.join(".orbit/config.toml");
    let mut config: DocumentMut = fs::read_to_string(&path)
        .expect("read config")
        .parse()
        .expect("parse config");
    config["machine"]["worker_containment"] = value(enabled);
    fs::write(&path, config.to_string()).expect("write containment");
}

/// A pass-listed ambient credential reaches the worker's provider child, and
/// that child's argv does not carry the value [ORB-15175].
///
/// Containment is off: this fixture has no seam onto `systemd-run` argv. The
/// scoped command's argv contract is the orbit-core worker test. The provider
/// script stands in for the agent the worker launches after the policy is
/// applied.
#[cfg(unix)]
#[test]
fn admitted_ambient_credential_reaches_the_uncontained_worker_child() {
    const CHILD: &str = "env_pass_warning::admitted_ambient_credential_worker_child";
    let temp = tempdir().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", CHILD, "--ignored", "--nocapture"]);
    let output = test_env::run_child_test(&mut command, CHILD, temp.path());
    test_env::assert_child_test_passed(CHILD, output.status, &output.stdout, &output.stderr);
}

#[cfg(unix)]
#[test]
#[ignore = "isolated ambient credential worker boundary"]
fn admitted_ambient_credential_worker_child() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let fixture = Fixture::new();
    fixture.pass_list(&["HOME", "PATH", SET]);
    set_worker_containment(&fixture, false);
    let provider = fixture.home.join("codex");
    fs::write(
        &provider,
        format!(
            "#!/bin/sh\ncat >/dev/null\n\
             present=false; filtered=false; argv_clean=true\n\
             [ \"${{{SET}-}}\" = '{AMBIENT_SECRET}' ] && present=true\n\
             [ \"${{{NOT_PASSED}+present}}\" != present ] && filtered=true\n\
             for arg in \"$@\"; do\n\
               case \"$arg\" in *'{AMBIENT_SECRET}'*) argv_clean=false ;; esac\n\
             done\n\
             printf '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{\"present\":%s,\"filtered\":%s,\"argv_clean\":%s}},\"error\":null}}\\n' \
             \"$present\" \"$filtered\" \"$argv_clean\"\n"
        ),
    )
    .expect("write credential probe");
    fs::set_permissions(&provider, fs::Permissions::from_mode(0o755)).unwrap();
    let root = fixture.home.join(".orbit");
    fs::write(
        root.join("resources/executors/codex.yaml"),
        serde_json::json!({
            "schemaVersion": 2, "kind": "Executor", "metadata": {"name": "codex"},
            "spec": {"executor_type": "direct_agent", "command": provider,
                "args": [], "sandbox": "off", "env": {}}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        root.join(format!("resources/jobs/{JOB}.yaml")),
        serde_json::json!({
            "schemaVersion": 2, "kind": "Job", "metadata": {"name": JOB},
            "spec": {"state": "enabled", "kind": "workflow", "steps": [{
                "id": "probe", "spec": {"type": "agent_loop", "provider": "codex",
                    "backend": "cli", "description": "Probe the child environment",
                    "instruction": "Return the fixed fixture response",
                    "wall_clock_timeout_seconds": 30}
            }]}
        })
        .to_string(),
    )
    .unwrap();

    let (started, stderr) = fixture.start(
        &[(SET, AMBIENT_SECRET), (NOT_PASSED, AMBIENT_SECRET)],
        &["run", "job", JOB, "--json"],
    );
    assert!(
        !stderr.contains(AMBIENT_SECRET),
        "job start printed the credential: {stderr}"
    );
    let id = started["run_id"].as_str().expect("run id");
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let output = fixture.show(id);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let shown_stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stdout.contains(AMBIENT_SECRET) && !shown_stderr.contains(AMBIENT_SECRET),
            "run observation printed the credential"
        );
        assert!(
            output.status.success(),
            "run show failed: {stdout}{shown_stderr}"
        );
        let shown: Value = serde_json::from_str(&stdout).unwrap();
        if shown["run"]["state"] == "success" {
            let probe = &shown["pipeline_state"]["pipeline"]["probe"];
            assert_eq!(
                probe["present"], true,
                "admitted credential did not reach the child environment: {shown}"
            );
            assert_eq!(
                probe["filtered"], true,
                "a name outside the pass list reached the child: {shown}"
            );
            assert_eq!(
                probe["argv_clean"], true,
                "the credential appeared on the child argv: {shown}"
            );
            break;
        }
        assert!(
            !matches!(
                shown["run"]["state"].as_str(),
                Some("failed" | "cancelled" | "interrupted")
            ),
            "credential worker ended unsuccessfully: {shown}"
        );
        assert!(
            Instant::now() < deadline,
            "credential worker did not succeed: {shown}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The launchd/systemd clock holds no login environment, so `clock.env` is its
/// only source of operator credentials [ORB-15154]. Only pass-listed names are
/// loaded, and a file other users can read is refused outright.
#[cfg(unix)]
#[test]
fn clock_tick_loads_only_pass_listed_names_from_an_owner_only_clock_env() {
    let fixture = Fixture::new();
    fixture.clock_env(
        &format!("{UNSET}={SECRET}\nNOT_PASS_LISTED={SECRET}\n# {SET}=ignored\n"),
        0o600,
    );
    let (tick, stderr) = fixture.tick();
    assert_eq!(
        tick["clock_env_loaded"],
        serde_json::json!([UNSET]),
        "only the pass-listed name is loaded: {tick} {stderr}"
    );
    assert!(!stderr.contains("clock.env"), "{stderr}");

    fixture.clock_env(&format!("{UNSET}={SECRET}\n"), 0o644);
    let (tick, stderr) = fixture.tick();
    assert_eq!(tick["clock_env_loaded"], serde_json::json!([]), "{tick}");
    assert!(
        stderr.contains("clock.env") && stderr.contains("chmod 600"),
        "a group/world-readable file is refused with its fix: {stderr}"
    );
}

/// A writable CLI open still reports an operator-repairable `clock.env` and its
/// fix. Only the sandbox's `/dev/null` mask is silent [ORB-40294].
#[cfg(unix)]
#[test]
fn writable_cli_open_still_reports_a_refused_clock_env_with_its_fix() {
    let fixture = Fixture::new();
    fixture.clock_env(&format!("{UNSET}={SECRET}\n"), 0o644);
    let (started, stderr) = fixture.start(&[(SET, SECRET)], &["run", "job", JOB, "--json"]);
    assert!(
        stderr.contains("clock.env was not applied") && stderr.contains("chmod 600"),
        "a group-readable clock.env is reported with its fix: {stderr}"
    );
    assert!(started["run_id"].is_string(), "{started}");
}

#[cfg(unix)]
#[test]
fn clock_credentials_reach_workers_with_ambient_precedence_and_dry_run_loads_nothing() {
    const CHILD: &str = "env_pass_warning::clock_worker_credentials_child";
    // The clock's worker runs its provider under Seatbelt on macOS, which a
    // nested agent sandbox refuses to apply [ORB-15409]. Guard here, not in
    // the child, so the deferrable notice reaches this run's output.
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::EnvSnapshot::capture(),
        "clock_credentials_reach_workers_with_ambient_precedence_and_dry_run_loads_nothing",
    ) {
        return;
    }
    let temp = tempdir().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", CHILD, "--ignored", "--nocapture"]);
    let output = test_env::run_child_test(&mut command, CHILD, temp.path());
    test_env::assert_child_test_passed(CHILD, output.status, &output.stdout, &output.stderr);
}

#[cfg(unix)]
#[test]
#[ignore = "isolated clock worker credential boundary"]
fn clock_worker_credentials_child() {
    let fixture = Fixture::new();
    fixture.pass_list(&["HOME", "PATH", UNSET, SET, EMPTY]);
    fixture.clock_env(
        &format!("{UNSET}={SECRET}\n{SET}={SECRET}\n{EMPTY}={SECRET}\n{NOT_PASSED}={SECRET}\n"),
        0o600,
    );
    fixture.clock_probe();

    let ambient = [(SET, AMBIENT_SECRET), (EMPTY, "")];
    let (dry, _) = fixture.tick_with(&ambient, true);
    assert_eq!(dry["clock_env_loaded"], serde_json::json!([]));
    assert!(
        dry["reports"]
            .as_array()
            .unwrap()
            .iter()
            .all(|report| report["run_id"].is_null())
    );

    // A new routine first records its baseline. Seed a due cursor in this
    // isolated process so the real clock fires without waiting a minute.
    let connection = rusqlite::Connection::open(fixture.home.join(".orbit/orbit.db")).unwrap();
    let baseline = (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
    connection
        .execute(
            "INSERT INTO routine_cursors (routine_name, baseline_at, last_slot, updated_at) \
         VALUES ('clock-env-fixture', ?1, NULL, ?1)",
            rusqlite::params![baseline],
        )
        .unwrap();
    drop(connection);

    let (tick, _) = fixture.tick_with(&ambient, false);
    assert_eq!(tick["clock_env_loaded"], serde_json::json!([UNSET, EMPTY]));
    let run = tick["reports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|report| report["routine"] == "clock-env-fixture")
        .unwrap_or_else(|| panic!("credential probe routine missing: {tick}"));
    let id = run["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("probe did not fire: {tick}"));
    assert_probe_environment(&fixture, id);

    // A non-login CLI launch must pass the same defaults to its detached worker.
    let (started, stderr) = fixture.start(&ambient, &["run", "job", JOB, "--json"]);
    assert!(warning_lines(&stderr).is_empty(), "{stderr}");
    assert!(!stderr.contains(AMBIENT_SECRET));
    assert_probe_environment(&fixture, started["run_id"].as_str().unwrap());

    fixture.clock_env(&format!("{UNSET}={SECRET}\n"), 0o644);
    let (started, _) = fixture.start(&ambient, &["run", "job", JOB, "--json"]);
    assert_recorded(&fixture, &started, &[EMPTY, UNSET]);
}

#[cfg(unix)]
fn assert_probe_environment(fixture: &Fixture, id: &str) {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let output = fixture.show(id);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            [SECRET, AMBIENT_SECRET]
                .iter()
                .all(|secret| { !stdout.contains(secret) && !stderr.contains(secret) }),
            "run observation printed a credential"
        );
        assert!(output.status.success(), "run show failed: {stdout}{stderr}");
        let shown: Value = serde_json::from_str(&stdout).unwrap();
        if shown["run"]["state"] == "success" {
            assert_eq!(shown["run"]["env_pass_unset"], serde_json::json!([]));
            for invariant in ["file", "ambient", "empty", "filtered"] {
                assert_eq!(
                    shown["pipeline_state"]["pipeline"]["probe"][invariant], true,
                    "worker/provider environment invariant {invariant}: {shown}"
                );
            }
            break;
        }
        assert!(
            !matches!(
                shown["run"]["state"].as_str(),
                Some("failed" | "cancelled" | "interrupted")
            ),
            "clock worker ended unsuccessfully: {shown}"
        );
        assert!(
            Instant::now() < deadline,
            "clock worker did not succeed: {shown}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(unix)]
#[test]
fn clock_credential_loader_preserves_the_process_environment_with_a_background_reader() {
    const CHILD: &str = "env_pass_warning::clock_credential_loader_child";
    let fixture = Fixture::new();
    fixture.clock_env(
        &format!("{UNSET}={SECRET}\n{SET}={SECRET}\n{EMPTY}={SECRET}\n"),
        0o600,
    );
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", CHILD, "--ignored", "--nocapture"])
        .env("HOME", &fixture.home)
        .env(SET, AMBIENT_SECRET)
        .env(EMPTY, "")
        .env_remove(UNSET);
    let output =
        test_env::run_child_test(&mut command, CHILD, fixture._temp.as_ref().unwrap().path());
    test_env::assert_child_test_passed(CHILD, output.status, &output.stdout, &output.stderr);
}

#[cfg(unix)]
#[test]
#[ignore = "isolated credential-loader boundary"]
fn clock_credential_loader_child() {
    let root = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".orbit");
    std::thread::scope(|scope| {
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let (finish, finished) = std::sync::mpsc::sync_channel(1);
        let reader = scope.spawn(move || {
            ready.send(()).unwrap();
            finished.recv().unwrap();
            assert!(
                std::env::var_os(UNSET).is_none(),
                "loader must not export into the process"
            );
            assert_eq!(std::env::var(SET).unwrap(), AMBIENT_SECRET);
            assert_eq!(std::env::var(EMPTY).unwrap(), "");
        });
        started.recv().unwrap();
        let entries = orbit_common::security::operator_env::load_clock_env(
            &orbit_common::EnvSnapshot::capture(),
            &root,
            &[UNSET.to_string(), SET.to_string(), EMPTY.to_string()],
        )
        .unwrap();
        assert_eq!(
            entries,
            [
                (UNSET.to_string(), SECRET.to_string()),
                (EMPTY.to_string(), SECRET.to_string())
            ]
        );
        let policy = orbit_config::ResolvedConfig::load(
            &orbit_common::EnvSnapshot::capture(),
            &orbit_config::ConfigRoots::global_only(&root),
        )
        .unwrap()
        .execution_env
        .with_defaults(&entries);
        let environment: std::collections::BTreeMap<_, _> =
            policy.agent_subprocess_env(&[EMPTY]).into_iter().collect();
        assert_eq!(environment.get(UNSET).map(String::as_str), Some(SECRET));
        assert_eq!(
            environment.get(SET).map(String::as_str),
            Some(AMBIENT_SECRET)
        );
        assert_eq!(
            environment.get(EMPTY).map(String::as_str),
            Some(""),
            "another workspace's default cannot be admitted through provider extras"
        );
        assert!(policy.unset_pass_names().is_empty());
        let diagnostic = format!("{policy:?}");
        assert!(
            !diagnostic.contains(SECRET) && !diagnostic.contains(AMBIENT_SECRET),
            "policy diagnostics must omit credential values"
        );
        finish.send(()).unwrap();
        reader.join().unwrap();
    });
}

#[test]
fn pass_list_warning_contracts() {
    for (name, check) in [
        (
            "job_start_warns_once_naming_only_the_unset_variable_and_records_it",
            job_start_warns_once_naming_only_the_unset_variable_and_records_it as fn(),
        ),
        (
            "drain_and_ship_starts_report_the_unset_variable_and_record_it",
            drain_and_ship_starts_report_the_unset_variable_and_record_it as fn(),
        ),
        (
            "start_with_every_pass_listed_variable_set_is_silent_and_records_nothing",
            start_with_every_pass_listed_variable_set_is_silent_and_records_nothing as fn(),
        ),
        (
            "doctor_warns_for_an_unset_pass_listed_variable_and_is_ok_when_all_are_set",
            doctor_warns_for_an_unset_pass_listed_variable_and_is_ok_when_all_are_set as fn(),
        ),
        (
            "crew_env_source_unset_is_warned_recorded_excluded_and_reported",
            crew_env_source_unset_is_warned_recorded_excluded_and_reported as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}
