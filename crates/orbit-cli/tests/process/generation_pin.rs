//! Each command takes the generation access it needs. Under a live generation
//! this binary may not write, a command that only reports joins read-only and
//! records no image digest, and a command that stores state is refused at
//! admission rather than part-way through its writes.

// Integration fixtures use expect/unwrap for concise failure diagnostics.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use orbit_common::fs::generation::GenerationGuard;
use orbit_common::test_env;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;
use tempfile::TempDir;

const REFUSAL: &str = "another executable generation is still running";

const IMAGE_DIGEST_CACHE: &str = ".generation-image-digest.json";

struct Workspace {
    temp: TempDir,
    home: PathBuf,
    repo: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let temp = tempfile::tempdir_in(test_env::unenclosed_temp_dir()).expect("tempdir");
        let home = temp.path().join("home");
        let repo = temp.path().join("repo");
        fs::create_dir_all(&home).expect("create home");
        crate::git_repo::init(&repo);
        let workspace = Self { temp, home, repo };
        workspace.ok(&[
            "init",
            "--non-interactive",
            "--machine-name",
            "access-host",
            "--task-prefix",
            "GA",
        ]);
        workspace.ok(&["workspace", "init", "--name", "access"]);
        workspace
    }

    fn command(&self, cwd: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_orbit"));
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("NO_COLOR", "1");
        command
    }

    fn output(&self, cwd: &Path, args: &[&str]) -> Output {
        self.command(cwd).args(args).output().expect("run orbit")
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.output(&self.repo, args);
        assert!(
            output.status.success(),
            "orbit {args:?} failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("utf-8 stdout")
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).expect("JSON stdout")
    }

    /// A task with one stored artifact, `note.md`.
    fn task_with_artifact(&self) -> String {
        let input = json!({
            "title": "Generation access fixture",
            "description": "Disposable task with one artifact",
            "complexity": "low",
            "model": "codex",
        });
        let task = self.json(&[
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            &input.to_string(),
        ]);
        let id = task["id"].as_str().expect("task id").to_string();
        fs::write(self.repo.join("note.md"), "artifact body\n").expect("artifact source");
        self.ok(&["task", "artifact", "put", &id, "note.md"]);
        id
    }

    fn global_root(&self) -> PathBuf {
        self.home.join(".orbit")
    }

    /// The first job the fixture workspace registered.
    fn first_job_id(&self) -> String {
        let jobs = self.json(&["job", "list", "--json"]);
        jobs.pointer("/0/job_id")
            .or_else(|| jobs.pointer("/jobs/0/job_id"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("no job in {jobs}"))
            .to_string()
    }

    /// Insert a still-running run row for `run logs --follow --no-reconcile`.
    fn insert_running_run(&self) -> String {
        let job_id = self.first_job_id();
        let config = fs::read_to_string(self.repo.join(".orbit/config.yaml"))
            .expect("read workspace config");
        let workspace_id = config
            .lines()
            .find_map(|line| line.trim().strip_prefix("workspace_id:"))
            .expect("workspace id in config")
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_string();
        let run_id = "jrun-20260101-0000-rf";
        let at = "2026-01-01T00:00:00+00:00";
        rusqlite::Connection::open(self.global_root().join("orbit.db"))
            .expect("open fixture store")
            .execute(
                "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, \
                 input_json, scheduled_at, started_at, finished_at, created_at, pid) \
                 VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?6, ?9)",
                rusqlite::params![
                    run_id,
                    workspace_id,
                    job_id,
                    "running",
                    "{}",
                    at,
                    at,
                    None::<&str>,
                    i32::try_from(std::process::id()).expect("pid fits i32"),
                ],
            )
            .expect("insert running run");
        run_id.to_string()
    }

    /// Hold a generation recorded by another executable, which admits this
    /// binary's readers and refuses its writers.
    fn foreign_generation(&self) -> GenerationGuard {
        GenerationGuard::acquire(
            &orbit_common::Env::capture(),
            &self.global_root(),
            &"a".repeat(64),
        )
        .expect("hold foreign generation")
    }
}

/// Add or drop owner write permission on every entry under `path`.
#[cfg(unix)]
fn set_writable(path: &Path, writable: bool) {
    use std::os::unix::fs::PermissionsExt;

    let metadata = fs::symlink_metadata(path).expect("metadata");
    if metadata.is_symlink() {
        return;
    }
    let mode = metadata.permissions().mode();
    let mode = if writable {
        mode | 0o200
    } else {
        mode & !0o222
    };
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set permissions");
    if metadata.is_dir() {
        for entry in fs::read_dir(path).expect("read directory") {
            set_writable(&entry.expect("directory entry").path(), writable);
        }
    }
}

