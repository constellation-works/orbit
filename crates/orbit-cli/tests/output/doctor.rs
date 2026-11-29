//! Doctor behavior through the CLI, with all Orbit state confined to disposable roots.
use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use orbit_config::{ConfigRoots, OperationLayerSource, ResolvedConfig};
use orbit_types::telemetry::incident::DOCTOR_FINDINGS_MESSAGE_PREFIX;
use rusqlite::Connection;
use serde_json::Value;
use std::{
    fs,
    io::{Seek, SeekFrom, Write},
    process::Output,
    time::{Duration, Instant},
};

use crate::git_repo::WorkCheckout;

const WARNING_MESSAGE: &str =
    "The index is outdated and must be refreshed before querying the latest workspace records.";

const ERROR_MESSAGE: &str = "The after-landing review consumer is stuck in \
    definition_changed and cannot accept new delivery candidates.";

const FIX: &str = "orbit auto-task recover delivery-code-review";

type ConfigPaths = (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf);

#[derive(Debug)]
struct RenderFixtureOutput {
    stdout: String,
    stderr: String,
}

/// Directory searched before the host `PATH`. It holds only the provider CLI
/// stubs a test installs, so a fixture never depends on the host's agent CLIs.
fn provider_stub_dir(fixture: &WorkCheckout) -> std::path::PathBuf {
    fixture.temp.path().join("provider-stubs")
}

fn command(fixture: &WorkCheckout) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command.current_dir(&fixture.work);
    command.env("HOME", &fixture.home);
    command.env("USERPROFILE", &fixture.home);
    command.env_remove("ORBIT_FORMAT");
    let mut path = vec![provider_stub_dir(fixture)];
    if let Some(host) = std::env::var_os("PATH") {
        path.extend(std::env::split_paths(&host));
    }
    command.env("PATH", std::env::join_paths(path).expect("join PATH"));
    command
}

/// Install an executable `name` that exits 0 in the fixture's provider stub
/// directory. `workspace init` enables a provider's crews only when its CLI is
/// on PATH, so a healthy fixture must install the CLI rather than inherit it.
#[cfg(unix)]
fn install_provider_stub(fixture: &WorkCheckout, name: &str) {
    let dir = provider_stub_dir(fixture);
    mkdir(&dir);
    let path = dir.join(name);
    put(&path, "#!/bin/sh\nexit 0\n");
    set_mode(&path, 0o755);
}
fn run(fixture: &WorkCheckout, args: &[&str]) -> Output {
    if args.first() == Some(&"doctor") {
        settle_stores(fixture);
    }
    command(fixture).args(args).output().expect("orbit command")
}
/// Bare `doctor` audits stores a writable command created and never creates
/// them itself (STD-01 §R31), so a fixture that audits first creates them the
/// way any first command does.
fn settle_stores(fixture: &WorkCheckout) {
    let global = fixture.home.join(".orbit");
    if !global.join("orbit.db").exists() || !global.join("tasks/index.sqlite").exists() {
        command(fixture)
            .args(["task", "list"])
            .output()
            .expect("create stores");
    }
}
fn run_ok(fixture: &WorkCheckout, args: &[&str]) -> Output {
    let out = run(fixture, args);
    assert!(out.status.success(), "{out:?}");
    out
}
fn doctor(fixture: &WorkCheckout, extra: &[&str]) -> Output {
    settle_stores(fixture);
    let mut cmd = command(fixture);
    cmd.args(["doctor", "--json"]).args(extra);
    cmd.output().expect("doctor report")
}
fn rows(output: &Output) -> Vec<Value> {
    let parsed: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("doctor JSON: {error}; {output:?}"));
    let checks = parsed
        .as_array()
        .or_else(|| parsed.get("checks").and_then(Value::as_array));
    checks
        .unwrap_or_else(|| panic!("doctor JSON checks are not an array: {parsed}; {output:?}"))
        .clone()
}
fn row<'a>(rows: &'a [Value], name: &str) -> &'a Value {
    let found = rows.iter().find(|row| row["check"] == name);
    found.expect("diagnostic row")
}
fn in_child(name: &str) -> bool {
    crate::isolated_test::run_in_child(name)
}
fn global_dir(fixture: &WorkCheckout) -> std::path::PathBuf {
    let dir = fixture.home.join(".orbit");
    mkdir(&dir);
    dir
}

fn write_configs(fixture: &WorkCheckout, global: &str, workspace: &str) -> ConfigPaths {
    let dir = global_dir(fixture);
    let global_path = dir.join("config.toml");
    let workspace_path = fixture.work.join(".orbit/config.toml");
    fs::write(&global_path, global).expect("global config");
    fs::write(&workspace_path, workspace).expect("workspace config");
    (dir, global_path, workspace_path)
}
fn fix_rows(fixture: &WorkCheckout) -> Vec<Value> {
    rows(&doctor(fixture, &["--fix-retired-config-keys"]))
}
fn assert_fix_ok(rows: &[Value]) {
    expect_status(rows, "fix-retired-config-keys", "ok");
}
fn config_value(fixture: &WorkCheckout, key: &str) -> Value {
    let output = run(fixture, &["config", "get", key, "--json"]);
    let ok = output.status.success();
    assert!(ok, "config get {key}: {output:?}");
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["value"].clone()
}
fn read_toml(path: &std::path::Path) -> toml::Value {
    toml::from_str(&fs::read_to_string(path).expect("read config")).expect("config TOML")
}
fn expect_mentions(rows: &[&Value], key: &str, file: &std::path::Path) {
    let found = rows.iter().any(|r| mentions_key_and_file(r, key, file));
    assert!(found, "missing {key} in {}: {rows:?}", file.display());
}
fn expect_no_mentions(rows: &[&Value], key: &str, file: &std::path::Path) {
    let found = rows.iter().any(|r| mentions_key_and_file(r, key, file));
    assert!(!found, "unexpected {key} in {}: {rows:?}", file.display());
}
fn retired_rows(rows: &[Value]) -> Vec<&Value> {
    rows.iter()
        .filter(|r| r["check"] == "retired-config-keys")
        .collect()
}
fn assert_backup(directory: &std::path::Path, original: &str) {
    assert_eq!(backup_names(directory), vec!["config.toml.bak".to_string()]);
    expect_file(&directory.join("config.toml.bak"), original);
}
fn assert_repair_settled(
    fixture: &WorkCheckout,
    paths: &[&std::path::Path],
    dirs: &[&std::path::Path],
) -> Vec<Value> {
    let settled: Vec<Vec<u8>> = paths.iter().map(|path| fs::read(path).unwrap()).collect();
    let backups: Vec<Vec<String>> = dirs.iter().map(|dir| backup_names(dir)).collect();
    let again = fix_rows(fixture);
    assert_fix_ok(&again);
    for (path, before) in paths.iter().zip(settled) {
        expect_bytes(path, &before);
    }
    for (dir, before) in dirs.iter().zip(backups) {
        assert_eq!(backup_names(dir), before, "{}", dir.display());
    }
    again
}
fn expect_bytes(path: &std::path::Path, expected: &[u8]) {
    assert_eq!(fs::read(path).unwrap(), expected, "{}", path.display());
}
fn expect_review(fixture: &WorkCheckout, expected: &(Value, Value), ctx: &str) {
    assert_eq!(effective_review(fixture), *expected, "{ctx}");
}
fn expect_status(rows: &[Value], name: &str, status: &str) {
    let actual = &row(rows, name)["status"];
    assert_eq!(actual, status, "{name}: {}", row(rows, name));
}
fn msg_has(row: &Value, needle: &str) {
    let found = row["message"].as_str().is_some_and(|m| m.contains(needle));
    assert!(found, "{row}: missing {needle}");
}
fn fix_has(row: &Value, needle: &str) {
    let found = row["remediation"]
        .as_str()
        .is_some_and(|m| m.contains(needle));
    assert!(found, "{row}: missing fix {needle}");
}
#[cfg(unix)]
fn expect_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let actual = fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(actual, mode, "{}", path.display());
}
#[cfg(unix)]
fn expect_link(link: &std::path::Path, target: &std::path::Path) {
    assert_eq!(fs::read_link(link).unwrap(), target, "{}", link.display());
}
fn read_str(path: &std::path::Path) -> String {
    fs::read_to_string(path).expect("read fixture file")
}
fn mkdir(path: &std::path::Path) {
    fs::create_dir_all(path).expect("create fixture dir");
}
fn put(path: &std::path::Path, contents: &str) {
    fs::write(path, contents).expect("write fixture file");
}
fn has(haystack: &str, needle: &str) {
    assert!(haystack.contains(needle), "{haystack}: missing {needle}");
}
fn expect_file(path: &std::path::Path, contents: &str) {
    assert_eq!(read_str(path), contents, "{}", path.display());
}
fn utf8(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).expect("UTF-8 output")
}
#[cfg(unix)]
fn link(target: &std::path::Path, path: &std::path::Path) {
    std::os::unix::fs::symlink(target, path).expect("create link");
}
#[cfg(unix)]
fn set_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set mode");
}
/// Admission receipts: expose storage and compaction without broad checks.
#[test]
fn doctor_admission_receipts_reports_storage_and_compacts() {
    if in_child("doctor::doctor_admission_receipts_reports_storage_and_compacts") {
        return;
    }
    let f = WorkCheckout::new();
    run_ok(&f, &["workspace", "init", "--name", "receipt-maintenance"]);
    for extra in [vec![], vec!["--compact"]] {
        let mut cmd = command(&f);
        cmd.args(["doctor", "admission-receipts", "--json"])
            .args(extra);
        let out = cmd.output().expect("receipt diagnostic");
        assert!(out.status.success(), "{out:?}");
        let report: Value = serde_json::from_slice(&out.stdout).expect("receipt JSON");
        assert_eq!(report["compacted_receipts"], 0, "{report}");
        assert_eq!(report["storage"]["full_receipts"]["count"], 0, "{report}");
        let v = report["storage"]["tombstones"]["logical_payload_bytes"].clone();
        assert_eq!(v, 0, "{report}");
        let v = report["storage"]["claim_mutation_receipts"]["count"].clone();
        assert_eq!(v, 0, "{report}");
    }
}
/// STD-01 §R31: launching bare `doctor` observes the registry before it
/// audits. A registry that is gone stays gone and one that needs migration
/// stays at its recorded schema, while the report names the setup step. A
/// registry this binary cannot read keeps the store's upgrade guidance.
#[test]
fn bare_doctor_startup_neither_creates_nor_migrates_the_task_registry() {
    if in_child("doctor::bare_doctor_startup_neither_creates_nor_migrates_the_task_registry") {
        return;
    }
    let f = WorkCheckout::new();
    run_ok(&f, &["workspace", "init", "--name", "doctor-startup"]);
    // Opening a writable runtime is what creates the stores doctor audits.
    run_ok(&f, &["task", "list"]);
    let tasks = global_dir(&f).join("tasks");
    let registry = tasks.join("index.sqlite");
    let ledger = |path: &std::path::Path| -> Vec<String> {
        let conn = Connection::open(path).expect("open registry");
        let mut stmt = conn
            .prepare("SELECT key FROM schema_meta WHERE key LIKE 'migration.%' ORDER BY key")
            .expect("prepare ledger query");
        let keys = stmt.query_map([], |row| row.get(0)).expect("query ledger");
        keys.collect::<Result<_, _>>().expect("ledger rows")
    };

    // A registry whose ledger lags this binary: it needs a writable migration.
    let applied = ledger(&registry);
    assert!(applied.len() > 1, "{applied:?}");
    Connection::open(&registry)
        .expect("open registry")
        .execute(
            "DELETE FROM schema_meta WHERE key = ?1",
            [applied.last().expect("newest ledger row")],
        )
        .expect("downgrade registry ledger");
    let lagging = ledger(&registry);
    assert_eq!(lagging.len(), applied.len() - 1);
    let out = command(&f)
        .args(["doctor", "--json"])
        .output()
        .expect("doctor");
    let parsed = rows(&out);
    let runtime = row(&parsed, "runtime");
    assert_eq!(runtime["status"], "error", "{runtime}");
    msg_has(runtime, "requires a writable migration");
    fix_has(runtime, "orbit task list");
    assert_eq!(
        ledger(&registry),
        lagging,
        "bare doctor must not migrate the registry"
    );

    // A workspace layout older than this binary stays as inspected.
    let marker = f.work.join(".orbit/state/layout.version");
    assert!(
        marker.is_file(),
        "workspace init records the layout version"
    );
    fs::write(&marker, "0\n").expect("age the layout marker");
    let _ = command(&f)
        .args(["doctor", "--json"])
        .output()
        .expect("doctor");
    assert_eq!(
        read_str(&marker).trim(),
        "0",
        "bare doctor must not upgrade the workspace layout"
    );

    // A registry that is gone.
    drop(fs::remove_file(&registry));
    for suffix in ["-wal", "-shm"] {
        drop(fs::remove_file(tasks.join(format!("index.sqlite{suffix}"))));
    }
    let out = command(&f)
        .args(["doctor", "--json"])
        .output()
        .expect("doctor");
    let report =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        report.contains("orbit task list"),
        "the report names the setup that creates the registry: {report}"
    );
    assert!(
        !registry.exists(),
        "bare doctor must not create the registry"
    );

    // A registry newer than this binary reads: a writable open cannot migrate
    // it, so the report must keep the upgrade guidance and not name the
    // migration step.
    Connection::open(&registry)
        .expect("create registry")
        .execute_batch("PRAGMA user_version = 9")
        .expect("stamp unsupported registry version");
    let out = command(&f)
        .args(["doctor", "--json"])
        .output()
        .expect("doctor");
    let report =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{report}");
    assert!(
        report.contains("Upgrade the selected Orbit executable"),
        "the report keeps the store's upgrade guidance: {report}"
    );
    assert!(
        !report.contains("orbit task list"),
        "an unsupported registry cannot be migrated by a writable open: {report}"
    );

    // An empty, unledgered registry stamped v6 is not the recognized additive
    // v6 shape, so a writable open refuses it too: bare doctor gives the same
    // unsupported guidance and leaves the file as it was.
    Connection::open(&registry)
        .expect("open registry")
        .execute_batch("PRAGMA user_version = 6")
        .expect("stamp unrecognized v6");
    let out = command(&f)
        .args(["doctor", "--json"])
        .output()
        .expect("doctor");
    let report =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{report}");
    assert!(
        report.contains("Upgrade the selected Orbit executable"),
        "an unrecognized v6 keeps the unsupported-schema guidance: {report}"
    );
    assert!(
        !report.contains("orbit task list"),
        "an unrecognized v6 must not be pointed at a writable migration: {report}"
    );
    let stamped = Connection::open(&registry).expect("reopen registry");
    let version: i64 = stamped
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("read user_version");
    assert_eq!(version, 6, "bare doctor leaves the registry as it was");
}

