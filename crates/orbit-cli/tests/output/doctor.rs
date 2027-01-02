//! Doctor behavior through the CLI, with all Orbit state confined to disposable roots.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use orbit_config::{ConfigRoots, OperationLayerSource, ResolvedConfig};
use orbit_types::telemetry::incident::DOCTOR_FINDINGS_MESSAGE_PREFIX;
use rusqlite::Connection;
use serde_json::Value;
use std::ffi::OsStr;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use crate::git_repo::WorkCheckout;
use crate::output::doctor;
use crate::output::payload::{Block, CommandOutput, View};
use crate::output::render::detail_text;
use crate::output::wrap::display_width;

macro_rules! child_guard {
    ($name:ident) => {
        if crate::isolated_test::run_in_child(concat!("doctor::", stringify!($name))) {
            return;
        }
    };
}

const WARNING_MESSAGE: &str =
    "The index is outdated and must be refreshed before querying the latest workspace records.";

const ERROR_MESSAGE: &str = "The after-landing review consumer is stuck in \
    definition_changed and cannot accept new delivery candidates.";

const FIX: &str = "orbit auto-task recover delivery-code-review";

struct Cfg {
    global: PathBuf,
    ws: PathBuf,
}

impl Cfg {
    fn assert_backups(&self, global: &str, ws: &str) {
        assert_backup(self.global.parent().unwrap(), global);
        assert_backup(self.ws.parent().unwrap(), ws);
    }

    fn assert_settled(&self, fx: &Fx) -> Vec<Value> {
        let paths = [self.global.as_path(), self.ws.as_path()];
        let bytes: Vec<Vec<u8>> = paths.iter().map(|pt| fs::read(pt).unwrap()).collect();
        let baks: Vec<Vec<String>> = paths
            .iter()
            .map(|pt| backup_names(pt.parent().unwrap()))
            .collect();
        let again = fx.fix();
        expect_status(&again, "fix-retired-config-keys", "ok");
        for (pt, want) in paths.iter().zip(bytes) {
            assert_eq!(fs::read(pt).unwrap(), want, "{}", pt.display());
        }
        for (pt, want) in paths.iter().zip(baks) {
            let dr = pt.parent().unwrap();
            assert_eq!(backup_names(dr), want, "{}", dr.display());
        }
        again
    }
}

struct Fx(WorkCheckout);

impl Fx {
    fn new() -> Self {
        Self(WorkCheckout::new())
    }

    fn cmd(&self) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|nm| {
            cmd.env_remove(nm);
        });
        let stub = self.0.temp.path().join("provider-stubs");
        cmd.current_dir(&self.0.work)
            .env("HOME", &self.0.home)
            .env("USERPROFILE", &self.0.home)
            .env_remove("ORBIT_FORMAT")
            .env("PATH", prepend_path(&stub));
        cmd
    }

    fn global(&self) -> PathBuf {
        let dir = self.0.home.join(".orbit");
        mkdir(&dir);
        dir
    }

    fn ws(&self) -> PathBuf {
        self.0.work.join(".orbit")
    }

    /// Bare `doctor` never creates stores (STD-01 §R31); create them like any first command.
    fn settle(&self) {
        let gl = self.0.home.join(".orbit");
        if !gl.join("orbit.db").exists() || !gl.join("tasks/index.sqlite").exists() {
            let _ = self.cmd().args(["task", "list"]).output().expect("stores");
        }
    }

    fn run(&self, line: &str) -> Output {
        let args: Vec<&str> = line.split_whitespace().collect();
        if args.first() == Some(&"doctor") {
            self.settle();
        }
        self.cmd().args(args).output().expect("orbit command")
    }

    fn run_env(&self, envs: &[(&str, &OsStr)], line: &str) -> Output {
        let mut cmd = self.cmd();
        for (key, val) in envs {
            cmd.env(key, val);
        }
        cmd.args(line.split_whitespace()).output().expect("orbit")
    }

    fn ok(&self, line: &str) -> Output {
        let out = self.run(line);
        assert!(out.status.success(), "{line}: {out:?}");
        out
    }

    fn json(&self, line: &str) -> Value {
        parse_json(&self.ok(line), line)
    }

    fn root(&self, root: &Path, line: &str) -> Output {
        let mut cmd = self.cmd();
        cmd.arg("--root").arg(root).args(line.split_whitespace());
        cmd.output().expect("orbit --root")
    }

    fn root_ok(&self, root: &Path, line: &str) -> Output {
        let out = self.root(root, line);
        assert!(out.status.success(), "{line}: {out:?}");
        out
    }

    fn root_json(&self, root: &Path, line: &str) -> Value {
        parse_json(&self.root_ok(root, line), line)
    }

    fn init_root(&self, root: &Path, machine: &str, prefix: &str, in_home: bool) {
        let mut cmd = self.cmd();
        if in_home {
            cmd.current_dir(&self.0.home);
        }
        let args =
            format!("init --non-interactive --machine-name {machine} --task-prefix {prefix}");
        cmd.arg("--root").arg(root).args(args.split_whitespace());
        let out = cmd.output().expect("init");
        assert!(out.status.success(), "init {machine}: {out:?}");
    }

    fn doctor(&self, extra: &str) -> Output {
        self.run(&format!("doctor --json {extra}"))
    }

    fn rows(&self, extra: &str) -> Vec<Value> {
        rows(&self.doctor(extra))
    }

    fn status(&self, extra: &str, name: &str, want: &str) -> Value {
        expect_status(&self.rows(extra), name, want).clone()
    }

    fn fix(&self) -> Vec<Value> {
        self.rows("--fix-retired-config-keys")
    }

    fn cfg(&self, global_body: &str, ws_body: &str) -> Cfg {
        let global = self.global().join("config.toml");
        let ws = self.ws().join("config.toml");
        put(&global, global_body);
        put(&ws, ws_body);
        Cfg { global, ws }
    }
}

fn prepend_path(prefix: &Path) -> std::ffi::OsString {
    let mut entries = vec![prefix.to_path_buf()];
    if let Some(host) = std::env::var_os("PATH") {
        entries.extend(std::env::split_paths(&host));
    }
    std::env::join_paths(entries).expect("join PATH")
}

fn db(path: &Path) -> Connection {
    Connection::open(path).expect("open sqlite")
}

fn parse_json(out: &Output, label: &str) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|err| panic!("{label}: {err}; {out:?}"))
}

fn rows(out: &Output) -> Vec<Value> {
    let doc = parse_json(out, "doctor JSON");
    let arr = doc.as_array().or_else(|| doc["checks"].as_array());
    arr.expect("doctor JSON checks not array").clone()
}

fn row<'a>(diags: &'a [Value], name: &str) -> &'a Value {
    let found = diags.iter().find(|en| en["check"] == name);
    found.unwrap_or_else(|| panic!("missing {name}: {diags:?}"))
}

fn expect_status<'a>(diags: &'a [Value], name: &str, want: &str) -> &'a Value {
    let en = row(diags, name);
    assert_eq!(en["status"], want, "{name}: {en}");
    en
}

fn read_toml(path: &Path) -> toml::Value {
    toml::from_str(&read_str(path)).expect("config TOML")
}

fn mentions(en: &Value, key: &str, file: &Path) -> bool {
    let (msg, shown) = (en["message"].as_str(), file.display().to_string());
    msg.is_some_and(|ms| ms.contains(key) && ms.contains(&shown))
}

fn backup_names(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for en in fs::read_dir(dir).expect("config dir") {
        let nm = en
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        if nm.starts_with("config.toml.bak") {
            names.push(nm);
        }
    }
    names.sort();
    names
}

fn assert_backup(dir: &Path, original: &str) {
    assert_eq!(backup_names(dir), vec!["config.toml.bak".to_string()]);
    expect_file(&dir.join("config.toml.bak"), original);
}

fn msg_has(en: &Value, needle: &str) {
    let ok = en["message"].as_str().is_some_and(|ms| ms.contains(needle));
    assert!(ok, "{en}: missing {needle}");
}

fn fix_has(en: &Value, needle: &str) {
    let rem = en["remediation"].as_str();
    assert!(rem.is_some_and(|ms| ms.contains(needle)), "{en}: {needle}");
}

/// A record the stderr subscriber writes: `<timestamp> <LEVEL> <target>: <message>`.
fn is_tracing_record(ln: &str) -> bool {
    let mut words = ln.split_whitespace();
    match (words.next(), words.next()) {
        (Some(stamp), Some(level)) => {
            stamp.starts_with(|ch: char| ch.is_ascii_digit())
                && stamp.contains('T')
                && matches!(level, "TRACE" | "DEBUG" | "INFO" | "WARN" | "ERROR")
        }
        _ => false,
    }
}

/// Machine modes may carry only tracing records on stderr: an advisory lock record can land
/// there on a slow runner, but no summary or other doctor text may.
fn only_tracing_records(se: &str) -> bool {
    se.lines().all(is_tracing_record)
}

fn combined(out: &Output) -> String {
    let (so, se) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    format!("{so}{se}")
}

fn has(hay: &str, needle: &str) {
    assert!(hay.contains(needle), "{hay}: missing {needle}");
}

fn lacks(hay: &str, needle: &str) {
    assert!(!hay.contains(needle), "{hay}: unexpected {needle}");
}

fn read_str(path: &Path) -> String {
    fs::read_to_string(path).expect("read fixture file")
}

fn mkdir(path: &Path) {
    fs::create_dir_all(path).expect("create fixture dir");
}

fn put(path: &Path, contents: &str) {
    fs::write(path, contents).expect("write fixture file");
}

fn expect_file(path: &Path, contents: &str) {
    assert_eq!(read_str(path), contents, "{}", path.display());
}

fn utf8(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).expect("UTF-8 output")
}

#[cfg(unix)]
fn expect_mode(path: &Path, mode: u32) {
    let actual = fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(actual, mode, "{}", path.display());
}

#[cfg(unix)]
fn expect_link(lp: &Path, tg: &Path) {
    assert_eq!(fs::read_link(lp).unwrap(), tg, "{}", lp.display());
}

#[cfg(unix)]
fn link(target: &Path, path: &Path) {
    std::os::unix::fs::symlink(target, path).expect("create link");
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set mode");
}

/// Admission receipts: expose storage and compaction without broad checks.
#[test]
fn doctor_admission_receipts_reports_storage_and_compacts() {
    child_guard!(doctor_admission_receipts_reports_storage_and_compacts);
    let fx = Fx::new();
    fx.ok("workspace init --name receipt-maintenance");
    for extra in ["", "--compact"] {
        let out = fx.run_env(&[], &format!("doctor admission-receipts --json {extra}"));
        assert!(out.status.success(), "{extra}: {out:?}");
        let doc = parse_json(&out, "receipt JSON");
        let st = &doc["storage"];
        assert_eq!(doc["compacted_receipts"], 0, "{extra}: {doc}");
        assert_eq!(st["full_receipts"]["count"], 0, "{extra}: {doc}");
        assert_eq!(
            st["tombstones"]["logical_payload_bytes"], 0,
            "{extra}: {doc}"
        );
        assert_eq!(st["claim_mutation_receipts"]["count"], 0, "{extra}: {doc}");
    }
}

/// STD-01 §R31: bare `doctor` observes the registry without creating/migrating it,
/// and classifies remedies independently of phrases in the registry path.
#[test]
fn bare_doctor_startup_observes_registry_independently_of_path() {
    child_guard!(bare_doctor_startup_observes_registry_independently_of_path);
    let ledger = |pt: &Path| -> Vec<String> {
        let conn = db(pt);
        let sql = "SELECT key FROM schema_meta WHERE key LIKE 'migration.%' ORDER BY key";
        let mut stmt = conn.prepare(sql).expect("prepare");
        let it = stmt.query_map([], |en| en.get(0)).expect("query");
        it.collect::<Result<_, _>>().expect("ledger rows")
    };
    let bare = |fx: &Fx, root: Option<&Path>| match root {
        Some(rp) => fx.root(rp, "doctor --json"),
        None => fx.run_env(&[], "doctor --json"),
    };
    for (case, phrase) in [("default-root", false), ("phrase-path", true)] {
        let fx = Fx::new();
        let custom = fx.0.temp.path().join("the database is read-only/.orbit");
        let root = phrase.then_some(custom.as_path());
        if let Some(rp) = root {
            fx.init_root(rp, "phrase-path", "PP", false);
            fx.root_ok(rp, "task list");
        } else {
            fx.ok("workspace init --name doctor-startup");
            fx.ok("task list");
        }
        let tasks = root
            .map_or_else(|| fx.global(), Path::to_path_buf)
            .join("tasks");
        let reg = tasks.join("index.sqlite");
        let applied = ledger(&reg);
        assert!(applied.len() > 1, "{case}: {applied:?}");
        let del = "DELETE FROM schema_meta WHERE key = ?1";
        db(&reg)
            .execute(del, [applied.last().unwrap()])
            .expect("downgrade");
        let lagging = ledger(&reg);
        assert_eq!(lagging.len(), applied.len() - 1, "{case}");
        let out = bare(&fx, root);
        let report = rows(&out);
        assert!(
            !report
                .iter()
                .any(|row| row["check"] == "runtime" && row["status"] == "error"),
            "{case}: {report:?}"
        );
        let warned = combined(&out);
        has(&warned, "task registry migration is pending");
        has(&warned, "orbit migrate --confirm");
        assert_eq!(ledger(&reg), lagging, "{case}: must not migrate");
        if !phrase {
            let marker = fx.ws().join("state/layout.version");
            assert!(marker.is_file(), "layout marker");
            put(&marker, "0\n");
            let _ = bare(&fx, None);
            assert_eq!(read_str(&marker).trim(), "0", "layout untouched");
        }
        // The pre-ledger shape no read-only open can use.
        db(&reg)
            .execute_batch(
                "DROP TABLE schema_meta; DROP TABLE task_action_keys; PRAGMA user_version = 5",
            )
            .expect("pre-ledger registry");
        let parsed = rows(&bare(&fx, root));
        let rt = expect_status(&parsed, "runtime", "error");
        msg_has(rt, "requires writable additive setup");
        fix_has(rt, "orbit migrate --confirm");
        for nm in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
            drop(fs::remove_file(tasks.join(nm)));
        }
        if !phrase {
            has(&combined(&bare(&fx, None)), "orbit task list");
            assert!(!reg.exists(), "must not create registry");
        }
        let vers: &[(&str, u32)] = if phrase {
            &[("phrase-v9", 9)]
        } else {
            &[("v9-unsupported", 9), ("unrecognized-v6", 6)]
        };
        for &(label, ver) in vers {
            db(&reg)
                .execute_batch(&format!("PRAGMA user_version = {ver}"))
                .unwrap();
            let out = bare(&fx, root);
            let rep = combined(&out);
            assert!(!out.status.success(), "{label}: {rep}");
            has(&rep, "Upgrade the selected Orbit executable");
            lacks(&rep, "orbit task list");
        }
        if !phrase {
            let ver: i64 = db(&reg)
                .query_row("PRAGMA user_version", [], |en| en.get(0))
                .unwrap();
            assert_eq!(ver, 6, "registry left untouched");
        }
    }
}

