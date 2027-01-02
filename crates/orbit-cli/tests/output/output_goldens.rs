#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! Golden-file regression coverage for the plain and `json` forms of the
//! list commands, per `docs/design/terminal-interface/specs/output-modes.md`
//! and `docs/design/terminal-interface/specs/table-rendering.md` (ORB-10571),
//! plus the layer provenance `config show --json` reports.
//!
//! The CLI "table" form (a real terminal, pinned width, truncation) cannot be
//! produced from this harness: `assert_cmd` captures stdout through a pipe,
//! so `std::io::stdout().is_terminal()` is always `false` inside the child
//! process, and both `crate::output::common::table::sink_width` and comfy-table's own
//! `should_style` gate on that same check.
//!
//! ## Regenerating goldens
//!
//! `ORBIT_UPDATE_OUTPUT_GOLDENS=1 cargo test -p orbit-cli --test output output_goldens::`
//!
//! Regenerating is a deliberate act, not a fix for a failing test: it
//! overwrites the checked-in fixture with whatever the binary currently
//! produces. Review the diff before committing — a golden that changed
//! without an intentional rendering change is the regression this suite
//! exists to catch.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::governance::authorization::{
    CallerCapabilities, CallerEnvelope, GOVERNED_OPERATIONS, OperationSurface,
    PLUGIN_TOOL_AGENT_CALLABLE, PLUGIN_TOOL_MUTATING, PLUGIN_TOOL_READ_ONLY, authorize,
    governed_tool,
};
use orbit_common::test_env;
use orbit_tools::ToolRegistry;
use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tempfile::{TempDir, tempdir_in};

const UPDATE_ENV: &str = "ORBIT_UPDATE_OUTPUT_GOLDENS";

/// List commands covered across plain and json. Each renders through
/// `output::common::table::Table` for its non-`--json` form.
const COMMANDS: &[Command] = &[
    Command {
        name: "tool_list",
        args: &["tool", "list"],
    },
    Command {
        name: "task_list",
        args: &["task", "list"],
    },
    Command {
        name: "task_list_scheduled",
        args: &["task", "list", "--scheduled"],
    },
];

/// Deterministic seed data for `task list`. Priorities and types are chosen
/// to differ across rows so the TYPE/PRIORITY columns are not suppressed by
/// table-rendering.md §5's uniform-value rule, while status is left at its
/// default (`proposed`) for every row so STATUS *is* suppressed — the same
/// mixed suppression a real result set produces.
const SEED_TASKS: &[(&str, &str, &str, &str)] = &[
    (
        "Fix the flaky retry loop in the sync worker",
        "The worker drops events under backpressure instead of retrying them.",
        "high",
        "bug",
    ),
    (
        "Document the new sink resolution precedence",
        "Explain --format, ORBIT_FORMAT, and the per-command --json alias in one place.",
        "medium",
        "chore",
    ),
    (
        "Add pagination to the audit export command",
        "orbit audit export currently loads the entire event log into memory.",
        "low",
        "feature",
    ),
];

/// Every governed tool operation paired with its expected MCP advertisement placement.
const GOVERNED_TOOL_PLACEMENT: &[(&str, Placement)] = &[
    ("orbit.attention", Placement::Advertised),
    ("orbit.auto_task.delete", Placement::Unadvertised),
    ("orbit.auto_task.reset", Placement::Unadvertised),
    // Checked by the handler: `orbit.auto_task` switching off a shipped review
    // or waiving a batch.
    ("orbit.auto_task.stop_review", Placement::Unadvertised),
    ("orbit.automation.clear_stall", Placement::Unadvertised),
    ("orbit.command.exec", Placement::Advertised),
    ("orbit.config.set", Placement::Advertised),
    ("orbit.decision.digest", Placement::Advertised),
    ("orbit.decision.submit", Placement::Advertised),
    ("orbit.drain.claim.bind", Placement::Unadvertised),
    ("orbit.drain.claim.effort", Placement::Unadvertised),
    ("orbit.drain.claim.observe", Placement::Unadvertised),
    ("orbit.drain.claim.settle", Placement::Unadvertised),
    ("orbit.drain.claims", Placement::Unadvertised),
    ("orbit.drain.probe", Placement::Unadvertised),
    ("orbit.drain.receipt.lookup", Placement::Unadvertised),
    ("orbit.experiment.abandon", Placement::Advertised),
    ("orbit.experiment.assign", Placement::Advertised),
    ("orbit.experiment.clone", Placement::Advertised),
    ("orbit.experiment.conclude", Placement::Advertised),
    ("orbit.experiment.create", Placement::Advertised),
    ("orbit.experiment.delete", Placement::Unadvertised),
    ("orbit.experiment.pause", Placement::Advertised),
    ("orbit.experiment.resume", Placement::Advertised),
    ("orbit.experiment.reweight", Placement::Advertised),
    ("orbit.experiment.start", Placement::Advertised),
    ("orbit.experiment.update", Placement::Advertised),
    // Listed by a server that enables the opt-in `notice` toolset, and by the
    // operator role's own close grant (`McpRole::tools`).
    ("orbit.notice.close", Placement::Advertised),
    ("orbit.notice.post", Placement::Advertised),
    ("orbit.pipeline.cancel", Placement::Advertised),
    ("orbit.pipeline.invoke", Placement::Advertised),
    // Listed only by a server that enables the opt-in `resident` toolset.
    ("orbit.resident.checkpoint", Placement::Advertised),
    ("orbit.resident.control", Placement::Advertised),
    ("orbit.resident.grant", Placement::Advertised),
    ("orbit.resident.relay", Placement::Advertised),
    ("orbit.routine.control", Placement::Advertised),
    // Script grants are reached via `orbit script grant|revoke`; phase 1
    // registers no MCP tool for them, so the governed rows exist to make
    // the names operator-only before any tool can be called.
    ("orbit.script.grant", Placement::Unadvertised),
    ("orbit.script.revoke", Placement::Unadvertised),
    ("orbit.task.delete", Placement::Unadvertised),
    // Field-level: `orbit.task.add`/`update` with `granted_tools` check it.
    ("orbit.task.grant_tools", Placement::Unadvertised),
    // Field-level: `orbit.task.update` with `delivery_pr` or `delivery_head`
    // checks it.
    ("orbit.task.link_delivery", Placement::Unadvertised),
    ("orbit.task.locks.release", Placement::Unadvertised),
    ("orbit.task.locks.reserve", Placement::Unadvertised),
    ("orbit.task.pull", Placement::Unadvertised),
    ("orbit.task.reconcile_review", Placement::Advertised),
    ("orbit.task.reject", Placement::Unadvertised),
    ("orbit.task.repilot", Placement::Advertised),
    ("orbit.task.requeue", Placement::Advertised),
    ("orbit.task.resume_delivery", Placement::Advertised),
    ("orbit.task.recover_claim", Placement::Advertised),
    ("orbit.task.retry_handoff", Placement::Advertised),
    ("orbit.task.revoke_handoff", Placement::Advertised),
    ("orbit.task.review_reset", Placement::Advertised),
    ("orbit.workflow.auto", Placement::Advertised),
    ("orbit.workflow.land", Placement::Advertised),
    ("orbit.workflow.refresh", Placement::Advertised),
    ("orbit.workflow.run.list", Placement::Advertised),
    ("orbit.workflow.run.observe", Placement::Advertised),
    ("orbit.workflow.run.resume", Placement::Advertised),
    ("orbit.workflow.run.show", Placement::Advertised),
    ("orbit.workflow.ship", Placement::Advertised),
    ("orbit.workspace.claim.release", Placement::Unadvertised),
];

/// One covered list command: its golden-file stem and the argv prefix
/// (without `--json`) that produces its list.
struct Command {
    name: &'static str,
    args: &'static [&'static str],
}

/// Whether MCP advertises a governed tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Placement {
    /// Listed by `tools/list`.
    Advertised,
    /// Kept off MCP listing; reached via CLI or dashboard.
    Unadvertised,
}

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    work: PathBuf,
}

impl Fixture {
    /// A fresh workspace with the deterministic task seed applied. Skills
    /// need no seeding: `orbit workspace init` seeds the default skill
    /// catalog on every fresh workspace.
    ///
    /// Init runs with an empty `PATH`: crew seeding probes which agent CLIs
    /// the host has installed, so a developer box with `claude` on `PATH`
    /// would render a default crew that a CI runner never sees.
    fn new() -> Self {
        Self::new_in(test_env::canonical_temp_dir())
    }

