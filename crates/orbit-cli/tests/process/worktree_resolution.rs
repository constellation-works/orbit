#![allow(missing_docs)]

use assert_cmd::Command as AssertCommand;
use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command as StdCommand;
use std::thread;
use std::time::{Duration, Instant};
use tempfile::tempdir;

use crate::git_repo::SeededRepo;

macro_rules! isolated {
    ($name:literal) => {
        #[cfg(unix)]
        if crate::isolated_test::run_in_child($name) {
            return;
        }
    };
}

macro_rules! contract_rows {
    ($( $(#[$meta:meta])* $check:ident ),+ $(,)?) => {
        for (name, check) in [$( $(#[$meta])* (stringify!($check), $check as fn()),)+] {
            tracing::info!(case = name, "CLI contract row");
            assert!(std::panic::catch_unwind(check).is_ok(), "CLI contract row {name} failed");
        }
    };
}

/// Upper bound on one `orbit` child, so a wedged command fails instead of hanging.
const ORBIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(120);

/// One private home and checkout per scenario; no state is shared between rows.
struct Fixture {
    temp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new(repo_name: &str) -> Self {
        let temp = tempdir().expect("fixture");
        let base = fs::canonicalize(temp.path()).expect("canonical fixture");
        let (home, repo) = (base.join("home"), base.join(repo_name));
        mkdir(&home);
        mkdir(&repo);
        Self { temp, home, repo }
    }

    fn seeded(repo_name: &str) -> Self {
        let fixture = Self::new(repo_name);
        Self::seed_repo(&fixture.repo);
        fixture
    }

    fn seed_repo(repo: &Path) {
        SeededRepo::new(repo)
            .host_default_branch()
            .readme("# orbit\n")
            .build();
    }

    fn linked_worktree(&self, linked: &Path, branch: Option<&str>) {
        let mut args = vec!["worktree", "add"];
        if let Some(branch) = branch {
            args.extend(["-b", branch]);
        }
        args.push(linked.to_str().expect("worktree path"));
        crate::git_repo::run(&self.repo, &args);
    }

    fn init_worktree(&self, name: &str, branch: Option<&str>) -> PathBuf {
        let linked = self.temp.path().join(name);
        self.linked_worktree(&linked, branch);
        self.init(&self.repo);
        fs::canonicalize(linked).expect("linked worktree")
    }

    fn init(&self, repo: &Path) {
        self.ok(repo, "workspace init");
    }

    fn add_task(&self, repo: &Path, title: &str, description: &str) {
        self.success(
            repo,
            &[
                "task",
                "add",
                "--title",
                title,
                "--description",
                description,
                "--complexity",
                "low",
            ],
        );
    }

    fn command(&self, cwd: &Path, args: &[&str]) -> AssertCommand {
        orbit_command(cwd, &self.home, args, None)
    }

    fn success(&self, cwd: &Path, args: &[&str]) {
        self.command(cwd, args).assert().success();
    }

    fn ok(&self, cwd: &Path, cmd: &str) {
        let args: Vec<&str> = cmd.split_whitespace().collect();
        self.success(cwd, &args);
    }

    fn json(&self, cwd: &Path, args: &[&str]) -> Value {
        let out = self.command(cwd, args).assert().success();
        serde_json::from_slice(&out.get_output().stdout).expect("orbit json output")
    }

    fn jv(&self, cwd: &Path, cmd: &str) -> Value {
        let args: Vec<&str> = cmd.split_whitespace().collect();
        self.json(cwd, &args)
    }

    fn output(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        self.output_root(cwd, args, None)
    }

    fn out(&self, cwd: &Path, cmd: &str) -> std::process::Output {
        let args: Vec<&str> = cmd.split_whitespace().collect();
        self.output(cwd, &args)
    }

    fn output_root(&self, cwd: &Path, args: &[&str], root: Option<&Path>) -> std::process::Output {
        orbit_command(cwd, &self.home, args, root)
            .output()
            .expect("run orbit")
    }

    fn output_env(&self, cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
        let mut command = self.command(cwd, args);
        for (key, value) in envs {
            command.env(key, value);
        }
        command.output().expect("run orbit")
    }

    fn assert_refused(&self, cwd: &Path, args: &[&str], needles: &[&str], case: &str) {
        let output = self.output(cwd, args);
        let stderr = stderr_of(&output);
        assert!(!output.status.success(), "{case} must refuse: {stderr}");
        assert!(
            needles.iter().any(|needle| stderr.contains(needle)),
            "{case}: expected {needles:?}: {stderr}"
        );
    }

    fn auto_task(&self, cwd: &Path, name: &str) -> Value {
        self.json(cwd, &["auto-task", "show", name, "--json"])
    }

    fn auto_tasks(&self, cwd: &Path, all: bool) -> Value {
        self.jv(
            cwd,
            if all {
                "auto-task list --format json --all"
            } else {
                "auto-task list --format json"
            },
        )
    }

    fn config_show(&self, cwd: &Path) -> Value {
        self.jv(cwd, "config show --json")
    }

    fn workspace_list(&self, cwd: &Path) -> Value {
        self.jv(cwd, "workspace list --format json")
    }

    fn first_workspace_field(&self, cwd: &Path, field: &str) -> String {
        let listed = self.workspace_list(cwd);
        listed
            .as_array()
            .and_then(|rows| rows.first())
            .and_then(|row| row[field].as_str())
            .unwrap_or_else(|| panic!("registered workspace {field} in {listed}"))
            .to_string()
    }

    fn auto_task_add(
        &self,
        prefix: &[&str],
        name: &str,
        title: &str,
        desc: Option<&str>,
    ) -> Vec<String> {
        let mut args: Vec<String> = prefix.iter().map(|part| (*part).to_string()).collect();
        args.extend(
            [
                "auto-task",
                "add",
                "--name",
                name,
                "--every-minutes",
                "60",
                "--title",
                title,
            ]
            .map(String::from),
        );
        if let Some(desc) = desc {
            args.extend(["--description".to_string(), desc.to_string()]);
        }
        args
    }

    fn auto_task_add_json(
        &self,
        cwd: &Path,
        sel: &str,
        name: &str,
        title: &str,
        desc: Option<&str>,
    ) -> Value {
        let mut args = self.auto_task_add(&["--workspace", sel], name, title, desc);
        args.push("--json".to_string());
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.json(cwd, &refs)
    }

    fn set_base_branch(&self, cwd: &Path, ws: Option<&str>, value: &str, fresh: bool) {
        let mut args = Vec::new();
        if let Some(selector) = ws {
            args.extend(["--workspace", selector]);
        }
        args.extend(["config", "set"]);
        if fresh {
            args.push("--fresh");
        }
        args.extend(["workflow.base_branch", value]);
        self.success(cwd, &args);
    }

    /// Every local-write verb must refuse with one of `needles` in stderr.
    fn assert_local_writes_refused(
        &self,
        cwd: &Path,
        needles: &[&str],
        case: &str,
        desc: &str,
        reason: &str,
    ) {
        for args in [
            vec!["auto-task", "mint", "candidate-probe"],
            vec![
                "auto-task",
                "update",
                "candidate-probe",
                "--description",
                desc,
            ],
            vec!["auto-task", "enable", "candidate-probe"],
            vec![
                "auto-task",
                "recover",
                "candidate-probe",
                "--adopt-settings",
                "--reason",
                reason,
            ],
            vec!["auto-task", "reset", "candidate-probe", "--reason", reason],
        ] {
            let envs: &[(&str, &str)] = if args[1] == "reset" {
                &[("ORBIT_OPERATOR", "1")]
            } else {
                &[]
            };
            let refused = self.output_env(cwd, &args, envs);
            assert!(
                !refused.status.success(),
                "{case}: write must refuse: {args:?}"
            );
            let message = stderr_of(&refused);
            assert!(
                needles.iter().any(|needle| message.contains(needle)),
                "{case}: local lookup must refuse {args:?} with {needles:?}: {message}"
            );
        }
    }
}

/// Seeded main checkout plus an initialized linked worktree.
struct LinkedFixture {
    fixture: Fixture,
    main_repo: PathBuf,
    linked: PathBuf,
    main_orbit: PathBuf,
    linked_orbit: PathBuf,
}

impl LinkedFixture {
    fn new(name: &str, branch: Option<&str>) -> Self {
        let fixture = Fixture::seeded("repo");
        let main_repo = fixture.repo.clone();
        let linked = fixture.init_worktree(name, branch);
        let (main_orbit, linked_orbit) = (main_repo.join(".orbit"), linked.join(".orbit"));
        Self {
            fixture,
            main_repo,
            linked,
            main_orbit,
            linked_orbit,
        }
    }
}

/// Restores a path's permissions when dropped, so an assertion that panics
/// while the path is read-only cannot leave a directory the tempdir cannot
/// delete (the leftover would sit inside an agent worktree's `.orbit/tmp`).
#[cfg(unix)]
struct RestorePermissions {
    path: PathBuf,
    original: fs::Permissions,
}

#[cfg(unix)]
impl RestorePermissions {
    fn set_mode(path: &Path, mode: u32) -> Self {
        let original = fs::metadata(path).expect("path to restrict").permissions();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("restrict path");
        Self {
            path: path.to_path_buf(),
            original,
        }
    }
}

#[cfg(unix)]
impl Drop for RestorePermissions {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.path, self.original.clone());
    }
}

#[derive(Clone, Copy)]
enum DataDirSetup {
    Clean,
    ProvidersFromHome,
    SyntheticCheckout,
}

struct ConfigStamp {
    bytes: Vec<u8>,
    modified: std::time::SystemTime,
}

fn arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn mkdir(path: &Path) {
    fs::create_dir_all(path).expect("create directory");
}

fn write(path: &Path, contents: impl AsRef<[u8]>) {
    fs::write(path, contents).expect("write file");
}

fn read_str(path: &Path) -> String {
    fs::read_to_string(path).expect("read file")
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn contains(haystack: &str, needle: &str, case: &str) {
    assert!(haystack.contains(needle), "{case} ({needle}): {haystack}");
}

fn not_exists(path: &Path, case: &str) {
    assert!(!path.exists(), "{case}: {}", path.display());
}

fn doctor_row<'a>(report: &'a Value, check: &str) -> &'a Value {
    json_rows(report)
        .iter()
        .find(|row| row["check"] == check)
        .unwrap_or_else(|| panic!("{check} row missing: {report}"))
}

fn assert_doctor_ok(report: &Value, check: &str, case: &str) {
    assert!(
        json_rows(report)
            .iter()
            .any(|row| row["check"] == check && row["status"] == "ok"),
        "{case}: {report}"
    );
}

fn assert_orphan_repair_ok(fixture: &Fixture, cwd: &Path, require_zero_exit: bool) {
    let cmd = "doctor --fix-orphan-task-stores --confirm --json";
    let report = if require_zero_exit {
        fixture.jv(cwd, cmd)
    } else {
        serde_json::from_slice(&fixture.out(cwd, cmd).stdout).expect("doctor JSON report")
    };
    assert_doctor_ok(
        &report,
        "fix-orphan-task-stores",
        "confirmed repair reports outcome",
    );
}

fn write_settings(orbit: &Path, priority: &str) {
    write(
        &orbit.join("auto_tasks/.orbit-auto-task-settings.json"),
        format!(
            "{{\"schemaVersion\":1,\"definitions\":{{\"candidate-probe\":{{\"priority\":\"{priority}\"}}}}}}"
        ),
    );
}

/// A local entry must shadow any shared definition: show refuses, list hides it.
fn assert_shadowed(fixture: &Fixture, cwd: &Path, name: &str, case: &str) {
    let shown = fixture.output(cwd, &["auto-task", "show", name, "--json"]);
    assert!(!shown.status.success(), "{case} must refuse");
    assert_auto_task_hidden(&fixture.auto_tasks(cwd, false), name, case);
}

fn assert_selected(
    fixture: &Fixture,
    case: &str,
    cwd: &Path,
    sel: &str,
    expected: &str,
    root: Option<&Path>,
) {
    let shown = fixture.json(
        cwd,
        &[
            "--workspace",
            sel,
            "auto-task",
            "show",
            "candidate-probe",
            "--json",
        ],
    );
    assert_eq!(shown["description"], expected, "{case}");
    if let Some(root) = root {
        assert_definition_source(&shown, root, &root.join("auto_tasks/candidate-probe.yaml"));
    }
    if case == "logical in worktree" {
        assert_eq!(shown["layering"]["settings"]["priority"], "low", "{case}");
    }
}

fn refusal_code(output: &std::process::Output, case: &str) -> Value {
    assert!(!output.status.success(), "{case} must refuse");
    let refusal: Value = serde_json::from_slice(&output.stderr)
        .unwrap_or_else(|_| panic!("{case}: typed JSON refusal: {}", stderr_of(output)));
    assert_eq!(refusal["code"], "invalid_input", "{case}");
    refusal
}

fn tool_run_explicit_workspace_resolves_from_home_and_temp_directory() {
    let fixture = Fixture::seeded("repo");
    let (home, repo) = (fixture.home.as_path(), fixture.repo.as_path());
    write_machine_identity(home, "hm_cli_tool", "cli-tool");
    fixture.init(repo);
    let workspace_id = fixture.first_workspace_field(repo, "id");
    let temp_dir = std::env::temp_dir();
    for cwd in [home, temp_dir.as_path()] {
        for (case, input, flagged) in [
            (
                "list",
                serde_json::json!({"workspace": workspace_id, "limit": 1, "model": "codex"}),
                false,
            ),
            (
                "qualified list",
                serde_json::json!({"workspace": format!("hm_cli_tool/{workspace_id}"), "limit": 1, "model": "codex"}),
                false,
            ),
            (
                "flagged list",
                serde_json::json!({"limit": 1, "model": "codex"}),
                true,
            ),
        ] {
            let input = input.to_string();
            let mut args = if flagged {
                vec!["--workspace", &workspace_id]
            } else {
                vec![]
            };
            args.extend(["tool", "run", "orbit.task.list", "--input", &input]);
            let listed = fixture.json(cwd, &args);
            assert!(
                listed["tasks"].is_array(),
                "{case} from {}: {listed}",
                cwd.display()
            );
        }
    }
    let foreign = serde_json::json!({
        "workspace": format!("hm_other/{workspace_id}"),
        "limit": 1,
        "model": "codex"
    })
    .to_string();
    fixture.assert_refused(
        home,
        &["tool", "run", "orbit.task.list", "--input", &foreign],
        &["hm_other"],
        "foreign host must be named",
    );
}

fn submodule_bootstrap_and_runtime_keep_the_submodule_workspace() {
    check_submodule_roots(false);
}

#[cfg(unix)]
fn submodule_roots_remain_independent_when_git_is_unavailable() {
    check_submodule_roots(true);
}

fn check_submodule_roots(without_git: bool) {
    for initialize_superproject in [false, true] {
        let fixture = Fixture::new("superproject");
        let superproject = fixture.repo.as_path();
        let submodule = init_submodule_fixture(superproject);
        let nested = submodule.join("nested");
        mkdir(&nested);
        if initialize_superproject {
            fixture.init(superproject);
        }
        let run = |args: &[&str]| {
            let mut command = fixture.command(&nested, args);
            if without_git {
                command.env("PATH", fixture.home.join("stub-bin"));
            }
            command
        };
        run(&["workspace", "init"]).assert().success();
        let submodule_orbit = submodule.join(".orbit");
        assert!(
            submodule_orbit.join("config.yaml").is_file(),
            "bootstrap must create the submodule workspace at its repository boundary"
        );
        assert_eq!(
            superproject.join(".orbit").exists(),
            initialize_superproject,
            "submodule bootstrap must not create superproject state"
        );
        let output = run(&["config", "show", "--json"]).assert().success();
        let config: Value = serde_json::from_slice(&output.get_output().stdout).expect("config");
        assert_root_fields(&config, &submodule_orbit, &submodule_orbit);
    }
}

fn submodule_runtime_respects_its_registered_data_directory() {
    let fixture = Fixture::new("superproject");
    let superproject = fixture.repo.as_path();
    let submodule = init_submodule_fixture(superproject);
    fixture.init(superproject);
    let data_dir = canonicalize_or_original(fixture.temp.path()).join("submodule-data");
    fixture.init(&submodule);
    fs::rename(submodule.join(".orbit"), &data_dir).expect("relocate state");
    let registry_path = fixture.home.join(".orbit/workspaces.json");
    let mut registry: Value =
        serde_json::from_slice(&fs::read(&registry_path).expect("registry")).expect("registry");
    let checkout = registry["checkouts"]
        .as_array_mut()
        .expect("checkouts")
        .iter_mut()
        .find(|checkout| checkout["repo_root"].as_str() == submodule.to_str())
        .expect("submodule checkout");
    checkout["orbit_dir"] = serde_json::json!(data_dir);
    write(
        &registry_path,
        serde_json::to_vec(&registry).expect("registry JSON"),
    );
    fixture.ok(&submodule, "workspace init --force");
    assert_root_fields(&fixture.config_show(&submodule), &data_dir, &data_dir);
    not_exists(
        &submodule.join(".orbit"),
        "registered data directory must remain authoritative",
    );
}

#[cfg(unix)]
fn linked_worktree_gitfile_fallback_checks_the_common_directory() {
    let lf = LinkedFixture::new("linked", None);
    let nested = lf.linked.join("nested");
    mkdir(&nested);
    let show_stubbed = || {
        let mut command = lf.fixture.command(&nested, &["config", "show", "--json"]);
        command.env("PATH", lf.fixture.home.join("stub-bin"));
        let output = command.assert().success();
        serde_json::from_slice(&output.get_output().stdout).expect("config")
    };
    let absolute_gitfile = read_str(&lf.linked.join(".git"));
    for gitfile in [
        absolute_gitfile.as_str(),
        "gitdir: ../repo/.git/worktrees/linked\n",
    ] {
        write(&lf.linked.join(".git"), gitfile);
        assert_root_fields(&show_stubbed(), &lf.main_orbit, &lf.linked_orbit);
        not_exists(&lf.linked_orbit, "fallback must not create local state");
    }
    mkdir(&lf.linked_orbit);
    write(&lf.linked_orbit.join("config.toml"), "");
    let commondir = lf.main_repo.join(".git/worktrees/linked/commondir");
    mkdir(&lf.main_repo.join("other.git"));
    for invalid in [None, Some(""), Some("../../../other.git")] {
        match invalid {
            None => fs::remove_file(&commondir).expect("missing commondir"),
            Some(value) => write(&commondir, value),
        }
        assert_root_fields(&show_stubbed(), &lf.linked_orbit, &lf.linked_orbit);
    }
}

fn init_submodule_fixture(superproject: &Path) -> PathBuf {
    let source = superproject.parent().expect("fixture root").join("source");
    mkdir(&source);
    mkdir(superproject);
    Fixture::seed_repo(&source);
    Fixture::seed_repo(superproject);
    let src = arg(&source);
    crate::git_repo::run(
        superproject,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &src,
            "sub",
        ],
    );
    fs::canonicalize(superproject.join("sub")).expect("submodule checkout")
}