/// An absent store file is first-time setup: the runtime row's remedy names
/// `orbit task list`, the step that creates it, and never the registry migration.
#[test]
fn bare_doctor_names_first_time_setup_for_an_absent_store() {
    child_guard!(bare_doctor_names_first_time_setup_for_an_absent_store);
    let cases: [(&str, &str, [&str; 2]); 2] = [
        ("host-store", "orbit.db", ["orbit.db-wal", "orbit.db-shm"]),
        (
            "task-registry",
            "tasks/index.sqlite",
            ["tasks/index.sqlite-wal", "tasks/index.sqlite-shm"],
        ),
    ];
    for (case, store, sidecars) in cases {
        let fx = Fx::new();
        fx.ok("workspace init --name first-time-setup");
        fx.ok("task list");
        let global = fx.global();
        for nm in std::iter::once(store).chain(sidecars) {
            drop(fs::remove_file(global.join(nm)));
        }
        let parsed = rows(&fx.run_env(&[], "doctor --json"));
        let rt = expect_status(&parsed, "runtime", "error");
        let remedy = rt["remediation"].as_str().unwrap_or_default();
        assert!(remedy.contains("orbit task list"), "{case}: {rt}");
        assert!(!remedy.contains("migrate"), "{case}: {rt}");
    }
}

/// ORB-16351: `clock-unit: ok` requires an enabled, active systemd timer.
#[cfg(target_os = "linux")]
#[test]
fn doctor_clock_unit_requires_an_enabled_active_systemd_timer() {
    child_guard!(doctor_clock_unit_requires_an_enabled_active_systemd_timer);
    let script = "#!/bin/sh\nmode=${ORBIT_TEST_CLOCK_MANAGER:-enabled}\n\
        case \" $* \" in *\" is-enabled \"*) if [ \"$mode\" = \"disabled\" ]; then \
        echo disabled; exit 1; fi; echo enabled; exit 0;; esac\n\
        for arg in \"$@\"; do case \"$arg\" in orbit-sweep.timer) \
        if [ \"$mode\" = \"disabled\" ] || [ \"$mode\" = \"inactive\" ]; then \
        printf '%s\\n' LoadState=loaded ActiveState=inactive; else \
        printf '%s\\n' LoadState=loaded ActiveState=active \
        'NextElapseUSecRealtime=Mon 2026-10-19 12:00:00 UTC' NextElapseUSecMonotonic=1000000; \
        fi; exit 0;; orbit-sweep.service) printf '%s\\n' ActiveState=inactive Result=success \
        TimeoutStartUSec=10min KillMode=mixed; exit 0;; esac; done\nexit 0\n";
    let exe = env!("CARGO_BIN_EXE_orbit")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let unit = format!(
        "[Service]\nType=oneshot\nTimeoutStartSec=10min\nKillMode=mixed\n\
         ExecStart=\"{exe}\" clock tick\n"
    );
    for mode in ["disabled", "inactive", "enabled"] {
        let fx = Fx::new();
        let udir = fx.0.home.join(".config/systemd/user");
        mkdir(&udir);
        put(&udir.join("orbit-sweep.service"), &unit);
        fx.settle();
        let bin = fx.0.temp.path().join("bin");
        mkdir(&bin);
        let ctl = bin.join("systemctl");
        put(&ctl, script);
        set_mode(&ctl, 0o755);
        let pval = prepend_path(&bin);
        let envs = [
            ("PATH", pval.as_os_str()),
            ("ORBIT_TEST_CLOCK_MANAGER", OsStr::new(mode)),
        ];
        let parsed = rows(&fx.run_env(&envs, "doctor --json"));
        let clock = row(&parsed, "clock-unit");
        if mode == "enabled" {
            assert_eq!(clock["status"], "ok", "{mode}: {clock}");
        } else {
            assert_ne!(clock["status"], "ok", "{mode}: {clock}");
            msg_has(clock, "orbit clock enable");
        }
    }
}

#[cfg(unix)]
#[test]
fn doctor_warns_about_selected_root_skill_links_without_changing_discovery_entries() {
    let fx = Fx::new();
    let base = fx.0.temp.path().join("selected");
    let (global, live) = (base.join(".orbit"), base.join("live-skill"));
    mkdir(&live);
    put(&live.join("SKILL.md"), "live skill bytes");
    let roots = [base.join(".agents/skills"), base.join(".claude/skills")];
    for root in &roots {
        mkdir(&root.join("regular-skill"));
        put(&root.join("regular-skill/notes.txt"), "operator bytes");
        link(&live, &root.join("live-skill"));
        // Only immediate discovery links are in scope; nested content is operator-owned.
        let miss = base.join("missing-nested");
        link(&miss, &root.join("regular-skill/nested"));
    }
    let home_link = fx.0.home.join(".claude/skills/unselected-skill");
    mkdir(home_link.parent().unwrap());
    let home_tg = fx.0.home.join("missing-skill");
    link(&home_tg, &home_link);
    let invoke = |line: &str| {
        if line.starts_with("doctor") {
            let _ = fx.root(&global, "task list");
        }
        fx.root(&global, line)
    };
    fx.init_root(&global, "doctor-fixture", "DF", false);
    expect_status(&rows(&invoke("doctor --json")), "artifacts-skills", "ok");
    let p0 = (roots[0].join("leaked-skill"), base.join("missing-skill"));
    let p1 = (
        roots[1].join("leaked-skill"),
        PathBuf::from("../../missing-skill"),
    );
    let pairs = [p0, p1];
    for (lp, tg) in &pairs {
        link(tg, lp);
    }
    let plain = utf8(invoke("doctor --all --format plain").stdout);
    let is_sk = |ln: &&str| ln.starts_with("artifacts-skills\t");
    let line = plain.lines().find(is_sk).unwrap();
    assert_eq!(line.split('\t').nth(1), Some("warning"), "{line}");
    let diags = rows(&invoke("doctor --json"));
    let warn = expect_status(&diags, "artifacts-skills", "warning");
    let msg = warn["message"].as_str().expect("skills warning message");
    let fix = warn["remediation"].as_str().expect("manual fix-it");
    assert!(!fix.is_empty() && fix.lines().count() == 1, "{fix}");
    has(line, msg);
    has(line, fix);
    for (lp, tg) in &pairs {
        let shown = lp.display().to_string();
        has(line, &shown);
        has(msg, &shown);
        has(fix, &shown);
        let sym = fs::symlink_metadata(lp).unwrap().file_type().is_symlink();
        assert!(sym, "preserve links: {lp:?}");
        expect_link(lp, tg);
    }
    for root in &roots {
        expect_link(&root.join("live-skill"), &live);
        assert!(root.join("regular-skill").is_dir());
        expect_file(&root.join("regular-skill/notes.txt"), "operator bytes");
        let miss = base.join("missing-nested");
        expect_link(&root.join("regular-skill/nested"), &miss);
    }
    expect_file(&live.join("SKILL.md"), "live skill bytes");
    expect_link(&home_link, &home_tg);
    for (lp, _) in &pairs {
        fs::remove_file(lp).expect("remove dangling link");
    }
    expect_status(&rows(&invoke("doctor --json")), "artifacts-skills", "ok");
    let healthy = utf8(invoke("doctor --all --format plain").stdout);
    let ok_ln = healthy
        .lines()
        .any(|ln| ln.starts_with("artifacts-skills\tok\t"));
    assert!(ok_ln, "{healthy}");
}

#[test]
fn doctor_unknown_check_suggests_listing_valid_checks() {
    child_guard!(doctor_unknown_check_suggests_listing_valid_checks);
    let fx = Fx::new();
    fx.ok("workspace init --name doctor-check-recovery");
    let listed = rows(&fx.ok("doctor --json"));
    let db_row = row(&listed, "database");
    let sel = fx.json("doctor --check database --json");
    for field in ["check", "status", "message", "remediation"] {
        assert_eq!(sel[field], db_row[field], "{field}");
    }
    let text = fx.run("doctor --check missing-check");
    assert_eq!(text.status.code(), Some(1), "{text:?}");
    let se = String::from_utf8_lossy(&text.stderr);
    has(&se, "invalid input");
    has(&se, "missing-check");
    has(&se, "orbit doctor --json");
    let json = fx.run("doctor --check missing-check --json");
    assert_eq!(json.status.code(), Some(1), "{json:?}");
    assert!(json.stdout.is_empty(), "{json:?}");
    let err: Value = serde_json::from_slice(&json.stderr).expect("JSON error");
    assert_eq!(err["code"], "invalid_input", "{err}");
    let emsg = err["error"].as_str().expect("error message");
    has(emsg, "missing-check");
    has(emsg, "orbit doctor --json");
}

#[test]
fn search_index_doctor_checks_local_coverage_on_owner_and_replica() {
    child_guard!(search_index_doctor_checks_local_coverage_on_owner_and_replica);
    let scratch = std::env::var_os("HOME").expect("isolated test home");
    let owner = Fx(WorkCheckout::new_in(scratch.as_ref()));
    let replica = Fx(WorkCheckout::new_in(scratch.as_ref()));
    for (fx, name) in [(&owner, "coverage-owner"), (&replica, "coverage-replica")] {
        fx.init_root(&fx.ws(), name, "DC", true);
    }
    let coverage = |fx: &Fx| {
        fx.root_ok(&fx.ws(), "task list");
        fx.root_json(&fx.ws(), "doctor --check search-index --json")
    };
    let rebuild = |fx: &Fx| fx.root_json(&fx.ws(), "search reindex --json");
    let root_with = |fx: &Fx, head: &str, arg: &str, tail: &str| {
        let mut cmd = fx.cmd();
        cmd.arg("--root")
            .arg(fx.ws())
            .args(head.split_whitespace())
            .arg(arg);
        let out = cmd.args(tail.split_whitespace()).output().expect("cmd");
        assert!(out.status.success(), "{head} {arg}: {out:?}");
        parse_json(&out, head)
    };
    owner.root_ok(&owner.ws(), "workspace init --name coverage");
    let reg = owner.root_json(&owner.ws(), "workspace show --json");
    let owner_id = reg["workspace"]["owner_machine_id"].as_str().unwrap();
    let task = root_with(
        &owner,
        "task add --title",
        "Coverage marker",
        "--complexity low --json",
    );
    let idx = owner.ws().join("state/semantic.db");
    fs::rename(&idx, idx.with_extension("old")).expect("set aside index");
    let missing = coverage(&owner);
    assert_eq!(missing["status"], "warning", "{missing}");
    msg_has(&missing, "0 indexed tasks / 1 stored tasks");
    fix_has(&missing, "orbit search reindex");
    assert_eq!(rebuild(&owner)["tasks"], 1);
    assert_eq!(coverage(&owner)["status"], "ok");
    let found = root_with(&owner, "search", "Coverage marker", "--kind task --json");
    assert_eq!(found["results"][0]["id"], task["id"]);
    let rep_init = format!("workspace init --name coverage --role replica --owner {owner_id}");
    replica.root_ok(&replica.ws(), &rep_init);
    let (ot, rt) = (owner.ws().join("tasks"), replica.ws().join("tasks"));
    let part = "workspaces/ws_coverage";
    let tid = task["id"].as_str().unwrap();
    mkdir(&rt.join(part));
    fs::rename(ot.join(part).join(tid), rt.join(part).join(tid)).unwrap();
    fs::copy(ot.join("index.sqlite"), rt.join("index.sqlite")).unwrap();
    assert_eq!(rebuild(&replica)["tasks"], 1);
    let rebuilt = coverage(&replica);
    assert_eq!(rebuilt["status"], "ok", "{rebuilt}");
    msg_has(&rebuilt, "1 indexed tasks / 1 stored tasks");
    assert!(rebuilt["remediation"].is_null(), "{rebuilt}");
    let listed = replica.root_json(&replica.ws(), "task list --json");
    assert_eq!(listed, serde_json::json!([]));
}

/// Initialize a workspace under `<checkout>/.orbit` with no tasks and check `search-index`.
fn check_fresh_search_index(name: &str, prepare: impl FnOnce(&Path)) -> (Fx, PathBuf, Value) {
    let fx = Fx::new();
    let root = fx.ws();
    fx.init_root(&root, name, "FRS", true);
    fx.root_ok(&root, &format!("workspace init --name {name}"));
    let idx = root.join("state/semantic.db");
    prepare(&idx);
    let diag = fx.root_json(&root, "doctor --check search-index --json");
    (fx, idx, diag)
}

#[test]
fn search_index_doctor_handles_fresh_workspace_states() {
    child_guard!(search_index_doctor_handles_fresh_workspace_states);
    let (_fresh, idx, diag) = check_fresh_search_index("fresh-index", |pt| {
        assert!(!pt.exists(), "before-any-task: no index yet");
    });
    assert_eq!(diag["status"], "ok", "before-any-task: {diag}");
    assert!(!idx.exists(), "before-any-task: does not create index");
    #[cfg(unix)]
    {
        let (_loop_fx, _, ldiag) = check_fresh_search_index("looping-index", |pt| {
            link(Path::new("semantic.db"), pt);
        });
        assert_eq!(ldiag["status"], "warning", "symlink-loop: {ldiag}");
        msg_has(&ldiag, "cannot read search index");
    }
}

#[cfg(unix)]
#[test]
fn search_index_doctor_warns_when_a_fresh_index_file_is_unreadable() {
    child_guard!(search_index_doctor_warns_when_a_fresh_index_file_is_unreadable);
    // Root reads through any mode bits, so an access refusal needs an ordinary user.
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        #[allow(
            clippy::print_stderr,
            reason = "the test gate must see when this host runs as root and the case is skipped"
        )]
        {
            eprintln!("SKIP: unreadable-index check requires a non-root user");
        }
        return;
    }
    let (_fx, _, diag) = check_fresh_search_index("unreadable-index", |pt| {
        put(pt, "");
        set_mode(pt, 0o000);
    });
    assert_eq!(diag["status"], "warning", "{diag}");
    msg_has(&diag, "orbit search reindex");
}