    fn new_in(parent: impl AsRef<Path>) -> Self {
        Self::new_with_tempdir(tempdir_in(parent).expect("tempdir in parent"))
    }

    fn new_with_tempdir(temp: TempDir) -> Self {
        let home = temp.path().join("home");
        let work = home.join("work");
        let empty_path = temp.path().join("empty-path");
        std::fs::create_dir_all(&home).expect("create home");
        std::fs::create_dir_all(&work).expect("create work repo");
        let mut git = std::process::Command::new("git");
        test_env::clear_inherited_authority(|name| {
            git.env_remove(name);
        });
        let git_init = git
            .args(["init", "--quiet"])
            .current_dir(&work)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .output()
            .expect("initialize work repo");
        assert!(
            git_init.status.success(),
            "git init failed in fixture workspace: {}",
            String::from_utf8_lossy(&git_init.stderr)
        );
        std::fs::create_dir_all(&empty_path).expect("create empty PATH");
        let fixture = Self {
            _temp: temp,
            home,
            work,
        };
        let empty_path = empty_path.to_string_lossy().into_owned();
        fixture.run(
            &["workspace", "init", "--name", "output-goldens"],
            &[("PATH", empty_path.as_str())],
        );
        // Append the historical `ORB` machine identity after `workspace init`
        // seeds the empty-PATH config so golden snapshots keep both their
        // crew-unassigned output and their `ORB-0000x` IDs without relaxing
        // the pre-init `task add` guard.
        let global_config = fixture.home.join(".orbit/config.toml");
        let mut config = std::fs::read_to_string(&global_config).unwrap_or_default();
        config.push_str(
            "\n[machine]\nid = \"hm_0000000000000001\"\nname = \"output-goldens-host\"\ntask_prefix = \"ORB\"\n",
        );
        std::fs::write(&global_config, config).expect("append fixture machine identity");
        for (title, description, priority, task_type) in SEED_TASKS {
            fixture.run(
                &[
                    "task",
                    "add",
                    "--title",
                    title,
                    "--description",
                    description,
                    "--priority",
                    priority,
                    "--complexity",
                    "medium",
                    "--type",
                    task_type,
                ],
                &[],
            );
        }
        fixture
    }