#[cfg(unix)]
#[test]
fn restore_permissions_guard_restores_the_mode_when_the_test_panics() {
    let temp = tempdir().expect("fixture");
    let dir = temp.path().join("locked");
    mkdir(&dir);
    write(&dir.join("file"), "x");
    let before = fs::metadata(&dir).expect("metadata").permissions().mode();
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _restore = RestorePermissions::set_mode(&dir, 0o555);
        assert_eq!(
            fs::metadata(&dir).expect("metadata").permissions().mode() & 0o777,
            0o555
        );
        panic!("assertion failed between chmod and restore");
    }));
    assert!(unwound.is_err(), "the fixture must have panicked");
    assert_eq!(
        fs::metadata(&dir).expect("metadata").permissions().mode(),
        before,
        "the guard must restore the directory permissions on unwind"
    );
}

#[cfg(unix)]
fn workspace_list_reads_without_the_registry_lock_or_persisting_validation() {
    let fixture = Fixture::seeded("repo");
    let repo = fixture.repo.as_path();
    fixture.init(repo);
    let global = fixture.home.join(".orbit");
    let lock = global.join(".workspaces.json.lock");
    if lock.exists() {
        fs::remove_file(&lock).expect("remove fixture lock");
    }
    let listed = fixture.workspace_list(repo);
    assert!(listed.as_array().is_some_and(|rows| !rows.is_empty()));
    not_exists(&lock, "unchanged validation must not create a lock");
    let _restore_global = RestorePermissions::set_mode(&global, 0o555);
    assert_eq!(fixture.workspace_list(repo), listed);
    not_exists(&lock, "read-only list must not create a lock");
    fs::rename(repo, fixture.temp.path().join("moved-repo"))
        .expect("make registered checkout missing");
    let unrelated = fixture.temp.path().join("unrelated");
    crate::git_repo::seal_lookup_boundary(&unrelated);
    let registry = global.join("workspaces.json");
    let before = fs::read(&registry).expect("registry before failure");
    let validated = fixture.workspace_list(&unrelated);
    assert_eq!(
        validated[0]["status"], "invalid",
        "the listing reports the validated status without saving it"
    );
    assert_eq!(
        fs::read(&registry).expect("registry after listing"),
        before,
        "a listing never persists validation"
    );
    not_exists(&lock, "a listing never takes the registry lock");
    drop(_restore_global);
    write(&lock, b"");
    let _restore_global = RestorePermissions::set_mode(&global, 0o555);
    let selector = listed[0]["id"].as_str().expect("registered workspace id");
    fixture.assert_refused(
        &unrelated,
        &["--workspace", selector, "workspace", "show", "--json"],
        &["is invalid on this machine"],
        "selector must use validated status despite failed save",
    );
    assert_eq!(
        fs::read(&registry).expect("registry after best-effort save"),
        before,
        "best-effort selector validation must leave failed status writes unchanged"
    );
}