#[test]
fn default_doctor_checks_schema_and_deep_detects_corrupt_data() {
    child_guard!(default_doctor_checks_schema_and_deep_detects_corrupt_data);
    let fx = Fx::new();
    fx.status("", "database", "ok");
    // Corrupt an unrelated B-tree page, leaving the header/schema ledger readable.
    let db_path = fx.0.home.join(".orbit/orbit.db");
    let offset = {
        let conn = db(&db_path);
        let sql = "CREATE TABLE doctor_probe(value TEXT); \
            INSERT INTO doctor_probe VALUES('data'); PRAGMA wal_checkpoint(TRUNCATE);";
        conn.execute_batch(sql).expect("fixture data page");
        let qry = "SELECT rootpage FROM sqlite_master WHERE name = 'doctor_probe'";
        let page: u64 = conn.query_row(qry, [], |en| en.get(0)).expect("root page");
        let size: u64 = conn
            .query_row("PRAGMA page_size", [], |en| en.get(0))
            .expect("size");
        (page - 1) * size
    };
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(&db_path)
        .expect("DB");
    file.seek(SeekFrom::Start(offset)).expect("offset");
    file.write_all(&[0]).expect("corrupt page");
    let cheap = fx.rows("");
    expect_status(&cheap, "database", "ok");
    let fail_code = |out: &Output| assert_eq!(out.status.code(), Some(1), "{out:?}");
    let deep = fx.doctor("--deep");
    fail_code(&deep);
    let deep_rows = rows(&deep);
    let failed = expect_status(&deep_rows, "database", "error");
    let selected = fx.run("doctor --deep --check database --json");
    fail_code(&selected);
    let sel = parse_json(&selected, "single check JSON");
    assert_eq!(sel["message"], failed["message"]);
    assert_eq!(sel["remediation"], failed["remediation"]);
    let detail = fx.run("doctor --deep --check database");
    fail_code(&detail);
    has(
        &String::from_utf8_lossy(&detail.stdout),
        failed["message"].as_str().unwrap(),
    );
    for diags in [&cheap, &deep_rows] {
        assert!(!diags.is_empty());
        for diag in diags {
            assert!(
                diag["duration_ms"].as_u64().is_some(),
                "duration_ms: {diag}"
            );
        }
    }
    let events = fx.json("audit list --limit 50 --json");
    let arr = events.as_array().expect("audit array");
    let audit = arr
        .iter()
        .find(|ev| ev["command"] == "doctor" && ev["exit_code"] == 1)
        .unwrap();
    let emsg = audit["error_message"].as_str().unwrap_or_default();
    let tail = emsg
        .strip_prefix(DOCTOR_FINDINGS_MESSAGE_PREFIX)
        .unwrap_or("");
    let inner = tail
        .split_once('(')
        .and_then(|(_, rs)| rs.split_once(')'))
        .map_or("", |pr| pr.0);
    assert!(
        inner.split(", ").any(|nm| nm == "database"),
        "audit: {audit}"
    );
    let settled = fx.rows("--deep");
    let table = fx.run("doctor --all --deep --format table");
    fail_code(&table);
    let tout = utf8(table.stdout);
    let (_, findings) = tout.split_once("Findings:").expect("CLI findings");
    for diag in settled
        .iter()
        .filter(|en| en["status"] != "ok" && en["status"] != "info")
    {
        has(findings, diag["check"].as_str().unwrap());
        if let Some(fix) = diag["remediation"].as_str() {
            has(findings, &format!("Fix: {fix}"));
        }
    }
    let db_line = |cmd: &str| {
        let txt = utf8(fx.run(cmd).stdout);
        txt.lines()
            .find(|ln| ln.starts_with("database\t"))
            .unwrap()
            .to_string()
    };
    let (piped, plain) = (
        db_line("doctor --all --deep"),
        db_line("doctor --all --deep --format plain"),
    );
    assert_eq!(piped, plain);
}

#[cfg(unix)]
#[test]
fn permission_remediation_repairs_legacy_state_and_preserves_excluded_trees() {
    let fx = Fx::new();
    fx.doctor("");
    let (gl, ws) = (fx.0.home.join(".orbit"), fx.ws());
    let wide = gl.join("tasks/workspaces/wide");
    for idx in 0..80 {
        mkdir(&wide.join(format!("ORB-{idx:05}")));
    }
    let mut legacy = vec![gl.clone(), ws.clone(), wide.join("ORB-00003/artifacts")];
    legacy.push(wide.join("ORB-00077/artifacts/files"));
    let gl_l = "tasks tasks/workspaces/legacy/artifacts/files/validation/claim-legacy \
        state/logs/legacy frictions/legacy";
    legacy.extend(gl_l.split_whitespace().map(|rel| gl.join(rel)));
    let ws_l = "tasks/legacy state/legacy frictions/legacy";
    legacy.extend(ws_l.split_whitespace().map(|rel| ws.join(rel)));
    let mut excluded = vec![wide.join("ORB-00040/target")];
    let gl_e = "state/worktrees state/worktrees/run/nested tasks/target tasks/target/nested";
    excluded.extend(gl_e.split_whitespace().map(|rel| gl.join(rel)));
    let ws_e = "state/worktrees state/worktrees/run/nested \
        state/legacy/target state/legacy/target/nested";
    excluded.extend(ws_e.split_whitespace().map(|rel| ws.join(rel)));
    excluded.push(fx.0.temp.path().join("outside"));
    for (list, mode) in [(&legacy, 0o775), (&excluded, 0o777)] {
        for pt in list {
            mkdir(pt);
            set_mode(pt, mode);
        }
    }
    let cache = gl.join("cache");
    if cache.exists() {
        fs::rename(&cache, fx.0.temp.path().join("retained-cache")).expect("retain");
    }
    link(excluded.last().unwrap(), &cache);
    link(excluded.last().unwrap(), &gl.join("state/linked"));
    let file = gl.join("state/legacy-file");
    put(&file, "retained");
    set_mode(&file, 0o666);
    let warn = fx.status("", "state-directory-permissions", "warning");
    let rem = warn["remediation"].as_str().expect("remediation");
    let raw_cmd = rem.split('`').nth(1).unwrap();
    let cmd = raw_cmd.strip_prefix("orbit ").unwrap();
    let after = rows(&fx.run(&format!("{cmd} --json")));
    expect_status(&after, "fix-state-directory-permissions", "ok");
    expect_status(&after, "state-directory-permissions", "ok");
    for (list, mode) in [(&legacy, 0o700), (&excluded, 0o777)] {
        for pt in list {
            expect_mode(pt, mode);
        }
    }
    expect_mode(&file, 0o666);
    expect_file(&file, "retained");
    let repeated = fx.rows("--fix-state-directory-permissions");
    expect_status(&repeated, "state-directory-permissions", "ok");
    expect_status(&repeated, "fix-state-directory-permissions", "ok");
    for pt in &excluded {
        expect_mode(pt, 0o777);
    }
}

/// Manual performance fixture: 1 GiB SQLite table and 50k directories; keep out of routine CI.
#[test]
#[ignore = "large doctor performance fixture; run with --ignored --nocapture"]
fn default_doctor_large_store_and_worktrees_under_five_seconds() {
    child_guard!(default_doctor_large_store_and_worktrees_under_five_seconds);
    let fx = Fx::new();
    fx.status("", "database", "ok");
    let db_path = fx.0.home.join(".orbit/orbit.db");
    let ins = "INSERT INTO doctor_large VALUES(zeroblob(268435456)); ".repeat(4);
    let sql = format!(
        "PRAGMA synchronous=OFF; PRAGMA wal_autocheckpoint=0; \
         CREATE TABLE doctor_large(value BLOB); BEGIN; {ins} COMMIT; \
         PRAGMA wal_checkpoint(TRUNCATE);"
    );
    db(&db_path).execute_batch(&sql).expect("1 GiB DB");
    let bytes = fs::metadata(&db_path).expect("database size").len();
    assert!(bytes >= 1 << 30, "{bytes}");
    #[cfg(unix)]
    for root in [fx.0.home.join(".orbit"), fx.ws()] {
        restrict_fixture_directories(&root);
    }
    let wts = fx.ws().join("state/worktrees");
    let tgt = wts.join("run/target");
    for idx in 0..50_000 {
        let pt = if idx < 10_000 {
            tgt.join(idx.to_string())
        } else {
            wts.join(format!("checkout-{idx}"))
        };
        mkdir(&pt);
        #[cfg(unix)]
        set_mode(&pt, 0o777);
    }
    #[cfg(unix)]
    for dir in [&fx.ws().join("state"), &wts, &wts.join("run")] {
        set_mode(dir, 0o700);
    }
    fx.ok("config set review.timing off");
    let start = Instant::now();
    let diags = fx.rows("");
    let elapsed = start.elapsed();
    expect_status(&diags, "database", "ok");
    expect_status(&diags, "state-directory-permissions", "ok");
    if let Some(scratch) = std::env::var_os("ORBIT_SCRATCH_DIR") {
        let rep = serde_json::json!({
            "database_bytes": bytes, "worktree_directories": 50000,
            "target_directories": 10000, "elapsed_ms": elapsed.as_millis(), "checks": diags
        });
        let out = PathBuf::from(scratch).join("doctor-performance.json");
        fs::write(out, serde_json::to_vec_pretty(&rep).unwrap()).expect("benchmark");
    }
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
}

#[cfg(unix)]
fn restrict_fixture_directories(path: &Path) {
    set_mode(path, 0o700);
    for entry in fs::read_dir(path).expect("fixture children") {
        let entry = entry.expect("fixture entry");
        if entry.file_type().expect("type").is_dir() {
            restrict_fixture_directories(&entry.path());
        }
    }
}

fn render_fixture(case: &str) -> (String, String) {
    let logs = tempfile::tempdir_in(test_env::canonical_temp_dir()).expect("logs");
    let mut cmd = std::process::Command::new(std::env::current_exe().expect("exe"));
    let name = "doctor::render_fixture_child";
    cmd.args(["--exact", name, "--nocapture"])
        .env("ORBIT_DOCTOR_RENDER_CASE", case);
    let out = test_env::run_child_test(&mut cmd, name, logs.path());
    test_env::assert_child_test_passed(name, out.status, &out.stdout, &out.stderr);
    let cut = |raw: Vec<u8>, st: &str, en: &str| {
        let txt = utf8(raw);
        let (_, tail) = txt.split_once(st).expect(st);
        tail.split_once(en).expect(en).0.to_string()
    };
    let so = cut(out.stdout, "BEGIN_DOCTOR\n", "END_DOCTOR");
    let se = cut(out.stderr, "BEGIN_DOCTOR_STDERR\n", "END_DOCTOR_STDERR\n");
    (so, se)
}

#[test]
fn render_fixture_child() {
    use crate::output::common::render;
    use crate::output::payload::{Block, Payload};
    use crate::output::sink::{FormatArg, OutputSink, SinkEnv};
    use crate::output::table::{Column, Table};
    use orbit_core::app::doctor::{WorkspaceDoctorResult, WorkspaceDoctorStatus as Status};

    let Ok(case) = std::env::var("ORBIT_DOCTOR_RENDER_CASE") else {
        return;
    };
    let ok = case == "ok";
    let make = |ck: &str, st: Status, msg: &str, fix: Option<&str>| WorkspaceDoctorResult {
        check_name: ck.into(),
        status: if ok { Status::Ok } else { st },
        message: msg.into(),
        remediation: (!ok).then_some(fix).flatten().map(Into::into),
        call: None,
        duration_ms: 0,
    };
    let entries = vec![
        make(
            "index",
            Status::Warning,
            WARNING_MESSAGE,
            Some("orbit index refresh"),
        ),
        make("database", Status::Ok, "Database is healthy", None),
        make("review", Status::Error, ERROR_MESSAGE, Some(FIX)),
    ];
    let c1 = Column::new("CHECK").fixed();
    let c2 = Column::new("STATUS").fixed();
    let mut table = Table::new(vec![c1, c2, Column::new("DETAILS")]);
    for en in &entries {
        let st = match en.status {
            Status::Ok => "OK",
            Status::Warning => "WARN",
            Status::Error => "ERROR",
            Status::Skipped => "SKIP",
            Status::Info => "INFO",
        };
        let det = en.remediation.as_ref().map_or_else(
            || en.message.clone(),
            |fx| format!("{} | Action: {fx}", en.message),
        );
        let cells = [en.check_name.as_str(), st, det.as_str()];
        table.add_row(cells.to_vec());
    }
    let jrows = entries
        .iter()
        .map(orbit_core::app::doctor::doctor_row_json)
        .collect();
    let (mode, width) = match case.as_str() {
        "plain" => (FormatArg::Plain, "48"),
        "json" => (FormatArg::Json, "48"),
        "wide" => (FormatArg::Table, "240"),
        "narrow" => (FormatArg::Table, "32"),
        _ => (FormatArg::Table, "48"),
    };
    let env = SinkEnv {
        columns: Some(width.into()),
        no_color: (case != "plain").then(|| "1".into()),
        ..SinkEnv::default()
    };
    let sink = OutputSink::resolve(true, &env, None, Some(mode), false);
    if case == "plain" {
        assert!(!sink.color_allowed(), "explicit plain must disable styling");
    }
    writeln!(std::io::stdout(), "BEGIN_DOCTOR").expect("start");
    writeln!(std::io::stderr(), "BEGIN_DOCTOR_STDERR").expect("stderr start");
    let blocks = vec![Block::table(table), doctor::findings_block(entries)];
    let payload = Payload::blocks(Value::Array(jrows), blocks).into();
    render::emit(payload, &sink, &mut || {}).expect("emit");
    writeln!(std::io::stderr(), "END_DOCTOR_STDERR").expect("stderr end");
    writeln!(std::io::stdout(), "END_DOCTOR").expect("end");
}