    /// Run `orbit` with pinned identity and geometry. `extra_env` layers on
    /// top for the color-configuration sweep.
    fn run(&self, args: &[&str], extra_env: &[(&str, &str)]) -> std::process::Output {
        let output = self.run_output(args, extra_env);
        assert!(
            output.status.success(),
            "`orbit {}` failed\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    /// Run `orbit` without asserting success for public-boundary rejection
    /// cases.
    fn run_output(&self, args: &[&str], extra_env: &[(&str, &str)]) -> std::process::Output {
        let mut command = cargo_bin_cmd!("orbit");
        // ORB-11300: one shared list, so this fixture and its siblings cannot
        // drift apart on which ambient variable still routes a write. The
        // pinned identity below is deliberate and applies after the scrub.
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("COLUMNS", "100")
            .env("ORBIT_AGENT_NAME", "claude")
            .env("ORBIT_AGENT_MODEL", "claude")
            .env_remove("ORBIT_FORMAT")
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR_FORCE")
            .env_remove("TERM");
        for (key, value) in extra_env {
            command.env(key, value);
        }
        command.args(args).output().expect("run orbit")
    }

    fn redact(&self, text: &str) -> String {
        redact(text, &self.home)
    }

    fn enable_dispatch(&self) {
        // Empty-PATH init disables provider crews. Keep the worker from
        // stopping at crew admission so the guard reaches preparation.
        std::fs::write(
            self.work.join(".orbit/config.toml"),
            "[workflow]\ndefault_crew = \"isolation\"\n\n\
             [crews.isolation]\nprovider = \"codex\"\nmodel = \"fixture\"\nenabled = true\n",
        )
        .expect("write fixture dispatch config");
    }

    fn wait_for_runs(&self, expected: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let history = parse_json_stdout(
                &self.run(&["run", "history", "--no-reconcile", "--json"], &[]),
                "fixture run history",
            );
            let runs = history["runs"].as_array().expect("run history rows");
            assert_eq!(runs.len(), expected, "dispatch must persist in its fixture");
            if runs
                .iter()
                .all(|run| !matches!(run["state"].as_str(), Some("pending" | "running")))
            {
                for run in runs {
                    assert_eq!(run["state"], "failed", "zero-limit pilot must stop: {run}");
                    assert_eq!(
                        run["resolved_crew"], "isolation",
                        "worker must resolve the fixture's crew config: {run}"
                    );
                }
                assert!(
                    self.work.join(".git/.orbit-git-fetch.lock").is_file(),
                    "pilot preparation must acquire its Git lock inside the fixture (ORB-13940)"
                );
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "fixture workers did not finish before cleanup: {history}"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

#[test]
fn task_pilot_json_flag_selects_structured_output() {
    let fixture = Fixture::new();
    fixture.enable_dispatch();

    // A zero limit makes the detached pilot worker stop during preparation,
    // before it can fan out to any agent tasks. The CLI still reports the
    // submitted run through the same output path this behavior check covers.
    let plain = fixture.run(&["run", "task-pilot", "--max-tasks", "0"], &[]);
    let plain_text = String::from_utf8_lossy(&plain.stdout);
    assert!(plain_text.contains("Workflow: task-pilot"), "{plain_text}");
    assert!(plain_text.contains("Run ID:"), "{plain_text}");
    assert!(
        serde_json::from_slice::<Value>(&plain.stdout).is_err(),
        "default task-pilot output unexpectedly became JSON: {plain_text}"
    );

    let json = fixture.run(&["run", "task-pilot", "--max-tasks", "0", "--json"], &[]);
    let document = parse_json_stdout(&json, "run task-pilot --json");
    assert_eq!(document["workflow"], "task-pilot");
    assert!(document["run_id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(document["state"].as_str().is_some());
    let json_text = String::from_utf8_lossy(&json.stdout);
    assert!(
        !json_text.contains("Workflow:"),
        "human task-pilot text leaked into --json output: {json_text}"
    );
    fixture.wait_for_runs(2);
}

/// Tasks with different stored crews are piloted by separate runs. When a
/// later submission fails, the runs already submitted are still named on
/// stdout and the error goes to stderr.
#[test]
fn task_pilot_reports_submitted_runs_when_a_later_crew_fails() {
    let fixture = Fixture::new();
    fixture.enable_dispatch();
    let config = fixture.work.join(".orbit/config.toml");
    let mut crews = std::fs::read_to_string(&config).expect("read fixture config");
    crews.push_str("\n[crews.second]\nprovider = \"codex\"\nmodel = \"fixture\"\nenabled = true\n");
    std::fs::write(&config, crews).expect("write fixture config");
    let listed = parse_json_stdout(&fixture.run(&["task", "list", "--json"], &[]), "task list");
    let ids: Vec<String> = listed
        .as_array()
        .expect("task rows")
        .iter()
        .map(|task| task["id"].as_str().expect("task id").to_string())
        .collect();
    let (first, second) = (&ids[0], &ids[1]);
    fixture.run(&["task", "update", second, "--crew", "second"], &[]);
    // The store refuses only the second crew's run.
    rusqlite::Connection::open(fixture.home.join(".orbit/orbit.db"))
        .expect("open fixture store")
        .execute_batch(&format!(
            "CREATE TRIGGER refuse_second_pilot BEFORE INSERT ON job_runs
             WHEN NEW.input_json LIKE '%{second}%'
             BEGIN SELECT RAISE(ABORT, 'fixture refuses this run'); END;"
        ))
        .expect("install fixture trigger");

    let args = ["run", "task-pilot", first, second, "--max-tasks", "2"];
    let plain = fixture.run_output(&args, &[]);
    let text = String::from_utf8_lossy(&plain.stdout);
    let errors = String::from_utf8_lossy(&plain.stderr);
    assert_eq!(plain.status.code(), Some(1), "{plain:?}");
    assert!(text.contains("Run ID: jrun-"), "{plain:?}");
    assert!(!text.contains("fixture refuses this run"), "{plain:?}");
    assert!(
        errors.lines().any(|line| {
            line.starts_with("error: ") && line.contains("fixture refuses this run")
        }),
        "{plain:?}"
    );

    let json = fixture.run_output(&[&args[..], &["--json"]].concat(), &[]);
    assert_eq!(json.status.code(), Some(1), "{json:?}");
    let document = parse_json_stdout(&json, "run task-pilot --json");
    let runs = document["runs"].as_array().expect("submitted runs");
    assert_eq!(runs.len(), 1, "{document}");
    assert!(
        runs[0]["run_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("jrun-")),
        "{document}"
    );
    assert!(document.get("error").is_none(), "{document}");
    let error: Value = serde_json::from_slice(&json.stderr).expect("one JSON error on stderr");
    assert!(
        error["error"]
            .as_str()
            .is_some_and(|error| error.contains("fixture refuses this run")),
        "{error}"
    );
    assert!(
        error["code"].as_str().is_some_and(|code| !code.is_empty()),
        "{error}"
    );
}

/// Replace the two sources of run-to-run non-determinism a fresh workspace
/// still carries once identity and geometry are pinned: wall-clock
/// timestamps (`created_at`/`updated_at`, and the CLI's short UTC forms:
/// `HH:MM`, `MM-DD HH:MM` and `YYYY-MM-DD HH:MM`) and this test's own
/// temp-directory paths (which `skill list --json` echoes back verbatim).
fn redact(text: &str, home: &Path) -> String {
    static RFC3339: OnceLock<Regex> = OnceLock::new();
    static SHORT_UTC: OnceLock<Regex> = OnceLock::new();
    let rfc3339 = RFC3339.get_or_init(|| {
        Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:\d{2})")
            .expect("valid regex")
    });
    let short_utc = SHORT_UTC.get_or_init(|| {
        Regex::new(r"\b(?:\d{4}-)?(?:\d{2}-\d{2} )?\d{2}:\d{2}\b").expect("valid regex")
    });
    let text = rfc3339.replace_all(text, "<TIMESTAMP>");
    let text = short_utc.replace_all(&text, "<TIMESTAMP>");
    text.replace(&home.display().to_string(), "<HOME>")
}

#[test]
fn fixture_ignores_inherited_managed_routing_and_identity() {
    if crate::isolated_test::run_in_child(
        "output_goldens::fixture_ignores_inherited_managed_routing_and_identity",
    ) {
        return;
    }
    let sentinel = Fixture::new();
    let sentinel_registry = sentinel.home.join(".orbit");
    let sentinel_registry = sentinel_registry
        .to_str()
        .expect("sentinel registry path is UTF-8");
    let before = sentinel.run(&["task", "list", "--json"], &[]);
    let runs_before = sentinel.run(&["run", "history", "--no-reconcile", "--json"], &[]);
    let parent_git = sentinel.work.join(".git");
    let parent_git = parent_git.to_str().expect("parent Git path is UTF-8");
    let parent_work = sentinel.work.to_str().expect("parent checkout is UTF-8");

    let _managed_env = test_env::scoped([
        ("GIT_DIR", Some(parent_git)),
        ("GIT_COMMON_DIR", Some(parent_git)),
        ("GIT_WORK_TREE", Some(parent_work)),
        ("ORBIT_ROOT", Some("/sentinel/orbit-root")),
        ("ORBIT_SESSION_ID", Some("sentinel-session")),
        ("ORBIT_TASK_ID", Some("sentinel-task")),
        ("ORBIT_ACTIVE_TASK_ID", Some("sentinel-task")),
        ("ORBIT_RUN_ID", Some("sentinel-run")),
        ("ORBIT_ACTIVITY_ID", Some("sentinel-activity")),
        ("ORBIT_STEP_INDEX", Some("sentinel-step")),
        ("ORBIT_AGENT_NAME", Some("sentinel-agent")),
        ("ORBIT_AGENT_MODEL", Some("sentinel-model")),
        ("ORBIT_OPERATOR", Some("1")),
        ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
        ("ORBIT_TASK_ACTOR_KIND", Some("sentinel-actor")),
        ("ORBIT_REGISTRY_ROOT", Some(sentinel_registry)),
        ("ORBIT_WORKSPACE", Some("output-goldens")),
    ]);

    let fixture = Fixture::new();

    fixture.enable_dispatch();
    fixture.run(&["run", "task-pilot", "--max-tasks", "0", "--json"], &[]);
    fixture.wait_for_runs(1);
    let runs_after = sentinel.run(&["run", "history", "--no-reconcile", "--json"], &[]);
    assert_eq!(
        runs_after.stdout, runs_before.stdout,
        "fixture dispatch must never create runs in the parent store (ORB-13940)"
    );
    assert!(
        !sentinel.work.join(".git/.orbit-git-fetch.lock").exists(),
        "fixture preparation must never acquire the parent checkout's Git lock (ORB-13940)"
    );

    let after = sentinel.run(&["task", "list", "--json"], &[]);
    assert_eq!(
        after.stdout, before.stdout,
        "sentinel workspace was modified"
    );

    let payload: Value =
        serde_json::from_slice(&fixture.run(&["task", "list", "--json"], &[]).stdout)
            .expect("fixture task list JSON");
    let tasks = payload.as_array().cloned().expect("fixture task list");
    assert_eq!(tasks.len(), SEED_TASKS.len());
    assert!(
        tasks
            .iter()
            .all(|task| task["created_by"] == json!("claude")),
        "fixture task creation must retain the pinned display identity: {tasks:?}"
    );
}

fn golden_path(file_name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/output_goldens")
        .join(file_name)
}

/// Compare against (or, with `ORBIT_UPDATE_OUTPUT_GOLDENS=1`, overwrite) the
/// checked-in golden file.
fn assert_golden(file_name: &str, actual: &str) {
    let path = golden_path(file_name);
    if std::env::var(UPDATE_ENV).as_deref() == Ok("1") {
        std::fs::write(&path, actual)
            .unwrap_or_else(|err| panic!("write golden {}: {err}", path.display()));
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!(
            "cannot read {} ({err}); regenerate with `{UPDATE_ENV}=1 cargo test -p orbit-cli --test output output_goldens::`",
            path.display()
        )
    });
    assert_eq!(
        actual,
        expected,
        "{} drifted from its golden. If the new rendering is correct, regenerate with \
         `{UPDATE_ENV}=1 cargo test -p orbit-cli --test output output_goldens::` and review the diff \
         before committing.",
        path.display()
    );
}

/// Source-build provenance reaches the real CLI without running a build.
/// Seed a deterministic, witnessed record in an isolated child so the golden
/// exercises doctor rendering on hosts where a live build cannot run.
#[cfg(unix)]
#[test]
fn plugin_build_doctor_matches_golden() {
    use orbit_types::identity::lower_hex;
    use orbit_types::plugin::{
        PLUGIN_BUILD_CONSENT_FLAG, PLUGIN_BUILD_PROFILE_LINUX, PluginBuildConsent,
        PluginBuildOutputRecord, PluginBuildRecord,
    };
    use sha2::{Digest, Sha256};

    if crate::isolated_test::run_in_child("output_goldens::plugin_build_doctor_matches_golden") {
        return;
    }
    let fixture = Fixture::new();
    let source = fixture._temp.path().join("source/.orbit-plugin");
    let bin = source.join("bin");
    std::fs::create_dir_all(&bin).expect("plugin source");
    let backend = b"#!/bin/sh\n";
    std::fs::write(bin.join("backend"), backend).expect("prebuilt backend");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(bin.join("backend"), std::fs::Permissions::from_mode(0o755))
        .expect("executable backend");
    std::fs::write(
        source.join("plugin.yaml"),
        r#"schemaVersion: 2
kind: Plugin
metadata:
  name: demo
  version: 1.2.3
  description: Built fixture.
spec:
  backend:
    type: exec
    command: bin/backend
  tools:
    - name: hello
      description: Hello.
      execution_kind: read_only
"#,
    )
    .expect("manifest");
    fixture.run(
        &[
            "plugin",
            "add",
            source.to_str().expect("source path"),
            "--enable",
        ],
        &[],
    );
    let outputs = vec![PluginBuildOutputRecord {
        to: "bin/backend".to_string(),
        mode: 0o755,
        sha256: lower_hex(Sha256::digest(backend)),
    }];
    let record = PluginBuildRecord {
        source: format!("git+https://example.test/demo.git#{}", "a".repeat(40)),
        commit: "a".repeat(40),
        fetch: None,
        command: vec!["compiler".to_string(), "--offline".to_string()],
        programs: Vec::new(),
        toolchain_roots: Vec::new(),
        profile: PLUGIN_BUILD_PROFILE_LINUX.to_string(),
        landlock_abi: None,
        artifact_digest: orbit_tools::plugin::plugin_artifact_digest(&outputs),
        outputs,
        consent: PluginBuildConsent {
            at: "2026-10-04T00:00:00Z".to_string(),
            os_user: "operator".to_string(),
            orbit_version: "fixture-version".to_string(),
            flag: PLUGIN_BUILD_CONSENT_FLAG.to_string(),
        },
        log: String::new(),
    };
    let global = fixture.home.join(".orbit");
    let connection = rusqlite::Connection::open(global.join("orbit.db")).expect("fixture store");
    assert_eq!(
        connection
            .execute(
                "UPDATE plugins SET build_json = ?1 WHERE name = 'demo'",
                [serde_json::to_string(&record).expect("record JSON")]
            )
            .expect("seed build"),
        1
    );
    std::fs::write(
        global.join("plugins/.grants/demo.build.json"),
        serde_json::to_vec(&json!({"schema_version": 1, "plugin": "demo", "record": record}))
            .expect("witness JSON"),
    )
    .expect("witness");
    std::fs::set_permissions(
        global.join("plugins/.grants/demo.build.json"),
        std::fs::Permissions::from_mode(0o600),
    )
    .expect("owner-only build witness");
    let plugin = parse_json_stdout(
        &fixture.run(&["plugin", "doctor", "--format", "json"], &[]),
        "plugin doctor",
    );
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    let doctor_output = command
        .current_dir(&fixture.work)
        .env("HOME", &fixture.home)
        .env("USERPROFILE", &fixture.home)
        .args(["doctor", "--format", "json"])
        .output()
        .expect("doctor report");
    // Other readiness checks can fail on a host without provider CLIs;
    // the build section is independently required to report intact provenance.
    let doctor = parse_json_stdout(&doctor_output, "doctor");
    let mut build_row = doctor
        .as_array()
        .expect("doctor rows")
        .iter()
        .find(|row| row["check"] == "plugin-builds")
        .expect("source builds row")
        .clone();
    // Wall-clock measurement is variable; preserve the JSON field contract in the golden.
    assert!(build_row["duration_ms"].is_u64());
    build_row["duration_ms"] = json!(0);
    assert_eq!(
        build_row["status"], "ok",
        "intact provenance is informational"
    );
    let actual =
        serde_json::to_string_pretty(&json!({"plugin_doctor": plugin, "doctor": build_row}))
            .expect("golden JSON")
            + "\n";
    assert_golden("plugin_build_doctor.json", &actual);
}

#[test]
fn authorization_matrix_matches_live_registry() {
    let agent = ToolSessionContext::trusted_local(None, Some("local".into()), None);
    let remote = ToolSessionContext {
        transport: Some(McpTransport::SshMcp),
        caller_machine_id: Some("remote".into()),
        ..agent.clone()
    };
    // Replica placement conveys no authority beyond the follower's agent grant.
    let replica = ToolSessionContext {
        caller_machine_id: Some("replica".into()),
        ..remote.clone()
    };
    let callers = [
        (
            "operator_terminal",
            CallerEnvelope {
                interactive_terminal: true,
                ..CallerEnvelope::default()
            },
        ),
        ("agent_session", CallerEnvelope::mcp_session(&agent)),
        ("remote_agent_session", CallerEnvelope::mcp_session(&remote)),
        ("replica", CallerEnvelope::mcp_session(&replica)),
    ]
    .map(|(name, envelope)| (name, CallerCapabilities::resolve(&envelope)));
    let mut registry = ToolRegistry::new();
    registry.register_builtins();

    let advertised = registry
        .mcp_tool_definitions()
        .expect("the builtin registry composes valid MCP definitions")
        .into_iter()
        .map(|definition| definition.schema.name)
        .collect::<BTreeSet<_>>();
    // A family action's operation is advertised through its family.
    let advertised_operation = |id: &str| {
        advertised.contains(id)
            || orbit_types::tool::tool_family_of_operation(id)
                .is_some_and(|(family, _)| advertised.contains(family.name))
    };

    let mut observed_placement: Vec<(&str, Placement)> = GOVERNED_OPERATIONS
        .iter()
        .filter(|op| {
            op.surface == OperationSurface::Tool
                && op.id != PLUGIN_TOOL_READ_ONLY.id
                && op.id != PLUGIN_TOOL_MUTATING.id
                && op.id != PLUGIN_TOOL_AGENT_CALLABLE.id
        })
        .map(|op| {
            let placement = if advertised_operation(op.id) {
                Placement::Advertised
            } else {
                Placement::Unadvertised
            };
            (op.id, placement)
        })
        .collect();
    observed_placement.sort_unstable();

    let mut declared_placement = GOVERNED_TOOL_PLACEMENT.to_vec();
    declared_placement.sort_unstable();

    assert_eq!(
        observed_placement, declared_placement,
        "the governed tools' MCP placement drifted from what GOVERNED_TOOL_PLACEMENT declares. \
         Advertisement authorizes nothing, so a mismatch is not automatically a bug — \
         but it is a decision, so record it in GOVERNED_TOOL_PLACEMENT and in \
         docs/design/operations-as-data/4_decisions.md rather than letting the two \
         axes diverge unobserved"
    );

    for operation in GOVERNED_OPERATIONS
        .iter()
        .filter(|op| op.surface == OperationSurface::Tool && advertised_operation(op.id))
    {
        if operation.id.starts_with("orbit.notice.")
            || operation.id.starts_with("orbit.resident.")
            || operation.id == "orbit.attention"
        {
            // Interactive agents post their own notices and relay or narrow
            // a resident's authority. That governance is an identity floor,
            // while owner placement, the poster class and the operator-only
            // widening rule core derives constrain their requests. Attention similarly uses
            // Agent/Operator as an identity floor; its bound-session scope and
            // source rights constrain the read.
            let unidentified = CallerCapabilities::resolve(&CallerEnvelope::default());
            assert!(
                authorize(operation, &unidentified).is_err(),
                "{} must protect owner state from an unidentified caller",
                operation.id
            );
        } else {
            assert!(
                !operation.allowed.contains(&McpCapability::Agent),
                "'{}' is advertised to MCP and governed, yet lists `agent` among its allowed \
                 capabilities — governing an operation an ordinary MCP caller already holds \
                 buys nothing and hides the entries that do refuse",
                operation.id
            );
            let is_callback = matches!(
                operation.id,
                "orbit.decision.submit" | "orbit.decision.digest"
            );
            let is_read = registry.execution_kind(operation.id)
                == Some(orbit_tools::ToolExecutionKind::ReadOnly);
            let agent_caller = CallerCapabilities::resolve(&CallerEnvelope {
                agent_declared: true,
                local_cli: true,
                ..CallerEnvelope::default()
            });
            let message = authorize(operation, &agent_caller)
                .expect_err("advertised operator-only governed tool must refuse agent")
                .to_string();
            assert!(
                !message.contains('\n'),
                "refusal for '{}' must stay one line: {message}",
                operation.id
            );
            if !is_read && !is_callback {
                let expected_tool = match orbit_types::tool::tool_family_of_operation(operation.id)
                {
                    Some((family, action)) => {
                        format!("`{}` (`action: \"{}\"`)", family.name, action.action)
                    }
                    None => format!("`{}`", operation.id),
                };
                assert!(
                    message.contains(&expected_tool)
                        && message.contains("orbit.decision")
                        && message.contains("`orbit` act"),
                    "refusal for active operator-only write '{}' must name {expected_tool} as an \
                     `orbit` act raise: {message}",
                    operation.id
                );
            } else {
                assert!(
                    !message.contains("`orbit` act"),
                    "read-only or callback operation '{}' must not advise an `orbit` act raise: {message}",
                    operation.id
                );
            }
        }
    }
    let mut operations = std::collections::BTreeMap::new();
    for schema in registry.all_schemas() {
        operations.insert(("tool", schema.name.clone()), governed_tool(&schema.name));
    }
    for operation in GOVERNED_OPERATIONS {
        let surface = match operation.surface {
            OperationSurface::Tool => "tool",
            OperationSurface::CliCommand => "cli_command",
            OperationSurface::Dashboard => "dashboard",
        };
        operations.insert((surface, operation.id.to_string()), Some(operation));
    }
    let rows = operations
        .into_iter()
        .map(|((surface, id), operation)| {
            let verdicts = callers
                .iter()
                .map(|(name, caller)| {
                    let allowed = operation.is_none_or(|op| authorize(op, caller).is_ok());
                    ((*name).into(), json!(if allowed { "allow" } else { "deny" }))
                })
                .collect::<serde_json::Map<String, Value>>();
            json!({
                "surface": surface,
                "operation": id,
                "required_any": operation.map(|op| op.allowed.iter().map(ToString::to_string).collect::<Vec<_>>()).unwrap_or_default(),
                "verdicts": verdicts,
            })
        })
        .collect::<Vec<_>>();
    let actual = serde_json::to_string_pretty(&rows).expect("authorization matrix JSON") + "\n";
    assert_golden("authorization_matrix.json", &actual);
}

#[test]
fn plain_and_json_forms_match_their_goldens() {
    let fixture = Fixture::new();

    for command in COMMANDS {
        if command.name == "task_list_scheduled" {
            for (id, time) in [
                ("ORB-00001", "2099-02-01T10:00:00Z"),
                ("ORB-00000", "2099-02-02T10:00:00Z"),
            ] {
                fixture.run(&["task", "update", id, "--not-before", time], &[]);
            }
        }
        let plain = fixture.run(command.args, &[]);
        let plain_stdout = fixture.redact(&String::from_utf8_lossy(&plain.stdout));

        let mut json_args = command.args.to_vec();
        json_args.push("--json");
        let json = fixture.run(&json_args, &[]);
        let json_stdout = fixture.redact(&String::from_utf8_lossy(&json.stdout));

        assert_golden(&format!("{}.plain.txt", command.name), &plain_stdout);
        assert_golden(&format!("{}.json", command.name), &json_stdout);
    }
}

#[test]
fn task_show_relations_and_artifacts_match_golden() {
    let fixture = Fixture::new();
    let tasks = parse_json_stdout(&fixture.run(&["task", "list", "--json"], &[]), "task list");
    let task_id = tasks[0]["id"].as_str().expect("task id");
    let blocker_id = tasks[1]["id"].as_str().expect("blocker id");
    let update = serde_json::to_string(&json!({
        "id": task_id,
        "relations": [
            {"type": "blocked_by", "target": blocker_id},
            {
                "type": "regression_from",
                "target": blocker_id,
                "regression": {"nature": "defect_in_new", "escape": "no_test", "severity": "high"},
            },
        ],
    }))
    .expect("serialize task update");

    fixture.run(
        &["tool", "run", "orbit.task.update", "--input", &update],
        &[],
    );
    let artifact_source = fixture.work.join("evidence.txt");
    std::fs::write(&artifact_source, "relation evidence").expect("write artifact source");
    let artifact_source = artifact_source
        .to_str()
        .expect("artifact source path is UTF-8");
    fixture.run(
        &[
            "task",
            "artifact",
            "put",
            task_id,
            artifact_source,
            "--path",
            "evidence.txt",
        ],
        &[],
    );

    let shown = fixture.run(&["task", "show", task_id], &[]);
    let shown_stdout = fixture.redact(&String::from_utf8_lossy(&shown.stdout));
    assert_golden("task_show_relations_artifacts.plain.txt", &shown_stdout);
}

/// table-rendering.md §4: "truncation never applies to json ... or the
/// plain piped form." color-and-styling.md §4: json/ndjson/plain carry no
/// escape sequences under any flag. Since this harness never gives the
/// child a tty, `is_tty` is `false` for every run regardless of these
/// variables (output-modes.md §1's invariant); the sweep exists to pin that
/// invariant against a regression, not because any one combination is
/// expected to behave differently from the others.
/// The effective-config projection of `config show --json` attributes every
/// key to the layer that supplies it (workspace, global or built-in) and
/// records the layers it shadows. Both config files are written by the test,
/// so the seeded crew catalog cannot leak in. Built-in values are policy that
/// changes on its own schedule, so the golden keeps only their attribution;
/// values a config file sets are pinned in full.
#[test]
fn config_show_effective_provenance_matches_golden() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture.home.join(".orbit/config.toml"),
        concat!(
            "[workflow]\n",
            "base_branch = \"main\"\n",
            "default_crew = \"golden\"\n",
            "\n",
            "[crews.golden]\n",
            "provider = \"codex\"\n",
            "model = \"global-model\"\n",
            "\n",
            "[execution.codex]\n",
            "sandbox = \"read-only\"\n",
        ),
    )
    .expect("write global config");
    std::fs::write(
        fixture.work.join(".orbit/config.toml"),
        concat!(
            "[workflow]\n",
            "base_branch = \"agent-main\"\n",
            "\n",
            "[crews.golden]\n",
            "model = \"workspace-model\"\n",
        ),
    )
    .expect("write workspace config");

    let shown = parse_json_stdout(
        &fixture.run(&["config", "show", "--json"], &[]),
        "config show",
    );
    assert_config_show_tiers(&fixture, &shown);
    let settings = shown["settings"].as_object().expect("settings object");
    let mut provenance = serde_json::Map::new();
    for (key, entry) in shown["provenance"].as_object().expect("provenance object") {
        let scope = entry["scope"].as_str().expect("provenance scope");
        let mut projected = serde_json::Map::new();
        projected.insert("scope".to_string(), json!(scope));
        projected.insert("state".to_string(), entry["state"].clone());
        projected.insert("tier".to_string(), entry["tier"].clone());
        projected.insert("path".to_string(), entry["path"].clone());
        if scope != "built-in" {
            projected.insert("value".to_string(), settings[key].clone());
        }
        projected.insert("shadowed_by".to_string(), entry["shadowed_by"].clone());
        provenance.insert(key.clone(), Value::Object(projected));
    }
    let projection = json!({
        "source": shown["source"],
        "provenance": provenance,
    });
    let rendered = format!(
        "{}\n",
        serde_json::to_string_pretty(&projection).expect("serialize projection")
    );
    assert_golden("config_show_effective.json", &fixture.redact(&rendered));
}

/// Paths, Crew purposes and Review restate rows the sections already print.
fn repeated_summary_line(line: &str) -> bool {
    line == "Paths" || line.starts_with("Crew purposes:") || line.starts_with("Review:")
}

fn assert_default_show_omits_repeated_blocks(text: &str) {
    assert!(
        !text.lines().any(repeated_summary_line),
        "default config show repeats rows in a trailing block:\n{text}"
    );
}

fn assert_all_show_keeps_repeated_blocks(text: &str) {
    assert!(
        text.lines().any(|line| line == "Paths")
            && text.contains("\nCrew purposes:\n")
            && text.contains("\nReview:\n"),
        "config show --all keeps Paths, Crew purposes and Review:\n{text}"
    );
}

fn assert_identity_rows(text: &str) {
    assert!(
        text.lines().any(|line| line.starts_with("Identity")),
        "config show renders machine.id and task_prefix as identity:\n{text}"
    );
    for label in ["id", "task_prefix"] {
        assert!(
            text.lines().any(|line| {
                let mut parts = line.split_whitespace();
                parts.next() == Some(label) && parts.any(|part| part == "identity")
            }),
            "{label} renders as identity, not as a config key:\n{text}"
        );
    }
    let machine = lines_under(text, "Machine (");
    assert!(
        machine.iter().all(|line| {
            let label = line.split_whitespace().next();
            !matches!(label, Some("id") | Some("task_prefix"))
        }),
        "identity rows are not Machine config keys: {machine:?}"
    );
}

fn lines_under<'a>(text: &'a str, heading_prefix: &str) -> Vec<&'a str> {
    let mut collecting = false;
    let mut body = Vec::new();
    for line in text.lines() {
        if !collecting {
            collecting = line.starts_with(heading_prefix);
            continue;
        }
        if !line.is_empty() && !line.starts_with(' ') {
            break;
        }
        body.push(line);
    }
    body
}

/// Exercise the public renderer against its JSON metadata, so every registered
/// advanced row is hidden only while unconfigured and every section's count
/// describes the rows actually omitted. Keep policy choices in the registry.
fn assert_config_show_tiers(fixture: &Fixture, shown: &Value) {
    use orbit_config::{CONFIG_KEY_REGISTRY, ConfigSection};

    let plain = fixture.run(&["config", "show"], &[]);
    let plain = String::from_utf8(plain.stdout).expect("config show text");
    let all = fixture.run(&["config", "show", "--all"], &[]);
    let all = String::from_utf8(all.stdout).expect("config show --all text");
    let advanced = fixture.run(&["config", "show", "--advanced"], &[]);
    assert_eq!(all.as_bytes(), advanced.stdout);
    let has_row = |text: &str, label: &str| {
        text.lines()
            .any(|line| line.starts_with("  ") && line.split_whitespace().next() == Some(label))
    };
    for section in ConfigSection::ORDER {
        let mut hidden = 0;
        for descriptor in CONFIG_KEY_REGISTRY
            .iter()
            .filter(|entry| entry.section == *section)
        {
            let key = descriptor.key;
            let metadata = &shown["provenance"][key];
            let tier = metadata["tier"].as_str().expect("every key has a tier");
            assert!(matches!(tier, "standard" | "advanced"));
            let label = section
                .key_prefix()
                .and_then(|prefix| key.strip_prefix(prefix))
                .and_then(|rest| rest.strip_prefix('.'))
                .unwrap_or(key);
            assert!(has_row(&all, label), "--all omitted {key}");
            if tier == "advanced" {
                let configured = metadata["scope"] != "built-in"
                    || !metadata["shadowed_by"]
                        .as_array()
                        .expect("shadowed array")
                        .is_empty();
                assert_eq!(has_row(&plain, label), configured, "visibility of {key}");
                hidden += usize::from(!configured);
            }
        }
        let heading = plain
            .lines()
            .find(|line| line.starts_with(section.title()))
            .expect("section heading");
        if hidden > 0 {
            assert!(
                heading.contains(&format!("{hidden} advanced hidden")),
                "{heading}"
            );
        } else {
            assert!(!heading.contains("advanced hidden"), "{heading}");
        }
    }
    assert!(all.len() > plain.len());
    assert_default_show_omits_repeated_blocks(&plain);
    assert_all_show_keeps_repeated_blocks(&all);
    assert_identity_rows(&plain);

    // Set-in-any-layer includes false, empty arrays, and a security value the
    // workspace does not inherit. set/get continue admitting advanced keys.
    for (key, value, expected, global) in [
        (
            "workflow.resource_throttle.enabled",
            "false",
            json!(false),
            true,
        ),
        ("workflow.provider_limit_budgets", "[]", json!([]), false),
        (
            "execution.codex.approval_policy",
            "never",
            json!("never"),
            true,
        ),
    ] {
        let mut args = vec!["config", "set", key, value];
        if global {
            args.push("--global");
        }
        fixture.run(&args, &[]);
        let scope = if global { "global" } else { "effective" };
        let got = parse_json_stdout(
            &fixture.run(&["config", "get", key, "--scope", scope, "--json"], &[]),
            "config get advanced",
        );
        assert_eq!(got["value"], expected);
    }
    let configured = fixture.run(&["config", "show"], &[]);
    let configured = String::from_utf8(configured.stdout).expect("configured text");
    for label in [
        "resource_throttle.enabled",
        "provider_limit_budgets",
        "codex.approval_policy",
    ] {
        assert!(
            has_row(&configured, label),
            "configured advanced key {label}"
        );
    }
    let loaded = parse_json_stdout(
        &fixture.run(&["config", "show", "--json"], &[]),
        "configured show",
    );
    assert_eq!(
        loaded["settings"]["workflow.resource_throttle.enabled"],
        false
    );
    assert_eq!(
        loaded["settings"]["workflow.provider_limit_budgets"],
        json!([])
    );
    assert_eq!(
        loaded["settings"]["execution.codex.approval_policy"],
        Value::Null
    );
    assert_eq!(
        loaded["provenance"]["execution.codex.approval_policy"]["shadowed_by"][0]["reason"],
        "not-inherited"
    );

    for scope in ["global", "workspace"] {
        let scoped = fixture.run(&["config", "show", "--scope", scope], &[]);
        let scoped = String::from_utf8(scoped.stdout).expect("scoped text");
        assert!(!has_row(&scoped, "worktree.reclaim_below_free_mib"));
        assert_eq!(has_row(&scoped, "codex.approval_policy"), scope == "global");
        assert_default_show_omits_repeated_blocks(&scoped);
        assert_identity_rows(&scoped);
        let all = fixture.run(&["config", "show", "--scope", scope, "--advanced"], &[]);
        let all = String::from_utf8(all.stdout).expect("scoped all text");
        assert!(has_row(&all, "worktree.reclaim_below_free_mib"));
        assert!(
            all.lines().any(|line| line == "Paths"),
            "scoped --all keeps Paths"
        );
        let json = parse_json_stdout(
            &fixture.run(&["config", "show", "--scope", scope, "--json"], &[]),
            "scoped JSON",
        );
        assert_eq!(
            json["provenance"]["execution.codex.approval_policy"]["tier"],
            "advanced"
        );
    }
}

/// The configuration reference's "Settable keys" table promises to match
/// `orbit config keys`. Compare the two as sets, in both directions, so a key
/// added to the registry without a docs row (or a docs row for a key the
/// registry no longer has) fails here instead of drifting.
#[test]
fn config_reference_lists_every_registry_key() {
    let fixture = Fixture::new();
    let listed = parse_json_stdout(
        &fixture.run(&["config", "keys", "--json"], &[]),
        "config keys",
    );
    let registry_tiers: BTreeMap<String, bool> = listed["keys"]
        .as_array()
        .expect("keys array")
        .iter()
        .map(|entry| {
            let key = entry["key"].as_str().expect("key name").to_string();
            let tier = entry["tier"].as_str().expect("key tier");
            assert!(
                matches!(tier, "standard" | "advanced"),
                "key {key} has tier {tier}"
            );
            (key, tier == "advanced")
        })
        .collect();
    let registry: BTreeSet<String> = registry_tiers.keys().cloned().collect();

    let page = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../website/src/content/docs/reference/config.md");
    let page = std::fs::read_to_string(&page)
        .unwrap_or_else(|error| panic!("read {}: {error}", page.display()));
    let table = page
        .split("\n## Settable keys\n")
        .nth(1)
        .expect("config.md has a `## Settable keys` section")
        .split("\n## ")
        .next()
        .expect("section body");
    let row = Regex::new(r"(?m)^\| `([^`]+)` \|([^\n]*)$").expect("row regex");
    let documented_tiers: BTreeMap<String, bool> = row
        .captures_iter(table)
        .map(|captures| {
            (
                captures[1].to_string(),
                captures[2].contains("**Advanced.**"),
            )
        })
        .collect();
    let documented: BTreeSet<String> = documented_tiers.keys().cloned().collect();

    let missing: Vec<_> = registry.difference(&documented).collect();
    let stale: Vec<_> = documented.difference(&registry).collect();
    assert!(
        missing.is_empty() && stale.is_empty(),
        "reference/config.md `Settable keys` table diverges from `orbit config keys`: \
         keys missing from the page {missing:?}; page rows with no registry key {stale:?}"
    );

    let tier_mismatches: Vec<_> = registry_tiers
        .iter()
        .filter_map(|(key, advanced)| (documented_tiers.get(key) != Some(advanced)).then_some(key))
        .collect();
    assert!(
        tier_mismatches.is_empty(),
        "reference/config.md `Settable keys` rows disagree with `orbit config keys` on \
         the Advanced marker for {tier_mismatches:?}"
    );
}

#[test]
fn config_reference_documents_default_rights_pin_authority_gate() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../website/src/content/docs/reference/config.md");
    let page = std::fs::read_to_string(&page)
        .unwrap_or_else(|error| panic!("read {}: {error}", page.display()));
    let (_, section) = page
        .split_once("\n#### Resident default rights\n")
        .expect("config reference has a `Resident default rights` heading");
    let section = section.split("\n#").next().unwrap_or_default();
    let section = section.split_whitespace().collect::<Vec<_>>().join(" ");

    for required_text in [
        "writing one into a config file that does not already hold it",
        "even when the global file already supplies it",
        "applies immediately only when written by a human at a terminal",
        "any other caller raises a `resident_authority` decision request and leaves the key unchanged until the human answers",
    ] {
        assert!(
            section.contains(required_text),
            "Resident default rights section is missing {required_text:?}: {section}"
        );
    }
}

/// `workflow.ci_infrastructure_retry.handoff_steps` stays in the public config
/// catalog with a qualification `detail`. The rules that detail describes
/// (one workflow run, a single matching step, log-based fallback) are the
/// behaviour of `handoff_step_set`, which the engine boundary test
/// `orbit-engine/tests/engine/pr_landing/ci_rerun/handoff_step.rs` exercises
/// for the match and mixed-set fallback shapes. This test does not match the
/// prose of the registry detail or the website page.
#[test]
fn config_reference_qualifies_handoff_steps_log_free_shortcut() {
    let fixture = Fixture::new();
    let listed = parse_json_stdout(
        &fixture.run(&["config", "keys", "--json"], &[]),
        "config keys",
    );
    let entry = listed["keys"]
        .as_array()
        .expect("keys array")
        .iter()
        .find(|entry| {
            entry["key"].as_str() == Some("workflow.ci_infrastructure_retry.handoff_steps")
        })
        .expect("handoff_steps key is registered");
    let detail = entry["detail"].as_str().expect("handoff_steps detail");
    assert!(
        !detail.trim().is_empty(),
        "handoff_steps catalog entry has an empty detail"
    );
}

/// Inventory of record-output conversions in this change, and the remaining
/// separately owned bypass that must not be treated as an omission here:
/// `orbit doctor --fix-*` ([ORB-11597]). `orbit workspace init` now returns a
/// payload through the renderer ([ORB-11622]).
/// Converted families: task add/update/show `--fields`/artifact, tool run
/// (including dry-run), config get, run job helpers, log, plus other
/// json/Silent forks without a separate owner (config keys, skill link/unlink,
/// auto_task, doctor fs-access, docs index, lint/export/import/archive/start/
/// reindex/artifacts, locks list, search reindex, audit
/// stats, gc/sweep, run cancel/agent/auto/concurrency/sweep/ship/trace/logs).
fn parse_json_stdout(output: &std::process::Output, label: &str) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{label} stdout is not JSON ({error}):\n{}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn parse_ndjson_stdout(output: &std::process::Output, label: &str) -> Vec<Value> {
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("{label} ndjson line is not JSON ({error}): {line}"))
        })
        .collect()
}