#[test]
fn bare_doctor_classifies_writable_open_remedy_independently_of_registry_path() {
    if in_child(
        "doctor::bare_doctor_classifies_writable_open_remedy_independently_of_registry_path",
    ) {
        return;
    }
    let f = WorkCheckout::new();
    let root = f
        .temp
        .path()
        .join("the database is read-only")
        .join(".orbit");
    command(&f)
        .arg("--root")
        .arg(&root)
        .args([
            "init",
            "--non-interactive",
            "--machine-name",
            "phrase-path",
            "--task-prefix",
            "PP",
        ])
        .assert()
        .success();
    command(&f)
        .arg("--root")
        .arg(&root)
        .args(["task", "list"])
        .assert()
        .success();

    let tasks = root.join("tasks");
    let registry = tasks.join("index.sqlite");
    let ledger = |path: &std::path::Path| -> Vec<String> {
        let conn = Connection::open(path).expect("open registry");
        let mut stmt = conn
            .prepare("SELECT key FROM schema_meta WHERE key LIKE 'migration.%' ORDER BY key")
            .expect("prepare ledger query");
        let keys = stmt.query_map([], |row| row.get(0)).expect("query ledger");
        keys.collect::<Result<_, _>>().expect("ledger rows")
    };

    // A supported lagging registry under this path still receives writable-open
    // remediation.
    let applied = ledger(&registry);
    assert!(applied.len() > 1, "{applied:?}");
    Connection::open(&registry)
        .expect("open registry")
        .execute(
            "DELETE FROM schema_meta WHERE key = ?1",
            [applied.last().expect("newest ledger row")],
        )
        .expect("downgrade registry ledger");
    let out = command(&f)
        .arg("--root")
        .arg(&root)
        .args(["doctor", "--json"])
        .output()
        .expect("doctor on lagging registry");
    let parsed = rows(&out);
    let runtime = row(&parsed, "runtime");
    assert_eq!(runtime["status"], "error", "{runtime}");
    msg_has(runtime, "requires a writable migration");
    fix_has(runtime, "orbit task list");

    // An unsupported pre-ledger v9 registry under a path containing the
    // diagnostic phrase must keep only the store's upgrade guidance.
    drop(fs::remove_file(&registry));
    for suffix in ["-wal", "-shm"] {
        drop(fs::remove_file(tasks.join(format!("index.sqlite{suffix}"))));
    }
    Connection::open(&registry)
        .expect("create v9 registry")
        .execute_batch("PRAGMA user_version = 9")
        .expect("stamp unsupported registry version");
    let out = command(&f)
        .arg("--root")
        .arg(&root)
        .args(["doctor", "--json"])
        .output()
        .expect("doctor on v9 registry");
    let report =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{report}");
    assert!(
        report.contains("Upgrade the selected Orbit executable"),
        "the report keeps the store's upgrade guidance: {report}"
    );
    assert!(
        !report.contains("orbit task list"),
        "an unsupported registry under a phrase-bearing path must not suggest writable migration: {report}"
    );
}
/// ORB-16351: `clock-unit: ok` requires an enabled, active systemd timer.
#[cfg(target_os = "linux")]
#[test]
fn doctor_clock_unit_requires_an_enabled_active_systemd_timer() {
    if in_child("doctor::doctor_clock_unit_requires_an_enabled_active_systemd_timer") {
        return;
    }
    for mode in ["disabled", "inactive", "enabled"] {
        let f = WorkCheckout::new();
        install_matching_sweep_unit(&f.home);
        settle_stores(&f);
        let bin = write_substitute_systemctl(f.temp.path());
        let path_var = {
            let mut e = vec![bin.clone()];
            if let Some(p) = std::env::var_os("PATH") {
                e.extend(std::env::split_paths(&p));
            }
            std::env::join_paths(e).expect("join PATH")
        };
        let mut cmd = command(&f);
        cmd.env("PATH", path_var)
            .env("ORBIT_TEST_CLOCK_MANAGER", mode)
            .args(["doctor", "--json"]);
        let out = cmd.output().expect("doctor");
        let parsed = rows(&out);
        let clock = row(&parsed, "clock-unit");
        if mode == "enabled" {
            assert_eq!(clock["status"], "ok", "{mode}: {clock}");
        } else {
            assert_ne!(clock["status"], "ok", "{mode}: {clock}");
            msg_has(clock, "orbit clock enable");
        }
    }
}
#[cfg(target_os = "linux")]
fn install_matching_sweep_unit(home: &std::path::Path) {
    let unit_dir = home.join(".config/systemd/user");
    mkdir(&unit_dir);
    let program = env!("CARGO_BIN_EXE_orbit")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let unit = format!(
        "[Service]\nType=oneshot\nTimeoutStartSec=10min\nKillMode=mixed\nExecStart=\"{program}\" clock tick\n"
    );
    put(&unit_dir.join("orbit-sweep.service"), &unit);
}
#[cfg(target_os = "linux")]
fn write_substitute_systemctl(root: &std::path::Path) -> std::path::PathBuf {
    let bin = root.join("bin");
    mkdir(&bin);
    let path = bin.join("systemctl");
    let script = "#!/bin/sh\nmode=${ORBIT_TEST_CLOCK_MANAGER:-enabled}\ncase \" $* \" in *\" is-enabled \"*) if [ \"$mode\" = \"disabled\" ]; then echo disabled; exit 1; fi; echo enabled; exit 0;; esac\nfor arg in \"$@\"; do case \"$arg\" in orbit-sweep.timer) if [ \"$mode\" = \"disabled\" ] || [ \"$mode\" = \"inactive\" ]; then printf '%s\\n' LoadState=loaded ActiveState=inactive; else printf '%s\\n' LoadState=loaded ActiveState=active 'NextElapseUSecRealtime=Mon 2026-10-19 12:00:00 UTC' NextElapseUSecMonotonic=1000000; fi; exit 0;; orbit-sweep.service) printf '%s\\n' ActiveState=inactive Result=success TimeoutStartUSec=10min KillMode=mixed; exit 0;; esac; done\nexit 0\n";
    put(&path, script);
    set_mode(&path, 0o755);
    bin
}
#[cfg(unix)]
#[test]
fn doctor_warns_about_selected_root_skill_links_without_changing_discovery_entries() {
    use std::path::PathBuf;
    let f = WorkCheckout::new();
    let base = f.temp.path().join("selected");
    let global = base.join(".orbit");
    let live = base.join("live-skill");
    mkdir(&live);
    put(&live.join("SKILL.md"), "live skill bytes");
    let roots = [base.join(".agents/skills"), base.join(".claude/skills")];
    for root in &roots {
        mkdir(&root.join("regular-skill"));
        put(&root.join("regular-skill/notes.txt"), "operator bytes");
        link(&live, &root.join("live-skill"));
        // Only immediate discovery links are in scope; nested content is operator-owned.
        link(
            &base.join("missing-nested"),
            &root.join("regular-skill/nested"),
        );
    }
    let home_link = f.home.join(".claude/skills/unselected-skill");
    mkdir(home_link.parent().unwrap());
    let home_target = f.home.join("missing-skill");
    link(&home_target, &home_link);
    let invoke = |args: &[&str]| {
        if args.first() == Some(&"doctor") {
            command(&f)
                .arg("--root")
                .arg(&global)
                .args(["task", "list"])
                .output()
                .expect("create stores");
        }
        command(&f)
            .arg("--root")
            .arg(&global)
            .args(args)
            .output()
            .expect("doctor")
    };
    let mut init = command(&f);
    init.arg("--root")
        .arg(&global)
        .args(
            "init --non-interactive --machine-name doctor-fixture --task-prefix DF"
                .split_whitespace(),
        )
        .assert()
        .success();
    let initial = rows(&invoke(&["doctor", "--json"]));
    expect_status(&initial, "artifacts-skills", "ok");
    let links = [roots[0].join("leaked-skill"), roots[1].join("leaked-skill")];
    let targets = [
        base.join("missing-skill"),
        PathBuf::from("../../missing-skill"),
    ];
    for (l, t) in links.iter().zip(&targets) {
        link(t, l);
    }
    let plain = invoke(&["doctor", "--format", "plain"]);
    let stdout = utf8(plain.stdout);
    let line = stdout
        .lines()
        .find(|l| l.starts_with("artifacts-skills\t"))
        .expect("skills row");
    assert_eq!(line.split('\t').nth(1), Some("warning"), "{line}");
    for (l, t) in links.iter().zip(&targets) {
        has(line, &l.display().to_string());
        let is_link = fs::symlink_metadata(l).unwrap().file_type().is_symlink();
        assert!(is_link, "preserve links: {l:?}");
        expect_link(l, t);
    }
    let diagnostics = rows(&invoke(&["doctor", "--json"]));
    expect_status(&diagnostics, "artifacts-skills", "warning");
    let warning = row(&diagnostics, "artifacts-skills");
    let message = warning["message"].as_str().expect("skills warning message");
    let fix = warning["remediation"].as_str().expect("manual fix-it");
    assert!(!fix.is_empty() && fix.lines().count() == 1, "{fix}");
    has(line, message);
    has(line, fix);
    for l in &links {
        has(message, &l.display().to_string());
        has(fix, &l.display().to_string());
    }
    let skill_rows = rows(&invoke(&["skill", "doctor", "--json"]));
    for (l, t) in links.iter().zip(&targets) {
        let found = skill_rows.iter().find(|r| {
            r["message"]
                .as_str()
                .unwrap()
                .contains(&l.display().to_string())
        });
        let found = found.expect("skill doctor link diagnostic");
        assert_eq!(found["status"], "warning", "{found}");
        expect_link(l, t);
    }
    for root in &roots {
        expect_link(&root.join("live-skill"), &live);
        assert!(root.join("regular-skill").is_dir());
        expect_file(&root.join("regular-skill/notes.txt"), "operator bytes");
        expect_link(
            &root.join("regular-skill/nested"),
            &base.join("missing-nested"),
        );
    }
    expect_file(&live.join("SKILL.md"), "live skill bytes");
    expect_link(&home_link, &home_target);
    for l in &links {
        fs::remove_file(l).expect("remove dangling link");
    }
    let healthy = rows(&invoke(&["doctor", "--json"]));
    expect_status(&healthy, "artifacts-skills", "ok");
    let healthy_plain = invoke(&["doctor", "--format", "plain"]);
    let text = utf8(healthy_plain.stdout);
    let healthy_line = text
        .lines()
        .any(|l| l.starts_with("artifacts-skills\tok\t"));
    assert!(healthy_line, "{text}");
}
/// Corrupt an unrelated B-tree page, leaving the header/schema ledger readable.
fn corrupt_unrelated_data_page(fixture: &WorkCheckout) {
    let database = fixture.home.join(".orbit/orbit.db");
    let offset = {
        let db = Connection::open(&database).expect("fixture DB");
        db.execute_batch("CREATE TABLE doctor_probe(value TEXT); INSERT INTO doctor_probe VALUES('data'); PRAGMA wal_checkpoint(TRUNCATE);").expect("fixture data page");
        let page: u64 = db
            .query_row(
                "SELECT rootpage FROM sqlite_master WHERE name = 'doctor_probe'",
                [],
                |r| r.get(0),
            )
            .expect("table root page");
        let page_size: u64 = db
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .expect("page size");
        (page - 1) * page_size
    };
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(&database)
        .expect("fixture DB bytes");
    file.seek(SeekFrom::Start(offset))
        .expect("data page offset");
    file.write_all(&[0]).expect("invalid B-tree page type");
}

#[test]
fn doctor_unknown_check_suggests_listing_valid_checks() {
    if in_child("doctor::doctor_unknown_check_suggests_listing_valid_checks") {
        return;
    }
    let f = WorkCheckout::new();
    run_ok(
        &f,
        &["workspace", "init", "--name", "doctor-check-recovery"],
    );

    let listed = run_ok(&f, &["doctor", "--json"]);
    let listed_rows = rows(&listed);
    let database = row(&listed_rows, "database");

    let selected = run_ok(&f, &["doctor", "--check", "database", "--json"]);
    let selected: Value = serde_json::from_slice(&selected.stdout).expect("selected check JSON");
    assert_eq!(selected["check"], database["check"]);
    assert_eq!(selected["status"], database["status"]);
    assert_eq!(selected["message"], database["message"]);
    assert_eq!(selected["remediation"], database["remediation"]);

    let text = run(&f, &["doctor", "--check", "missing-check"]);
    assert_eq!(text.status.code(), Some(1), "{text:?}");
    let text_error = String::from_utf8_lossy(&text.stderr);
    has(&text_error, "invalid input");
    has(&text_error, "missing-check");
    has(&text_error, "orbit doctor --json");

    let json = run(&f, &["doctor", "--check", "missing-check", "--json"]);
    assert_eq!(json.status.code(), Some(1), "{json:?}");
    assert!(json.stdout.is_empty(), "{json:?}");
    let error: Value = serde_json::from_slice(&json.stderr).expect("JSON error");
    assert_eq!(error["code"], "invalid_input", "{error}");
    let message = error["error"].as_str().expect("error message");
    assert!(message.contains("missing-check"), "{message}");
    assert!(message.contains("orbit doctor --json"), "{message}");
}