#[test]
fn reporting_commands_join_a_foreign_generation_without_recording_an_image_digest() {
    let workspace = Workspace::new();
    let task_id = workspace.task_with_artifact();
    let jobs = workspace.json(&["job", "list", "--json"]);
    let job_id = jobs
        .pointer("/0/job_id")
        .or_else(|| jobs.pointer("/jobs/0/job_id"))
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no job in {jobs}"))
        .to_string();
    let export = workspace.temp.path().join("tasks.tar.zst");
    let audit_export = workspace.temp.path().join("audit.json");
    let outside = workspace.temp.path().join("outside");
    crate::git_repo::init(&outside);

    let logs = workspace.global_root().join("state/logs");
    fs::create_dir_all(&logs).expect("log directory");
    fs::write(logs.join("orbit.jsonl"), "").expect("empty log feed");

    let _generation = workspace.foreign_generation();
    let cache = workspace.global_root().join(IMAGE_DIGEST_CACHE);
    let _ = fs::remove_file(&cache);

    for args in [
        &["config", "show"][..],
        &["config", "get", "workflow.base_branch"],
        &["config", "keys"],
        &["config", "path"],
        &["job", "list"],
        &["job", "show", &job_id],
        &["tool", "show", "orbit.task.show"],
        &["tool", "doctor"],
        &["audit", "list"],
        &["audit", "stats"],
        &[
            "audit",
            "export",
            "--output",
            audit_export.to_str().unwrap(),
        ],
        &["workspace", "source-remote", "show"],
        &["workspace", "publication", "show"],
        &["task", "export", "--output", export.to_str().unwrap()],
        &["task", "locks", "contention"],
        &["log"],
        &["task", "artifact", "get", &task_id, "note.md"],
    ] {
        workspace.ok(args);
        assert!(!cache.exists(), "orbit {args:?} recorded an image digest");
    }
    // The task id alone names the owning workspace, as it does for `task show`.
    let read = workspace.output(&outside, &["task", "artifact", "get", &task_id, "note.md"]);
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&read.stdout), "artifact body\n");

    #[cfg(unix)]
    {
        set_writable(&workspace.global_root(), false);
        let read = workspace
            .command(&outside)
            .env("ORBIT_ROOT", workspace.global_root())
            .args(["task", "artifact", "get", &task_id, "note.md"])
            .output()
            .expect("run orbit");
        set_writable(&workspace.global_root(), true);
        assert!(
            read.status.success(),
            "read-only data directory: {}",
            String::from_utf8_lossy(&read.stderr)
        );
        assert!(!cache.exists(), "a read-only root recorded an image digest");
    }

    // These have nothing to report in this fixture; they still pass admission.
    for args in [
        &["audit", "show", "missing-event"][..],
        &["run", "trace", "jrun-20260101-0000-aa"],
        &["task", "publication", "status"],
        &[
            "task",
            "publication",
            "inspect",
            "--workspace-id",
            "ws_missing",
            "--source-remote",
            "missing-source",
            "--publication-id",
            "missing",
            "--authority-machine-id",
            "missing",
            "--remote",
            "missing-remote",
        ],
    ] {
        let output = workspace.output(&workspace.repo, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains(REFUSAL), "orbit {args:?}: {stderr}");
        assert!(!cache.exists(), "orbit {args:?} recorded an image digest");
    }
}