fn first_listed_task(fixture: &Fixture) -> (String, String) {
    let tasks = parse_json_stdout(&fixture.run(&["task", "list", "--json"], &[]), "task list");
    let task = &tasks[0];
    (
        task["id"].as_str().expect("task id").to_string(),
        task["title"].as_str().expect("task title").to_string(),
    )
}

#[test]
fn converted_task_commands_honor_format_json_and_ndjson() {
    let fixture = Fixture::new();
    let (task_id, title) = first_listed_task(&fixture);

    let shown = fixture.run(
        &[
            "task",
            "show",
            &task_id,
            "--fields",
            "title,status",
            "--format",
            "json",
        ],
        &[],
    );
    let shown_json = parse_json_stdout(&shown, "task show --fields --format json");
    assert_eq!(shown_json["title"], title);
    assert_eq!(shown_json["status"], "proposed");
    let shown_text = String::from_utf8_lossy(&shown.stdout);
    assert!(
        !shown_text.contains("Field:"),
        "human field headers leaked into --format json:\n{shown_text}"
    );

    let shown_ndjson = parse_ndjson_stdout(
        &fixture.run(
            &[
                "task",
                "show",
                &task_id,
                "--fields",
                "title,status",
                "--format",
                "ndjson",
            ],
            &[],
        ),
        "task show --fields --format ndjson",
    );
    assert_eq!(shown_ndjson.len(), 1);
    assert_eq!(shown_ndjson[0]["title"], title);

    let added = parse_json_stdout(
        &fixture.run(
            &[
                "task",
                "add",
                "--title",
                "format-json add",
                "--complexity",
                "low",
                "--format",
                "json",
            ],
            &[],
        ),
        "task add --format json",
    );
    assert_eq!(added["title"], "format-json add");
    assert!(added["id"].as_str().is_some_and(|id| !id.is_empty()));

    let updated = parse_json_stdout(
        &fixture.run(
            &[
                "task",
                "update",
                added["id"].as_str().expect("added id"),
                "--comment",
                "via format json",
                "--format",
                "json",
            ],
            &[],
        ),
        "task update --format json",
    );
    assert_eq!(updated["id"], added["id"]);

    let source = fixture.work.join("artifact.txt");
    std::fs::write(&source, "payload\n").expect("write artifact source");
    let stored = parse_json_stdout(
        &fixture.run(
            &[
                "task",
                "artifact",
                "put",
                added["id"].as_str().expect("added id"),
                source.to_str().expect("utf8 path"),
                "--path",
                "notes/artifact.txt",
                "--format",
                "json",
            ],
            &[],
        ),
        "task artifact put --format json",
    );
    assert_eq!(stored["id"], added["id"]);

    let fetched = parse_json_stdout(
        &fixture.run(
            &[
                "task",
                "artifact",
                "get",
                added["id"].as_str().expect("added id"),
                "notes/artifact.txt",
                "--format",
                "json",
            ],
            &[],
        ),
        "task artifact get --format json",
    );
    assert_eq!(fetched["path"], "notes/artifact.txt");
    assert_eq!(fetched["size"], 8);

    let human = fixture.run(&["task", "show", &task_id, "--fields", "title,status"], &[]);
    let human_text = String::from_utf8_lossy(&human.stdout);
    assert!(human_text.contains("Field:"), "{human_text}");
    assert!(human_text.contains("title"), "{human_text}");
}

