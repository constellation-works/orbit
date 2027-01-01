//! `orbit workspace readiness` [ORB-30350]: a replica checkout's report lists
//! its eight rows in order, each doctor-backed row carries the state of the
//! `orbit doctor` row it reads in the same checkout, for a failing (`forge` on
//! a pull-request replica whose only remote is a local path) and a passing
//! case (`forge` on one whose remote names a forge host), and an owner
//! checkout is refused with its role.
//!
//! The report changes no durable state (STD-01 §R31) [ORB-30556]: a replica
//! with a read-only data directory still answers, an ordinary run creates,
//! migrates, reconciles and audits nothing, and the refusals of an owner and
//! of an unregistered checkout leave their state as found.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir_in};

use crate::git_repo;
use crate::git_repo::SeededRepo;
use crate::host_fleet::{Fleet, Install};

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
    init_stdout: String,
}

impl Fixture {
    /// A checkout whose `origin` is `origin`, or a local bare repository
    /// when `None`, registered with `workspace`.
    fn new(origin: Option<&str>, workspace: &[&str]) -> Self {
        Self::with_workspace_name(origin, Some("readiness"), workspace)
    }

    fn with_workspace_name(
        origin: Option<&str>,
        workspace_name: Option<&str>,
        workspace: &[&str],
    ) -> Self {
        let root = tempdir_in(test_env::unenclosed_temp_dir()).expect("fixture root");
        let home = root.path().join("home");
        let repo = root.path().join("repo");
        let bare = root.path().join("origin.git");
        fs::create_dir_all(&home).expect("home");
        SeededRepo::new(&repo).readme("fixture\n").build();
        let origin = origin.unwrap_or_else(|| {
            crate::git_repo::run(root.path(), &["init", "--bare", bare.to_str().unwrap()]);
            bare.to_str().unwrap()
        });
        crate::git_repo::run(&repo, &["remote", "add", "origin", origin]);
        let mut fixture = Self {
            _root: root,
            home,
            repo,
            init_stdout: String::new(),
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
        let mut args = vec!["workspace", "init"];
        if let Some(name) = workspace_name {
            args.extend_from_slice(&["--name", name]);
        }
        args.extend_from_slice(workspace);
        let output = fixture.orbit(&args);
        assert!(
            output.status.success(),
            "workspace init {workspace:?}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        fixture.init_stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        fixture
    }

    /// The durable state the report must leave as found: the host's and the
    /// checkout's Orbit roots.
    fn roots(&self) -> [PathBuf; 2] {
        [self.home.join(".orbit"), self.repo.join(".orbit")]
    }

    fn state(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut state = BTreeMap::new();
        for root in self.roots() {
            tree(&root, &mut state);
        }
        state
    }

    fn sidecars(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for root in self.roots() {
            sidecars(&root, &mut found);
        }
        found.sort();
        found
    }

    fn orbit(&self, args: &[&str]) -> std::process::Output {
        self.orbit_in(&self.repo, args)
    }

    fn orbit_in(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        self.orbit_with(cwd, args, &[])
    }

    fn orbit_with(&self, cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> std::process::Output {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env_remove("ORBIT_HOME")
            .envs(env.iter().copied())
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

/// Every durable entry under `path`: a directory maps to `None`, a file to
/// its bytes. Process bookkeeping every command keeps is not the report's
/// state, so it is left out: the tracing log, the host telemetry cache, the
/// generation registration, SQLite's regenerable `-shm` wal-index, an empty
/// `-wal` (no committed frame) and an empty lock file.
fn tree(path: &Path, state: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bookkeeping = name.starts_with(".generation")
        || name.ends_with("-shm")
        || (meta.is_file()
            && meta.len() == 0
            && (name.ends_with("-wal") || name.ends_with(".lock")))
        || (meta.is_dir() && (name == "cache" || path.ends_with("state/logs")));
    if bookkeeping {
        return;
    }
    if meta.is_dir() {
        state.insert(path.to_path_buf(), None);
        let mut entries = fs::read_dir(path)
            .expect("read dir")
            .map(|entry| entry.expect("dir entry").path())
            .collect::<Vec<_>>();
        entries.sort();
        for entry in entries {
            tree(&entry, state);
        }
    } else {
        state.insert(path.to_path_buf(), Some(fs::read(path).unwrap_or_default()));
    }
}

/// Every SQLite `-wal` and `-shm` sidecar under `path`. A run that cannot
/// write must leave this set as found: a sidecar it created is a write.
fn sidecars(path: &Path, found: &mut Vec<PathBuf>) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.is_dir() {
        for entry in fs::read_dir(path).expect("read dir") {
            sidecars(&entry.expect("dir entry").path(), found);
        }
    } else if path.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        name.ends_with("-wal") || name.ends_with("-shm")
    }) {
        found.push(path.to_path_buf());
    }
}

/// The paths whose presence or bytes differ between `before` and `after`.
fn changed(
    before: &BTreeMap<PathBuf, Option<Vec<u8>>>,
    after: &BTreeMap<PathBuf, Option<Vec<u8>>>,
) -> Vec<PathBuf> {
    before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Make every entry under `path` read-only, or writable again. A read-only
/// directory gets `read_only_dir_mode`.
#[cfg(unix)]
fn set_read_only(path: &Path, read_only: bool, read_only_dir_mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.is_dir() {
        if !read_only {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod dir");
        }
        for entry in fs::read_dir(path).expect("read dir") {
            set_read_only(
                &entry.expect("dir entry").path(),
                read_only,
                read_only_dir_mode,
            );
        }
        if read_only {
            fs::set_permissions(path, fs::Permissions::from_mode(read_only_dir_mode))
                .expect("chmod dir");
        }
    } else {
        let mode = if read_only { 0o444 } else { 0o644 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod file");
    }
}

/// The typed refusal of a checkout that is not a replica, with its role.
fn assert_refused_with_role(output: &std::process::Output, role: &str) {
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
        error["error"]
            .as_str()
            .unwrap()
            .contains(&format!("role is `{role}`")),
        "{error}"
    );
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
        // Judged for its one owner, a missing host entry stops this replica
        // pulling, so the report fails what doctor only warns about.
        let missing_owner_entry = name == "owner-host"
            && source["message"]
                .as_str()
                .is_some_and(|message| message.contains("has no host entry"));
        let expected = if missing_owner_entry {
            "fail"
        } else {
            doctor_state(doctor, check)
        };
        assert_eq!(row["state"], expected, "{name}: {row} vs {source}");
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
    assert_eq!(row(&rows, "providers")["state"], "skipped");
}

/// Register a replica checkout of `owner` on the fleet's local host and
/// return its readiness `owner-host` row.
fn owner_host_row(fleet: &Fleet, name: &str, owner: &Install) -> Value {
    let replica = fleet.temp.path().join(name);
    git_repo::init(&replica);
    fleet.orbit_ok(
        &replica,
        &[
            "workspace",
            "init",
            "--name",
            name,
            "--role",
            "replica",
            "--owner",
            &owner.machine_id,
            "--format",
            "json",
        ],
    );
    // The report opens the store write-free; a writable command creates it.
    fleet.orbit(&fleet.local_repo, &["task", "list"]);
    let output = fleet.orbit(&replica, &["workspace", "readiness", "--json"]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "readiness is JSON ({error}): {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    row(report["rows"].as_array().expect("rows"), "owner-host").clone()
}

#[test]
fn owner_host_judges_only_the_selected_owner() {
    let fleet = Fleet::new();
    let alpha = fleet.install("alpha", "alpha", "AL");
    let beta = fleet.install("beta", "beta", "BE");
    fleet.route("alpha", &alpha, "plain");
    fleet.route("beta", &beta, "plain");
    fleet.json(&["host", "add", "alpha", "--json"]);
    fleet.json(&["host", "add", "beta", "--json"]);
    // This host pulls from both; beta then runs a skewed build.
    let healthy = owner_host_row(&fleet, "alpha-replica", &alpha);
    assert_eq!(healthy["state"], "pass", "{healthy}");
    let skewed = owner_host_row(&fleet, "beta-replica", &beta);
    assert_eq!(skewed["state"], "pass", "{skewed}");
    fleet.route("beta", &beta, "skew");

    // Healthy owner A is not failed by incompatible owner B.
    let alpha_row = owner_host_row_of(&fleet, "alpha-replica");
    assert_eq!(alpha_row["state"], "pass", "{alpha_row}");
    assert!(
        !alpha_row["message"]
            .as_str()
            .unwrap_or_default()
            .contains("beta"),
        "{alpha_row}"
    );
    // B's own replica shows B's failure and its remediation.
    let beta_row = owner_host_row_of(&fleet, "beta-replica");
    assert_eq!(beta_row["state"], "fail", "{beta_row}");
    assert!(
        beta_row["message"]
            .as_str()
            .unwrap_or_default()
            .contains("beta differs in binary_version"),
        "{beta_row}"
    );
    assert!(beta_row["fix"].is_string(), "{beta_row}");
    // Doctor still reports the whole host.
    let doctor = fleet.doctor_hosts_row();
    assert_eq!(doctor["status"], "error", "{doctor}");
}

/// The `owner-host` row of the replica `name` already registered in `fleet`.
fn owner_host_row_of(fleet: &Fleet, name: &str) -> Value {
    let replica = fleet.temp.path().join(name);
    let output = fleet.orbit(&replica, &["workspace", "readiness", "--json"]);
    let report: Value = serde_json::from_slice(&output.stdout).expect("readiness JSON");
    row(report["rows"].as_array().expect("rows"), "owner-host").clone()
}

/// The `next:` line of a human `workspace init` report.
fn init_next_line(stdout: &str) -> String {
    stdout
        .lines()
        .find(|line| line.contains("next:"))
        .unwrap_or_default()
        .to_string()
}

/// The workspace id a human `workspace init` report prints.
fn init_workspace_id(stdout: &str) -> &str {
    stdout
        .lines()
        .find_map(|line| {
            let mut parts = line.split_whitespace();
            (parts.next() == Some("id:"))
                .then(|| parts.next())
                .flatten()
        })
        .unwrap_or_default()
}

#[test]
fn replica_init_without_owner_host_entry_names_host_add_readiness_then_pull() {
    let replica = Fixture::new(None, &["--role", "replica", "--owner", OWNER_MACHINE]);
    let next = init_next_line(&replica.init_stdout);
    let id = init_workspace_id(&replica.init_stdout);
    assert!(!id.is_empty(), "{}", replica.init_stdout);
    assert!(next.contains("orbit host add <ssh-target>"), "{next}");
    assert!(next.contains("orbit workspace readiness"), "{next}");
    assert!(
        next.contains(&format!("orbit run auto --pull {OWNER_MACHINE}/{id}")),
        "{next}"
    );
    assert!(!next.contains("<selector>"), "{next}");
    let host_add = next.find("orbit host add").unwrap_or(usize::MAX);
    let readiness = next.find("orbit workspace readiness").unwrap_or(usize::MAX);
    let pull = next.find("orbit run auto").unwrap_or(usize::MAX);
    assert!(host_add < readiness && readiness < pull, "{next}");
}

#[test]
fn replica_init_with_owner_host_entry_names_readiness_and_concrete_pull() {
    let fleet = Fleet::new();
    let alpha = fleet.install("alpha", "alpha", "AL");
    fleet.route("alpha", &alpha, "plain");
    fleet.json(&["host", "add", "alpha", "--json"]);
    let replica = fleet.temp.path().join("alpha-replica");
    git_repo::init(&replica);
    let output = fleet.orbit_ok(
        &replica,
        &[
            "workspace",
            "init",
            "--name",
            "alpha-replica",
            "--role",
            "replica",
            "--owner",
            &alpha.machine_id,
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let next = init_next_line(&stdout);
    let id = init_workspace_id(&stdout);
    assert!(!id.is_empty(), "{stdout}");
    assert!(next.contains("orbit workspace readiness"), "{next}");
    assert!(
        next.contains(&format!("orbit run auto --host alpha --pull {id}")),
        "{next}"
    );
    assert!(
        next.contains(&format!("{}/{}", alpha.machine_id, id)),
        "{next}"
    );
    assert!(!next.contains("<selector>"), "{next}");
    let readiness = next.find("orbit workspace readiness").unwrap_or(usize::MAX);
    let pull = next.find("orbit run auto").unwrap_or(usize::MAX);
    assert!(readiness < pull, "{next}");
}

#[test]
fn replica_init_quotes_owner_host_name_with_spaces_or_shell_metacharacters() {
    let fleet = Fleet::new();
    let alpha = fleet.install("alpha", "alpha", "AL");
    fleet.route("alpha", &alpha, "plain");
    fleet.json(&["host", "add", "alpha", "--json"]);
    for (index, (host_name, expected_arg)) in [
        ("alpha", "alpha"),
        ("Mac Studio", "'Mac Studio'"),
        ("Daniel's Mac;id", "'Daniel'\\''s Mac;id'"),
    ]
    .into_iter()
    .enumerate()
    {
        if index > 0 {
            fleet.json(&["host", "rename", &alpha.machine_id, host_name, "--json"]);
        }
        let name = format!("quoted-replica-{index}");
        let replica = fleet.temp.path().join(&name);
        git_repo::init(&replica);
        let output = fleet.orbit_ok(
            &replica,
            &[
                "workspace",
                "init",
                "--name",
                &name,
                "--role",
                "replica",
                "--owner",
                &alpha.machine_id,
            ],
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let next = init_next_line(&stdout);
        let id = init_workspace_id(&stdout);
        assert!(!id.is_empty(), "{stdout}");
        assert!(
            next.contains(&format!(
                "`orbit run auto --host {expected_arg} --pull {id}`"
            )),
            "host {host_name:?}: {next}"
        );
    }
}

#[test]
fn an_owner_checkout_is_refused_with_its_role() {
    let owner = Fixture::new(None, &[]);
    let before = owner.state();
    let output = owner.orbit(&["workspace", "readiness", "--json"]);
    assert_refused_with_role(&output, "owner");
    assert_eq!(changed(&before, &owner.state()), Vec::<PathBuf>::new());
}

#[test]
fn replica_readiness_creates_migrates_reconciles_and_audits_nothing() {
    let replica = Fixture::new(
        Some("https://github.com/example/readiness.git"),
        &["--role", "replica", "--owner", OWNER_MACHINE],
    );
    let before = replica.state();
    let report = replica.json(&["workspace", "readiness", "--json"]);
    assert_eq!(report["rows"].as_array().map(Vec::len), Some(ROWS.len()));
    assert_eq!(
        row(report["rows"].as_array().unwrap(), "drain")["message"],
        "no pull window is live"
    );
    let cache = replica.home.join(".orbit/cache");
    let history = cache.join("host-resource-pressure.json");
    let lock = cache.join(".host-resource-pressure.json.lock");
    assert!(
        !history.exists(),
        "readiness must not create pressure history"
    );
    assert!(
        !lock.exists(),
        "readiness must not acquire the history lock"
    );
    assert_eq!(
        changed(&before, &replica.state()),
        Vec::<PathBuf>::new(),
        "a writable run leaves durable state as found"
    );
    fs::create_dir_all(&cache).unwrap();
    fs::write(&history, b"existing pressure history").unwrap();
    let warm = replica.json(&["workspace", "readiness", "--json"]);
    assert_eq!(
        row(warm["rows"].as_array().unwrap(), "drain")["message"],
        "no pull window is live"
    );
    assert_eq!(fs::read(&history).unwrap(), b"existing pressure history");
    assert!(
        !lock.exists(),
        "readiness must not acquire the history lock"
    );
}

#[cfg(unix)]
#[test]
fn replica_readiness_reports_pull_state_read_errors_and_window_states() {
    let replica = Fixture::new(
        Some("https://github.com/example/readiness.git"),
        &["--role", "replica", "--owner", OWNER_MACHINE],
    );
    let workspace = replica.json(&["workspace", "show", "--json"]);
    let workspace_id = workspace["workspace"]["id"].as_str().unwrap();
    let db = rusqlite::Connection::open(replica.home.join(".orbit/orbit.db")).unwrap();
    db.execute(
        "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, scheduled_at, created_at) VALUES ('jrun-readiness', ?1, 'workspace_pull_pipeline', 1, 'running', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        [workspace_id],
    ).unwrap();
    let pid = std::process::id();
    let token = orbit_common::process::identity::process_start_identity_token(pid)
        .expect("fixture process identity");
    db.execute(
        "UPDATE job_runs SET pid = ?1, pid_start_time = ?2 WHERE run_id = 'jrun-readiness'",
        rusqlite::params![pid, token],
    )
    .unwrap();
    let cache = replica.home.join(".orbit/cache");
    fs::create_dir_all(&cache).unwrap();
    let history = cache.join("host-resource-pressure.json");
    let lock = cache.join(".host-resource-pressure.json.lock");
    fs::write(&history, b"existing pressure history").unwrap();
    let drain = || {
        let report = replica.json(&["workspace", "readiness", "--json"]);
        row(report["rows"].as_array().unwrap(), "drain").clone()
    };
    db.execute(
        "UPDATE job_runs SET pid = NULL, pid_start_time = NULL WHERE run_id = 'jrun-readiness'",
        [],
    )
    .unwrap();
    let unknown = drain();
    assert_eq!(unknown["state"], "warn", "{unknown}");
    assert_eq!(unknown["checks"], serde_json::json!(["fleet-drains"]));
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let dead_pid = child.id();
    child.wait().unwrap();
    db.execute(
        "UPDATE job_runs SET pid = ?1 WHERE run_id = 'jrun-readiness'",
        [dead_pid],
    )
    .unwrap();
    let dead = drain();
    assert_eq!(dead["state"], "skipped", "{dead}");
    assert_eq!(dead["message"], "no pull window is live");
    let recorded: (String, u32) = db
        .query_row(
            "SELECT state, pid FROM job_runs WHERE run_id = 'jrun-readiness'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(recorded, ("running".into(), dead_pid));
    db.execute(
        "UPDATE job_runs SET pid = ?1, pid_start_time = ?2 WHERE run_id = 'jrun-readiness'",
        rusqlite::params![pid, token],
    )
    .unwrap();
    let live = drain();
    assert_eq!(live["state"], "pass", "{live}");
    assert_eq!(live["message"], "pull drain jrun-readiness is live");

    let mut state = orbit_types::workflow::PipelineState::new(
        "jrun-readiness".into(),
        "workspace_pull_pipeline".into(),
        serde_json::json!({}),
    );
    state.set_drain_admissions_stop("operator".into(), None);
    db.execute(
        "INSERT INTO job_run_states (workspace_id, run_id, pipeline_state_json) VALUES (?1, 'jrun-readiness', ?2)",
        rusqlite::params![workspace_id, serde_json::to_string(&state).unwrap()],
    ).unwrap();
    let stopped = drain();
    assert_eq!(stopped["state"], "pass", "{stopped}");
    assert_eq!(
        stopped["message"],
        "pull drain jrun-readiness is live with admissions stopped"
    );

    db.execute(
        "UPDATE job_run_states SET pipeline_state_json = '{' \
         WHERE workspace_id = ?1 AND run_id = 'jrun-readiness'",
        [workspace_id],
    )
    .unwrap();
    let unreadable = drain();
    assert_eq!(unreadable["state"], "warn", "{unreadable}");
    assert!(
        unreadable["message"]
            .as_str()
            .unwrap()
            .contains("invalid pipeline_state_json"),
        "{unreadable}"
    );
    assert_eq!(fs::read(history).unwrap(), b"existing pressure history");
    assert!(!lock.exists());
}

/// Readiness on a replica whose directories are made unwritable with
/// `dir_mode`, then restored.
#[cfg(unix)]
fn assert_readiness_answers_with_directories_at(dir_mode: u32) {
    let replica = Fixture::new(
        Some("https://github.com/example/readiness.git"),
        &["--role", "replica", "--owner", OWNER_MACHINE],
    );
    let before = replica.state();
    let sidecars_before = replica.sidecars();
    for root in replica.roots() {
        set_read_only(&root, true, dir_mode);
    }
    let output = replica.orbit(&["workspace", "readiness", "--json"]);
    for root in replica.roots() {
        set_read_only(&root, false, dir_mode);
    }
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "readiness on a read-only data directory answers JSON ({error}): {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let names = report["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row["name"].as_str().expect("row name"))
        .collect::<Vec<_>>();
    assert_eq!(names, ROWS, "{report}");
    assert_eq!(changed(&before, &replica.state()), Vec::<PathBuf>::new());
    assert_eq!(
        replica.sidecars(),
        sidecars_before,
        "a run that cannot write leaves the SQLite sidecar set as found"
    );
}

#[cfg(unix)]
#[test]
fn replica_readiness_answers_from_a_read_only_data_directory() {
    assert_readiness_answers_with_directories_at(0o555);
}

/// The owner class is `r-x` but group and other keep their write bits, so the
/// mode is not read-only while the executing identity still cannot write.
#[cfg(unix)]
#[test]
fn replica_readiness_answers_where_the_identity_cannot_write_despite_write_bits() {
    assert_readiness_answers_with_directories_at(0o557);
}

#[test]
fn an_unregistered_checkout_is_refused_and_its_state_left_as_found() {
    // A host with a registered workspace, and a checkout beside it that is
    // registered nowhere.
    let host = Fixture::new(None, &[]);
    let other = host
        .home
        .parent()
        .expect("fixture root")
        .join("unregistered");
    SeededRepo::new(&other).readme("fixture\n").build();
    let mut before = host.state();
    tree(&other, &mut before);
    let output = host.orbit_in(&other, &["workspace", "readiness", "--json"]);
    // The write-free open refuses a checkout registered nowhere before the
    // report runs, naming the setup step.
    assert!(!output.status.success(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).expect("one JSON error");
    assert_eq!(error["code"], "workspace_error", "{error}");
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("orbit workspace init"),
        "{error}"
    );
    let mut after = host.state();
    tree(&other, &mut after);
    assert_eq!(changed(&before, &after), Vec::<PathBuf>::new());
}

#[test]
fn a_deregistered_checkout_with_retained_state_is_refused_as_unregistered_not_as_fresh() {
    // A replica that was initialized, then removed from the registry only:
    // its checkout and task-store state stay behind.
    let replica = Fixture::new(
        Some("https://github.com/example/readiness.git"),
        &["--role", "replica", "--owner", OWNER_MACHINE],
    );
    let original_workspace = replica.json(&["workspace", "show", "--json"])["workspace"].clone();
    assert!(replica.orbit(&["task", "list"]).status.success());
    let removed = replica.orbit_with(
        &replica.repo,
        &["workspace", "remove", "readiness"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert!(removed.status.success(), "{removed:?}");
    assert!(
        replica.repo.join(".orbit").exists(),
        "registry-only removal keeps the checkout's local state"
    );
    let before = replica.state();
    let output = replica.orbit(&["workspace", "readiness", "--json"]);
    // The retained state lets the write-free open succeed, so the report's
    // own refusal answers, not the fresh checkout's setup step.
    assert_refused_with_role(&output, "unregistered");
    let error: Value = serde_json::from_slice(&output.stderr)
        .or_else(|_| serde_json::from_slice(&output.stdout))
        .expect("one JSON error");
    assert!(
        error["error"].as_str().unwrap().contains(
            "orbit workspace init --role replica --name <original-workspace-name> --owner"
        ),
        "{error}"
    );
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("Reuse the original `--name` value"),
        "{error}"
    );
    assert_eq!(changed(&before, &replica.state()), Vec::<PathBuf>::new());

    let recovered = replica.orbit(&[
        "workspace",
        "init",
        "--role",
        "replica",
        "--name",
        "readiness",
        "--owner",
        OWNER_MACHINE,
        "--format",
        "json",
    ]);
    assert!(recovered.status.success(), "{recovered:?}");
    let recovered: Value = serde_json::from_slice(&recovered.stdout).expect("init JSON");
    assert_eq!(recovered["id"], original_workspace["id"]);
    assert_eq!(recovered["name"], original_workspace["name"]);
    assert_eq!(recovered["role"], "replica");

    // A fresh checkout on the same host never reaches that refusal.
    let fresh = replica.home.parent().expect("fixture root").join("fresh");
    SeededRepo::new(&fresh).readme("fixture\n").build();
    let output = replica.orbit_in(&fresh, &["workspace", "readiness", "--json"]);
    assert!(!output.status.success(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).expect("one JSON error");
    assert_eq!(error["code"], "workspace_error", "{error}");
}

#[test]
fn a_deregistered_checkout_using_its_directory_name_can_be_reregistered_without_name() {
    let replica = Fixture::with_workspace_name(
        Some("https://github.com/example/readiness.git"),
        None,
        &["--role", "replica", "--owner", OWNER_MACHINE],
    );
    let original_workspace = replica.json(&["workspace", "show", "--json"])["workspace"].clone();
    assert_eq!(original_workspace["name"], "repo");

    let removed = replica.orbit_with(
        &replica.repo,
        &["workspace", "remove", "repo"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert!(removed.status.success(), "{removed:?}");

    let recovered = replica.orbit(&[
        "workspace",
        "init",
        "--role",
        "replica",
        "--owner",
        OWNER_MACHINE,
        "--format",
        "json",
    ]);
    assert!(recovered.status.success(), "{recovered:?}");
    let recovered: Value = serde_json::from_slice(&recovered.stdout).expect("init JSON");
    assert_eq!(recovered["id"], original_workspace["id"]);
    assert_eq!(recovered["name"], original_workspace["name"]);
    assert_eq!(recovered["role"], "replica");
}

/// The refusal a failed `workspace readiness --json` writes, as one JSON error.
fn refusal(output: &std::process::Output) -> Value {
    assert!(!output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stderr)
        .or_else(|_| serde_json::from_slice(&output.stdout))
        .unwrap_or_else(|_| {
            panic!(
                "one JSON error: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        })
}

#[test]
fn a_replica_missing_a_store_is_refused_naming_it_and_the_setup_step() {
    let replica = Fixture::new(
        Some("https://github.com/example/readiness.git"),
        &["--role", "replica", "--owner", OWNER_MACHINE],
    );
    let global = replica.home.join(".orbit");
    let stores = [
        ("host audit database", global.join("orbit.db")),
        ("task registry", global.join("tasks").join("index.sqlite")),
    ];
    for (store, path) in stores {
        // Put every other store back as it was: a missing registry is only
        // reached once the audit database opens.
        let parked = path.with_extension("parked");
        let sidecars = ["-wal", "-shm"].map(|suffix| {
            let mut name = path.clone().into_os_string();
            name.push(suffix);
            PathBuf::from(name)
        });
        fs::rename(&path, &parked).expect("park the store");
        for sidecar in &sidecars {
            let _ = fs::remove_file(sidecar);
        }
        let before = replica.state();
        let output = replica.orbit(&["workspace", "readiness", "--json"]);
        let error = refusal(&output);
        let text = error["error"].as_str().expect("error text");
        assert!(text.contains(store), "{store}: {error}");
        assert!(text.contains("does not exist"), "{store}: {error}");
        assert!(
            text.contains("orbit task list"),
            "the refusal names the setup step: {error}"
        );
        assert!(
            !text.contains("unable to open database file"),
            "the refusal is not SQLite's bare text: {error}"
        );
        assert!(!path.exists(), "{store} stays absent");
        assert_eq!(changed(&before, &replica.state()), Vec::<PathBuf>::new());

        // An existing store that is not a database is not reported as absent.
        fs::write(
            &path,
            b"this is not a sqlite database, but it is not missing",
        )
        .unwrap();
        let output = replica.orbit(&["workspace", "readiness", "--json"]);
        let error = refusal(&output);
        let text = error["error"].as_str().expect("error text");
        assert!(!text.contains("does not exist"), "{store}: {error}");
        assert!(!text.contains("orbit task list"), "{store}: {error}");
        fs::remove_file(&path).unwrap();
        fs::rename(&parked, &path).expect("restore the store");
    }
}

/// The Fleet command runs from the replica checkout even when its ID is
/// another workspace's name. Explicit ambiguous selectors still fail closed.
#[test]
fn the_fleet_pull_command_works_with_a_colliding_workspace_name() {
    let replica = Fixture::new(
        Some("https://github.com/example/readiness.git"),
        &["--role", "replica", "--owner", OWNER_MACHINE],
    );
    let workspace = replica.json(&["workspace", "show", "--json"]);
    let workspace_id = workspace["workspace"]["id"].as_str().unwrap().to_owned();
    let selector = format!("{OWNER_MACHINE}/{workspace_id}");
    let other = replica
        .home
        .parent()
        .expect("fixture root")
        .join("second-checkout");
    SeededRepo::new(&other).readme("fixture\n").build();
    assert!(
        replica
            .orbit_in(&other, &["workspace", "init", "--name", &workspace_id])
            .status
            .success()
    );

    let args = ["run", "auto", "--pull", &selector, "--for", "1h"];
    let output = replica.orbit(&args);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no route to owner machine"),
        "replica owner check: {stderr}"
    );

    let output = replica.orbit_in(
        &other,
        &[
            "--workspace",
            &workspace_id,
            "run",
            "auto",
            "--pull",
            &selector,
            "--for",
            "1h",
        ],
    );
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ambiguous workspace selector"),
        "explicit selector must fail closed: {stderr}"
    );
}

/// Take a store away the way a loss does: the database and its sidecars.
fn lose_store(path: &Path) {
    fs::remove_file(path).expect("remove the store");
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        let _ = fs::remove_file(PathBuf::from(sidecar));
    }
}

/// A missing task registry is first-time setup when no task partition exists,
/// and a lost registry once partitions remain. The listing is the setup step
/// only in the first case; after a loss it is not recovery, so the refusal names
/// the recovery path instead.
#[test]
fn a_missing_task_registry_is_lost_only_when_partitions_remain() {
    let replica = Fixture::new(
        Some("https://github.com/example/readiness.git"),
        &["--role", "replica", "--owner", OWNER_MACHINE],
    );
    let registry = replica.home.join(".orbit/tasks/index.sqlite");

    // Never used: no partition exists, so the listing is the setup step.
    lose_store(&registry);
    let before = replica.state();
    let first_time = refusal(&replica.orbit(&["workspace", "readiness", "--json"]));
    let text = first_time["error"].as_str().expect("error text");
    assert!(text.contains("orbit task list"), "{first_time}");
    assert!(!text.contains("was lost"), "{first_time}");
    assert!(!registry.exists(), "the refusal creates no registry");
    assert_eq!(changed(&before, &replica.state()), Vec::<PathBuf>::new());

    // A listing recreates the registry. A replica refuses task writes, so the
    // test creates the workspace's partition directory that a task write would
    // leave beneath the registry.
    assert!(replica.orbit(&["task", "list"]).status.success());
    let workspace = replica.json(&["workspace", "show", "--json"]);
    let partition = replica
        .home
        .join(".orbit/tasks/workspaces")
        .join(workspace["workspace"]["id"].as_str().expect("workspace id"));
    fs::create_dir_all(&partition).expect("retained partition");
    assert!(partition.is_dir());

    // The same registry now lost over that partition is refused as lost.
    lose_store(&registry);
    let before = replica.state();
    let lost = refusal(&replica.orbit(&["workspace", "readiness", "--json"]));
    let text = lost["error"].as_str().expect("error text");
    assert!(text.contains("was lost"), "{lost}");
    assert!(text.contains("orbit task reindex"), "{lost}");
    assert!(text.contains("--task-id-start"), "{lost}");
    assert!(text.contains("backup"), "{lost}");
    assert!(
        !text.contains("create the workspace stores"),
        "the first-time setup hint must not name a lost registry: {lost}"
    );
    assert!(!registry.exists(), "the refusal creates no registry");
    assert_eq!(changed(&before, &replica.state()), Vec::<PathBuf>::new());

    // Doctor opens the same store: its runtime row carries the recovery and
    // offers no listing as the fix.
    let doctor = replica.json(&["doctor", "--json"]);
    let runtime = doctor
        .as_array()
        .expect("doctor rows")
        .iter()
        .find(|row| row["check"] == "runtime")
        .unwrap_or_else(|| panic!("doctor has no runtime row: {doctor}"));
    assert!(
        runtime["message"].as_str().unwrap().contains("was lost"),
        "{runtime}"
    );
    assert!(
        !runtime["remediation"]
            .as_str()
            .unwrap()
            .contains("orbit task list"),
        "{runtime}"
    );
    assert!(!registry.exists(), "doctor creates no registry");
}

/// The `runtime` row `orbit doctor` reports when the workspace does not open.
fn doctor_runtime_row(fixture: &Fixture) -> Value {
    let doctor = fixture.json(&["doctor", "--json"]);
    row_by_check(doctor.as_array().expect("doctor rows"), "runtime").clone()
}

fn row_by_check<'a>(rows: &'a [Value], check: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["check"] == check)
        .unwrap_or_else(|| panic!("doctor has no {check} row: {rows:?}"))
}

/// The write-free open reaches the host store before the task registry. A
/// missing host store names the listing as its setup step, which would recreate
/// a lost registry empty, so with both missing the loss is what is reported.
#[test]
fn a_missing_host_store_does_not_hide_a_lost_task_registry() {
    let replica = Fixture::new(
        Some("https://github.com/example/readiness.git"),
        &["--role", "replica", "--owner", OWNER_MACHINE],
    );
    let global = replica.home.join(".orbit");
    let host_store = global.join("orbit.db");
    let registry = global.join("tasks/index.sqlite");
    let partition = global.join("tasks/workspaces/retained");
    fs::create_dir_all(&partition).expect("retained partition");

    // Both observations name the missing host store and its setup step.
    let assert_first_time_setup = || {
        let before = replica.state();
        let error = refusal(&replica.orbit(&["workspace", "readiness", "--json"]));
        let text = error["error"].as_str().expect("error text");
        assert!(text.contains("host audit database"), "{error}");
        assert!(text.contains("orbit task list"), "{error}");
        let runtime = doctor_runtime_row(&replica);
        let message = runtime["message"].as_str().expect("message");
        assert!(message.contains("host audit database"), "{runtime}");
        assert!(message.contains("orbit task list"), "{runtime}");
        assert!(!host_store.exists(), "no host store is created");
        assert_eq!(changed(&before, &replica.state()), Vec::<PathBuf>::new());
    };

    // The registry survives: only the host store is missing.
    lose_store(&host_store);
    assert_first_time_setup();

    // Both are missing over the partition: the registry was lost.
    lose_store(&registry);
    let before = replica.state();
    let error = refusal(&replica.orbit(&["workspace", "readiness", "--json"]));
    let text = error["error"].as_str().expect("error text");
    assert!(text.contains("was lost"), "{error}");
    assert!(text.contains("orbit task reindex"), "{error}");
    assert!(!text.contains("create the workspace stores"), "{error}");
    let runtime = doctor_runtime_row(&replica);
    let message = runtime["message"].as_str().expect("message");
    assert!(message.contains("was lost"), "{runtime}");
    assert!(
        !message.contains("create the workspace stores"),
        "{runtime}"
    );
    let remediation = runtime["remediation"].as_str().expect("remediation");
    assert!(!remediation.contains("orbit task list"), "{runtime}");
    assert!(!remediation.contains("orbit migrate"), "{runtime}");
    assert!(!host_store.exists(), "no host store is created");
    assert!(!registry.exists(), "no registry is created");
    assert_eq!(changed(&before, &replica.state()), Vec::<PathBuf>::new());

    // Both are missing with no partition: nothing was lost.
    fs::remove_dir(&partition).expect("remove the partition");
    assert_first_time_setup();
    assert!(!registry.exists(), "no registry is created");
}

/// A fresh uninitialized checkout on a host with no task registry yet fails
/// with `workspace_error` naming `orbit workspace init`, while a registered
/// checkout missing `index.sqlite` with no partitions still fails with
/// `store_error` naming `orbit task list`.
#[test]
fn readiness_distinguishes_fresh_checkout_from_registered_missing_registry() {
    let root = tempdir_in(test_env::unenclosed_temp_dir()).expect("fixture root");
    let home = root.path().join("home");
    let repo = root.path().join("repo");
    fs::create_dir_all(&home).expect("home");
    SeededRepo::new(&repo).readme("fixture\n").build();
    crate::git_repo::run(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/readiness.git",
        ],
    );
    let host = Fixture {
        _root: root,
        home,
        repo,
        init_stdout: String::new(),
    };
    let global = host.home.join(".orbit");
    let registry = global.join("tasks").join("index.sqlite");

    // After `orbit init`, `orbit.db` exists while `tasks/index.sqlite` still does not.
    let init = host.orbit(&[
        "init",
        "--non-interactive",
        "--skip-host-prerequisites",
        "--machine-name",
        "readiness-host",
        "--task-prefix",
        "RDY",
    ]);
    assert!(init.status.success(), "{init:?}");
    assert!(global.join("orbit.db").exists(), "init creates host store");
    assert!(
        !registry.exists(),
        "init does not create the task registry before any workspace opens"
    );
    let before = host.state();
    let error = refusal(&host.orbit(&["workspace", "readiness", "--json"]));
    let text = error["error"].as_str().expect("error text");
    assert_eq!(error["code"], "workspace_error", "{error}");
    assert!(text.contains("orbit workspace init"), "{error}");
    assert!(!text.contains("orbit task list"), "{error}");
    assert!(!registry.exists(), "must not create task registry");
    assert_eq!(changed(&before, &host.state()), Vec::<PathBuf>::new());

    // Once registered, removing `index.sqlite` with no partitions keeps the
    // first-time-setup store refusal naming `orbit task list`.
    let workspace_init = host.orbit(&[
        "workspace",
        "init",
        "--name",
        "readiness",
        "--role",
        "replica",
        "--owner",
        OWNER_MACHINE,
    ]);
    assert!(workspace_init.status.success(), "{workspace_init:?}");
    assert!(registry.exists(), "workspace init creates task registry");
    lose_store(&registry);
    let before = host.state();
    let error = refusal(&host.orbit(&["workspace", "readiness", "--json"]));
    let text = error["error"].as_str().expect("error text");
    assert_eq!(error["code"], "store_error", "{error}");
    assert!(text.contains("task registry"), "{error}");
    assert!(text.contains("does not exist"), "{error}");
    assert!(text.contains("orbit task list"), "{error}");
    assert!(!text.contains("orbit workspace init"), "{error}");
    assert!(!registry.exists(), "must not recreate task registry");
    assert_eq!(changed(&before, &host.state()), Vec::<PathBuf>::new());
}