#[test]
fn reports_under_their_own_generation_leave_pending_migrations_in_place() {
    let workspace = Workspace::new();
    workspace.task_with_artifact();
    let export = workspace.temp.path().join("tasks.tar.zst");

    let marker = workspace.repo.join(".orbit/state/layout.version");
    fs::write(&marker, "0\n").expect("make the layout upgrade pending");
    for args in [
        &["config", "show"][..],
        &["config", "get", "workflow.base_branch"],
        &["config", "keys"],
        &["config", "path"],
        &["--workspace", "access", "config", "show"],
        &["job", "list"],
        &["tool", "list"],
        &["audit", "list"],
        &["workspace", "source-remote", "show"],
        &["workspace", "publication", "show"],
        &["task", "export", "--output", export.to_str().unwrap()],
        &["task", "locks", "contention"],
    ] {
        let output = workspace.output(&workspace.repo, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "orbit {args:?}: {stderr}");
        assert!(
            stderr.contains("orbit migrate --confirm"),
            "orbit {args:?}: {stderr}"
        );
        let after = fs::read_to_string(&marker).expect("layout marker");
        assert_eq!(after.trim(), "0", "orbit {args:?} upgraded the layout");
    }
    workspace.ok(&["migrate", "--confirm"]);

    let registry = rusqlite::Connection::open(workspace.global_root().join("tasks/index.sqlite"))
        .expect("open task registry");
    let ledger = || -> i64 {
        registry
            .query_row(
                "SELECT count(*) FROM schema_meta WHERE key LIKE 'migration.%'",
                [],
                |row| row.get(0),
            )
            .expect("registry ledger")
    };
    registry
        .execute(
            "DELETE FROM schema_meta WHERE key = (SELECT max(key) FROM schema_meta \
             WHERE key LIKE 'migration.%')",
            [],
        )
        .expect("make a registry migration pending");
    let pending = ledger();
    let output = workspace.output(&workspace.repo, &["config", "show"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("task registry migration is pending")
            && stderr.contains("orbit migrate --confirm"),
        "{stderr}"
    );
    assert_eq!(ledger(), pending, "the report migrated the registry");
}

#[test]
fn run_reads_with_no_reconcile_leave_pending_migrations_in_place() {
    let workspace = Workspace::new();
    workspace.task_with_artifact();
    let run_id = workspace.insert_running_run();
    let run_id = run_id.as_str();
    let reads: [&[&str]; 6] = [
        &["run", "history", "--no-reconcile"],
        &["--workspace", "access", "run", "history", "--no-reconcile"],
        &["run", "show", run_id, "--no-reconcile"],
        &["run", "logs", run_id, "--no-reconcile"],
        &["run", "events", run_id, "--no-reconcile"],
        &["run", "settlements", "--no-reconcile"],
    ];
    // Every read succeeds; `pending` names the migration it must warn about
    // and leave in `ledger`.
    let check = |pending: Option<&str>, ledger: &dyn Fn() -> String| {
        let before = ledger();
        for args in reads {
            let output = workspace.output(&workspace.repo, args);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "orbit {args:?}: {stderr}");
            match pending {
                Some(subject) => assert!(
                    stderr.contains(&format!("{subject} migration is pending"))
                        && stderr.contains("orbit migrate --confirm"),
                    "orbit {args:?}: {stderr}"
                ),
                None => assert!(
                    !stderr.contains("migration is pending"),
                    "orbit {args:?}: {stderr}"
                ),
            }
            assert_eq!(ledger(), before, "orbit {args:?} applied a migration");
        }
    };

    let marker = workspace.repo.join(".orbit/state/layout.version");
    let layout = || fs::read_to_string(&marker).expect("layout marker");
    check(None, &layout);
    let current = layout();
    fs::write(&marker, "0\n").expect("make the layout upgrade pending");
    check(Some("workspace layout"), &layout);
    fs::write(&marker, current).expect("restore the layout marker");

    for (subject, path) in [
        ("task registry", "tasks/index.sqlite"),
        ("host store", "orbit.db"),
    ] {
        let database = rusqlite::Connection::open(workspace.global_root().join(path))
            .expect("open the ledger database");
        let newest: (String, String, String) = database
            .query_row(
                "SELECT key, value, updated_at FROM schema_meta \
                 WHERE key LIKE 'migration.v%' ORDER BY key DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("newest ledger row");
        database
            .execute("DELETE FROM schema_meta WHERE key = ?1", [&newest.0])
            .expect("make a migration pending");
        check(Some(subject), &|| {
            database
                .query_row(
                    "SELECT group_concat(key) FROM schema_meta WHERE key LIKE 'migration.v%'",
                    [],
                    |row| row.get(0),
                )
                .expect("migration ledger")
        });
        // Put the row back so the next ledger is the only one pending.
        database
            .execute(
                "INSERT INTO schema_meta(key, value, updated_at) VALUES (?1, ?2, ?3)",
                [&newest.0, &newest.1, &newest.2],
            )
            .expect("restore the ledger row");
    }

    // A much older host store lacks tables these reads need: each fails, and
    // its one error object names the setup step.
    let database = rusqlite::Connection::open(workspace.global_root().join("orbit.db"))
        .expect("open the host store");
    database
        .execute_batch(
            "DROP TABLE job_run_steps; DROP TABLE task_coordination_rows; \
             DELETE FROM schema_meta WHERE key = (SELECT max(key) FROM schema_meta \
             WHERE key LIKE 'migration.v%');",
        )
        .expect("leave the host store owing tables");
    for args in reads {
        let output = workspace.output(&workspace.repo, &[args, &["--json"]].concat());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "orbit {args:?}: {stderr}");
        let error: Value = serde_json::from_slice(&output.stderr)
            .unwrap_or_else(|failure| panic!("orbit {args:?}: {failure}: {stderr}"));
        assert!(
            error["error"]
                .as_str()
                .is_some_and(|message| message.contains("orbit migrate --confirm")),
            "orbit {args:?}: {stderr}"
        );
    }
}