#[test]
fn tool_run_honors_format_ndjson_and_dry_run_json() {
    let fixture = Fixture::new();

    let listed = parse_ndjson_stdout(
        &fixture.run(
            &["tool", "run", "orbit.task.list", "--format", "ndjson"],
            &[],
        ),
        "tool run orbit.task.list --format ndjson",
    );
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["total"], SEED_TASKS.len());
    assert_eq!(listed[0]["truncated"], false);
    let tasks = listed[0]["tasks"].as_array().expect("task list tasks");
    assert_eq!(tasks.len(), SEED_TASKS.len());
    assert!(tasks.iter().all(|row| row.get("id").is_some()));

    let dry = parse_json_stdout(
        &fixture.run(
            &[
                "tool",
                "run",
                "orbit.task.show",
                "--dry-run",
                "--format",
                "json",
            ],
            &[],
        ),
        "tool run --dry-run --format json",
    );
    assert_eq!(dry["tool_name"], "orbit.task.show");
    assert_eq!(dry["policy_allowed"], true);
    assert!(dry["policy_denial_reason"].is_null());
    assert!(dry["missing_params"].is_array());
    assert_golden(
        "tool_dry_run.json",
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&dry).expect("dry-run JSON")
        ),
    );
    let dry_human = fixture.run(&["tool", "run", "orbit.task.show", "--dry-run"], &[]);
    let dry_text = String::from_utf8_lossy(&dry_human.stdout);
    assert!(dry_text.contains("Tool:"), "{dry_text}");
}