#[test]
fn search_index_doctor_checks_local_coverage_on_owner_and_replica() {
    if in_child("doctor::search_index_doctor_checks_local_coverage_on_owner_and_replica") {
        return;
    }
    let scratch = std::env::var_os("HOME").expect("isolated test home");
    let owner = WorkCheckout::new_in(scratch.as_ref());
    let replica = WorkCheckout::new_in(scratch.as_ref());
    let orbit_dir = |fixture: &WorkCheckout| fixture.work.join(".orbit");
    for (fixture, name) in [(&owner, "coverage-owner"), (&replica, "coverage-replica")] {
        command(fixture)
            .current_dir(&fixture.home)
            .arg("--root")
            .arg(orbit_dir(fixture))
            .args([
                "init",
                "--non-interactive",
                "--machine-name",
                name,
                "--task-prefix",
                "DC",
            ])
            .assert()
            .success();
    }
    let cli = |fixture: &WorkCheckout, args: &[&str]| {
        let root = orbit_dir(fixture);
        let mut cmd = vec!["--root", root.to_str().unwrap()];
        cmd.extend(args);
        run_ok(fixture, &cmd)
    };
    let json = |fixture: &WorkCheckout, args: &[&str]| -> Value {
        serde_json::from_slice(&cli(fixture, args).stdout).unwrap()
    };
    let coverage = |fixture| {
        cli(fixture, &["task", "list"]);
        json(fixture, &["doctor", "--check", "search-index", "--json"])
    };
    let rebuild = |fixture| json(fixture, &["search", "reindex", "--json"]);

    cli(&owner, &["workspace", "init", "--name", "coverage"]);
    let registration = json(&owner, &["workspace", "show", "--json"]);
    let owner_id = registration["workspace"]["owner_machine_id"]
        .as_str()
        .unwrap();
    let task = json(
        &owner,
        &[
            "task",
            "add",
            "--title",
            "Coverage marker",
            "--complexity",
            "low",
            "--json",
        ],
    );
    let index = orbit_dir(&owner).join("state/semantic.db");
    fs::rename(&index, index.with_extension("old")).expect("set aside the generated search index");
    let missing = coverage(&owner);
    assert_eq!(missing["status"], "warning", "{missing}");
    msg_has(&missing, "0 indexed tasks / 1 stored tasks");
    fix_has(&missing, "orbit search reindex");
    assert_eq!(rebuild(&owner)["tasks"], 1);
    assert_eq!(coverage(&owner)["status"], "ok");
    let found = json(
        &owner,
        &["search", "Coverage marker", "--kind", "task", "--json"],
    );
    assert_eq!(found["results"][0]["id"], task["id"]);

    cli(
        &replica,
        &[
            "workspace",
            "init",
            "--name",
            "coverage",
            "--role",
            "replica",
            "--owner",
            owner_id,
        ],
    );
    // Give the replica an existing local bundle and its registry entry.
    let owner_tasks = orbit_dir(&owner).join("tasks");
    let replica_tasks = orbit_dir(&replica).join("tasks");
    let partition = "workspaces/ws_coverage";
    let task_id = task["id"].as_str().unwrap();
    mkdir(&replica_tasks.join(partition));
    fs::rename(
        owner_tasks.join(partition).join(task_id),
        replica_tasks.join(partition).join(task_id),
    )
    .unwrap();
    fs::copy(
        owner_tasks.join("index.sqlite"),
        replica_tasks.join("index.sqlite"),
    )
    .unwrap();
    assert_eq!(rebuild(&replica)["tasks"], 1);
    let rebuilt = coverage(&replica);
    assert_eq!(rebuilt["status"], "ok", "{rebuilt}");
    msg_has(&rebuilt, "1 indexed tasks / 1 stored tasks");
    assert!(rebuilt["remediation"].is_null(), "{rebuilt}");
    assert_eq!(
        json(&replica, &["task", "list", "--json"]),
        serde_json::json!([])
    );
}

/// Initialize a workspace named `name` under `<checkout>/.orbit` with no task
/// written, so no search index file exists yet. Returns that root.
fn init_workspace_without_tasks(fixture: &WorkCheckout, name: &str) -> std::path::PathBuf {
    let root = fixture.work.join(".orbit");
    let root_arg = root.to_str().unwrap();
    command(fixture)
        .current_dir(&fixture.home)
        .args([
            "--root",
            root_arg,
            "init",
            "--non-interactive",
            "--machine-name",
            name,
            "--task-prefix",
            "FRS",
        ])
        .assert()
        .success();
    run_ok(
        fixture,
        &["--root", root_arg, "workspace", "init", "--name", name],
    );
    root
}

#[test]
fn search_index_doctor_is_ok_on_a_fresh_workspace_before_any_task() {
    if in_child("doctor::search_index_doctor_is_ok_on_a_fresh_workspace_before_any_task") {
        return;
    }
    let fixture = WorkCheckout::new();
    let root = init_workspace_without_tasks(&fixture, "fresh-index");
    let index = root.join("state/semantic.db");
    assert!(!index.exists(), "a fresh workspace has no index file yet");
    let out = run_ok(
        &fixture,
        &[
            "--root",
            root.to_str().unwrap(),
            "doctor",
            "--check",
            "search-index",
            "--json",
        ],
    );
    let row: Value = serde_json::from_slice(&out.stdout).expect("search-index JSON");
    assert_eq!(row["status"], "ok", "{row}");
    assert!(!index.exists(), "the diagnostic does not create the index");
}

#[cfg(unix)]
#[test]
fn search_index_doctor_warns_when_a_fresh_index_is_a_symlink_loop() {
    if in_child("doctor::search_index_doctor_warns_when_a_fresh_index_is_a_symlink_loop") {
        return;
    }
    let fixture = WorkCheckout::new();
    let root = init_workspace_without_tasks(&fixture, "looping-index");
    let index = root.join("state/semantic.db");
    link(std::path::Path::new("semantic.db"), &index);

    let out = run_ok(
        &fixture,
        &[
            "--root",
            root.to_str().unwrap(),
            "doctor",
            "--check",
            "search-index",
            "--json",
        ],
    );
    let row: Value = serde_json::from_slice(&out.stdout).expect("search-index JSON");
    assert_eq!(row["status"], "warning", "{row}");
    msg_has(&row, "cannot read search index");
}

#[cfg(unix)]
#[test]
fn search_index_doctor_warns_when_a_fresh_index_file_is_unreadable() {
    if in_child("doctor::search_index_doctor_warns_when_a_fresh_index_file_is_unreadable") {
        return;
    }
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
    let fixture = WorkCheckout::new();
    let root = init_workspace_without_tasks(&fixture, "unreadable-index");
    let index = root.join("state/semantic.db");
    put(&index, "");
    set_mode(&index, 0o000);
    let out = run_ok(
        &fixture,
        &[
            "--root",
            root.to_str().unwrap(),
            "doctor",
            "--check",
            "search-index",
            "--json",
        ],
    );
    let row: Value = serde_json::from_slice(&out.stdout).expect("search-index JSON");
    assert_eq!(row["status"], "warning", "{row}");
    msg_has(&row, "orbit search reindex");
}

#[test]
fn default_doctor_checks_schema_and_deep_detects_corrupt_data() {
    if in_child("doctor::default_doctor_checks_schema_and_deep_detects_corrupt_data") {
        return;
    }
    let f = WorkCheckout::new();
    let initial = rows(&doctor(&f, &[]));
    expect_status(&initial, "database", "ok");
    corrupt_unrelated_data_page(&f);
    let cheap = rows(&doctor(&f, &[]));
    expect_status(&cheap, "database", "ok");
    let deep = doctor(&f, &["--deep"]);
    let code = deep.status.code();
    assert_eq!(code, Some(1), "deep failure exit: {deep:?}");
    let deep_rows = rows(&deep);
    expect_status(&deep_rows, "database", "error");
    let selected = run(&f, &["doctor", "--deep", "--check", "database", "--json"]);
    assert_eq!(
        selected.status.code(),
        Some(1),
        "selected failure exit: {selected:?}"
    );
    let selected: Value = serde_json::from_slice(&selected.stdout).expect("single check JSON");
    let failed = row(&deep_rows, "database");
    assert_eq!(selected["message"], failed["message"]);
    assert_eq!(selected["remediation"], failed["remediation"]);
    let detail = run(&f, &["doctor", "--deep", "--check", "database"]);
    assert_eq!(detail.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&detail.stdout).contains(failed["message"].as_str().unwrap()));

    for diagnostics in [&cheap, &deep_rows] {
        assert!(!diagnostics.is_empty());
        for d in diagnostics {
            let has_duration = d["duration_ms"].as_u64().is_some();
            assert!(has_duration, "duration_ms missing: {d}");
        }
    }
    let listed = run(&f, &["audit", "list", "--limit", "50", "--json"]);
    let events: Vec<Value> = serde_json::from_slice(&listed.stdout)
        .unwrap_or_else(|e| panic!("audit JSON: {e}; {listed:?}"));
    let failed = events
        .iter()
        .find(|e| e["command"] == "doctor" && e["exit_code"] == 1);
    let failed = failed.unwrap_or_else(|| panic!("failed doctor audit row missing: {events:?}"));
    let message = failed["error_message"].as_str().unwrap_or_default();
    // Provider checks also fail without crews' CLIs, so name `database` among failures.
    let names = message
        .strip_prefix(DOCTOR_FINDINGS_MESSAGE_PREFIX)
        .and_then(|x| x.split_once('('))
        .and_then(|(_, r)| r.split_once(')'))
        .map(|(n, _)| n)
        .unwrap_or_default();
    let named = names.split(", ").any(|n| n == "database");
    assert!(named, "audit must name database: {failed}");
    // The report only observes, so the writable commands above installed the
    // job definitions it can now see; compare the table with a report taken
    // in that same state.
    let settled_rows = rows(&doctor(&f, &["--deep"]));
    let table = run(&f, &["doctor", "--deep", "--format", "table"]);
    assert_eq!(table.status.code(), Some(1));
    let stdout = utf8(table.stdout);
    let (_, findings) = stdout.split_once("Findings:").expect("CLI findings");
    // An `info` row is a fact about the setup, not a finding.
    for d in settled_rows
        .iter()
        .filter(|d| d["status"] != "ok" && d["status"] != "info")
    {
        has(findings, d["check"].as_str().unwrap());
        if let Some(fix) = d["remediation"].as_str() {
            has(findings, &format!("Fix: {fix}"));
        }
    }
    let db_line = |out: Output| {
        utf8(out.stdout)
            .lines()
            .find(|l| l.starts_with("database\t"))
            .unwrap()
            .to_string()
    };
    let piped = run(&f, &["doctor", "--deep"]);
    let explicit = run(&f, &["doctor", "--deep", "--format", "plain"]);
    assert_eq!(db_line(piped), db_line(explicit));
}
#[cfg(unix)]
#[test]
fn permission_remediation_repairs_legacy_state_and_preserves_excluded_trees() {
    use std::os::unix::fs::symlink;
    let f = WorkCheckout::new();
    doctor(&f, &[]);
    let global = f.home.join(".orbit");
    let workspace = f.work.join(".orbit");
    // A store wide enough that the scan splits its task directories across
    // threads; the writable and excluded trees sit in different runs.
    let wide = global.join("tasks/workspaces/wide");
    for index in 0..80 {
        mkdir(&wide.join(format!("ORB-{index:05}")));
    }
    let legacy = [
        global.clone(),
        global.join("tasks"),
        global.join("tasks/workspaces/legacy/artifacts/files/validation/claim-legacy"),
        wide.join("ORB-00003/artifacts"),
        wide.join("ORB-00077/artifacts/files"),
        global.join("state/logs/legacy"),
        global.join("frictions/legacy"),
        workspace.clone(),
        workspace.join("tasks/legacy"),
        workspace.join("state/legacy"),
        workspace.join("frictions/legacy"),
    ];
    for path in &legacy {
        mkdir(path);
        set_mode(path, 0o775);
    }
    let excluded = [
        global.join("state/worktrees"),
        global.join("state/worktrees/run/nested"),
        global.join("tasks/target"),
        global.join("tasks/target/nested"),
        wide.join("ORB-00040/target"),
        workspace.join("state/worktrees"),
        workspace.join("state/worktrees/run/nested"),
        workspace.join("state/legacy/target"),
        workspace.join("state/legacy/target/nested"),
        f.temp.path().join("outside"),
    ];
    for path in &excluded {
        mkdir(path);
        set_mode(path, 0o777);
    }
    let cache = global.join("cache");
    if cache.exists() {
        fs::rename(&cache, f.temp.path().join("retained-cache")).expect("retain cache");
    }
    symlink(excluded.last().unwrap(), &cache).expect("linked scan subtree root");
    symlink(excluded.last().unwrap(), global.join("state/linked")).expect("external link");
    let file = global.join("state/legacy-file");
    put(&file, "retained");
    set_mode(&file, 0o666);
    let before = rows(&doctor(&f, &[]));
    expect_status(&before, "state-directory-permissions", "warning");
    let warning = row(&before, "state-directory-permissions");
    let remediation = warning["remediation"]
        .as_str()
        .expect("runnable remediation");
    let runnable = remediation.split('`').nth(1).expect("repair command");
    let args: Vec<&str> = runnable
        .strip_prefix("orbit ")
        .expect("Orbit repair")
        .split_whitespace()
        .collect();
    let mut repair_args = args.clone();
    repair_args.push("--json");
    let repaired = run(&f, &repair_args);
    let after = rows(&repaired);
    expect_status(&after, "fix-state-directory-permissions", "ok");
    expect_status(&after, "state-directory-permissions", "ok");
    for path in &legacy {
        expect_mode(path, 0o700);
    }
    for path in &excluded {
        expect_mode(path, 0o777);
    }
    expect_mode(&file, 0o666);
    expect_file(&file, "retained");
    let repeated = rows(&doctor(&f, &["--fix-state-directory-permissions"]));
    expect_status(&repeated, "state-directory-permissions", "ok");
    expect_status(&repeated, "fix-state-directory-permissions", "ok");
    for path in &excluded {
        expect_mode(path, 0o777);
    }
}
/// Manual performance fixture: 1 GiB SQLite table and 50k directories; keep out of routine CI.
#[test]
#[ignore = "large doctor performance fixture; run with --ignored --nocapture"]
fn default_doctor_large_store_and_worktrees_under_five_seconds() {
    if in_child("doctor::default_doctor_large_store_and_worktrees_under_five_seconds") {
        return;
    }
    let f = WorkCheckout::new();
    let initial = rows(&doctor(&f, &[]));
    expect_status(&initial, "database", "ok");
    let database = f.home.join(".orbit/orbit.db");
    {
        let db = Connection::open(&database).expect("fixture DB");
        let inserts = "INSERT INTO doctor_large VALUES(zeroblob(268435456)); ".repeat(4);
        db.execute_batch(&format!("PRAGMA synchronous=OFF; PRAGMA wal_autocheckpoint=0; CREATE TABLE doctor_large(value BLOB); BEGIN; {inserts} COMMIT; PRAGMA wal_checkpoint(TRUNCATE);")).expect("real 1 GiB database pages");
    }
    let bytes = fs::metadata(&database).expect("database size").len();
    assert!(bytes >= 1 << 30, "{bytes}");
    // Restrict only the small Orbit-owned fixture tree before adding writable excluded contents.
    #[cfg(unix)]
    for root in [f.home.join(".orbit"), f.work.join(".orbit")] {
        restrict_fixture_directories(&root);
    }
    let worktrees = f.work.join(".orbit/state/worktrees");
    let target = worktrees.join("run/target");
    for index in 0..50_000 {
        let path = if index < 10_000 {
            target.join(index.to_string())
        } else {
            worktrees.join(format!("checkout-{index}"))
        };
        mkdir(&path);
        #[cfg(unix)]
        set_mode(&path, 0o777);
    }
    #[cfg(unix)]
    for container in [
        &f.work.join(".orbit/state"),
        &worktrees,
        &worktrees.join("run"),
    ] {
        set_mode(container, 0o700);
    }
    // Initialize the settled generation so timing measures doctor, not rehashing a debug image.
    let init = run(&f, &["config", "set", "review.timing", "off"]);
    let init_ok = init.status.success();
    assert!(init_ok, "fixture config writer failed: {init:?}");
    let start = Instant::now();
    let output = doctor(&f, &[]);
    let elapsed = start.elapsed();
    let diagnostics = rows(&output);
    expect_status(&diagnostics, "database", "ok");
    expect_status(&diagnostics, "state-directory-permissions", "ok");
    if let Some(scratch) = std::env::var_os("ORBIT_SCRATCH_DIR") {
        let report = serde_json::json!({"database_bytes": bytes, "worktree_directories": 50000, "target_directories": 10000, "elapsed_ms": elapsed.as_millis(), "checks": diagnostics});
        fs::write(
            std::path::PathBuf::from(scratch).join("doctor-performance.json"),
            serde_json::to_vec_pretty(&report).expect("benchmark JSON"),
        )
        .expect("record benchmark");
    }
    let fast = elapsed < Duration::from_secs(5);
    assert!(
        fast,
        "default doctor took {elapsed:?} with 1 GiB DB and 50k dirs"
    );
}
#[cfg(unix)]
fn restrict_fixture_directories(path: &std::path::Path) {
    set_mode(path, 0o700);
    for entry in fs::read_dir(path).expect("fixture children") {
        let entry = entry.expect("fixture entry");
        if entry.file_type().expect("fixture entry type").is_dir() {
            restrict_fixture_directories(&entry.path());
        }
    }
}