/// The state an older binary leaves: the authority still records its image, and
/// the task registry stands at the ledger version it shipped. Whichever command
/// comes first after the upgrade works, and the one a report names migrates.
#[test]
fn every_first_command_after_an_upgrade_reads_the_older_task_registry() {
    let workspace = Workspace::new();
    let task_id = workspace.task_with_artifact();
    let registry = rusqlite::Connection::open(workspace.global_root().join("tasks/index.sqlite"))
        .expect("open task registry");
    let ledger = || -> i64 {
        registry
            .query_row(
                "SELECT count(*) FROM schema_meta WHERE key LIKE 'migration.v%'",
                [],
                |row| row.get(0),
            )
            .expect("registry ledger")
    };
    let shipped = ledger();
    registry
        .execute_batch(
            "DROP TABLE audit_steps; DELETE FROM schema_meta WHERE key = 'migration.v0004';",
        )
        .expect("restore the older registry");
    let older = ledger();
    assert_eq!(older, shipped - 1, "a newer step needs its own rewind here");

    let digest = "b".repeat(64);
    let lock = workspace.global_root().join(".generation.lock");
    let compat = workspace.global_root().join(".generation-compat.json");
    let recorded = fs::read_to_string(&lock).expect("generation record");
    let recorded = recorded.trim().trim_start_matches("1:").to_string();
    for path in [&lock, &compat] {
        let record = fs::read_to_string(path).expect("generation state");
        assert!(record.contains(&recorded), "{}: {record}", path.display());
        fs::write(path, record.replace(&recorded, &digest)).expect("record the older image");
    }

    for args in [
        &["task", "list"][..],
        &["task", "show", &task_id],
        &["search", "fixture"],
        &["workspace", "list"],
        &["run", "history"],
        &["friction", "list"],
        &["decision", "list"],
        &["config", "show"],
        &["job", "list"],
        &["doctor"],
    ] {
        let output = workspace.output(&workspace.repo, args);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!text.contains("store error"), "orbit {args:?}: {text}");
        if args != ["doctor"] {
            assert!(output.status.success(), "orbit {args:?}: {text}");
        }
        assert_eq!(ledger(), older, "orbit {args:?} migrated the registry");
    }

    workspace.ok(&["migrate", "--confirm"]);
    assert_eq!(ledger(), shipped, "the named command left it pending");
}

/// Every file under `dir` with its contents.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).expect("read directory") {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            found.push((path.clone(), fs::read(&path).expect("read file")));
        }
    }
    found.sort();
    found
}

#[test]
fn reports_leave_a_used_workspace_without_a_layout_stamp_unversioned() {
    let workspace = Workspace::new();
    workspace.task_with_artifact();
    let state = workspace.repo.join(".orbit/state");
    let marker = state.join("layout.version");
    for (stage, prepare) in [
        // Only the layout's own records are gone.
        ("stamp removed", (|_: &Path| {}) as fn(&Path)),
        // What a binary from before layout versioning leaves.
        ("run record only", |state| {
            fs::remove_dir_all(state).expect("clear state");
            fs::create_dir_all(state.join("job-runs/jrun-old")).expect("old run");
            fs::write(state.join("job-runs/jrun-old/run.json"), "{}\n").expect("old run");
        }),
        ("task projection only", |state| {
            fs::remove_dir_all(state).expect("clear state");
            let tasks = state.with_file_name("tasks");
            fs::create_dir_all(tasks.join("ORB-1")).expect("old task");
            fs::write(tasks.join("ORB-1/events.jsonl"), "").expect("old task");
        }),
    ] {
        for name in ["layout.version", "layout.compat", "layout.writer"] {
            fs::remove_file(state.join(name)).expect("remove layout record");
        }
        prepare(&state);
        fs::create_dir_all(&state).expect("state directory");
        let before = files(&workspace.repo.join(".orbit"));

        for args in [
            &["config", "show"][..],
            &["job", "list"],
            &["audit", "list"],
        ] {
            let output = workspace.output(&workspace.repo, args);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{stage}: orbit {args:?}: {stderr}");
            assert!(
                stderr.contains("orbit migrate --confirm"),
                "{stage}: orbit {args:?}: {stderr}"
            );
            assert!(
                files(&workspace.repo.join(".orbit")) == before,
                "{stage}: orbit {args:?} changed the workspace"
            );
        }

        workspace.ok(&["migrate", "--confirm"]);
        assert!(marker.is_file(), "{stage}: the named command migrates");
        let output = workspace.output(&workspace.repo, &["config", "show"]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stage}: {stderr}");
        assert!(
            !stderr.contains("migration is pending"),
            "{stage}: {stderr}"
        );
    }
}