fn auto_task_show_keeps_alternate_extension_candidates_local() {
    let lf = LinkedFixture::new("candidate", Some("candidate"));
    let fx = &lf.fixture;
    let (shared, local) = (
        fs::canonicalize(&lf.main_orbit).unwrap(),
        fs::canonicalize(&lf.linked).unwrap().join(".orbit"),
    );
    write_auto_task_fixture(&shared, "Shared enabled body");
    let shared_path = shared.join("auto_tasks/candidate-probe.yaml");
    let shared_bytes = read_str(&shared_path).replace("enabled: false", "enabled: true");
    write(&shared_path, &shared_bytes);
    for extension in ["yml", "YML", "Yml"] {
        let case = format!("extension {extension}");
        write_auto_task_fixture(&local, "Local disabled body");
        let canonical = local.join("auto_tasks/candidate-probe.yaml");
        let alternate = canonical.with_extension(extension);
        fs::rename(&canonical, &alternate).unwrap();
        write_settings(&local, "high");
        let shown = fx.auto_task(&lf.linked, "candidate-probe");
        assert_eq!(shown["description"], "Local disabled body", "{case}");
        assert_eq!(shown["enabled"], false, "{case}");
        assert_definition_source(&shown, &local, &alternate);
        assert_eq!(shown["layering"]["settings"]["priority"], "high", "{case}");
        let listed = fx.auto_tasks(&lf.linked, false);
        let rows: Vec<_> = json_rows(&listed)
            .iter()
            .filter(|row| row["name"] == "candidate-probe")
            .collect();
        assert_eq!(rows.len(), 1, "{case}");
        assert_eq!(rows[0]["description"], shown["description"], "{case}");
        assert_eq!(rows[0]["enabled"], false, "{case}");
        fx.assert_local_writes_refused(
            &lf.linked,
            &[
                "no such auto-task",
                "must be stored at its canonical .yaml path",
            ],
            &case,
            "forbidden",
            "probe",
        );
        let body = read_str(&alternate);
        write(
            &alternate,
            format!("# provenance: plugin:absent-probe@1.0.0\n{body}"),
        );
        assert_inactive_plugin(fx, &lf.linked, "candidate-probe", &alternate);
        write_auto_task_fixture(&local, "Ambiguous canonical body");
        refusal_code(
            &fx.out(&lf.linked, "auto-task show candidate-probe --json"),
            &format!("{case} duplicate"),
        );
        fs::remove_file(&canonical).unwrap();
        write(&alternate, "name: [malformed");
        let malformed = fx.out(&lf.linked, "auto-task show candidate-probe --json");
        assert!(!malformed.status.success(), "{case} malformed must shadow");
        refusal_code(&malformed, &format!("{case} malformed"));
        assert_auto_task_hidden(
            &fx.auto_tasks(&lf.linked, false),
            "candidate-probe",
            "list must not reveal the shared body either",
        );
        assert_eq!(read_str(&shared_path), shared_bytes, "{case}");
        not_exists(&canonical, "refused writes must not create canonical");
        fs::remove_file(&alternate).unwrap();
    }
}

fn auto_task_show_reports_and_honors_the_selected_definition_source() {
    let lf = LinkedFixture::new("repo-candidate", Some("orbit-auto-task-candidate"));
    let fx = &lf.fixture;
    let (repo, linked, mo, lo) = (
        lf.main_repo.as_path(),
        lf.linked.as_path(),
        lf.main_orbit.as_path(),
        lf.linked_orbit.as_path(),
    );
    write_auto_task_fixture(mo, "Primary checkout definition");
    mkdir(&lo.join("auto_tasks"));
    let primary_path = mo.join("auto_tasks/candidate-probe.yaml");
    let primary_bytes = fs::read(&primary_path).expect("primary definition");
    write_settings(mo, "high");
    let shown = fx.auto_task(linked, "candidate-probe");
    assert_eq!(shown["description"], "Primary checkout definition");
    assert_eq!(shown["template"]["priority"], "high");
    assert_eq!(shown["layering"]["settings"]["priority"], "high");
    assert_eq!(shown["enabled"], false, "disabled remains inspectable");
    assert_definition_source(&shown, mo, &primary_path);
    let listed = fx.auto_tasks(linked, false);
    assert!(
        json_rows(&listed)
            .iter()
            .any(|row| row["name"] == "candidate-probe"
                && row["description"] == "Primary checkout definition"),
        "workspace definition missing from {listed}"
    );
    let compact = fx.jv(
        linked,
        r#"tool run orbit.auto_task --input {"action":"list"}"#,
    );
    assert!(
        json_rows(&compact)
            .iter()
            .any(|row| row["name"] == "candidate-probe" && row.get("template").is_none()),
        "compact workspace row missing from {compact}"
    );
    let named = fx.jv(
        linked,
        r#"tool run orbit.auto_task --input {"action":"list","name":"candidate-probe"}"#,
    );
    assert_eq!(named["description"], "Primary checkout definition");
    assert_eq!(named["template"]["priority"], "high");
    let missing = fx.out(linked, "auto-task show absent-probe --json");
    let refusal = refusal_code(&missing, "missing auto-task");
    let error = refusal["error"].as_str().expect("refusal message");
    contains(error, &arg(mo), "searched workspace root");
    contains(error, &arg(lo), "searched candidate root");
    contains(error, "orbit auto-task list", "scope discovery command");
    fx.assert_local_writes_refused(
        linked,
        &["no such auto-task"],
        "shared inspection must not widen write scope",
        "must stay local",
        "lookup probe",
    );
    assert_eq!(fs::read(&primary_path).expect("primary"), primary_bytes);
    assert!(
        fs::read_dir(lo.join("auto_tasks"))
            .expect("candidate catalog")
            .next()
            .is_none(),
        "reads and refused mint must not create local definitions"
    );
    write_auto_task_fixture(lo, "Linked candidate definition");
    write_settings(lo, "low");
    write(
        &mo.join("auto_tasks/workspace-only.yaml"),
        String::from_utf8(primary_bytes.clone())
            .expect("definition text")
            .replace("candidate-probe", "workspace-only"),
    );
    let union = fx.auto_tasks(linked, false);
    let rows = json_rows(&union);
    let candidates: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "candidate-probe")
        .collect();
    assert_eq!(candidates.len(), 1, "candidate overrides shared body once");
    assert_eq!(candidates[0]["description"], "Linked candidate definition");
    assert_eq!(candidates[0]["template"]["priority"], "low");
    assert!(
        rows.iter().any(|row| row["name"] == "workspace-only"),
        "a local candidate must not hide other shared names"
    );
    let workspace_id = fx.first_workspace_field(repo, "id");
    let (wid, lsel) = (workspace_id.as_str(), arg(linked));
    let (lk_def, pr_def) = ("Linked candidate definition", "Primary checkout definition");
    let up_def = "Primary definition updated through authoritative routing";
    for (case, cwd, sel, desc, root) in [
        ("logical in worktree", linked, wid, lk_def, Some(lo)),
        ("logical in primary", repo, wid, pr_def, Some(mo)),
        ("explicit linked", repo, lsel.as_str(), lk_def, Some(lo)),
    ] {
        assert_selected(fx, case, cwd, sel, desc, root);
    }
    not_exists(
        &lo.join("tasks"),
        "candidate inspection must not create store",
    );
    fx.success(
        repo,
        &[
            "--workspace",
            &lsel,
            "auto-task",
            "update",
            "candidate-probe",
            "--description",
            up_def,
        ],
    );
    for (case, cwd, sel, desc) in [
        ("primary after update", repo, wid, up_def),
        ("logical from linked keeps YAML", linked, wid, lk_def),
        (
            "explicit linked not retargeted",
            repo,
            lsel.as_str(),
            lk_def,
        ),
    ] {
        assert_selected(fx, case, cwd, sel, desc, None);
    }
    not_exists(&lo.join("tasks"), "writable routing must not create store");
    write(&lo.join("auto_tasks/candidate-probe.yaml"), "invalid: [");
    assert_shadowed(
        fx,
        linked,
        "candidate-probe",
        "broken local must shadow shared",
    );
    let plugin_body = String::from_utf8(primary_bytes)
        .expect("definition text")
        .replace("candidate-probe", "plugin-probe");
    write(
        &mo.join("auto_tasks/plugin-probe.yaml"),
        format!("# provenance: plugin:absent-probe@1.0.0\n{plugin_body}"),
    );
    assert_inactive_plugin(fx, linked, "plugin-probe", mo);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            mo.join("auto_tasks/workspace-only.yaml"),
            lo.join("auto_tasks/workspace-only.yaml"),
        )
        .expect("symlink candidate");
        assert_shadowed(
            fx,
            linked,
            "workspace-only",
            "symlinked local must not expose shared",
        );
    }
    write(&mo.join("auto_tasks/shared-fault.yaml"), "invalid: [");
    let checks: Value =
        serde_json::from_slice(&fx.out(linked, "doctor --json").stdout).expect("doctor rows");
    contains(
        doctor_row(&checks, "artifacts-auto-tasks")["remediation"]
            .as_str()
            .expect("remediation"),
        &arg(&mo.join("auto_tasks/shared-fault.yaml")),
        "worktree diagnostics must inspect shared catalog",
    );
    let outside_checkout = arg(fx.temp.path());
    for rejected in ["no-such-workspace", outside_checkout.as_str()] {
        fx.assert_refused(
            repo,
            &[
                "--workspace",
                rejected,
                "auto-task",
                "show",
                "candidate-probe",
                "--json",
            ],
            &["unknown workspace selector"],
            &format!("rejected selector {rejected}"),
        );
    }
}