#[test]
fn terminal_findings_preserve_messages_commands_and_one_line_rows() {
    let collapse = |txt: &str| txt.split_whitespace().collect::<Vec<_>>().join(" ");
    let check_width = |txt: &str, skip: &str, max: usize, case: &str| {
        for ln in txt.lines().filter(|ln| !ln.starts_with(skip)) {
            assert!(ln.chars().count() <= max, "{case} exceeds {max}: {ln}");
        }
    };
    let hint = "Table details shortened";
    let wrapped = "  Fix: orbit auto-task recover\n    delivery-code-review";
    let one_line = format!("  Fix: {FIX}");
    let check_hint = |so: &str, se: &str, want: usize, case: &str| {
        lacks(so, hint);
        assert_eq!(se.matches(hint).count(), want, "{case}: {se}");
    };
    let (mso, mse) = render_fixture("mixed");
    let (table, findings) = mso.split_once("\nFindings:\n").expect("findings");
    assert_eq!(table.lines().count(), 4, "one-line rows: {table}");
    has(table, "database  OK");
    assert!(table.contains('…'), "fixture must truncate: {table}");
    assert!(findings.find("review  ERROR").unwrap() < findings.find("index  WARN").unwrap());
    check_hint(&mso, &mse, 1, "mixed");
    let cf = collapse(findings);
    has(&cf, ERROR_MESSAGE);
    has(&cf, WARNING_MESSAGE);
    has(findings, "  Fix: orbit index refresh");
    has(findings, wrapped);
    assert!(
        !findings.lines().any(|ln| ln.starts_with("Fix:")),
        "{findings}"
    );
    lacks(findings, "database");
    check_width(findings, "Table details", 48, "mixed");
    has(&collapse(&mse), "--format plain or --json");
    let (nso, nse) = render_fixture("narrow");
    assert!(!nso.lines().any(|ln| ln == one_line), "{nso}");
    has(&nso, wrapped);
    check_width(&nso, "Findings:", 32, "narrow");
    check_hint(&nso, &nse, 1, "narrow");
    let (wso, wse) = render_fixture("wide");
    has(&wso, ERROR_MESSAGE);
    assert!(wso.lines().any(|ln| ln == one_line), "{wso}");
    check_hint(&wso, &wse, 0, "wide");
    let (oso, ose) = render_fixture("ok");
    check_hint(&oso, &ose, 1, "ok");
    lacks(&oso, "Findings:");
    assert_eq!(oso.lines().filter(|ln| !ln.is_empty()).count(), 4, "{oso}");
    has(&collapse(&ose), "--format plain or --json");
    // Plain and JSON documents stay free of Findings blocks and shortening hints.
    let (pso, pse) = render_fixture("plain");
    assert_eq!(pso.lines().count(), 3, "plain: {pso}");
    has(
        &pso,
        &format!("review\tERROR\t{ERROR_MESSAGE} | Action: {FIX}"),
    );
    lacks(&pso, "Findings:");
    lacks(&pse, hint);
    let doc: Value = serde_json::from_str(&render_fixture("json").0).expect("JSON");
    assert_eq!(doc[2]["message"], ERROR_MESSAGE, "json: {doc}");
    assert_eq!(doc[2]["remediation"], FIX, "json: {doc}");
    assert_eq!(doc.as_array().unwrap().len(), 3, "json: {doc}");
}

/// Doctor names the worker CPU ceiling, or says there is none [ORB-15196].
#[cfg(target_os = "linux")]
#[test]
fn doctor_reports_the_worker_cpu_quota() {
    let fx = Fx::new();
    msg_has(
        &fx.status("", "worker-containment", "info"),
        "CPUQuota is not set",
    );
    put(
        &fx.global().join("config.toml"),
        "[machine]\nworker_cpu_quota = 300\n",
    );
    msg_has(&fx.status("", "worker-containment", "ok"), "CPUQuota=300%");
}

/// Retired and unknown keys are reported with their file; `--fix-retired-config-keys`
/// removes only them, backs up once, and is idempotent.
#[test]
fn doctor_lists_and_repairs_retired_and_unknown_config_keys() {
    // Case 1: retired + unknown keys in workspace config.
    let fx = Fx::new();
    let gl_body = "[workflow]\nbase_branch = \"main\"\n";
    let ws_body = "# keep this note\n[workflow]\nbase_branch = \"agent-main\"\n\
        system_crew = \"sol\"\n\n[workflow.agent_corpus]\nagent_implement = false\n\n\
        [task.approval]\ndelegate_approval = true\n\n\
        [workflow.future]\nenabled = true\n\n\
        [plugins.future]\narbitrary = { nested = true }\n\n[future]\n";
    let cfg = fx.cfg(gl_body, ws_body);
    let reported = fx.rows("");
    expect_file(&cfg.ws, ws_body);
    expect_file(&cfg.global, gl_body);
    assert!(
        backup_names(&fx.ws()).is_empty(),
        "diagnosis writes no backup"
    );
    let is_ret = |en: &&Value| en["check"] == "retired-config-keys" && en["status"] == "warning";
    let retired: Vec<&Value> = reported.iter().filter(is_ret).collect();
    let keys = "workflow.system_crew workflow.agent_corpus task workflow.future future";
    for key in keys.split_whitespace() {
        assert!(
            retired.iter().any(|en| mentions(en, key, &cfg.ws)),
            "missing {key}"
        );
    }
    assert!(
        !retired
            .iter()
            .any(|en| mentions(en, "plugins.future", &cfg.ws))
    );
    for en in &retired {
        fix_has(en, "--fix-retired-config-keys");
    }
    assert!(
        !reported
            .iter()
            .any(|en| en["check"] == "fix-retired-config-keys")
    );
    let fixed = fx.fix();
    let repair = expect_status(&fixed, "fix-retired-config-keys", "ok");
    let rmsg = repair["message"].as_str().unwrap_or_default();
    for tok in "workflow.system_crew workflow.agent_corpus".split(' ') {
        has(rmsg, tok);
    }
    has(rmsg, &cfg.ws.display().to_string());
    let updated = read_str(&cfg.ws);
    has(&updated, "# keep this note");
    has(&updated, "base_branch = \"agent-main\"");
    let gone_keys = "system_crew agent_corpus [future] delegate_approval";
    for gone in gone_keys.split_whitespace() {
        lacks(&updated, gone);
    }
    let parsed: Value = serde_json::to_value(read_toml(&cfg.ws)).expect("json config");
    assert_eq!(parsed["plugins"]["future"]["arbitrary"]["nested"], true);
    expect_file(&cfg.global, gl_body);
    assert_backup(&fx.ws(), ws_body);
    expect_status(&fixed, "retired-config-keys", "ok");
    let again = cfg.assert_settled(&fx);
    let again_row = row(&again, "fix-retired-config-keys");
    msg_has(again_row, "No retired, deprecated or unknown config keys");
    let bak = fs::read(fx.ws().join("config.toml.bak")).unwrap();
    assert_eq!(bak, ws_body.as_bytes());
    // Case 2: unknown-only files still enter the locked, backed-up repair flow.
    let fx2 = Fx::new();
    let gl2 = "[workflow]\nbase_branc = 'stale'\nbase_branch = 'main'\n";
    let ws2 = "# keep this note\n[workflow]\nbase_branch = 'agent-main'\n[future]\n";
    let cfg2 = fx2.cfg(gl2, ws2);
    let diags = fx2.rows("");
    let is_typo = |en: &Value| {
        let sg = en["message"]
            .as_str()
            .is_some_and(|ms| ms.contains("workflow.base_branch"));
        mentions(en, "workflow.base_branc", &cfg2.global) && sg
    };
    assert!(diags.iter().any(is_typo), "unknown-only typo: {diags:?}");
    assert!(
        diags.iter().any(|en| mentions(en, "future", &cfg2.ws)),
        "unknown-only future"
    );
    let rep2 = fx2.fix();
    expect_status(&rep2, "fix-retired-config-keys", "ok");
    expect_status(&rep2, "retired-config-keys", "ok");
    cfg2.assert_backups(gl2, ws2);
    let upd2 = read_toml(&cfg2.global);
    assert_eq!(upd2["workflow"]["base_branch"].as_str(), Some("main"));
    assert!(upd2["workflow"].get("base_branc").is_none());
    has(&read_str(&cfg2.ws), "# keep this note");
    assert!(read_toml(&cfg2.ws).get("future").is_none());
    // Case 3: removed tuning keys go, and the live key beside them stays.
    let fx3 = Fx::new();
    let gl3 = "[machine.github_quota]\nagent_reserve_percent = 0\n\n\
        [decision_channel]\nnotice_after = \"off\"\n";
    let ws3 = "[pr]\npublish_held_task_text = true\n\n\
        [workflow.ci_infrastructure_retry]\nmax_attempts = 0\nhandoff_steps = [\"Await *\"]\n";
    let cfg3 = fx3.cfg(gl3, ws3);
    let diags3 = fx3.rows("");
    for (key, file) in [
        ("machine.github_quota.agent_reserve_percent", &cfg3.global),
        ("decision_channel.notice_after", &cfg3.global),
        ("pr.publish_held_task_text", &cfg3.ws),
        ("workflow.ci_infrastructure_retry.max_attempts", &cfg3.ws),
    ] {
        let removed = |en: &Value| {
            let label = en["message"].as_str().unwrap_or_default();
            mentions(en, key, file) && label.contains("removed and ignored")
        };
        assert!(diags3.iter().any(removed), "missing {key}: {diags3:?}");
    }
    let rep3 = fx3.fix();
    expect_status(&rep3, "fix-retired-config-keys", "ok");
    expect_status(&rep3, "retired-config-keys", "ok");
    cfg3.assert_backups(gl3, ws3);
    lacks(&read_str(&cfg3.global), "agent_reserve_percent");
    lacks(&read_str(&cfg3.global), "notice_after");
    lacks(&read_str(&cfg3.ws), "publish_held_task_text");
    let retry = &read_toml(&cfg3.ws)["workflow"]["ci_infrastructure_retry"];
    assert!(retry.get("max_attempts").is_none(), "{retry}");
    assert_eq!(retry["handoff_steps"][0].as_str(), Some("Await *"));
    let _ = cfg3.assert_settled(&fx3);
}

/// The repair moves shared lock modes, then says how to free a whole folder.
#[test]
fn doctor_moves_shared_lock_modes_and_explains_folder_entries() {
    let fx = Fx::new();
    let modes = "[[workflow.lock_modes]]\npattern = '^src/lib\\.rs$'\nmode = \"shared\"\n";
    let cfg = fx.cfg("", modes);
    let warned = String::from_utf8_lossy(&fx.doctor("").stderr).into_owned();
    has(&warned, "fewer tasks run in parallel");
    let out = fx.doctor("--fix-retired-config-keys");
    assert!(out.status.success(), "{out:?}");
    let said = [out.stdout, out.stderr].concat();
    has(
        &String::from_utf8_lossy(&said),
        "only when written as `folder/**`",
    );
    let workflow = &read_toml(&cfg.ws)["workflow"];
    assert!(workflow.get("lock_modes").is_none(), "{workflow}");
    let listed = workflow["unlocked_context_paths"].as_array().unwrap();
    assert_eq!(
        listed.last().and_then(|path| path.as_str()),
        Some("src/lib.rs")
    );
}

/// The repair saves a `tasks.id_start` floor in the task registry before it
/// deletes the key, and changes no config file when it cannot.
#[test]
fn doctor_saves_the_retired_task_id_floor_before_removing_it() {
    let fx = Fx::new();
    let ws_body = "[workflow]\nbase_branch = \"main\"\n";
    let no_identity = "# this machine's range\n[tasks]\nid_start = 10000\n";
    let identity = "[machine]\nid = \"hm_floor\"\nname = \"floor\"\ntask_prefix = \"FLR\"\n";
    let gl_body = &format!("{no_identity}\n{identity}");
    let cfg = fx.cfg(no_identity, ws_body);
    fx.settle();
    let registry = fx.global().join("tasks/index.sqlite");
    let next = || -> i64 {
        let sql = "SELECT next_number FROM allocator_state WHERE authority = 'local'";
        let counter = db(&registry).query_row(sql, [], |row| row.get(0));
        counter.expect("allocator counter")
    };
    assert!(next() < 10_000, "opening Orbit must not apply the floor");
    // Ignoring the key could hand out another machine's numbers, so the load
    // warning names the repair and the risk.
    let warned = String::from_utf8_lossy(&fx.doctor("").stderr).into_owned();
    for part in [
        "tasks.id_start",
        "run `orbit doctor --fix-retired-config-keys`",
        "new tasks may take lower numbers",
    ] {
        has(&warned, part);
    }

    let refused = |body: &str, why: &str| {
        let out = fx.doctor("--fix-retired-config-keys");
        assert!(!out.status.success(), "{why}: {out:?}");
        expect_file(&cfg.global, body);
        assert!(backup_names(&fx.global()).is_empty(), "{why}");
    };
    refused(
        no_identity,
        "a floor would fix the prefix of a machine without one",
    );
    assert_eq!(next(), 0, "the refusal saves nothing");

    put(&cfg.global, gl_body);
    let block = "CREATE TRIGGER block_floor BEFORE UPDATE OF next_number ON allocator_state \
        BEGIN SELECT RAISE(ABORT, 'blocked'); END";
    db(&registry).execute_batch(block).expect("block the store");
    refused(gl_body, "a floor the registry refused");
    let unblock = "DROP TRIGGER block_floor";
    db(&registry).execute_batch(unblock).expect("unblock");

    let bad_body = &format!("[tasks]\nid_start = -1\n\n{identity}");
    put(&cfg.global, bad_body);
    refused(bad_body, "a floor the allocator cannot hold");

    put(&cfg.global, gl_body);
    let fixed = fx.fix();
    let repair = expect_status(&fixed, "fix-retired-config-keys", "ok");
    msg_has(repair, "tasks.id_start");
    msg_has(repair, "the next number is 10000");
    assert_eq!(next(), 10_000);
    assert_backup(&fx.global(), gl_body);
    lacks(&read_str(&cfg.global), "id_start");
    expect_status(&fixed, "retired-config-keys", "ok");
    let _ = cfg.assert_settled(&fx);

    // The usual upgrade: an older release saved this floor and ids have passed it.
    let advance = "UPDATE allocator_state SET next_number = 45420 WHERE authority = 'local'";
    db(&registry).execute_batch(advance).expect("issue ids");
    put(&cfg.global, gl_body);
    let passed = fx.fix();
    let repair = expect_status(&passed, "fix-retired-config-keys", "ok");
    msg_has(
        repair,
        "already passed the task-id floor: the next number stays 45420",
    );
    lacks(&read_str(&cfg.global), "id_start");
    assert_eq!(next(), 45_420);
}