#[test]
fn log_tail_format_ndjson_emits_three_event_lines() {
    let fixture = Fixture::new();
    let log_path = fixture.work.join("orbit.jsonl");
    let events: Vec<String> = (0..3)
        .map(|index| {
            json!({
                "timestamp": format!("2026-04-27T01:00:0{index}.000000000Z"),
                "level": "INFO",
                "target": "orbit.test",
                "fields": { "message": format!("event {index}") }
            })
            .to_string()
        })
        .collect();
    std::fs::write(&log_path, events.join("\n") + "\n").expect("write log");

    let tailed = parse_ndjson_stdout(
        &fixture.run(
            &[
                "log",
                "-n",
                "3",
                "--path",
                log_path.to_str().expect("utf8 path"),
                "--format",
                "ndjson",
            ],
            &[],
        ),
        "log -n 3 --format ndjson",
    );
    assert_eq!(tailed.len(), 3);
    assert_eq!(tailed[2]["fields"]["message"], "event 2");
}

#[test]
fn global_format_controls_tool_run_output() {
    let fixture = Fixture::new();
    let (task_id, title) = first_listed_task(&fixture);

    let table_output = fixture.run(
        &[
            "task", "show", &task_id, "--fields", "title", "--format", "table",
        ],
        &[],
    );
    let table_text = String::from_utf8_lossy(&table_output.stdout);
    assert!(
        serde_json::from_slice::<Value>(&table_output.stdout).is_err(),
        "--format table must select the human view:\n{table_text}"
    );
    assert!(table_text.contains(&title), "{table_text}");

    let tool_output = parse_json_stdout(
        &fixture.run(&["tool", "run", "orbit.task.list", "--format", "json"], &[]),
        "tool run --format json",
    );
    assert!(tool_output["tasks"].is_array());
    assert!(tool_output["total"].is_number());
    assert!(tool_output["truncated"].is_boolean());

    let config = parse_json_stdout(
        &fixture.run(
            &["config", "get", "workflow.base_branch", "--format", "json"],
            &[],
        ),
        "config get --format json",
    );
    assert_eq!(config["key"], "workflow.base_branch");
    assert!(config.get("value").is_some(), "{config}");
}