#[test]
fn state_in_a_place_older_binaries_used_marks_the_workspace_as_used() {
    let workspace = Workspace::new();
    let orbit_dir = workspace.repo.join(".orbit");
    let marker = orbit_dir.join("state/layout.version");
    // Nothing has opened this workspace yet, so each record is the only state.
    for record in [
        "audit/blobs/ab/abcdef",
        "audit/v2_loop/jrun-old.jsonl",
        "diagnostics/old.json",
        "frictions/F-old.md",
        "graph/main.1.db",
        // Named after branches, so they can look like files setup leaves in
        // other directories.
        "graph/index.sqlite.1.db",
        "graph/tags.yaml",
        "graph/logs",
        "graph/.hidden.1.db",
        "worktrees/logs/README.md",
        "jobs/runs/jrun-old/run.yaml",
        "knowledge/graph/graph_index.sqlite",
        "runs/jrun-old.yaml",
        "scoreboard/pr.json",
        "worktrees/old/README.md",
    ] {
        let path = orbit_dir.join(record);
        fs::create_dir_all(path.parent().unwrap()).expect("old directory");
        fs::write(&path, "old\n").expect("old record");

        let output = workspace.output(&workspace.repo, &["config", "show"]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{record}: {stderr}");
        assert!(
            stderr.contains("orbit migrate --confirm"),
            "{record}: {stderr}"
        );
        assert!(!marker.exists(), "{record}: the report stamped the layout");
        fs::remove_file(&path).expect("remove old record");
    }

    let retained = orbit_dir.join("audit/blobs/ab/abcdef");
    fs::write(&retained, "old\n").expect("old record");
    workspace.ok(&["migrate", "--confirm"]);
    assert!(marker.is_file(), "the named command stamps the layout");
    assert_eq!(fs::read_to_string(&retained).expect("record"), "old\n");
    let output = workspace.output(&workspace.repo, &["config", "show"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("migration is pending"), "{stderr}");
}

#[test]
fn a_report_on_a_root_that_was_never_used_stamps_its_layout_without_a_warning() {
    let workspace = Workspace::new();
    // A clone that holds only committed files, and a data directory of its own
    // whose task registry already exists.
    let cloned = workspace.temp.path().join("configured");
    crate::git_repo::init(&cloned);
    for record in [
        "adrs/accepted/ADR-0001.md",
        "learnings/L-0001/learning.yaml",
    ] {
        let path = cloned.join(".orbit").join(record);
        fs::create_dir_all(path.parent().unwrap()).expect("committed directory");
        fs::write(path, "committed\n").expect("committed record");
    }
    fs::write(cloned.join(".orbit/config.toml"), "[workflow]\n").expect("config");
    let data = workspace.temp.path().join("data");
    let data_arg = data.to_str().expect("UTF-8 path");
    for args in [
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "data-host",
            "--task-prefix",
            "GB",
        ][..],
        &["workspace", "init", "--name", "data"],
    ] {
        workspace.ok(&[&["--root", data_arg], args].concat());
    }
    assert!(data.join("tasks/index.sqlite").is_file());

    for (cwd, orbit_dir, args) in [
        (
            &workspace.repo,
            workspace.repo.join(".orbit"),
            vec!["config", "show"],
        ),
        (&cloned, cloned.join(".orbit"), vec!["config", "show"]),
        (
            &workspace.repo,
            data.clone(),
            vec!["--root", data_arg, "config", "show"],
        ),
    ] {
        let marker = orbit_dir.join("state/layout.version");
        assert!(!marker.exists(), "{} was used", orbit_dir.display());
        let output = workspace.output(cwd, &args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "orbit {args:?}: {stderr}");
        assert!(!stderr.contains("migration is pending"), "{stderr}");
        assert!(marker.is_file(), "{} is not stamped", orbit_dir.display());
    }
}

#[test]
fn reports_leave_a_pre_ledger_task_registry_unadopted_until_a_writable_open() {
    let workspace = Workspace::new();
    let task_id = workspace.task_with_artifact();
    let registry = rusqlite::Connection::open(workspace.global_root().join("tasks/index.sqlite"))
        .expect("open task registry");
    let count = |sql: &str| -> i64 {
        registry
            .query_row(sql, [], |row| row.get(0))
            .expect("read task registry")
    };
    let has_ledger = || {
        count("SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = 'schema_meta'")
            == 1
    };
    let ledger_entries = || count("SELECT count(*) FROM schema_meta WHERE key LIKE 'migration.v%'");
    let shipped = ledger_entries();
    // The v5 shape from before the ledger, action keys included.
    registry
        .execute_batch(
            "DROP TABLE task_decision_request_owners; DROP TABLE task_decision_snapshots;
             DROP TABLE audit_steps; DROP TABLE schema_meta; DROP TABLE task_envelope_stamps;
             DROP INDEX idx_task_bundle_index_workspace_type_created;
             ALTER TABLE task_bundle_index DROP COLUMN task_type;
             PRAGMA user_version = 5;",
        )
        .expect("restore the pre-ledger registry");

    let output = workspace.output(&workspace.repo, &["config", "show"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("task registry migration is pending")
            && stderr.contains("orbit migrate --confirm"),
        "{stderr}"
    );
    assert!(!has_ledger(), "the report migrated the registry");

    let listed = workspace.ok(&["task", "list"]);
    assert!(listed.contains(&task_id), "{listed}");
    assert!(has_ledger(), "task list left the registry unadopted");
    assert_eq!(
        ledger_entries(),
        shipped,
        "task list left a migration pending"
    );

    let output = workspace.output(&workspace.repo, &["config", "show"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("migration is pending"), "{stderr}");
}

#[test]
fn a_failing_machine_report_under_a_pending_migration_writes_one_error_object() {
    let workspace = Workspace::new();
    workspace.task_with_artifact();

    let marker = workspace.repo.join(".orbit/state/layout.version");
    fs::write(&marker, "0\n").expect("make the layout upgrade pending");
    let output = workspace.output(&workspace.repo, &["audit", "list", "--json"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    serde_json::from_slice::<Value>(&output.stdout).expect("stdout is only the report");
    assert!(
        stderr.starts_with("warning: ") && stderr.contains("orbit migrate --confirm"),
        "{stderr}"
    );
    workspace.ok(&["migrate", "--confirm"]);

    // A pre-ledger registry without action keys cannot be read as it stands.
    rusqlite::Connection::open(workspace.global_root().join("tasks/index.sqlite"))
        .expect("open task registry")
        .execute_batch(
            "DROP TABLE schema_meta; DROP TABLE task_action_keys; PRAGMA user_version = 5;",
        )
        .expect("leave the registry owing a writable migration");
    // `config show` also records an audit row, which the registry refuses too.
    for (args, audited) in [
        (&["audit", "list", "--json"][..], false),
        (&["audit", "list", "--format", "ndjson"], false),
        (&["config", "show", "--json"], true),
    ] {
        let output = workspace.output(&workspace.repo, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "orbit {args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "orbit {args:?} wrote stdout");
        let error: Value = serde_json::from_slice(&output.stderr)
            .unwrap_or_else(|failure| panic!("orbit {args:?}: {failure}: {stderr}"));
        assert_eq!(error["code"], "store_error", "orbit {args:?}: {stderr}");
        assert!(
            error["error"]
                .as_str()
                .is_some_and(|message| message.contains("orbit migrate --confirm")),
            "orbit {args:?}: {stderr}"
        );
        assert_eq!(
            error.get("audit_warning").is_some(),
            audited,
            "orbit {args:?}: {stderr}"
        );
    }
}

#[test]
fn a_log_tail_that_cannot_start_under_a_pending_migration_writes_one_error_object() {
    let workspace = Workspace::new();
    let marker = workspace.repo.join(".orbit/state/layout.version");
    fs::write(&marker, "0\n").expect("make the layout upgrade pending");

    let missing = workspace.temp.path().join("missing.jsonl");
    // The name of the host log, which is read together with its agent feed.
    let missing_split = workspace.temp.path().join("absent/orbit.jsonl");
    // Opens, then fails on the first read.
    let directory = workspace.temp.path().join("directory.jsonl");
    fs::create_dir(&directory).expect("directory in place of a log");
    let [missing, missing_split, directory] =
        [&missing, &missing_split, &directory].map(|path| path.to_str().expect("UTF-8 path"));
    for args in [
        &["--path", missing, "--json"][..],
        &["--path", missing, "--format", "json"],
        &["--path", missing, "--format", "ndjson"],
        &["--path", missing, "--follow", "--json"],
        &["--path", missing_split, "--json"],
        &["--path", directory, "--json"],
    ] {
        let args = [&["log"], args].concat();
        let output = workspace.output(&workspace.repo, &args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "orbit {args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "orbit {args:?} wrote stdout");
        let error: Value = serde_json::from_slice(&output.stderr)
            .unwrap_or_else(|failure| panic!("orbit {args:?}: {failure}: {stderr}"));
        assert_eq!(error["code"], "invalid_input", "orbit {args:?}: {stderr}");
    }
    assert_eq!(fs::read_to_string(&marker).expect("marker"), "0\n");
}

#[test]
fn a_log_tail_that_starts_under_a_pending_migration_warns_on_stderr() {
    let workspace = Workspace::new();
    fs::write(workspace.repo.join(".orbit/state/layout.version"), "0\n")
        .expect("make the layout upgrade pending");
    let log = workspace.temp.path().join("feed.jsonl");
    let record = "{\"message\":\"kept\"}\n";
    fs::write(&log, record).expect("log feed");
    let args = ["log", "--path", log.to_str().expect("UTF-8 path"), "--json"];

    let output = workspace.output(&workspace.repo, &args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), record);
    assert!(
        stderr.starts_with("warning: ") && stderr.contains("orbit migrate --confirm"),
        "{stderr}"
    );

    // A followed tail never ends by itself: the warning has to precede that.
    let mut child = workspace
        .command(&workspace.repo)
        .args(args)
        .arg("--follow")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("follow the log");
    let stdout = first_line(child.stdout.take().expect("piped stdout"));
    let stderr = first_line(child.stderr.take().expect("piped stderr"));
    let stdout = stdout.recv_timeout(Duration::from_secs(60));
    let stderr = stderr.recv_timeout(Duration::from_secs(60));
    child.kill().expect("stop the followed tail");
    child.wait().expect("reap the followed tail");
    assert_eq!(stdout.expect("followed record"), record);
    let stderr = stderr.expect("warning while following");
    assert!(
        stderr.starts_with("warning: ") && stderr.contains("orbit migrate --confirm"),
        "{stderr}"
    );
}

#[test]
fn a_followed_run_log_warns_about_a_pending_migration_while_the_run_is_active() {
    let workspace = Workspace::new();
    let run_id = workspace.insert_running_run();
    let marker = workspace.repo.join(".orbit/state/layout.version");
    fs::write(&marker, "0\n").expect("make the layout upgrade pending");
    let logs = workspace.global_root().join("state/logs");
    fs::create_dir_all(&logs).expect("log directory");
    fs::write(logs.join("orbit.jsonl"), "").expect("empty log feed");

    // A followed run log never ends by itself while the run is active: the
    // warning has to precede that, once the initial read succeeds.
    let mut child = workspace
        .command(&workspace.repo)
        .args(["run", "logs", &run_id, "--follow", "--no-reconcile"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("follow the run log");
    let stderr = first_line(child.stderr.take().expect("piped stderr"));
    let received = stderr.recv_timeout(Duration::from_secs(60));
    let still_running = child
        .try_wait()
        .expect("check the followed run log")
        .is_none();
    child.kill().expect("stop the followed run log");
    child.wait().expect("reap the followed run log");
    let stderr = received.expect("warning while following");
    assert!(
        still_running,
        "warning arrived only after following ended: {stderr}"
    );
    assert!(
        stderr.starts_with("warning: ")
            && stderr.contains("migration is pending")
            && stderr.contains("orbit migrate --confirm"),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(&marker).expect("marker"), "0\n");
}

#[test]
fn a_followed_run_log_that_cannot_start_under_a_pending_migration_writes_one_error_object() {
    let workspace = Workspace::new();
    let run_id = workspace.insert_running_run();
    let marker = workspace.repo.join(".orbit/state/layout.version");
    fs::write(&marker, "0\n").expect("make the layout upgrade pending");
    let logs = workspace.global_root().join("state/logs");
    fs::create_dir_all(&logs).expect("log directory");
    let feed = logs.join("orbit.jsonl");
    let _ = fs::remove_file(&feed);
    // Opens, then fails on the first read.
    fs::create_dir(&feed).expect("directory in place of a log");

    let output = workspace.output(
        &workspace.repo,
        &[
            "run",
            "logs",
            &run_id,
            "--follow",
            "--no-reconcile",
            "--json",
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "orbit run logs: {stderr}");
    assert!(output.stdout.is_empty(), "orbit run logs wrote stdout");
    let error: Value = serde_json::from_slice(stderr.trim().as_bytes())
        .unwrap_or_else(|failure| panic!("orbit run logs: {failure}: {stderr}"));
    assert!(
        error["code"].is_string(),
        "orbit run logs: stderr is not one error object: {stderr}"
    );
    assert!(
        !stderr.contains("warning:") && !stderr.contains("orbit migrate --confirm"),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(&marker).expect("marker"), "0\n");
}

/// The first line a child writes to `pipe`, read aside so a silent child
/// cannot hang the test.
fn first_line(pipe: impl Read + Send + 'static) -> Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        if BufReader::new(pipe).read_line(&mut line).is_ok() {
            let _ = sender.send(line);
        }
    });
    receiver
}

#[test]
fn a_command_that_stores_evidence_is_refused_at_admission_under_a_foreign_generation() {
    let workspace = Workspace::new();
    let _generation = workspace.foreign_generation();

    for args in [
        &[
            "run",
            "settlements-hydrate",
            "--follower-workspace",
            "access",
        ][..],
        &[
            "audit",
            "resolve",
            "missing-call",
            "--finding",
            "made",
            "--note",
            "checked",
        ],
    ] {
        let output = workspace.output(&workspace.repo, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "orbit {args:?} stores evidence");
        assert!(stderr.contains(REFUSAL), "orbit {args:?}: {stderr}");
    }
}

#[test]
fn pin_generation_failure_emits_compact_json_error_for_tool_run_and_plugin_groups() {
    let workspace = Workspace::new();

    // Invalid explicit --root hits validate_explicit_root inside pin_generation.
    let bad_root = workspace.temp.path().join("not-a-dir");
    fs::write(&bad_root, "file").expect("create regular file");
    let bad_root_arg = bad_root.to_str().expect("utf-8 path");
    let invalid = workspace.output(
        &workspace.repo,
        &[
            "tool",
            "run",
            "orbit.task.list",
            "--input",
            "{}",
            "--root",
            bad_root_arg,
        ],
    );
    assert_eq!(invalid.status.code(), Some(1), "{invalid:?}");
    assert!(invalid.stdout.is_empty(), "{invalid:?}");
    let stderr = String::from_utf8_lossy(&invalid.stderr);
    let trimmed = stderr.trim();
    assert!(
        !trimmed.contains('\n'),
        "tool run pin error must be compact single-line JSON: {stderr}"
    );
    let error: Value = serde_json::from_str(trimmed)
        .unwrap_or_else(|failure| panic!("expected JSON error on stderr ({failure}): {stderr}"));
    assert!(error["code"].is_string(), "{error}");
    assert!(error["error"].is_string(), "{error}");

    // Install a minimal plugin with a mutating verb so a foreign generation
    // refuses both `orbit tool run` and `orbit <ns> <verb>` inside pin_generation.
    let plugin_src = workspace.temp.path().join("pingen-plugin");
    let plugin_dir = plugin_src.join(".orbit-plugin");
    let bin_dir = plugin_dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("create plugin bin dir");
    let backend = bin_dir.join("backend.sh");
    fs::write(
        &backend,
        "#!/bin/sh\nprintf '{\"ok\":true,\"output\":{}}\n'\n",
    )
    .expect("write backend");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&backend, fs::Permissions::from_mode(0o755)).expect("chmod backend");
    }
    fs::write(
        plugin_dir.join("plugin.yaml"),
        "schemaVersion: 2\n\
         kind: Plugin\n\
         metadata:\n\
         \x20 name: pingen\n\
         \x20 version: 0.1.0\n\
         \x20 description: Pin generation JSON error fixture.\n\
         spec:\n\
         \x20 backend:\n\
         \x20   type: exec\n\
         \x20   command: bin/backend.sh\n\
         \x20 tools:\n\
         \x20   - name: touch\n\
         \x20     description: Mutating fixture verb.\n\
         \x20     execution_kind: mutating\n\
         \x20     mcp_scope: workspace\n",
    )
    .expect("write plugin manifest");
    workspace.ok(&[
        "plugin",
        "add",
        plugin_src.to_str().expect("utf-8 plugin src"),
        "--enable",
    ]);

    let _generation = workspace.foreign_generation();

    for args in [
        &[
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            r#"{"title":"refused"}"#,
        ][..],
        &["pingen", "touch"][..],
    ] {
        let output = workspace.output(&workspace.repo, args);
        assert_eq!(
            output.status.code(),
            Some(1),
            "orbit {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty(), "orbit {args:?} wrote stdout");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let trimmed = stderr.trim();
        assert!(
            !trimmed.contains('\n'),
            "orbit {args:?} stderr must be compact single-line JSON: {stderr}"
        );
        let error: Value = serde_json::from_str(trimmed).unwrap_or_else(|failure| {
            panic!("orbit {args:?}: expected JSON error on stderr ({failure}): {stderr}")
        });
        assert!(error["code"].is_string(), "orbit {args:?}: {error}");
        assert!(
            error["error"]
                .as_str()
                .is_some_and(|message| message.contains(REFUSAL)),
            "orbit {args:?}: {error}"
        );
    }
}