fn render_fixture(case: &str) -> RenderFixtureOutput {
    let logs = tempfile::tempdir_in(test_env::canonical_temp_dir()).expect("child logs");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["--exact", "doctor::render_fixture_child", "--nocapture"])
        .env("ORBIT_DOCTOR_RENDER_CASE", case);
    let output =
        test_env::run_child_test(&mut command, "doctor::render_fixture_child", logs.path());
    test_env::assert_child_test_passed(
        "doctor::render_fixture_child",
        output.status,
        &output.stdout,
        &output.stderr,
    );
    let stdout = utf8(output.stdout);
    let after = stdout.split_once("BEGIN_DOCTOR\n").expect("start marker").1;
    let (stdout_body, _) = after.split_once("END_DOCTOR").expect("end marker");
    let stderr = utf8(output.stderr);
    let after = stderr
        .split_once("BEGIN_DOCTOR_STDERR\n")
        .expect("stderr start marker")
        .1;
    let (stderr_body, _) = after
        .split_once("END_DOCTOR_STDERR\n")
        .expect("stderr end marker");
    RenderFixtureOutput {
        stdout: stdout_body.to_string(),
        stderr: stderr_body.to_string(),
    }
}
#[test]
fn render_fixture_child() {
    use crate::output::{
        payload::{Block, Payload},
        sink::{FormatArg, OutputSink, SinkEnv},
        table::{Column, Table},
    };
    use orbit_core::app::doctor::{WorkspaceDoctorResult, WorkspaceDoctorStatus as Status};
    let Ok(case) = std::env::var("ORBIT_DOCTOR_RENDER_CASE") else {
        return;
    };
    let make =
        |check: &str, status: Status, message: &str, fix: Option<&str>| WorkspaceDoctorResult {
            check_name: check.into(),
            status,
            message: message.into(),
            remediation: fix.map(Into::into),
            duration_ms: 0,
        };
    let mut rows = vec![
        make(
            "index",
            Status::Warning,
            WARNING_MESSAGE,
            Some("orbit index refresh"),
        ),
        make("database", Status::Ok, "Database is healthy", None),
        make("review", Status::Error, ERROR_MESSAGE, Some(FIX)),
    ];
    if case == "ok" {
        for r in &mut rows {
            r.status = Status::Ok;
            r.remediation = None;
        }
    }
    let mut table = Table::new(vec![
        Column::new("CHECK").fixed(),
        Column::new("STATUS").fixed(),
        Column::new("DETAILS"),
    ]);
    for r in &rows {
        let status = match r.status {
            Status::Ok => "OK",
            Status::Warning => "WARN",
            Status::Error => "ERROR",
            Status::Skipped => "SKIP",
            Status::Info => "INFO",
        };
        let detail = r.remediation.as_ref().map_or_else(
            || r.message.clone(),
            |fix| format!("{} | Action: {fix}", r.message),
        );
        table.add_row(vec![
            comfy_table::Cell::new(&r.check_name),
            comfy_table::Cell::new(status),
            comfy_table::Cell::new(detail),
        ]);
    }
    let doc = serde_json::Value::Array(
        rows.iter()
            .map(orbit_core::app::doctor::doctor_row_json)
            .collect(),
    );
    let mode = match case.as_str() {
        "plain" => FormatArg::Plain,
        "json" => FormatArg::Json,
        _ => FormatArg::Table,
    };
    let columns = if case == "wide" {
        "240"
    } else if case == "narrow" {
        "32"
    } else {
        "48"
    };
    let sink = OutputSink::resolve(
        true,
        &SinkEnv {
            columns: Some(columns.into()),
            no_color: (case != "plain").then(|| "1".into()),
            ..SinkEnv::default()
        },
        None,
        Some(mode),
        false,
    );
    if case == "plain" {
        assert!(!sink.color_allowed(), "explicit plain must disable styling");
    }
    writeln!(std::io::stdout(), "BEGIN_DOCTOR").expect("start marker");
    writeln!(std::io::stderr(), "BEGIN_DOCTOR_STDERR").expect("stderr start marker");
    crate::output::common::render::emit(
        Payload::blocks(
            doc,
            vec![
                Block::table(table),
                crate::output::doctor::findings_block(rows),
            ],
        )
        .into(),
        &sink,
    )
    .expect("emit");
    writeln!(std::io::stderr(), "END_DOCTOR_STDERR").expect("stderr end marker");
    writeln!(std::io::stdout(), "END_DOCTOR").expect("end marker");
}
#[test]
fn terminal_findings_preserve_messages_commands_and_one_line_rows() {
    let rendered = render_fixture("mixed");
    let stdout = rendered.stdout;
    let stderr = rendered.stderr;
    let (table, findings) = stdout
        .split_once("\nFindings:\n")
        .expect("findings below table");
    let n = table.lines().count();
    assert_eq!(n, 4, "one-line rows: {table}");
    has(table, "database  OK");
    assert!(table.contains('…'), "fixture must truncate: {table}");
    let ordered = findings.find("review  ERROR").unwrap() < findings.find("index  WARN").unwrap();
    assert!(ordered, "{findings}");
    let collapsed = findings.split_whitespace().collect::<Vec<_>>().join(" ");
    let stderr_collapsed = stderr.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(
        stderr.matches("Table details shortened").count(),
        1,
        "doctor prints the shared shortening hint once on stderr: {stderr}"
    );
    assert!(
        !stdout.contains("Table details shortened"),
        "doctor stdout contains only the table and findings: {stdout}"
    );
    for message in [ERROR_MESSAGE, WARNING_MESSAGE] {
        has(&collapsed, message);
    }
    has(findings, "  Fix: orbit index refresh");
    has(
        findings,
        "  Fix: orbit auto-task recover\n    delivery-code-review",
    );
    assert!(
        !findings.lines().any(|l| l.starts_with("Fix:")),
        "Fix must share the finding's indent, not column 0: {findings}"
    );
    assert!(!findings.contains("database"), "{findings}");
    for line in findings.lines().filter(|l| !l.starts_with("Table details")) {
        assert!(line.chars().count() <= 48, "line exceeds width: {line}");
    }
    has(&stderr_collapsed, "--format plain or --json");
    let narrow = render_fixture("narrow");
    assert!(
        !narrow.stdout.lines().any(|l| l == format!("  Fix: {FIX}")),
        "over-width action must wrap: {}",
        narrow.stdout
    );
    has(
        &narrow.stdout,
        "  Fix: orbit auto-task recover\n    delivery-code-review",
    );
    for line in narrow
        .stdout
        .lines()
        .filter(|l| !l.starts_with("Findings:"))
    {
        assert!(
            line.chars().count() <= 32,
            "line exceeds narrow width: {line}"
        );
    }
    assert_eq!(
        narrow.stderr.matches("Table details shortened").count(),
        1,
        "narrow doctor output reports the hint on stderr: {}",
        narrow.stderr
    );
    let wide = render_fixture("wide");
    has(&wide.stdout, ERROR_MESSAGE);
    assert!(
        wide.stdout.lines().any(|l| l == format!("  Fix: {FIX}")),
        "sufficient width keeps action on one line: {}",
        wide.stdout
    );
    assert!(
        !wide.stdout.contains("Table details shortened")
            && !wide.stderr.contains("Table details shortened"),
        "a fitting doctor table has no shortening hint: {wide:?}"
    );
    let ok = render_fixture("ok");
    assert!(!ok.stdout.contains("Table details shortened"), "{ok:?}");
    assert_eq!(
        ok.stdout.lines().filter(|line| !line.is_empty()).count(),
        4,
        "{ok:?}"
    );
    assert_eq!(
        ok.stderr.matches("Table details shortened").count(),
        1,
        "{ok:?}"
    );
    let ok_collapsed = ok.stderr.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        !ok.stdout.contains("Findings:") && ok_collapsed.contains("--format plain or --json"),
        "{ok:?}"
    );
}
#[test]
fn findings_leave_plain_and_json_documents_unchanged() {
    let plain = render_fixture("plain");
    assert_eq!(plain.stdout.lines().count(), 3, "{}", plain.stdout);
    has(
        &plain.stdout,
        &format!("review\tERROR\t{ERROR_MESSAGE} | Action: {FIX}"),
    );
    assert!(!plain.stdout.contains("Findings:"), "{}", plain.stdout);
    assert!(
        !plain.stderr.contains("Table details shortened"),
        "{plain:?}"
    );
    let json: Value = serde_json::from_str(&render_fixture("json").stdout).expect("JSON document");
    assert_eq!(json[2]["message"], ERROR_MESSAGE, "{json}");
    assert_eq!(json[2]["remediation"], FIX, "{json}");
    assert_eq!(json.as_array().unwrap().len(), 3, "{json}");
}
/// Doctor names the worker CPU ceiling, or says there is none [ORB-15196].
#[cfg(target_os = "linux")]
#[test]
fn doctor_reports_the_worker_cpu_quota() {
    let f = WorkCheckout::new();
    let unset_rows = rows(&doctor(&f, &[]));
    let unset = row(&unset_rows, "worker-containment");
    assert_eq!(unset["status"], "info", "{unset}");
    msg_has(unset, "CPUQuota is not set");
    let global = global_dir(&f);
    put(
        &global.join("config.toml"),
        "[machine]\nworker_cpu_quota = 300\n",
    );
    let set_rows = rows(&doctor(&f, &[]));
    let set = row(&set_rows, "worker-containment");
    assert_eq!(set["status"], "ok", "{set}");
    msg_has(set, "CPUQuota=300%");
}
/// A retired key is reported with its file; the fix removes only it, backs up once, and is idempotent.
#[test]
fn doctor_lists_a_retired_config_key_and_the_fix_removes_only_that_key() {
    let f = WorkCheckout::new();
    let global_body = "[workflow]\nbase_branch = \"main\"\n";
    let workspace_body = "# keep this note\n[workflow]\nbase_branch = \"agent-main\"\nsystem_crew = \"sol\"\n\n[plugin]\nlegacy_callback_identity = true\n\n[lease]\nenabled = false\n\n[task.approval]\ndelegate_approval = true\n\n[workflow.future]\nenabled = true\n\n[plugins.future]\narbitrary = { nested = true }\n\n[future]\n";
    let (_, gc, wc) = write_configs(&f, global_body, workspace_body);
    let reported = doctor(&f, &[]);
    expect_file(&wc, workspace_body);
    expect_file(&gc, global_body);
    assert!(
        backup_names(&f.work.join(".orbit")).is_empty(),
        "diagnosis must not write a backup"
    );
    let reported_rows = rows(&reported);
    let retired: Vec<&Value> = retired_rows(&reported_rows)
        .into_iter()
        .filter(|r| r["status"] == "warning")
        .collect();
    // `[task]` has no registered keys left, so the unknown table is reported whole.
    for key in [
        "workflow.system_crew",
        "lease.enabled",
        "task",
        "workflow.future",
        "future",
    ] {
        assert!(
            retired.iter().any(|r| mentions_key_and_file(r, key, &wc)),
            "doctor names {key} and its file: {reported_rows:?}"
        );
    }
    let callback = retired.iter().any(|r| {
        mentions_key_and_file(r, "plugin.legacy_callback_identity", &wc)
            && r["message"].as_str().is_some_and(|m| m.contains("removed"))
    });
    assert!(
        callback,
        "retired callback reported as removed: {reported_rows:?}"
    );
    expect_no_mentions(&retired, "plugins.future", &wc);
    for r in &retired {
        fix_has(r, "--fix-retired-config-keys");
    }
    assert!(
        !reported_rows
            .iter()
            .any(|r| r["check"] == "fix-retired-config-keys"),
        "report does not run repair"
    );
    let fixed = fix_rows(&f);
    assert_fix_ok(&fixed);
    let repair = row(&fixed, "fix-retired-config-keys");
    for needle in [
        "workflow.system_crew",
        "lease.enabled",
        "plugin.legacy_callback_identity",
    ] {
        msg_has(repair, needle);
    }
    msg_has(repair, &wc.display().to_string());
    let updated = read_str(&wc);
    has(&updated, "# keep this note");
    has(&updated, "base_branch = \"agent-main\"");
    for gone in [
        "legacy_callback_identity",
        "system_crew",
        "enabled",
        "[future]",
        "delegate_approval",
    ] {
        assert!(
            !updated.contains(gone),
            "repair removes only retired keys ({gone}): {updated}"
        );
    }
    let parsed: Value = serde_json::to_value(read_toml(&wc)).expect("json config");
    let nested = parsed["plugins"]["future"]["arbitrary"]["nested"].clone();
    assert_eq!(nested, true, "plugin config survives");
    expect_file(&gc, global_body);
    assert_backup(&f.work.join(".orbit"), workspace_body);
    expect_status(&fixed, "retired-config-keys", "ok");
    let again = assert_repair_settled(&f, &[&wc, &gc], &[&f.work.join(".orbit")]);
    let again_repair = row(&again, "fix-retired-config-keys");
    msg_has(
        again_repair,
        "No retired, deprecated or unknown config keys",
    );
    let bak = f.work.join(".orbit/config.toml.bak");
    expect_bytes(&bak, workspace_body.as_bytes());
}
/// Live `[[review.host_evidence]]` rules survive repair in each layer; only neighbouring unknown keys are removed.
#[test]
fn doctor_retired_repair_keeps_host_evidence_rules_in_each_layer() {
    if in_child("doctor::doctor_retired_repair_keeps_host_evidence_rules_in_each_layer") {
        return;
    }
    const SEATBELT: &str = "[[review.host_evidence]]\nkind = \"host_sandbox_test\"\nname = \"Seatbelt\"\npaths = [\"crates/orbit-exec/**\"]\nos = \"macos\"\ncommand = \"cargo test -p orbit-exec --test seatbelt\"\nartifact = \"evidence/seatbelt-macos.json\"\n";
    const CODEQL: &str = "[[review.host_evidence]]\nkind = \"codeql\"\nname = \"Rust CodeQL (Linux)\"\npaths = [\"**/*.rs\"]\nos = \"linux\"\ncommand = \"scripts/codeql-rust-local.sh\"\nartifact = \"evidence/codeql.json\"\n";
    for (workspace_body, expected) in [
        (
            format!("[review]\nreviewers = 3\n{CODEQL}"),
            vec!["Rust CodeQL (Linux)"],
        ),
        (
            "[review]\nhost_evidence = []\nreviewers = 3\n".to_string(),
            vec![],
        ),
    ] {
        let f = WorkCheckout::new();
        let global_body = format!("[review]\nreviewers = 2\n{SEATBELT}");
        let (gd, gc, wc) = write_configs(&f, &global_body, &workspace_body);
        let wd = f.work.join(".orbit");
        let before = effective_host_evidence(&f);
        assert_eq!(before.0, OperationLayerSource::Workspace, "before repair");
        assert_eq!(before.1, expected, "before repair");
        let reported = rows(&doctor(&f, &[]));
        let retired = retired_rows(&reported);
        assert!(
            retired.iter().all(|r| !r["message"]
                .as_str()
                .unwrap_or_default()
                .contains("review.host_evidence")),
            "live rules not unknown: {reported:?}"
        );
        for config in [&gc, &wc] {
            expect_mentions(&retired, "review.reviewers", config);
        }
        let fixed = fix_rows(&f);
        assert_fix_ok(&fixed);
        assert_eq!(effective_host_evidence(&f), before, "survive repair");
        for (path, original) in [(&gc, &global_body), (&wc, &workspace_body)] {
            let original_doc: toml::Value = toml::from_str(original).expect("original TOML");
            assert_eq!(
                read_toml(path)["review"]["host_evidence"],
                original_doc["review"]["host_evidence"],
                "{}",
                path.display()
            );
            assert!(
                read_toml(path)["review"].get("reviewers").is_none(),
                "{}",
                path.display()
            );
        }
        assert_backup(&gd, &global_body);
        assert_backup(&wd, &workspace_body);
        let again = assert_repair_settled(&f, &[&gc, &wc], &[&gd, &wd]);
        assert_fix_ok(&again);
        assert_eq!(effective_host_evidence(&f), before, "repeat repair");
    }
}