#[test]
fn retry_handoff_cli_selects_its_explicit_owner_and_refuses_missing_operator() {
    if crate::isolated_test::run_in_child(
        "output_goldens::retry_handoff_cli_selects_its_explicit_owner_and_refuses_missing_operator",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let config: Value = serde_yaml::from_str(
        &std::fs::read_to_string(fixture.work.join(".orbit/config.yaml")).unwrap(),
    )
    .unwrap();
    let internal_id = config["workspace_id"].as_str().unwrap();
    // Legacy owners can have different catalog and task-partition identities.
    let registry_path = fixture.home.join(".orbit/workspaces.json");
    let registry = std::fs::read_to_string(&registry_path).unwrap();
    let logical_id = "ws_retry-owner";
    std::fs::write(&registry_path, registry.replace(internal_id, logical_id)).unwrap();
    assert_ne!(internal_id, logical_id);

    let command = |cwd: &Path, operator: bool| {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(cwd)
            .env("HOME", &fixture.home)
            .env("USERPROFILE", &fixture.home)
            .env("RUST_LOG", "off");
        if operator {
            command.env("ORBIT_OPERATOR", "1");
        }
        command
    };
    let foreign = fixture.home.join("foreign");
    std::fs::create_dir(&foreign).unwrap();
    crate::git_repo::init(&foreign);
    command(&foreign, true)
        .env("PATH", fixture._temp.path().join("empty-path"))
        .args(["workspace", "init", "--name", "foreign", "--json"])
        .assert()
        .success();
    let unregistered = fixture.home.join("unregistered");
    crate::git_repo::init(&unregistered);
    let path = fixture.work.to_str().unwrap();
    let before = fixture.run(&["task", "list", "--json"], &[]);
    let runs_before = fixture.run(&["run", "history", "--no-reconcile", "--json"], &[]);
    let foreign_before = fixture.run(&["--workspace", "foreign", "task", "list", "--json"], &[]);

    let retry = |selected: Option<&str>, owner: Option<&str>, caller: &str| {
        let mut command = command(&fixture.home, caller == "operator");
        if caller == "agent" {
            command
                .env("ORBIT_AGENT_NAME", "codex")
                .env("ORBIT_AGENT_MODEL", "gpt");
        }
        if let Some(selected) = selected {
            command.args(["--workspace", selected]);
        }
        command.args(["task", "retry-handoff", "handoff-absent"]);
        if let Some(owner) = owner {
            command.args(["--owner-workspace", owner]);
        }
        let output = command
            .args([
                "--candidate",
                "a",
                "--base",
                "b",
                "--attempt",
                "1",
                "--state",
                "stopped",
                "--reason",
                "inspect retained handoff",
                "--request",
                "cli-retry-1",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(!output.status.success());
        serde_json::from_slice::<Value>(&output.stderr).unwrap_or_else(|error| {
            panic!(
                "{error}: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        })
    };
    let expected = retry(Some(path), Some(path), "operator");
    assert_eq!(expected["code"], "invalid_input", "{expected}");
    assert!(
        expected["error"]
            .as_str()
            .unwrap()
            .contains("handoff-absent"),
        "the selected owner looked up the exact handoff identity: {expected}"
    );
    for selector in ["output-goldens", logical_id, internal_id, path] {
        let error = retry(Some(path), Some(selector), "operator");
        assert_eq!(error, expected, "explicit owner {selector}");
        for caller in ["unprivileged", "agent"] {
            let denied = retry(Some(path), Some(selector), caller);
            assert_eq!(denied["code"], "capability_denied", "{caller}: {denied}");
        }
    }
    // An owner selector alone also selects its runtime from an unrelated cwd.
    for selector in ["output-goldens", logical_id, path] {
        assert_eq!(
            retry(None, Some(selector), "operator"),
            expected,
            "{selector}"
        );
        assert_eq!(
            retry(Some(selector), Some(selector), "operator"),
            expected,
            "selected workspace and owner {selector}"
        );
    }
    for (selected, owner, code) in [
        (path, Some("foreign"), "capability_denied"),
        ("foreign", Some(path), "capability_denied"),
        (path, Some("ws_not-registered"), "invalid_input"),
        (path, Some(unregistered.to_str().unwrap()), "invalid_input"),
        (path, None, "usage_error"),
    ] {
        let error = retry(Some(selected), owner, "operator");
        assert_eq!(error["code"], code, "{selected} / {owner:?}: {error}");
        assert_ne!(error, expected, "refuse before looking up a handoff");
    }
    let foreign_error = retry(Some("foreign"), Some("foreign"), "operator");
    assert_eq!(
        foreign_error, expected,
        "a foreign partition cannot find the handoff"
    );
    // A registered foreign name must not be silently treated as our internal ID.
    let registry = std::fs::read_to_string(&registry_path).unwrap();
    let mut collision: Value = serde_json::from_str(&registry).unwrap();
    let foreign_workspace = collision["workspaces"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|workspace| workspace["name"] == "foreign")
        .unwrap();
    foreign_workspace["name"] = json!(internal_id);
    std::fs::write(&registry_path, serde_json::to_vec(&collision).unwrap()).unwrap();
    let denied = retry(Some(path), Some(internal_id), "operator");
    assert_eq!(denied["code"], "capability_denied", "{denied}");
    std::fs::write(&registry_path, registry).unwrap();

    assert_eq!(
        fixture.run(&["task", "list", "--json"], &[]).stdout,
        before.stdout
    );
    assert_eq!(
        fixture
            .run(&["run", "history", "--no-reconcile", "--json"], &[])
            .stdout,
        runs_before.stdout,
    );
    assert_eq!(
        fixture
            .run(&["--workspace", "foreign", "task", "list", "--json"], &[])
            .stdout,
        foreign_before.stdout,
    );
    assert!(!unregistered.join(".orbit").exists());
}

/// Retired explorer settings must not invalidate a workspace or restore a pool.
#[test]
fn retired_explorer_configuration_loads_as_unknown_keys() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture.work.join(".orbit/config.toml"),
        r#"
[workflow.explore]
enabled = true
max_calls_per_run = 0
max_concurrent_per_run = 0
timeout_seconds = 0
max_answer_bytes = 0
[workflow.purpose_crews]
explorer = ["deleted-crew"]
"#,
    )
    .expect("write legacy configuration");
    let output = fixture.run_output(&["config", "show", "--all", "--json"], &[]);
    assert!(
        output.status.success(),
        "legacy configuration still loads: {output:?}"
    );
    let shown: Value = serde_json::from_slice(&output.stdout).expect("config projection");
    let settings = shown["settings"].as_object().expect("settings");
    assert!(
        !settings
            .keys()
            .any(|key| key.starts_with("workflow.explore.")
                || key == "workflow.purpose_crews.explorer"),
        "retired settings must have no effective values"
    );
}