fn auto_task_crud_from_linked_worktree_writes_definition_yaml_to_local_root() {
    let lf = LinkedFixture::new("repo-jrun", Some("orbit-auto-task-worktree-write"));
    let fx = &lf.fixture;
    let elsewhere = fx.temp.path().join("elsewhere");
    mkdir(&elsewhere);
    let (ws_id, ws_name) = (
        fx.first_workspace_field(&lf.main_repo, "id"),
        fx.first_workspace_field(&lf.main_repo, "name"),
    );
    let added = fx.auto_task_add_json(
        &lf.linked,
        &ws_id,
        "worktree-crud",
        "Worktree CRUD",
        Some("Written from the linked worktree"),
    );
    assert_eq!(added["name"], "worktree-crud");
    let (wt_yaml, main_yaml) = (
        lf.linked_orbit.join("auto_tasks/worktree-crud.yaml"),
        lf.main_orbit.join("auto_tasks/worktree-crud.yaml"),
    );
    assert!(wt_yaml.is_file(), "add must write worktree YAML");
    not_exists(&main_yaml, "add must not write primary checkout");
    not_exists(&lf.linked_orbit.join("tasks"), "must not invent task store");
    fx.success(
        &lf.linked,
        &[
            "--workspace",
            &ws_name,
            "auto-task",
            "update",
            "worktree-crud",
            "--description",
            "Updated in the worktree",
        ],
    );
    fx.success(
        &lf.linked,
        &[
            "--workspace",
            &ws_id,
            "auto-task",
            "disable",
            "worktree-crud",
        ],
    );
    let yaml = read_str(&wt_yaml);
    contains(&yaml, "Updated in the worktree", "update rewrites YAML");
    contains(&yaml, "enabled: false", "toggle rewrites YAML");
    not_exists(&main_yaml, "update/toggle must not create primary YAML");
    let from_elsewhere = fx.auto_task_add_json(
        &elsewhere,
        &ws_id,
        "primary-from-elsewhere",
        "Primary from elsewhere",
        None,
    );
    assert_eq!(from_elsewhere["name"], "primary-from-elsewhere");
    assert!(
        lf.main_orbit
            .join("auto_tasks/primary-from-elsewhere.yaml")
            .is_file(),
        "logical selector from non-linked cwd writes the primary"
    );
    not_exists(
        &lf.linked_orbit
            .join("auto_tasks/primary-from-elsewhere.yaml"),
        "elsewhere add must not write linked YAML",
    );
    let worktree_root = arg(&lf.linked_orbit);
    let shadow_args = fx.auto_task_add(
        &["--root", &worktree_root],
        "shadow-store",
        "Shadow store",
        None,
    );
    let shadow_refs: Vec<&str> = shadow_args.iter().map(String::as_str).collect();
    fx.assert_refused(
        &lf.linked,
        &shadow_refs,
        &[
            "not an Orbit workspace",
            "unknown workspace selector",
            "workspaces.json",
        ],
        "--root at worktree .orbit must be refused as shadow",
    );
    let mut managed_args = fx.auto_task_add(&[], "managed-envelope", "Managed envelope", None);
    managed_args.push("--json".to_string());
    let managed_refs: Vec<&str> = managed_args.iter().map(String::as_str).collect();
    let managed = fx.output_env(
        &lf.linked,
        &managed_refs,
        &[
            ("ORBIT_WORKSPACE", &ws_id),
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_RUN_ID", "jrun-auto-task-worktree"),
        ],
    );
    assert!(managed.status.success(), "{}", stderr_of(&managed));
    serde_json::from_slice::<Value>(&managed.stdout).expect("managed add");
    assert!(
        lf.linked_orbit
            .join("auto_tasks/managed-envelope.yaml")
            .is_file(),
        "ORBIT_WORKSPACE from linked worktree must write worktree YAML"
    );
    not_exists(
        &lf.main_orbit.join("auto_tasks/managed-envelope.yaml"),
        "managed envelope must not write primary",
    );
    not_exists(
        &lf.linked_orbit.join("tasks"),
        "managed envelope must not invent task store",
    );
}

