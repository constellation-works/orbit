#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use assert_cmd::cargo::cargo_bin_cmd;
use chrono::{DateTime, Utc};
use orbit_common::test_env;
use orbit_types::workflow::{JobRunTrigger, PipelineState};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::{TempDir, tempdir};

use crate::git_repo::SeededRepo;

macro_rules! isolated_child {
    ($name:literal) => {
        if crate::isolated_test::run_in_child(concat!("routine_root::", $name)) {
            return;
        }
    };
}

/// UTC reads bracketing one human-output run so its clock read lies inside.
type ClockWindow = (DateTime<Utc>, DateTime<Utc>);

/// Two `--format json` reads and one human-output read in a fixed zone, with the
/// clock window that bracketed the human-output run.
struct TzSample {
    before: Value,
    text: String,
    after: Value,
    clock: ClockWindow,
}

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    repo: PathBuf,
    root: PathBuf,
    root_arg: String,
    custom_root: bool,
    workspace: String,
    routine_name: String,
}

impl Fixture {
    fn initialized() -> Self {
        let mut fx = Self::setup(true, "routine-root-host", "RR", "repo", "routine-root");
        fx.assert_home_empty();
        let list = fx.json_fmt(&["routine", "list"]);
        fx.routine_name = list["routines"]
            .as_array()
            .and_then(|rows| rows.first())
            .and_then(|row| row["name"].as_str())
            .unwrap_or_else(|| panic!("seeded routine name in custom-root list: {list}"))
            .to_string();
        fx
    }

    fn in_home(machine: &str, prefix: &str, repo_dir: &str, workspace: &str) -> Self {
        Self::setup(false, machine, prefix, repo_dir, workspace)
    }

    fn setup(custom_root: bool, machine: &str, prefix: &str, dir: &str, ws: &str) -> Self {
        let temp = tempdir().expect("tempdir");
        let home = temp
            .path()
            .join(if custom_root { "empty-home" } else { "home" });
        let repo = temp.path().join(dir);
        let root = if custom_root {
            temp.path().join("custom-root")
        } else {
            home.join(".orbit")
        };
        let root_arg = root.to_string_lossy().into_owned();
        fs::create_dir_all(&home).expect("create isolated home");
        fs::create_dir_all(&repo).expect("create repo");
        SeededRepo::new(&repo)
            .readme("# routine root test\n")
            .build();
        let fx = Self {
            _temp: temp,
            home,
            repo,
            root,
            root_arg,
            custom_root,
            workspace: ws.to_string(),
            routine_name: String::new(),
        };
        fx.run(&Self::init_args(machine, prefix));
        fx.run(&["workspace", "init", "--name", ws]);
        fx
    }

    fn init_args<'a>(machine: &'a str, prefix: &'a str) -> [&'a str; 6] {
        [
            "init",
            "--non-interactive",
            "--machine-name",
            machine,
            "--task-prefix",
            prefix,
        ]
    }

    fn add_home_workspace(&self, dir: &str, ws: &str) -> PathBuf {
        let repo = self._temp.path().join(dir);
        fs::create_dir_all(&repo).expect("create repo");
        SeededRepo::new(&repo)
            .readme("# routine root test\n")
            .build();
        self.routed_in(&repo, &["workspace", "init", "--name", ws], None, &[])
            .assert()
            .success();
        repo
    }

    fn args<'a>(&'a self, args: &[&'a str]) -> Vec<&'a str> {
        if self.custom_root {
            [&["--root", self.root_arg.as_str()][..], args].concat()
        } else {
            args.to_vec()
        }
    }

    fn cmd(&self, cwd: &Path, envs: &[(&str, &str)]) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            cmd.env_remove(name);
        });
        cmd.current_dir(cwd)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .envs(envs.iter().copied());
        cmd
    }

    fn routed_in(
        &self,
        cwd: &Path,
        args: &[&str],
        root_env: Option<&Path>,
        envs: &[(&str, &str)],
    ) -> assert_cmd::Command {
        let mut cmd = self.cmd(cwd, envs);
        if let Some(root) = root_env {
            cmd.env("ORBIT_ROOT", root);
        }
        let managed = args
            .windows(2)
            .find_map(|pair| (pair[0] == "--root").then(|| PathBuf::from(pair[1])))
            .or_else(|| root_env.map(Path::to_path_buf));
        if let Some(root) = managed {
            cmd.env("ORBIT_MANAGED_RUN_CONTEXT", "1")
                .env("ORBIT_RUN_ID", "routine-root-test")
                .env("ORBIT_REGISTRY_ROOT", root);
        }
        cmd.args(args);
        cmd
    }

    fn routed(&self, args: &[&str]) -> assert_cmd::Command {
        self.routed_in(&self.repo, &self.args(args), None, &[])
    }

    fn run(&self, args: &[&str]) {
        self.routed(args).assert().success();
    }

    fn json_fmt(&self, args: &[&str]) -> Value {
        let full = [self.args(args).as_slice(), &["--format", "json"]].concat();
        self.json_in(&self.repo, &full, None, &[])
    }

    fn json_in(
        &self,
        cwd: &Path,
        args: &[&str],
        root_env: Option<&Path>,
        envs: &[(&str, &str)],
    ) -> Value {
        let out = self
            .routed_in(cwd, args, root_env, envs)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&out).unwrap_or_else(|err| {
            panic!(
                "parse JSON from `orbit {}`: {err}\n{}",
                args.join(" "),
                String::from_utf8_lossy(&out)
            )
        })
    }

    fn text(&self, args: &[&str]) -> String {
        output_text(self.routed(args).assert().success().get_output())
    }

    fn fail(&self, args: &[&str]) -> String {
        let out = self
            .cmd(&self.repo, &[])
            .args(self.args(args))
            .assert()
            .failure()
            .get_output()
            .clone();
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn unmanaged(&self, cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
        self.cmd(cwd, envs).args(args).output().expect("run orbit")
    }

    fn operator(&self, cwd: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
        self.cmd(cwd, &[("ORBIT_OPERATOR", "1")])
            .args(args)
            .assert()
    }

    fn assert_home_empty(&self) {
        let entries = crate::isolated_home::isolated_home_entries(&self.home);
        assert!(
            entries.is_empty(),
            "touched HOME at {}:\n{}",
            self.home.display(),
            entries.join("\n")
        );
    }

    fn open_db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.root.join("orbit.db")).expect("host database")
    }

    fn seed_fire(
        &self,
        db: &rusqlite::Connection,
        routine: &str,
        fire: (&str, i64, &str, &str),
        times: (&str, &str),
    ) {
        let (slot, att, st, id) = fire;
        let (cr, up) = times;
        db.execute(
            "INSERT INTO routine_fires \
             (routine_name, slot, attempt, state, run_id, source_workspace, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![routine, slot, att, st, id, &self.workspace, cr, up],
        )
        .expect("insert routine fire");
    }

    fn first_scheduled_routine(&self) -> String {
        let list = self.json_fmt(&["routine", "list"]);
        list["routines"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["next_due"].is_string()))
            .and_then(|row| row["name"].as_str())
            .unwrap_or_else(|| panic!("a cron-scheduled seeded routine: {list}"))
            .to_string()
    }

    fn sample_tz_window(&self, args: &[&str], tz: &str) -> TzSample {
        let base = self.args(args);
        let json_args = [base.as_slice(), &["--format", "json"]].concat();
        let env = [("TZ", tz)];
        let before = self.json_in(&self.repo, &json_args, None, &env);
        let (text, clock) = timed(|| {
            output_text(
                self.routed_in(&self.repo, &base, None, &env)
                    .assert()
                    .success()
                    .get_output(),
            )
        });
        let after = self.json_in(&self.repo, &json_args, None, &env);
        TzSample {
            before,
            text,
            after,
            clock,
        }
    }
}

