//! `orbit workspace readiness` [ORB-30350]: a replica checkout's report lists
//! its eight rows in order, each doctor-backed row carries the state of the
//! `orbit doctor` row it reads in the same checkout, for a failing (`forge` on
//! a pull-request replica whose only remote is a local path) and a passing
//! case (`forge` on one whose remote names a forge host), and an owner
//! checkout is refused with its role.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use tempfile::{TempDir, tempdir};

const OWNER_MACHINE: &str = "hm_fixture_remote";

const ROWS: [&str; 8] = [
    "registered",
    "owner-host",
    "owner-probe",
    "forge",
    "providers",
    "clock",
    "pull",
    "drain",
];

struct Fixture {
    _root: TempDir,
    home: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    /// A checkout whose `origin` is `origin`, or a local bare repository
    /// when `None`, registered with `workspace`.
    fn new(origin: Option<&str>, workspace: &[&str]) -> Self {
        let root = tempdir().expect("fixture root");
        let home = root.path().join("home");
        let repo = root.path().join("repo");
        let bare = root.path().join("origin.git");
        fs::create_dir_all(&home).expect("home");
        crate::git_repo::init(&repo);
        fs::write(repo.join("README.md"), "fixture\n").expect("readme");
        crate::git_repo::run(&repo, &["add", "README.md"]);
        crate::git_repo::run(&repo, &["commit", "-m", "seed"]);
        let origin = origin.unwrap_or_else(|| {
            crate::git_repo::run(root.path(), &["init", "--bare", bare.to_str().unwrap()]);
            bare.to_str().unwrap()
        });
        crate::git_repo::run(&repo, &["remote", "add", "origin", origin]);
        let fixture = Self {
            _root: root,
            home,
            repo,
        };
        fixture.orbit(&[
            "init",
            "--non-interactive",
            "--skip-host-prerequisites",
            "--machine-name",
            "readiness-host",
            "--task-prefix",
            "RDY",
        ]);
        let mut args = vec!["workspace", "init", "--name", "readiness"];
        args.extend_from_slice(workspace);
        assert!(
            fixture.orbit(&args).status.success(),
            "workspace init {workspace:?}"
        );
        fixture
    }

    fn orbit(&self, args: &[&str]) -> std::process::Output {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env_remove("ORBIT_HOME")
            .timeout(test_env::FIXTURE_STEP_DEADLINE)
            .args(args)
            .output()
            .expect("spawn orbit")
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.orbit(args);
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "{args:?} stdout is not JSON ({error}): {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        })
    }

    /// The readiness rows by name, and the `orbit doctor` rows by check.
    fn report_and_doctor(&self) -> (Vec<Value>, Vec<Value>) {
        let report = self.json(&["workspace", "readiness", "--json"]);
        let rows = report["rows"].as_array().expect("rows").clone();
        let names = rows
            .iter()
            .map(|row| row["name"].as_str().expect("row name"))
            .collect::<Vec<_>>();
        assert_eq!(names, ROWS, "{report}");
        assert_eq!(report["owner_machine_id"], OWNER_MACHINE, "{report}");
        let doctor = self.json(&["doctor", "--json"]);
        (rows, doctor.as_array().expect("doctor rows").clone())
    }
}

fn row<'a>(rows: &'a [Value], name: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no row {name}"))
}

/// Doctor's status on the report's scale.
fn doctor_state(doctor: &[Value], check: &str) -> &'static str {
    let status = doctor
        .iter()
        .find(|row| row["check"] == check)
        .unwrap_or_else(|| panic!("doctor has no {check} row"))["status"]
        .as_str()
        .expect("doctor status");
    match status {
        "ok" | "info" => "pass",
        "warning" => "warn",
        "error" => "fail",
        "skipped" => "skipped",
        other => panic!("unknown doctor status {other}"),
    }
}

/// Each single-check row's state is its doctor row's, and its message and
/// fix are that row's own.
fn assert_doctor_parity(rows: &[Value], doctor: &[Value]) {
    for (name, check) in [
        ("owner-host", "hosts"),
        ("forge", "forge-remote"),
        ("clock", "clock-unit"),
    ] {
        let source = doctor.iter().find(|row| row["check"] == check).unwrap();
        let row = row(rows, name);
        assert_eq!(
            row["state"],
            doctor_state(doctor, check),
            "{name}: {row} vs {source}"
        );
        assert_eq!(row["message"], source["message"], "{name}");
        assert_eq!(row["checks"], serde_json::json!([check]), "{name}");
        if row["state"] != "pass" {
            assert_eq!(row["fix"], source["remediation"], "{name}");
        }
    }
    // `pull` takes the worst of its three rows: fail, warn, skipped, pass.
    let rank = |state: &str| {
        ["pass", "skipped", "warn", "fail"]
            .iter()
            .position(|s| *s == state)
    };
    let worst = ["pull-gates", "pull-protocol", "pull-settlements"]
        .into_iter()
        .map(|check| doctor_state(doctor, check))
        .max_by_key(|state| rank(state))
        .unwrap();
    assert_eq!(row(rows, "pull")["state"], worst);
}

#[test]
fn replica_readiness_rows_carry_the_state_of_the_checks_they_read() {
    // Failing case: a pull-request replica whose only remote is a local path.
    let pr = Fixture::new(
        None,
        &[
            "--role",
            "replica",
            "--owner",
            OWNER_MACHINE,
            "--ship-mode",
            "pr",
        ],
    );
    let output = pr.orbit(&["workspace", "readiness"]);
    assert_eq!(output.status.code(), Some(1), "a failing row exits 1");
    let text = String::from_utf8_lossy(&output.stdout);
    for name in ROWS {
        assert!(text.contains(name), "text names {name}: {text}");
    }
    let (rows, doctor) = pr.report_and_doctor();
    assert_doctor_parity(&rows, &doctor);
    assert_eq!(row(&rows, "registered")["state"], "pass");
    assert_ne!(
        row(&rows, "forge")["state"],
        "pass",
        "forge-remote refuses a local-path origin"
    );
    // No host entry reaches the owner, so the preflight `--pull` runs fails.
    let probe = row(&rows, "owner-probe");
    assert_eq!(probe["state"], "fail", "{probe}");
    assert_eq!(probe["fix"], "orbit host add <ssh-target>", "{probe}");
    // Nothing has pulled yet.
    assert_eq!(row(&rows, "drain")["state"], "skipped");

    // Passing case: the same replica with a remote on a forge host.
    let forge = Fixture::new(
        Some("https://github.com/example/readiness.git"),
        &[
            "--role",
            "replica",
            "--owner",
            OWNER_MACHINE,
            "--ship-mode",
            "pr",
        ],
    );
    let (rows, doctor) = forge.report_and_doctor();
    assert_doctor_parity(&rows, &doctor);
    assert_eq!(doctor_state(&doctor, "forge-remote"), "pass");
    assert_eq!(row(&rows, "forge")["state"], "pass");
    assert_eq!(row(&rows, "providers")["state"], "pass");
}

#[test]
fn an_owner_checkout_is_refused_with_its_role() {
    let owner = Fixture::new(None, &[]);
    let output = owner.orbit(&["workspace", "readiness", "--json"]);
    assert!(!output.status.success());
    let error: Value = serde_json::from_slice(&output.stderr)
        .or_else(|_| serde_json::from_slice(&output.stdout))
        .unwrap_or_else(|_| {
            panic!(
                "one JSON error: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
    assert_eq!(error["code"], "not_replica_checkout", "{error}");
    assert!(
        error["error"].as_str().unwrap().contains("role is `owner`"),
        "{error}"
    );
}