/// The real detached worker must bootstrap, claim, and finish its run while an
/// unrelated WAL writer holds the already-current task registry. The parent
/// keeps supervising the child; no fixture claims the run on its behalf.
fn detached_worker_bootstraps_and_claims_while_registry_writer_is_held() {
    let fixture = Fixture::seeded("repo");
    let repo = fixture.repo.as_path();
    let custom_root = fixture.temp.path().join("custom-orbit");
    let root_arg = arg(&custom_root);
    fixture.success(repo, &["--root", &root_arg, "workspace", "init"]);
    pin_default_crew_for_isolated_root(&custom_root);
    let registry_path = custom_root.join("tasks/index.sqlite");
    assert!(registry_path.is_file(), "init must create task registry");
    let registry_writer = rusqlite::Connection::open_with_flags(
        &registry_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .expect("open task registry writer");
    registry_writer
        .execute_batch("BEGIN IMMEDIATE")
        .expect("hold registry WAL writer");
    let job_path = repo.join("root-override-smoke.yaml");
    write(
        &job_path,
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: root_override_smoke\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: nap\n      default_input:\n        seconds: 0\n      spec:\n        type: deterministic\n        action: sleep\n        config: {}\n",
    );
    let job_arg = arg(&job_path);
    let submitted = fixture.json(
        repo,
        &["--root", &root_arg, "run", "job", &job_arg, "--json"],
    );
    let run_id = submitted["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("expected run_id in {submitted}"))
        .to_string();
    assert_eq!(submitted["state"].as_str(), Some("submitted"));
    let shown = wait_for_run_terminal_state(&custom_root, &run_id);
    assert_eq!(
        shown["run"]["state"].as_str().unwrap_or("missing"),
        "success",
        "{}",
        detached_worker_diagnostic(&custom_root, &run_id, &shown)
    );
    assert!(
        shown["run"]["pid"].as_u64().is_some(),
        "the real worker must claim its persisted run: {shown}"
    );
    registry_writer
        .execute_batch("ROLLBACK")
        .expect("release registry writer");
}

fn doctor_graph_cleanup_uses_split_roots_and_keeps_json_stdout_clean() {
    let lf = LinkedFixture::new("repo-doctor", Some("orbit-worktree-doctor"));
    let (local_marker, shared_marker) = (
        lf.linked.join(".orbit/graph/local.db"),
        lf.main_repo.join(".orbit/knowledge/graph/shared.db"),
    );
    for marker in [&local_marker, &shared_marker] {
        mkdir(marker.parent().expect("graph parent"));
        write(marker, b"retired");
    }
    // Doctor audits stores a writable command created; it never creates them.
    lf.fixture.jv(&lf.linked, "task list --json");
    for (case, cmd, exists) in [
        ("ordinary", "doctor --json", true),
        ("cleaned", "doctor --remove-graph --json", false),
    ] {
        let shown = lf.fixture.jv(&lf.linked, cmd);
        assert_eq!(local_marker.exists(), exists, "{case} local marker");
        assert_eq!(shared_marker.exists(), exists, "{case} shared marker");
        assert!(
            json_rows(&shown)
                .iter()
                .all(|row| row["check"] != "graph-index"),
            "{case}: no graph-index row"
        );
    }
    lf.fixture.jv(&lf.linked, "doctor --remove-graph --json");
}

#[test]
fn remove_guides_repair_when_checkout_parent_is_missing() {
    isolated!("worktree_resolution::remove_guides_repair_when_checkout_parent_is_missing");
    let fixture = Fixture::new("live");
    write_machine_identity(
        &fixture.home,
        "hm_worktree_resolution",
        "worktree-resolution",
    );
    Fixture::seed_repo(&fixture.repo);
    fixture.init(&fixture.repo);
    let missing_parent = fixture.temp.path().join("removed-mount");
    let checkout = missing_parent.join("project");
    Fixture::seed_repo(&checkout);
    fixture.ok(&checkout, "workspace init --name removed-project");
    fixture.add_task(&checkout, "preserved task", "seed a bundle");
    let partitions = fixture.home.join(".orbit/tasks/workspaces");
    let before = task_store_partitions(&partitions);
    assert!(before.values().any(|bundles| !bundles.is_empty()));
    fs::remove_dir_all(&missing_parent).expect("remove checkout and parent");
    let output = fixture.output_env(
        &fixture.repo,
        &["workspace", "remove", "removed-project"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert!(output.status.success(), "{}", stderr_of(&output));
    let guidance = stdout_of(&output);
    for (needle, reason) in [
        (
            "populated, readable immediate parent",
            "repair requires positive absence evidence",
        ),
        ("unreachable", "missing parent preserves the partition"),
        (
            "--fix-orphan-task-stores --confirm",
            "confirmed repair is named",
        ),
    ] {
        contains(&guidance, needle, reason);
    }
    // Doctor's aggregate exit status also reflects unrelated host checks.
    assert_orphan_repair_ok(&fixture, &fixture.repo, false);
    let after = task_store_partitions(&partitions);
    for (partition, bundles) in before {
        assert_eq!(
            after.get(&partition),
            Some(&bundles),
            "unreachable bundles survive repair"
        );
    }
}

/// [ORB-12131, ORB-12143, ORB-14516, ORB-29342] `--fix-orphan-task-stores`
/// deletes task data. It refuses without `--confirm`. Once confirmed it
/// removes only an empty partition and a populated one whose checkout is
/// absent beneath a populated, readable immediate parent. The partitions,
/// task bundle contents, and registry bindings of a live checkout, of offline
/// live checkouts behind an empty mount directory or vanished mount point, of
/// a checkout behind a dangling or non-directory parent, and with no binding
/// at all are preserved; remounting the offline checkouts restores them as
/// live claims with readable tasks.
#[test]
fn doctor_orphan_task_store_repair_deletes_only_confirmed_absent_checkouts() {
    isolated!(
        "worktree_resolution::doctor_orphan_task_store_repair_deletes_only_confirmed_absent_checkouts"
    );
    let (fx, home, partitions) = orphan_store_fixture();
    let base = fx.temp.path();
    let (deleted_vol, file_vol, empty_mnt, removed_mnt, offline) = (
        base.join("deleted-volume"),
        base.join("file-volume"),
        base.join("empty-mount"),
        base.join("removed-mount"),
        base.join("offline-backing"),
    );
    mkdir(&offline);
    #[cfg(unix)]
    let dangling_parent = base.join("dangling-parent");
    let mut checkouts = vec![
        ("live", base.join("live")),
        ("gone", deleted_vol.join("gone")),
        ("unreachable", file_vol.join("unreachable")),
        ("empty-mount", empty_mnt.join("proj")),
        ("removed-mount", removed_mnt.join("proj")),
    ];
    #[cfg(unix)]
    checkouts.push(("dangling-parent", dangling_parent.join("proj")));
    let partition_of = seed_partitioned_checkouts(&fx, &partitions, checkouts);
    mkdir(&partitions.join("ws_residue"));
    mkdir(&partitions.join("ws_unowned/ORB-00077"));
    let before = task_store_partitions(&partitions);
    let mut bundle_yaml_before = BTreeMap::new();
    for (&name, partition) in &partition_of {
        let bundles = &before[partition];
        assert_eq!(
            bundles.len(),
            1,
            "{name} partition holds its bundle: {before:?}"
        );
        let task_id = bundles.iter().next().expect("seeded bundle id").clone();
        let yaml = read_str(&partitions.join(partition).join(&task_id).join("task.yaml"));
        contains(&yaml, &format!("{name} task"), "seeded bundle title");
        bundle_yaml_before.insert(name, (task_id, yaml));
    }
    // Demonstrably deleted checkout: absent beneath a populated, readable immediate parent.
    fs::remove_dir_all(deleted_vol.join("gone")).expect("delete checkout");
    write(&deleted_vol.join("sibling"), b"still mounted");
    // Non-directory parent (ENOTDIR).
    fs::remove_dir_all(&file_vol).expect("remove volume");
    write(&file_vol, b"not a directory");
    // Offline live checkouts moved aside to simulate an empty mount directory
    // and a vanished mount point while the bound checkouts remain intact.
    let (offline_empty_proj, offline_removed_mnt) = (
        offline.join("empty-mount-proj"),
        offline.join("removed-mount"),
    );
    fs::rename(empty_mnt.join("proj"), &offline_empty_proj).expect("unmount empty-mount checkout");
    fs::rename(&removed_mnt, &offline_removed_mnt).expect("unmount removed-mount directory");
    #[cfg(unix)]
    {
        fs::remove_dir_all(&dangling_parent).expect("remove symlink parent checkout");
        std::os::unix::fs::symlink(base.join("offline-volume"), &dangling_parent)
            .expect("create dangling parent symlink");
        assert!(fs::symlink_metadata(&dangling_parent).is_ok());
        assert_eq!(
            fs::metadata(dangling_parent.join("proj"))
                .expect_err("checkout stat must enter confirm_absence")
                .kind(),
            std::io::ErrorKind::NotFound
        );
        assert!(
            fs::read_dir(&dangling_parent).is_err(),
            "ORB-14516: existing parent symlink must exercise the read_dir failure arm"
        );
    }
    let global_root = home.join(".orbit");
    let unreachable_names: Vec<_> = partition_of
        .keys()
        .copied()
        .filter(|name| !matches!(*name, "live" | "gone"))
        .collect();
    assert_orphan_classification(
        &global_root,
        &partitions,
        &partition_of,
        "gone",
        &unreachable_names,
        "ORB-29342",
    );
    let live = base.join("live");
    let diagnosed = fx.jv(&live, "doctor --json");
    let orphan_row = doctor_row(&diagnosed, "orphan-task-stores");
    assert_eq!(orphan_row["status"], "warning", "{orphan_row}");
    let diagnosis_message = orphan_row["message"].as_str().expect("diagnosis message");
    for (name, reason) in [
        ("empty-mount", "doctor reports empty-mount as unreachable"),
        (
            "removed-mount",
            "doctor reports removed-mount as unreachable",
        ),
        ("gone", "doctor reports gone as stale"),
    ] {
        contains(diagnosis_message, &partition_of[name], reason);
    }
    contains(
        orphan_row["remediation"].as_str().expect("remediation"),
        "populated, readable immediate parent",
        "doctor CLI explains evidence required before deleting task bundles",
    );
    let refused = fx.out(&live, "doctor --fix-orphan-task-stores --json");
    assert!(
        !refused.status.success(),
        "unconfirmed repair must refuse: {}",
        stdout_of(&refused)
    );
    assert_eq!(
        task_store_partitions(&partitions),
        before,
        "unconfirmed repair must not delete anything"
    );
    assert_orphan_repair_ok(&fx, &live, true);
    let mut expected = before;
    expected.remove(&partition_of["gone"]);
    expected.remove("ws_residue");
    assert_eq!(
        task_store_partitions(&partitions),
        expected,
        "only empty residue and demonstrably deleted checkouts may go"
    );
    assert!(
        !orbit_cmd::task_store::partition_is_bound(&global_root, &partition_of["gone"])
            .expect("check retired binding"),
        "repair must retire gone's binding"
    );
    for name in &unreachable_names {
        assert!(
            orbit_cmd::task_store::partition_is_bound(&global_root, &partition_of[name])
                .expect("check retained binding"),
            "ORB-29342: repair must retain {name}'s binding"
        );
    }
    for name in std::iter::once(&"live").chain(unreachable_names.iter()) {
        let (task_id, expected_yaml) = &bundle_yaml_before[name];
        let actual_yaml = read_str(
            &partitions
                .join(&partition_of[name])
                .join(task_id)
                .join("task.yaml"),
        );
        assert_eq!(
            &actual_yaml, expected_yaml,
            "ORB-29342: repair must preserve {name}'s task bundle contents"
        );
    }
    // Remount the offline live checkouts: each becomes a live claim again and
    // its seeded task remains readable through the CLI.
    fs::rename(&offline_empty_proj, empty_mnt.join("proj")).expect("remount empty-mount checkout");
    fs::rename(&offline_removed_mnt, &removed_mnt).expect("remount removed-mount directory");
    #[cfg(unix)]
    {
        let target = base.join("offline-volume");
        mkdir(&target.join("proj"));
        fs::remove_file(&dangling_parent).expect("remove dangling parent symlink");
        std::os::unix::fs::symlink(&target, &dangling_parent)
            .expect("restore parent behind a live directory");
    }
    let restored = orbit_cmd::task_store::inspect_task_store_partitions(&global_root)
        .expect("inspect restored checkouts")
        .expect("partitions exist");
    let mut remounted = vec!["empty-mount", "removed-mount"];
    #[cfg(unix)]
    remounted.push("dangling-parent");
    for name in remounted {
        let path = partitions.join(&partition_of[name]);
        assert!(
            restored
                .unreachable
                .iter()
                .all(|part| part.partition.path != path)
                && restored.stale.iter().all(|part| part.path != path),
            "ORB-29342: remounted {name} must become a live claim: {restored:?}"
        );
    }
    for (name, repo) in [
        ("empty-mount", empty_mnt.join("proj")),
        ("removed-mount", removed_mnt.join("proj")),
    ] {
        let listed = fx.jv(&repo, "task list --json");
        let tasks = listed
            .as_array()
            .unwrap_or_else(|| panic!("{name} tasks array: {listed}"));
        assert!(
            tasks
                .iter()
                .any(|task| task["title"].as_str() == Some(&format!("{name} task"))),
            "ORB-29342: remounted {name} checkout must read back its preserved task: {listed}"
        );
    }
}

/// [ORB-29113] A checkout hidden behind a permission failure stays
/// unreachable and keeps its partition through the confirmed repair, while a
/// plain-absent sibling in the same run is still reclaimed.
#[cfg(unix)]
#[test]
fn doctor_orphan_store_perm_denied_keeps_partition() {
    isolated!("worktree_resolution::doctor_orphan_store_perm_denied_keeps_partition");
    // Root reads through any mode bits, so an access refusal needs an ordinary user.
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        #[allow(
            clippy::print_stderr,
            reason = "the test gate must see when this host runs as root and the case is skipped"
        )]
        {
            eprintln!("SKIP: permission-denied check requires a non-root user");
        }
        return;
    }
    let (fx, home, partitions) = orphan_store_fixture();
    let base = fx.temp.path();
    let locked_volume = base.join("locked-volume");
    let partition_of = seed_partitioned_checkouts(
        &fx,
        &partitions,
        vec![
            ("live", base.join("live")),
            ("gone", base.join("deleted/gone")),
            ("locked", locked_volume.join("proj")),
        ],
    );
    fs::remove_dir_all(base.join("deleted/gone")).expect("delete checkout");
    write(&base.join("deleted/sibling"), b"still mounted");
    let _restore = RestorePermissions::set_mode(&locked_volume, 0o000);
    assert_eq!(
        fs::metadata(locked_volume.join("proj"))
            .expect_err("checkout stat must refuse")
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let global_root = home.join(".orbit");
    assert_orphan_classification(
        &global_root,
        &partitions,
        &partition_of,
        "gone",
        &["locked"],
        "ORB-29113",
    );
    assert_orphan_repair_ok(&fx, &base.join("live"), true);
    not_exists(
        &partitions.join(&partition_of["gone"]),
        "the confirmed-absent partition must go",
    );
    assert!(
        partitions.join(&partition_of["locked"]).is_dir(),
        "the unreachable partition must stay"
    );
    assert!(
        orbit_cmd::task_store::partition_is_bound(&global_root, &partition_of["locked"])
            .expect("check retained binding"),
        "ORB-29113: repair must retain the locked checkout's binding"
    );
}

/// A partition whose bundle inventory cannot be read completely is reported as
/// unreadable and survives the confirmed repair with its bundles and binding,
/// even when its checkout is confirmed gone, while proven-empty residue in the
/// same run is still reclaimed.
#[cfg(unix)]
#[test]
fn doctor_orphan_store_unreadable_inventory_keeps_partition() {
    isolated!("worktree_resolution::doctor_orphan_store_unreadable_inventory_keeps_partition");
    // Root reads through any mode bits, so an access refusal needs an ordinary user.
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        #[allow(
            clippy::print_stderr,
            reason = "the test gate must see when this host runs as root and the case is skipped"
        )]
        {
            eprintln!("SKIP: unreadable-inventory check requires a non-root user");
        }
        return;
    }
    let (fx, home, partitions) = orphan_store_fixture();
    let base = fx.temp.path();
    let partition_of = seed_partitioned_checkouts(
        &fx,
        &partitions,
        vec![
            ("live", base.join("live")),
            ("unlisted", base.join("deleted/unlisted")),
            ("unstattable", base.join("deleted/unstattable")),
        ],
    );
    for name in ["unlisted", "unstattable"] {
        fs::remove_dir_all(base.join("deleted").join(name)).expect("delete checkout");
    }
    write(&base.join("deleted/sibling"), b"still mounted");
    mkdir(&partitions.join("ws_residue"));
    let before = task_store_partitions(&partitions);

    // No read bit: the listing fails. No search bit: the listing succeeds but
    // no entry's type can be read.
    let unlisted = RestorePermissions::set_mode(&partitions.join(&partition_of["unlisted"]), 0o300);
    let unstattable =
        RestorePermissions::set_mode(&partitions.join(&partition_of["unstattable"]), 0o600);

    let live = base.join("live");
    // The state-directory permission check also fails on these modes, so
    // neither doctor run exits zero.
    let output = fx.out(&live, "doctor --json");
    let diagnosed = serde_json::from_slice(&output.stdout).expect("doctor JSON report");
    let row = doctor_row(&diagnosed, "orphan-task-stores");
    assert_eq!(row["status"], "warning", "{row}");
    let message = row["message"].as_str().expect("diagnosis message");
    contains(
        message,
        "2 task-store partition(s) could not be read completely",
        "doctor reports the uncertainty",
    );
    for name in ["unlisted", "unstattable"] {
        contains(message, &partition_of[name], "doctor names the partition");
    }
    assert_orphan_repair_ok(&fx, &live, false);
    drop((unlisted, unstattable));

    let mut expected = before;
    expected.remove("ws_residue");
    assert_eq!(
        task_store_partitions(&partitions),
        expected,
        "only proven-empty residue may go"
    );
    let global_root = home.join(".orbit");
    for name in ["unlisted", "unstattable"] {
        assert!(
            orbit_cmd::task_store::partition_is_bound(&global_root, &partition_of[name])
                .expect("check retained binding"),
            "repair must retain {name}'s binding"
        );
    }
    // A bundle link that resolves nowhere leaves the inventory incomplete too,
    // so deregistering must not report the partition as empty.
    std::os::unix::fs::symlink(
        base.join("offline"),
        partitions.join("ws_unlisted/ORB-00099"),
    )
    .expect("link an offline bundle");
    let removed = fx.output_env(
        &live,
        &["workspace", "remove", "unlisted"],
        &[("ORBIT_OPERATOR", "1")],
    );
    assert!(removed.status.success(), "{}", stderr_of(&removed));
    contains(
        &stdout_of(&removed),
        "task bundle count unknown",
        "removal reports the kept partition",
    );
}