/// The repair preserves translated review values in their original layer and keeps the first backup.
#[test]
#[allow(clippy::print_stderr)] // Name each scenario and its elapsed time in isolated child failure output.
fn doctor_retired_review_repair_preserves_effective_policy() {
    if in_child("doctor::doctor_retired_review_repair_preserves_effective_policy") {
        return;
    }
    for (global, workspace, timing, minutes) in [
        (
            "",
            "[operation]\nreview_policy = 'before-pr'\nreview_minutes = 7\n",
            "before_pr",
            7,
        ),
        (
            "[operation]\nreview_policy = 'before-pr'\nreview_minutes = 11\n",
            "",
            "before_pr",
            11,
        ),
        (
            "[review]\ntiming = 'before_pr'\nminutes = 11\n",
            "[operation]\nreview_policy = 'none'\nreview_minutes = 7\n",
            "off",
            7,
        ),
        (
            "[operation]\nreview_policy = 'before-pr'\nreview_minutes = 11\n",
            "[review]\ntiming = 'off'\nminutes = 9\n",
            "off",
            9,
        ),
        (
            "",
            "[operation]\nreview_policy = 'before-pr'\nreview_minutes = 7\n[review]\ntiming = 'off'\nminutes = 9\n",
            "off",
            9,
        ),
    ] {
        let started = Instant::now();
        eprintln!("scenario: global={global:?}, workspace={workspace:?}");
        let f = WorkCheckout::new();
        let (gd, gp, wp) = write_configs(&f, global, workspace);
        let wd = f.work.join(".orbit");
        let expected = (Value::from(timing), Value::from(minutes));
        expect_review(&f, &expected, "before repair");
        let fixed = fix_rows(&f);
        assert_fix_ok(&fixed);
        expect_review(&f, &expected, "after repair");
        for (path, original) in [(&gp, global), (&wp, workspace)] {
            let doc = read_toml(path);
            for key in ["review_policy", "review_minutes"] {
                assert!(
                    doc.get("operation").and_then(|v| v.get(key)).is_none(),
                    "{key} removed: {}",
                    path.display()
                );
            }
            if original.contains("[operation]") {
                expect_file(&path.with_extension("toml.bak"), original);
            } else {
                expect_file(path, original);
            }
        }
        let again = assert_repair_settled(&f, &[&gp, &wp], &[&gd, &wd]);
        assert_fix_ok(&again);
        assert_eq!(effective_review(&f), expected, "after repeat repair");
        for (path, original) in [(&gp, global), (&wp, workspace)] {
            if original.contains("[operation]") {
                expect_file(&path.with_extension("toml.bak"), original);
            }
        }
        eprintln!("scenario elapsed: {:?}", started.elapsed());
    }
}
/// An after-landing policy requires operator migration; refusal precedes every write and backup.
#[test]
#[allow(clippy::print_stderr)] // Name each scenario and its elapsed time in isolated child failure output.
fn doctor_retired_review_repair_refuses_after_landing_before_any_write() {
    if in_child("doctor::doctor_retired_review_repair_refuses_after_landing_before_any_write") {
        return;
    }
    for (global, workspace) in [
        (
            "[workflow]\nsystem_crew = 'sol'\n",
            "[operation]\nreview_policy = 'after-landing'\nreview_minutes = 7\n",
        ),
        (
            "[operation]\nreview_policy = 'after-landing'\n",
            "[operation]\nreview_policy = 'none'\n",
        ),
        (
            "[operation]\nreview_policy = 'after-landing'\n",
            "[review]\ntiming = 'off'\n",
        ),
    ] {
        let started = Instant::now();
        eprintln!("scenario: global={global:?}, workspace={workspace:?}");
        let f = WorkCheckout::new();
        let (gd, gp, wp) = write_configs(&f, global, workspace);
        let before = effective_review(&f);
        let output = doctor(&f, &["--fix-retired-config-keys"]);
        assert!(!output.status.success(), "repair must refuse: {output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        has(&error, "orbit auto-task toggle delivery-code-review");
        expect_file(&gp, global);
        expect_file(&wp, workspace);
        assert!(
            backup_names(&gd).is_empty(),
            "global={global:?} workspace={workspace:?}"
        );
        assert!(
            backup_names(&f.work.join(".orbit")).is_empty(),
            "global={global:?} workspace={workspace:?}"
        );
        assert_eq!(effective_review(&f), before, "refused scenario");
        eprintln!("scenario elapsed: {:?}", started.elapsed());
    }
}
/// [ORB-16775] Consolidated families are rewritten in the file that set them; effective values are unchanged.
#[test]
fn doctor_retired_repair_rewrites_consolidated_key_families() {
    if in_child("doctor::doctor_retired_repair_rewrites_consolidated_key_families") {
        return;
    }
    const KEYS: [&str; 5] = [
        "workflow.purpose_crews.review",
        "workflow.purpose_crews.final_recovery",
        "workflow.purpose_crews.sweep_tasks",
        "review.timing",
        "machine.worker_containment",
    ];
    let f = WorkCheckout::new();
    let global = "[workflow]\nfinal_recovery_crews = [\"sol\"]\n\n[workflow.validation_env]\nlogin_shell = false\n\n[machine]\nworker_containment = false\n";
    let workspace = "# keep this note\n[operation]\nreview_crew = [\"sol\", \"grok\"]\n\n[review]\nbefore_landing = false\n\n[workflow.purpose_crews]\nci_failure_sweep = [\"sol\"]\nmerged_head_repair = [\"sol\"]\n\n[workflow.validation_env]\ninteractive = false\n";
    let (gd, gp, wp) = write_configs(&f, global, workspace);
    let effective = || KEYS.map(|key| config_value(&f, key));
    let before = effective();
    assert_eq!(
        before,
        [
            serde_json::json!(["grok", "sol"]),
            serde_json::json!(["sol"]),
            serde_json::json!(["sol"]),
            serde_json::json!("off"),
            serde_json::json!("off")
        ],
        "deprecated spellings load"
    );
    let fixed = fix_rows(&f);
    assert_fix_ok(&fixed);
    expect_status(&fixed, "retired-config-keys", "ok");
    assert_eq!(effective(), before, "repair keeps every effective value");
    let g = read_toml(&gp);
    let v = g["workflow"]["purpose_crews"]["final_recovery"].clone();
    assert_eq!(v, toml::Value::Array(vec!["sol".into()]));
    assert!(g["workflow"].get("final_recovery_crews").is_none());
    // The shell probe is fixed [ORB-22808]: its switches are deleted, not
    // translated.
    let probe = |doc: &toml::Value, key: &str| {
        doc["workflow"]
            .get("validation_env")
            .and_then(|table| table.get(key))
            .cloned()
    };
    assert_eq!(probe(&g, "login_shell"), None);
    assert_eq!(probe(&g, "shell_probe"), None);
    let v = g["machine"]["worker_containment"].as_str();
    assert_eq!(v, Some("off"));
    let w = read_toml(&wp);
    let v = w["workflow"]["purpose_crews"]["review"].clone();
    assert_eq!(v, toml::Value::Array(vec!["sol".into(), "grok".into()]));
    let v = w["workflow"]["purpose_crews"]["sweep_tasks"].clone();
    assert_eq!(v, toml::Value::Array(vec!["sol".into()]));
    for legacy in ["ci_failure_sweep", "merged_head_repair"] {
        assert!(
            w["workflow"]["purpose_crews"].get(legacy).is_none(),
            "{legacy}"
        );
    }
    assert!(
        w.get("operation")
            .and_then(|v| v.get("review_crew"))
            .is_none()
    );
    let v = w["review"]["timing"].as_str();
    assert_eq!(v, Some("off"));
    assert!(w["review"].get("before_landing").is_none());
    assert_eq!(probe(&w, "interactive"), None);
    assert_eq!(probe(&w, "shell_probe"), None);
    has(&read_str(&wp), "# keep this note");
    assert_backup(&gd, global);
    assert_backup(&f.work.join(".orbit"), workspace);
}
fn effective_review(fixture: &WorkCheckout) -> (Value, Value) {
    (
        config_value(fixture, "review.timing"),
        config_value(fixture, "review.minutes"),
    )
}
/// The review host rules a resolved load gives effect to, with the layer that set them.
fn effective_host_evidence(fixture: &WorkCheckout) -> (OperationLayerSource, Vec<String>) {
    let config = ResolvedConfig::load(
        &orbit_common::Env::capture(),
        &ConfigRoots::new(fixture.home.join(".orbit"), fixture.work.join(".orbit")),
    )
    .expect("resolved config");
    let rules = config.operation.review_host_evidence;
    (
        rules.source,
        rules.value.into_iter().map(|rule| rule.name).collect(),
    )
}
fn mentions_key_and_file(row: &Value, key: &str, file: &std::path::Path) -> bool {
    row["message"].as_str().is_some_and(|message| {
        message.contains(key) && message.contains(&file.display().to_string())
    })
}
fn backup_names(directory: &std::path::Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(directory).expect("config directory") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.starts_with("config.toml.bak") {
            names.push(name);
        }
    }
    names.sort();
    names
}
/// Doctor reports mid-run steering's resolved settings from both config layers.
#[test]
fn doctor_reports_the_resolved_mid_run_steering_settings() {
    let f = WorkCheckout::new();
    let global = global_dir(&f);
    put(
        &global.join("config.toml"),
        "[workflow.mid_run_steering]\nmax_rounds = 3\n",
    );
    put(
        &f.work.join(".orbit/config.toml"),
        "[workflow.mid_run_steering]\nenabled = true\n",
    );
    let all = rows(&doctor(&f, &[]));
    let steering = row(&all, "mid-run-steering");
    assert_eq!(steering["status"], "ok", "{steering}");
    msg_has(steering, "enabled = true");
    msg_has(steering, "max_rounds = 3");
}
#[cfg(unix)]
#[test]
fn doctor_reports_git_protection_refusals_with_their_fix() {
    let f = WorkCheckout::new();
    let git = f.work.join(".git");
    let initial = rows(&doctor(&f, &[]));
    expect_status(&initial, "git-protection", "ok");
    // Git's own interrupted write: a temporary name beside the final one.
    let object = git.join("objects/61/5bfcb2ad167392037266f1f2dfec4546b37dd6");
    mkdir(object.parent().unwrap());
    put(&object, "loose object");
    fs::hard_link(&object, object.with_file_name("tmp_obj_Ab12Cd")).expect("temp leftover");
    let paired = rows(&doctor(&f, &[]));
    expect_status(&paired, "git-protection", "ok");
    // The fan-out directories are scanned concurrently: names of one inode
    // split across two of them still add up to every name being in the store,
    // while a fan-out object aliased outside `.git` is still refused.
    let split = git.join("objects/62/tmp_obj_Ef34Gh");
    mkdir(split.parent().unwrap());
    fs::hard_link(&object, &split).expect("cross fan-out name");
    expect_status(&rows(&doctor(&f, &[])), "git-protection", "ok");
    let outside_object = f.temp.path().join("outside-object");
    put(&outside_object, "loose object");
    let escaped = git.join("objects/63/9e7b14c3a0f2d5e6b7c8d9e0f1a2b3c4d5e6f7a");
    mkdir(escaped.parent().unwrap());
    fs::hard_link(&outside_object, &escaped).expect("escaped object");
    let escape = rows(&doctor(&f, &[]));
    let refused = row(&escape, "git-protection");
    assert_eq!(refused["status"], "warning", "{refused}");
    msg_has(refused, &escaped.display().to_string());
    msg_has(refused, "`git clone`");
    msg_has(refused, "`--no-hardlinks`");
    fs::remove_file(&escaped).expect("remove escaped object");
    // A hook aliased to a file outside `.git` stays refused.
    let outside = f.temp.path().join("outside-hook");
    put(&outside, "#!/bin/sh\n");
    let hook = git.join("hooks/pre-commit");
    fs::hard_link(&outside, &hook).expect("aliased hook");
    let report = rows(&doctor(&f, &[]));
    let refused = row(&report, "git-protection");
    assert_eq!(refused["status"], "warning", "{refused}");
    msg_has(refused, &hook.display().to_string());
    // Cloning cannot unlink this alias, so the message names the copy that does.
    msg_has(refused, "independent copy");
    msg_has(refused, "`mv` the copy over");
    let message = refused["message"].as_str().unwrap_or_default();
    assert!(!message.contains("git clone"), "{refused}");
    fix_has(refused, "remedy the message names");
}
#[test]
fn fs_access_reports_the_shipped_policy_verdicts_for_workspace_relative_paths() {
    let f = WorkCheckout::new();
    for (path, read, modify) in [
        ("src/main.rs", true, true),
        (".orbit/tmp/x", true, true),
        (".orbit/tasks/x", true, false),
        ("src/.env", false, false),
    ] {
        let out = run_ok(&f, &["doctor", "fs-access", "implementer", path, "--json"]);
        let json: Value = serde_json::from_slice(&out.stdout).expect("fs-access JSON");
        assert_eq!(json["policy"], "default", "{json}");
        assert_eq!(json["profile"], "implementer", "{json}");
        assert_eq!(json["path"], path, "{json}");
        assert_eq!(json["read"]["allowed"], read, "{path}: {json}");
        assert_eq!(json["modify"]["allowed"], modify, "{path}: {json}");
        assert!(json["read"]["matched_rule"].is_string(), "{json}");
        let human = run_ok(&f, &["doctor", "fs-access", "implementer", path]);
        let expected = format!("modify:  {}", if modify { "allowed" } else { "denied" });
        has(&String::from_utf8_lossy(&human.stdout), &expected);
    }
}
/// An enabled hourly routine warns when its last success is past three hours; a newer skip does not refresh it.
#[test]
fn doctor_warns_when_routine_last_success_is_stale() {
    if in_child("doctor::doctor_warns_when_routine_last_success_is_stale") {
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("empty-home");
    let repo = temp.path().join("repo");
    let root = temp.path().join("custom-root");
    mkdir(&home);
    mkdir(&repo);
    crate::git_repo::SeededRepo::new(&repo)
        .readme("# routine freshness\n")
        .build();
    let root_arg = root.to_string_lossy().into_owned();
    let run = |args: &[&str]| {
        let mut cmd = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            cmd.env_remove(name);
        });
        cmd.current_dir(&repo)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env_remove("ORBIT_FORMAT")
            .args(args)
            .output()
            .expect("orbit")
    };
    let run_root = |tail: &[&str]| {
        let mut a = vec!["--root", root_arg.as_str()];
        a.extend_from_slice(tail);
        run(&a)
    };
    for tail in [
        "init --non-interactive --machine-name freshness-host --task-prefix FR",
        "workspace init --name routine-freshness",
    ] {
        let args: Vec<&str> = tail.split_whitespace().collect();
        let out = run_root(&args);
        let ok = out.status.success();
        assert!(
            ok,
            "orbit {tail} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let list_routines = || -> Vec<Value> {
        let list = run_root(&["routine", "list", "--format", "json"]);
        let ok = list.status.success();
        assert!(ok, "{}", String::from_utf8_lossy(&list.stderr));
        let parsed: Value = serde_json::from_slice(&list.stdout).expect("routine list JSON");
        parsed["routines"].as_array().expect("routines").clone()
    };
    let routines = list_routines();
    let routine = routines
        .iter()
        .find(|r| {
            r["target"]
                .as_str()
                .is_some_and(|t| t.contains("worktree_gc"))
        })
        .expect("seeded worktree-gc routine");
    let name = routine["name"].as_str().expect("name").to_string();
    let now = chrono::Utc::now();
    let rfc = |ago: chrono::Duration| (now - ago).to_rfc3339();
    let db = Connection::open(root.join("orbit.db")).expect("host database");
    db.execute("INSERT INTO routine_cursors (routine_name, baseline_at, last_slot, updated_at) VALUES (?1, ?2, ?2, ?2)", rusqlite::params![name, rfc(chrono::Duration::hours(5))]).expect("cursor");
    db.execute("INSERT INTO routine_fires (routine_name, slot, attempt, state, run_id, source_workspace, detail, created_at, updated_at) VALUES (?1, ?2, 1, 'succeeded', 'jrun-fresh', 'routine-freshness', NULL, ?3, ?4)", rusqlite::params![name, rfc(chrono::Duration::hours(5)), rfc(chrono::Duration::hours(5)), rfc(chrono::Duration::hours(4))]).expect("old success");
    // With `--root`, this host keeps seeded routines in the global catalog.
    let definition = root.join("routines/worktree_gc.yaml");
    let enabled_yaml = read_str(&definition);
    has(&enabled_yaml, "enabled: true");
    put(
        &definition,
        &enabled_yaml.replacen("enabled: true", "enabled: false", 1),
    );
    let before = rows(&run_root(&["doctor", "--json"]));
    expect_status(&before, "routine-freshness", "ok");
    put(&definition, &enabled_yaml);
    let stale = rows(&run_root(&["doctor", "--json"]));
    expect_status(&stale, "routine-freshness", "warning");
    msg_has(row(&stale, "routine-freshness"), &name);
    db.execute("INSERT INTO routine_fires (routine_name, slot, attempt, state, run_id, source_workspace, detail, created_at, updated_at) VALUES (?1, ?2, 1, 'skipped', NULL, 'routine-freshness', 'missed_run: skip', ?2, ?2)", rusqlite::params![name, rfc(chrono::Duration::minutes(30))]).expect("newer skip");
    let still = rows(&run_root(&["doctor", "--json"]));
    expect_status(&still, "routine-freshness", "warning");
    msg_has(row(&still, "routine-freshness"), &name);
    let routines2 = list_routines();
    let last = routines2
        .iter()
        .find(|r| r["name"] == name)
        .and_then(|r| r.get("last_fire"))
        .expect("last fire");
    assert_eq!(last["detail"], "missed_run: skip", "{last}");
    assert_eq!(last["state"], "skipped", "{last}");
    db.execute(
        "UPDATE routine_fires SET updated_at = ?1 WHERE routine_name = ?2 AND state = 'succeeded'",
        rusqlite::params![rfc(chrono::Duration::hours(1)), name],
    )
    .expect("refresh success");
    let fresh = rows(&run_root(&["doctor", "--json"]));
    expect_status(&fresh, "routine-freshness", "ok");
}
/// A home whose global config routes the default lane to `crew`, on `provider`.
fn routed_crew_fixture(crew: &str, provider: &str) -> WorkCheckout {
    let f = WorkCheckout::new();
    let mut cmd = command(&f);
    cmd.env("ORBIT_SKIP_HOST_PREREQUISITES", "1").args(
        "init --non-interactive --machine-name doctor-host-os --task-prefix DH".split_whitespace(),
    );
    let init = cmd.output().expect("init");
    assert!(init.status.success(), "{init:?}");
    let global = global_dir(&f);
    let routed = format!(
        "[workflow]\ndefault_crew = \"{crew}\"\n\n[crews.{crew}]\nprovider = \"{provider}\"\nmodel = \"fixture\"\n"
    );
    put(&global.join("config.toml"), &routed);
    f
}
fn edit_executor(
    f: &WorkCheckout,
    provider: &str,
    edit: impl FnOnce(&mut serde_yaml::Value),
) -> std::path::PathBuf {
    let path = f
        .home
        .join(".orbit/resources/executors")
        .join(format!("{provider}.yaml"));
    let mut executor: serde_yaml::Value =
        serde_yaml::from_str(&read_str(&path)).expect("seeded executor YAML");
    edit(&mut executor);
    fs::write(
        &path,
        serde_yaml::to_string(&executor).expect("pinned executor YAML"),
    )
    .expect("pinned executor");
    path
}
#[cfg(not(target_os = "macos"))]
#[test]
fn doctor_skips_a_crew_whose_executor_host_os_excludes_this_host() {
    if in_child("doctor::doctor_skips_a_crew_whose_executor_host_os_excludes_this_host") {
        return;
    }
    let f = routed_crew_fixture("muse-wonder", "muse");
    pin_executor_host_os(&f, "muse", &["macos"]);
    let parsed = rows(&doctor(&f, &[]));
    let crew = row(&parsed, "provider:muse-wonder");
    assert_eq!(crew["status"], "skipped", "{crew}");
    msg_has(crew, "unsupported on this OS");
    assert!(
        crew["remediation"].is_null(),
        "unsupported crew gets no install advice: {crew}"
    );
}
/// Set `host_os` on `provider`'s seeded executor, leaving every other field as shipped.
#[cfg(not(target_os = "macos"))]
fn pin_executor_host_os(fixture: &WorkCheckout, provider: &str, host_os: &[&str]) {
    edit_executor(fixture, provider, |executor| {
        executor["spec"]["host_os"] = serde_yaml::Value::Sequence(
            host_os
                .iter()
                .map(|os| serde_yaml::Value::String((*os).to_string()))
                .collect(),
        );
    });
}
/// Point `provider`'s executor at an absent absolute launcher under the fixture root; returns that command.
fn pin_missing_launcher(fixture: &WorkCheckout, provider: &str) -> String {
    let launcher = fixture
        .temp
        .path()
        .join("absent-launchers")
        .join(provider)
        .display()
        .to_string();
    let owned = launcher.clone();
    edit_executor(fixture, provider, move |executor| {
        executor["spec"]["command"] = serde_yaml::Value::String(owned);
    });
    launcher
}
/// A missing CLI is an error with install advice for supported and unrestricted executors alike.
#[test]
fn doctor_keeps_a_missing_cli_an_error_on_a_host_the_executor_supports() {
    if in_child("doctor::doctor_keeps_a_missing_cli_an_error_on_a_host_the_executor_supports") {
        return;
    }
    // Rows: (case, crew, provider). Each row gets a fresh fixture.
    for (case, crew, provider) in [
        ("supported-host", "muse-wonder", "muse"),
        ("unrestricted", "codex-wonder", "codex"),
    ] {
        let f = routed_crew_fixture(crew, provider);
        let launcher = pin_missing_launcher(&f, provider);
        settle_stores(&f);
        let mut cmd = command(&f);
        cmd.env("PATH", f.temp.path()).args(["doctor", "--json"]);
        let out = cmd.output().expect("doctor");
        let parsed = rows(&out);
        let crew_row = row(&parsed, &format!("provider:{crew}"));
        assert_eq!(
            crew_row["status"], "error",
            "{case} {crew}/{provider}: {crew_row}"
        );
        msg_has(crew_row, &format!("CLI '{launcher}' was not found"));
        fix_has(crew_row, &format!("Install the '{launcher}' CLI"));
    }
}
/// Unknown-only files must enter the existing locked, backed-up repair flow.
#[test]
fn doctor_fixes_unknown_config_without_retired_keys() {
    let f = WorkCheckout::new();
    let global_body = "[workflow]\nbase_branc = 'stale'\nbase_branch = 'main'\n";
    let workspace_body = "# keep this note\n[workflow]\nbase_branch = 'agent-main'\n[future]\n";
    let (gd, gc, wc) = write_configs(&f, global_body, workspace_body);
    let diagnosis = rows(&doctor(&f, &[]));
    let typo = diagnosis.iter().any(|r| {
        mentions_key_and_file(r, "workflow.base_branc", &gc)
            && r["message"]
                .as_str()
                .is_some_and(|m| m.contains("workflow.base_branch"))
    });
    assert!(typo, "{diagnosis:?}");
    assert!(
        diagnosis
            .iter()
            .any(|r| mentions_key_and_file(r, "future", &wc)),
        "{diagnosis:?}"
    );
    let repaired = fix_rows(&f);
    expect_status(&repaired, "fix-retired-config-keys", "ok");
    expect_status(&repaired, "retired-config-keys", "ok");
    assert_backup(&gd, global_body);
    assert_backup(&f.work.join(".orbit"), workspace_body);
    let updated = read_toml(&gc);
    assert_eq!(updated["workflow"]["base_branch"].as_str(), Some("main"));
    assert!(updated["workflow"].get("base_branc").is_none());
    let updated_text = read_str(&wc);
    has(&updated_text, "# keep this note");
    assert!(read_toml(&wc).get("future").is_none());
}