fn output_text(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn routine_audit_controls(rows: &Value) -> Vec<(String, String)> {
    rows.as_array()
        .expect("audit rows")
        .iter()
        .filter(|row| row["command"] == "routine" && row["status"] == "success")
        .map(|row| {
            (
                row["subcommand"].as_str().unwrap_or("").to_owned(),
                row["target_id"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect()
}

fn write_routine(repo: &Path, name: &str, enabled: bool, trigger_yaml: &str) {
    let body = format!(
        "schemaVersion: 1\nname: {name}\nenabled: {enabled}\ntarget: job:store_gc_pipeline\n\
         trigger:\n  {trigger_yaml}\n"
    );
    fs::write(repo.join(format!(".orbit/routines/{name}.yaml")), body).expect("write routine");
}

fn write_disabled_cron_routine(repo: &Path, name: &str) {
    write_routine(
        repo,
        name,
        false,
        "cron: \"17 5 * * 1\"\n  missed_run: skip",
    );
}

fn workspace_id(repo: &Path) -> String {
    let raw = fs::read(repo.join(".orbit/config.yaml")).expect("read workspace config");
    let cfg: serde_yaml::Value = serde_yaml::from_slice(&raw).expect("parse workspace config");
    cfg["workspace_id"]
        .as_str()
        .expect("workspace_id")
        .to_owned()
}

fn timed<T>(run: impl FnOnce() -> T) -> (T, ClockWindow) {
    let start = Utc::now();
    (run(), (start, Utc::now()))
}

fn short_utc_forms(instant: &str, clock: ClockWindow) -> Vec<String> {
    [clock.0, clock.1]
        .into_iter()
        .map(|now| crate::short_time::short_utc_str_at(instant, now))
        .collect()
}

/// `human` must be short UTC and match `before` or `after` from the same command.
fn assert_short_utc_due(human: &str, before: &str, after: &str, clock: ClockWindow, surface: &str) {
    let short_re = regex::Regex::new(r"^(\d{4}-)?(\d\d-\d\d )?\d\d:\d\d$").expect("short regex");
    assert!(
        short_re.is_match(human),
        "{surface} must read in short UTC, got {human:?}"
    );
    let expected: Vec<String> = [before, after]
        .into_iter()
        .flat_map(|due| short_utc_forms(due, clock))
        .collect();
    assert!(
        expected.iter().any(|short| short == human),
        "{surface} expected {expected:?}, got {human:?}"
    );
}

fn assert_short_utc_lines(
    haystack: &str,
    instant: &str,
    clock: ClockWindow,
    templates: &[&str],
    label: &str,
) {
    let forms = short_utc_forms(instant, clock);
    assert!(
        forms.iter().any(|short| templates
            .iter()
            .all(|tpl| haystack.contains(&tpl.replace("{}", short)))),
        "{label} ({forms:?}):\n{haystack}"
    );
}

fn assert_in_order(text: &str, needles: &[&str], ctx: &str) {
    let mut prev = 0;
    for needle in needles {
        let pos = text
            .find(needle)
            .unwrap_or_else(|| panic!("{ctx}: missing {needle:?}:\n{text}"));
        assert!(pos >= prev, "{ctx}: {needle:?} out of order:\n{text}");
        prev = pos;
    }
}

/// Durable entries under `root`, excluding `.generation-participants/`.
fn tree_entries(root: &Path) -> Vec<String> {
    let mut entries = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("read directory") {
            let entry = entry.expect("directory entry");
            let path = entry.path();
            if path
                .file_name()
                .is_some_and(|nm| nm == ".generation-participants")
            {
                continue;
            }
            let is_dir = entry.file_type().expect("entry type").is_dir();
            entries.push(format!(
                "{} dir={is_dir}",
                path.strip_prefix(root).expect("rel").display()
            ));
            if is_dir {
                pending.push(path);
            }
        }
    }
    entries.sort();
    entries
}

fn audit_db_path(global_root: &Path) -> PathBuf {
    let roots = orbit_config::ConfigRoots::global_only(global_root);
    orbit_config::resolved_audit_db_path(&orbit_common::Env::capture(), &roots).expect("audit db")
}

/// `routine` audit rows under `global_root` as `(subcommand, status)` in write order.
fn routine_audit_rows(global_root: &Path) -> Vec<(String, String)> {
    let db = audit_db_path(global_root);
    if !db.exists() {
        return Vec::new();
    }
    let conn = rusqlite::Connection::open(&db).expect("open audit database");
    let mut stmt = conn
        .prepare(
            "SELECT COALESCE(subcommand, ''), status FROM audit_events \
             WHERE command = 'routine' ORDER BY id",
        )
        .expect("prepare routine audit query");
    stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })
    .expect("query routine audit rows")
    .map(|row| row.expect("routine audit row"))
    .collect()
}

fn assert_audit_rows(global_root: &Path, expected: &[(&str, &str)], ctx: &str) {
    let rows = routine_audit_rows(global_root);
    let shape: Vec<_> = rows
        .iter()
        .map(|(sub, st)| (sub.as_str(), st.as_str()))
        .collect();
    assert_eq!(shape, expected, "{ctx}");
}

fn run_contract_rows(rows: &[(&str, fn())]) {
    for &(name, check) in rows {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}

#[test]
fn removed_checkout_validation_preserves_each_command_persistence_policy() {
    isolated_child!("removed_checkout_validation_preserves_each_command_persistence_policy");
    let fx = Fixture::initialized();
    let reg = fx.root.join("workspaces.json");
    let before = fs::read(&reg).expect("registry before checkout removal");
    fs::rename(&fx.repo, fx.repo.with_extension("removed")).expect("move checkout");
    let in_root = |args: &[&str]| fx.json_in(&fx.root, &fx.args(args), None, &[]);

    let list = in_root(&["routine", "list", "--json"]);
    assert_eq!(list["routines"], json!([]), "{list}");
    assert_eq!(fs::read(&reg).unwrap(), before);

    let listed = in_root(&["workspace", "list", "--json"]);
    assert_eq!(listed[0]["status"], "invalid", "{listed}");
    // Listing reports validation without persisting it.
    assert_eq!(fs::read(&reg).unwrap(), before);

    // Clock discovery persists validation even when no workspace can be swept.
    let sweep = in_root(&["clock", "tick", "--dry-run", "--json"]);
    assert_eq!(sweep["reports"], json!([]), "{sweep}");
    let persisted: Value = serde_json::from_slice(&fs::read(&reg).unwrap()).unwrap();
    assert_eq!(persisted["workspaces"][0]["status"], "invalid");
}

#[test]
fn clock_tick_reports_where_the_pass_spent_its_time() {
    isolated_child!("clock_tick_reports_where_the_pass_spent_its_time");
    let fx = Fixture::initialized();
    let tick = |extra: &[&str]| {
        let args = [fx.args(&["clock", "tick"]).as_slice(), extra].concat();
        fx.unmanaged(&fx.repo, &args, &[])
    };
    let timing_lines = |out: &[u8]| {
        String::from_utf8_lossy(out)
            .lines()
            .filter(|ln| ln.starts_with("clock tick timing: "))
            .count()
    };

    let plain = tick(&[]);
    assert!(plain.status.success(), "{plain:?}");
    assert_eq!(timing_lines(&plain.stdout), 1, "{plain:?}");

    let machine = tick(&["--json"]);
    assert!(machine.status.success(), "{machine:?}");
    let doc: Value = serde_json::from_slice(&machine.stdout).expect("one JSON document");
    let timing = &doc["timing"];
    for field in ["wall_ms", "cpu_ms", "lock_wait_ms", "lock_records_ms"] {
        assert!(timing[field].is_u64(), "{field}: {doc}");
    }
    assert_eq!(timing["deferred_workspaces"], 0, "{doc}");
    assert_eq!(
        timing["slowest_workspace"]["workspace"], "routine-root",
        "{doc}"
    );
    assert!(timing["steps"].is_array(), "{doc}");
    let reports = doc["reports"].as_array().expect("reports");
    let routines: Vec<_> = reports
        .iter()
        .filter(|report| report["kind"] == "routine")
        .collect();
    assert!(!routines.is_empty(), "{doc}");
    assert!(
        routines
            .iter()
            .all(|routine| routine["elapsed_ms"].is_u64()),
        "{doc}"
    );

    // A pass that fails once it has begun still says where its time went.
    let clock_toml = fx.root.join("clock.toml");
    orbit_common::fs::io::atomic_write_text(&clock_toml, "not toml [").expect("break clock.toml");
    let failed = tick(&[]);
    assert!(!failed.status.success(), "{failed:?}");
    assert_eq!(timing_lines(&failed.stdout), 1, "{failed:?}");

    let check_err = |args: &[&str]| {
        let out = tick(args);
        assert!(
            !out.status.success() && out.stdout.is_empty(),
            "{args:?}: {out:?}"
        );
        let err: Value = serde_json::from_slice(&out.stderr).unwrap_or_else(|parse| {
            panic!(
                "{args:?}: one JSON object on stderr ({parse}):\n{}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        assert!(
            err["code"].is_string() && err["error"].is_string(),
            "{args:?}: {err}"
        );
    };
    for args in [
        &["--json"][..],
        &["--format", "json"],
        &["--format", "ndjson"],
    ] {
        check_err(args);
    }
    fs::remove_file(&clock_toml).expect("remove broken clock.toml");
    check_err(&["--workspace", "no-such-workspace", "--json"]);
}

fn routine_list_preserves_unchanged_registry_modification_time() {
    let fx = Fixture::initialized();
    let reg = fx.root.join("workspaces.json");
    let contents = fs::read(&reg).expect("read initialized registry");
    // A rewrite must get a different timestamp, even on coarse-resolution filesystems.
    let target_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    fs::File::options()
        .write(true)
        .open(&reg)
        .expect("open")
        .set_modified(target_time)
        .expect("set_modified");
    let mtime = || fs::metadata(&reg).expect("meta").modified().expect("mtime");
    let modified = mtime();

    let list = fx.json_fmt(&["routine", "list"]);
    let routines = list["routines"].as_array();
    assert!(routines.is_some_and(|rows| !rows.is_empty()), "{list}");
    assert_eq!(mtime(), modified, "mtime changed");
    assert_eq!(fs::read(&reg).expect("read after"), contents, "contents");
    fx.assert_home_empty();
}

/// NEXT DUE and LAST FIRE read in short UTC whatever the host zone [ORB-14709];
/// `routine show` reads due, fire, pause and breaker instants the same way [ORB-30444].
fn routine_list_prints_next_due_and_last_fire_in_one_zone() {
    let fx = Fixture::initialized();
    let sched = fx.first_scheduled_routine();
    let fixed_slot = "2026-01-15T08:00:00+00:00";
    fn due_str(doc: &Value) -> &str {
        doc["next_due"].as_str().unwrap_or_else(|| panic!("{doc}"))
    }
    let listed_due = |list: &Value| {
        let rows = list["routines"].as_array().expect("routines");
        due_str(
            rows.iter()
                .find(|row| row["name"] == sched)
                .unwrap_or_else(|| panic!("{list}")),
        )
        .to_string()
    };

    {
        let db = fx.open_db();
        let times = ("2026-01-15T08:00:01+00:00", "2026-01-15T08:01:00+00:00");
        fx.seed_fire(
            &db,
            &sched,
            (fixed_slot, 1, "succeeded", "jrun-zone-fixture"),
            times,
        );
    }

    let TzSample {
        before: before_l,
        text,
        after: after_l,
        clock: clock_l,
    } = fx.sample_tz_window(&["routine", "list"], "Asia/Kolkata");
    let row = text
        .lines()
        .find(|ln| ln.contains(&sched))
        .unwrap_or_else(|| panic!("{text}"));
    let rfc_re = regex::Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d").expect("instant pattern");
    assert!(
        !rfc_re.is_match(row),
        "no full RFC 3339 instant in human row:\n{row}"
    );
    let next_due = row.split('\t').nth(5).unwrap_or_default();
    assert_short_utc_due(
        next_due,
        &listed_due(&before_l),
        &listed_due(&after_l),
        clock_l,
        "NEXT DUE",
    );
    assert_short_utc_lines(
        row,
        fixed_slot,
        clock_l,
        &["succeeded @ {}"],
        "UTC fire in short UTC",
    );

    {
        let db = fx.open_db();
        db.execute(
            "INSERT INTO routine_breaker_events (routine_name, event, actor, detail, run_id, at) \
             VALUES (?1, 'tripped', 'sweep', 'timeout', 'jrun-zone-fixture', ?2)",
            rusqlite::params![&sched, fixed_slot],
        )
        .expect("record breaker event");
        let ts = "2026-01-15T08:02:00+00:00";
        fx.seed_fire(
            &db,
            &sched,
            ("manual-token", 1, "succeeded", "jrun-token-fixture"),
            (ts, ts),
        );
    }
    fx.run(&["routine", "pause", &sched]);

    let TzSample {
        before: before_d,
        text: detail,
        after: detail_json,
        clock: clock_d,
    } = fx.sample_tz_window(&["routine", "show", &sched], "Asia/Kolkata");
    let (due_json, paused_at) = (
        due_str(&detail_json),
        detail_json["paused_at"].as_str().expect("paused_at"),
    );
    let detail_due = detail
        .lines()
        .find_map(|ln| ln.strip_prefix("Next due: "))
        .unwrap_or_else(|| panic!("{detail}"));
    assert_short_utc_due(
        detail_due,
        due_str(&before_d),
        due_json,
        clock_d,
        "detail Next due",
    );
    assert_short_utc_lines(
        &detail,
        paused_at,
        clock_d,
        &["Paused: yes (since {})"],
        "pause short UTC",
    );
    assert_short_utc_lines(
        &detail,
        fixed_slot,
        clock_d,
        &[
            "  [tripped] {} by sweep (timeout) run jrun-zone-fixture",
            "[succeeded] slot {} attempt 1 run jrun-zone-fixture",
        ],
        "breaker and UTC fire in short UTC",
    );
    assert!(
        detail.contains("[succeeded] slot manual-token attempt 1 run jrun-token-fixture"),
        "{detail}"
    );
    let full_re = regex::Regex::new(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d").expect("full instant");
    assert!(
        full_re.is_match(due_json),
        "structured next_due keeps full instant: {due_json}"
    );
    assert_eq!(detail_json["breaker_events"][0]["at"], fixed_slot);
    let fires = detail_json["recent_fires"]
        .as_array()
        .expect("recent_fires");
    assert!(
        fires.iter().any(|fi| fi["slot"] == fixed_slot)
            && fires.iter().any(|fi| fi["slot"] == "manual-token"),
        "{detail_json}"
    );
    fx.assert_home_empty();
}

fn routine_list_honors_explicit_root_over_uninitialized_home_and_environment() {
    let fx = Fixture::initialized();
    let uninit = fx.home.join(".orbit");
    let args = fx.args(&["routine", "list", "--format", "json"]);
    let list = fx.json_in(&fx.repo, &args, Some(&uninit), &[]);
    assert_eq!(list["machine_name"], "routine-root-host");
    assert!(
        list["routines"]
            .as_array()
            .expect("routines")
            .iter()
            .any(|row| row["name"] == fx.routine_name),
        "custom-root list omitted seeded routine: {list}"
    );
    fx.assert_home_empty();
}

fn routine_list_workspace_selector_scopes_results_and_reports_empty_workspaces() {
    let fx = Fixture::in_home("routine-filter-host", "RF", "root-repo", "routine-root");
    let other_repo = fx.add_home_workspace("other-repo", "other-workspace");
    let paths: Vec<_> = fs::read_dir(other_repo.join(".orbit/routines"))
        .expect("read routines")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml"))
        })
        .collect();
    assert!(paths.len() > 1, "fixture seeds multiple routines");
    for path in paths.iter().skip(1) {
        fs::remove_file(path).expect("remove unrelated seeded routine");
    }

    let empty_repo = fx.add_home_workspace("empty-repo", "empty-workspace");
    let empty_dir = empty_repo.join(".orbit/routines");
    if empty_dir.exists() {
        fs::remove_dir_all(empty_dir).expect("remove empty workspace routines");
    }

    let other_list = fx.json_fmt(&["routine", "list", "--workspace", "other-workspace"]);
    let other_rows = other_list["routines"]
        .as_array()
        .expect("selected routine array");
    assert_eq!(other_rows.len(), 1, "{other_list}");
    assert_eq!(other_rows[0]["source"], "other-workspace");

    let empty_list = fx.json_fmt(&["routine", "list", "--workspace", "empty-workspace"]);
    assert_eq!(empty_list["routines"], json!([]));
    let empty_text = fx.text(&["routine", "list", "--workspace", "empty-workspace"]);
    assert!(
        empty_text.contains("no routines found in workspace 'empty-workspace'"),
        "{empty_text}"
    );
}

fn routine_commands_honor_orbit_root_and_mutate_only_the_selected_root() {
    let fx = Fixture::initialized();
    let root = Some(fx.root.as_path());
    let env_json = |args: &[&str]| fx.json_in(&fx.repo, args, root, &[]);
    let list = env_json(&["routine", "list", "--format", "json"]);
    assert_eq!(list["machine_name"], "routine-root-host");

    fx.run(&["routine", "pause", &fx.routine_name]);
    let show = ["routine", "show", &fx.routine_name, "--format", "json"];
    let paused = env_json(&show);
    assert!(paused["paused_at"].is_string(), "not paused: {paused}");

    fx.routed_in(
        &fx.repo,
        &["routine", "resume", &fx.routine_name],
        root,
        &[],
    )
    .assert()
    .success();
    let resumed = fx.json_fmt(&["routine", "show", &fx.routine_name]);
    assert!(resumed["paused_at"].is_null(), "stayed paused: {resumed}");
    fx.assert_home_empty();
}

fn routine_pause_rejects_unknown_names_and_reports_json_for_known_ones() {
    let fx = Fixture::initialized();
    let stderr = fx.fail(&["routine", "pause", "no-such-routine"]);
    assert!(
        stderr.contains("no routine named 'no-such-routine'"),
        "{stderr}"
    );

    for (sub, paused) in [("pause", true), ("resume", false)] {
        let res = fx.json_fmt(&["routine", sub, &fx.routine_name]);
        if sub == "pause" {
            assert_eq!(res["routine"], fx.routine_name.as_str());
        }
        assert_eq!(res["paused"], paused, "{sub}: {res}");
        assert_eq!(res["changed"], true, "{sub}: {res}");
    }

    // Each control row names the routine it was asked about.
    let rows = fx.json_in(&fx.repo, &fx.args(&["audit", "list", "--json"]), None, &[]);
    let controls: Vec<_> = routine_audit_controls(&rows)
        .into_iter()
        .filter(|(sub, _)| sub == "pause" || sub == "resume")
        .collect();
    let name = fx.routine_name.clone();
    assert_eq!(
        controls,
        [("resume".into(), name.clone()), ("pause".into(), name)],
        "{rows}"
    );
    fx.assert_home_empty();
}

/// A pause or resume whose audit row the store refuses still succeeds with its
/// own result and warns on stderr; a refused pause in machine mode emits one
/// JSON error object on stderr with `audit_warning` (STD-01 R19).
fn routine_pause_and_resume_warn_when_their_audit_row_cannot_be_written() {
    let fx = Fixture::initialized();
    rusqlite::Connection::open(audit_db_path(&fx.root))
        .expect("open audit db")
        .execute_batch(
            "CREATE TRIGGER injected_routine_control_audit_failure \
             BEFORE INSERT ON audit_events \
             WHEN NEW.command = 'routine' AND NEW.subcommand IN ('pause', 'resume') \
             BEGIN SELECT RAISE(ABORT, 'injected audit write failure'); END;",
        )
        .expect("install audit failure trigger");

    let has_warn = |txt: &str| {
        txt.contains("failed to write audit event") && txt.contains("injected audit write failure")
    };
    for (sub, paused, fmt) in [
        ("pause", true, "json"),
        ("resume", false, "json"),
        ("pause", true, "table"),
    ] {
        let args = ["routine", sub, &fx.routine_name, "--format", fmt];
        let out = fx.routed(&args).assert().success().get_output().clone();
        if fmt == "json" {
            let res: Value = serde_json::from_slice(&out.stdout).expect("routine control JSON");
            assert_eq!(res["paused"], paused, "{sub}: {res}");
            assert_eq!(res["changed"], true, "{sub}: {res}");
        } else {
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                stdout.contains(&format!("paused '{}' on this host", fx.routine_name)),
                "{stdout}"
            );
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("warning: failed to write audit event") && has_warn(&stderr),
            "{stderr}"
        );
    }

    let missing_err = "no routine named 'no-such-routine'";
    fx.routed(&["routine", "pause", "no-such-routine"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(missing_err))
        .stderr(predicates::str::contains(
            "warning: failed to write audit event",
        ));

    for fmt in ["json", "ndjson"] {
        let args = ["routine", "pause", "no-such-routine", "--format", fmt];
        let out = fx.routed(&args).assert().failure().get_output().clone();
        assert!(
            out.stdout.is_empty(),
            "{fmt}: stdout not empty: {:?}",
            out.stdout
        );
        let err: Value = serde_json::from_slice(&out.stderr).unwrap_or_else(|parse| {
            panic!(
                "{fmt}: one JSON object on stderr ({parse}):\n{}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        assert!(
            err["error"]
                .as_str()
                .is_some_and(|msg| msg.contains(missing_err)),
            "{fmt}: {err}"
        );
        assert!(
            err["audit_warning"].as_str().is_some_and(has_warn),
            "{fmt}: {err}"
        );
    }
}

/// `routine pause` and `resume` given `--root` or `ORBIT_ROOT` audit their rows
/// in the store they changed, whether or not HOME has a database.
#[test]
fn routine_pause_and_resume_audit_the_store_that_root_selects() {
    isolated_child!("routine_pause_and_resume_audit_the_store_that_root_selects");
    let cycle = [
        ("pause", "success"),
        ("resume", "success"),
        ("pause", "failure"),
    ];
    let check_ok = |out: std::process::Output, msg: &str| {
        assert!(
            out.status.success(),
            "{msg}:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    for home_has_store in [false, true] {
        let fx = Fixture::initialized();
        let name = fx.routine_name.as_str();
        let home_store = fx.home.join(".orbit");
        if home_has_store {
            let init = Fixture::init_args("routine-root-home", "RH");
            fx.routed_in(&fx.repo, &init, None, &[]).assert().success();
        }
        assert_eq!(
            home_store.join("orbit.db").exists(),
            home_has_store,
            "HOME store"
        );

        let orbit_root_env = [("ORBIT_ROOT", fx.root_arg.as_str())];
        let managed_env = [
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_RUN_ID", "routine-root-test"),
            ("ORBIT_REGISTRY_ROOT", fx.root_arg.as_str()),
        ];
        for (mode, use_flag, envs, count) in [
            ("--root", true, &[][..], 1usize),
            ("ORBIT_ROOT", false, &orbit_root_env[..], 2usize),
        ] {
            let call = |args: &[&str]| {
                let owned = if use_flag {
                    fx.args(args)
                } else {
                    args.to_vec()
                };
                fx.unmanaged(&fx.repo, &owned, envs)
            };
            for sub in ["pause", "resume"] {
                check_ok(call(&["routine", sub, name]), &format!("{sub} ({mode})"));
            }
            assert!(
                !call(&["routine", "pause", "no-such-routine"])
                    .status
                    .success(),
                "{mode}"
            );
            if use_flag {
                let broker = [
                    managed_env.as_slice(),
                    &[("ORBIT_PLUGIN_BROKER", "relay.sock")],
                ]
                .concat();
                let res = fx.unmanaged(&fx.repo, &fx.args(&["routine", "resume", name]), &broker);
                assert!(!res.status.success(), "broker must refuse resume");
            }
            let want: Vec<_> = cycle
                .iter()
                .copied()
                .cycle()
                .take(cycle.len() * count)
                .collect();
            let ctx = format!("{mode} HOME={home_has_store}");
            assert_audit_rows(&fx.root, &want, &ctx);
            assert_audit_rows(&home_store, &[], &ctx);
        }
        assert_eq!(
            home_store.join("orbit.db").exists(),
            home_has_store,
            "ORBIT_ROOT HOME"
        );
        if !home_has_store {
            continue;
        }

        let home_repo = fx.add_home_workspace("home-repo", "home-routine-workspace");
        write_disabled_cron_routine(&home_repo, "home-routine");
        check_ok(
            fx.unmanaged(&home_repo, &["routine", "pause", "home-routine"], &[]),
            "pause",
        );
        assert_audit_rows(&home_store, &[("pause", "success")], "unmanaged HOME audit");
        assert_eq!(
            routine_audit_rows(&fx.root).len(),
            6,
            "selected store unchanged"
        );
        check_ok(
            fx.unmanaged(
                &home_repo,
                &["routine", "resume", "home-routine"],
                &managed_env,
            ),
            "managed",
        );
        assert_eq!(
            routine_audit_rows(&fx.root).last(),
            Some(&("resume".into(), "success".into())),
            "managed audit"
        );
    }
}

/// `routine enable`/`disable` select a routine host-wide but audit under the
/// invoking workspace, refusing another workspace's routine without a write.
#[test]
fn routine_toggle_edits_and_audits_only_the_invoking_workspace() {
    isolated_child!("routine_toggle_edits_and_audits_only_the_invoking_workspace");
    let fx = Fixture::in_home("routine-toggle-host", "RT", "toggle-a", "toggle-a");
    let repo_a = fx.repo.as_path();
    let repo_b = fx.add_home_workspace("toggle-b", "toggle-b");
    let (name_a, name_b) = ("toggle-a", "toggle-b");
    let (rt_a, rt_b) = ("resident-cycle-a", "resident-cycle-b");
    write_disabled_cron_routine(repo_a, rt_a);
    write_disabled_cron_routine(&repo_b, rt_b);

    let def = |repo: &Path, rt: &str| {
        fs::read_to_string(repo.join(format!(".orbit/routines/{rt}.yaml"))).expect("read")
    };
    let toggles = |ws_repo: &Path| {
        let id = workspace_id(ws_repo);
        let args = ["audit", "list", "--workspace-id", &id, "--json"];
        routine_audit_controls(&fx.json_in(ws_repo, &args, None, &[]))
    };
    let op_json = |cwd: &Path, args: &[&str]| -> Value {
        serde_json::from_slice(&fx.operator(cwd, args).success().get_output().stdout)
            .expect("toggle JSON")
    };
    let (before_a, before_b) = (def(repo_a, rt_a), def(&repo_b, rt_b));

    let check_refused = |cwd: &Path, args: &[&str], snippets: &[&str]| {
        let out = fx.operator(cwd, args).failure().get_output().clone();
        let stderr = String::from_utf8_lossy(&out.stderr);
        for snippet in snippets {
            assert!(stderr.contains(snippet), "{args:?}: {stderr}");
        }
    };
    check_refused(
        repo_a,
        &["--workspace", name_a, "routine", "enable", rt_b],
        &["workspace_mismatch:", name_b, "--workspace"],
    );
    check_refused(
        repo_a,
        &["routine", "enable", "no-such-routine"],
        &["routine_not_found: routine 'no-such-routine' was not found"],
    );
    check_refused(repo_a, &["routine", "enable", rt_b], &[]);
    check_refused(
        &repo_b,
        &["--workspace", name_b, "routine", "disable", rt_a],
        &[],
    );
    assert_eq!(
        (def(repo_a, rt_a), def(&repo_b, rt_b)),
        (before_a.clone(), before_b.clone())
    );

    for (verb, enabled) in [("enable", true), ("disable", false)] {
        let out = op_json(
            repo_a,
            &["--workspace", name_b, "routine", verb, rt_b, "--json"],
        );
        assert_eq!(
            (&out["enabled"], &out["changed"]),
            (&json!(enabled), &json!(true)),
            "{out}"
        );
        assert_eq!(
            def(&repo_b, rt_b).contains("enabled: true"),
            enabled,
            "B `{verb}`"
        );
        assert_eq!(def(repo_a, rt_a), before_a, "A untouched");
    }
    fx.operator(repo_a, &["routine", "enable", rt_a]).success();
    assert!(def(repo_a, rt_a).contains("enabled: true"));
    assert_eq!(
        op_json(repo_a, &["routine", "enable", rt_a, "--json"])["changed"],
        false
    );
    assert_eq!(def(&repo_b, rt_b), before_b, "B back to disabled");
    assert_eq!(
        toggles(&repo_b),
        [
            ("disable".into(), rt_b.into()),
            ("enable".into(), rt_b.into())
        ]
    );
    assert_eq!(
        toggles(repo_a),
        [
            ("enable".into(), rt_a.into()),
            ("enable".into(), rt_a.into())
        ]
    );
}

/// Disabling the last enabled preparation routine prints what changes for
/// admission and enabling one ends the off state; any other routine prints neither.
#[test]
fn routine_toggle_names_the_task_pilot_switch() {
    isolated_child!("routine_toggle_names_the_task_pilot_switch");
    let fx = Fixture::in_home("pilot-switch-host", "PS", "pilot-switch", "pilot-switch");
    let other = "other-routine";
    write_disabled_cron_routine(&fx.repo, other);
    let pilot = "task-pilot-pilot-switch";
    let (off, on) = ("Task pilot is off", "Task pilot is on");

    for (case, verb, name, required, forbidden) in [
        ("enable non-pilot", "enable", other, &[][..], &[off, on][..]),
        ("disable non-pilot", "disable", other, &[], &[off, on]),
        (
            "disable pilot",
            "disable",
            pilot,
            &[off, "without file locks"],
            &[],
        ),
        ("disable pilot again", "disable", pilot, &[], &[off, on]),
        (
            "enable pilot",
            "enable",
            pilot,
            &[on, "footprint and complexity rules"],
            &[],
        ),
        ("enable pilot again", "enable", pilot, &[], &[off, on]),
    ] {
        let out = fx
            .operator(&fx.repo, &["routine", verb, name])
            .success()
            .get_output()
            .clone();
        let text = String::from_utf8_lossy(&out.stdout);
        for snippet in required {
            assert!(text.contains(snippet), "{case}: {text}");
        }
        for snippet in forbidden {
            assert!(!text.contains(snippet), "{case}: {text}");
        }
    }
}

/// Short UTC form stays valid across UTC midnight and UTC new year.
#[test]
fn short_utc_due_forms_cover_a_utc_midnight_and_a_new_year() {
    let parse = |raw| crate::short_time::parse_rfc3339(raw).expect("fixed RFC 3339 instant");
    for (due, start, end, expected, labels, rejected) in [
        (
            "2026-11-30T00:35:00+00:00",
            "2026-11-29T23:59:59+00:00",
            "2026-11-30T00:00:01+00:00",
            ["11-30 00:35", "00:35"],
            ["before UTC midnight", "after UTC midnight"],
            Some("06:05"),
        ),
        (
            "2027-01-01T00:35:00+00:00",
            "2026-12-31T23:59:59+00:00",
            "2027-01-01T00:00:01+00:00",
            ["2027-01-01 00:35", "00:35"],
            ["before UTC new year", "after UTC new year"],
            None,
        ),
    ] {
        let window = (parse(start), parse(end));
        let forms = short_utc_forms(due, window);
        assert_eq!(forms, expected);
        for (want, label) in expected.into_iter().zip(labels) {
            assert_short_utc_due(want, due, due, window, label);
        }
        if let Some(other_zone) = rejected {
            assert!(
                !forms.iter().any(|short| short == other_zone),
                "other-zone wall clock"
            );
        }
    }
}

/// A routine and an auto-task seeded by a plugin this host never enabled are
/// hidden from default listings, shown inactive on opt-in, and resolved by `show`.
fn plugin_seeded_definitions_whose_plugin_is_off_are_hidden_but_still_shown_by_name() {
    let fx = Fixture::initialized();
    let seeded = fx.json_fmt(&["routine", "show", &fx.routine_name]);
    let dir = PathBuf::from(seeded["path"].as_str().expect("path"))
        .parent()
        .expect("dir")
        .to_path_buf();
    let rt_yaml = "# provenance: plugin:ghost@1.0.0\nschemaVersion: 1\nname: ghost-refresh\n\
                   trigger: { cron: \"* * * * *\" }\ntarget: job:ghost_refresh_pipeline\n";
    fs::write(dir.join("ghost-refresh.yaml"), rt_yaml).expect("write seeded routine");

    let defaults = fx.json_fmt(&["auto-task", "list"]);
    let template = defaults
        .as_array()
        .and_then(|rows| rows.first())
        .and_then(|row| row["name"].as_str())
        .unwrap_or_else(|| panic!("a default auto-task: {defaults}"))
        .to_string();
    let shown = fx.json_fmt(&["auto-task", "show", &template]);
    let src = PathBuf::from(shown["definition_source"]["path"].as_str().expect("path"));
    let body = fs::read_to_string(&src)
        .expect("read default auto-task")
        .replace(&format!("name: {template}"), "name: ghost-reindex");
    fs::write(
        src.with_file_name("ghost-reindex.yaml"),
        format!("# provenance: plugin:ghost@1.0.0\n{body}"),
    )
    .expect("write auto-task");

    let find = |val: &Value, key: Option<&str>, target: &str| {
        key.map_or(val, |ky| &val[ky])
            .as_array()
            .expect("array")
            .iter()
            .find(|it| it["name"] == target)
            .cloned()
    };

    let auto_tasks = fx.json_fmt(&["auto-task", "list"]);
    assert!(
        find(&auto_tasks, None, "ghost-reindex").is_none()
            && find(&auto_tasks, None, &template).is_some()
    );
    assert!(!fx.text(&["auto-task", "list"]).contains("ghost-reindex"));
    let routines = fx.json_fmt(&["routine", "list"]);
    assert!(
        find(&routines, Some("retired"), "ghost-refresh").is_none()
            && find(&routines, Some("routines"), "ghost-refresh").is_none()
    );
    assert!(!fx.text(&["routine", "list"]).contains("ghost-refresh"));

    let check_opt_in = |args: &[&str], key: Option<&str>, target: &str, rkey: &str, rpat: &str| {
        let all = fx.json_fmt(args);
        let item = find(&all, key, target).unwrap_or_else(|| panic!("{target}: {all}"));
        assert_eq!(item["plugin_inactive"], true, "{item}");
        assert!(
            item[rkey].as_str().is_some_and(|rsn| rsn.contains(rpat)),
            "{item}"
        );
    };
    let at_flags = ["auto-task", "list", "--include-inactive-plugins"];
    check_opt_in(
        &at_flags,
        None,
        "ghost-reindex",
        "skipped_reason",
        "orbit plugin enable ghost",
    );
    check_opt_in(
        &["routine", "list", "--all"],
        Some("retired"),
        "ghost-refresh",
        "reason",
        "plugin:ghost@1.0.0",
    );
    let listed = fx.text(&["auto-task", "list", "--all"]);
    assert!(
        listed.contains("ghost-reindex") && listed.contains("inactive"),
        "{listed}"
    );

    for (kind, name, pat) in [
        (
            "auto-task",
            "ghost-reindex",
            "inactive: seeded by plugin:ghost",
        ),
        (
            "routine",
            "ghost-refresh",
            "Inactive: seeded by plugin:ghost",
        ),
    ] {
        let shown = fx.json_fmt(&[kind, "show", name]);
        assert_eq!(shown["plugin_inactive"], true, "{shown}");
        assert!(
            if kind == "auto-task" {
                shown["skipped_reason"].is_string()
            } else {
                shown["effective"] == false
            },
            "{shown}"
        );
        assert!(
            fx.text(&[kind, "show", name]).contains(pat),
            "{kind}/{name}"
        );
    }
    fx.assert_home_empty();
}

/// STD-01 R31: read-only routine commands must not create a missing scheduler
/// database and leave the root tree unchanged, including when unwritable.
#[test]
fn routine_status_reads_fail_without_creating_missing_scheduler_database() {
    isolated_child!("routine_status_reads_fail_without_creating_missing_scheduler_database");
    let fx = Fixture::initialized();
    let db = fx.root.join("orbit.db");
    assert!(db.exists(), "init must create the scheduler database");
    fs::remove_file(&db).expect("remove scheduler database");
    let before = tree_entries(&fx.root);
    let check_failure = |stderr: &str, label: &str| {
        assert!(
            stderr.contains("orbit init"),
            "{label} must name setup remedy: {stderr}"
        );
        assert!(!db.exists(), "{label} created the scheduler database");
        assert_eq!(
            tree_entries(&fx.root),
            before,
            "{label} changed the root tree"
        );
    };

    for args in [
        &["routine", "list", "--format", "json"][..],
        &["routine", "show", fx.routine_name.as_str()],
    ] {
        check_failure(&fx.fail(args), &format!("`orbit {}`", args.join(" ")));
        fx.assert_home_empty();
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&fx.root).expect("root meta").permissions();
        let writable = perms.clone();
        perms.set_mode(0o555);
        fs::set_permissions(&fx.root, perms).expect("make root unwritable");
        let stderr = fx.fail(&["routine", "list", "--format", "json"]);
        fs::set_permissions(&fx.root, writable).expect("restore root permissions");
        check_failure(&stderr, "unwritable missing-store list");
    }
}

#[test]
fn routine_show_includes_automation_admitted_runs_and_cron_retries() {
    isolated_child!("routine_show_includes_automation_admitted_runs_and_cron_retries");
    let fx = Fixture::in_home("routine-show-host", "RS", "repo", "routine-show");
    let cron_rt = fx.first_scheduled_routine();
    let ws = workspace_id(&fx.repo);
    let runtime =
        orbit_core::composition::from_roots(&fx.root, &fx.repo.join(".orbit")).expect("rt");
    let db = fx.open_db();

    let seed_run = |id: &str, job: &str, st: &str, ts: &str, trigger| {
        db.execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, scheduled_at, started_at, finished_at, created_at) \
             VALUES (?1, ?2, ?3, 1, ?4, ?5, ?5, ?5, ?5)",
            rusqlite::params![id, &ws, job, st, ts],
        )
        .expect("insert automation job run");
        let mut state = PipelineState::new(id.to_string(), job.to_string(), json!({}));
        state.trigger = Some(trigger);
        orbit_core::app::run::write_run_state(runtime.stored(), id, &state).expect("write trigger");
    };
    let seed_state = |rt: &str, job: &str, consumer: &str, rows: &[(&str, &str, &str)]| {
        for &(id, st, ts) in rows {
            seed_run(id, job, st, ts, JobRunTrigger::state_routine(rt, consumer));
        }
    };
    let assert_fires = |name: &str, want: &[(&str, &str, u64, &str)]| {
        let doc = fx.json_fmt(&["routine", "show", name]);
        let got: Vec<_> = doc["recent_fires"]
            .as_array()
            .expect("recent_fires")
            .iter()
            .map(|fi| {
                (
                    fi["run_id"].as_str().unwrap_or(""),
                    fi["slot"].as_str().unwrap_or(""),
                    fi["attempt"].as_u64().unwrap_or(0),
                    fi["state"].as_str().unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(got, want, "{name}: {doc}");
        doc
    };
    let show_text = |name: &str| fx.text(&["routine", "show", name]);

    // 1. State-triggered routine with automation-admitted runs and no cron fires.
    let state_rt = "task-pilot-routine-show";
    let newer_ts = "2026-12-04T04:35:10.835243948+00:00";
    let older_ts = "2026-12-03T10:00:00+00:00";
    seed_state(
        state_rt,
        "task_pilot_pipeline",
        "state-consumer",
        &[
            ("jrun-state-older", "failed", older_ts),
            ("jrun-state-newer", "success", newer_ts),
        ],
    );
    let state_list = fx.json_fmt(&["routine", "list"]);
    let listed = state_list["routines"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == state_rt))
        .unwrap_or_else(|| panic!("state routine in list: {state_list}"));
    let state_doc = assert_fires(
        state_rt,
        &[
            ("jrun-state-newer", newer_ts, 1, "succeeded"),
            ("jrun-state-older", older_ts, 1, "failed"),
        ],
    );
    assert_eq!(
        state_doc["recent_fires"][0]["run_id"], listed["last_fire"]["run_id"],
        "last_fire"
    );
    let (state_text, state_clock) = timed(|| show_text(state_rt));
    assert!(!state_text.contains("Recent fires: none"), "{state_text}");
    assert_in_order(
        &state_text,
        &["run jrun-state-newer", "run jrun-state-older"],
        "state order",
    );
    assert_short_utc_lines(
        &state_text,
        newer_ts,
        state_clock,
        &["  [succeeded] slot {} attempt 1 run jrun-state-newer"],
        "automation fire short UTC",
    );

    // 2. Delivery-triggered routine with older cron-era retries plus newer automation runs.
    let deliv = "delivery-show";
    let deliv_trigger = "deliveries_landed: {branch: main, threshold: 1, max_wait_minutes: 10, \
                         coverage: landed_code_review_v1, max_items: 20, retries: 0}";
    write_routine(&fx.repo, deliv, true, deliv_trigger);
    let (d_slot, d_t1, d_t2) = (
        "2026-09-20T23:00:00+00:00",
        "2026-12-04T01:00:00+00:00",
        "2026-12-04T02:00:00+00:00",
    );
    for (att, st, id) in [
        (1, "failed", "jrun-delivery-cron-1"),
        (2, "succeeded", "jrun-delivery-cron-2"),
    ] {
        fx.seed_fire(
            &db,
            deliv,
            (d_slot, att, st, id),
            ("2026-09-20T23:00:01+00:00", "2026-09-20T23:01:00+00:00"),
        );
    }
    seed_state(
        deliv,
        "store_gc_pipeline",
        "delivery-consumer",
        &[
            ("jrun-delivery-auto-1", "failed", d_t1),
            ("jrun-delivery-auto-2", "success", d_t2),
        ],
    );
    assert_fires(
        deliv,
        &[
            ("jrun-delivery-auto-2", d_t2, 1, "succeeded"),
            ("jrun-delivery-auto-1", d_t1, 1, "failed"),
            ("jrun-delivery-cron-2", d_slot, 2, "succeeded"),
            ("jrun-delivery-cron-1", d_slot, 1, "failed"),
        ],
    );
    assert_in_order(
        &show_text(deliv),
        &[
            "run jrun-delivery-auto-2",
            "run jrun-delivery-cron-2",
            "run jrun-delivery-cron-1",
        ],
        "delivery order",
    );

    // 10+ newer automation runs push stale cron-era fires out of the 10-entry window.
    for idx in 3..=10 {
        let (id, ts) = (
            format!("jrun-delivery-auto-{idx}"),
            format!("2026-12-04T{idx:02}:00:00+00:00"),
        );
        seed_state(
            deliv,
            "store_gc_pipeline",
            "delivery-consumer",
            &[(&id, "success", &ts)],
        );
    }
    let sat_doc = fx.json_fmt(&["routine", "show", deliv]);
    let sat = sat_doc["recent_fires"]
        .as_array()
        .expect("saturated recent_fires");
    assert_eq!(sat.len(), 10, "{sat_doc}");
    assert_eq!(
        (&sat[0]["run_id"], &sat[9]["run_id"]),
        (
            &json!("jrun-delivery-auto-10"),
            &json!("jrun-delivery-auto-1")
        )
    );

    // 3. Condition-triggered routine with an admitted run.
    let cond = "cond-show";
    let cond_ts = "2026-12-04T06:00:00+00:00";
    write_routine(
        &fx.repo,
        cond,
        true,
        "condition:\n    scope: task\n    when: \"task.status == 'done'\"",
    );
    seed_run(
        "jrun-cond-1",
        "store_gc_pipeline",
        "success",
        cond_ts,
        JobRunTrigger::condition_routine(cond, "cond-consumer", "fire-1"),
    );
    assert_fires(cond, &[("jrun-cond-1", cond_ts, 1, "succeeded")]);
    assert!(show_text(cond).contains("run jrun-cond-1"));

    // 4. Cron-only routine preserves retry attempts and non-time slots.
    let c_slot = "2026-11-10T08:00:00+00:00";
    let (c_t1, c_t2, c_tm) = (
        "2026-11-10T08:00:01+00:00",
        "2026-11-10T08:05:01+00:00",
        "2026-11-09T08:00:00+00:00",
    );
    for (slot, att, st, id, ts) in [
        (c_slot, 1, "failed", "jrun-cron-retry-1", c_t1),
        (c_slot, 2, "succeeded", "jrun-cron-retry-2", c_t2),
        ("manual-token", 1, "succeeded", "jrun-cron-manual", c_tm),
    ] {
        fx.seed_fire(&db, &cron_rt, (slot, att, st, id), (ts, ts));
    }
    assert_fires(
        &cron_rt,
        &[
            ("jrun-cron-retry-2", c_slot, 2, "succeeded"),
            ("jrun-cron-retry-1", c_slot, 1, "failed"),
            ("jrun-cron-manual", "manual-token", 1, "succeeded"),
        ],
    );
    let (cron_text, cron_clock) = timed(|| show_text(&cron_rt));
    assert_short_utc_lines(
        &cron_text,
        c_slot,
        cron_clock,
        &[
            "[succeeded] slot {} attempt 2 run jrun-cron-retry-2",
            "[failed] slot {} attempt 1 run jrun-cron-retry-1",
        ],
        "cron retries in short UTC",
    );
    assert!(
        cron_text.contains("[succeeded] slot manual-token attempt 1 run jrun-cron-manual"),
        "non-time:\n{cron_text}"
    );
}

#[test]
fn routine_command_contracts_0() {
    run_contract_rows(&[
        (
            "routine_list_preserves_unchanged_registry_modification_time",
            routine_list_preserves_unchanged_registry_modification_time,
        ),
        (
            "routine_list_prints_next_due_and_last_fire_in_one_zone",
            routine_list_prints_next_due_and_last_fire_in_one_zone,
        ),
        (
            "routine_list_honors_explicit_root_over_uninitialized_home_and_environment",
            routine_list_honors_explicit_root_over_uninitialized_home_and_environment,
        ),
        (
            "routine_list_workspace_selector_scopes_results_and_reports_empty_workspaces",
            routine_list_workspace_selector_scopes_results_and_reports_empty_workspaces,
        ),
    ]);
}

#[test]
fn routine_command_contracts_1() {
    run_contract_rows(&[
        (
            "routine_commands_honor_orbit_root_and_mutate_only_the_selected_root",
            routine_commands_honor_orbit_root_and_mutate_only_the_selected_root,
        ),
        (
            "routine_pause_rejects_unknown_names_and_reports_json_for_known_ones",
            routine_pause_rejects_unknown_names_and_reports_json_for_known_ones,
        ),
        (
            "routine_pause_and_resume_warn_when_their_audit_row_cannot_be_written",
            routine_pause_and_resume_warn_when_their_audit_row_cannot_be_written,
        ),
        (
            "plugin_seeded_definitions_whose_plugin_is_off_are_hidden_but_still_shown_by_name",
            plugin_seeded_definitions_whose_plugin_is_off_are_hidden_but_still_shown_by_name,
        ),
    ]);
}