/// `--fix-stale-locks` clears a dead holder record while preserving its file.
/// It keeps a live holder record, and a dead record in a file a live process
/// holds through the OS lock.
#[cfg(unix)]
fn doctor_stale_lock_repair_keeps_locks_a_live_process_holds() {
    let fixture = Fixture::seeded("repo");
    let repo = fixture.repo.as_path();
    fixture.init(repo);
    let state_dir = repo.join(".orbit/state");
    let dead_pid = reaped_child_pid();
    let (dead_lock, live_lock, held_lock) = (
        state_dir.join(".crashed-op.lock"),
        state_dir.join(".live-op.lock"),
        state_dir.join(".held-op.lock"),
    );
    write_lock_holder(&dead_lock, dead_pid, "crashed op");
    write_lock_holder(&live_lock, std::process::id(), "live op");
    write_lock_holder(&held_lock, dead_pid, "stale metadata");
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&held_lock)
        .expect("open held lock");
    held.lock().expect("hold the lock");
    let rows = fixture.jv(repo, "doctor --fix-stale-locks --json");
    held.unlock().expect("release the lock");
    assert_doctor_ok(&rows, "fix-stale-locks", "the repair reports its outcome");
    assert_eq!(
        fs::read(&dead_lock).expect("dead holder's lock file remains"),
        b"",
        "a dead holder's record is cleared"
    );
    assert!(
        orbit_common::fs::file_lock::read_file_lock_holder(&live_lock)
            .is_some_and(|holder| holder.pid == std::process::id()),
        "a live holder's record must remain"
    );
    assert!(
        orbit_common::fs::file_lock::read_file_lock_holder(&held_lock)
            .is_some_and(|holder| holder.pid == dead_pid),
        "a held lock's record must remain whatever its metadata says"
    );
}

/// `--remove-graph` refuses to walk through a symlinked `knowledge` ancestor.
/// The public runtime cleanup matrix separately proves graph-leaf unlinking;
/// this real CLI refusal keeps the ancestor link and outside sentinels.
#[cfg(unix)]
fn doctor_graph_cleanup_never_deletes_through_symlinks() {
    let fixture = Fixture::seeded("repo");
    let repo = fixture.repo.as_path();
    fixture.init(repo);
    let outside = fixture.temp.path().join("outside");
    let (outside_marker, external_graph) = (outside.join("keep.db"), outside.join("graph"));
    let external_graph_marker = external_graph.join("keep.db");
    mkdir(&external_graph);
    write(&outside_marker, b"keep");
    write(&external_graph_marker, b"keep");
    let knowledge_link = repo.join(".orbit/knowledge");
    if knowledge_link.exists() {
        fs::remove_dir_all(&knowledge_link).expect("clear knowledge");
    }
    std::os::unix::fs::symlink(&outside, &knowledge_link).expect("link knowledge");
    let refused = fixture.out(repo, "doctor --remove-graph --json");
    assert!(
        !refused.status.success(),
        "symlinked ancestor refused: {}",
        stdout_of(&refused)
    );
    assert!(
        external_graph_marker.is_file(),
        "cleanup must not delete through symlinked ancestor"
    );
    assert!(outside_marker.is_file(), "outside marker must remain");
    assert!(
        fs::symlink_metadata(&knowledge_link)
            .expect("knowledge link")
            .file_type()
            .is_symlink(),
        "the ancestor link itself stays"
    );
}

/// Root-resolution precedence observed through `config show --json`: an
/// explicit `--root` beats `ORBIT_ROOT`, which beats linked-worktree
/// discovery, which beats walking up from a subdirectory. `--workspace`
/// selects a registered checkout from outside any repository. An explicit
/// root that is not an initialized workspace is refused, not adopted.
fn root_resolution_precedence() {
    let fixture = Fixture::seeded("main");
    let base = fs::canonicalize(fixture.temp.path()).expect("canonical tempdir");
    let mr = fixture.repo.as_path();
    let (or, lk, os, un) = (
        base.join("other"),
        base.join("main-linked"),
        base.join("outside"),
        base.join("uninitialized"),
    );
    for dir in [fixture.home.as_path(), mr, &or, &os, &un] {
        mkdir(dir);
    }
    Fixture::seed_repo(&or);
    fixture.linked_worktree(&lk, Some("root-precedence"));
    fixture.ok(mr, "workspace init --name main");
    fixture.ok(&or, "workspace init --name other");
    let sd = mr.join("src/nested");
    mkdir(&sd);
    let (mo_dir, oo_dir, lo_dir) = (mr.join(".orbit"), or.join(".orbit"), lk.join(".orbit"));
    let (mo, oo, lo, un_p) = (
        mo_dir.as_path(),
        oo_dir.as_path(),
        lo_dir.as_path(),
        un.as_path(),
    );
    let case =
        |name, cwd, root, env, ws, exp| assert_root_case(&fixture, name, cwd, root, env, ws, exp);
    case("from main", mr, None, None, None, Some((mo, mo)));
    case(
        "--root beats env+linked",
        &lk,
        Some(mo),
        Some(oo),
        None,
        Some((mo, mo)),
    );
    case(
        "ORBIT_ROOT beats linked",
        &lk,
        None,
        Some(oo),
        None,
        Some((oo, oo)),
    );
    case("linked shares main", &lk, None, None, None, Some((mo, lo)));
    case(
        "subdirectory walks up",
        &sd,
        None,
        None,
        None,
        Some((mo, mo)),
    );
    case(
        "--workspace from outside",
        &os,
        None,
        None,
        Some("other"),
        Some((oo, oo)),
    );
    case(
        "--root must be initialized",
        mr,
        Some(un_p),
        None,
        None,
        None,
    );
    case("ORBIT_ROOT must be init", mr, None, Some(un_p), None, None);
    not_exists(&lo_dir, "resolution must not materialize linked .orbit");
}

/// Verify config reports the shared store and checkout-local roots without
/// the retired root aliases.
fn assert_root_case(
    fixture: &Fixture,
    name: &str,
    cwd: &Path,
    root_flag: Option<&Path>,
    env_root: Option<&Path>,
    workspace: Option<&str>,
    expected: Option<(&Path, &Path)>,
) {
    let mut args: Vec<String> = Vec::new();
    if let Some(root) = root_flag {
        args.extend(["--root".to_string(), arg(root)]);
    }
    if let Some(workspace) = workspace {
        args.extend(["--workspace".to_string(), workspace.to_string()]);
    }
    args.extend(["config", "show", "--json"].map(String::from));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = fixture.output_root(cwd, &refs, env_root);
    match expected {
        Some((shared, local)) => {
            assert!(output.status.success(), "{name}: {}", stderr_of(&output));
            let value: Value = serde_json::from_slice(&output.stdout).expect("config");
            assert_root_fields(&value, shared, local);
        }
        None => assert!(!output.status.success(), "{name}: {}", stdout_of(&output)),
    }
}

fn assert_root_fields(value: &Value, shared_root: &Path, local_root: &Path) {
    let (shared, local) = (shared_root.to_string_lossy(), local_root.to_string_lossy());
    assert_eq!(string_field(value, "shared_root"), shared.as_ref());
    assert_eq!(string_field(value, "local_root"), local.as_ref());
    for legacy in ["workspace_root", "root", "selected_root"] {
        assert!(
            value.get(legacy).is_none(),
            "legacy `{legacy}` alias must be removed from `config show --json` output (use `shared_root`)"
        );
    }
}

fn wait_for_run_terminal_state(custom_root: &Path, run_id: &str) -> Value {
    let observer = rusqlite::Connection::open_with_flags(
        custom_root.join("orbit.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open run observer");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let last = observer
            .query_row(
                "SELECT state, pid, started_at FROM job_runs WHERE run_id = ?1",
                [run_id],
                |row| {
                    Ok(serde_json::json!({"run": {
                        "state": row.get::<_, String>(0)?,
                        "pid": row.get::<_, Option<u32>>(1)?,
                        "started_at": row.get::<_, Option<String>>(2)?,
                    }}))
                },
            )
            .expect("observe the submitted run");
        if last["run"]["state"]
            .as_str()
            .is_some_and(|state| state != "pending" && state != "running")
        {
            return last;
        }
        assert!(
            Instant::now() < deadline,
            "{}",
            detached_worker_diagnostic(custom_root, run_id, &last)
        );
        thread::sleep(Duration::from_millis(50));
    }
}

fn detached_worker_diagnostic(custom_root: &Path, run_id: &str, last: &Value) -> String {
    let worker_log = custom_root
        .join("state/logs")
        .join(format!("{run_id}.worker.log"));
    let worker_log_text = fs::read_to_string(&worker_log)
        .unwrap_or_else(|error| format!("<missing worker log {}: {error}>", worker_log.display()));
    let config = fs::read_to_string(custom_root.join("config.toml")).unwrap_or_default();
    format!(
        "run {run_id} stayed non-terminal under --root {}; state={} pid={} started_at={}; last show={last}; config.toml:\n{config}\nworker log:\n{worker_log_text}",
        custom_root.display(),
        last["run"]["state"].as_str().unwrap_or("missing"),
        last["run"]["pid"],
        last["run"]["started_at"]
    )
}

/// `workspace init` only seeds `[crews]` / `default_crew` when it sees an agent
/// CLI on PATH. The stub planted by [`plant_agent_cli_stub`] covers the common
/// case; write the same contract into the isolated root so a detached worker
/// cannot lose crew resolution if detection did not stick.
fn pin_default_crew_for_isolated_root(custom_root: &Path) {
    let config_path = custom_root.join("config.toml");
    let existing = fs::read_to_string(&config_path).unwrap_or_default();
    if existing.contains("default_crew") && existing.contains("[crews.") {
        return;
    }
    write(
        &config_path,
        "[workflow]\ndefault_crew = \"codex\"\n\n[crews.codex]\nprovider = \"codex\"\nmodel = \"gpt-5.4\"\n",
    );
}

fn string_field<'a>(value: &'a Value, field: &str) -> &'a str {
    value
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("expected string field `{field}` in {value}"))
}

fn orbit_command(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    orbit_root: Option<&Path>,
) -> AssertCommand {
    let mut command = cargo_bin_cmd!("orbit");
    command
        .current_dir(cwd)
        .env(
            "PATH",
            stub_first_path(&plant_agent_cli_stub(home, "codex")),
        )
        .env("HOME", home)
        .env("USERPROFILE", home)
        .timeout(ORBIT_COMMAND_TIMEOUT)
        .args(args);
    // Prevent ambient managed-run authority from changing child behavior (ORB-11300).
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command.env_remove("LLVM_PROFILE_FILE");
    match orbit_root {
        Some(path) => command.env("ORBIT_ROOT", path),
        None => command.env_remove("ORBIT_ROOT"),
    };
    command
}

fn write_machine_identity(home: &Path, id: &str, name: &str) {
    mkdir(&home.join(".orbit"));
    write(
        &home.join(".orbit/config.toml"),
        format!("[machine]\nid = \"{id}\"\nname = \"{name}\"\ntask_prefix = \"ORB\"\n"),
    );
}

