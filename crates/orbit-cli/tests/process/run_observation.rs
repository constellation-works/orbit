//! Run observation CLI contracts: `--no-reconcile` reads, explicit store-error lookups,
//! live cancellation, readiness capacity/warnings, drain controls, and pull-drain inspection.
#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

mod admission_forecast;
#[cfg(unix)]
mod agent_invoke;
mod auth_exclusions;
mod build_budget;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod cancel_children;
mod capacity_backoff;
mod drain_window;
#[cfg(target_os = "macos")]
mod host_resources;
#[cfg(unix)]
mod job_exit_status;
mod pilot_heading;
mod provider_limits;
mod queued_drains;
mod repair_skips;
mod run_history;
mod run_show_display;
mod task_pilot_branch;
mod wait;
mod waiting_blockers;

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_core::runtime::host_resource::{DiskSample, HostResourceProbe, HostResourceSample};
use orbit_types::task::{TaskComplexity, TaskPriority, TaskStatus, TaskType};
use orbit_types::workflow::PipelineState;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::child_guard::ChildGuard;
use crate::{fixture_crew, git_repo};

macro_rules! contract {
    ($name:ident, $($(#[$meta:meta])* $row:ident),+ $(,)?) => {
        #[test]
        fn $name() {
            if !isolated_run_observation(concat!("run_observation::", stringify!($name))) {
                return;
            }
            run_rows(&[$($(#[$meta])* (stringify!($row), $row as fn(&Fixture))),+]);
        }
    };
}

const STALE_RUNNING: &str = "jrun-20260920-0100";

const STALE_PENDING: &str = "jrun-20260920-0200";

const FAILED: &str = "jrun-20260920-0300";

const AUTO: &str = "workspace_auto_pipeline";

const PULL: &str = "workspace_pull_pipeline";

const WRAPPER: &str = "task_auto_pipeline";

const LEAF_PR: &str = "task_pr_pipeline";

const LEAF_LOCAL: &str = "task_local_pipeline";

const INSERT_RUN_SQL: &str = "\
INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, input_json, \
scheduled_at, started_at, finished_at, created_at, pid) \
VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?6, ?9)";

const INSERT_AUDIT_SQL: &str = "\
INSERT INTO v2_audit_events (workspace_id, event_id, source, schema_version, event_type, ts, \
run_id, agent_identity, parent_event_id, payload_json) \
VALUES (?1, ?2, 'v2_envelope', 1, ?3, ?4, ?5, 'test', ?6, ?7)";

const INSERT_STEP_SQL: &str = "\
INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type, target_id, state, \
started_at, finished_at, duration_ms, error_code, error_message) \
VALUES (?1, ?2, 0, ?3, ?4, 'failed', ?5, ?6, ?7, ?8, ?9)";

type ContractRow = (&'static str, fn(&Fixture));

/// Conditional rows award execution credit only after their assertions run:
/// `Passed` records `qa-scenario-pass`, `Deferred` withholds credit without
/// emitting a second line after a sanctioned sandbox deferral notice was
/// already printed, and `Unavailable` writes a visible `test-note:` naming the
/// missing prerequisite (not collected as a `SKIP:` notice that blocks
/// sandbox deferral handoffs) and earns no credit.
enum RowOutcome {
    Passed,
    /// Only a Linux row defers, on its Bubblewrap notice; elsewhere it is unused.
    #[cfg(target_os = "linux")]
    Deferred,
    Unavailable(String),
}

impl RowOutcome {
    fn report(self, name: &str) {
        match self {
            Self::Passed => orbit_common::test_env::record_scenario_pass(name),
            #[cfg(target_os = "linux")]
            Self::Deferred => {}
            Self::Unavailable(reason) => {
                writeln!(std::io::stderr(), "test-note: {name}: {reason}")
                    .expect("unavailable row");
            }
        }
    }
}

type OutcomeRow = (&'static str, fn(&Fixture) -> RowOutcome);

struct CalmHost;

impl HostResourceProbe for CalmHost {
    fn sample(&self, disk_paths: &[PathBuf]) -> HostResourceSample {
        let disks = disk_paths
            .iter()
            .map(|path| DiskSample {
                path: path.clone(),
                used_percent: Some(10.0),
            })
            .collect();
        HostResourceSample {
            sampled_at: chrono::Utc::now(),
            cpu_percent: Some(10.0),
            cpu_utilization_percent: None,
            memory_percent: Some(10.0),
            io_full_percent: None,
            disks,
        }
    }
}

struct ShownPass {
    rt: Run,
    state: PipelineState,
    pass: Value,
    text: String,
}

struct Fixture {
    _temp: Option<tempfile::TempDir>,
    home: PathBuf,
    work: PathBuf,
}

impl Fixture {
    fn init() -> Self {
        Self::init_with_stale_runs(true)
    }

    fn terminal() -> Self {
        Self::init_with_stale_runs(false)
    }

    fn init_with_stale_runs(include_stale_runs: bool) -> Self {
        let temp = tempfile::tempdir().expect("fixture tempdir");
        let (home, work) = (temp.path().join("home"), temp.path().join("work"));
        fs::create_dir_all(home.join("empty-bin")).expect("empty child PATH");
        git_repo::init(&work);
        let fx = Self {
            _temp: Some(temp),
            home,
            work,
        };
        let init_args = ["workspace", "init", "--name", "fixture"];
        fx.orbit().args(init_args).assert().success();
        fixture_crew::configure_sol(&fx.home.join(".orbit"));
        orbit_core::composition::seed_identity(&fx.home.join(".orbit")).expect("identity");
        drop(fx.registered_runtime());
        fx.seed(include_stale_runs);
        fx
    }

    fn orbit(&self) -> Command {
        let mut cmd = cargo_bin_cmd!("orbit");
        clear_authority(&mut cmd);
        cmd.current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("PATH", self.home.join("empty-bin"));
        cmd
    }

    fn run_orbit(&self, args: &[&str]) -> std::process::Output {
        self.orbit().args(args).output().expect("spawn orbit")
    }

    fn db(&self) -> Connection {
        Connection::open(self.home.join(".orbit/orbit.db")).expect("open fixture store")
    }

    fn set_drain_intent(&self, intent: &str) {
        let now = chrono::Utc::now().to_rfc3339();
        self.db()
            .execute(
                "INSERT INTO drain_intents \
                 (workspace_id, intent, actor, source, reason, updated_at) \
                 VALUES (?1, ?2, 'human:fixture', 'cli', NULL, ?3)",
                params![self.workspace_id(), intent, now],
            )
            .expect("seed drain intent");
    }

    fn workspace_id(&self) -> String {
        let raw = fs::read_to_string(self.work.join(".orbit/config.yaml")).expect("read config");
        let cfg: serde_yaml::Value = serde_yaml::from_str(&raw).expect("parse config");
        cfg["workspace_id"].as_str().expect("ws id").to_string()
    }

    fn seed(&self, include_stale_runs: bool) {
        let (ws, db) = (self.workspace_id(), self.db());
        let orbit_dir = canonical(&self.work).join(".orbit");
        let orbit_s = orbit_dir.to_string_lossy();
        let none: Option<&str> = None;
        if include_stale_runs {
            let res_sql = "\
INSERT INTO task_reservations (reservation_id, workspace_orbit_dir, workspace_id, task_ids_json, \
files_json, actor, created_at, expires_at, owner_run_id) \
VALUES (?1, ?2, ?3, '[]', ?4, 'fixture', ?5, '2099-01-01T00:00:00+00:00', ?6)";
            let stale = [
                (
                    STALE_RUNNING,
                    "running",
                    "01",
                    Some("2026-09-20T01:00:01+00:00"),
                    Some(999_999),
                ),
                (STALE_PENDING, "pending", "02", None, None),
            ];
            for (rid, st, hr, start, pid) in stale {
                let ts = format!("2026-09-20T{hr}:00:00+00:00");
                let rp = params![rid, ws, "fixture_job", st, none, ts, start, none, pid];
                db.execute(INSERT_RUN_SQL, rp).expect("seed stale run");
                let (res, files) = (format!("reservation-{rid}"), format!(r#"["src/{st}.rs"]"#));
                db.execute(res_sql, params![res, orbit_s, ws, files, ts, rid])
                    .expect("seed res");
            }
        }
        let fail_sql = "\
INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, scheduled_at, started_at, \
finished_at, duration_ms, created_at) \
VALUES (?1, ?2, 'fixture_job', 1, 'failed', '2026-09-20T03:00:00+00:00', \
'2026-09-20T03:00:01+00:00', '2026-09-20T03:05:00+00:00', 299000, '2026-09-20T03:00:00+00:00')";
        db.execute(fail_sql, params![FAILED, ws])
            .expect("seed failed run");
        let (t0, t1) = ("2026-09-20T03:00:01+00:00", "2026-09-20T03:05:00+00:00");
        let sp = params![
            ws,
            FAILED,
            "activity",
            "implement",
            t0,
            t1,
            299_000_i64,
            "fixture_error",
            "fixture step failed"
        ];
        db.execute(INSERT_STEP_SQL, sp).expect("seed failed step");
    }

    fn snapshot(&self) -> Vec<String> {
        let db = self.db();
        let queries = [
            "SELECT run_id || '|' || state || '|' || IFNULL(finished_at, '-') || '|' || \
             IFNULL(duration_ms, '-') FROM job_runs ORDER BY run_id",
            "SELECT run_id || '|' || step_index || '|' || state FROM job_run_steps \
             ORDER BY run_id, step_index",
            "SELECT reservation_id || '|' || IFNULL(released_at, 'held') || '|' || \
             IFNULL(release_reason, '-') FROM task_reservations ORDER BY reservation_id",
        ];
        let mut rows = Vec::new();
        for sql in queries {
            let mut stmt = db.prepare(sql).expect("prepare snapshot");
            let iter = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .expect("query");
            rows.extend(
                iter.collect::<Result<Vec<_>, _>>()
                    .expect("collect snapshot"),
            );
        }
        rows
    }

    fn run_state(&self, run_id: &str) -> String {
        let sql = "SELECT state FROM job_runs WHERE run_id = ?1";
        self.db()
            .query_row(sql, [run_id], |row| row.get(0))
            .expect("read run state")
    }

    fn set_run_state(&self, id: &str, state: &str) {
        let sql = "UPDATE job_runs SET state = ?1 WHERE run_id = ?2";
        self.db().execute(sql, params![state, id]).unwrap();
    }

    fn insert_run(&self, id: &str, job: &str, st: &str, input: Option<&Value>, pid: Option<u32>) {
        let now = chrono::Utc::now().to_rfc3339();
        let start = (st != "pending" || pid.is_some()).then_some(now.as_str());
        let done = (st == "success").then_some(now.as_str());
        let in_s = input.map(Value::to_string);
        let row = params![
            id,
            self.workspace_id(),
            job,
            st,
            in_s,
            now,
            start,
            done,
            pid
        ];
        self.db()
            .execute(INSERT_RUN_SQL, row)
            .expect("insert fixture job_run");
    }

    fn insert_running(&self, id: &str, job: &str, input: Option<&Value>) {
        self.insert_run(id, job, "running", input, Some(std::process::id()));
    }

    fn insert_running_batch(&self, prefix: &str, job: &str, count: usize) {
        for idx in 0..count {
            self.insert_running(&format!("{prefix}-{idx}"), job, None);
        }
    }

    fn insert_audit(&self, rid: &str, ev_type: &str, rows: &[(&str, &str, Option<&str>, &str)]) {
        let (ws, db) = (self.workspace_id(), self.db());
        for (eid, ts, parent, payload) in rows {
            let row = params![ws, eid, ev_type, ts, rid, parent, payload];
            db.execute(INSERT_AUDIT_SQL, row).expect("seed audit event");
        }
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.run_orbit(args);
        assert!(
            out.status.success(),
            "{args:?} failed ({})\nstdout: {}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if std::env::var_os("ORBIT_QA_TRACE_CLI").is_some() {
            let ev = json!({
                "test": std::thread::current().name(), "argv": args,
                "exit_code": out.status.code(),
            });
            writeln!(std::io::stderr(), "QA_CLI {ev}").expect("write opt-in CLI evidence");
        }
        serde_json::from_slice(&out.stdout).expect("json output")
    }

    fn text(&self, args: &[&str]) -> String {
        let out = self.run_orbit(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?} failed: {err}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn failure(&self, args: &[&str]) -> Value {
        let out = self.run_orbit(args);
        assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
        let err = String::from_utf8_lossy(&out.stderr);
        serde_json::from_str(&err).unwrap_or_else(|_| panic!("{args:?} non-JSON stderr: {err}"))
    }

    fn cmd_json(&self, line: &str) -> Value {
        self.json(&line.split_whitespace().collect::<Vec<_>>())
    }

    fn cmd_text(&self, line: &str) -> String {
        self.text(&line.split_whitespace().collect::<Vec<_>>())
    }

    fn cmd_fail(&self, line: &str) -> Value {
        self.failure(&line.split_whitespace().collect::<Vec<_>>())
    }

    fn cancel(&self, id: &str) -> Value {
        self.json(&["run", "cancel", id, "--confirm", "--json"])
    }

    fn ctl(&self, line: &str, reason: Option<&str>) -> Value {
        let mut args: Vec<&str> = line.split_whitespace().collect();
        if let Some(reason) = reason {
            args.extend(["--reason", reason]);
        }
        args.push("--json");
        self.json(&args)
    }

    fn runtime(&self) -> Run {
        orbit_core::composition::from_roots(&self.home.join(".orbit"), &self.work.join(".orbit"))
            .unwrap()
    }

    fn registered_runtime(&self) -> Run {
        let roots = orbit_core::runtime::OrbitRuntimeRoots {
            global_root: self.home.join(".orbit"),
            shared_root: self.work.join(".orbit"),
            local_root: self.work.join(".orbit"),
        };
        orbit_cmd::test_support::open_resolved_roots(roots)
            .and_then(orbit_core::composition::Opening::into_run)
            .expect("registered fixture runtime")
    }

    fn show_json(&self, id: &str) -> Value {
        self.json(&["run", "show", id, "--no-reconcile", "--json"])
    }

    fn show_text(&self, id: &str) -> String {
        self.text(&["run", "show", id, "--no-reconcile"])
    }

    fn show_pair(&self, id: &str) -> (Value, String) {
        (self.show_json(id), self.show_text(id))
    }

    fn readiness(&self) -> Value {
        self.json(&["run", "readiness", "--json"])
    }

    fn readiness_pair(&self) -> (Value, String) {
        (self.readiness(), self.text(&["run", "readiness"]))
    }

    fn write_job(&self, file: &str, yaml: &str) {
        let jobs = self.home.join(".orbit/resources/jobs");
        fs::create_dir_all(&jobs).unwrap();
        fs::write(jobs.join(file), yaml).unwrap();
    }

    fn write_sleep_job(&self, name: &str, secs: Option<u64>) {
        let def = secs
            .map(|val| format!("      default_input:\n        seconds: {val}\n"))
            .unwrap_or_default();
        let yaml = format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {name}\nspec:\n  state: enabled\n\
             \x20 kind: workflow\n  steps:\n    - id: nap\n{def}      spec:\n\
             \x20       type: deterministic\n        action: sleep\n        config: {{}}\n"
        );
        self.write_job(&format!("{name}.yaml"), &yaml);
    }

    fn store(&self, rt: &Run, id: &str, state: &PipelineState) {
        orbit_core::app::run::write_run_state(rt.stored(), id, state).unwrap();
    }

    fn load_state(&self, rt: &Run, id: &str) -> PipelineState {
        orbit_core::app::run::read_run_state(rt.stored(), id)
            .unwrap()
            .unwrap()
    }

    fn write_state(&self, rt: &Run, id: &str, job: &str, input: Value) -> PipelineState {
        let state = PipelineState::new(id.into(), job.into(), input);
        self.store(rt, id, &state);
        state
    }

    fn seed_running(&self, id: &str, job: &str, input: Value) -> (Run, PipelineState) {
        let rt = self.runtime();
        self.insert_run(id, job, "running", Some(&input), Some(std::process::id()));
        let state = self.write_state(&rt, id, job, input);
        (rt, state)
    }

    fn seed_pass(&self, id: &str, job: &str, pass: Value) -> (Run, PipelineState) {
        let (rt, mut state) = self.seed_running(id, job, json!({}));
        state.pull_drain.drain_last_pass = Some(serde_json::from_value(pass).unwrap());
        self.store(&rt, id, &state);
        (rt, state)
    }

    fn show_pass(
        &self,
        id: &str,
        job: &str,
        pass: Value,
        want: Value,
        needles: &[&str],
    ) -> ShownPass {
        let (rt, state) = self.seed_pass(id, job, pass);
        let (shown, text) = self.show_pair(id);
        let lp = shown["pipeline_state"]["drain_last_pass"].clone();
        assert_fields(&lp, want);
        contains_all(&text, needles);
        ShownPass {
            rt,
            state,
            pass: lp,
            text,
        }
    }

    fn doctor_row(&self, check: &str) -> Value {
        let out = self.run_orbit(&["doctor", "--json"]);
        let rows: Value = serde_json::from_slice(&out.stdout).unwrap();
        let found = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["check"] == check);
        found
            .unwrap_or_else(|| panic!("no doctor row {check}: {rows}"))
            .clone()
    }

    fn config_set(&self, key: &str, value: &str) {
        let args = ["config", "set", "--seed-from-global", key, value];
        self.orbit().args(args).assert().success();
    }

    fn add_backlog(&self, rt: &Run, title: &str) -> String {
        self.add_task(rt, title, TaskStatus::Backlog, TaskPriority::Medium, &[])
    }

    fn add_task(
        &self,
        rt: &Run,
        title: &str,
        status: TaskStatus,
        priority: TaskPriority,
        files: &[&str],
    ) -> String {
        let mut params = task::TaskAddParams {
            title: title.into(),
            description: format!("Fixture task: {title}"),
            task_type: (status != TaskStatus::Proposed).then_some(TaskType::Feature),
            complexity: if files.is_empty() {
                TaskComplexity::Low
            } else {
                TaskComplexity::Medium
            },
            priority,
            status: Some(status),
            ..Default::default()
        };
        if !files.is_empty() {
            params.acceptance_criteria = vec!["Fixture task is observable.".into()];
            params.plan = "Fixture plan.".into();
            params.context_files = files.iter().map(|file| format!("file:{file}")).collect();
        }
        task::add_task(rt, params).unwrap().id
    }
}

fn clear_authority(cmd: &mut Command) {
    test_env::clear_inherited_authority(|name| {
        cmd.env_remove(name);
    });
}

fn clear_std_authority(cmd: &mut std::process::Command) {
    test_env::clear_inherited_authority(|name| {
        cmd.env_remove(name);
    });
}

fn isolated_run_observation(test: &str) -> bool {
    const MARKER: &str = "ORBIT_TEST_SECURITY_SWEEP_CHILD";
    if std::env::var(MARKER).as_deref() == Ok(test) {
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    clear_std_authority(&mut cmd);
    cmd.args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(MARKER, test)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path());
    let logs = tempfile::tempdir().unwrap();
    let out = test_env::run_child_test(&mut cmd, test, logs.path());
    test_env::assert_child_test_passed(test, out.status, out.stdout, out.stderr);
    false
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn waiting(
    task_id: &str,
    reason: &str,
    blocked_by: &[&str],
    detail: Option<&str>,
) -> orbit_types::workflow::DrainWaitingTask {
    let val = json!({
        "task_id": task_id, "reason": reason, "blocked_by": blocked_by, "detail": detail,
    });
    serde_json::from_value(val).unwrap()
}

fn dispatch(
    state: &mut PipelineState,
    child: &str,
    job: &str,
    step: &str,
    now: chrono::DateTime<chrono::Utc>,
) {
    let entry = orbit_types::workflow::ChildDispatch::submitted(
        child.into(),
        job.into(),
        step.into(),
        false,
        false,
        now,
    );
    state.record_child_dispatch(entry);
}

fn run_det(rt: &Run, name: &str, input: Value) -> Value {
    let host = orbit_core::test_support::EngineHost::new(rt);
    orbit_core::test_support::fixture_engine::Dispatch::run_deterministic(
        &host,
        name,
        &json!({}),
        &input,
        orbit_tools::ToolContext::default(),
    )
    .unwrap()
}

fn submit_run(rt: &Run, job: &str, input: Value) -> orbit_core::app::run::PipelineInvokeResult {
    orbit_core::app::run::submit_pipeline_run(rt, job, input, None, Some("fixture")).unwrap()
}

fn cap(report: &Value) -> &Value {
    &report["capacity"]
}

fn contains(text: &str, needle: &str) {
    assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
}

fn contains_all(text: &str, needles: &[&str]) {
    for needle in needles {
        contains(text, needle);
    }
}

fn excludes(text: &str, needle: &str, why: &str) {
    assert!(
        !text.contains(needle),
        "{why}: unexpected {needle:?} in:\n{text}"
    );
}

fn assert_fields(value: &Value, expected: Value) {
    for (key, want) in expected.as_object().unwrap() {
        let got = value
            .get(key)
            .unwrap_or_else(|| panic!("missing field {key} in {value}"));
        assert_eq!(got, want, "field {key}");
    }
}

fn assert_cap(report: &Value, expected: Value) {
    assert_fields(cap(report), expected);
}

fn assert_err(err: &Value, needle: &str, ctx: &str) {
    let ok = err["error"]
        .as_str()
        .is_some_and(|msg| msg.contains(needle));
    assert!(ok, "{ctx}: expected {needle:?} in {err}");
}

fn run_rows(rows: &[ContractRow]) {
    for (name, check) in rows {
        tracing::info!(case = name, "CLI contract row");
        check(&Fixture::init());
        orbit_common::test_env::record_scenario_pass(name);
    }
}

/// Like [`run_rows`], for rows that need a host prerequisite: a row reports
/// `Unavailable` instead of returning silently, so it earns no pass marker.
fn run_outcome_rows(rows: &[OutcomeRow]) {
    for (name, check) in rows {
        tracing::info!(case = name, "CLI contract row");
        check(&Fixture::init()).report(name);
    }
}

/// Make every login profile fail and record a probe in `login-probes`, so each
/// login-shell resolution probes twice (interactive, then login-only).
fn fail_login_profiles(home: &Path) {
    let profile = "printf 'probe\n' >> \"$HOME/login-probes\"\nexit 42\n";
    for name in [".bash_profile", ".profile", ".zprofile"] {
        fs::write(home.join(name), profile).unwrap();
    }
    fs::create_dir_all(home.join(".config/fish")).unwrap();
    fs::write(home.join(".config/fish/config.fish"), profile).unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn ps_lstart_utc(test: &str, pid: u32) -> Option<String> {
    let out = match test_env::ps_lstart_utc(pid) {
        test_env::PsRun::Ran(out) => out,
        test_env::PsRun::Denied(reason) => {
            test_env::report_ps_denied(test, &reason);
            return None;
        }
    };
    assert!(out.status.success(), "ps fixture: {out:?}");
    let raw = String::from_utf8(out.stdout).unwrap().trim().to_string();
    assert!(!raw.is_empty(), "ps must describe the live fixture process");
    Some(raw)
}

fn successful_security_sweep_shows_filing_floor_source_and_excluded_alerts(fx: &Fixture) {
    let (rt, job) = (fx.runtime(), "dependabot_alert_sweep_pipeline");
    for src in [Some("workspace"), None] {
        let id = format!("jrun-cli-security-{}", src.unwrap_or("historical"));
        fx.insert_run(&id, job, "success", None, None);
        let mut state = fx.write_state(&rt, &id, job, json!({}));
        let mut out = json!({
            "filed_count": 1, "min_severity": "high",
            "excluded_below_min_severity": [
                {"family": "dependabot", "number": 71, "severity": "moderate"},
                {"family": "code_scanning", "alert_number": 81, "security_severity": "moderate"}
            ]
        });
        if let Some(src) = src {
            out["min_severity_source"] = json!(src);
        }
        state.record_pipeline_output("file", out);
        fx.store(&rt, &id, &state);
        let floor = format!("min_severity=high ({})", src.unwrap_or("unavailable"));
        let excl = "2 (dependabot #71, code_scanning #81)";
        contains_all(&fx.show_text(&id), &["filed=1", &floor, excl]);
    }
}

fn shipped_security_job_uses_the_fixed_floor_unless_run_input_overrides_it(fx: &Fixture) {
    for (cfg, input, floor, src) in [
        ("", None, "moderate", "built-in"),
        ("", Some("min_severity=critical"), "critical", "input"),
    ] {
        fs::write(fx.work.join(".orbit/config.toml"), cfg).unwrap();
        let mut cmd = fx.orbit();
        cmd.args(["run", "job", "dependabot_alert_sweep_pipeline", "--json"]);
        if src == "built-in" {
            cmd.arg("--wait");
        }
        if let Some(input) = input {
            cmd.args(["--input", input]);
        }
        let res = cmd
            .timeout(std::time::Duration::from_secs(30))
            .output()
            .unwrap();
        let (out_s, err_s) = (
            String::from_utf8_lossy(&res.stdout),
            String::from_utf8_lossy(&res.stderr),
        );
        assert!(
            res.status.success(),
            "case {src}: stdout={out_s} stderr={err_s}"
        );
        let submitted: Value = serde_json::from_slice(&res.stdout).unwrap();
        let rid = submitted["run_id"].as_str().expect("submitted sweep");
        if src != "built-in" {
            let rt = fx.registered_runtime();
            let ids = [rid.to_string()];
            let waited = orbit_core::app::run::wait_pipeline_runs(&rt, &ids, 30, 1, None)
                .expect("wait for CLI-submitted security sweep");
            let ok = orbit_core::app::run::PipelineWaitStatus::Success;
            assert_eq!((waited.results.len(), &waited.results[0].status), (1, &ok));
        }
        let shown = fx.json(&["run", "show", rid, "--json"]);
        let want = json!({"min_severity": floor, "min_severity_source": src});
        assert_fields(&shown["pipeline_state"]["pipeline"]["file"], want);
        assert_eq!(
            fs::read_to_string(fx.work.join(".orbit/config.toml")).unwrap(),
            cfg
        );
    }
}

fn readiness_bootstrap_preserves_stale_runs_and_held_reservations(fx: &Fixture) {
    let before = fx.snapshot();
    let report = fx.cmd_json("run readiness --concurrency 3 --limit 1 --json");
    assert_eq!(cap(&report)["max_active_leaf_runs"], 3);
    assert!(report["tasks"].as_array().unwrap().len() <= 1);
    assert_eq!(
        fx.snapshot(),
        before,
        "readiness must not reconcile at open"
    );
    fx.orbit()
        .args(["run", "readiness", "--limit", "0", "--json"])
        .assert()
        .failure();
    assert_eq!(
        fx.snapshot(),
        before,
        "invalid readiness must preserve state"
    );
}

fn readiness_repeated_task_ids_are_counted_once_before_limit(fx: &Fixture) {
    let tid = fx.add_backlog(&fx.runtime(), "selected");
    let body = fx.cmd_json(&format!("run readiness {tid} {tid} --limit 1 --json"));
    let tasks = body["tasks"].as_array().expect("readiness task rows");
    assert_eq!(tasks.len(), 1, "one task row for repeated ID: {body}");
    assert_eq!(tasks[0]["task_id"], tid);
    let err = fx.failure(&["run", "readiness", "", "--json"]);
    assert_eq!(
        err["code"], "invalid_input",
        "blank task IDs remain invalid"
    );
}

#[test]
fn readiness_snapshot_reports_replica_and_validation_warning() {
    const TEST: &str = "run_observation::readiness_snapshot_reports_replica_and_validation_warning";
    if !isolated_run_observation(TEST) {
        return;
    }
    let fx = Fixture::terminal();
    let want = json!({"replica": false, "validation_env_warning": null});
    assert_fields(&fx.readiness(), want);
    fail_login_profiles(&fx.home);
    fx.config_set(
        "workflow.required_validation_commands",
        "[\"make ci-fast\"]",
    );
    let (warned, text) = fx.readiness_pair();
    let warning = warned["validation_env_warning"]
        .as_str()
        .expect("validation warning");
    assert!(text.contains(warning));
}

#[test]
#[cfg(unix)]
fn readiness_reuses_validation_warning_across_processes() {
    const TEST: &str = "run_observation::readiness_reuses_validation_warning_across_processes";
    if !isolated_run_observation(TEST) {
        return;
    }
    let fx = Fixture::terminal();
    let warn_of = || fx.readiness()["validation_env_warning"].clone();
    let stable = |val: &Value| {
        let text = val.as_str().expect("login-shell warning");
        let (head, _) = text.split_once(" (").expect("warning names probe error");
        let (_, tail) = text
            .rsplit_once("); it runs with")
            .expect("warning names PATH");
        format!("{head} (…); it runs with{tail}")
    };
    let marker = fx.home.join("login-probes");
    let probes = || fs::read_to_string(&marker).unwrap().lines().count();
    let check_reprobe = |want: &Value, count: usize| {
        assert_eq!(stable(&warn_of()), stable(want));
        assert_eq!(probes(), count);
    };
    fail_login_profiles(&fx.home);
    let cfg = fx.work.join(".orbit/config.toml");
    let configure = |path: &str| {
        let body = format!(
            "[workflow]\nrequired_validation_commands = [\"make check\"]\n\
             [workflow.validation_env]\npath = {path}\n"
        );
        fs::write(&cfg, body).unwrap();
    };
    let first_path = r#"["/usr/bin", "/bin"]"#;
    configure(first_path);
    let first = warn_of();
    contains(
        first.as_str().unwrap(),
        "could not resolve the login-shell environment",
    );
    assert_eq!(probes(), 2);
    assert_eq!(warn_of(), first);
    assert_eq!(
        probes(),
        2,
        "fresh readiness must not rerun login shell within TTL"
    );
    configure(r#"["/usr/bin"]"#);
    let kept = fx.readiness();
    assert!(kept["validation_env_warning"].is_string(), "{kept}");
    assert_eq!(probes(), 4, "a changed policy probes again");
    let cache = fx.work.join(".orbit/state/validation-env-warning.json");
    let ttl = orbit_exec::LOGIN_SHELL_CACHE_TTL + std::time::Duration::from_secs(1);
    let times = fs::FileTimes::new().set_modified(std::time::SystemTime::now() - ttl);
    fs::File::options()
        .write(true)
        .open(&cache)
        .unwrap()
        .set_times(times)
        .unwrap();
    check_reprobe(&kept["validation_env_warning"], 6);
    configure(first_path);
    fs::write(&cache, "incomplete JSON").unwrap();
    check_reprobe(&first, 8);
    fs::rename(&cache, fx.home.join("saved-warning.json")).unwrap();
    fs::create_dir(&cache).unwrap();
    for expected in [10, 12] {
        check_reprobe(&first, expected);
    }
}

fn readiness_reports_total_and_notifies_only_when_backlog_is_truncated(fx: &Fixture) {
    let rt = fx.runtime();
    for idx in 0..3 {
        fx.add_backlog(&rt, &format!("readiness candidate {idx}"));
    }
    let lim_txt = fx.cmd_text("run readiness --limit 2");
    let notice = "showing 2 of 3 backlog tasks; use --limit N or name task ids";
    assert_eq!(
        lim_txt.lines().last(),
        Some(notice),
        "final text line: {lim_txt}"
    );
    let lim = fx.cmd_json("run readiness --limit 2 --json");
    assert_eq!(
        (&lim["total"], lim["tasks"].as_array().unwrap().len()),
        (&json!(3), 2)
    );
    excludes(
        &fx.cmd_text("run readiness --limit 3"),
        "showing ",
        "complete view",
    );
    let full = fx.cmd_json("run readiness --limit 3 --json");
    assert_eq!(
        (&full["total"], full["tasks"].as_array().unwrap().len()),
        (&json!(3), 3)
    );
}

fn job_replay_refuses_persisted_binding_input_with_single_spaced_guidance(fx: &Fixture) {
    fx.write_sleep_job("fixture_job", None);
    let input =
        json!({"seconds": 0, "marker": "persisted-replay-input", "binding": "fixture-binding"});
    let upd = "UPDATE job_runs SET input_json = ?1 WHERE run_id = ?2";
    fx.db()
        .execute(upd, params![input.to_string(), FAILED])
        .unwrap();
    let count_runs = || {
        fx.db()
            .query_row("SELECT COUNT(*) FROM job_runs", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    let runs_before = count_runs();
    let out = fx
        .orbit()
        .args(["job", "replay", FAILED, "--json"])
        .output()
        .expect("spawn orbit");
    assert!(
        !out.status.success(),
        "binding replay must exit nonzero: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let err: Value = serde_json::from_slice(&out.stderr).unwrap_or_else(|_| {
        panic!(
            "binding replay must render JSON stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    assert_eq!(
        err["code"], "run_binding_dispatch_unauthorized",
        "refusal keeps its code: {err}"
    );
    let message = err["error"].as_str().expect("refusal message");
    assert!(
        message.contains("runs in the foreground"),
        "refusal names the foreground path: {message}"
    );
    assert!(
        message.contains("run binding; submit it with"),
        "refusal joins the guidance with one space: {message}"
    );
    assert!(
        !message.contains(";  "),
        "refusal carries no embedded run of spaces: {message}"
    );
    assert_eq!(count_runs(), runs_before, "a refused replay creates no run");
    let saved: String = fx
        .db()
        .query_row(
            "SELECT input_json FROM job_runs WHERE run_id = ?1",
            [FAILED],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&saved).unwrap(), input);
}

fn job_replay_cli_reexecutes_deterministic_fixture_with_persisted_lineage(fx: &Fixture) {
    fx.write_sleep_job("fixture_job", None);
    let input = json!({"seconds": 0, "marker": "persisted-replay-input"});
    let upd = "UPDATE job_runs SET input_json = ?1 WHERE run_id = ?2";
    fx.db()
        .execute(upd, params![input.to_string(), FAILED])
        .unwrap();
    let source = fx.show_json(FAILED);
    let replay = fx.cmd_json(&format!("job replay {FAILED} --json"));
    assert_fields(&replay, json!({"success": true, "source_run_id": FAILED}));
    let id = replay["run_id"].as_str().unwrap();
    assert_ne!(id, FAILED);
    let want = json!({"state": "success", "retry_source_run_id": FAILED});
    assert_fields(&fx.show_json(id)["run"], want);
    let sql = "SELECT input_json FROM job_runs WHERE run_id = ?1";
    let saved: String = fx.db().query_row(sql, [id], |row| row.get(0)).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&saved).unwrap(), input);
    assert_eq!(fx.show_json(FAILED), source);
    fx.orbit()
        .args(["job", "replay", "jrun-missing-fixture", "--json"])
        .assert()
        .failure();
    assert_eq!(fx.show_json(FAILED), source);
}

fn no_reconcile_run_reads_leave_stale_runs_and_reservations_unchanged(fx: &Fixture) {
    let before = fx.snapshot();
    assert!(
        before.iter().any(|row| row.ends_with("|held|-")),
        "missing held: {before:?}"
    );
    let hist = fx.cmd_json("run history --limit 50 --no-reconcile --json");
    let states: Vec<_> = hist["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .map(|run| {
            (
                run["run_id"].as_str().unwrap(),
                run["state"].as_str().unwrap(),
            )
        })
        .collect();
    for pair in [
        (STALE_RUNNING, "running"),
        (STALE_PENDING, "pending"),
        (FAILED, "failed"),
    ] {
        assert!(
            states.contains(&pair),
            "history must list {pair:?}: {states:?}"
        );
    }
    let shown = fx.show_json(FAILED);
    assert_eq!(shown["run"]["state"], "failed");
    let steps = shown["steps"].as_array().expect("steps");
    let has_err = |st: &Value| st["state"] == "failed" && st["error_code"] == "fixture_error";
    assert!(
        steps.iter().any(has_err),
        "show must return step failure: {shown}"
    );
    for rid in [STALE_RUNNING, STALE_PENDING] {
        let st = fx.show_json(rid)["run"]["state"]
            .as_str()
            .map(str::to_owned);
        assert!(
            matches!(st.as_deref(), Some("running" | "pending")),
            "keep {rid}: {st:?}"
        );
    }
    for cmd in [
        format!("run logs {FAILED}"),
        format!("run logs {FAILED} --step implement"),
        format!("run logs {STALE_RUNNING}"),
        format!("run events {FAILED}"),
        format!("run events {STALE_PENDING}"),
        "run show".into(),
        "run logs".into(),
        "run events".into(),
    ] {
        fx.cmd_json(&format!("{cmd} --no-reconcile --json"));
        assert_eq!(fx.snapshot(), before, "{cmd} mutated run state");
    }
    assert_eq!(fx.snapshot(), before);
}

fn default_run_reads_still_reconcile_stale_runs(fx: &Fixture) {
    fx.orbit()
        .args(["run", "events", FAILED, "--json"])
        .assert()
        .success();
    let got = (
        fx.run_state(STALE_RUNNING),
        fx.run_state(STALE_PENDING),
        fx.run_state(FAILED),
    );
    assert_eq!(
        got,
        ("interrupted".into(), "interrupted".into(), "failed".into())
    );
    let after = fx.snapshot();
    let released = after
        .iter()
        .filter(|row| row.starts_with("reservation-"))
        .all(|row| row.ends_with("|stale_run_reconciled"));
    assert!(
        released,
        "reconciliation must release stale reservations: {after:?}"
    );
    let fx = Fixture::init();
    let hist = fx.cmd_json("run history --json");
    let runs = hist["runs"].as_array().expect("runs");
    let all_int = runs
        .iter()
        .filter(|run| run["run_id"] != FAILED)
        .all(|run| run["state"] == "interrupted");
    assert!(all_int, "history must reconcile by default: {hist}");
}

fn explicit_run_lookup_preserves_store_errors(fx: &Fixture) {
    const MISSING: &str = "jrun-20260920-9999";
    fx.set_run_state(FAILED, "corrupt_state");
    for (rid, code, needle, why) in [
        (
            FAILED,
            "store_error",
            "corrupt_state",
            "must keep store diagnostic",
        ),
        (
            MISSING,
            "job_run_not_found",
            MISSING,
            "must name missing run",
        ),
    ] {
        for (verb, tail) in [
            ("show", "--no-reconcile"),
            ("show", ""),
            ("logs", "--no-reconcile"),
            ("events", "--no-reconcile"),
            ("trace", ""),
        ] {
            let cmd = format!("run {verb} {rid} {tail} --json");
            let err = fx.cmd_fail(&cmd);
            assert_eq!(err["code"], code, "{cmd} -> {err}");
            assert_err(&err, needle, &format!("{cmd} {why}"));
        }
    }
}

/// `orbit run events` reads the enriched trail: step selectors resolve by id or
/// index, `--type` is exact, children inherit `step_id`, malformed/id-less rows drop.
fn run_events_select_resolved_steps_and_add_inherited_step_ids(fx: &Fixture) {
    fn event_ids(doc: &Value) -> Vec<&str> {
        let evs = doc["events"].as_array().expect("events");
        evs.iter()
            .map(|ev| ev["event_id"].as_str().unwrap_or("-"))
            .collect()
    }

    let seed = |min: &str, items: &[&str]| {
        let timed: Vec<_> = items
            .iter()
            .enumerate()
            .map(|(sec, raw)| {
                let (eid, body) = raw.split_once('|').unwrap();
                (eid, format!("2026-09-20T03:{min}:{sec:02}+00:00"), body)
            })
            .collect();
        let rows: Vec<_> = timed
            .iter()
            .map(|row| (row.0, row.1.as_str(), None, row.2))
            .collect();
        fx.insert_audit(FAILED, "fixture", &rows);
    };
    seed(
        "01",
        &[
            r#"e0|{"event_id":"e0","body_kind":"step_started","event_type":"step.started","step_id":"implement"}"#,
            r#"e1|{"event_id":"e1","parent_event_id":"e0","body_kind":"cli_invocation_finished","event_type":"cli.invocation.finished"}"#,
            "bad|not json",
            r#"anon|{"body_kind":"activity_progress","event_type":"activity.progress"}"#,
            r#"e2|{"event_id":"e2","body_kind":"step_started","event_type":"step.started","step_id":"review"}"#,
            r#"e3|{"event_id":"e3","parent_event_id":"e2","body_kind":"cli_invocation_finished","event_type":"cli.invocation.finished"}"#,
        ],
    );
    let all = fx.cmd_json(&format!("run events {FAILED} --no-reconcile --json"));
    assert_fields(&all, json!({"run_id": FAILED, "job_id": "fixture_job"}));
    assert_eq!(
        event_ids(&all),
        ["e0", "e1", "e2", "e3"],
        "drop bad rows: {all}"
    );
    assert_eq!(
        all["events"][1]["step_id"], "implement",
        "child inherits step: {all}"
    );
    for (flags, want_id, want_step) in [
        ("-s 1 --type cli.invocation.finished", "e3", Some("review")),
        ("--step implement --type step.started", "e0", None),
    ] {
        let doc = fx.cmd_json(&format!(
            "run events {FAILED} {flags} --no-reconcile --json"
        ));
        assert_eq!(event_ids(&doc), [want_id], "{flags}: {doc}");
        if let Some(step) = want_step {
            assert_eq!(doc["events"][0]["step_id"], step, "{flags}: {doc}");
        }
    }
    let err = fx.cmd_fail(&format!(
        "run events {FAILED} -s missing --no-reconcile --json"
    ));
    assert_err(
        &err,
        "does not match any step",
        "unknown step selector refused",
    );
    seed(
        "02",
        &[
            r#"s0|{"event_id":"s0","event_type":"cli.invocation.finished","provider":"codex","exit_code":0,"duration_ms":"slow","timed_out":false}"#,
            r#"s1|{"event_id":"s1","event_type":"step.finished","step_id":7,"outcome":"failed"}"#,
            r#"s2|{"event_id":"s2","event_type":"fs.call.denied","op":"read","path":"/x","allowed":false}"#,
            r#"s3|{"event_id":"s3","event_type":"run.cancelled","reason":"stop"}"#,
            r#"s4|{"event_id":"s4","event_type":"worker.state","step_id":"fan","worker_index":2,"state":"done"}"#,
            r#"s5|{"event_id":"s5","event_type":"future.event","body_kind":"future_body"}"#,
            r#"s6|{"event_id":"s6","event_type":"future.event","body_kind":9}"#,
        ],
    );
    let plain = fx.cmd_text(&format!("run events {FAILED} --no-reconcile"));
    let trace = fx.cmd_text(&format!("run trace {FAILED}"));
    for (ev_type, sum) in [
        (
            "cli.invocation.finished",
            "provider=codex exit=0 timed_out=false",
        ),
        ("step.finished", "outcome=failed"),
        ("fs.call.denied", "op=read path=/x allowed=false"),
        ("run.cancelled", "reason=stop"),
        ("worker.state", "step=fan worker=2 state=done"),
        ("future.event", "future_body"),
    ] {
        let p_ok = plain
            .lines()
            .any(|ln| ln.contains(ev_type) && ln.trim_end().ends_with(sum));
        assert!(p_ok, "plain events show `{sum}` for {ev_type}:\n{plain}");
        let end = format!("{ev_type} {sum}");
        let t_ok = trace.lines().any(|ln| ln.trim_end().ends_with(&end));
        assert!(t_ok, "trace shows `{sum}` for {ev_type}:\n{trace}");
    }
    let dash = plain
        .lines()
        .any(|ln| ln.contains("future.event") && ln.trim_end().ends_with("future.event\t-"));
    assert!(
        dash,
        "unknown event without string body_kind shows dash:\n{plain}"
    );
    let raw = fx.cmd_json(&format!("run events {FAILED} --no-reconcile --json"));
    assert_eq!(
        raw["events"][4]["duration_ms"], "slow",
        "JSON keeps raw payload: {raw}"
    );
}

fn job_run_alias_produces_a_completed_trace_and_terminal_cancel_is_stable(fx: &Fixture) {
    fn has_step(node: &Value, step: &str) -> bool {
        let kids = node["children"].as_array().unwrap();
        node["event"]["step_id"] == step || kids.iter().any(|child| has_step(child, step))
    }

    fx.write_sleep_job("alias_fixture", Some(0));
    let done = fx.cmd_json("run job alias_fixture --wait --json");
    assert_fields(&done, json!({"state": "success", "wait_timeout": false}));
    let rid = done["run_id"].as_str().unwrap();
    assert_eq!(fx.show_json(rid)["run"]["state"], "success");
    let trace = fx.cmd_json(&format!("run trace {rid} --json"));
    assert_fields(&trace, json!({"run_id": rid, "job_id": "alias_fixture"}));
    let roots = trace["roots"].as_array().unwrap();
    assert!(
        !roots.is_empty(),
        "completed run has an audit tree: {trace}"
    );
    let valid = |node: &Value| node["event"].is_object() && node["children"].is_array();
    assert!(roots.iter().all(valid));
    assert!(
        roots.iter().any(|node| has_step(node, "nap")),
        "trace retains step: {trace}"
    );
    let res = fx.cancel(rid);
    let want = json!({
        "outcome": "already_terminal", "previous_state": "success", "final_state": "success",
        "signal_attempted": false, "provider_processes_stopped": 0,
    });
    assert_fields(&res, want);
    assert_eq!(fx.run_state(rid), "success");
}

fn cancel_task_leaf_requeues_by_default_and_block_is_explicit(fx: &Fixture) {
    fx.orbit()
        .args([
            "init",
            "--non-interactive",
            "--skip-host-prerequisites",
            "--machine-name",
            "cancel-leaf-host",
            "--task-prefix",
            "CAN",
        ])
        .assert()
        .success();
    let cand = fx.work.join("src/candidate.rs");
    fs::create_dir_all(cand.parent().unwrap()).unwrap();
    fs::write(&cand, "candidate content\n").unwrap();
    let plan = "Resume the candidate after cancellation";
    let desc = "Keep the candidate when cancelling the leaf";
    for (rid, block, want_st) in [
        ("jrun-20261005-0434-1", false, "backlog"),
        ("jrun-20261005-0434-2", true, "blocked"),
    ] {
        fx.insert_run(rid, LEAF_PR, "pending", None, None);
        let add = [
            "task",
            "add",
            "--title",
            "Cancel candidate",
            "--description",
            desc,
            "--plan",
            plan,
            "--complexity",
            "low",
            "--context",
            "file:src/candidate.rs",
            "--json",
        ];
        let tid = fx.json(&add)["id"].as_str().expect("task id").to_string();
        let upd = format!("task update {tid} --status in-progress --job-run-id {rid} --json");
        fx.cmd_json(&upd);
        let flag = if block { " --block" } else { "" };
        let line = format!("run cancel {rid} --confirm{flag}");
        let res = fx.ctl(&line, Some("preserve this candidate for later"));
        assert_eq!(res["outcome"], "cancelled");
        let shown = fx.cmd_json(&format!("task show {tid} --json"));
        assert_fields(&shown, json!({"status": want_st, "plan": plan}));
        assert_eq!(shown["context_files"][0], "file:src/candidate.rs");
        assert_eq!(fs::read_to_string(&cand).unwrap(), "candidate content\n");
        let rt = fx.runtime();
        let pol = fx
            .load_state(&rt, rid)
            .task_cancellation_policy
            .expect("cancel policy");
        assert_eq!(pol.block, block);
        let hist = task::get_task_history(rt.stored(), &tid).expect("task history");
        let entry = hist.last().expect("cancellation status event");
        let to_st = entry.to_status.map(|st| st.to_string());
        let want_ev = if block {
            "workflow_run_failed"
        } else {
            "workflow_run_cancelled"
        };
        assert_eq!(
            (entry.from_status, to_st.as_deref(), entry.event.as_str()),
            (Some(TaskStatus::InProgress), Some(want_st), want_ev)
        );
    }
}

/// A run is host-local execution, so a follower cancels its own, though the
/// same checkout refuses the owner's task writes.
fn cancel_stops_a_run_on_a_replica_checkout(fx: &Fixture) {
    use orbit_registry::workspace_registry::{
        load_registry_from, registry_path_for, save_registry_to,
    };
    let global = fx.home.join(".orbit");
    orbit_registry::ensure_machine_identity(&orbit_common::Env::capture(), &global, || {
        Ok(orbit_registry::NewMachineIdentity {
            name: "follower".into(),
            task_prefix: "FW".into(),
        })
    })
    .unwrap();
    let path = registry_path_for(&global);
    let mut registry = load_registry_from(&path).unwrap();
    let owner = Some("hm_fixture_remote".to_string());
    registry.workspaces[0].owner_machine_id = owner.clone();
    registry.checkouts[0].role = Some(orbit_types::workspace::WorkspaceCheckoutRole::Replica);
    registry.checkouts[0].owner_machine_id = owner;
    save_registry_to(&registry, &path).unwrap();

    let refused = fx.failure(&[
        "task",
        "add",
        "--title",
        "Owner write",
        "--complexity",
        "low",
        "--json",
    ]);
    contains(&refused.to_string(), "hm_fixture_remote");

    let rid = "jrun-20261005-0434-3";
    fx.insert_run(rid, LEAF_PR, "pending", None, None);
    let unconfirmed = fx.run_orbit(&["run", "cancel", rid, "--json"]);
    assert!(!unconfirmed.status.success(), "{unconfirmed:?}");
    assert_eq!(fx.run_state(rid), "pending");
    let res = fx.cancel(rid);
    assert_fields(
        &res,
        json!({"outcome": "cancelled", "previous_state": "pending"}),
    );
    assert!(
        res.get("actor").is_none(),
        "the CLI omits attribution: {res}"
    );
    assert_eq!(fx.run_state(rid), "cancelled");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_start_identity_without_ps_matches_pre_change_owner_tokens() {
    use orbit_common::process::identity::{
        ProbeOutcome, STABLE_TOKEN_PREFIX, STABLE_TOKEN_PREFIX_V1, current_pid_namespace,
        probe_process_start_identity, probe_process_start_identity_for_token, stable_tokens_match,
    };
    const TEST: &str =
        "run_observation::linux_start_identity_without_ps_matches_pre_change_owner_tokens";
    const PID: &str = "ORBIT_TEST_LSTART_PID";
    const RAW: &str = "ORBIT_TEST_LSTART_RAW";
    const TOKEN: &str = "ORBIT_TEST_LSTART_TOKEN";
    if let Ok(pid) = std::env::var(PID) {
        assert_eq!(std::env::var("PATH").unwrap(), "");
        let (pid, raw) = (pid.parse().unwrap(), std::env::var(RAW).unwrap());
        let token = std::env::var(TOKEN).unwrap();
        let got = probe_process_start_identity(pid);
        assert_eq!(
            got,
            ProbeOutcome::Token(token.clone()),
            "PATH-free identity mismatch"
        );
        let ns = current_pid_namespace().expect("Linux PID namespace");
        for persisted in [
            format!("{STABLE_TOKEN_PREFIX_V1}{raw}"),
            format!("{STABLE_TOKEN_PREFIX}pidns={ns}:{raw}"),
        ] {
            assert!(matches!(
                probe_process_start_identity_for_token(pid, &persisted),
                ProbeOutcome::Token(current) if stable_tokens_match(&persisted, &current)
            ));
        }
        assert_eq!(
            probe_process_start_identity(u32::MAX),
            ProbeOutcome::NoProcess
        );
        return;
    }
    let pid = std::process::id();
    let Some(raw) = ps_lstart_utc(TEST, pid) else {
        return;
    };
    let ProbeOutcome::Token(token) = probe_process_start_identity(pid) else {
        panic!("live process identity unavailable");
    };
    let mut child = Command::new(std::env::current_exe().unwrap());
    clear_authority(&mut child);
    let out = child
        .args(["--exact", TEST, "--nocapture"])
        .env("PATH", "")
        .env("TZ", "Pacific/Honolulu")
        .env("LC_ALL", "C.UTF-8")
        .env(PID, pid.to_string())
        .env(RAW, raw)
        .env(TOKEN, token)
        .timeout(std::time::Duration::from_secs(10))
        .output()
        .unwrap();
    assert!(out.status.success(), "PATH-free probe: {out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("1 passed; 0 failed"),
        "child identity assertions: {out:?}"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn cancelling_owners_with_pre_change_ps_tokens_still_signals_them() {
    const TEST: &str =
        "run_observation::cancelling_owners_with_pre_change_ps_tokens_still_signals_them";
    if !isolated_run_observation(TEST) {
        return;
    }
    use orbit_common::process::identity::{
        STABLE_TOKEN_PREFIX, STABLE_TOKEN_PREFIX_V1, current_pid_namespace, process_is_alive,
    };
    let fx = Fixture::init();
    let sql = "\
INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, scheduled_at, started_at, \
created_at, pid, pid_start_time) VALUES (?1, ?2, 'fixture_job', 1, 'running', ?3, ?3, ?3, ?4, ?5)";
    for fmt in ["v2", "v1"] {
        let owner = test_env::spawn_unrelated_process();
        let Some(raw) = ps_lstart_utc(TEST, owner.pid()) else {
            return;
        };
        let ns = current_pid_namespace().unwrap_or("-");
        let token = if fmt == "v2" {
            format!("{STABLE_TOKEN_PREFIX}pidns={ns}:{raw}")
        } else {
            format!("{STABLE_TOKEN_PREFIX_V1}{raw}")
        };
        let (rid, now) = (
            format!("jrun-pre-change-{fmt}"),
            chrono::Utc::now().to_rfc3339(),
        );
        let row = params![rid, fx.workspace_id(), now, owner.pid(), token];
        fx.db().execute(sql, row).unwrap();
        let res = fx.cancel(&rid);
        assert_eq!(res["outcome"], "cancelled", "{fmt}: {res}");
        assert_eq!(res["signal_attempted"], true, "{fmt}: {res}");
        let valid = [
            "terminated_process_group",
            "killed_process_group",
            "terminated_owner",
            "killed_owner",
        ];
        let sig = res["signal_outcome"].as_str().unwrap_or("");
        assert!(
            valid.contains(&sig),
            "pre-change {fmt} token must verify: {res}"
        );
        assert!(
            !process_is_alive(owner.pid()),
            "{fmt} owner must be stopped"
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cancelling_a_live_run_keeps_the_signalled_worker_exit_as_its_outcome(fx: &Fixture) {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    struct KillWorkerGroup(Option<libc::pid_t>);

    impl Drop for KillWorkerGroup {
        fn drop(&mut self) {
            if let Some(pid) = self.0 {
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
        }
    }

    fx.write_sleep_job("cancel_fixture", Some(60));
    let log_path = fx.work.join("launcher.log");
    let log = fs::File::create(&log_path).unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_orbit"));
    clear_std_authority(&mut cmd);
    cmd.args(["run", "job", "cancel_fixture", "--wait", "--json"])
        .current_dir(&fx.work)
        .env("HOME", &fx.home)
        .env("USERPROFILE", &fx.home)
        .env("PATH", fx.home.join("empty-bin"))
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    let mut launcher = ChildGuard::new(cmd.spawn().unwrap());
    let log_text = || fs::read_to_string(&log_path).unwrap_or_default();
    let deadline = Instant::now() + Duration::from_secs(30);
    let (rid, wpid) = loop {
        let sql = "SELECT run_id, pid FROM job_runs WHERE job_id = 'cancel_fixture'";
        let owned: Option<(String, Option<i64>)> = fx
            .db()
            .query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))
            .ok();
        if let Some((rid, Some(pid))) = owned
            && fx.run_state(&rid) == "running"
        {
            break (rid, pid);
        }
        assert!(
            Instant::now() < deadline,
            "worker never started: {}",
            log_text()
        );
        let alive = launcher.try_wait().unwrap().is_none();
        assert!(alive, "launcher exited before cancellation: {}", log_text());
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_ne!(wpid, i64::from(std::process::id()));
    assert_ne!(wpid, i64::from(launcher.id()), "a worker owns the run");
    let wpid = libc::pid_t::try_from(wpid).unwrap();
    let mut worker = KillWorkerGroup(Some(wpid));
    let res = fx.cancel(&rid);
    let want = json!({
        "outcome": "cancelled", "previous_state": "running",
        "final_state": "cancelled", "signal_attempted": true,
    });
    assert_fields(&res, want);
    // A worker that ends on the first signal is `terminated_*`. One still alive
    // after the grace period is killed with its group, which production also
    // counts as a stopped owner. Any other outcome leaves the worker unproven.
    let outcome = res["signal_outcome"].as_str().unwrap_or("");
    let killed = outcome == "killed_process_group";
    assert!(
        killed || outcome.starts_with("terminated_"),
        "cancellation must acknowledge stopping worker: {res}"
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while launcher.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "launcher outlived run: {}",
            log_text()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        unsafe { libc::kill(wpid, 0) },
        -1,
        "cancelled worker is gone"
    );
    worker.0 = None;
    assert_eq!(fx.show_json(&rid)["run"]["state"], "cancelled");
    let step_errs: Vec<String> = {
        let db = fx.db();
        let sql = "SELECT IFNULL(error_code, '-') FROM job_run_steps WHERE run_id = ?1";
        let mut stmt = db.prepare(sql).unwrap();
        let iter = stmt.query_map([&rid], |row| row.get(0)).unwrap();
        iter.collect::<Result<_, _>>().unwrap()
    };
    let ok_err = |code: &String| code != "worker_terminated" && code != "terminal_outcome_conflict";
    assert!(
        step_errs.iter().all(ok_err),
        "cancelled exit misrecorded: {step_errs:?}"
    );
    let audit_rows = fx.cmd_json("audit list --limit 200 --json");
    let rows: Vec<&Value> = audit_rows
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["target_id"] == rid.as_str())
        .collect();
    let tools: Vec<&str> = rows
        .iter()
        .filter_map(|row| row["tool_name"].as_str())
        .collect();
    for audit in [
        "pipeline.run.cancel.requested",
        "pipeline.run.cancel.worker_exit",
        "pipeline.run.cancel.completed",
    ] {
        assert!(
            tools.contains(&audit),
            "audit trail lacks {audit}: {tools:?}"
        );
    }
    let exit_row = rows
        .iter()
        .find(|row| row["tool_name"] == "pipeline.run.cancel.worker_exit")
        .expect("recorded worker exit");
    let exit: Value = serde_json::from_str(exit_row["arguments_json"].as_str().unwrap()).unwrap();
    // The recorded exit names the signal that ended the worker: SIGTERM when the
    // first signal stopped it, SIGKILL when the grace period expired first.
    let ended_by = if killed { libc::SIGKILL } else { libc::SIGTERM };
    assert_fields(&exit, json!({"owner_pid": wpid, "signal": ended_by}));
    assert!(
        exit["exit_status"]
            .as_str()
            .is_some_and(|st| !st.is_empty())
    );
    let rep = fx.cancel(&rid);
    let rep_want = json!({
        "outcome": "already_terminal", "final_state": "cancelled", "signal_attempted": false,
    });
    assert_fields(&rep, rep_want);
    assert_eq!(fx.run_state(&rid), "cancelled");
}

fn replacement_drain_counts_and_reports_inherited_workers_until_they_finish(fx: &Fixture) {
    let rt =
        orbit_core::runtime::with_host_resource_probe(fx.runtime(), std::sync::Arc::new(CalmHost));
    let tasks: Vec<_> = (0..7)
        .map(|idx| {
            let file = format!("task-{idx}.rs");
            fs::write(fx.work.join(&file), "fixture\n").unwrap();
            let st = if idx < 2 {
                TaskStatus::InProgress
            } else {
                TaskStatus::Backlog
            };
            let title = format!("independent task {idx}");
            fx.add_task(&rt, &title, st, TaskPriority::Medium, &[&file])
        })
        .collect();
    let seq = std::cell::Cell::new(0);
    let seed = |job: &str, st: &str, input: Value, kids: &[(&str, &str)]| {
        let idx = seq.get();
        seq.set(idx + 1);
        let (id, now) = (format!("jrun-inherited-{idx}"), chrono::Utc::now());
        fx.insert_run(&id, job, st, Some(&input), Some(std::process::id()));
        let mut state = PipelineState::new(id.clone(), job.into(), input);
        for &(cid, cjob) in kids {
            dispatch(&mut state, cid, cjob, "dispatch", now);
        }
        fx.store(&rt, &id, &state);
        id
    };
    let seed_pair = |ljob: &str, lst: &str, wst: &str, tid: &str| {
        let leaf = seed(ljob, lst, json!({"task_ids": [tid]}), &[]);
        let wrap = seed(WRAPPER, wst, json!({"task_ids": [tid]}), &[(&leaf, ljob)]);
        (leaf, wrap)
    };
    let (old_leaf, old_wrap) = seed_pair(LEAF_LOCAL, "running", "running", &tasks[0]);
    let (det_leaf, done_wrap) = seed_pair(LEAF_PR, "retrying", "success", &tasks[1]);
    let kids = [(&old_wrap as &str, WRAPPER), (&done_wrap, WRAPPER)];
    let old = seed(AUTO, "running", json!({"max_active_leaf_runs": 2}), &kids);
    let stopped_text = fx.cmd_text("run auto --stop");
    contains(
        &stopped_text,
        &format!("Stopped admissions for job run {old} ({AUTO})."),
    );
    contains(
        &stopped_text,
        "Drain intent is now paused (changed from off; recorded by ",
    );
    let stopped = fx.cmd_json("run auto --stop --json");
    assert_eq!(stopped["drain_intent"]["intent"], "paused", "{stopped}");
    assert_eq!(
        stopped["drain_intent"]["previous_intent"], "paused",
        "{stopped}"
    );
    assert!(!stopped["drain_intent"]["changed"].as_bool().unwrap_or(true));
    assert!(
        stopped["drain_intent"]["by"]
            .as_str()
            .is_some_and(|actor| !actor.is_empty()),
        "stop intent has an actor: {stopped}"
    );
    assert_eq!(stopped["drain_intent"]["source"], "cli", "{stopped}");
    let coord = &stopped["coordinators"][0];
    assert_fields(coord, json!({"run_id": old, "job_id": AUTO}));
    assert_eq!(
        coord["forced_runs"],
        json!([]),
        "stop projection mismatch: {stopped}"
    );
    let want_kid = json!([{
        "run_id": &old_wrap, "job_name": WRAPPER, "phase": "submitted", "child_status": "running",
    }]);
    assert_eq!(
        coord["remaining_children"], want_kid,
        "open child dispatch: {stopped}"
    );
    assert!(
        fx.load_state(&rt, &old)
            .pull_drain
            .drain_admissions_stop
            .is_some()
    );
    let repeated = fx.cmd_text("run auto --stop");
    contains(
        &repeated,
        &format!("job run {old} already has admissions stopped."),
    );
    contains(&repeated, "Drain intent was already paused");
    fx.set_run_state(&old, "success");
    let repl = seed(AUTO, "running", json!({"max_active_leaf_runs": 3}), &[]);
    let verify = |occ: u64, inh: u64, offered: usize, lim: u64| {
        let input = json!({"run_id": repl, "max_active_leaf_runs": 3, "mode": "pr"});
        let wave = run_det(&rt, "classify_workspace_auto_tasks", input);
        let free = lim.saturating_sub(occ);
        let w_want = json!({
            "active_leaf_runs": occ, "inherited_leaf_runs": inh, "free_slots": free,
        });
        assert_fields(&wave, w_want);
        assert_eq!(wave["loose_task_ids"].as_array().unwrap().len(), offered);
        let (shown, text) = fx.show_pair(&repl);
        let cap_v = json!({
            "active_leaf_runs": occ, "inherited_leaf_runs": inh, "max_active_leaf_runs": lim,
        });
        assert_eq!(
            shown["pipeline_state"]["drain_last_pass"]["capacity"],
            cap_v
        );
        assert_eq!(shown["drain_summary"]["capacity"], cap_v);
        contains(
            &text,
            &format!("occupied={occ} inherited={inh} limit={lim}"),
        );
        wave
    };
    fx.ctl(&format!("run concurrency {repl} --set 1"), None);
    verify(2, 2, 0, 1);
    fx.ctl(&format!("run concurrency {repl} --set 3"), None);
    let wave = verify(2, 2, 1, 3);
    let own_task = wave["loose_task_ids"][0].as_str().unwrap();
    let (_, own_wrap) = seed_pair(LEAF_LOCAL, "running", "running", own_task);
    let mut state = fx.load_state(&rt, &repl);
    dispatch(
        &mut state,
        &own_wrap,
        WRAPPER,
        "dispatch",
        chrono::Utc::now(),
    );
    fx.store(&rt, &repl, &state);
    verify(3, 2, 0, 3);
    fx.set_run_state(&own_wrap, "success");
    verify(3, 2, 0, 3);
    for id in [&old_wrap, &old_leaf] {
        fx.set_run_state(id, "success");
    }
    verify(2, 1, 1, 3);
    fx.set_run_state(&det_leaf, "success");
    verify(1, 0, 2, 3);
    let sum_want = json!({"admitted": 1, "succeeded": 1, "failed": 0});
    assert_fields(&fx.show_json(&repl)["drain_summary"], sum_want);
}

fn idle_stop_reports_the_recorded_drain_intent(_fx: &Fixture) {
    let text_fx = Fixture::terminal();
    text_fx.set_drain_intent("on");
    let text = text_fx.cmd_text("run auto --stop");
    contains(&text, "No active auto coordinator in this workspace.");
    contains(
        &text,
        "Drain intent is now paused (changed from on; recorded by ",
    );
    contains(&text, " from cli).");

    let repeated = text_fx.cmd_text("run auto --stop");
    contains(&repeated, "Drain intent was already paused");

    let json_fx = Fixture::terminal();
    json_fx.set_drain_intent("on");
    let json = json_fx.cmd_json("run auto --stop --json");
    assert_eq!(json["outcome"], "idle", "{json}");
    assert_eq!(json["drain_intent"]["intent"], "paused", "{json}");
    assert_eq!(json["drain_intent"]["previous_intent"], "on", "{json}");
    assert!(json["drain_intent"]["changed"].as_bool().unwrap_or(false));
    assert_eq!(json["drain_intent"]["source"], "cli", "{json}");
    assert!(
        json["drain_intent"]["by"]
            .as_str()
            .is_some_and(|actor| !actor.is_empty()),
        "stop intent has an actor: {json}"
    );
    let repeated_json = json_fx.cmd_json("run auto --stop --json");
    assert_eq!(
        repeated_json["drain_intent"]["intent"], "paused",
        "{repeated_json}"
    );
    assert_eq!(
        repeated_json["drain_intent"]["previous_intent"], "paused",
        "{repeated_json}"
    );
    assert!(
        !repeated_json["drain_intent"]["changed"]
            .as_bool()
            .unwrap_or(true)
    );
}

fn run_concurrency_updates_persisted_revision_and_refuses_stale_writes(fx: &Fixture) {
    let (id, input) = ("jrun-cli-workers", json!({"max_active_leaf_runs": 2}));
    let (rt, _) = fx.seed_running(id, AUTO, input.clone());
    let changed = fx.ctl(
        &format!("run concurrency {id} --set 3 --if-revision 0"),
        Some("CLI fixture"),
    );
    let want = json!({
        "outcome": "updated", "previous_concurrency": 2, "concurrency": 3, "revision": 1,
    });
    assert_fields(&changed, want);
    assert_eq!(fx.show_json(id)["run"]["state"], "running");
    let before = fx.load_state(&rt, id);
    let lim = before
        .pull_drain
        .drain_worker_limit
        .as_ref()
        .expect("persisted CLI limit");
    let nums = (
        lim.max_active_leaf_runs,
        lim.previous_max_active_leaf_runs,
        lim.revision,
    );
    assert_eq!(nums, (3, 2, 1));
    assert_eq!(
        (lim.actor.as_str(), lim.reason.as_deref()),
        ("cli", Some("CLI fixture"))
    );
    let same = fx.ctl(
        &format!("run concurrency {id} --set 3 --if-revision 1"),
        None,
    );
    assert_fields(&same, json!({"outcome": "unchanged", "revision": 1}));
    let stale = fx.cmd_fail(&format!(
        "run concurrency {id} --set 4 --if-revision 0 --json"
    ));
    assert_err(&stale, "revision", "stale concurrency revision");
    assert_eq!(fx.load_state(&rt, id), before);
    assert_eq!(
        orbit_core::app::run::show_job_run(&rt, id).unwrap().input,
        Some(input)
    );
    assert_eq!(fx.run_state(id), "running");
}

fn run_extend_lengthens_a_live_drain_and_a_repeat_start_still_queues(fx: &Fixture) {
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let (id, now) = ("jrun-cli-extend", chrono::Utc::now());
    let input = json!({"for_seconds": 3600, "max_active_leaf_runs": 2});
    let (rt, mut state) = fx.seed_running(id, AUTO, input);
    let secs = chrono::SecondsFormat::Secs;
    let stamped = (now + chrono::Duration::minutes(10)).to_rfc3339_opts(secs, true);
    state.record_pipeline_output("open_window", json!({"deadline": stamped}));
    fx.store(&rt, id, &state);
    let changed = fx.ctl(
        &format!("run extend {id} --for 3h --concurrency 4"),
        Some("CLI fixture"),
    );
    let want = json!({"outcome": "extended", "previous_deadline": stamped, "revision": 1});
    assert_fields(&changed, want);
    let c_want = json!({"previous_concurrency": 2, "concurrency": 4});
    assert_fields(&changed["concurrency"], c_want);
    let extended = fx.load_state(&rt, id);
    let ext = extended.pull_drain.drain_window_extension.as_ref().unwrap();
    assert_eq!(
        changed["deadline"],
        ext.deadline.to_rfc3339_opts(secs, true)
    );
    assert!(ext.deadline >= now + chrono::Duration::hours(3));
    assert_eq!(
        (ext.actor.as_str(), ext.reason.as_deref()),
        ("cli", Some("CLI fixture"))
    );
    let max_leaf = extended
        .pull_drain
        .drain_worker_limit
        .as_ref()
        .unwrap()
        .max_active_leaf_runs;
    assert_eq!(max_leaf, 4);
    assert_eq!(
        fx.show_json(id)["run"]["drain_window_extension"]["revision"],
        1
    );
    let same = fx.ctl(&format!("run extend {id} --for 5m"), None);
    let s_want =
        json!({"outcome": "unchanged", "deadline": changed["deadline"], "concurrency": null});
    assert_fields(&same, s_want);
    assert_err(
        &fx.cmd_fail(&format!("run extend {id} --for soon --json")),
        "duration",
        "bad dur",
    );
    let zero = fx.cmd_fail(&format!("run extend {id} --for 4h --concurrency 0 --json"));
    assert_err(
        &zero,
        "worker ceiling must be at least 1",
        "zero concurrency",
    );
    assert_eq!(fx.load_state(&rt, id), extended);
    assert!(submit_run(&rt, AUTO, json!({"for_seconds": 7200})).queued);
    assert_eq!(fx.load_state(&rt, id), extended);
    assert_eq!(fx.run_state(id), "running");
}

fn a_drain_at_concurrency_twenty_runs_twenty_delivery_wrappers_at_once(fx: &Fixture) {
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let rt = fx.runtime();
    fx.insert_running_batch("jrun-cli-wrapper", WRAPPER, 19);
    let twentieth = submit_run(&rt, WRAPPER, json!({"task_ids": []}));
    assert!(!twentieth.queued && twentieth.queue_position.is_none());
}

fn run_concurrency_retunes_a_pull_drain_past_the_former_leaf_ceiling(fx: &Fixture) {
    let (id, input) = ("jrun-cli-pull-workers", json!({"max_active_leaf_runs": 5}));
    let (rt, _) = fx.seed_running(id, PULL, input.clone());
    let res = fx.ctl(&format!("run concurrency {id} --set 24"), None);
    let want = json!({
        "outcome": "updated", "job_id": PULL, "previous_concurrency": 5, "concurrency": 24,
    });
    assert_fields(&res, want);
    assert_eq!(fx.load_state(&rt, id).effective_max_active_leaf_runs(5), 24);
    assert_eq!(
        orbit_core::app::run::show_job_run(&rt, id).unwrap().input,
        Some(input)
    );
    let refused = fx.cmd_fail(&format!("run concurrency {FAILED} --set 24 --json"));
    assert_err(&refused, "fixture_job", "non-drain job concurrency refused");
}

fn readiness_uses_a_live_pull_drains_ceiling(fx: &Fixture) {
    let check = |nums: (u64, u64, u64, &str), extra: Value, needles: &[&str], ban: Option<&str>| {
        let (max, act, free, src) = nums;
        let (report, text) = fx.readiness_pair();
        let want = json!({
            "max_active_leaf_runs": max, "active_leaf_runs": act,
            "free_slots": free, "limit_source": src,
        });
        assert_cap(&report, want);
        assert_cap(&report, extra);
        contains(
            &text,
            &format!("Active leaf runs: {act}/{max}; free slots: {free}."),
        );
        contains_all(&text, needles);
        if let Some(ban) = ban {
            excludes(&text, ban, "readiness ceiling");
        }
    };
    let none_ids = json!({"drain_run_id": null, "pull_drain_run_id": null});
    check((5, 0, 5, "default"), none_ids, &[], Some("Leaf ceiling:"));
    let pull_id = "jrun-cli-pull-ceiling";
    fx.seed_running(pull_id, PULL, json!({"max_active_leaf_runs": 3}));
    fx.insert_running_batch("jrun-cli-leaf-ceiling", LEAF_PR, 2);
    let pull_ids = json!({"pull_drain_run_id": pull_id, "drain_run_id": null});
    let c_in = format!("Leaf ceiling: {pull_id} (pull_run_input).");
    check((3, 2, 1, "pull_run_input"), pull_ids, &[&c_in], None);
    let res = fx.ctl(&format!("run concurrency {pull_id} --set 4"), None);
    assert_fields(&res, json!({"outcome": "updated", "concurrency": 4}));
    let c_ctl = format!("Leaf ceiling: {pull_id} (pull_run_control).");
    check((4, 2, 2, "pull_run_control"), json!({}), &[&c_ctl], None);
    let req = fx.cmd_json("run readiness --concurrency 8 --json");
    let r_want = json!({"max_active_leaf_runs": 8, "free_slots": 6, "limit_source": "requested"});
    assert_cap(&req, r_want);
    let local_id = "jrun-cli-local-ceiling";
    fx.seed_running(local_id, AUTO, json!({"max_active_leaf_runs": 7}));
    let both_ids = json!({"drain_run_id": local_id, "pull_drain_run_id": pull_id});
    let (l1, l2) = (
        format!("Running drain: {local_id}."),
        format!("Running pull drain: {pull_id}."),
    );
    check(
        (7, 2, 5, "run_input"),
        both_ids,
        &[&l1, &l2],
        Some("Leaf ceiling:"),
    );
}

fn a_live_drains_recorded_throttle_reaches_readiness_run_show_and_ship(fx: &Fixture) {
    let (id, now) = ("jrun-cli-throttled-pull", chrono::Utc::now());
    let since = chrono::DateTime::parse_from_rfc3339("2026-10-04T08:41:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let item = |name: &str, pct: f64, resume: u64| {
        json!({
            "resource": name, "percent": pct, "high_percent": 90,
            "resume_percent": resume, "since": since,
        })
    };
    let pass = json!({
        "recorded_at": now, "queued": 0,
        "resource_throttle": {"resources": [item("memory", 93.2, 80), item("cpu", 89.0, 75)]},
    });
    fx.seed_pass(id, PULL, pass);
    let held = "\
Admissions throttled: memory 93% (throttled at \u{2265} 90% since 2026-10-04 08:41Z; \
resumes below 80%); cpu 89% (throttled at \u{2265} 90% since 2026-10-04 08:41Z; resumes below 75%)";
    let (readiness, text) = fx.readiness_pair();
    assert_cap(
        &readiness,
        json!({"resource_cpu_source": "load", "free_slots": 0}),
    );
    let list = &cap(&readiness)["resource_throttle"]["resources"];
    assert_eq!(
        (&list[0]["percent"], &list[1]["percent"]),
        (&json!(93.2), &json!(89.0))
    );
    contains(&text, held);
    excludes(&text, "89% \u{2265}", "hysteresis reading");
    contains(&fx.show_text(id), &format!("Throttled: {held}"));
    let refused = fx.cmd_fail("run ship --json");
    assert_err(&refused, "resource_throttled", "ship throttled error code");
    assert_err(&refused, held, "ship throttled detail");
    fx.config_set("workflow.resource_throttle.cpu_source", "utilization");
    fx.config_set("workflow.resource_throttle.enabled", "false");
    let (cfg, cfg_text) = fx.readiness_pair();
    assert_eq!(cap(&cfg)["resource_cpu_source"], "utilization");
    contains(&cfg_text, "Resource throttle CPU source: utilization.");
    assert_eq!(
        fx.doctor_row("resource-throttle")["message"],
        "CPU source: utilization"
    );
}

fn run_show_counts_local_deferred_tasks_once(fx: &Fixture) {
    let (id, now) = ("jrun-cli-local-deferred", chrono::Utc::now());
    let done = chrono::DateTime::parse_from_rfc3339("2020-10-07T06:44:53Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let lock_err = "\
record pilot operator handoffs: timed out after 30000ms acquiring task commit boundary \
(held by pid 4242)";
    let deferred: Vec<_> = (1..=3)
        .map(|num| {
            waiting(
                &format!("ORB-1520{num}"),
                "context_lock_conflict",
                &["ORB-15183"],
                None,
            )
        })
        .collect();
    let pass = json!({
        "recorded_at": now, "queued": 3, "deferred": deferred, "deferred_total": 3,
        "waiting_recorded_at": done, "last_pass_error_code": "lock_busy",
        "last_pass_error": lock_err, "consecutive_pass_failures": 1,
    });
    let ts = crate::short_time::short_utc(done);
    let dated = format!("(as of the last completed pass at {ts})");
    let err_ln =
        format!("Admission pass deferred: consecutive_failures=1 last_pass_error={lock_err}");
    let wait_ln = "\
Still waiting: 0 admissible, 3 deferred and 0 excluded backlog task(s) \
were never started at the last pass";
    let want = json!({"queued": 3, "deferred_total": 3});
    let view = fx.show_pass(id, AUTO, pass, want, &[wait_ln, &dated, &err_ln]);
    excludes(
        &view.text,
        "Still waiting: 3 admissible, 3 deferred",
        "local deferred twice",
    );
    excludes(
        &view.text,
        "the owner answered",
        "local kept lists use last pass",
    );
}

fn run_show_names_the_tasks_a_pull_drains_owner_kept_off_this_host(fx: &Fixture) {
    let id = "jrun-cli-pull-waiting";
    let answered = chrono::DateTime::parse_from_rfc3339("2026-10-07T06:44:53Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let excl_specs = [
        (
            "ORB-104",
            "host_os_mismatch",
            "waits for a linux host (os:linux); the executor runs macos",
        ),
        (
            "ORB-105",
            "crew_unavailable",
            "crew antigravity cannot run on this host",
        ),
        (
            "ORB-106",
            "native_os_required",
            "Native OS requirement: criterion 2 needs native macos evidence, \
             and the task's tags lack `os:macos`",
        ),
        (
            "ORB-107",
            "browser_kit_missing",
            "waits for a host with the browser kit (ui); run `orbit config browser-kit install` \
             on a host that runs workers to give it one; the executor reports no verified kit",
        ),
    ];
    let mut excluded = vec![waiting(
        "ORB-103",
        "dependency_not_done",
        &["ORB-901"],
        None,
    )];
    excluded.extend(
        excl_specs
            .iter()
            .map(|&(tid, rsn, msg)| waiting(tid, rsn, &[], Some(msg))),
    );
    let pass = json!({
        "recorded_at": chrono::Utc::now(), "queued": 9, "deferred_total": 2, "excluded_total": 5,
        "waiting_recorded_at": answered, "consecutive_idle_passes": 4,
        "deferred": [
            waiting("ORB-101", "context_lock_conflict", &["ORB-900"], None),
            waiting("ORB-102", "owner_hold", &[], Some("held for a red base: make ci-lint")),
        ],
        "excluded": excluded,
        "waiting_by_reason": {
            "context_lock_conflict": 4, "owner_hold": 11, "dependency_not_done": 1,
            "host_os_mismatch": 1, "crew_unavailable": 1, "native_os_required": 1,
            "browser_kit_missing": 1,
        },
    });
    let ts = crate::short_time::short_utc(answered);
    let hdr = format!(
        "Still waiting: 9 admissible, 2 deferred and 5 excluded backlog task(s) \
         were never started at the last pass (the owner answered {ts})"
    );
    let idle = "\
idle: 20 backlog task(s) kept off this host for 4 consecutive passes \
(11 held on the owner, 4 footprint holds,";
    let want = json!({
        "queued": 9, "excluded_total": 5, "waiting_recorded_at": "2026-10-07T06:44:53Z",
    });
    let needles = [
        hdr.as_str(),
        "Task ORB-101: context_lock_conflict blocked-by=ORB-900",
        "Task ORB-102: owner_hold (held for a red base: make ci-lint)",
        "Task ORB-103: unmet_dependency waits-on ORB-901",
        idle,
        "1 needing a host with the browser kit",
    ];
    let mut view = fx.show_pass(id, PULL, pass, want, &needles);
    assert_eq!(view.pass["deferred"][0]["blocked_by"][0], "ORB-900");
    assert_eq!(view.pass["excluded"][0]["reason"], "dependency_not_done");
    for (tid, rsn, msg) in excl_specs {
        contains(&view.text, &format!("Task {tid}: {rsn} ({msg})"));
    }
    view.state
        .pull_drain
        .drain_last_pass
        .as_mut()
        .unwrap()
        .consecutive_idle_passes = 1;
    fx.store(&view.rt, id, &view.state);
    let text = fx.show_text(id);
    contains(&text, "Task ORB-101:");
    excludes(&text, "idle:", "single idle pass");
}

fn run_show_reports_deferred_tasks_beyond_the_listed_ones(fx: &Fixture) {
    let id = "jrun-cli-pull-deferred-overflow";
    let deferred: Vec<_> = (0..20)
        .map(|idx| {
            waiting(
                &format!("ORB-{}", 200 + idx),
                "owner_hold",
                &[],
                Some("held by the owner"),
            )
        })
        .collect();
    let pass = json!({
        "recorded_at": chrono::Utc::now(), "queued": 0, "deferred": deferred, "deferred_total": 25,
        "waiting_by_reason": {"owner_hold": 25}, "consecutive_idle_passes": 1,
    });
    let hdr = "\
Still waiting: 0 admissible, 25 deferred and 0 excluded backlog task(s) \
were never started at the last pass";
    let needles = [hdr, "Task ORB-219: owner_hold", "... and 5 more deferred"];
    let view = fx.show_pass(id, PULL, pass, json!({"deferred_total": 25}), &needles);
    assert_eq!(view.pass["deferred"].as_array().unwrap().len(), 20);
    excludes(&view.text, "Task ORB-220", "overflow cap");
}

fn run_show_names_the_pull_breaker(fx: &Fixture) {
    let (id, now) = ("jrun-cli-pull-breaker", chrono::Utc::now());
    let (rt, mut state) = fx.seed_running(id, PULL, json!({}));
    let half_open = now + chrono::Duration::minutes(15);
    let brk = json!({
        "failures": 3, "failure_classes": ["candidate", "task_input", "untyped"],
        "opened_at": now, "half_open_at": half_open,
    });
    state.pull_drain.pull_breaker = Some(serde_json::from_value(brk).unwrap());
    fx.store(&rt, id, &state);
    let (shown, open) = fx.show_pair(id);
    let row = &shown["pipeline_state"]["pull_breaker"];
    assert_eq!(
        (&row["failures"], &row["failure_classes"][1]),
        (&json!(3), &json!("task_input"))
    );
    let ts = half_open.format("%Y-%m-%d %H:%M:%SZ");
    let brk_ln = "Breaker: open after 3 consecutive failed claims (candidate, task_input, untyped)";
    contains_all(
        &open,
        &[
            brk_ln,
            &format!("half-opens at {ts} to admit one probe claim"),
        ],
    );
    let prev = now - chrono::Duration::minutes(1);
    state.pull_drain.pull_breaker.as_mut().unwrap().half_open_at = prev;
    fx.store(&rt, id, &state);
    contains(&fx.show_text(id), "half-open since");
}

fn run_show_exposes_degraded_pull_pass_health(fx: &Fixture) {
    let (id, now) = ("jrun-cli-degraded-pull", chrono::Utc::now());
    let mismatch = "protocol_mismatch: caller revision 2; owner revision 1";
    let pass = json!({
        "recorded_at": now, "queued": 0, "last_pass_error": mismatch,
        "consecutive_pass_failures": 3, "degraded": true,
    });
    let want = json!({
        "consecutive_pass_failures": 3, "degraded": true, "last_pass_error": mismatch,
    });
    let needles = [
        "consecutive_failures=3",
        "last_pass_error=protocol_mismatch:",
        "Drain degraded:",
    ];
    let ShownPass { rt, mut state, .. } = fx.show_pass(id, PULL, pass, want, &needles);
    let lp = state.pull_drain.drain_last_pass.as_mut().unwrap();
    lp.last_pass_error_code = Some("protocol_skew".into());
    lp.last_pass_error = Some("protocol_skew: caller and owner request fingerprints differ".into());
    let skew = lp.last_pass_error.clone();
    fx.store(&rt, id, &state);
    let (ts, none_ms): (String, Option<i64>) = (now.to_rfc3339(), None);
    let sp = params![
        fx.workspace_id(),
        id,
        "job",
        PULL,
        ts,
        ts,
        none_ms,
        "protocol_skew",
        skew
    ];
    fx.db().execute(INSERT_STEP_SQL, sp).unwrap();
    let host = orbit_core::test_support::EngineHost::new(&rt);
    orbit_core::test_support::fixture_engine::RunLifecycle::finalize_job_run(
        &host,
        id,
        orbit_types::workflow::JobRunState::Failed,
        now,
        None,
    )
    .unwrap();
    let row = fx.doctor_row("pull-protocol");
    assert_eq!(row["status"], "warning");
    contains(row["message"].as_str().unwrap(), "protocol_skew");
    contains(row["remediation"].as_str().unwrap(), "restart");
}

fn doctor_warns_when_the_replicas_gates_differ_from_the_owners(fx: &Fixture) {
    let run_id = "jrun-cli-gate-drift";
    let set_input = |input: Value| {
        fx.db()
            .execute(
                "UPDATE job_runs SET input_json = ?1 WHERE run_id = ?2",
                params![input.to_string(), run_id],
            )
            .unwrap();
    };
    let input = json!({
        "owner_validation_gates": {
            "required_validation_commands": ["make owner-only-check"], "baseline_commands": [],
        }
    });
    fx.insert_running(run_id, PULL, Some(&input));
    let row = fx.doctor_row("pull-gates");
    assert_eq!(row["status"], "warning");
    let msg = row["message"].as_str().unwrap();
    contains(msg, "but [`make owner-only-check`] on the owner");
    assert!(!msg.contains("pr.required_fields"), "{msg}");
    contains(row["remediation"].as_str().unwrap(), "`.orbit/config.toml`");

    // When only `pr.required_fields` differs, the row names that key and the difference.
    set_input(json!({
        "owner_validation_gates": {
            "required_validation_commands": [], "baseline_commands": [],
        },
        "owner_pr_required_fields": ["Cases", "Validation"],
    }));
    let row = fx.doctor_row("pull-gates");
    assert_eq!(row["status"], "warning");
    let msg = row["message"].as_str().unwrap();
    contains(
        msg,
        "`pr.required_fields` is [] here but [`Cases`, `Validation`] on the owner",
    );
    contains(
        row["remediation"].as_str().unwrap(),
        "`orbit config get <key>`",
    );

    // An owner that reports its settings: the row names each live key it
    // overrides here, and ignores the retired `publish_held_task_text` wire
    // field.
    let mut settings = json!({
        "title_template": null, "body_template": null, "task_url_template": null,
        "agent_sections": [], "required_sections": [], "required_fields": [],
        "missing_required_section": "draft", "labels": [], "reviewers": [],
        "task_tag_labels": [], "task_type_labels": {},
        "publish_held_task_text": false, "withheld_text_tags": [],
    });
    let reported = |settings: &Value| {
        json!({
            "owner_validation_gates": {
                "required_validation_commands": [], "baseline_commands": [],
            },
            "owner_pull_request_settings": settings,
        })
    };
    set_input(reported(&settings));
    assert_eq!(fx.doctor_row("pull-gates")["status"], "ok");
    settings["title_template"] = json!("{{title}} for the owner");
    settings["reviewers"] = json!(["alice"]);
    settings["publish_held_task_text"] = json!(true);
    set_input(reported(&settings));
    let row = fx.doctor_row("pull-gates");
    assert_eq!(row["status"], "warning");
    let msg = row["message"].as_str().unwrap();
    contains(
        msg,
        "`pr.title_template` is unset here but `{{title}} for the owner` on the owner",
    );
    contains(msg, "`pr.reviewers` is [] here but [`alice`] on the owner");
    assert!(!msg.contains("pr.labels"), "{msg}");
    assert!(!msg.contains("pr.publish_held_task_text"), "{msg}");

    // When both match, the row is ok with its existing message.
    set_input(json!({
        "owner_validation_gates": {
            "required_validation_commands": [], "baseline_commands": [],
        },
        "owner_pr_required_fields": [],
    }));
    let row = fx.doctor_row("pull-gates");
    assert_eq!(row["status"], "ok");

    // Legacy drain omitting `owner_pr_required_fields` when gates match stays ok.
    set_input(json!({
        "owner_validation_gates": {
            "required_validation_commands": [], "baseline_commands": [],
        }
    }));
    let row = fx.doctor_row("pull-gates");
    assert_eq!(row["status"], "ok");
}

fn force_cancel_reports_unstopped_local_children_and_exits_one(first_fx: &Fixture) {
    let (drain, failed, stopped) = (
        "jrun-cli-force-local",
        "jrun-cli-unstopped-child",
        "jrun-cli-stopped-child",
    );
    for as_json in [true, false] {
        let extra;
        let fx = if as_json {
            first_fx
        } else {
            extra = Fixture::init();
            &extra
        };
        let (rt, now) = (fx.runtime(), chrono::Utc::now());
        let rows = [
            (drain, AUTO, "pending"),
            (failed, WRAPPER, "running"),
            (stopped, WRAPPER, "pending"),
        ];
        for (id, job, st) in rows {
            fx.insert_run(id, job, st, None, Some(std::process::id()));
        }
        let mut state = fx.write_state(&rt, drain, AUTO, json!({}));
        for child in [failed, stopped] {
            dispatch(&mut state, child, WRAPPER, "dispatch", now);
        }
        fx.store(&rt, drain, &state);
        let mut args = vec!["run", "cancel", drain, "--confirm", "--force"];
        if as_json {
            args.push("--json");
        }
        let out = fx.run_orbit(&args);
        assert_eq!(out.status.code(), Some(1));
        if as_json {
            let body: Value = serde_json::from_slice(&out.stdout).unwrap();
            let want = json!({
                "outcome": "cancelled", "final_state": "cancelled", "forced_runs": [stopped],
            });
            assert_fields(&body, want);
            assert_eq!(body["unstopped_children"][0]["child_run_id"], failed);
            let rsn = body["unstopped_children"][0]["reason"].as_str().unwrap();
            contains(rsn, "could not confirm");
        } else {
            let text = String::from_utf8_lossy(&out.stdout);
            contains_all(&text, &[drain, stopped, failed, "could not confirm"]);
        }
        let got = (
            fx.run_state(drain),
            fx.run_state(stopped),
            fx.run_state(failed),
        );
        assert_eq!(
            got,
            ("cancelled".into(), "cancelled".into(), "running".into())
        );
    }
}

fn a_surface_reservation_reaches_readiness_and_drain_run_show(fx: &Fixture) {
    let rt = fx.runtime();
    for file in ["held.rs", "shared.rs"] {
        fs::write(fx.work.join(file), "fixture\n").unwrap();
    }
    let add = |title: &str, st, prio, files: &[&str]| fx.add_task(&rt, title, st, prio, files);
    add(
        "holder",
        TaskStatus::InProgress,
        TaskPriority::Medium,
        &["held.rs"],
    );
    let crit = add(
        "critical",
        TaskStatus::Backlog,
        TaskPriority::Critical,
        &["held.rs", "shared.rs"],
    );
    let held = add(
        "withheld",
        TaskStatus::Backlog,
        TaskPriority::Low,
        &["shared.rs"],
    );
    let drain = "jrun-cli-surface-reservation";
    fx.seed_running(drain, AUTO, json!({}));
    let det_in = json!({"run_id": drain, "max_active_leaf_runs": 2});
    let wave = run_det(&rt, "classify_workspace_auto_tasks", det_in);
    assert_eq!(wave["loose_task_ids"], json!([]));
    let (readiness, rtext) = fx.readiness_pair();
    let tasks = readiness["tasks"].as_array().unwrap();
    let entry = tasks
        .iter()
        .find(|row| row["task_id"] == held.as_str())
        .expect("withheld");
    let want = json!({"reason": "surface_reserved", "blocking_task_ids": [crit]});
    assert_fields(entry, want);
    contains(
        &rtext,
        &format!("{held}: waiting (surface_reserved) blocked-by={crit}"),
    );
    contains(
        &fx.show_text(drain),
        &format!("Task {held}: surface_reserved blocked-by={crit}"),
    );
}

#[cfg(target_os = "linux")]
fn run_show_marks_an_agent_blocked_on_a_stopped_descendant(fx: &Fixture) {
    use orbit_common::process::identity::{linux_process_stat, process_start_identity_token};
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    const BLOCKED: &str = "jrun-20261008-0100";
    const ALIVE: &str = "jrun-20261008-0200";

    struct AgentTree(std::process::Child);

    impl Drop for AgentTree {
        fn drop(&mut self) {
            unsafe { libc::killpg(self.0.id() as libc::pid_t, libc::SIGKILL) };
            let _ = self.0.wait();
        }
    }

    let pid_file = fx.home.join("stopped-child.pid");
    let script = format!(
        "sh -c 'kill -STOP $$' & echo $! > '{}'; wait",
        pid_file.display()
    );
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.args(["-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let agent = AgentTree(cmd.spawn().expect("spawn agent"));
    let apid = agent.0.id();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let cpid = loop {
        let child = fs::read_to_string(&pid_file)
            .ok()
            .and_then(|pid| pid.trim().parse::<u32>().ok())
            .filter(|pid| linux_process_stat(*pid).is_some_and(|stat| stat.state == 'T'));
        match child {
            Some(pid) => break pid,
            None if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            None => panic!("the agent's child never stopped"),
        }
    };
    let now = chrono::Utc::now().to_rfc3339();
    let push_ev = |rid: &str, suffix: &str, mut ev: Value| {
        let (eid, parent) = (format!("{rid}-{suffix}"), format!("{rid}-invocation"));
        ev["event_id"] = json!(eid);
        ev["parent_event_id"] = json!(parent);
        ev["provider"] = json!("antigravity");
        ev["ts"] = json!(now);
        ev["run_id"] = json!(rid);
        ev["step_id"] = json!("implement_one");
        let body = ev.to_string();
        fx.insert_audit(
            rid,
            "activity.progress",
            &[(&eid, &now, Some(&parent), &body)],
        );
    };
    let (atok, ctok) = (
        process_start_identity_token(apid),
        process_start_identity_token(cpid),
    );
    for rid in [BLOCKED, ALIVE] {
        fx.insert_run(rid, LEAF_PR, "running", None, None);
        let ev = json!({
            "body_kind": "cli_invocation_process", "pid": apid, "pid_start_time": atok,
        });
        push_ev(rid, "process", ev);
    }
    let stop_ev = json!({
        "body_kind": "cli_invocation_stopped_descendant", "pid": cpid, "pid_start_time": ctok,
        "command": "sh -c kill -STOP $$", "stopped_ms": 612_000, "ended": false,
        "error": "Operation not permitted (os error 1)",
    });
    push_ev(BLOCKED, "stopped", stop_ev);
    let agent_ln = |shown: &str| {
        shown
            .lines()
            .find(|ln| ln.starts_with("Agent:"))
            .unwrap_or_else(|| panic!("no Agent: {shown}"))
            .to_string()
    };
    let (bjson, blocked) = fx.show_pair(BLOCKED);
    let needle =
        format!("pid={apid} step=implement_one liveness=alive blocked=stopped-descendant ");
    contains(&agent_ln(&blocked), &needle);
    let desc = format!(
        "  stopped descendant: pid={cpid} command=`sh -c kill -STOP $$` stopped for at least \
         612s; the supervisor could not end it (Operation not permitted (os error 1)); still stopped"
    );
    contains(&blocked, &desc);
    let proc_v = &bjson["provider_processes"][0];
    assert_eq!(proc_v["liveness"], "alive");
    let want = json!({"pid": cpid, "still_stopped": true});
    assert_fields(&proc_v["blocked_on_stopped_descendant"], want);
    assert_eq!(proc_v["stopped_descendants"][0]["ended"], false);
    let (ajson, alive) = fx.show_pair(ALIVE);
    let line = agent_ln(&alive);
    contains(&line, "liveness=alive started_at=");
    excludes(&line, "blocked=", "alive agent without stopped descendant");
    assert!(ajson["provider_processes"][0]["blocked_on_stopped_descendant"].is_null());
    drop(agent);
}

fn warnings_hold_findings_reach_run_show_and_readiness(fx: &Fixture) {
    fs::write(fx.work.join("README.md"), "fixture\n").unwrap();
    for args in [
        &["config", "user.name", "Orbit Test"][..],
        &["config", "user.email", "orbit-test@example.com"][..],
        &["config", "commit.gpgsign", "false"][..],
        &["add", "README.md"][..],
        &["commit", "-m", "seed"][..],
    ] {
        git_repo::run(&fx.work, args);
    }
    let rt = fx.runtime();
    let files = ["README.md"];
    let tid = fx.add_task(
        &rt,
        "Held proposal",
        TaskStatus::Proposed,
        TaskPriority::Medium,
        &files,
    );
    let (drain, pilot, now) = (
        "jrun-cli-warning-hold",
        "jrun-cli-warning-pilot",
        chrono::Utc::now(),
    );
    for (rid, job, input) in [
        (drain, AUTO, json!({"approve_proposed": true})),
        (pilot, "task_pilot_pipeline", json!({"task_ids": [tid]})),
    ] {
        fx.insert_running(rid, job, Some(&input));
        fx.write_state(&rt, rid, job, json!({}));
    }
    let mut state = fx.load_state(&rt, drain);
    dispatch(
        &mut state,
        pilot,
        "task_pilot_pipeline",
        "invoke_detached",
        now,
    );
    fx.store(&rt, drain, &state);
    let prep_in = json!({"task_ids": [tid], "workspace_path": fx.work, "base_branch": "main"});
    let prepared = run_det(&rt, "prepare_task_pilot", prep_in);
    let rev = git_repo::run(&fx.work, &["rev-parse", "HEAD"]);
    let tree = git_repo::run(&fx.work, &["rev-parse", "HEAD^{tree}"]);
    let first = "The operator should review the proposed approach.";
    let rest = "This second line stays in the audit only.";
    let surface = "The proposed change overlaps an open surface.";
    let apply_in = json!({
        "run_id": pilot, "workspace_path": fx.work, "prepared": prepared,
        "promotion_authorized": true, "drain_promotion": {"run_id": drain},
        "results": [{
            "partition_index": 0, "observed_revision": rev, "observed_tree": tree,
            "task_ids": [tid],
            "tasks": [{
                "task_id": tid, "context_files_before": ["file:README.md"],
                "context_files_after": ["file:README.md"], "disposition": "selectors",
                "recommended_crew": "fixture", "recommended_complexity": "low",
                "confidence": "high", "assessment_rationale": "README.md holds the change.",
                "validation_approach": "Inspect README.md.", "evidence_gaps": [],
                "reassessment_triggers": [], "blocked_by": [], "adr_conflicts": [],
                "utility_warnings": [format!("{first}\n{rest}")], "surface_warnings": [surface],
                "duplicate_of": null, "already_landed": null,
            }]
        }]
    });
    let applied = run_det(&rt, "apply_task_pilot_results", apply_in);
    let got = (
        applied["status"].as_str(),
        applied["drain_approval"][0]["classification"].as_str(),
    );
    assert_eq!(got, (Some("succeeded"), Some("warnings")));
    assert_eq!(
        task::get_task(rt.stored(), &tid).unwrap().status,
        TaskStatus::Proposed
    );
    let sel_in = json!({"approve_proposed": true, "run_id": drain});
    let selected = run_det(&rt, "select_proposed_approvals", sel_in);
    let findings = json!([
        {"kind": "utility_warnings", "text": format!("{first}\n{rest}")},
        {"kind": "surface_warnings", "text": surface},
    ]);
    let want = json!({"reason": "warnings", "findings": findings});
    assert_fields(&selected["held"][0], want.clone());
    let (u_ln, s_ln, full) = (
        format!("    utility_warnings: {first}"),
        format!("    surface_warnings: {surface}"),
        format!("{first}\n{rest}"),
    );
    contains_all(&fx.show_text(drain), &["Approved:", &u_ln, &s_ln, &full]);
    let readiness = fx.readiness();
    let held = readiness["approvals"]["held"]
        .as_array()
        .and_then(|rows| rows.iter().find(|entry| entry["task_id"] == tid.as_str()))
        .unwrap_or_else(|| panic!("held task missing: {readiness:#}"));
    assert_fields(held, want);
}

fn pull_admission_record(
    drain: &str,
    at: &str,
    ids: (&str, &str, &str),
    repair: Option<Value>,
) -> Value {
    let (req_id, claim_id, leaf_id) = ids;
    let ctx = json!({"run_id": drain, "job_name": PULL, "machine_name": "fixture-mac"});
    let ship = json!({
        "mode": "pr", "base_branch": "agent-main",
        "landing_branch": "agent-main", "completion": "owner",
    });
    let req = json!({
        "request_id": req_id, "caller_version": "fixture", "caller_schema": 1,
        "run_context": ctx, "ship": ship,
    });
    json!({
        "destination": {
            "owner_machine_id": "fixture-owner", "owner_workspace_id": "owner-workspace",
            "execution_machine_id": "fixture-host", "selector": "fixture-owner/owner-workspace",
        },
        "request": req,
        "receipt": {
            "schema_version": 1, "request": req, "machine_id": "fixture-host",
            "claim": {
                "claim_id": claim_id, "task_id": "ORB-99999", "request_id": req_id,
                "executed_on": {"machine_id": "fixture-host", "machine_name": "fixture-mac"},
                "run_context": ctx, "footprint": [], "reservation_id": "res-fixture",
                "reservation_expires_at": at, "phase": "claimed", "repair": repair,
            },
            "task": null, "invalid_candidates": [], "deferred_conflicts": [], "queue_depth": 0,
        },
        "leaf_run_id": leaf_id, "phase": "launched", "settlement": null,
    })
}

fn run_show_distinguishes_pull_supervisor_local_review_from_claimed_owner_review(fx: &Fixture) {
    let cfg = fx.work.join(".orbit/config.toml");
    fs::write(cfg, "[review]\ntiming = \"before_landing\"\n").unwrap();
    let (ws, at) = (fx.workspace_id(), chrono::Utc::now());
    let at_s = at.to_rfc3339();
    let (drain, rep_leaf, leg_leaf) = (
        "jrun-cli-pull-review-drain",
        "jrun-cli-pull-review-repair",
        "jrun-cli-pull-review-legacy",
    );
    let rev_in = |timing: &str, src: &str, crew: Option<&str>| {
        let mut review = json!({
            "contract_version": orbit_types::workflow::REVIEW_CONTRACT_VERSION,
            "policy_version": 1, "timing": timing, "timing_source": src, "crew_source": src,
            "budget": orbit_types::workflow::ReviewBudget::default(), "captured_at": at,
        });
        if let Some(crew) = crew {
            review["crew"] = json!(crew);
            review["required_validation_commands"] = json!([]);
        }
        json!({"review": review})
    };
    let claimed = "task_claimed_pr_pipeline";
    let runs = [
        (
            drain,
            PULL,
            rev_in("before-landing", "workspace", Some("sol")),
        ),
        (rep_leaf, claimed, rev_in("none", "claim", None)),
        (leg_leaf, claimed, json!({})),
    ];
    for (rid, job, input) in runs {
        fx.insert_running(rid, job, Some(&input));
    }
    let repair_body = json!({
        "repairs_claim_id": "claim-prev", "handoff_id": "handoff-prev",
        "owner_review_timing": "none",
        "candidate": {
            "repository": "owner/repository", "source_branch": "orbit/ORB-99999",
            "base_branch": "agent-main", "landing_branch": "agent-main",
            "base": {"commit": "1".repeat(40), "tree": "a".repeat(40)},
            "candidate": {"commit": "2".repeat(40), "tree": "b".repeat(40)},
            "delivery": {"kind": "pull_request", "number": 42},
        },
        "stop_evidence": "conflicts with base",
    });
    let db = fx.db();
    let adm_sql = "\
INSERT INTO local_pull_admissions \
VALUES (?1, 'fixture-owner', 'owner-workspace', 'fixture-host', ?2, ?3, ?4, ?5)";
    for (ids, repair) in [
        (("req-repair", "claim-repair", rep_leaf), Some(repair_body)),
        (("req-legacy", "claim-legacy", leg_leaf), None),
    ] {
        let rec = pull_admission_record(drain, &at_s, ids, repair).to_string();
        db.execute(adm_sql, params![ws, ids.0, ids.1, ids.2, rec])
            .unwrap();
    }
    let sup_txt =
        "Local review: before-landing (workspace policy, workspace; owner decides per claim)";
    let sup_layer =
        json!({"timing": "before-landing", "source": "workspace", "scope": "supervisor_local"});
    let (djson, dtext) = fx.show_pair(drain);
    contains_all(&dtext, &[sup_txt, "owner_review=none"]);
    assert_eq!(djson["run"]["review_layer"], sup_layer);
    assert_eq!(djson["claimed_leaves"][0]["owner_review_timing"], "none");

    let (rjson, rtext) = fx.show_pair(rep_leaf);
    let r_needles = [
        "Review: none (the owner's claim)",
        "repairs claim-prev",
        "owner_review=none",
    ];
    contains_all(&rtext, &r_needles);
    assert_eq!(
        rjson["run"]["review_layer"],
        json!({"timing": "none", "source": "claim"})
    );
    let c_want = json!({"owner_review_timing": "none", "repairs_claim_id": "claim-prev"});
    assert_fields(&rjson["pull_claim"], c_want);

    let (ljson, ltext) = fx.show_pair(leg_leaf);
    contains(&ltext, "Review: none (the owner's claim)");
    excludes(&ltext, "before-landing", "legacy owner-off claim");
    assert!(ljson["run"]["review_layer"].is_null());
    assert_eq!(ljson["pull_claim"]["owner_review_timing"], "none");
}

contract!(
    run_observation_contracts_0,
    successful_security_sweep_shows_filing_floor_source_and_excluded_alerts,
    shipped_security_job_uses_the_fixed_floor_unless_run_input_overrides_it,
    readiness_bootstrap_preserves_stale_runs_and_held_reservations,
    readiness_reports_total_and_notifies_only_when_backlog_is_truncated
);

contract!(
    readiness_selection_contract,
    readiness_repeated_task_ids_are_counted_once_before_limit
);

contract!(
    run_observation_contracts_1,
    job_replay_refuses_persisted_binding_input_with_single_spaced_guidance,
    job_replay_cli_reexecutes_deterministic_fixture_with_persisted_lineage,
    no_reconcile_run_reads_leave_stale_runs_and_reservations_unchanged,
    default_run_reads_still_reconcile_stale_runs,
    explicit_run_lookup_preserves_store_errors,
    run_events_select_resolved_steps_and_add_inherited_step_ids
);

#[test]
fn run_observation_contracts_2() {
    if !isolated_run_observation("run_observation::run_observation_contracts_2") {
        return;
    }
    run_rows(&[
        (
            stringify!(job_run_alias_produces_a_completed_trace_and_terminal_cancel_is_stable),
            job_run_alias_produces_a_completed_trace_and_terminal_cancel_is_stable,
        ),
        (
            stringify!(cancel_task_leaf_requeues_by_default_and_block_is_explicit),
            cancel_task_leaf_requeues_by_default_and_block_is_explicit,
        ),
        (
            stringify!(cancel_stops_a_run_on_a_replica_checkout),
            cancel_stops_a_run_on_a_replica_checkout,
        ),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (
            stringify!(cancelling_a_live_run_keeps_the_signalled_worker_exit_as_its_outcome),
            cancelling_a_live_run_keeps_the_signalled_worker_exit_as_its_outcome,
        ),
        (
            stringify!(replacement_drain_counts_and_reports_inherited_workers_until_they_finish),
            replacement_drain_counts_and_reports_inherited_workers_until_they_finish,
        ),
    ]);
}

contract!(
    run_observation_contracts_3,
    run_concurrency_updates_persisted_revision_and_refuses_stale_writes,
    run_extend_lengthens_a_live_drain_and_a_repeat_start_still_queues,
    a_drain_at_concurrency_twenty_runs_twenty_delivery_wrappers_at_once,
    run_concurrency_retunes_a_pull_drain_past_the_former_leaf_ceiling,
    readiness_uses_a_live_pull_drains_ceiling
);

contract!(
    run_observation_contracts_4,
    a_live_drains_recorded_throttle_reaches_readiness_run_show_and_ship,
    run_show_counts_local_deferred_tasks_once,
    run_show_names_the_tasks_a_pull_drains_owner_kept_off_this_host,
    run_show_reports_deferred_tasks_beyond_the_listed_ones
);

contract!(
    run_observation_contracts_5,
    run_show_names_the_pull_breaker,
    run_show_exposes_degraded_pull_pass_health,
    doctor_warns_when_the_replicas_gates_differ_from_the_owners,
    force_cancel_reports_unstopped_local_children_and_exits_one
);

#[test]
fn run_observation_contracts_6() {
    if !isolated_run_observation("run_observation::run_observation_contracts_6") {
        return;
    }
    run_rows(&[
        (
            stringify!(a_surface_reservation_reaches_readiness_and_drain_run_show),
            a_surface_reservation_reaches_readiness_and_drain_run_show,
        ),
        #[cfg(target_os = "linux")]
        (
            stringify!(run_show_marks_an_agent_blocked_on_a_stopped_descendant),
            run_show_marks_an_agent_blocked_on_a_stopped_descendant,
        ),
    ]);
}

contract!(
    run_observation_contracts_7,
    warnings_hold_findings_reach_run_show_and_readiness,
    run_show_distinguishes_pull_supervisor_local_review_from_claimed_owner_review,
    idle_stop_reports_the_recorded_drain_intent
);