/// Live `[[review.host_evidence]]` rules survive repair; unknown neighbours are removed.
#[test]
fn doctor_retired_repair_keeps_host_evidence_rules_in_each_layer() {
    child_guard!(doctor_retired_repair_keeps_host_evidence_rules_in_each_layer);
    let rule = |spec: &str| {
        let sp: Vec<&str> = spec.split('|').collect();
        format!(
            "[[review.host_evidence]]\nkind = \"{}\"\nname = \"{}\"\npaths = [\"{}\"]\n\
             os = \"{}\"\ncommand = \"{}\"\nartifact = \"{}\"\n",
            sp[0], sp[1], sp[2], sp[3], sp[4], sp[5]
        )
    };
    let sb = rule(
        "host_sandbox_test|Seatbelt|crates/orbit-exec/**|macos|\
         cargo test -p orbit-exec --test seatbelt|evidence/seatbelt-macos.json",
    );
    let cq = rule(
        "codeql|Rust CodeQL (Linux)|**/*.rs|linux|\
         scripts/codeql-rust-local.sh|evidence/codeql.json",
    );
    let host_ev = |fx: &Fx| -> (OperationLayerSource, Vec<String>) {
        let roots = ConfigRoots::new(fx.0.home.join(".orbit"), fx.ws());
        let res = ResolvedConfig::load(&orbit_common::Env::capture(), &roots).expect("cfg");
        let ev = res.operation.review_host_evidence;
        (ev.source, ev.value.into_iter().map(|ru| ru.name).collect())
    };
    let c1 = (
        "ws-rule",
        format!("[review]\nreviewers = 3\n{cq}"),
        vec!["Rust CodeQL (Linux)"],
    );
    let c2 = (
        "ws-empty",
        "[review]\nhost_evidence = []\nreviewers = 3\n".into(),
        vec![],
    );
    for (case, ws_body, expected) in [c1, c2] {
        let fx = Fx::new();
        let gl_body = format!("[review]\nreviewers = 2\n{sb}");
        let cfg = fx.cfg(&gl_body, &ws_body);
        let before = host_ev(&fx);
        assert_eq!(before.0, OperationLayerSource::Workspace, "{case}: before");
        assert_eq!(before.1, expected, "{case}: before");
        let reported = fx.rows("");
        let is_ret = |en: &&Value| en["check"] == "retired-config-keys";
        let ret: Vec<&Value> = reported.iter().filter(is_ret).collect();
        for en in &ret {
            let ms = en["message"].as_str().unwrap_or_default();
            lacks(ms, "review.host_evidence");
        }
        for pt in [&cfg.global, &cfg.ws] {
            let hit = ret.iter().any(|en| mentions(en, "review.reviewers", pt));
            assert!(hit, "{case}: {}", pt.display());
        }
        expect_status(&fx.fix(), "fix-retired-config-keys", "ok");
        assert_eq!(host_ev(&fx), before, "{case}: survive repair");
        for (pt, orig) in [(&cfg.global, &gl_body), (&cfg.ws, &ws_body)] {
            let orig_doc: toml::Value = toml::from_str(orig).expect("original TOML");
            let doc = read_toml(pt);
            let want = &orig_doc["review"]["host_evidence"];
            assert_eq!(&doc["review"]["host_evidence"], want, "{case}");
            let gone = doc["review"].get("reviewers").is_none();
            assert!(gone, "{case}: {}", pt.display());
        }
        cfg.assert_backups(&gl_body, &ws_body);
        let _ = cfg.assert_settled(&fx);
        assert_eq!(host_ev(&fx), before, "{case}: repeat repair");
    }
}

/// Review repair preserves translated policy in its layer and keeps the first backup,
/// while refusing `after-landing` before any write or backup.
#[test]
#[allow(clippy::print_stderr)] // Name each scenario and its elapsed time in child failure output.
fn doctor_retired_review_repair_preserves_or_refuses_policy() {
    child_guard!(doctor_retired_review_repair_preserves_or_refuses_policy);
    let review = |fx: &Fx| -> (Value, Value) {
        let get = |ky| fx.json(&format!("config get {ky} --json"))["value"].clone();
        (get("review.timing"), get("review.minutes"))
    };
    let op = |pol, min| format!("[operation]\nreview_policy = '{pol}'\nreview_minutes = {min}\n");
    // After Wave 1 compat purge, expired [operation] tables are removed as
    // unknown without translation, while `review_policy = 'after-landing'`
    // still refuses automatic deletion until the operator picks the auto-task flag.
    let al = "[operation]\nreview_policy = 'after-landing'\n";
    let r1 = ("[workflow]\nsystem_crew = 'sol'\n", op("after-landing", 7));
    let r2 = (al, "[operation]\nreview_policy = 'none'\n".into());
    let r3 = (al, "[review]\ntiming = 'off'\n".into());
    for (global, ws) in [r1, r2, r3] {
        let started = Instant::now();
        eprintln!("scenario: refuse global={global:?}, workspace={ws:?}");
        let fx = Fx::new();
        let cfg = fx.cfg(global, &ws);
        let before = review(&fx);
        fx.settle();
        let out = fx
            .cmd()
            .env_remove("RUST_LOG")
            .args(["doctor", "--json", "--fix-retired-config-keys"])
            .output()
            .expect("orbit doctor");
        assert!(!out.status.success(), "repair must refuse: {out:?}");
        let se = String::from_utf8_lossy(&out.stderr);
        has(&se, "orbit auto-task enable delivery-code-review");
        expect_file(&cfg.global, global);
        expect_file(&cfg.ws, &ws);
        let clean = backup_names(&fx.global()).is_empty() && backup_names(&fx.ws()).is_empty();
        assert!(clean, "refuse global={global:?} ws={ws:?}");
        assert_eq!(review(&fx), before, "refused scenario");
        eprintln!("scenario elapsed: {:?}", started.elapsed());
    }
}