fn orphan_store_fixture() -> (Fixture, PathBuf, PathBuf) {
    let fixture = Fixture::new("live");
    let home = fixture.home.clone();
    write_machine_identity(&home, "hm_worktree_resolution", "worktree-resolution");
    plant_agent_cli_stub(&home, "claude");
    let partitions = home.join(".orbit/tasks/workspaces");
    (fixture, home, partitions)
}

fn seed_partitioned_checkouts<'a>(
    fixture: &Fixture,
    partitions: &Path,
    checkouts: Vec<(&'a str, PathBuf)>,
) -> BTreeMap<&'a str, String> {
    let mut partition_of = BTreeMap::new();
    for (name, repo) in checkouts {
        Fixture::seed_repo(&repo);
        let before = task_store_partitions(partitions);
        fixture.success(&repo, &["workspace", "init", "--name", name]);
        fixture.add_task(&repo, &format!("{name} task"), "seed a task bundle");
        let created: Vec<_> = task_store_partitions(partitions)
            .into_keys()
            .filter(|partition| !before.contains_key(partition))
            .collect();
        let [partition] = created.as_slice() else {
            panic!("{name} must create exactly one partition: {created:?}");
        };
        partition_of.insert(name, partition.clone());
    }
    partition_of
}

fn assert_orphan_classification(
    global_root: &Path,
    partitions: &Path,
    partition_of: &BTreeMap<&str, String>,
    stale_name: &str,
    unreachable_names: &[&str],
    issue: &str,
) {
    let classified = orbit_cmd::task_store::inspect_task_store_partitions(global_root)
        .expect("inspect partition classifications")
        .expect("partitions exist");
    let stale: Vec<_> = classified
        .stale
        .iter()
        .map(|partition| partition.path.clone())
        .collect();
    assert_eq!(
        stale,
        vec![partitions.join(&partition_of[stale_name])],
        "{issue}: only a checkout absent beneath a populated, readable immediate parent is stale: {classified:?}"
    );
    for name in unreachable_names {
        assert!(
            classified
                .unreachable
                .iter()
                .any(|part| part.partition.path == partitions.join(&partition_of[name])),
            "{issue}: {name} must stay unreachable: {classified:?}"
        );
    }
}

/// Every task-store partition under `partitions`, mapped to the task bundles
/// (subdirectories) it holds.
fn task_store_partitions(partitions: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let directory_names = |dir: &Path| {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect::<BTreeSet<_>>()
    };
    directory_names(partitions)
        .into_iter()
        .map(|partition| {
            (
                partition.clone(),
                directory_names(&partitions.join(&partition)),
            )
        })
        .collect()
}

/// PID of a child that has already exited and been reaped: a holder that is certainly dead.
#[cfg(unix)]
fn reaped_child_pid() -> u32 {
    let mut child = StdCommand::new("true").spawn().expect("spawn child");
    let pid = child.id();
    child.wait().expect("reap child");
    pid
}

/// Write the holder record an Orbit file lock carries.
#[cfg(unix)]
fn write_lock_holder(path: &Path, pid: u32, label: &str) {
    mkdir(path.parent().expect("lock parent"));
    write(
        path,
        serde_json::json!({"pid": pid, "acquired_at": "2026-10-03T00:00:00Z", "label": label})
            .to_string(),
    );
}

/// Executable no-op in `<home>/stub-bin` so `workspace init` crew seeding
/// finds an agent CLI on every host (see `orbit_command`).
fn plant_agent_cli_stub(home: &Path, name: &str) -> PathBuf {
    let bin = home.join("stub-bin");
    mkdir(&bin);
    let stub = bin.join(name);
    write(&stub, "#!/bin/sh\nexit 0\n");
    #[cfg(unix)]
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755))
        .expect("mark the stub agent CLI executable");
    bin
}

/// `PATH` with the fixture's stub directory first, so agent detection sees the
/// stubs regardless of what the host has installed.
fn stub_first_path(bin: &Path) -> std::ffi::OsString {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let mut entries = vec![bin.to_path_buf()];
    entries.extend(std::env::split_paths(&inherited));
    std::env::join_paths(entries).expect("join PATH entries")
}

fn assert_inactive_plugin(fixture: &Fixture, cwd: &Path, name: &str, source: &Path) {
    let plugin = fixture.auto_task(cwd, name);
    assert_eq!(plugin["inactive_plugin"]["namespace"], "absent-probe");
    contains(
        plugin["skipped_reason"].as_str().expect("inactive reason"),
        &arg(source),
        "inactive reason must name supplying catalog",
    );
    assert_auto_task_hidden(
        &fixture.auto_tasks(cwd, false),
        name,
        "inactive plugin definitions stay hidden",
    );
    let all = fixture.auto_tasks(cwd, true);
    assert!(json_rows(&all).iter().any(|row| {
        row["name"] == name && row["inactive_plugin"]["namespace"] == "absent-probe"
    }));
}

fn json_rows(value: &Value) -> &[Value] {
    value
        .as_array()
        .unwrap_or_else(|| panic!("expected JSON rows: {value}"))
}

fn assert_auto_task_hidden(listed: &Value, name: &str, reason: &str) {
    assert!(
        !json_rows(listed).iter().any(|row| row["name"] == name),
        "{reason}: {name}: {listed}"
    );
}

fn assert_definition_source(shown: &Value, root: &Path, path: &Path) {
    assert_eq!(shown["definition_source"]["root"], arg(root).as_str());
    assert_eq!(shown["definition_source"]["path"], arg(path).as_str());
}

fn write_auto_task_fixture(orbit_dir: &Path, description: &str) {
    let directory = orbit_dir.join("auto_tasks");
    mkdir(&directory);
    write(
        &directory.join("candidate-probe.yaml"),
        format!(
            "schemaVersion: 1\nname: candidate-probe\ndescription: {description}\nenabled: false\nschedule:\n  cron: 0 * * * *\ntemplate:\n  title: Inspect candidate definition\n  description: Exercise definition-source selection.\n  acceptance_criteria:\n  - The selected definition is reported.\n  task_type: chore\n  tags:\n  - candidate-probe\n  priority: low\n  complexity: low\n  status: backlog\ndedupe: skip_if_open\ncreated_by: system\ncreated_at: 2026-09-14T00:00:00Z\nupdated_by: system\nupdated_at: 2026-09-14T00:00:00Z\n"
        ),
    );
}

fn doctor_providers_with_explicit_root_does_not_bind_parent_of_data_dir() {
    check_data_dir_checkout(DataDirSetup::ProvidersFromHome);
}

fn clean_root_workspace_init_then_auto_task_list_succeeds() {
    check_data_dir_checkout(DataDirSetup::Clean);
}

fn workspace_init_force_rebinds_synthetic_data_dir_checkout() {
    check_data_dir_checkout(DataDirSetup::SyntheticCheckout);
}

fn check_data_dir_checkout(setup: DataDirSetup) {
    let fixture = Fixture::seeded("qa-ws");
    let (home, repo, data_dir) = (
        fixture.home.as_path(),
        fixture.repo.as_path(),
        fixture.temp.path().join("qa-root"),
    );
    mkdir(&data_dir);
    let data_dir_arg = arg(&data_dir);
    let from_home = !matches!(setup, DataDirSetup::Clean);
    let root_flag: &[&str] = &["--root", &data_dir_arg];
    fixture.success(
        if from_home { home } else { repo },
        &[
            &[
                "init",
                "--non-interactive",
                "--machine-name",
                "qa",
                "--task-prefix",
                "QAZ",
            ],
            root_flag,
        ]
        .concat(),
    );
    if from_home {
        fixture.success(
            home,
            &[root_flag, &["doctor", "providers", "--format", "json"]].concat(),
        );
    }
    match setup {
        DataDirSetup::ProvidersFromHome => {
            let parent = canonicalize_or_original(data_dir.parent().expect("data dir parent"));
            for (workspace_id, repo_root, orbit_dir) in checkout_bindings(&data_dir) {
                assert_ne!(
                    canonicalize_or_original(Path::new(&repo_root)),
                    parent,
                    "doctor providers bound parent(data-dir) as {workspace_id} repo_root={repo_root} orbit_dir={orbit_dir}"
                );
            }
        }
        DataDirSetup::SyntheticCheckout => seed_synthetic_data_dir_checkout(&data_dir),
        DataDirSetup::Clean => {}
    }
    let mut bind = vec!["--root", &data_dir_arg, "workspace", "init", "--name", "qa"];
    if from_home {
        bind.push("--force");
    }
    bind.extend(["--format", "json"]);
    fixture.success(repo, &bind);
    if matches!(setup, DataDirSetup::SyntheticCheckout) {
        let (repo_canon, data_canon, bindings) = (
            canonicalize_or_original(repo),
            canonicalize_or_original(&data_dir),
            checkout_bindings(&data_dir),
        );
        assert!(
            bindings.iter().any(|(workspace_id, repo_root, orbit_dir)| {
                workspace_id == "ws_qa"
                    && canonicalize_or_original(Path::new(repo_root)) == repo_canon
                    && canonicalize_or_original(Path::new(orbit_dir)) == data_canon
            }),
            "expected ws_qa checkout for the git repo; got {bindings:?}"
        );
        assert!(
            bindings
                .iter()
                .all(|(workspace_id, _, orbit_dir)| workspace_id != "tmp-5b7149"
                    || canonicalize_or_original(Path::new(orbit_dir)) != data_canon),
            "synthetic tmp-* row must not keep the data dir: {bindings:?}"
        );
    }
    let listed = fixture.json(
        repo,
        &[root_flag, &["workspace", "list", "--format", "json"]].concat(),
    );
    assert!(
        json_rows(&listed)
            .iter()
            .any(|workspace| workspace["id"].as_str() == Some("ws_qa")),
        "workspace list missing ws_qa: {listed}"
    );
    fixture.json(
        repo,
        &[root_flag, &["auto-task", "list", "--format", "json"]].concat(),
    );
}

fn checkout_bindings(data_dir: &Path) -> Vec<(String, String, String)> {
    let db = data_dir.join("tasks/index.sqlite");
    if !db.is_file() {
        return Vec::new();
    }
    let conn = rusqlite::Connection::open(&db).expect("open task registry");
    let mut stmt = conn
        .prepare("SELECT workspace_id, repo_root, orbit_dir FROM workspace_checkout_bindings")
        .expect("prepare checkout query");
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .expect("query checkout bindings");
    rows.collect::<Result<Vec<_>, _>>()
        .expect("collect checkout bindings")
}

fn seed_synthetic_data_dir_checkout(data_dir: &Path) {
    let db = data_dir.join("tasks/index.sqlite");
    let now = "2026-08-22T00:00:00+00:00";
    let parent = canonicalize_or_original(data_dir.parent().expect("data dir parent"));
    let data_canon = canonicalize_or_original(data_dir);
    let conn = rusqlite::Connection::open(&db).expect("open task registry");
    conn.execute(
        "INSERT INTO workspace_bindings (workspace_id, slug, repo_fingerprint, created_at, updated_at) VALUES (?1, ?2, NULL, ?3, ?3)",
        rusqlite::params!["tmp-5b7149", "tmp", now],
    )
    .expect("insert synthetic workspace");
    conn.execute(
        "INSERT INTO workspace_checkout_bindings (workspace_id, repo_root, workspace_path, orbit_dir, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        rusqlite::params![
            "tmp-5b7149",
            parent.to_string_lossy().as_ref(),
            parent.to_string_lossy().as_ref(),
            data_canon.to_string_lossy().as_ref(),
            now,
        ],
    )
    .expect("insert synthetic checkout");
    write(
        &data_dir.join("config.yaml"),
        "schema_version: 1\nworkspace_id: tmp-5b7149\n",
    );
}