fn severity_order(text: &str) -> (bool, bool) {
    let (mut max_rank, mut warn, mut ok_after) = (0, false, false);
    for line in text.lines().filter(|l| l.contains('\t')) {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 2 {
            continue;
        }
        let status = parts[1].to_lowercase();
        let ranks = ["error", "warning", "ok", "info", "skipped"];
        let Some(rank) = ranks.iter().position(|r| r == &status) else {
            continue;
        };
        let in_order = rank >= max_rank;
        assert!(
            in_order,
            "status {} after rank {max_rank}: {line}",
            parts[1]
        );
        max_rank = rank;
        warn = warn || status == "warning";
        ok_after = ok_after || (status == "ok" && warn);
    }
    (warn, ok_after)
}

/// ORB-16960: counts, severity order, `--problems` filters human rows, JSON stays full.
#[test]
fn doctor_prints_summary_count_orders_by_severity_and_filters_problems() {
    if in_child("doctor::doctor_prints_summary_count_orders_by_severity_and_filters_problems") {
        return;
    }
    let f = WorkCheckout::new();
    run_ok(
        &f,
        &[
            "workspace",
            "init",
            "--name",
            "doctor-summary-fixture",
            "--ship-mode",
            "local",
        ],
    );
    let is_summary = |line: &str| line.contains(" failure(s), ") && line.ends_with(" warning(s).");
    // 1. Plain stdout stays tab-separated records; the count is on stderr.
    let plain = run(&f, &["doctor", "--format", "plain"]);
    let stdout = utf8(plain.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| l.contains('\t')).collect();
    assert!(!lines.is_empty(), "doctor output must not be empty");
    assert!(
        !stdout.lines().any(is_summary),
        "summary must not be a plain stdout record: {stdout}"
    );
    assert!(
        utf8(plain.stderr.clone())
            .lines()
            .next()
            .is_some_and(is_summary),
        "summary must be first on stderr: {}",
        utf8(plain.stderr.clone())
    );
    // 2. Introduce a warning via a dangling skill symlink.
    let base = f.work.join(".orbit/skills");
    mkdir(&base);
    #[cfg(unix)]
    link(&base.join("nonexistent"), &base.join("dangling-probe"));
    let table_out = run(&f, &["doctor", "--format", "table"]);
    let table_str = utf8(table_out.stdout);
    let first = table_str.lines().next().unwrap_or("");
    assert!(
        first.starts_with("CHECK") && !is_summary(first),
        "table stdout must start with header: {first}"
    );
    assert!(
        utf8(table_out.stderr)
            .lines()
            .next()
            .is_some_and(is_summary),
        "table path must report count first on stderr"
    );
    // Row ordering in plain output: failures, then warnings, then ok rows.
    let plain_warn = run(&f, &["doctor", "--format", "plain"]);
    let plain_str = utf8(plain_warn.stdout);
    assert!(
        !plain_str.lines().any(is_summary),
        "summary must stay off plain stdout: {plain_str}"
    );
    assert!(
        utf8(plain_warn.stderr)
            .lines()
            .next()
            .is_some_and(is_summary),
        "warning summary must remain first on plain stderr"
    );
    let (seen_warn, seen_ok_after) = severity_order(&plain_str);
    #[cfg(unix)]
    {
        assert!(seen_warn, "should have a warning row: {plain_str}");
        assert!(seen_ok_after, "ok rows after warnings: {plain_str}");
    }
    // 3. --problems keeps only errors and warnings in human output.
    let problems = run(&f, &["doctor", "--problems", "--format", "plain"]);
    for line in utf8(problems.stdout).lines().filter(|l| l.contains('\t')) {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 2 {
            let problem = matches!(parts[1], "ERROR" | "warning" | "error");
            assert!(problem, "--problems only errors/warnings: {line}");
        }
    }
    // 4. Structured formats keep stderr clean and expose the summary counts.
    let json_out = run(&f, &["doctor", "--json"]);
    assert!(
        json_out.status.success(),
        "warning-only doctor: {json_out:?}"
    );
    assert!(json_out.stderr.is_empty(), "--json stderr: {json_out:?}");
    let document: Value = serde_json::from_slice(&json_out.stdout).expect("doctor JSON array");
    assert!(document.is_array(), "doctor JSON shape changed: {document}");
    let normal = rows(&json_out);
    let failures = normal.iter().filter(|row| row["status"] == "error").count();
    let warnings = normal
        .iter()
        .filter(|row| row["status"] == "warning")
        .count();

    let format_json = run(&f, &["doctor", "--format", "json"]);
    assert!(
        format_json.status.success(),
        "warning-only doctor: {format_json:?}"
    );
    assert!(
        format_json.stderr.is_empty(),
        "--format json stderr: {format_json:?}"
    );
    let format_document: Value =
        serde_json::from_slice(&format_json.stdout).expect("doctor --format json array");
    assert!(
        format_document.is_array(),
        "doctor --format json shape changed: {format_document}"
    );

    let ndjson = run(&f, &["doctor", "--format", "ndjson"]);
    assert!(ndjson.status.success(), "warning-only doctor: {ndjson:?}");
    assert!(ndjson.stderr.is_empty(), "ndjson stderr: {ndjson:?}");
    let mut records = utf8(ndjson.stdout)
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("doctor ndjson record"))
        .collect::<Vec<_>>();
    let trailer = records.pop().expect("doctor ndjson summary trailer");
    assert_eq!(trailer["summary"]["failures"], failures);
    assert_eq!(trailer["summary"]["warnings"], warnings);
    assert_eq!(
        trailer["summary"]["text"],
        format!("{failures} failure(s), {warnings} warning(s).")
    );
    assert_eq!(records.len(), normal.len());

    // --problems still returns all diagnostic rows in the JSON envelope.
    let problems_json = rows(&run(&f, &["doctor", "--problems", "--json"]));
    let same_len = normal.len() == problems_json.len();
    assert!(same_len, "--problems --json must return all rows");
    for (n, pr) in normal.iter().zip(&problems_json) {
        assert_eq!(n["check"], pr["check"]);
        assert_eq!(n["status"], pr["status"]);
        if n["check"] != "disk-space" {
            assert_eq!(n["message"], pr["message"]);
        }
        assert_eq!(n["remediation"], pr["remediation"]);
    }
}
/// ORB-21576: plain stdout holds only records; health/status trailers are on stderr in every mode.
#[test]
fn stdout_trailers_go_to_stderr_for_doctors_and_migrate() {
    if in_child("doctor::stdout_trailers_go_to_stderr_for_doctors_and_migrate") {
        return;
    }
    let f = WorkCheckout::new();
    #[cfg(unix)]
    install_provider_stub(&f, "claude");
    run_ok(
        &f,
        &[
            "workspace",
            "init",
            "--name",
            "trailer-fixture",
            "--ship-mode",
            "local",
        ],
    );
    // A healthy workspace doctor is the case that emits the trailer: clear
    // the three warnings a bare fixture would otherwise report.
    #[cfg(unix)]
    set_mode(&f.work.join(".orbit"), 0o700);
    run_ok(&f, &["mcp", "init", "--claude"]);
    let plain_records_only = |out: &Output, label: &str| {
        let stdout = utf8(out.stdout.clone());
        for line in stdout.lines().filter(|line| !line.is_empty()) {
            assert!(
                line.contains('\t'),
                "{label}: plain stdout line is not a record: {line:?}\n{stdout}"
            );
        }
        stdout
    };
    // tool doctor: healthy summary is a notice, not a record.
    let tool_plain = run_ok(&f, &["tool", "doctor", "--format", "plain"]);
    plain_records_only(&tool_plain, "tool doctor plain");
    assert!(
        !utf8(tool_plain.stdout.clone()).contains("All tools healthy."),
        "tool doctor healthy prose must not be on stdout"
    );
    has(&utf8(tool_plain.stderr.clone()), "All tools healthy.");
    let tool_json = run_ok(&f, &["tool", "doctor", "--format", "json"]);
    let parsed: Value = serde_json::from_slice(&tool_json.stdout).expect("tool doctor JSON");
    assert!(parsed.is_array(), "tool doctor JSON shape: {parsed}");
    has(&utf8(tool_json.stderr.clone()), "All tools healthy.");
    let tool_ndjson = run_ok(&f, &["tool", "doctor", "--format", "ndjson"]);
    for line in utf8(tool_ndjson.stdout.clone()).lines() {
        serde_json::from_str::<Value>(line).expect("tool doctor ndjson record");
    }
    has(&utf8(tool_ndjson.stderr.clone()), "All tools healthy.");
    // skill doctor: same contract.
    let skill_plain = run_ok(&f, &["skill", "doctor", "--format", "plain"]);
    plain_records_only(&skill_plain, "skill doctor plain");
    assert!(
        !utf8(skill_plain.stdout.clone()).contains("All skills healthy."),
        "skill doctor healthy prose must not be on stdout"
    );
    has(&utf8(skill_plain.stderr.clone()), "All skills healthy.");
    let skill_json = run_ok(&f, &["skill", "doctor", "--format", "json"]);
    let parsed: Value = serde_json::from_slice(&skill_json.stdout).expect("skill doctor JSON");
    assert!(parsed.is_array(), "skill doctor JSON shape: {parsed}");
    has(&utf8(skill_json.stderr.clone()), "All skills healthy.");
    // migrate inspection: version rows are records; the status trailer is not.
    let migrate_plain = run_ok(&f, &["migrate", "--format", "plain"]);
    plain_records_only(&migrate_plain, "migrate plain");
    assert!(
        !utf8(migrate_plain.stdout.clone()).contains("Workspace is up to date."),
        "migrate trailer must not be on stdout"
    );
    has(
        &utf8(migrate_plain.stderr.clone()),
        "Workspace is up to date.",
    );
    let migrate_json = run_ok(&f, &["migrate", "--format", "json"]);
    let parsed: Value = serde_json::from_slice(&migrate_json.stdout).expect("migrate JSON");
    assert_eq!(parsed["up_to_date"], true, "migrate JSON shape: {parsed}");
    has(
        &utf8(migrate_json.stderr.clone()),
        "Workspace is up to date.",
    );
    let migrate_ndjson = run_ok(&f, &["migrate", "--format", "ndjson"]);
    let nd: Value = serde_json::from_slice(&migrate_ndjson.stdout).expect("migrate ndjson record");
    assert_eq!(nd["up_to_date"], true, "migrate ndjson shape: {nd}");
    has(
        &utf8(migrate_ndjson.stderr.clone()),
        "Workspace is up to date.",
    );
    // workspace doctor: the healthy line, when the fixture is healthy, is on stderr in every mode.
    let doctor_plain = run(&f, &["doctor", "--format", "plain"]);
    plain_records_only(&doctor_plain, "doctor plain");
    assert!(
        !utf8(doctor_plain.stdout.clone()).contains("Workspace healthy."),
        "doctor healthy prose must not be on stdout"
    );
    let doctor_stderr = utf8(doctor_plain.stderr.clone());
    assert!(
        doctor_stderr.contains("0 failure(s), 0 warning(s)."),
        "fixture should be healthy: {doctor_stderr}"
    );
    has(&doctor_stderr, "Workspace healthy.");
    let doctor_json = run(&f, &["doctor", "--format", "json"]);
    let parsed: Value = serde_json::from_slice(&doctor_json.stdout).expect("doctor JSON");
    assert!(parsed.is_array(), "doctor JSON shape: {parsed}");
    assert!(
        doctor_json.stderr.is_empty(),
        "doctor JSON stderr: {doctor_json:?}"
    );
    // ORB-11597: --fix repair counts stay structured rows with the notice on stderr.
    let fix = doctor(&f, &["--fix-retired-config-keys"]);
    let fix_rows = rows(&fix);
    expect_status(&fix_rows, "fix-retired-config-keys", "ok");
}
/// ORB-22883: a `ux_rules_runner` manifest left from the retired ux-rules
/// routine names a deleted entry and refuses jobs that reference it; doctor
/// names the manifest and how to remove it before dispatch fails.
#[test]
fn doctor_reports_the_retired_ux_rules_runner_manifest_with_its_removal() {
    if in_child("doctor::doctor_reports_the_retired_ux_rules_runner_manifest_with_its_removal") {
        return;
    }
    let f = WorkCheckout::new();
    run_ok(&f, &["workspace", "init", "--name", "retired-script"]);
    let scripts = f.work.join(".orbit/resources/scripts");
    mkdir(&scripts);
    let manifest = scripts.join("ux_rules_runner.yaml");
    put(
        &manifest,
        "schemaVersion: 1\nkind: Script\nmetadata:\n  name: ux_rules_runner\nspec:\n  \
         description: Measure configured UX rule surfaces.\n  entry: scripts/ux-rules/step.mjs\n  \
         interpreter: [/opt/node/bin/node]\n",
    );
    let check = |f: &WorkCheckout| -> Value {
        let output = doctor(f, &["--check", "retired-scripts"]);
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("doctor JSON: {error}; {output:?}"))
    };
    let reported = check(&f);
    assert_eq!(reported["status"], "warning", "{reported}");
    // Doctor names the canonical path (on macOS the temp dir resolves
    // `/var` to `/private/var`), so the expectation is canonical too.
    let shown = fs::canonicalize(&manifest).expect("canonical manifest");
    msg_has(&reported, &shown.display().to_string());
    msg_has(&reported, "jobs that reference it refuse");
    fix_has(&reported, &format!("Delete {}", shown.display()));
    fix_has(&reported, "orbit script revoke ux_rules_runner");
    assert!(manifest.is_file(), "diagnosis leaves the manifest in place");
    fs::remove_file(&manifest).expect("remove manifest");
    assert_eq!(check(&f)["status"], "ok");
}