/// A workspace file holding a plugin toggle and a retired explorer table must not
/// stop overriding the replace-only execution keys once the repair removes the table.
#[test]
fn doctor_retired_repair_keeps_workspace_policy_layer_beside_plugin_toggle() {
    child_guard!(doctor_retired_repair_keeps_workspace_policy_layer_beside_plugin_toggle);
    let fx = Fx::new();
    let global = "[execution.env]\npass = [\"ORBIT_POLICY_SENTINEL\"]\n";
    let ws = "[plugin_enablement]\ngraph = false\n\n[workflow.explore]\nenabled = true\n";
    let cfg = fx.cfg(global, ws);
    let pass = || fx.json("config get execution.env.pass --json")["value"].clone();
    let before = pass();
    assert!(
        !before.to_string().contains("ORBIT_POLICY_SENTINEL"),
        "the workspace file overrides global policy: {before}"
    );
    let out = fx.doctor("--fix-retired-config-keys");
    assert!(!out.status.success(), "repair must refuse: {out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    has(&stderr, "[plugin_enablement]");
    has(&stderr, "orbit config set");
    expect_file(&cfg.global, global);
    expect_file(&cfg.ws, ws);
    assert!(backup_names(&fx.global()).is_empty() && backup_names(&fx.ws()).is_empty());
    assert_eq!(pass(), before, "refusal leaves effective policy alone");
    // Following the guidance restates the policy, and the repair then succeeds.
    fx.ok("config set execution.env.pass []");
    let before_repair = pass();
    expect_status(&fx.fix(), "fix-retired-config-keys", "ok");
    assert_eq!(pass(), before_repair, "repair keeps effective policy");
    let repaired = read_toml(&cfg.ws);
    assert!(repaired.get("workflow").is_none(), "{repaired}");
    assert_eq!(
        repaired["plugin_enablement"]["graph"].as_bool(),
        Some(false)
    );
    let _ = cfg.assert_settled(&fx);
}

/// [ORB-44887] `orbit doctor --fix-retired-config-keys` strips inert
/// `crews.*.backend = "cli"` and empty retired `[runtime]` / `[operation]`
/// tables across both global and workspace configs, backing up once and
/// leaving live crew fields and comments intact.
#[test]
fn doctor_retired_repair_strips_inert_crew_backend_and_empty_retired_tables() {
    child_guard!(doctor_retired_repair_strips_inert_crew_backend_and_empty_retired_tables);
    let fx = Fx::new();
    let global = "# keep global note\n[workflow]\ndefault_crew = \"sol\"\n\n\
        [crews.sol]\nprovider = \"codex\"\nmodel = \"gpt-5.6-sol\"\nbackend = \"cli\"\n\n\
        [runtime]\n";
    let ws = "# keep workspace note\n[workflow]\nbase_branch = \"agent-main\"\n\n\
        [crews.grok]\nprovider = \"grok\"\nmodel = \"grok-fixture\"\nbackend = \"cli\"\n\n\
        [operation]\n";
    let cfg = fx.cfg(global, ws);
    let reported = fx.rows("");
    let is_warn = |en: &&Value| en["check"] == "retired-config-keys" && en["status"] == "warning";
    let warns: Vec<&Value> = reported.iter().filter(is_warn).collect();
    assert!(
        warns
            .iter()
            .any(|en| mentions(en, "crews.sol.backend", &cfg.global)
                && en["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("retired inert crew backend key")),
        "expected inert crew backend warning on global: {warns:?}"
    );
    assert!(
        warns.iter().any(|en| mentions(en, "runtime", &cfg.global)
            && en["message"]
                .as_str()
                .unwrap_or_default()
                .contains("retired empty table")),
        "expected retired empty [runtime] warning on global: {warns:?}"
    );
    assert!(
        warns
            .iter()
            .any(|en| mentions(en, "crews.grok.backend", &cfg.ws)
                && en["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("retired inert crew backend key")),
        "expected inert crew backend warning on workspace: {warns:?}"
    );
    assert!(
        warns.iter().any(|en| mentions(en, "operation", &cfg.ws)
            && en["message"]
                .as_str()
                .unwrap_or_default()
                .contains("retired empty table")),
        "expected retired empty [operation] warning on workspace: {warns:?}"
    );

    let fixed = fx.fix();
    expect_status(&fixed, "fix-retired-config-keys", "ok");
    expect_status(&fixed, "retired-config-keys", "ok");

    let gl = read_toml(&cfg.global);
    assert!(gl.get("runtime").is_none(), "{gl}");
    assert!(gl["crews"]["sol"].get("backend").is_none(), "{gl}");
    assert_eq!(gl["crews"]["sol"]["provider"].as_str(), Some("codex"));
    assert_eq!(gl["crews"]["sol"]["model"].as_str(), Some("gpt-5.6-sol"));
    has(&read_str(&cfg.global), "# keep global note");

    let wd = read_toml(&cfg.ws);
    assert!(wd.get("operation").is_none(), "{wd}");
    assert!(wd["crews"]["grok"].get("backend").is_none(), "{wd}");
    assert_eq!(wd["crews"]["grok"]["provider"].as_str(), Some("grok"));
    assert_eq!(wd["crews"]["grok"]["model"].as_str(), Some("grok-fixture"));
    has(&read_str(&cfg.ws), "# keep workspace note");

    cfg.assert_backups(global, ws);
    let _ = cfg.assert_settled(&fx);
}

/// Unmigrated strict containment, boolean `machine.worker_containment`, and
/// retired enabled review-gate keys refuse `--fix-retired-config-keys` before
/// any config file is changed or backed up, naming the canonical replacement.
#[test]
fn doctor_retired_repair_refuses_unmigrated_strict_containment_and_review_gates() {
    child_guard!(doctor_retired_repair_refuses_unmigrated_strict_containment_and_review_gates);
    let cases = [
        (
            "[machine]\nworker_containment_strict = true\n",
            "",
            "machine.worker_containment = \"strict\"",
        ),
        (
            "[machine]\nworker_containment = true\n",
            "",
            "machine.worker_containment = \"warn\"",
        ),
        (
            "[machine]\nworker_containment = true\nworker_containment_strict = true\n",
            "",
            "machine.worker_containment = \"strict\"",
        ),
        (
            "",
            "[operation]\nreview_policy = \"before-pr\"\n",
            "review.timing = \"before_landing\"",
        ),
        (
            "",
            "[review]\nbefore_pr = true\n",
            "review.timing = \"before_landing\"",
        ),
        (
            "[review]\nbefore_landing = true\n",
            "[review]\ntiming = \"before_landing\"\n",
            "review.timing = \"before_landing\"",
        ),
    ];
    for (global, ws, expected) in cases {
        let fx = Fx::new();
        let cfg = fx.cfg(global, ws);
        fx.settle();
        let out = fx
            .cmd()
            .env_remove("RUST_LOG")
            .args(["doctor", "--json", "--fix-retired-config-keys"])
            .output()
            .expect("orbit doctor");
        assert!(
            !out.status.success(),
            "repair must refuse global={global:?} ws={ws:?}: {out:?}"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        let parsed: Value = serde_json::from_str(stderr.trim()).expect("json error on stderr");
        has(parsed["error"].as_str().unwrap_or_default(), expected);
        expect_file(&cfg.global, global);
        expect_file(&cfg.ws, ws);
        assert!(
            backup_names(&fx.global()).is_empty() && backup_names(&fx.ws()).is_empty(),
            "no backups allowed on refusal: global={global:?} ws={ws:?}"
        );
    }

    // `machine.worker_containment_strict` loads with enforcement ("strict")
    // while `config get`/`set` refuse it and `doctor --fix-retired-config-keys`
    // refuses blind deletion without explicit `machine.worker_containment = "strict"`.
    let fx = Fx::new();
    let global = "[machine]\nworker_containment_strict = true\n";
    let cfg = fx.cfg(global, "");
    assert_eq!(
        fx.json("config get machine.worker_containment --json")["value"],
        "strict"
    );
    let get_out = fx.run("config get machine.worker_containment_strict --json");
    assert!(!get_out.status.success(), "config get must refuse");
    has(
        &String::from_utf8_lossy(&get_out.stderr),
        "machine.worker_containment",
    );
    let set_out = fx.run("config set --global machine.worker_containment_strict false");
    assert!(!set_out.status.success(), "config set must refuse");
    has(
        &String::from_utf8_lossy(&set_out.stderr),
        "machine.worker_containment",
    );
    expect_file(&cfg.global, global);
    assert!(backup_names(&fx.global()).is_empty());
}

/// Doctor reports mid-run steering's resolved settings from both config layers.
#[test]
fn doctor_reports_the_resolved_mid_run_steering_settings() {
    let fx = Fx::new();
    let gl = "[workflow.mid_run_steering]\nmax_rounds = 3\n";
    let ws = "[workflow.mid_run_steering]\nenabled = true\n";
    let _ = fx.cfg(gl, ws);
    let steering = fx.status("", "mid-run-steering", "ok");
    msg_has(&steering, "enabled = true");
    msg_has(&steering, "max_rounds = 3");
}

#[cfg(unix)]
#[test]
fn doctor_reports_git_protection_refusals_with_their_fix() {
    let fx = Fx::new();
    let git = fx.0.work.join(".git");
    fx.status("", "git-protection", "ok");
    let object = git.join("objects/61/5bfcb2ad167392037266f1f2dfec4546b37dd6");
    mkdir(object.parent().unwrap());
    put(&object, "loose object");
    fs::hard_link(&object, object.with_file_name("tmp_obj_Ab12Cd")).expect("temp");
    fx.status("", "git-protection", "ok");
    let split = git.join("objects/62/tmp_obj_Ef34Gh");
    mkdir(split.parent().unwrap());
    fs::hard_link(&object, &split).expect("cross fan-out");
    fx.status("", "git-protection", "ok");
    let outside_obj = fx.0.temp.path().join("outside-object");
    put(&outside_obj, "loose object");
    let escaped = git.join("objects/63/9e7b14c3a0f2d5e6b7c8d9e0f1a2b3c4d5e6f7a");
    mkdir(escaped.parent().unwrap());
    fs::hard_link(&outside_obj, &escaped).expect("escaped object");
    let refused = fx.status("", "git-protection", "warning");
    let emsg = refused["message"].as_str().unwrap_or_default();
    has(emsg, &escaped.display().to_string());
    has(emsg, "`git clone`");
    has(emsg, "`--no-hardlinks`");
    fs::remove_file(&escaped).expect("remove escaped object");
    let outside = fx.0.temp.path().join("outside-hook");
    put(&outside, "#!/bin/sh\n");
    let hook = git.join("hooks/pre-commit");
    fs::hard_link(&outside, &hook).expect("aliased hook");
    let refused = fx.status("", "git-protection", "warning");
    let hmsg = refused["message"].as_str().unwrap_or_default();
    has(hmsg, &hook.display().to_string());
    has(hmsg, "independent copy");
    has(hmsg, "`mv` the copy over");
    lacks(hmsg, "git clone");
    fix_has(&refused, "remedy the message names");
}

#[test]
fn fs_access_reports_the_shipped_policy_verdicts_for_workspace_relative_paths() {
    let fx = Fx::new();
    for (pt, rd, md) in [
        ("src/main.rs", true, true),
        (".orbit/tmp/x", true, true),
        (".orbit/tasks/x", true, false),
        ("src/.env", false, false),
    ] {
        let doc = fx.json(&format!("doctor fs-access implementer {pt} --json"));
        assert_eq!(doc["policy"], "default", "{pt}: {doc}");
        assert_eq!(doc["profile"], "implementer", "{pt}: {doc}");
        assert_eq!(doc["path"], pt, "{doc}");
        assert_eq!(doc["read"]["allowed"], rd, "{pt}: {doc}");
        assert_eq!(doc["modify"]["allowed"], md, "{pt}: {doc}");
        assert!(doc["read"]["matched_rule"].is_string(), "{pt}: {doc}");
        let human = fx.ok(&format!("doctor fs-access implementer {pt}"));
        let verdict = if md { "allowed" } else { "denied" };
        has(
            &String::from_utf8_lossy(&human.stdout),
            &format!("modify:  {verdict}"),
        );
    }
}

/// An enabled hourly routine warns past three hours; a newer skip does not refresh it.
#[test]
fn doctor_warns_when_routine_last_success_is_stale() {
    child_guard!(doctor_warns_when_routine_last_success_is_stale);
    let fx = Fx::new();
    let root = fx.0.temp.path().join("custom-root");
    fx.init_root(&root, "freshness-host", "FR", false);
    fx.root_ok(&root, "workspace init --name routine-freshness");
    let list = || {
        let doc = fx.root_json(&root, "routine list --format json");
        doc["routines"].as_array().expect("routines").clone()
    };
    let routines = list();
    let is_gc = |en: &&Value| {
        en["target"]
            .as_str()
            .is_some_and(|tg| tg.contains("worktree_gc"))
    };
    let gc_row = routines.iter().find(is_gc).expect("worktree-gc");
    let name = gc_row["name"].as_str().unwrap().to_string();
    let now = chrono::Utc::now();
    let rfc = |ago: chrono::Duration| (now - ago).to_rfc3339();
    let conn = db(&root.join("orbit.db"));
    let ins_cur = "INSERT INTO routine_cursors \
        (routine_name, baseline_at, last_slot, updated_at) VALUES (?1, ?2, ?2, ?2)";
    conn.execute(ins_cur, [&name, &rfc(chrono::Duration::hours(5))])
        .unwrap();
    let ins_fire = "INSERT INTO routine_fires \
        (routine_name, slot, attempt, state, run_id, source_workspace, detail, created_at, \
        updated_at) VALUES (?1, ?2, 1, ?3, ?4, 'routine-freshness', ?5, ?6, ?7)";
    let fire = |st: &str, rid: Option<&str>, det: Option<&str>, cr: &str, up: &str| {
        let ps = rusqlite::params![name, cr, st, rid, det, cr, up];
        conn.execute(ins_fire, ps).unwrap();
    };
    let (h5, h4) = (
        rfc(chrono::Duration::hours(5)),
        rfc(chrono::Duration::hours(4)),
    );
    fire("succeeded", Some("jrun-fresh"), None, &h5, &h4);
    let def = root.join("routines/worktree_gc.yaml");
    let enabled = read_str(&def);
    has(&enabled, "enabled: true");
    let check = |want: &str| {
        let diags = rows(&fx.root(&root, "doctor --json"));
        expect_status(&diags, "routine-freshness", want).clone()
    };
    put(
        &def,
        &enabled.replacen("enabled: true", "enabled: false", 1),
    );
    check("ok");
    put(&def, &enabled);
    msg_has(&check("warning"), &name);
    let m30 = rfc(chrono::Duration::minutes(30));
    fire("skipped", None, Some("missed_run: skip"), &m30, &m30);
    msg_has(&check("warning"), &name);
    let after = list();
    let last = after.iter().find(|en| en["name"] == name).unwrap()["last_fire"].clone();
    assert_eq!(last["detail"], "missed_run: skip", "{last}");
    assert_eq!(last["state"], "skipped", "{last}");
    let upd =
        "UPDATE routine_fires SET updated_at = ?1 WHERE routine_name = ?2 AND state = 'succeeded'";
    conn.execute(upd, [&rfc(chrono::Duration::hours(1)), &name])
        .unwrap();
    check("ok");
}

/// Executor `host_os` skips unsupported hosts; a missing CLI errors on supported hosts.
#[test]
fn doctor_checks_executor_host_os_and_missing_cli() {
    child_guard!(doctor_checks_executor_host_os_and_missing_cli);
    let routed = |crew: &str, provider: &str| -> Fx {
        let fx = Fx::new();
        let envs = [("ORBIT_SKIP_HOST_PREREQUISITES", OsStr::new("1"))];
        let cmd = "init --non-interactive --machine-name doctor-host-os --task-prefix DH";
        let init = fx.run_env(&envs, cmd);
        assert!(init.status.success(), "{init:?}");
        let body = format!(
            "[workflow]\ndefault_crew = \"{crew}\"\n\n\
             [crews.{crew}]\nprovider = \"{provider}\"\nmodel = \"fixture\"\n"
        );
        put(&fx.global().join("config.toml"), &body);
        fx
    };
    let edit_exec = |fx: &Fx, prov: &str, edit: &dyn Fn(&mut serde_yaml::Value)| {
        let pt =
            fx.0.home
                .join(".orbit/resources/executors")
                .join(format!("{prov}.yaml"));
        let mut doc: serde_yaml::Value = serde_yaml::from_str(&read_str(&pt)).expect("YAML");
        edit(&mut doc);
        put(&pt, &serde_yaml::to_string(&doc).expect("pinned YAML"));
    };
    #[cfg(not(target_os = "macos"))]
    {
        let fx = routed("muse-wonder", "muse");
        edit_exec(&fx, "muse", &|exec| {
            exec["spec"]["host_os"] = serde_yaml::Value::Sequence(vec!["macos".into()]);
        });
        let crew = fx.status("", "provider:muse-wonder", "skipped");
        msg_has(&crew, "unsupported on this OS");
        assert!(crew["remediation"].is_null(), "excluded-host: {crew}");
    }
    let cases = [
        ("supported-host", "muse-wonder", "muse"),
        ("unrestricted", "codex-wonder", "codex"),
    ];
    for (case, crew, prov) in cases {
        let fx = routed(crew, prov);
        let lp = fx.0.temp.path().join("absent-launchers").join(prov);
        let shown = lp.display().to_string();
        edit_exec(&fx, prov, &|exec| {
            exec["spec"]["command"] = serde_yaml::Value::String(shown.clone());
        });
        fx.settle();
        let envs = [("PATH", fx.0.temp.path().as_os_str())];
        let parsed = rows(&fx.run_env(&envs, "doctor --json"));
        let en = row(&parsed, &format!("provider:{crew}"));
        assert_eq!(en["status"], "error", "{case} {crew}/{prov}: {en}");
        msg_has(en, &format!("CLI '{shown}' was not found"));
        fix_has(en, &format!("Install the '{shown}' CLI"));
    }
}

/// The short human report has a compatible `--problems` spelling and full reports stay available.
#[test]
fn doctor_shows_findings_by_default_and_keeps_full_reports() {
    child_guard!(doctor_shows_findings_by_default_and_keeps_full_reports);
    let is_summary = |ln: &str| ln.contains(" failure(s), ") && ln.ends_with(" warning(s).");
    // An advisory lock warning from the stderr subscriber may precede the summary on a slow
    // runner. The summary must still lead every line that is not a tracing record.
    let summary_leads = |se: &str| {
        se.lines()
            .find(|ln| !is_tracing_record(ln))
            .is_some_and(is_summary)
    };
    let check_se = |out: &Output, label: &str| {
        let se = String::from_utf8_lossy(&out.stderr);
        assert!(summary_leads(&se), "{label}: {se}");
    };
    // The lock threshold has no override, so a child cannot be made to log the advisory
    // warning. Inject its record in the subscriber's shape ahead of the summary instead.
    let advisory = "2026-12-23T11:32:53.000000Z  WARN orbit.common.fs.file_lock: \
        advisory file lock held past its threshold held_ms=3100 threshold_ms=3000";
    let summary = "0 failure(s), 0 warning(s).";
    assert!(
        summary_leads(&format!("{advisory}\n{summary}\n")),
        "advisory first"
    );
    assert!(summary_leads(&format!("{summary}\n")), "summary alone");
    assert!(
        !summary_leads(&format!("{advisory}\nWorkspace healthy.\n")),
        "summary missing"
    );
    assert!(
        !summary_leads(&format!("Fix: x\n{summary}\n")),
        "summary not leading"
    );
    assert!(!summary_leads(""), "empty stderr");
    assert!(
        only_tracing_records(&format!("{advisory}\n")),
        "advisory alone"
    );
    assert!(only_tracing_records(""), "empty stderr in machine modes");
    assert!(
        !only_tracing_records(&format!("{advisory}\n{summary}\n")),
        "summary after advisory"
    );
    assert!(
        !only_tracing_records(&format!("{summary}\n")),
        "summary alone"
    );
    assert!(
        !only_tracing_records(&format!("{advisory}\nWorkspace healthy.\n")),
        "doctor text after advisory"
    );
    let check_plain = |out: &Output, label: &str| -> String {
        let so = utf8(out.stdout.clone());
        assert!(
            !so.lines().any(is_summary),
            "{label} summary on stdout: {so}"
        );
        check_se(out, label);
        so
    };
    let fx = Fx::new();
    fx.ok("workspace init --name doctor-summary-fixture --ship-mode local");
    let stdout = check_plain(&fx.run("doctor --all --format plain"), "initial plain");
    assert!(stdout.lines().any(|ln| ln.contains('\t')), "empty output");
    let base = fx.0.home.join(".claude/skills");
    mkdir(&base);
    #[cfg(unix)]
    link(&base.join("nonexistent"), &base.join("dangling-probe"));
    let table = fx.run("doctor --all --format table");
    let tstr = utf8(table.stdout.clone());
    let first = tstr.lines().next().unwrap_or("");
    assert!(first.starts_with("CHECK") && !is_summary(first), "{first}");
    check_se(&table, "table");
    let pstr = check_plain(&fx.run("doctor --all --format plain"), "warning plain");
    let (mut max_rank, mut seen_warn, mut seen_ok_after) = (0, false, false);
    let ranks = ["error", "warning", "ok", "info", "skipped"];
    for line in pstr.lines().filter(|ln| ln.contains('\t')) {
        let parts: Vec<&str> = line.split('\t').collect();
        let st = parts.get(1).map(|vl| vl.to_lowercase()).unwrap_or_default();
        let Some(rank) = ranks.iter().position(|rk| rk == &st) else {
            continue;
        };
        let ordered = rank >= max_rank;
        assert!(ordered, "status {} after {max_rank}: {line}", parts[1]);
        max_rank = rank;
        seen_warn = seen_warn || st == "warning";
        seen_ok_after = seen_ok_after || (st == "ok" && seen_warn);
    }
    #[cfg(unix)]
    assert!(seen_warn && seen_ok_after, "warn then ok: {pstr}");
    let short = fx.run("doctor");
    let problems = fx.run("doctor --problems");
    assert_eq!(short.status, problems.status);
    assert_eq!(short.stdout, problems.stdout);
    let short = utf8(short.stdout);
    assert!(short.starts_with("orbit doctor: "), "{short}");
    assert!(
        short
            .lines()
            .last()
            .expect("report footer")
            .ends_with("1 check not run (store-retention, use --deep)"),
        "{short}"
    );
    assert!(!short.contains("resource-throttle"), "{short}");
    #[cfg(unix)]
    {
        has(&short, "artifacts-skills");
        has(&short, "orbit doctor --check <name>");
    }
    for line in short.lines().filter(|line| line.starts_with("  ")) {
        assert!(line.chars().count() <= 100, "{line}");
    }
    let help = fx.ok("doctor --help");
    assert!(!utf8(help.stdout).contains("--problems"));
    let mut normal = Vec::new();
    for cmd in ["doctor --json", "doctor --format json"] {
        let out = fx.run(cmd);
        let se = String::from_utf8_lossy(&out.stderr);
        let ok = out.status.success() && only_tracing_records(&se);
        assert!(ok, "{cmd}: {out:?}");
        assert!(parse_json(&out, cmd).is_array(), "{cmd} shape");
        if normal.is_empty() {
            normal = rows(&out);
        }
    }
    let fails = normal.iter().filter(|en| en["status"] == "error").count();
    let warns = normal.iter().filter(|en| en["status"] == "warning").count();
    let nd = fx.run("doctor --format ndjson");
    let nd_se = String::from_utf8_lossy(&nd.stderr);
    let nd_ok = nd.status.success() && only_tracing_records(&nd_se);
    assert!(nd_ok, "ndjson: {nd:?}");
    let nd_txt = utf8(nd.stdout);
    let mut recs: Vec<Value> = nd_txt
        .lines()
        .map(|ln| serde_json::from_str(ln).unwrap())
        .collect();
    let trailer = recs.pop().expect("ndjson summary trailer");
    assert_eq!(trailer["summary"]["failures"], fails);
    assert_eq!(trailer["summary"]["warnings"], warns);
    let txt = format!("{fails} failure(s), {warns} warning(s).");
    assert_eq!(trailer["summary"]["text"], txt);
    assert_eq!(recs.len(), normal.len());
    let pjson = rows(&fx.run("doctor --problems --json"));
    assert_eq!(normal.len(), pjson.len(), "--problems --json returns all");
    for (lhs, rhs) in normal.iter().zip(&pjson) {
        assert_eq!(lhs["check"], rhs["check"]);
        assert_eq!(lhs["status"], rhs["status"]);
        if lhs["check"] != "disk-space" {
            assert_eq!(lhs["message"], rhs["message"]);
        }
        assert_eq!(lhs["remediation"], rhs["remediation"]);
    }
    for warning in normal.iter().filter(|en| en["status"] == "warning") {
        let name = warning["check"].as_str().expect("warning check name");
        let remediation = warning["remediation"].as_str().unwrap_or("").trim();
        assert!(
            !remediation.is_empty(),
            "warning {name} must carry a concrete next step: {warning}"
        );
        let detail = utf8(fx.ok(&format!("doctor --check {name}")).stdout);
        assert!(
            detail.contains("Action:") && detail.contains(remediation),
            "doctor --check {name} must show the concrete next step: {detail}"
        );
    }
}

/// ORB-21576: plain stdout holds only records; trailers are on stderr in every mode.
#[test]
fn stdout_trailers_go_to_stderr_for_doctors_and_migrate() {
    child_guard!(stdout_trailers_go_to_stderr_for_doctors_and_migrate);
    let fx = Fx::new();
    #[cfg(unix)]
    {
        let sdir = fx.0.temp.path().join("provider-stubs");
        mkdir(&sdir);
        let stub = sdir.join("claude");
        put(&stub, "#!/bin/sh\nexit 0\n");
        set_mode(&stub, 0o755);
    }
    fx.ok("workspace init --name trailer-fixture --ship-mode local");
    #[cfg(unix)]
    set_mode(&fx.ws(), 0o700);
    // On macOS a workspace that routes work to `claude` is healthy only when it
    // passes a worker token.
    #[cfg(target_os = "macos")]
    let _token = {
        let config = fx.ws().join("config.toml");
        let pass = "\n[execution.env]\npass = [\"HOME\", \"PATH\", \"CLAUDE_CODE_OAUTH_TOKEN\"]\n";
        put(&config, &format!("{}{pass}", read_str(&config)));
        test_env::scoped([("CLAUDE_CODE_OAUTH_TOKEN", Some("fixture-worker-token"))])
    };
    fx.ok("mcp init --claude");
    let check_plain = |out: &Output, label: &str, trailer: &str| {
        let so = utf8(out.stdout.clone());
        for ln in so.lines().filter(|ln| !ln.is_empty()) {
            assert!(ln.contains('\t'), "{label}: non-record {ln:?}\n{so}");
        }
        lacks(&so, trailer);
        has(&utf8(out.stderr.clone()), trailer);
    };
    for (base, trailer, check_nd, up_to_date) in [
        ("tool doctor", "All tools healthy.", true, false),
        ("migrate", "Workspace is up to date.", true, true),
    ] {
        check_plain(&fx.ok(&format!("{base} --format plain")), base, trailer);
        let jout = fx.ok(&format!("{base} --format json"));
        let doc = parse_json(&jout, base);
        if up_to_date {
            assert_eq!(doc["up_to_date"], true, "{base} JSON: {doc}");
        } else {
            assert!(doc.is_array(), "{base} JSON: {doc}");
        }
        has(&utf8(jout.stderr), trailer);
        if check_nd {
            let nout = fx.ok(&format!("{base} --format ndjson"));
            if up_to_date {
                assert_eq!(parse_json(&nout, base)["up_to_date"], true, "{base}");
            } else {
                for ln in utf8(nout.stdout).lines() {
                    serde_json::from_str::<Value>(ln).expect("ndjson record");
                }
            }
            has(&utf8(nout.stderr), trailer);
        }
    }
    let dplain = fx.run("doctor --all --format plain");
    check_plain(&dplain, "doctor plain", "Workspace healthy.");
    has(&utf8(dplain.stderr), "0 failure(s), 0 warning(s).");
    let djson = fx.run("doctor --format json");
    assert!(parse_json(&djson, "doctor JSON").is_array());
    let djson_se = String::from_utf8_lossy(&djson.stderr);
    assert!(
        only_tracing_records(&djson_se),
        "doctor JSON stderr: {djson:?}"
    );
    fx.status("--fix-retired-config-keys", "fix-retired-config-keys", "ok");
}

/// ORB-22883: retired `ux_rules_runner` and broken scripts are reported with removal;
/// broken scripts refuse only jobs that reference them.
#[test]
fn doctor_reports_retired_and_broken_script_manifests() {
    child_guard!(doctor_reports_retired_and_broken_script_manifests);
    let write_script = |fx: &Fx, file: &str, body: &str| -> (PathBuf, String) {
        let dir = fx.ws().join("resources/scripts");
        mkdir(&dir);
        let manifest = dir.join(file);
        put(&manifest, body);
        let canon = fs::canonicalize(&manifest).expect("canonical manifest");
        (manifest, canon.display().to_string())
    };
    // Case 1: retired ux_rules_runner manifest.
    let retired_fx = Fx::new();
    retired_fx.ok("workspace init --name retired-script");
    let retired_body = "schemaVersion: 1\nkind: Script\nmetadata:\n  name: ux_rules_runner\n\
        spec:\n  description: Measure configured UX rule surfaces.\n  \
        entry: scripts/ux-rules/step.mjs\n  interpreter: [/opt/node/bin/node]\n";
    let (manifest, shown) = write_script(&retired_fx, "ux_rules_runner.yaml", retired_body);
    let check = || parse_json(&retired_fx.doctor("--check retired-scripts"), "retired");
    let rep = check();
    assert_eq!(rep["status"], "warning", "retired-script: {rep}");
    msg_has(&rep, &shown);
    msg_has(&rep, "jobs that reference it refuse");
    fix_has(&rep, &format!("Delete {shown}"));
    fix_has(&rep, "orbit script revoke ux_rules_runner");
    assert!(manifest.is_file(), "retired-script: leaves manifest");
    fs::remove_file(&manifest).expect("remove manifest");
    assert_eq!(check()["status"], "ok", "retired-script after removal");
    // Case 2: broken script only refuses jobs that reference it.
    let broken_fx = Fx::new();
    broken_fx.ok("workspace init --name script-isolation");
    let cfg = "[workflow]\ndefault_crew = \"isolation\"\n\n\
        [crews.isolation]\nprovider = \"codex\"\nmodel = \"fixture\"\nenabled = true\n";
    put(&broken_fx.ws().join("config.toml"), cfg);
    let broken_body = "schemaVersion: 1\nkind: Script\nmetadata:\n  name: broken\n\
        spec:\n  description: Broken fixture\n  entry: missing.sh\n";
    let (_, bshown) = write_script(&broken_fx, "broken.yaml", broken_body);
    let jobs = broken_fx.ws().join("resources/jobs");
    mkdir(&jobs);
    let indep = "schemaVersion: 2\nkind: Job\nmetadata:\n  name: independent\n\
        spec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: nap\n      \
        default_input:\n        seconds: 0\n      spec:\n        type: deterministic\n        \
        action: sleep\n        config: {}\n";
    let dep_y = "schemaVersion: 2\nkind: Job\nmetadata:\n  name: dependent\n\
        spec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: run\n      \
        target: script:broken\n";
    put(&jobs.join("independent.yaml"), indep);
    put(&jobs.join("dependent.yaml"), dep_y);
    msg_has(&broken_fx.status("", "script-grants", "warning"), &bshown);
    broken_fx.ok("run job independent --wait --json");
    let dep = broken_fx.run("run job dependent --wait --json");
    assert!(
        !dep.status.success(),
        "broken-script: dependent must refuse"
    );
    let err = combined(&dep);
    has(&err, &bshown);
    has(&err, "repair that manifest");
    has(&err, "orbit script revoke broken");
}

/// STD-01 §R31 & [ORB-25811]: read-only doctor and `orbit attention` observe stale runs
/// and stale pull-drain reservations without reconciling or releasing them.
#[cfg(unix)]
#[test]
fn read_only_doctor_leaves_stale_runs_and_pull_reservations_as_found() {
    child_guard!(read_only_doctor_leaves_stale_runs_and_pull_reservations_as_found);
    let run_state = |pt: &Path, rid: &str| -> (String, Option<String>) {
        let sql = "SELECT state, finished_at FROM job_runs WHERE run_id = ?1";
        db(pt)
            .query_row(sql, [rid], |en| Ok((en.get(0)?, en.get(1)?)))
            .expect("run row")
    };
    let res_state = |pt: &Path, id: &str| -> (Option<String>, Option<String>) {
        let sql = "SELECT released_at, release_reason FROM task_reservations \
            WHERE reservation_id = ?1";
        db(pt)
            .query_row(sql, [id], |en| Ok((en.get(0)?, en.get(1)?)))
            .expect("res row")
    };
    let seed = |fx: &Fx, ws_name: &str, rid: &str, job: &str| {
        fx.ok(&format!("workspace init --name {ws_name}"));
        let rt = orbit_core::composition::from_roots(&fx.0.home.join(".orbit"), &fx.ws());
        let ws_id = rt
            .expect("runtime")
            .base()
            .workspace_id()
            .expect("workspace id");
        let mut gone = std::process::Command::new("true").spawn().expect("spawn");
        let dead_pid = gone.id();
        gone.wait().expect("wait");
        let db_pt = fx.0.home.join(".orbit/orbit.db");
        let started = (chrono::Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
        let sql = "INSERT INTO job_runs \
            (run_id,workspace_id,job_id,attempt,state,input_json,scheduled_at,started_at,\
            created_at,pid) VALUES (?1,?2,?3,1,'running','{}',?4,?4,?4,?5)";
        let params = rusqlite::params![rid, ws_id, job, started, dead_pid];
        db(&db_pt).execute(sql, params).unwrap();
        let before = run_state(&db_pt, rid);
        assert_eq!(before.0, "running");
        (db_pt, ws_id, started, before)
    };
    // Case 1: bare doctor reports a stale run without reconciling it.
    let fx_bare = Fx::new();
    let rid1 = "jrun-stale-doctor";
    let (db1, _, _, before1) = seed(&fx_bare, "doctor-readonly", rid1, "workspace_auto_pipeline");
    msg_has(&fx_bare.status("", "job-runs", "warning"), rid1);
    assert_eq!(run_state(&db1, rid1), before1, "bare-stale-run");
    msg_has(row(&fx_bare.rows(""), "job-runs"), rid1);
    // Case 2: bare doctor and `orbit attention` leave a stale pull drain & reservation intact.
    let fx_pull = Fx::new();
    let rid = "jrun-stale-pull-doctor";
    let res_id = "reservation-jrun-stale-pull-doctor";
    let (db2, ws_id, started, before2) = seed(
        &fx_pull,
        "doctor-pull-observe",
        rid,
        "workspace_pull_pipeline",
    );
    let odir = fs::canonicalize(&fx_pull.0.work).unwrap().join(".orbit");
    let sql = "INSERT INTO task_reservations \
        (reservation_id, workspace_orbit_dir, workspace_id, task_ids_json, files_json, \
        actor, created_at, expires_at, owner_run_id) \
        VALUES (?1, ?2, ?3, '[]', '[\"src/pull.rs\"]', 'fixture', ?4, \
        '2099-01-01T00:00:00+00:00', ?5)";
    let params = rusqlite::params![res_id, odir.to_string_lossy(), ws_id, started, rid];
    db(&db2).execute(sql, params).expect("seed reservation");
    let assert_intact = |tag: &str| {
        assert_eq!(run_state(&db2, rid), before2, "{tag}: run");
        assert_eq!(res_state(&db2, res_id), (None, None), "{tag}: res");
    };
    assert_intact("seed");
    let report = fx_pull.rows("");
    expect_status(&report, "pull-protocol", "ok");
    expect_status(&report, "pull-gates", "ok");
    assert_intact("pull-drain bare");
    let op_env = [("ORBIT_OPERATOR", OsStr::new("1"))];
    let attn = fx_pull.run_env(&op_env, "attention --kind host_unhealthy --json");
    has(&String::from_utf8_lossy(&attn.stdout), rid);
    assert_intact("pull-drain attention");
}

/// `orbit attention` ranks warnings `high` and errors `critical`, error leading [ORB-26662].
#[test]
fn attention_ranks_doctor_warnings_high_and_errors_critical() {
    child_guard!(attention_ranks_doctor_warnings_high_and_errors_critical);
    let read_host = |fx: &Fx| -> Value {
        fx.settle();
        let op_env = [("ORBIT_OPERATOR", OsStr::new("1"))];
        let out = fx.run_env(&op_env, "attention --kind host_unhealthy --json");
        let doc = parse_json(&out, "attention JSON");
        let items = doc["items"].as_array().expect("attention items");
        assert_eq!(items.len(), 1, "one doctor item: {doc}");
        items[0].clone()
    };
    let warned = Fx::new();
    warned.ok("workspace init --name doctor-severity-warn");
    let report = warned.rows("");
    let no_err = report.iter().all(|en| en["status"] != "error");
    let has_warn = report.iter().any(|en| en["status"] == "warning");
    assert!(no_err && has_warn, "{report:?}");
    let witem = read_host(&warned);
    assert_eq!(witem["severity"], "high", "warnings alone: {witem}");
    let failed = Fx::new();
    failed.ok("workspace init --name doctor-severity-error");
    failed.ok("workspace ship-mode local");
    failed.ok("config set review.timing before_pr");
    let fitem = read_host(&failed);
    assert_eq!(fitem["severity"], "critical", "error on owner: {fitem}");
    assert_eq!(fitem["detail"]["checks"][0]["status"], "error", "{fitem}");
    let reason = fitem["reason"].as_str().unwrap_or_default();
    assert!(reason.starts_with("review:"), "error leads reason: {fitem}");
}

#[test]
fn each_doctor_command_writes_one_invocation_row() {
    child_guard!(each_doctor_command_writes_one_invocation_row);
    let fx = Fx::new();
    let _ = fx.doctor("");
    fx.ok("doctor providers --json");
    fx.ok("doctor fs-access implementer src/lib.rs --json");
    let events = fx.json("audit list --limit 50 --json");
    let mut got: Vec<(Value, Value, Value)> = Vec::new();
    for ev in events.as_array().expect("audit array") {
        if ev["command"] == "doctor" {
            let (sc, tt, rl) = (&ev["subcommand"], &ev["target_type"], &ev["role"]);
            got.push((sc.clone(), tt.clone(), rl.clone()));
        }
    }
    got.sort_by_key(|en| en.0.to_string());
    let expected = [
        ("fs-access".into(), "policy".into(), "admin".into()),
        ("providers".into(), "executor".into(), "admin".into()),
        (Value::Null, "workspace".into(), "admin".into()),
    ];
    assert_eq!(got, expected, "one row per doctor command: {events}");
}

fn short_doctor_warning(
    name: &str,
    message: String,
    fix: Option<&str>,
) -> orbit_core::app::doctor::WorkspaceDoctorResult {
    orbit_core::app::doctor::WorkspaceDoctorResult {
        check_name: name.to_string(),
        status: orbit_core::app::doctor::WorkspaceDoctorStatus::Warning,
        message,
        remediation: fix.map(str::to_string),
        call: None,
        duration_ms: 0,
    }
}

#[test]
fn short_report_fits_each_registered_probe_and_never_hides_warnings() {
    for probe in orbit_core::app::doctor::doctor_report_probes() {
        let message = "long detail without a short sentence ".repeat(20);
        for fix in [
            None,
            Some("Inspect the check and correct the named setting."),
        ] {
            let row = short_doctor_warning(probe.name, message.clone(), fix);
            let report = doctor::short_report(std::slice::from_ref(&row), &[]);
            assert!(
                report.starts_with("orbit doctor: 1 finding, 0 checks fine\n"),
                "warning must never be counted as fine ({}, fix={fix:?}): {report}",
                probe.name
            );
            let mut lines = report.lines().filter(|line| line.starts_with("  "));
            let line = lines.next().expect("finding line");
            let rendered = detail_text(line);
            assert!(
                rendered.contains(probe.name) && display_width(&rendered) <= 100,
                "{rendered}"
            );
            assert!(lines.next().is_none(), "{report}");
            assert!(report.contains("orbit doctor --check <name>"), "{report}");
            if let Some(next_step) = fix {
                let output = doctor::report_output(
                    vec![row],
                    doctor::DoctorReportFilter::Findings,
                    Some(probe.name),
                    &[],
                )
                .expect("check detail output");
                let CommandOutput::Payload(payload) = output else {
                    panic!("--check {} returned Silent", probe.name);
                };
                let (doc, _, view) = payload.into_parts();
                assert_eq!(
                    doc["remediation"].as_str(),
                    Some(next_step),
                    "--check {} JSON must preserve concrete next step: {doc}",
                    probe.name
                );
                let View::Blocks(blocks) = view else {
                    panic!("--check {} returned non-block view", probe.name);
                };
                let Some(Block::Text(detail_prose)) = blocks.first() else {
                    panic!("--check {} missing detail text block", probe.name);
                };
                assert!(
                    detail_prose.contains(&format!("Action: {next_step}")),
                    "--check {} human view must show concrete next step: {detail_prose}",
                    probe.name
                );
            }
        }
    }
}

#[test]
fn short_report_counts_statuses_separately_and_surfaces_actionable_skipped() {
    let ok = orbit_core::app::doctor::WorkspaceDoctorResult {
        check_name: "database".to_string(),
        status: orbit_core::app::doctor::WorkspaceDoctorStatus::Ok,
        message: "database healthy".to_string(),
        remediation: None,
        call: None,
        duration_ms: 0,
    };
    let info = orbit_core::app::doctor::WorkspaceDoctorResult {
        check_name: "github-auth".to_string(),
        status: orbit_core::app::doctor::WorkspaceDoctorStatus::Info,
        message: "Remote write access is unconfirmed".to_string(),
        remediation: None,
        call: None,
        duration_ms: 0,
    };
    let quiet_skipped = orbit_core::app::doctor::WorkspaceDoctorResult {
        check_name: "council".to_string(),
        status: orbit_core::app::doctor::WorkspaceDoctorStatus::Skipped,
        message: "no council configured".to_string(),
        remediation: None,
        call: None,
        duration_ms: 0,
    };
    let missing_pull_protocol = orbit_core::app::doctor::WorkspaceDoctorResult {
        check_name: "pull-protocol".to_string(),
        status: orbit_core::app::doctor::WorkspaceDoctorStatus::Skipped,
        message: "the pull drain job is not installed in this workspace, so no pull drain has run"
            .to_string(),
        remediation: Some(
            "Run `orbit init` to install the workspace's job definitions; `orbit doctor` only observes them."
                .to_string(),
        ),
        call: None,
        duration_ms: 0,
    };
    let missing_pull_gates = orbit_core::app::doctor::WorkspaceDoctorResult {
        check_name: "pull-gates".to_string(),
        status: orbit_core::app::doctor::WorkspaceDoctorStatus::Skipped,
        message: "the pull drain job is not installed in this workspace, so no pull drain has run"
            .to_string(),
        remediation: Some(
            "Run `orbit init` to install the workspace's job definitions; `orbit doctor` only observes them."
                .to_string(),
        ),
        call: None,
        duration_ms: 0,
    };

    let report = doctor::short_report(
        &[
            ok,
            info,
            quiet_skipped,
            missing_pull_protocol,
            missing_pull_gates,
        ],
        &["store-retention"],
    );
    assert!(
        report.starts_with("orbit doctor: 2 findings, 1 check fine, 1 skipped, 1 info\n"),
        "{report}"
    );
    assert!(report.contains("These need you"), "{report}");
    assert!(
        report.contains("pull-protocol           pull drain job is not installed; run orbit init"),
        "{report}"
    );
    assert!(
        report.contains("pull-gates              pull drain job is not installed; run orbit init"),
        "{report}"
    );
    for line in report.lines().filter(|line| line.starts_with("  ")) {
        let rendered = detail_text(line);
        assert!(
            display_width(&rendered) <= 100,
            "rendered line exceeds 100 cols: {rendered}"
        );
    }
}

#[test]
fn short_report_rejects_bidi_control_overflow_before_rendering() {
    // Twelve U+202E chars measure as 0 raw display columns but expand to 96
    // columns when detail_text escapes each as `\u{202e}`.
    let bidi_msg = format!("short warning {}", "\u{202e}".repeat(12));
    let row_msg = short_doctor_warning("config", bidi_msg, Some("Fix config."));
    let bidi_name = short_doctor_warning(
        "check\u{202e}name",
        "plain warning".to_string(),
        Some("Fix check."),
    );
    let report = doctor::short_report(&[row_msg, bidi_name], &[]);
    for line in report.lines().filter(|line| line.starts_with("  ")) {
        let rendered = detail_text(line);
        assert!(
            display_width(&rendered) <= 100,
            "rendered line exceeds 100 cols ({}): {rendered}",
            display_width(&rendered)
        );
        assert!(
            !rendered.contains("\\u{202e}"),
            "unsafe bidi char must not be selected into short line: {rendered}"
        );
    }
    assert!(
        report.contains("Check the workspace or host configuration"),
        "{report}"
    );
    assert!(report.contains("See --all"), "{report}");
}

#[test]
fn short_report_groups_actions_and_counts_deferred_checks() {
    let repair = short_doctor_warning(
        "workspace-convergence",
        "5 of 14 registered workspace(s) have pending managed-artifact changes: a, b, c".into(),
        Some("Run `orbit workspace sync --all` on this host."),
    );
    let build = short_doctor_warning(
        "build-budget",
        "run: Drain concurrency 17 exceeds host build slots 15. Change ORBIT_BUILD_SLOTS.".into(),
        Some("Lower the drain concurrency."),
    );
    let report = doctor::short_report(&[build, repair], &["store-retention"]);
    assert!(report.starts_with("orbit doctor: 2 findings, 0 checks fine\n"));
    assert!(
        report
            .lines()
            .last()
            .expect("footer")
            .ends_with("1 check not run (store-retention, use --deep)")
    );
    assert!(report.contains("Orbit can repair these\n  workspace-convergence"));
    assert!(report.contains("5 workspaces still use older copies of Orbit's files"));
    assert!(report.contains("These need you\n  build-budget"));
    assert!(report.contains("the drain may run 17 tasks, but this host can build 15 at once"));

    let extra = [
        short_doctor_warning(
            "artifacts-skills",
            "10 of 10 skills need attention (9 stale, 1 dangling link) — stale: foo".into(),
            Some("Run `orbit init`."),
        ),
        short_doctor_warning(
            "provider-limits:codex",
            "codex usage window exhausted until 2027-01-06 01:41Z: astra skipped; pressure x0"
                .into(),
            Some("Wait for reset."),
        ),
        short_doctor_warning(
            "pull-gates",
            "this replica's validation gates differ from the owner's: workflow.required_validation_commands"
                .into(),
            Some("Copy the owner's value."),
        ),
        short_doctor_warning(
            "clock-unit",
            "clock unit /tmp/a runs /tmp/b; this binary is /tmp/c. Two installs; the clock can drift"
                .into(),
            Some("Run `orbit clock repair`."),
        ),
    ];
    let extra_report = doctor::short_report(&extra, &[]);
    assert!(
        extra_report.contains("10 of 10 skills need attention (9 stale, 1 dangling link)"),
        "{extra_report}"
    );
    assert!(
        extra_report.contains("codex usage window exhausted until 2027-01-06 01:41Z"),
        "{extra_report}"
    );
    assert!(
        extra_report.contains("this replica's validation gates differ from the owner's"),
        "{extra_report}"
    );
    assert!(
        extra_report.contains("clock unit runs a different orbit binary; the clock can drift"),
        "{extra_report}"
    );
    for line in extra_report.lines().filter(|line| line.starts_with("  ")) {
        assert!(display_width(line) <= 100, "line exceeds 100 cols: {line}");
    }
}

#[test]
fn short_report_healthy_is_a_single_line_with_or_without_deferred_checks() {
    let ok = orbit_core::app::doctor::WorkspaceDoctorResult {
        check_name: "database".to_string(),
        status: orbit_core::app::doctor::WorkspaceDoctorStatus::Ok,
        message: "database healthy".to_string(),
        remediation: None,
        call: None,
        duration_ms: 0,
    };
    let info = orbit_core::app::doctor::WorkspaceDoctorResult {
        check_name: "github-auth".to_string(),
        status: orbit_core::app::doctor::WorkspaceDoctorStatus::Info,
        message: "Remote write access is unconfirmed".to_string(),
        remediation: None,
        call: None,
        duration_ms: 0,
    };
    let skipped = orbit_core::app::doctor::WorkspaceDoctorResult {
        check_name: "council".to_string(),
        status: orbit_core::app::doctor::WorkspaceDoctorStatus::Skipped,
        message: "no council configured".to_string(),
        remediation: None,
        call: None,
        duration_ms: 0,
    };
    assert_eq!(
        doctor::short_report(std::slice::from_ref(&ok), &["store-retention"]),
        "orbit doctor: 1 check fine    1 check not run (store-retention, use --deep)"
    );
    assert_eq!(
        doctor::short_report(&[ok, info, skipped], &["store-retention"]),
        "orbit doctor: 1 check fine, 1 skipped, 1 info    1 check not run (store-retention, use --deep)"
    );
}

#[test]
fn short_report_counts_multiple_overdue_routines() {
    let single = short_doctor_warning(
        "routine-freshness",
        "routine 'a' last succeeded 20h ago, older than 3× its schedule interval".into(),
        Some("Inspect `orbit routine list`."),
    );
    let single_report = doctor::short_report(&[single], &[]);
    assert!(
        single_report.contains("a last succeeded 20h ago"),
        "{single_report}"
    );
    assert!(!single_report.contains("(+"), "{single_report}");

    let multi = short_doctor_warning(
        "routine-freshness",
        "routine 'a' last succeeded 20h ago, older than 3× its schedule interval; \
         routine 'b' last succeeded 10h ago, older than 3× its schedule interval"
            .into(),
        Some("Inspect `orbit routine list`."),
    );
    let multi_report = doctor::short_report(&[multi], &[]);
    assert!(
        multi_report.contains("a last succeeded 20h ago (+1 more)"),
        "{multi_report}"
    );
    for line in multi_report.lines().filter(|line| line.starts_with("  ")) {
        let rendered = detail_text(line);
        assert!(
            display_width(&rendered) <= 100,
            "rendered line exceeds 100 cols: {rendered}"
        );
    }

    let long_name = "very-long-routine-name-that-overflows";
    let overflow = short_doctor_warning(
        "routine-freshness",
        format!(
            "routine '{long_name}' has not succeeded since it was first observed 20h ago, \
             older than 3× its schedule interval; \
             routine 'b' last succeeded 10h ago, older than 3× its schedule interval; \
             routine 'c' last succeeded 8h ago, older than 3× its schedule interval"
        ),
        Some("Inspect `orbit routine list`."),
    );
    let overflow_report = doctor::short_report(&[overflow], &[]);
    assert!(
        overflow_report.contains("3 enabled routines are overdue"),
        "{overflow_report}"
    );
    for line in overflow_report
        .lines()
        .filter(|line| line.starts_with("  "))
    {
        let rendered = detail_text(line);
        assert!(
            display_width(&rendered) <= 100,
            "rendered line exceeds 100 cols: {rendered}"
        );
    }

    let unsafe_multi = short_doctor_warning(
        "routine-freshness",
        "routine 'a\u{202e}' last succeeded 20h ago, older than 3× its schedule interval; \
         routine 'b' last succeeded 10h ago, older than 3× its schedule interval"
            .into(),
        Some("Inspect `orbit routine list`."),
    );
    let unsafe_report = doctor::short_report(&[unsafe_multi], &[]);
    assert!(
        unsafe_report.contains("2 enabled routines are overdue"),
        "{unsafe_report}"
    );
    assert!(!unsafe_report.contains("\\u{202e}"), "{unsafe_report}");
}