fn canonicalize_or_original(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn registered_workspace_id(fixture: &Fixture, repo: &Path) -> String {
    let listed = fixture.workspace_list(repo);
    let repo = canonicalize_or_original(repo);
    listed
        .as_array()
        .expect("workspace list rows")
        .iter()
        .find(|row| {
            row["repo_root"]
                .as_str()
                .is_some_and(|root| canonicalize_or_original(Path::new(root)) == repo)
        })
        .and_then(|row| row["id"].as_str())
        .unwrap_or_else(|| panic!("registered workspace for {}: {listed}", repo.display()))
        .to_string()
}

fn config_stamp(path: &Path) -> ConfigStamp {
    let meta =
        fs::metadata(path).unwrap_or_else(|error| panic!("metadata {}: {error}", path.display()));
    ConfigStamp {
        bytes: fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display())),
        modified: meta
            .modified()
            .unwrap_or_else(|error| panic!("mtime {}: {error}", path.display())),
    }
}

fn assert_config_unchanged(path: &Path, stamp: &ConfigStamp, label: &str) {
    let now = config_stamp(path);
    assert_eq!(
        now.bytes, stamp.bytes,
        "{label}: live workspace config.toml content changed"
    );
    assert_eq!(
        now.modified, stamp.modified,
        "{label}: live workspace config.toml mtime changed"
    );
}

fn assert_indirect_workspace_refusal(output: &std::process::Output, live_root: &Path, cwd: &Path) {
    let stderr = stderr_of(output);
    assert!(
        !output.status.success(),
        "indirect workspace use must be refused: {stderr}"
    );
    let caller = cwd.join(".orbit");
    for (label, needle) in [
        ("resolved workspace", arg(live_root)),
        ("caller directory", arg(cwd)),
        ("caller .orbit", arg(&caller)),
        ("--root escape hatch", "--root".to_string()),
    ] {
        contains(&stderr, &needle, &format!("refusal must name {label}"));
    }
}

/// An empty `.orbit/` under a linked worktree must not bootstrap or rewrite
/// the main checkout. A nested directory that already has `config.toml`
/// resolves to itself, and ordinary reads keep the shared main root.
#[test]
fn empty_nested_orbit_in_linked_worktree_does_not_rewrite_main_workspace() {
    isolated!(
        "worktree_resolution::empty_nested_orbit_in_linked_worktree_does_not_rewrite_main_workspace"
    );
    let lf = LinkedFixture::new("repo-worktree", Some("orbit-empty-nested-orbit"));
    let fx = &lf.fixture;
    let main_config = lf.main_orbit.join("config.toml");
    fx.set_base_branch(&lf.main_repo, None, "agent-main", true);
    let stamp = config_stamp(&main_config);
    let unchanged = |label: &str| assert_config_unchanged(&main_config, &stamp, label);
    let work = lf.linked.join("scratch/work");
    mkdir(&work.join(".orbit"));
    assert_indirect_workspace_refusal(
        &fx.out(&work, "workspace init --force"),
        &lf.main_orbit,
        &work,
    );
    unchanged("workspace init --force");
    not_exists(
        &work.join(".orbit/config.toml"),
        "refused init must not initialize empty fixture",
    );
    assert_indirect_workspace_refusal(
        &fx.out(&work, "config set workflow.base_branch main"),
        &lf.main_orbit,
        &work,
    );
    unchanged("config set");
    let orbit_init = fx.out(
        &work,
        "init --non-interactive --skip-host-prerequisites \
         --machine-name empty-nested --task-prefix ENX",
    );
    assert!(
        orbit_init.status.success(),
        "orbit init targets global root: {}",
        stderr_of(&orbit_init)
    );
    unchanged("orbit init");
    not_exists(
        &work.join(".orbit/config.toml"),
        "orbit init must not write empty fixture config",
    );
    assert_root_fields(&fx.config_show(&work), &lf.main_orbit, &lf.linked_orbit);
    unchanged("config show from empty fixture");
    let with_config = lf.linked.join("scratch/with-config");
    mkdir(&with_config);
    let with_orbit = with_config.join(".orbit");
    let with_orbit_arg = arg(&with_orbit);
    fx.success(
        &with_config,
        &["--root", &with_orbit_arg, "workspace", "init"],
    );
    unchanged("explicit --root workspace init");
    assert_root_fields(&fx.config_show(&with_config), &with_orbit, &with_orbit);
    unchanged("config show from initialized nested fixture");
    let env_show = fx.output_root(&work, &["config", "show", "--json"], Some(&lf.main_orbit));
    assert!(env_show.status.success(), "{}", stderr_of(&env_show));
    let from_env: Value = serde_json::from_slice(&env_show.stdout).expect("config");
    assert_root_fields(&from_env, &lf.main_orbit, &lf.main_orbit);
    unchanged("ORBIT_ROOT config show");
    let bare = fx.temp.path().join("bare-orbit");
    mkdir(&bare);
    let uninit = fx.output_root(&work, &["config", "show", "--json"], Some(&bare));
    let uninit_stderr = stderr_of(&uninit);
    assert!(
        !uninit.status.success(),
        "uninitialized explicit root must fail: {uninit_stderr}"
    );
    contains(
        &uninit_stderr,
        "not an Orbit workspace",
        "uninitialized explicit root refusal",
    );
    unchanged("uninitialized explicit root");
    let fresh = fx.temp.path().join("fresh");
    Fixture::seed_repo(&fresh);
    fx.ok(&fresh, "workspace init");
    assert!(
        fresh.join(".orbit/config.yaml").is_file(),
        "fresh project init must bootstrap its .orbit"
    );
    unchanged("fresh project workspace init");
    assert_root_fields(
        &fx.config_show(&lf.linked),
        &lf.main_orbit,
        &lf.linked_orbit,
    );
    unchanged("config show from linked worktree");
    mkdir(&fx.home.join(".git"));
    fx.assert_refused(
        &fx.home,
        &["workspace", "init"],
        &["global Orbit root"],
        "global home refusal",
    );
    unchanged("global home workspace init");
}

/// An explicit `--workspace` selector names its target directly: a nested
/// empty `.orbit/` (or one holding a malformed config) in the caller's
/// working directory must not refuse the write, while an implicitly
/// selected write from the same directory stays refused.
#[test]
fn config_set_explicit_workspace_selector_bypasses_indirect_refusal() {
    isolated!(
        "worktree_resolution::config_set_explicit_workspace_selector_bypasses_indirect_refusal"
    );
    let fixture = Fixture::seeded("repo");
    let main_repo = fixture.repo.as_path();
    fixture.init(main_repo);
    fixture.set_base_branch(main_repo, None, "agent-main", true);
    let repo_b = canonicalize_or_original(&fixture.temp.path().join("repo-b"));
    Fixture::seed_repo(&repo_b);
    fixture.init(&repo_b);
    fixture.set_base_branch(&repo_b, None, "b-before", true);
    let (id_a, id_b) = (
        registered_workspace_id(&fixture, main_repo),
        registered_workspace_id(&fixture, &repo_b),
    );
    let (config_a, config_b) = (
        main_repo.join(".orbit/config.toml"),
        repo_b.join(".orbit/config.toml"),
    );
    let nested = main_repo.join("nested");
    mkdir(&nested.join(".orbit"));
    let (stamp_a, stamp_b) = (config_stamp(&config_a), config_stamp(&config_b));
    let implicit_refused = |label: &str| {
        let implicit = fixture.out(&nested, "config set workflow.base_branch implicit");
        assert!(
            !implicit.status.success(),
            "{label}: implicit set must be refused: {}",
            stderr_of(&implicit)
        );
    };
    implicit_refused("empty nested .orbit");
    assert_config_unchanged(&config_a, &stamp_a, "implicit config set");
    assert_config_unchanged(&config_b, &stamp_b, "implicit config set");
    fixture.set_base_branch(&nested, Some(&id_a), "explicit-a", false);
    contains(
        &read_str(&config_a),
        "explicit-a",
        "explicit selector must update workspace A",
    );
    assert_config_unchanged(&config_b, &stamp_b, "explicit A config set");
    write(
        &nested.join(".orbit/config.toml"),
        "[workflow\nbase_branch = [",
    );
    let stamp_a = config_stamp(&config_a);
    fixture.set_base_branch(&nested, Some(&id_b), "explicit-b", false);
    contains(
        &read_str(&config_b),
        "explicit-b",
        "explicit selector must update workspace B",
    );
    assert_config_unchanged(&config_a, &stamp_a, "explicit B config set");
    implicit_refused("after explicit writes");
    assert!(
        !read_str(&config_b).contains("implicit"),
        "refused implicit write must not change workspace B"
    );
}

#[test]
fn checkout_routing_contracts_0() {
    contract_rows! {
        tool_run_explicit_workspace_resolves_from_home_and_temp_directory,
        submodule_bootstrap_and_runtime_keep_the_submodule_workspace,
        #[cfg(unix)]
        submodule_roots_remain_independent_when_git_is_unavailable,
    }
}

#[test]
fn checkout_routing_contracts_1() {
    contract_rows! {
        submodule_runtime_respects_its_registered_data_directory,
        #[cfg(unix)]
        linked_worktree_gitfile_fallback_checks_the_common_directory,
        #[cfg(unix)]
        workspace_list_reads_without_the_registry_lock_or_persisting_validation,
        auto_task_show_keeps_alternate_extension_candidates_local,
        auto_task_show_reports_and_honors_the_selected_definition_source,
    }
}

#[test]
fn checkout_routing_contracts_2() {
    contract_rows! {
        auto_task_crud_from_linked_worktree_writes_definition_yaml_to_local_root,
        detached_worker_bootstraps_and_claims_while_registry_writer_is_held,
        doctor_graph_cleanup_uses_split_roots_and_keeps_json_stdout_clean,
        #[cfg(unix)]
        doctor_stale_lock_repair_keeps_locks_a_live_process_holds,
    }
}

#[test]
fn checkout_routing_contracts_3() {
    contract_rows! {
        #[cfg(unix)]
        doctor_graph_cleanup_never_deletes_through_symlinks,
        root_resolution_precedence,
        doctor_providers_with_explicit_root_does_not_bind_parent_of_data_dir,
        clean_root_workspace_init_then_auto_task_list_succeeds,
    }
}

#[test]
fn checkout_routing_contracts_4() {
    contract_rows! {
        workspace_init_force_rebinds_synthetic_data_dir_checkout,
    }
}