#[test]
fn broken_script_only_refuses_jobs_that_reference_it() {
    if in_child("doctor::broken_script_only_refuses_jobs_that_reference_it") {
        return;
    }
    let f = WorkCheckout::new();
    run_ok(&f, &["workspace", "init", "--name", "script-isolation"]);
    put(
        &f.work.join(".orbit/config.toml"),
        "[workflow]\ndefault_crew = \"isolation\"\n\n[crews.isolation]\nprovider = \"codex\"\nmodel = \"fixture\"\nenabled = true\n",
    );
    let scripts = f.work.join(".orbit/resources/scripts");
    mkdir(&scripts);
    let manifest = scripts.join("broken.yaml");
    put(
        &manifest,
        "schemaVersion: 1\nkind: Script\nmetadata:\n  name: broken\nspec:\n  description: Broken fixture\n  entry: missing.sh\n",
    );
    // Both diagnostics name the physical manifest path (on macOS the temp dir
    // resolves `/var` to `/private/var`), so the expectation is canonical too.
    let shown = fs::canonicalize(&manifest).expect("canonical manifest");
    let jobs = f.work.join(".orbit/resources/jobs");
    mkdir(&jobs);
    put(
        &jobs.join("independent.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: independent\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: nap\n      default_input:\n        seconds: 0\n      spec:\n        type: deterministic\n        action: sleep\n        config: {}\n",
    );
    put(
        &jobs.join("dependent.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: dependent\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: run\n      target: script:broken\n",
    );
    let report = rows(&doctor(&f, &[]));
    let script_row = row(&report, "script-grants");
    assert_eq!(script_row["status"], "warning", "{script_row}");
    msg_has(script_row, &shown.display().to_string());
    let independent = run(&f, &["job", "run", "independent", "--wait", "--json"]);
    assert!(
        independent.status.success(),
        "independent job: {independent:?}"
    );
    let dependent = run(&f, &["job", "run", "dependent", "--wait", "--json"]);
    assert!(!dependent.status.success(), "dependent job must refuse");
    let error = format!("{}{}", utf8(dependent.stdout), utf8(dependent.stderr));
    has(&error, &shown.display().to_string());
    has(&error, "repair that manifest");
    has(&error, "orbit script revoke broken");
}

fn job_run_state(db: &std::path::Path, run_id: &str) -> (String, Option<String>) {
    Connection::open(db)
        .expect("open orbit.db")
        .query_row(
            "SELECT state, finished_at FROM job_runs WHERE run_id = ?1",
            [run_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("job run row")
}

/// STD-01 §R31: a bare report must not reconcile the stale run it reports.
#[cfg(unix)]
#[test]
fn bare_doctor_reports_a_stale_run_without_reconciling_it() {
    if in_child("doctor::bare_doctor_reports_a_stale_run_without_reconciling_it") {
        return;
    }
    let f = WorkCheckout::new();
    run_ok(&f, &["workspace", "init", "--name", "doctor-readonly"]);
    let runtime = orbit_core::runtime::OrbitRuntime::from_roots(
        &f.home.join(".orbit"),
        &f.work.join(".orbit"),
    )
    .expect("runtime");
    let workspace_id = runtime.workspace_id().expect("workspace id");
    drop(runtime);
    let mut gone = std::process::Command::new("true").spawn().expect("spawn");
    let dead_pid = gone.id();
    gone.wait().expect("wait");
    let db = f.home.join(".orbit/orbit.db");
    let run_id = "jrun-stale-doctor";
    let started = (chrono::Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
    Connection::open(&db)
        .expect("open orbit.db")
        .execute(
            "INSERT INTO job_runs (run_id,workspace_id,job_id,attempt,state,input_json,scheduled_at,started_at,created_at,pid) VALUES (?1,?2,'workspace_auto_pipeline',1,'running','{}',?3,?3,?3,?4)",
            rusqlite::params![run_id, workspace_id, started, dead_pid],
        )
        .expect("seed stale run");
    let before = job_run_state(&db, run_id);
    assert_eq!(before.0, "running");

    let report = rows(&doctor(&f, &[]));
    let job_runs = row(&report, "job-runs");
    assert_eq!(job_runs["status"], "warning", "{job_runs}");
    msg_has(job_runs, run_id);
    assert_eq!(
        job_run_state(&db, run_id),
        before,
        "a bare doctor leaves the stale run as it found it"
    );
    let again = rows(&doctor(&f, &[]));
    msg_has(row(&again, "job-runs"), run_id);
}

fn reservation_release(
    db: &std::path::Path,
    reservation_id: &str,
) -> (Option<String>, Option<String>) {
    Connection::open(db)
        .expect("open orbit.db")
        .query_row(
            "SELECT released_at, release_reason FROM task_reservations WHERE reservation_id = ?1",
            [reservation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("reservation row")
}

/// [ORB-25811] The read-only host surface (`orbit attention`) runs the full
/// doctor sweep on a same-generation checkout that is not write-free. Its
/// pull-drain rows (`pull-protocol`, `pull-gates`) must observe a stale pull
/// drain, not finalize it: its state, finished time and task reservations stay
/// as stored. The bare report, which is write-free, is checked as well.
#[cfg(unix)]
#[test]
fn read_only_doctor_sweep_leaves_a_stale_pull_drain_and_its_reservations_as_found() {
    if in_child(
        "doctor::read_only_doctor_sweep_leaves_a_stale_pull_drain_and_its_reservations_as_found",
    ) {
        return;
    }
    let f = WorkCheckout::new();
    run_ok(&f, &["workspace", "init", "--name", "doctor-pull-observe"]);
    let runtime = orbit_core::runtime::OrbitRuntime::from_roots(
        &f.home.join(".orbit"),
        &f.work.join(".orbit"),
    )
    .expect("runtime");
    let workspace_id = runtime.workspace_id().expect("workspace id");
    drop(runtime);
    let mut gone = std::process::Command::new("true").spawn().expect("spawn");
    let dead_pid = gone.id();
    gone.wait().expect("wait");
    let db = f.home.join(".orbit/orbit.db");
    let run_id = "jrun-stale-pull-doctor";
    let reservation_id = "reservation-jrun-stale-pull-doctor";
    let started = (chrono::Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
    let orbit_dir = std::fs::canonicalize(&f.work)
        .expect("canonical checkout")
        .join(".orbit");
    let conn = Connection::open(&db).expect("open orbit.db");
    conn.execute(
        "INSERT INTO job_runs (run_id,workspace_id,job_id,attempt,state,input_json,scheduled_at,started_at,created_at,pid) VALUES (?1,?2,'workspace_pull_pipeline',1,'running','{}',?3,?3,?3,?4)",
        rusqlite::params![run_id, workspace_id, started, dead_pid],
    )
    .expect("seed stale pull run");
    conn.execute(
        "INSERT INTO task_reservations (reservation_id, workspace_orbit_dir, workspace_id, task_ids_json, files_json, actor, created_at, expires_at, owner_run_id) VALUES (?1, ?2, ?3, '[]', '[\"src/pull.rs\"]', 'fixture', ?4, '2099-01-01T00:00:00+00:00', ?5)",
        rusqlite::params![
            reservation_id,
            orbit_dir.to_string_lossy(),
            workspace_id,
            started,
            run_id
        ],
    )
    .expect("seed pull-owned reservation");
    drop(conn);
    let before = job_run_state(&db, run_id);
    assert_eq!(before.0, "running");
    assert_eq!(reservation_release(&db, reservation_id), (None, None));

    let report = rows(&doctor(&f, &[]));
    for check in ["pull-protocol", "pull-gates"] {
        assert_eq!(row(&report, check)["status"], "ok", "bare {check}");
    }
    assert_eq!(
        job_run_state(&db, run_id),
        before,
        "bare report leaves the stale pull drain as it found it"
    );
    assert_eq!(
        reservation_release(&db, reservation_id),
        (None, None),
        "bare report keeps the pull drain's reservation active"
    );

    // `orbit attention` opens the checkout read-only (same generation) and
    // runs the same sweep; the stale run must appear in its output. It needs
    // the operator capability, which the test sets as the other attention tests do.
    let attention = command(&f)
        .env("ORBIT_OPERATOR", "1")
        .args(["attention", "--kind", "host_unhealthy", "--json"])
        .output()
        .expect("attention command");
    let stdout = String::from_utf8_lossy(&attention.stdout).into_owned();
    assert!(
        stdout.contains(run_id),
        "attention did not reach the doctor sweep naming the stale run: {attention:?}"
    );
    assert_eq!(
        job_run_state(&db, run_id),
        before,
        "attention leaves the stale pull drain as it found it"
    );
    assert_eq!(
        reservation_release(&db, reservation_id),
        (None, None),
        "attention keeps the pull drain's reservation active"
    );
}

/// `orbit attention` ranks the owner host's doctor result by its worst check:
/// warnings alone are `high`, while an error on the same host stays `critical`
/// and its row leads the reason [ORB-26662].
#[test]
fn attention_ranks_doctor_warnings_high_and_errors_critical() {
    if in_child("doctor::attention_ranks_doctor_warnings_high_and_errors_critical") {
        return;
    }
    // A fresh workspace has no Git remote and no MCP client registration:
    // both rows warn and none errors.
    let warned = WorkCheckout::new();
    run_ok(
        &warned,
        &["workspace", "init", "--name", "doctor-severity-warn"],
    );
    let report = rows(&doctor(&warned, &[]));
    assert!(
        report.iter().all(|row| row["status"] != "error"),
        "precondition: a warning-only fixture has no error row: {report:?}"
    );
    assert!(
        report.iter().any(|row| row["status"] == "warning"),
        "precondition: the fixture warns: {report:?}"
    );
    let attention = host_unhealthy_attention(&warned);
    let item = only_host_item(&attention);
    assert_eq!(item["severity"], "high", "warnings alone: {item}");

    // Before-PR review on a locally shipping workspace refuses every delivery:
    // an error row on the same owner host.
    let failed = WorkCheckout::new();
    run_ok(
        &failed,
        &["workspace", "init", "--name", "doctor-severity-error"],
    );
    run_ok(&failed, &["workspace", "ship-mode", "local"]);
    run_ok(&failed, &["config", "set", "review.timing", "before_pr"]);
    let attention = host_unhealthy_attention(&failed);
    let item = only_host_item(&attention);
    assert_eq!(
        item["severity"], "critical",
        "an error on the owner: {item}"
    );
    assert_eq!(item["detail"]["checks"][0]["status"], "error", "{item}");
    assert!(
        item["reason"]
            .as_str()
            .unwrap_or_default()
            .starts_with("review:"),
        "the error row leads the reason: {item}"
    );
}

/// The `host_unhealthy` attention read of `fixture` as an operator.
fn host_unhealthy_attention(fixture: &WorkCheckout) -> Value {
    settle_stores(fixture);
    let out = command(fixture)
        .env("ORBIT_OPERATOR", "1")
        .args(["attention", "--kind", "host_unhealthy", "--json"])
        .output()
        .expect("attention command");
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|error| panic!("attention JSON: {error}; {out:?}"))
}

fn only_host_item(attention: &Value) -> &Value {
    let items = attention["items"].as_array().expect("attention items");
    assert_eq!(items.len(), 1, "one doctor item: {attention}");
    &items[0]
}

#[test]
fn each_doctor_command_writes_one_invocation_row() {
    if in_child("doctor::each_doctor_command_writes_one_invocation_row") {
        return;
    }
    let f = WorkCheckout::new();
    let _ = doctor(&f, &[]);
    run_ok(&f, &["doctor", "providers", "--json"]);
    run_ok(
        &f,
        &["doctor", "fs-access", "implementer", "src/lib.rs", "--json"],
    );
    let listed = run_ok(&f, &["audit", "list", "--limit", "50", "--json"]);
    let events: Vec<Value> = serde_json::from_slice(&listed.stdout)
        .unwrap_or_else(|e| panic!("audit JSON: {e}; {listed:?}"));
    let mut doctor_rows: Vec<(Value, Value, Value)> = events
        .iter()
        .filter(|e| e["command"] == "doctor")
        .map(|e| {
            (
                e["subcommand"].clone(),
                e["target_type"].clone(),
                e["role"].clone(),
            )
        })
        .collect();
    doctor_rows.sort_by_key(|row| row.0.to_string());
    assert_eq!(
        doctor_rows,
        [
            ("fs-access".into(), "policy".into(), "admin".into()),
            ("providers".into(), "executor".into(), "admin".into()),
            (Value::Null, "workspace".into(), "admin".into()),
        ],
        "one row per doctor command: {events:?}"
    );
}
