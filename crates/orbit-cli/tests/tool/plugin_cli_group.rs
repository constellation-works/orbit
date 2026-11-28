//! `orbit <ns> <verb>` end to end (design `docs/design/plugins` §4.6, §5).
//!
//! The claim under test is that the derived group is a *spelling*: the same
//! result and the same audited operation as `orbit tool run <ns>.<verb>`.
//! Everything here runs the real binary against a disposable home, because
//! the clap tree is built from the host's installed manifests at startup —
//! an in-process test could not observe that.
#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

#[cfg(unix)]
#[path = "application_authority.rs"]
mod application_authority;

#[cfg(unix)]
#[path = "application_consent.rs"]
mod application_consent;

#[cfg(unix)]
#[path = "application_admission.rs"]
mod application_admission;

#[cfg(unix)]
#[path = "application_callbacks.rs"]
mod application_callbacks;

#[cfg(unix)]
#[path = "application_auto_tasks.rs"]
mod application_auto_tasks;

#[cfg(unix)]
#[path = "plugin_page_cli.rs"]
mod plugin_page_cli;

use std::path::Path;

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use predicates::prelude::*;
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::git_repo;

struct Fixture {
    _temp: TempDir,
    home: std::path::PathBuf,
    work: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::create(false)
    }

    /// A fixture whose home and workspace sit inside a directory that already
    /// carries Orbit's product marker, as a managed worktree does inside its
    /// repository's `.orbit/state/worktrees/`.
    fn nested_under_orbit_root() -> Self {
        Self::create(true)
    }

    fn create(marked_ancestor: bool) -> Self {
        // Plugin commands report resolved paths (a plugin root, a skill link's
        // target, the workspace a render names), and the assertions compare
        // them with these, so root the fixture at a resolved temp directory.
        // The default macOS one sits behind the `/var` symlink.
        let temp = tempfile::tempdir_in(test_env::canonical_temp_dir()).expect("tempdir");
        let home = temp.path().join("home");
        let work = temp.path().join("work");
        if marked_ancestor {
            std::fs::write(temp.path().join(".orbit-product"), "orbit:v1\n")
                .expect("ancestor product marker");
        }
        std::fs::create_dir_all(&home).expect("create home");
        git_repo::init(&work);
        let fixture = Self {
            _temp: temp,
            home,
            work,
        };
        fixture.success([
            "init",
            "--non-interactive",
            "--machine-name",
            "plugin-cli-host",
            "--task-prefix",
            "TST",
        ]);
        fixture.success(["workspace", "init", "--name", "plugin-cli"]);
        fixture
    }

    /// An invocation pinned to this fixture's home, with no inherited
    /// authority — including the managed-run activity allowlist, which would
    /// otherwise decide whether a plugin tool may be called at all.
    fn orbit(&self) -> assert_cmd::Command {
        self.pinned(cargo_bin_cmd!("orbit"))
    }

    /// `orbit` started inside a Seatbelt profile, as a macOS worker's agent
    /// runs it: any profile applied here makes a nested `sandbox-exec` exit
    /// 71 with `sandbox_apply: Operation not permitted`.
    #[cfg(target_os = "macos")]
    fn orbit_inside_seatbelt(&self) -> assert_cmd::Command {
        let mut command = assert_cmd::Command::new("/usr/bin/sandbox-exec");
        command.args([
            "-p",
            "(version 1) (allow default)",
            env!("CARGO_BIN_EXE_orbit"),
        ]);
        self.pinned(command)
    }

    fn pinned(&self, mut command: assert_cmd::Command) -> assert_cmd::Command {
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        for name in ["ORBIT_TASK_ACTOR_KIND", "ORBIT_ACTIVITY_TOOLS"] {
            command.env_remove(name);
        }
        command
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home);
        command
    }

    /// The same invocation, naming the caller as this machine's operator.
    /// A test binary is not a terminal, so a plugin tool call would
    /// otherwise be refused as an unidentified caller.
    fn orbit_as_operator(&self) -> assert_cmd::Command {
        let mut command = self.orbit();
        command.env("ORBIT_OPERATOR", "1");
        command
    }

    fn source(&self, namespace: &str) -> std::path::PathBuf {
        self.home.join("plugin-sources").join(namespace)
    }

    fn command(
        &self,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    ) -> assert_cmd::Command {
        let mut command = self.orbit();
        command.args(args);
        command
    }

    fn operator_command(
        &self,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    ) -> assert_cmd::Command {
        let mut command = self.orbit_as_operator();
        command.args(args);
        command
    }

    #[track_caller]
    fn success(
        &self,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    ) -> assert_cmd::assert::Assert {
        self.command(args).assert().success()
    }

    #[track_caller]
    fn json(&self, args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>) -> Value {
        self.command(args).args(["--format", "json"]).success_json()
    }

    #[track_caller]
    fn add(&self, source: &Path, options: &[&str]) -> assert_cmd::assert::Assert {
        self.command(["plugin", "add"])
            .arg(source)
            .args(options)
            .assert()
            .success()
    }

    fn status_source(&self, namespace: &str, extra_spec: &str) -> std::path::PathBuf {
        let source = self.source(namespace);
        write_status_plugin(&source, namespace, extra_spec);
        source
    }

    fn install_status(&self, namespace: &str, extra_spec: &str, options: &[&str]) {
        self.add(&self.status_source(namespace, extra_spec), options);
    }

    fn install_shapes(&self) {
        let source = self.source("shapes");
        write_fixture_plugin(&source);
        self.add(&source, &[]);
    }

    #[track_caller]
    fn scaffold(&self, namespace: &str) -> std::path::PathBuf {
        let source = self.source(namespace);
        self.command(["plugin", "scaffold", namespace, "--dir"])
            .arg(&source)
            .assert()
            .success();
        source
    }

    /// Audit rows for one tool, as `(command, subcommand, target_type,
    /// target_id, status)`.
    fn audit_rows(&self, tool: &str) -> Vec<(String, String, String, String, String)> {
        let connection =
            Connection::open(self.home.join(".orbit/orbit.db")).expect("open the audit database");
        let mut statement = connection
            .prepare(
                "SELECT command, subcommand, target_type, target_id, status FROM audit_events \
                 WHERE tool_name = ?1 ORDER BY id",
            )
            .expect("prepare the audit query");
        let rows = statement
            .query_map([tool], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    row.get::<_, String>(4)?,
                ))
            })
            .expect("query the audit rows");
        rows.collect::<Result<Vec<_>, _>>().expect("audit rows")
    }
}

/// Keep command diagnostics and the test call site when sharing output checks.
trait CheckedPluginOutput {
    #[track_caller]
    fn success_output(&mut self) -> std::process::Output;
    #[track_caller]
    fn success_json(&mut self) -> Value;
}

impl CheckedPluginOutput for assert_cmd::Command {
    fn success_output(&mut self) -> std::process::Output {
        self.assert().success().get_output().clone()
    }

    fn success_json(&mut self) -> Value {
        stdout_json(&self.success_output())
    }
}

/// A plugin whose group and tool descriptions run to several sentences. The
/// group's first sentence is longer than a listing row may be; each second
/// sentence is the part only `--help` should print. Written into the source's
/// `.orbit-plugin/`.
fn write_verbose_plugin(source: &Path) {
    let root = write_shell_backend(
        source,
        "#!/bin/sh\nprintf '{\"ok\":true,\"output\":{}}\\n'\n",
    );
    std::fs::write(
        root.join("plugin.yaml"),
        r#"schemaVersion: 2
kind: Plugin
metadata:
  name: verbose
  version: 0.1.0
  description: Verbose fixture whose first sentence runs well past the listing cap so that it is cut to one line. Its second sentence belongs to --help only.
spec:
  backend:
    type: exec
    command: bin/backend.sh
  tools:
    - name: inspect
      description: Inspect one target and report what it finds. This second sentence belongs to --help only.
      execution_kind: read_only
      mcp_scope: workspace
      input_schema:
        type: object
"#,
    )
    .expect("write manifest");
}

/// A plugin whose one tool's schema covers every shape the mapping names:
/// string, integer, boolean, enum, array and a nested object. The backend
/// echoes the input back, so the two spellings can be compared by result.
/// Written into the source's `.orbit-plugin/`.
fn write_fixture_plugin(source: &Path) {
    let root = write_shell_backend(
        source,
        "#!/bin/sh\ninput=$(cat)\ncase \"$input\" in *'shapes.fail'*) exit 91;; esac\nprintf '{\"ok\":true,\"output\":{\"echo\":%s}}\\n' \"$input\"\n",
    );

    std::fs::write(
        root.join("plugin.yaml"),
        r#"schemaVersion: 2
kind: Plugin
metadata:
  name: shapes
  version: 0.1.0
  description: Every schema shape the CLI mapping covers.
spec:
  backend:
    type: exec
    command: bin/backend.sh
  tools:
    - name: recommend
      description: Recommend files for a query.
      execution_kind: read_only
      mcp_scope: workspace
      input_schema:
        type: object
        properties:
          query: { type: string, description: What to look for. }
          max_depth: { type: integer, description: How deep to walk. }
          loud: { type: boolean, description: Say more about it. }
          mode: { type: string, enum: [fast, thorough], description: How hard to look. }
          tags: { type: array, items: { type: string }, description: Repeatable tag filter. }
          filters: { type: object, description: Nested filter object. }
      cli:
        positional: [query]
    - name: maintain
      description: Rebuild the index.
      execution_kind: mutating
      mcp_scope: workspace
      input_schema:
        type: object
        properties:
          force: { type: boolean }
    - name: fail
      description: Exit if the backend is actually executed.
      execution_kind: read_only
      mcp_scope: workspace
"#,
    )
    .expect("write manifest");
}

/// A one-tool plugin written into the source's `.orbit-plugin/`.
fn write_status_plugin(source: &Path, namespace: &str, extra_spec: &str) {
    let root = write_shell_backend(
        source,
        "#!/bin/sh\nprintf '{\"ok\":true,\"output\":{}}\\n'\n",
    );

    std::fs::write(
        root.join("plugin.yaml"),
        format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {namespace}\n  version: 0.1.0\n  description: Status projection fixture.\nspec:\n{extra_spec}  backend:\n    type: exec\n    command: bin/backend.sh\n  tools:\n    - name: status\n      description: Report status.\n      execution_kind: read_only\n      mcp_scope: workspace\n"
        ),
    )
    .expect("write manifest");
}

#[test]
fn upgrade_refuses_a_tampered_recorded_source_and_accepts_an_explicit_source() {
    let fixture = Fixture::new();
    let source = fixture.source("victim");
    let source_arg = source.to_str().expect("utf8 source");
    let permissions = "  permissions:\n    network: any\n";
    write_status_plugin(&source, "victim", permissions);
    let payload = "upgrade-payload.txt";
    std::fs::write(source.join(".orbit-plugin").join(payload), b"trusted-v1")
        .expect("write trusted payload");
    fixture.success([
        "plugin", "add", source_arg, "--enable", "--grant", "network",
    ]);

    // A backend with orbit_tools can write its own state tree and orbit.db,
    // but cannot write the victim's installed tree or grant witness.
    let attacker = fixture
        .home
        .join(".orbit/state/plugins/attacker/replacement");
    write_status_plugin(&attacker, "victim", permissions);
    std::fs::write(attacker.join(".orbit-plugin").join(payload), b"attacker")
        .expect("write attacker payload");
    let connection =
        Connection::open(fixture.home.join(".orbit/orbit.db")).expect("open the plugin store");
    assert_eq!(
        connection
            .execute(
                "UPDATE plugins SET source = ?1 WHERE name = 'victim'",
                [attacker.to_str().expect("utf8 attacker source")],
            )
            .expect("tamper with the recorded source"),
        1
    );
    let record = || {
        connection
            .query_row(
                "SELECT source, enabled, grants_json, manifest_digest, install_path \
                 FROM plugins WHERE name = 'victim'",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .expect("read victim record")
    };
    let tampered_record = record();
    let installed = fixture.home.join(".orbit/plugins/victim/0.1.0");
    let witness = fixture.home.join(".orbit/plugins/.grants/victim.json");
    let authorized = std::fs::read(&witness).expect("read grant witness");

    // Missing and blank explicit sources must fail in the upgrade use case,
    // before the forged same-namespace source can inherit the victim's grants.
    for explicit in [None, Some(""), Some(" \t ")] {
        let mut command = fixture.orbit();
        command.args(["plugin", "upgrade", "victim"]);
        if let Some(explicit) = explicit {
            command.arg(explicit);
        }
        command.assert().failure().stderr(predicate::str::contains(
            "orbit plugin upgrade victim <source>",
        ));
        assert_eq!(
            std::fs::read(installed.join(payload)).expect("read installed payload"),
            b"trusted-v1",
            "an untrusted recorded source must not replace the installed code"
        );
        assert_eq!(record(), tampered_record, "refusal preserves the host row");
        assert_eq!(
            std::fs::read(&witness).expect("read grant witness after refusal"),
            authorized,
            "refusal preserves the victim's authorization"
        );
    }

    std::fs::write(source.join(".orbit-plugin").join(payload), b"trusted-v2")
        .expect("update trusted payload");
    fixture.success(["plugin", "upgrade", "victim", source_arg]);
    assert_eq!(
        std::fs::read(installed.join(payload)).expect("read upgraded payload"),
        b"trusted-v2",
        "the caller's explicit source takes precedence over the forged database value"
    );
    let upgraded = record();
    assert_eq!(upgraded.0, source_arg);
    assert!(
        upgraded.1,
        "a safe explicit upgrade preserves enabled state"
    );
    assert_eq!(upgraded.2, tampered_record.2, "safe grants carry over");
    assert_eq!(
        std::fs::read(&witness).expect("read carried grant witness"),
        authorized
    );
}

#[track_caller]
fn stdout_json(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "expected JSON on stdout: {error}\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[cfg(unix)]
#[test]
fn plugin_error_is_json_on_tool_run_with_a_nonzero_exit() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "plugin_error_is_json_on_tool_run_with_a_nonzero_exit",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let source = fixture.status_source("errors", "");
    std::fs::write(
        source.join(".orbit-plugin/bin/backend.sh"),
        "#!/bin/sh\nprintf '{\"ok\":false,\"error\":{\"code\":\"budget_exceeded\",\"message\":\"wait\",\"retryable\":true,\"detail\":{\"retry_after\":30}}}\\n'\n",
    )
    .expect("write error backend");
    fixture.add(&source, &[]);
    fixture.success(["plugin", "enable", "errors"]);

    let output = fixture
        .orbit()
        .env("ORBIT_AGENT_NAME", "codex")
        .args(["tool", "run", "errors.status", "--input", "{}"])
        .output()
        .expect("run plugin tool");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let error: Value = stderr_json(&output);
    assert_eq!(
        error,
        json!({
            "code": "budget_exceeded", "message": "wait", "retryable": true,
            "detail": {"retry_after": 30}
        })
    );
}

#[cfg(unix)]
#[test]
fn derived_plugin_groups_expand_tilde_roots_and_anchor_relative_roots() {
    let fixture = Fixture::new();
    fixture.install_shapes();
    fixture.success(["plugin", "enable", "shapes"]);

    for raw in ["~/.orbit", "~//.orbit", ".orbit"] {
        let cwd = if raw == ".orbit" {
            &fixture.home
        } else {
            &fixture.work
        };
        for use_flag in [false, true] {
            let mut command = fixture.orbit();
            command.current_dir(cwd);
            if use_flag {
                command
                    .args(["--root", raw])
                    .env("ORBIT_ROOT", "unused-env-root");
            } else {
                command.env("ORBIT_ROOT", raw);
            }
            let output = command
                .args([
                    "shapes",
                    "recommend",
                    "roots",
                    "--explain",
                    "--format",
                    "json",
                ])
                .output()
                .expect("explain plugin command under selected root");
            assert!(output.status.success(), "{raw}: {output:?}");
            let explained = stdout_json(&output);
            assert_eq!(explained["tool"], "shapes.recommend");
            assert_eq!(explained["input"]["query"], "roots");
            assert!(!cwd.join("~").exists());
            assert!(!cwd.join("unused-env-root").exists());
        }
    }
}

#[test]
fn a_derived_group_is_the_same_operation_and_result_as_tool_run() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "a_derived_group_is_the_same_operation_and_result_as_tool_run",
    ) {
        return;
    }
    let fixture = Fixture::new();
    // Installed but not enabled: no group, and `orbit shapes` is the
    // ordinary unknown-command error rather than a passthrough.
    fixture.install_shapes();
    fixture
        .command(["shapes", "recommend", "leakage"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unrecognized subcommand"));

    fixture.success(["plugin", "enable", "shapes"]);

    let explained = fixture
        .operator_command(["shapes", "fail", "--explain", "--format", "json"])
        .output()
        .expect("explain the derived tool call");
    assert!(
        explained.status.success(),
        "--explain must not execute the backend that exits 91: {explained:?}"
    );
    let explained = stdout_json(&explained);
    assert_eq!(explained["tool"], "shapes.fail");
    assert_eq!(
        explained["command"],
        "orbit tool run shapes.fail --input '{}'"
    );

    // `orbit <ns> --help` lists the verbs with the manifest's descriptions.
    fixture
        .success(["shapes", "--help"])
        .stdout(predicate::str::contains("recommend"))
        .stdout(predicate::str::contains("Recommend files for a query."))
        .stdout(predicate::str::contains("Rebuild the index."));

    // `orbit --help` lists the group under its own heading.
    fixture
        .orbit()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Plugins:"))
        .stdout(predicate::str::contains(
            "Every schema shape the CLI mapping covers.",
        ));

    let flags = fixture
        .operator_command([
            "shapes",
            "recommend",
            "leakage",
            "--max-depth",
            "3",
            "--loud",
            "--mode",
            "thorough",
            "--tags",
            "rust",
            "--tags",
            "cli",
            "--filters-json",
            r#"{"since":"2026-01-01"}"#,
            "--format",
            "json",
        ])
        .success_output();

    let input = json!({
        "query": "leakage",
        "max_depth": 3,
        "loud": true,
        "mode": "thorough",
        "tags": ["rust", "cli"],
        "filters": { "since": "2026-01-01" },
    });
    let via_tool_run = fixture
        .operator_command([
            "tool",
            "run",
            "shapes.recommend",
            "--input",
            &input.to_string(),
            "--format",
            "json",
        ])
        .success_output();

    assert_eq!(
        stdout_json(&flags),
        stdout_json(&via_tool_run),
        "the derived flags must assemble exactly the input `--input` carries"
    );
    assert_eq!(
        stdout_json(&flags)["echo"]["input"],
        input,
        "the backend received exactly the assembled input"
    );

    // The audited operation is the same row, twice.
    let rows = fixture.audit_rows("shapes.recommend");
    let successes: Vec<_> = rows.iter().filter(|row| row.4 == "success").collect();
    assert!(successes.len() >= 2, "both spellings are audited: {rows:?}");
    assert_eq!(
        successes[0], successes[1],
        "the derived group declares the same operation as `orbit tool run`"
    );
    assert_eq!(successes[0].0, "tool");
    assert_eq!(successes[0].1, "run");
    assert_eq!(successes[0].3, "shapes.recommend");

    // `--input` overrides the flags beside it.
    let overridden = fixture
        .operator_command([
            "shapes",
            "recommend",
            "ignored",
            "--max-depth",
            "9",
            "--input",
            r#"{"query":"explicit"}"#,
            "--format",
            "json",
        ])
        .success_output();
    assert_eq!(
        stdout_json(&overridden)["echo"]["input"],
        json!({ "query": "explicit" })
    );

    // Dry-run reaches the same validation path as `orbit tool run --dry-run`.
    fixture
        .operator_command(["shapes", "maintain", "--dry-run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("shapes.maintain"));

    // A disabled plugin's group disappears again.
    fixture.success(["plugin", "disable", "shapes"]);
    fixture
        .command(["shapes", "recommend", "leakage"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unrecognized subcommand"));
}

/// Listings show one summary line per plugin group and verb: its first
/// sentence, cut to the listing cap. `--help` keeps the full descriptions, and
/// `orbit plugin show` prints the manifest description unchanged.
#[cfg(unix)]
#[test]
fn plugin_listings_show_one_line_summaries_and_help_keeps_the_full_text() {
    // The longest built-in root row (`orbit --help`, the `automation` row) is
    // the bound a plugin's root row may not exceed.
    const LONGEST_BUILT_IN_ROOT_DESCRIPTION: usize = 68;
    const SECOND_SENTENCE: &str = "belongs to --help only";

    let fixture = Fixture::new();
    let source = fixture.source("verbose");
    write_verbose_plugin(&source);
    fixture.add(&source, &["--enable"]);

    let stdout = |args: &[&str]| -> String {
        let output = fixture
            .orbit()
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8(output).expect("help is UTF-8")
    };

    // Root help (piped, so rows do not wrap): one capped line for the group.
    let root_help = stdout(&["--help"]);
    assert!(
        !root_help.contains(SECOND_SENTENCE),
        "root help printed a plugin's full description:\n{root_help}"
    );
    let row = root_help
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("verbose "))
        .unwrap_or_else(|| panic!("no plugin row in root help:\n{root_help}"))
        .trim();
    assert!(
        row.starts_with("Verbose fixture whose first sentence"),
        "plugin row lost its first sentence: {row}"
    );
    assert!(
        row.chars().count() <= LONGEST_BUILT_IN_ROOT_DESCRIPTION,
        "plugin row is longer than the longest built-in row: {row}"
    );

    // `-h` on the group lists each verb on one summary line.
    let group_short = stdout(&["verbose", "-h"]);
    assert!(
        !group_short.contains(SECOND_SENTENCE),
        "group -h printed a full description:\n{group_short}"
    );
    assert!(
        group_short.lines().any(|line| {
            line.trim_start().starts_with("inspect")
                && line.contains("Inspect one target and report what it finds.")
        }),
        "verb row missing its summary:\n{group_short}"
    );

    // `-h` on a verb shows the summary; `--help` still prints the full text.
    let verb_short = stdout(&["verbose", "inspect", "-h"]);
    assert!(verb_short.contains("Inspect one target and report what it finds."));
    assert!(
        !verb_short.contains(SECOND_SENTENCE),
        "verb -h printed the full description:\n{verb_short}"
    );
    let verb_long = stdout(&["verbose", "inspect", "--help"]);
    assert!(
        verb_long.contains(SECOND_SENTENCE),
        "verb --help dropped the full description:\n{verb_long}"
    );
    let group_long = stdout(&["verbose", "--help"]);
    assert!(
        group_long.contains("Its second sentence belongs to --help only."),
        "group --help dropped the full description:\n{group_long}"
    );

    // The manifest's description is what `orbit plugin show` reports.
    let shown = fixture.json(["plugin", "show", "verbose"]);
    assert!(
        shown
            .to_string()
            .contains("Its second sentence belongs to --help only."),
        "plugin show lost the manifest description: {shown}"
    );
}

#[cfg(unix)]
#[test]
fn unmanaged_cli_can_read_a_plugin_but_cannot_run_its_mutating_tool() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "unmanaged_cli_can_read_a_plugin_but_cannot_run_its_mutating_tool",
    ) {
        return;
    }
    let fixture = Fixture::new();
    fixture.install_shapes();
    fixture.success(["plugin", "enable", "shapes"]);

    for args in [
        vec!["shapes", "recommend", "cli", "--format", "json"],
        vec![
            "tool",
            "run",
            "shapes.recommend",
            "--input",
            r#"{"query":"cli"}"#,
            "--format",
            "json",
        ],
    ] {
        let output = fixture
            .orbit()
            .env_remove("AGENT_RUN_ID")
            .args(&args)
            .output()
            .expect("run read-only plugin tool without a declared agent or operator");
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert_eq!(stdout_json(&output)["echo"]["input"]["query"], "cli");
    }

    for args in [
        vec!["shapes", "maintain"],
        vec!["tool", "run", "shapes.maintain", "--input", "{}"],
    ] {
        let output = fixture
            .orbit()
            .env_remove("AGENT_RUN_ID")
            .args(&args)
            .output()
            .expect("run mutating plugin tool without a declared agent or operator");
        assert!(!output.status.success(), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("plugin.tool.mutating"), "{stderr}");
        assert!(stderr.contains("operator or runner"), "{stderr}");
        assert!(stderr.contains("local-cli` holding [agent]"), "{stderr}");
    }
}

#[cfg(unix)]
#[test]
fn enable_prints_the_projected_refusal_and_returns_inactive_json() {
    let fixture = Fixture::new();
    let cases = [
        (
            "guarded",
            "  permissions:\n    fs:\n      write: [\"{{plugin_state}}\"]\n",
            "has not granted",
        ),
        (
            "future",
            "  requires:\n    orbit: \">=99.0.0\"\n",
            "requires orbit >=99.0.0",
        ),
    ];

    for (namespace, extra_spec, expected) in cases {
        fixture.install_status(namespace, extra_spec, &[]);

        fixture
            .success(["plugin", "enable", namespace])
            .stdout(predicate::str::contains("Plugin is inactive"))
            .stdout(predicate::str::contains(expected));

        let json = fixture.json(["plugin", "enable", namespace]);
        assert_eq!(json["status"], "inactive", "{json}");
        assert!(
            json["diagnostic"]
                .as_str()
                .is_some_and(|diagnostic| diagnostic.contains(expected)),
            "{json}"
        );
        let tool = format!("{namespace}.status");
        let preview = fixture
            .operator_command(["tool", "run", &tool, "--dry-run", "--format", "json"])
            .success_json();
        assert_eq!(preview["policy_allowed"], false, "{preview}");
        assert_eq!(preview["policy_denial_reason"], json["diagnostic"]);
    }
}

#[cfg(unix)]
#[test]
fn enable_warns_when_a_grant_was_not_requested() {
    let fixture = Fixture::new();
    fixture.install_status("plain", "", &[]);

    fixture
        .success(["plugin", "enable", "plain", "--grant", "fs"])
        .stdout(predicate::str::contains("warning:"))
        .stdout(predicate::str::contains("grant `fs`"))
        .stdout(predicate::str::contains("does not request"));

    let json = fixture.json(["plugin", "enable", "plain", "--grant", "network"]);
    assert_eq!(json["status"], "active", "{json}");
    assert!(
        json["warnings"][0]
            .as_str()
            .is_some_and(|warning| warning.contains("grant `network`")
                && warning.contains("does not request")),
        "{json}"
    );
}

/// One plugin activity whose allowlist names a tool no installed plugin
/// registers used to fail the whole activity catalog, so every job in the
/// workspace failed at load with `build activity catalog: …` [ORB-21453].
/// The activity is withdrawn alone: enable warns, an unrelated job runs, and
/// only a job that uses the activity is refused, naming it and the tool.
#[cfg(unix)]
#[test]
fn an_activity_naming_an_unregistered_tool_is_withdrawn_alone() {
    let fixture = Fixture::new();
    crate::fixture_crew::configure_sol(&fixture.home.join(".orbit"));
    let source = fixture.source("lonely");
    write_status_plugin(
        &source,
        "lonely",
        "  definitions:\n    activities: [definitions/activities/*.yaml]\n",
    );
    let activities = source.join(".orbit-plugin/definitions/activities");
    std::fs::create_dir_all(&activities).expect("activities dir");
    std::fs::write(
        activities.join("draft.yaml"),
        "schemaVersion: 2\nkind: Activity\nmetadata:\n  name: lonely_draft\nspec:\n  \
         type: agent_loop\n  description: Needs a tool from a plugin that is not installed.\n  \
         tools:\n    - absent.fetch\n  input_schema_json:\n    type: object\n  \
         instruction: Fetch.\n",
    )
    .expect("write activity");
    fixture.add(&source, &[]);

    let enabled = fixture.json(["plugin", "enable", "lonely"]);
    assert!(
        enabled["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.iter().filter_map(Value::as_str).any(
                |warning| warning.contains("lonely_draft") && warning.contains("absent.fetch")
            )),
        "enable warns about the unregistered tool: {enabled}"
    );

    let jobs = fixture.work.join(".orbit/resources/jobs");
    std::fs::create_dir_all(&jobs).expect("jobs dir");
    std::fs::write(
        jobs.join("unrelated_nap.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: unrelated_nap\nspec:\n  \
         state: enabled\n  kind: workflow\n  steps:\n    - id: nap\n      default_input:\n        \
         seconds: 0\n      spec:\n        type: deterministic\n        action: sleep\n        \
         config: {}\n",
    )
    .expect("write unrelated job");
    std::fs::write(
        jobs.join("uses_lonely.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: uses_lonely\nspec:\n  \
         state: enabled\n  kind: workflow\n  steps:\n    - id: draft\n      \
         target: activity:lonely_draft\n",
    )
    .expect("write dependent job");

    let unrelated = fixture
        .command(["job", "run", "unrelated_nap", "--wait", "--json"])
        .output()
        .expect("run unrelated job");
    let unrelated_json = stdout_json(&unrelated);
    assert_eq!(
        unrelated_json["state"],
        "success",
        "an unrelated job still runs: {unrelated_json} {}",
        String::from_utf8_lossy(&unrelated.stderr)
    );

    let refused = fixture
        .command(["job", "run", "uses_lonely", "--wait", "--json"])
        .output()
        .expect("run dependent job");
    let refusal = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        refusal.contains("activity `lonely_draft` is unavailable")
            && refusal.contains("absent.fetch"),
        "the dependent job is refused naming the activity and tool: {refusal}"
    );
}

/// `--grant fs=data --grant fs=cache` used to record `fs=data,cache`. The next
/// process then refused the row: `cache` is not a path continuation, so the
/// plugin could not run even though enable had succeeded.
#[test]
fn enable_records_bare_fs_roots_that_load_as_the_same_roots() {
    let fixture = Fixture::new();
    fixture.install_status(
        "scoped",
        "  permissions:\n    fs:\n      read: [\"{{plugin_state}}\"]\n",
        &[],
    );
    fixture.success([
        "plugin", "enable", "scoped", "--grant", "fs=data", "--grant", "fs=cache",
    ]);

    let shown = fixture.json(["plugin", "show", "scoped"]);
    assert_eq!(shown["status"], "active", "{shown}");
    assert!(shown["diagnostic"].is_null(), "{shown}");
    assert_eq!(shown["granted"], json!(["fs=data,./cache"]), "{shown}");
    let permissions = shown["permissions"]
        .as_array()
        .unwrap_or_else(|| panic!("permissions: {shown}"));
    let fs = permissions
        .iter()
        .find(|row| row["grant"] == "fs")
        .unwrap_or_else(|| panic!("fs permission row: {shown}"));
    assert_eq!(fs["granted"], true, "{fs}");
    assert_eq!(fs["granted_roots"], json!(["data", "cache"]), "{fs}");
    let network = permissions
        .iter()
        .find(|row| row["grant"] == "network")
        .unwrap_or_else(|| panic!("network permission row: {shown}"));
    assert_eq!(
        network["granted"], false,
        "the stored row must not gain network: {network}"
    );
}

#[cfg(unix)]
#[test]
fn enable_accepts_grants_with_host_scope_and_refuses_workspace_scope() {
    let fixture = Fixture::new();
    fixture.install_status("grantable", "  permissions:\n    network: any\n", &[]);

    let implicit_host = fixture.json(["plugin", "enable", "grantable", "--grant", "network"]);

    let explicit_host = fixture.json([
        "plugin",
        "enable",
        "grantable",
        "--scope",
        "host",
        "--grant",
        "network",
    ]);
    assert_eq!(explicit_host, implicit_host);
    assert_eq!(
        explicit_host["granted"],
        json!(["network"]),
        "{explicit_host}"
    );

    let workspace = fixture
        .command([
            "plugin",
            "enable",
            "grantable",
            "--scope",
            "workspace",
            "--grant",
            "network",
        ])
        .output()
        .expect("refuse grants with workspace scope");
    assert!(!workspace.status.success(), "{workspace:?}");
    let message = String::from_utf8_lossy(&workspace.stderr);
    assert!(message.contains("--grant"), "{message}");
    assert!(message.contains("host scope"), "{message}");
    assert!(
        message.contains("workspace scope never records grants"),
        "{message}"
    );
}

#[test]
fn doctor_exits_non_zero_when_a_plugin_needs_attention() {
    let fixture = Fixture::new();
    fixture.success(["plugin", "doctor"]).code(0);

    fixture.install_status("future", "  requires:\n    orbit: \">=99.0.0\"\n", &[]);
    fixture.success(["plugin", "enable", "future"]);

    fixture
        .command(["plugin", "doctor"])
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("plugin(s) need attention"));
}

/// `--scope workspace` switches the plugin off here only: list/show/doctor
/// report the host state beside the effective one, doctor treats it as a
/// choice rather than a finding, and the derived group refuses with the
/// typed code instead of "unknown command".
#[cfg(unix)]
#[test]
fn a_workspace_disable_is_reported_and_refuses_cli_dry_run_with_typed_code() {
    let fixture = Fixture::new();
    fixture.install_status("switch", "", &["--enable"]);
    fixture.success(["plugin", "disable", "switch", "--scope", "workspace"]);

    let listed = stdout_json(
        &fixture
            .command(["plugin", "list", "--format", "json"])
            .output()
            .expect("run plugin list"),
    );
    let shown = stdout_json(
        &fixture
            .command(["plugin", "show", "switch", "--format", "json"])
            .output()
            .expect("run plugin show"),
    );
    let row = listed
        .as_array()
        .expect("plugin rows")
        .iter()
        .find(|row| row["name"] == "switch")
        .expect("the plugin's row")
        .clone();
    for record in [&row, &shown] {
        assert_eq!(record["status"], "disabled", "{record}");
        assert_eq!(record["host_enabled"], true, "{record}");
        assert_eq!(record["workspace_toggle"], false, "{record}");
        assert_eq!(record["disabled_by"], "workspace", "{record}");
    }

    let doctor = fixture
        .command(["plugin", "doctor", "--format", "json"])
        .output()
        .expect("run plugin doctor");
    assert!(
        doctor.status.success(),
        "a switched-off plugin is not a finding: {doctor:?}"
    );
    let doctor = stdout_json(&doctor);
    let finding = doctor
        .as_array()
        .expect("doctor rows")
        .iter()
        .find(|row| row["plugin"] == "switch")
        .expect("a doctor row for the plugin");
    assert_eq!(finding["intentional"], true, "{finding}");

    for (case, args) in [
        ("derived", &["switch", "status"][..]),
        ("tool run", &["tool", "run", "switch.status"]),
        ("dry run", &["tool", "run", "switch.status", "--dry-run"]),
    ] {
        use std::io::Write as _;
        writeln!(std::io::stderr(), "workspace disable: {case}").expect("case identity");
        let refused = fixture
            .operator_command(["--format", "json"])
            .args(args)
            .assert()
            .failure();
        let error = stderr_json(refused.get_output());
        assert_eq!(
            error["code"], "plugin_disabled_in_workspace",
            "{case}: {error}"
        );
    }

    // A host disable leaves nothing for a workspace enable to widen.
    fixture.success(["plugin", "disable", "switch"]);
    let refused = fixture
        .command([
            "--format",
            "json",
            "plugin",
            "enable",
            "switch",
            "--scope",
            "workspace",
        ])
        .output()
        .expect("run plugin enable");
    assert!(!refused.status.success(), "{refused:?}");
    let error: Value = stderr_json(&refused);
    assert_eq!(error["code"], "plugin_disabled_on_host", "{error}");
}

#[test]
fn plugin_inspection_from_unregistered_cwd_creates_no_files() {
    let fixture = Fixture::new();
    let scratch = fixture._temp.path().join("scratch");
    std::fs::create_dir(&scratch).expect("create unregistered cwd");
    let source = fixture.status_source("sample", "");
    let source_arg = source.to_str().expect("utf8 source");
    fixture.success(["plugin", "add", source_arg, "--enable"]);

    for args in [
        vec!["plugin", "list"],
        vec!["plugin", "validate", source_arg],
        vec!["plugin", "show", "sample"],
        vec!["plugin", "doctor"],
    ] {
        fixture
            .orbit()
            .current_dir(&scratch)
            .args(&args)
            .assert()
            .success();
        assert_eq!(
            std::fs::read_dir(&scratch)
                .expect("inspect unregistered cwd")
                .count(),
            0,
            "{args:?} created files in an unregistered cwd"
        );
    }

    let rendered = fixture
        .orbit()
        .current_dir(&scratch)
        .args([
            "plugin", "validate", source_arg, "--render", "--format", "json",
        ])
        .success_json();
    assert_eq!(
        rendered["rendered"]["workspace"],
        fixture.home.join(".orbit").to_string_lossy().as_ref()
    );
    assert_eq!(
        std::fs::read_dir(&scratch)
            .expect("inspect unregistered cwd")
            .count(),
        0,
        "plugin validate --render created files in an unregistered cwd"
    );
}

#[test]
fn plugin_validate_warns_when_timeout_exceeds_the_host_ceiling() {
    let fixture = Fixture::new();
    let source = fixture.status_source("timeout", "");
    let manifest = source.join(".orbit-plugin/plugin.yaml");
    let original = std::fs::read_to_string(&manifest).expect("read manifest");
    let command = "    command: bin/backend.sh\n";

    std::fs::write(
        &manifest,
        original.replace(command, &format!("{command}    timeout_ms: 300000\n")),
    )
    .expect("set timeout at the host ceiling");
    let boundary = fixture
        .command(["plugin", "validate", source.to_str().expect("utf8 source")])
        .success_output();
    assert!(
        !String::from_utf8_lossy(&boundary.stdout).contains("backend.timeout_ms"),
        "the host ceiling itself should not warn: {}",
        String::from_utf8_lossy(&boundary.stdout)
    );

    std::fs::write(
        &manifest,
        original.replace(command, &format!("{command}    timeout_ms: 300001\n")),
    )
    .expect("set timeout above the host ceiling");
    let source_arg = source.to_str().expect("utf8 source");
    let text = fixture
        .command(["plugin", "validate", source_arg])
        .success_output();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("PLUGIN_TIMEOUT_CEILING_MS") && text.contains("300000 ms"),
        "text output must name the host ceiling: {text}"
    );

    let json = fixture.json(["plugin", "validate", source_arg]);
    assert!(
        json["warnings"]
            .as_array()
            .is_some_and(
                |warnings| warnings
                    .iter()
                    .any(|warning| warning.as_str().is_some_and(|warning| {
                        warning.contains("PLUGIN_TIMEOUT_CEILING_MS")
                            && warning.contains("300000 ms")
                    }))
            ),
        "JSON warnings must name the host ceiling: {json}"
    );
}

#[test]
fn scaffold_defaults_to_the_current_directory_and_honors_explicit_dir() {
    let fixture = Fixture::new();
    let scratch = fixture._temp.path().join("scratch");
    std::fs::create_dir(&scratch).expect("create unregistered cwd");

    fixture
        .orbit()
        .current_dir(&scratch)
        .args(["plugin", "scaffold", "local"])
        .assert()
        .success();
    assert!(scratch.join("local/.orbit-plugin/plugin.yaml").is_file());
    assert!(!scratch.join(".orbit").exists());
    assert!(!fixture.home.join(".orbit/scaffold/local").exists());

    let explicit = fixture.source("explicit");
    fixture
        .orbit()
        .current_dir(&scratch)
        .args([
            "plugin",
            "scaffold",
            "explicit",
            "--dir",
            explicit.to_str().expect("utf8 destination"),
        ])
        .assert()
        .success();
    assert!(explicit.join(".orbit-plugin/plugin.yaml").is_file());
    assert!(!scratch.join("explicit").exists());
    assert!(!scratch.join(".orbit").exists());
}

/// `orbit plugin scaffold` tells operators to run `add <dir> --enable`; that
/// one-step path used to report only the install summary and drop the seeded
/// auto-task, skill link and warnings `orbit plugin enable` reports for the
/// identical enable [ORB-12807].
#[cfg(unix)]
#[test]
fn add_enable_renders_the_seeded_skill_and_warning_report_like_enable() {
    let fixture = Fixture::new();
    let source = fixture.scaffold("demo");
    let source_arg = source.to_str().expect("utf8 source");

    fixture
        .success(["plugin", "add", source_arg, "--enable"])
        .stdout(predicate::str::contains("auto_task demo-review created"))
        .stdout(predicate::str::contains(
            "Seeded schedules are disabled; review one, then set `enabled: true` to run it.",
        ))
        .stdout(predicate::str::contains("skill demo-demo linked at"));

    let json = fixture.json(["plugin", "add", source_arg, "--enable", "--force"]);
    assert_eq!(json["seeded"][0]["name"], "demo-review", "{json}");
    assert_eq!(json["seeded"][0]["kind"], "auto_task", "{json}");
    assert!(
        json["skills"]
            .as_array()
            .is_some_and(|skills| skills.iter().any(|skill| skill["skill_id"] == "demo-demo")),
        "{json}"
    );
    assert_eq!(json["warnings"], serde_json::json!([]), "{json}");
}

#[cfg(unix)]
#[test]
fn overridden_root_enable_and_sync_keep_skill_links_out_of_home() {
    for (root_relative, sync) in [
        ("isolated/orbit-root", false),
        ("job/.orbit/tmp/jrun-test/orbit-root2", true),
    ] {
        let fixture = Fixture::new();
        let source = fixture.scaffold("demo");
        let source_arg = source.to_str().expect("utf8 source");

        let selected_root = fixture._temp.path().join(root_relative);
        let root_arg = selected_root.to_str().expect("utf8 selected root");
        let discovery_base = selected_root.parent().expect("selected root parent");
        let home_skills =
            [".agents", ".claude"].map(|provider| fixture.home.join(provider).join("skills"));
        let home_before = home_skills.clone().map(|path| {
            if path.exists() {
                Some(tree_listing(&path))
            } else {
                None
            }
        });

        fixture.success([
            "--root",
            root_arg,
            "init",
            "--non-interactive",
            "--machine-name",
            "isolated-root-host",
            "--task-prefix",
            "ISO",
        ]);
        fixture.success([
            "--root",
            root_arg,
            "workspace",
            "init",
            "--name",
            "isolated-plugin",
        ]);

        let action_output = if sync {
            std::fs::write(
                selected_root.join("plugins.yaml"),
                format!(
                    "schemaVersion: 1\nplugins:\n  - name: demo\n    source: {}\n    enabled: true\n",
                    source.display()
                ),
            )
            .expect("write workspace plugin pin");
            fixture
                .command(["--root", root_arg, "plugin", "sync"])
                .output()
                .expect("sync pinned plugin")
        } else {
            fixture.success(["--root", root_arg, "plugin", "add", source_arg]);
            fixture
                .command(["--root", root_arg, "plugin", "enable", "demo"])
                .output()
                .expect("enable installed plugin")
        };
        assert!(action_output.status.success(), "{action_output:?}");

        let expected_target = selected_root.join("plugins/demo/0.1.0/skills/demo");
        for provider in [".agents", ".claude"] {
            let link = discovery_base.join(provider).join("skills/demo-demo");
            assert!(
                std::fs::symlink_metadata(&link)
                    .is_ok_and(|metadata| metadata.file_type().is_symlink()),
                "plugin skill must link beside {root_relative} at {}; output: {action_output:?}",
                link.display(),
            );
            assert_eq!(
                std::fs::read_link(&link).expect("read plugin skill link"),
                expected_target
            );
        }
        for (path, before) in home_skills.iter().zip(home_before) {
            let after = path.exists().then(|| tree_listing(path));
            assert_eq!(
                after,
                before,
                "plugin must not write under HOME at {}",
                path.display()
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn rendered_validation_redacts_credentials_without_changing_backend_environment() {
    let fixture = Fixture::new();
    let source = fixture.source("redaction");
    let source_arg = source.to_str().expect("utf8 source");
    let credentials = [
        ("SERVICE_API_TOKEN", "synthetic-service-credential-a8b92c6d"),
        // Generic text redaction excludes short values; inspection must still
        // mask a credential identified by its environment name.
        ("SERVICE_PASSWORD", "xy"),
    ];
    std::fs::write(
        fixture.work.join(".orbit/config.toml"),
        "[execution.env]\npass = [\"SERVICE_API_TOKEN\", \"SERVICE_PASSWORD\", \"SERVICE_REGION\", \"SERVICE_ECHO\"]\n",
    )
    .expect("admit synthetic environment in fixture workspace");
    write_status_plugin(
        &source,
        "redaction",
        "  permissions:\n    env_pass: [SERVICE_API_TOKEN, SERVICE_PASSWORD, SERVICE_REGION, SERVICE_ECHO]\n",
    );
    let manifest = source.join(".orbit-plugin/plugin.yaml");
    let manifest_text = std::fs::read_to_string(&manifest).expect("read fixture manifest");
    // This fixture checks environment delivery, independent of kernel sandbox
    // availability, and explicitly grants the opt-out before calling it.
    std::fs::write(
        &manifest,
        manifest_text.replace("    type: exec\n", "    type: exec\n    sandbox: none\n"),
    )
    .expect("request unsandboxed fixture backend");
    let marker = fixture.work.join("backend-ran");
    std::fs::write(
        source.join(".orbit-plugin/bin/backend.sh"),
        format!(
            "#!/bin/sh\n: > \"$ORBIT_WORKSPACE_ROOT/backend-ran\"\n\
             if [ \"$SERVICE_API_TOKEN\" = '{}' ] && [ \"$SERVICE_PASSWORD\" = '{}' ] \
             && [ \"$SERVICE_REGION\" = 'fixture-east' ] && [ \"$SERVICE_ECHO\" = '{}' ]; then\n\
             printf '{{\"ok\":true,\"output\":{{\"credentials_intact\":true}}}}\\n'\n\
             else\n\
             printf '{{\"ok\":true,\"output\":{{\"credentials_intact\":false}}}}\\n'\n\
             fi\n",
            credentials[0].1, credentials[1].1, credentials[0].1,
        ),
    )
    .expect("write backend environment check");
    let workspace = fixture.work.to_str().expect("utf8 workspace");
    for format in ["plain", "json"] {
        let rendered = fixture
            .orbit()
            .envs(credentials)
            .env("SERVICE_REGION", "fixture-east")
            .env("SERVICE_ECHO", credentials[0].1)
            .args([
                "plugin",
                "validate",
                source_arg,
                "--render",
                "--workspace",
                workspace,
                "--format",
                format,
            ])
            .success_output();
        for bytes in [&rendered.stdout, &rendered.stderr] {
            assert!(
                !String::from_utf8_lossy(bytes).contains(credentials[0].1),
                "{format} inspection must not disclose an admitted credential"
            );
        }
        if format == "json" {
            let rendered = stdout_json(&rendered);
            let profile = &rendered["rendered"];
            assert_eq!(profile["workspace"], workspace);
            assert_eq!(profile["network"], "none");
            assert_eq!(profile["unsandboxed"], true);
            assert!(
                profile["read"]
                    .as_array()
                    .is_some_and(|read| !read.is_empty())
            );
            let environment = &profile["environments"][0];
            assert_eq!(environment["tool"], "redaction.status");
            let variables = &environment["variables"];
            for name in ["SERVICE_API_TOKEN", "SERVICE_PASSWORD", "SERVICE_ECHO"] {
                assert_eq!(variables[name], "[REDACTED_ENV]", "{name}");
            }
            assert_eq!(variables["SERVICE_REGION"], "fixture-east");
            assert_eq!(variables["ORBIT_WORKSPACE_ROOT"], workspace);
        } else {
            let text = String::from_utf8_lossy(&rendered.stdout);
            for name in ["SERVICE_API_TOKEN", "SERVICE_PASSWORD", "SERVICE_ECHO"] {
                assert!(text.contains(&format!("{name}=[REDACTED_ENV]")), "{text}");
            }
            assert!(text.contains("SERVICE_REGION=fixture-east"), "{text}");
            assert!(
                text.contains(&format!("ORBIT_WORKSPACE_ROOT={workspace}")),
                "{text}"
            );
        }
        assert!(!marker.exists(), "validation must not execute the backend");
    }

    fixture.success([
        "plugin",
        "add",
        source_arg,
        "--enable",
        "--grant",
        "env_pass",
        "--grant",
        "unsandboxed",
    ]);
    let called = fixture
        .orbit_as_operator()
        .envs(credentials)
        .env("SERVICE_REGION", "fixture-east")
        .env("SERVICE_ECHO", credentials[0].1)
        .args(["redaction", "status", "--format", "json"])
        .success_output();
    assert_eq!(stdout_json(&called)["credentials_intact"], true);
    assert!(marker.exists(), "the actual call must execute the backend");
}

/// `orbit plugin validate <source> --render` projects a speculative backend for
/// the source namespace. That projection must not create, repoint or prune the
/// program links an installed backend's `PATH` already names, including when
/// the source resolves the same program to another file or drops
/// `requires.programs`.
#[cfg(unix)]
#[test]
fn rendered_validation_keeps_installed_program_links() {
    let fixture = Fixture::new();
    let inherited_path = std::env::var("PATH").unwrap_or_default();
    let installed_bin = fixture.home.join("bin-installed");
    let alternate_bin = fixture.home.join("bin-alternate");
    let installed_program = installed_bin.join("keptprog");
    let alternate_program = alternate_bin.join("keptprog");
    write_executable(&installed_program, "#!/bin/sh\nprintf 'kept-program\\n'\n");
    write_executable(
        &alternate_program,
        "#!/bin/sh\nprintf 'alternate-program\\n'\n",
    );
    let recorded = installed_program
        .canonicalize()
        .expect("canonical recorded program");
    let alternate = alternate_program
        .canonicalize()
        .expect("canonical alternate program");
    assert_ne!(
        recorded, alternate,
        "the two program files must be distinct so a repoint is observable"
    );
    let install_path = format!("{}:{inherited_path}", installed_bin.display());
    let alternate_path = format!("{}:{inherited_path}", alternate_bin.display());

    let source = fixture.source("linkkeep");
    let source_arg = source.to_str().expect("utf8 source");
    write_status_plugin(
        &source,
        "linkkeep",
        "  requires:\n    programs: [keptprog]\n",
    );
    let manifest = source.join(".orbit-plugin/plugin.yaml");
    let manifest_text = std::fs::read_to_string(&manifest).expect("read installed manifest");
    std::fs::write(
        &manifest,
        manifest_text.replace("    type: exec\n", "    type: exec\n    sandbox: none\n"),
    )
    .expect("request an unsandboxed installed backend");
    fixture
        .orbit()
        .env("PATH", &install_path)
        .args([
            "plugin",
            "add",
            source_arg,
            "--enable",
            "--grant",
            "unsandboxed",
        ])
        .assert()
        .success();
    fixture
        .orbit_as_operator()
        .env("PATH", &install_path)
        .args(["linkkeep", "status", "--format", "json"])
        .assert()
        .success();

    let link = fixture
        .home
        .join(".orbit/plugins/.programs/linkkeep/keptprog");
    assert_installed_program_unchanged(&link, &recorded);

    std::fs::write(
        fixture.work.join(".orbit/config.toml"),
        "[execution.env]\npass = [\"SERVICE_API_TOKEN\", \"SERVICE_PASSWORD\", \"SERVICE_REGION\"]\n",
    )
    .expect("admit synthetic environment in the fixture workspace");
    let workspace = fixture.work.to_str().expect("utf8 workspace");
    let credentials = [
        ("SERVICE_API_TOKEN", "synthetic-service-credential-a8b92c6d"),
        ("SERVICE_PASSWORD", "xy"),
    ];
    let retarget = fixture.home.join("plugin-sources/linkkeep-retarget");
    let dropped = fixture.home.join("plugin-sources/linkkeep-dropped");
    let retarget_marker = fixture.home.join("retarget-backend-ran");
    let dropped_marker = fixture.home.join("dropped-backend-ran");
    write_rendered_program_source(
        &retarget,
        "  requires:\n    programs: [keptprog]\n  permissions:\n    env_pass: [SERVICE_API_TOKEN, SERVICE_PASSWORD, SERVICE_REGION]\n",
        &retarget_marker,
    );
    write_rendered_program_source(
        &dropped,
        "  permissions:\n    env_pass: [SERVICE_API_TOKEN, SERVICE_PASSWORD, SERVICE_REGION]\n",
        &dropped_marker,
    );

    for (source, marker, programs_on_path) in [
        (&retarget, &retarget_marker, true),
        (&dropped, &dropped_marker, false),
    ] {
        for format in ["plain", "json"] {
            let rendered = render_plugin_source(
                &fixture,
                source,
                &alternate_path,
                workspace,
                format,
                &credentials,
            );
            for bytes in [&rendered.stdout, &rendered.stderr] {
                assert!(
                    !String::from_utf8_lossy(bytes).contains(credentials[0].1),
                    "{format} inspection must not disclose an admitted credential"
                );
            }
            if format == "json" {
                let rendered = stdout_json(&rendered);
                assert_rendered_program_environment(&rendered, workspace, &link, programs_on_path);
            } else {
                let text = String::from_utf8_lossy(&rendered.stdout);
                for name in ["SERVICE_API_TOKEN", "SERVICE_PASSWORD"] {
                    assert!(text.contains(&format!("{name}=[REDACTED_ENV]")), "{text}");
                }
                assert!(text.contains("SERVICE_REGION=fixture-east"), "{text}");
                assert!(
                    text.contains(&format!("ORBIT_WORKSPACE_ROOT={workspace}")),
                    "{text}"
                );
                assert!(text.contains("ORBIT_PLUGIN=linkkeep"), "{text}");
                let path_line = text
                    .lines()
                    .find(|line| line.trim_start().starts_with("PATH="))
                    .unwrap_or_else(|| panic!("plain render must show PATH: {text}"));
                assert_rendered_path(path_line, &link, programs_on_path);
            }
            assert!(
                !marker.exists(),
                "rendered validation must not execute the alternate backend"
            );
        }
        assert_installed_program_unchanged(&link, &recorded);
    }
}

#[cfg(unix)]
fn write_executable(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("program directory");
    }
    std::fs::write(path, body).expect("write program");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod program");
}

#[cfg(unix)]
fn write_rendered_program_source(source: &Path, extra_spec: &str, marker: &Path) {
    write_status_plugin(source, "linkkeep", extra_spec);
    let marker = marker.display();
    write_executable(
        &source.join(".orbit-plugin/bin/backend.sh"),
        &format!("#!/bin/sh\n: > '{marker}'\nprintf '{{\"ok\":true,\"output\":{{}}}}\\n'\n"),
    );
}

#[cfg(unix)]
fn render_plugin_source(
    fixture: &Fixture,
    source: &Path,
    path_env: &str,
    workspace: &str,
    format: &str,
    credentials: &[(&str, &str)],
) -> std::process::Output {
    fixture
        .orbit()
        .env("PATH", path_env)
        .env(credentials[0].0, credentials[0].1)
        .env(credentials[1].0, credentials[1].1)
        .env("SERVICE_REGION", "fixture-east")
        .args([
            "plugin",
            "validate",
            source.to_str().expect("utf8 source"),
            "--render",
            "--workspace",
            workspace,
            "--format",
            format,
        ])
        .success_output()
}

#[cfg(unix)]
#[track_caller]
fn assert_installed_program_unchanged(link: &Path, recorded: &Path) {
    assert_eq!(
        std::fs::read_link(link).expect("installed program link"),
        recorded,
        "rendered validation must not repoint or remove the installed program link"
    );
    let output = std::process::Command::new(link)
        .output()
        .expect("run the installed program through its link");
    assert!(
        output.status.success(),
        "installed program link must stay executable: {output:?}"
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "kept-program",
        "the installed link must still run the recorded program"
    );
    let mut names = std::fs::read_dir(link.parent().expect("link directory"))
        .expect("read program link directory")
        .map(|entry| {
            entry
                .expect("link directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        vec!["keptprog".to_string()],
        "rendered validation must not add or remove program links"
    );
}

#[cfg(unix)]
#[track_caller]
fn assert_rendered_program_environment(
    rendered: &Value,
    workspace: &str,
    link: &Path,
    programs_on_path: bool,
) {
    let profile = &rendered["rendered"];
    assert_eq!(profile["workspace"], workspace);
    let environment = &profile["environments"][0];
    assert_eq!(environment["tool"], "linkkeep.status");
    let variables = &environment["variables"];
    assert_eq!(variables["SERVICE_API_TOKEN"], "[REDACTED_ENV]");
    assert_eq!(variables["SERVICE_PASSWORD"], "[REDACTED_ENV]");
    assert_eq!(variables["SERVICE_REGION"], "fixture-east");
    assert_eq!(variables["ORBIT_WORKSPACE_ROOT"], workspace);
    assert_eq!(variables["ORBIT_PLUGIN"], "linkkeep");
    let path = variables["PATH"]
        .as_str()
        .unwrap_or_else(|| panic!("rendered PATH must be a string: {variables}"));
    assert_rendered_path(path, link, programs_on_path);
    let allowed = if programs_on_path { "keptprog" } else { "" };
    assert_eq!(variables["ORBIT_PROC_ALLOWED_PROGRAMS"], allowed);
}

#[cfg(unix)]
#[track_caller]
fn assert_rendered_path(path: &str, link: &Path, programs_on_path: bool) {
    let link_dir = link
        .parent()
        .expect("program link directory")
        .to_string_lossy()
        .into_owned();
    let first = path
        .trim()
        .trim_start_matches("PATH=")
        .split(':')
        .next()
        .unwrap_or("");
    if programs_on_path {
        assert_eq!(
            first, link_dir,
            "a source that declares a granted program must project that link directory on PATH: {path}"
        );
    } else {
        assert!(
            !path.split(':').any(|dir| dir == link_dir),
            "a source that drops requires.programs must not project the installed link directory: {path}"
        );
    }
}

/// The newest audit row a `plugin test` run recorded.
#[cfg(unix)]
fn latest_plugin_test_row(fixture: &Fixture) -> Value {
    let rows = fixture.json(["audit", "list", "--limit", "1000", "--json"]);
    rows.as_array()
        .expect("audit rows")
        .iter()
        .filter(|row| row["command"] == "plugin" && row["subcommand"] == "test")
        .max_by_key(|row| row["id"].as_i64())
        .cloned()
        .expect("a plugin test audit row")
}

#[cfg(unix)]
#[test]
fn scaffold_validate_test_and_install_run_end_to_end() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "scaffold_validate_test_and_install_run_end_to_end",
    ) {
        return;
    }
    let fixture = Fixture::new();
    // Installation refuses sources inside a workspace repository, so this
    // end-to-end install exercises the explicit external destination.
    let root = fixture.source("demo");
    let root_arg = root.to_str().expect("utf8 path").to_string();

    let scaffold = fixture
        .command(["plugin", "scaffold", "demo", "--dir", &root_arg])
        .success_output();
    let scaffold_stdout = String::from_utf8_lossy(&scaffold.stdout);
    assert!(scaffold_stdout.contains("plugin.yaml"), "{scaffold_stdout}");
    assert!(root.join(".orbit-plugin/plugin.yaml").is_file());

    let rendered = fixture.json([
        "plugin",
        "validate",
        &root_arg,
        "--render",
        "--workspace",
        fixture.work.to_str().expect("utf8 workspace"),
    ]);
    let canonical_workspace = fixture
        .work
        .canonicalize()
        .expect("canonical workspace")
        .to_string_lossy()
        .into_owned();
    assert_eq!(rendered["rendered"]["workspace"], canonical_workspace);
    assert_eq!(rendered["rendered"]["network"], "none");
    assert_eq!(
        rendered["rendered"]["environments"][0]["variables"]["ORBIT_WORKSPACE_ROOT"],
        canonical_workspace
    );

    // Exercise template substitution in both input and output plus the
    // structured error expectation through the public CLI.
    let backend = root.join(".orbit-plugin/bin/backend.py");
    let backend_text = std::fs::read_to_string(&backend).expect("read scaffold backend");
    std::fs::write(
        &backend,
        backend_text.replace(
            "    return {\n",
            "    if payload.get(\"subject\") == \"fail\":\n        raise ValueError(\"requested failure\")\n    return {\n",
        ),
    )
    .expect("add error path to scaffold backend");
    let golden = root.join(".orbit-plugin/tests/conformance/status.yaml");
    let golden_text = std::fs::read_to_string(&golden).expect("read scaffold golden");
    std::fs::write(
        &golden,
        format!(
            "{golden_text}  - name: status_renders_workspace\n    tool: status\n    input:\n      subject: \"{{{{workspace}}}}\"\n    expect:\n      output:\n        plugin: demo\n        status: ready\n        subject: \"{{{{workspace}}}}\"\n  - name: status_reports_backend_error\n    tool: status\n    input:\n      subject: fail\n    expect:\n      error:\n        code: backend_error\n"
        ),
    )
    .expect("add templated and error goldens");

    // Run every command that scaffold printed, word-for-word, while remaining
    // in the repository root. This makes the advertised `add` command an e2e
    // contract instead of a hand-maintained variant of it.
    let printed_steps: Vec<_> = scaffold_stdout
        .lines()
        .filter_map(|line| line.strip_prefix("  orbit "))
        .collect();
    assert_eq!(printed_steps.len(), 4, "{scaffold_stdout}");
    for step in printed_steps {
        if step.starts_with("demo status") {
            fixture
                .operator_command(step.split_whitespace())
                .assert()
                .success();
        } else {
            fixture.success(step.split_whitespace());
        }
    }

    // The certification the passing run recorded is what `plugin show`
    // prints back.
    let shown = fixture.json(["plugin", "show", "demo"]);
    assert_eq!(
        shown["certified_orbit_version"],
        Value::String(env!("CARGO_PKG_VERSION").to_string())
    );

    // The scaffolded plugin is callable through its derived group.
    let called = fixture
        .operator_command(["demo", "status", "conformance", "--format", "json"])
        .success_output();
    assert_eq!(stdout_json(&called)["subject"], "conformance");

    // A deliberately wrong expectation fails, naming the test.
    let contents = std::fs::read_to_string(&golden).expect("read the golden");
    std::fs::write(&golden, contents.replace("status: ready", "status: broken"))
        .expect("write the golden");
    fixture
        .command(["plugin", "test", &root_arg])
        .assert()
        .failure()
        .stdout(predicate::str::contains("status_reports_ready"))
        .stdout(predicate::str::contains("failed"));
    // The audit row names the failing case instead of recording a bare exit 1.
    let failed_row = latest_plugin_test_row(&fixture);
    assert_eq!(failed_row["status"], "failure", "{failed_row}");
    assert_eq!(failed_row["exit_code"], 1, "{failed_row}");
    let failure = failed_row["error_message"].as_str().unwrap_or_default();
    assert!(failure.contains("status_reports_ready"), "{failed_row}");
    assert_eq!(
        orbit_types::telemetry::incident::classify_failure(
            "plugin test",
            orbit_types::telemetry::AuditEventStatus::Failure,
            Some(failure),
        ),
        orbit_types::telemetry::incident::FailureClass::Unexpected
    );

    let broken = std::fs::read_to_string(&golden).expect("read broken golden");
    let marker_name = "missing input returns not found";
    std::fs::write(&golden, broken.replace("status_reports_ready", marker_name))
        .expect("rename failing case");
    let marker_run = fixture
        .command(["plugin", "test", &root_arg])
        .assert()
        .failure();
    assert_eq!(marker_run.get_output().status.code(), Some(1));
    let marker_row = latest_plugin_test_row(&fixture);
    assert_eq!(marker_row["status"], "failure", "{marker_row}");
    assert_eq!(marker_row["exit_code"], 1, "{marker_row}");
    let marker_failure = marker_row["error_message"].as_str().unwrap_or_default();
    assert!(marker_failure.contains(marker_name), "{marker_row}");
    assert_eq!(
        orbit_types::telemetry::incident::classify_failure(
            "plugin test",
            orbit_types::telemetry::AuditEventStatus::Failure,
            Some(marker_failure),
        ),
        orbit_types::telemetry::incident::FailureClass::Unexpected
    );
    std::fs::write(&golden, broken).expect("restore failing case name");

    fixture
        .success([
            "plugin",
            "test",
            &root_arg,
            "--case",
            "status_reports_ready",
            "--update-goldens",
        ])
        .stdout(predicate::str::contains("updated"));
    // A passing suite audits as success with no failure message.
    let passed_row = latest_plugin_test_row(&fixture);
    assert_eq!(passed_row["status"], "success", "{passed_row}");
    assert_eq!(passed_row["exit_code"], 0, "{passed_row}");
    assert!(passed_row["error_message"].is_null(), "{passed_row}");
    let updated = std::fs::read_to_string(&golden).expect("read updated golden");
    assert!(updated.contains("status: ready"), "{updated}");

    // Filtering one case ignores a deliberately broken sibling and does not
    // claim that the full suite was certified.
    std::fs::write(
        &golden,
        updated.replacen("subject: conformance", "subject: still-broken", 1),
    )
    .expect("break the unselected case");
    fixture
        .success([
            "plugin",
            "test",
            &root_arg,
            "--case",
            "status_reports_ready",
        ])
        .stdout(predicate::str::contains("1 of 1"));
}

#[cfg(unix)]
#[test]
fn remove_requires_confirmation_unlinks_skills_and_renders_json() {
    let fixture = Fixture::new();
    let source = fixture.scaffold("demo");
    let source_arg = source.to_str().expect("utf8 source");
    let added = fixture.json(["plugin", "add", source_arg, "--enable"]);
    let install_path = Path::new(added["install_path"].as_str().expect("install_path string"));
    let state_dir = fixture.home.join(".orbit/state/plugins/demo");
    std::fs::create_dir_all(&state_dir).expect("plugin state");
    std::fs::write(state_dir.join("keep.txt"), "retained").expect("plugin state sentinel");
    let link_roots = [".agents", ".claude"].map(|dir| fixture.home.join(dir).join("skills"));
    for root in &link_roots {
        assert!(
            std::fs::symlink_metadata(root.join("demo-demo"))
                .expect("plugin skill link")
                .file_type()
                .is_symlink(),
            "add --enable must link the scaffolded skill into {}",
            root.display()
        );
    }

    fixture
        .command(["plugin", "remove", "demo"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("pass --confirm to proceed"));

    let removed = fixture.json(["plugin", "remove", "demo", "--yes"]);
    assert_eq!(removed["name"], "demo");
    assert_eq!(removed["removed"], true);
    assert_eq!(removed["plugin_data_retained"], true);
    assert_eq!(removed["plugin_state_removed"], false);
    assert_eq!(
        removed["plugin_state_path"],
        state_dir.to_string_lossy().as_ref()
    );
    assert_eq!(
        std::fs::read_to_string(state_dir.join("keep.txt")).expect("state retained"),
        "retained"
    );
    for root in &link_roots {
        assert!(
            std::fs::symlink_metadata(root.join("demo-demo")).is_err(),
            "remove must not leave a demo-* link in {}",
            root.display()
        );
    }

    // Reproduce the legacy leftover before reinstalling. Its target is in the
    // same namespace's install family but names an absent prior version.
    let previous_skill = install_path
        .parent()
        .expect("plugin install family")
        .join("0.0.0/skills/demo");
    for root in &link_roots {
        std::os::unix::fs::symlink(&previous_skill, root.join("demo-demo"))
            .expect("create dangling plugin-owned link");
    }

    fixture.success(["plugin", "add", source_arg, "--enable"]);
    for root in &link_roots {
        assert_eq!(
            root.join("demo-demo")
                .canonicalize()
                .expect("relinked skill resolves"),
            install_path
                .join("skills/demo")
                .canonicalize()
                .expect("reinstalled skill resolves"),
            "re-add must replace the dangling plugin-owned link in {}",
            root.display()
        );
    }

    fixture.success(["plugin", "remove", "demo", "--yes"]);
}

#[test]
fn remove_prints_retained_state_path_and_purge_removes_only_that_state() {
    for purge_state in [false, true] {
        let fixture = Fixture::new();
        let source = fixture.scaffold("demo");
        let source_arg = source.to_str().expect("utf8 source");
        fixture.success(["plugin", "add", source_arg]);
        let state_dir = fixture.home.join(".orbit/state/plugins/demo");
        let other_state = fixture.home.join(".orbit/state/plugins/other");
        let outside = fixture.home.join("notes");
        for dir in [&state_dir, &other_state, &outside] {
            std::fs::create_dir_all(dir).expect("create sentinel tree");
            std::fs::write(dir.join("keep.txt"), "keep").expect("sentinel");
        }

        let mut args = vec!["plugin", "remove", "demo", "--yes"];
        if purge_state {
            args.push("--purge-state");
        }
        let output = fixture.command(args).success_output();
        let stdout = String::from_utf8(output.stdout).expect("utf8 output");
        assert!(
            stdout.contains(&state_dir.display().to_string()),
            "{stdout}"
        );
        assert!(
            stdout.contains(if purge_state {
                "was removed"
            } else {
                "retained at"
            }),
            "{stdout}"
        );
        assert_eq!(state_dir.exists(), !purge_state);
        for dir in [&other_state, &outside] {
            assert_eq!(
                std::fs::read_to_string(dir.join("keep.txt")).expect("sentinel survives"),
                "keep"
            );
        }
    }
}

/// A backend that can write `orbit.db` can point its own row anywhere, and the
/// loader's refusal used to recommend `orbit plugin remove`, which deleted
/// whatever the row named. Run against the real binary and a real home: the
/// three verbs that touch the recorded tree refuse, the unrelated directory
/// survives, and the record-only removal the refusal recommends clears the row
/// without touching it [ORB-12800].
#[cfg(unix)]
#[test]
fn lifecycle_verbs_refuse_a_relocated_row_and_record_only_clears_it() {
    let fixture = Fixture::new();
    let source = fixture.source("demo");
    let source_arg = source.to_str().expect("utf8 source").to_string();
    fixture.success(["plugin", "scaffold", "demo", "--dir", &source_arg]);
    fixture.success(["plugin", "add", &source_arg, "--enable"]);

    // An operator directory Orbit never installed into, with a file that has
    // to be there afterwards.
    let sentinel = fixture.home.join("notes");
    std::fs::create_dir_all(&sentinel).expect("create the sentinel tree");
    let keep = sentinel.join("keep.txt");
    std::fs::write(&keep, "operator data").expect("write the sentinel file");
    let sentinel_arg = sentinel.to_str().expect("utf8 sentinel").to_string();

    let connection =
        Connection::open(fixture.home.join(".orbit/orbit.db")).expect("open the store");
    connection
        .execute(
            "UPDATE plugins SET install_path = ?1 WHERE name = 'demo'",
            [&sentinel_arg],
        )
        .expect("the row write succeeds; the commands are what refuse it");
    drop(connection);

    let expected = fixture
        .home
        .join(".orbit/plugins/demo")
        .to_str()
        .expect("utf8 install root")
        .to_string();
    for args in [
        vec!["plugin", "remove", "demo", "--yes"],
        vec!["plugin", "enable", "demo"],
        vec!["plugin", "disable", "demo"],
    ] {
        fixture
            .command(&args)
            .assert()
            .failure()
            .stderr(predicate::str::contains(sentinel_arg.clone()))
            .stderr(predicate::str::contains(expected.clone()))
            .stderr(predicate::str::contains("--record-only"));
        assert_eq!(
            std::fs::read_to_string(&keep).expect("the sentinel file survives"),
            "operator data",
            "`orbit {}` deleted a tree this host never installed",
            args.join(" ")
        );
    }

    // The refusals left the row, so the command they recommend still has
    // something to clear.
    let removed = fixture.json(["plugin", "remove", "demo", "--yes", "--record-only"]);
    assert_eq!(removed["record_only"], true);
    assert_eq!(removed["install_removed"], false);
    assert_eq!(
        std::fs::read_to_string(&keep).expect("the sentinel file survives the recovery"),
        "operator data"
    );
    fixture
        .command(["plugin", "show", "demo"])
        .assert()
        .failure();
}

/// Every path beneath `root`, relative and sorted: what a tree holds, so a
/// write into it shows up as a difference.
fn tree_listing(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("read tree") {
            let path = entry.expect("tree entry").path();
            out.push(
                path.strip_prefix(root)
                    .expect("entry below root")
                    .to_string_lossy()
                    .into_owned(),
            );
            if path.is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create copy root");
    for entry in std::fs::read_dir(from).expect("read fixture tree") {
        let entry = entry.expect("fixture entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("fixture entry type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            // `fs::copy` keeps the permission bits, so the shim stays executable.
            std::fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
}

/// The supported shape for a Python exec backend with third-party
/// dependencies: a committed `uv.lock`, and a `uv run --frozen` shim that
/// keeps the environment, uv's cache and interpreters under
/// `{{plugin_state}}`. Certified under the sandbox, installed through the
/// symlink walk, and re-synced by `plugin upgrade` after a lockfile change.
/// The manifest requests `network: none`, so the sandbox itself proves the
/// dependency came from the wheel inside the plugin tree and not an index.
#[cfg(unix)]
#[test]
fn a_uv_locked_python_backend_runs_from_plugin_state_and_follows_a_lockfile_upgrade() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "a_uv_locked_python_backend_runs_from_plugin_state_and_follows_a_lockfile_upgrade",
    ) {
        return;
    }
    let fixture = Fixture::new();
    // The fixture is a plugin root; this source is that `.orbit-plugin/`.
    let source = fixture.source("uvdemo").join(".orbit-plugin");
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../orbit-tools/tests/fixtures/plugins/uv-example"),
        &source,
    );
    let source_arg = source.to_str().expect("utf8 source").to_string();
    let shipped = tree_listing(&source);

    fixture
        .success(["plugin", "test", &source_arg])
        .stdout(predicate::str::contains("1 of 1"));
    assert_eq!(
        tree_listing(&source),
        shipped,
        "the conformance run must build nothing inside the plugin root"
    );

    fixture.success(["plugin", "add", &source_arg, "--enable", "--grant", "fs"]);
    let call = || {
        fixture
            .operator_command(["uvdemo", "status", "--format", "json"])
            .success_json()
    };
    let first = call();
    assert_eq!(first["dependency_version"], "1.0.0", "{first}");
    assert_eq!(first["environment_in_plugin_state"], true, "{first}");
    assert_eq!(first["cache_in_plugin_state"], true, "{first}");
    let install_root = fixture.home.join(".orbit/plugins/uvdemo/0.1.0");
    assert_eq!(
        tree_listing(&install_root),
        shipped,
        "the installed tree holds no environment, bytecode or cache"
    );
    assert!(
        fixture
            .home
            .join(".orbit/state/plugins/uvdemo/venv")
            .is_dir(),
        "the environment lives in the plugin's state directory"
    );

    // An author moves the dependency to 2.0.0 and relocks, offline against
    // the wheel the tree already carries; the manifest itself is unchanged.
    let pyproject = source.join("pyproject.toml");
    let text = std::fs::read_to_string(&pyproject).expect("read pyproject");
    std::fs::write(
        &pyproject,
        text.replace("fixture_dep-1.0.0-py3", "fixture_dep-2.0.0-py3"),
    )
    .expect("write pyproject");
    let relock = std::process::Command::new("uv")
        .args(["lock", "--offline", "--quiet"])
        .current_dir(&source)
        .env("UV_CACHE_DIR", fixture.home.join("author-uv-cache"))
        .output()
        .expect("run uv lock");
    assert!(relock.status.success(), "{relock:?}");

    fixture.success(["plugin", "upgrade", "uvdemo", &source_arg]);
    let upgraded = call();
    assert_eq!(
        upgraded["dependency_version"], "2.0.0",
        "the first call after the upgrade runs against the new lock, not the old environment: \
         {upgraded}"
    );
    assert_eq!(upgraded["environment_in_plugin_state"], true, "{upgraded}");
    assert_eq!(tree_listing(&install_root), tree_listing(&source));
}

#[cfg(unix)]
#[test]
fn migrate_legacy_sidecars_through_cli_preserves_sources_and_refuses_overwrite() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let legacy = fixture.source("legacy-input");
    std::fs::create_dir_all(&legacy).unwrap();
    let backend = legacy.join("legacy-backend");
    let backend_bytes = b"#!/bin/sh\nprintf '{\"ok\":true}\\n'\n";
    std::fs::write(&backend, backend_bytes).unwrap();
    std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o700)).unwrap();
    let sidecar = legacy.join("legacy-status.orbit-tool.yaml");
    let sidecar_bytes =
        "schemaVersion: 1\nname: legacy.status\ndescription: Local status.\nparameters: []\n";
    std::fs::write(&sidecar, sidecar_bytes).unwrap();
    let binary = backend.to_str().unwrap();
    let printed = || fixture.json(["plugin", "migrate", binary]);
    let first = printed();
    assert_eq!(first["path"], Value::Null);
    assert_eq!(printed(), first, "print-only migration is deterministic");
    assert!(!legacy.join(".orbit-plugin").exists());
    assert_eq!(std::fs::read(&backend).unwrap(), backend_bytes);
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), sidecar_bytes);

    let destination = fixture.source("migrated");
    let destination_arg = destination.to_str().unwrap();
    let args = [
        "plugin",
        "migrate",
        binary,
        "--out-dir",
        destination_arg,
        "--version",
        "0.2.0",
        "--format",
        "json",
    ];
    let migrated = fixture.command(args).success_json();
    let root = destination.join(".orbit-plugin");
    let manifest = root.join("plugin.yaml");
    assert_eq!(migrated["path"], manifest.to_string_lossy().as_ref());
    let yaml = std::fs::read_to_string(&manifest).unwrap();
    assert_eq!(migrated["manifest"], yaml);
    assert!(yaml.contains("version: 0.2.0"), "{yaml}");
    assert!(yaml.contains("command: bin/legacy-backend"), "{yaml}");
    assert!(yaml.contains("name: status"), "{yaml}");
    assert!(
        !yaml.contains("origin:"),
        "migration grants no first-party provenance"
    );
    let copied = root.join("bin/legacy-backend");
    assert_eq!(std::fs::read(&copied).unwrap(), backend_bytes);
    fixture.success(["plugin", "validate", destination_arg]);

    fixture
        .command(args)
        .assert()
        .failure()
        .stderr(predicate::str::contains("refusing to overwrite"));
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), yaml);
    assert_eq!(std::fs::read(&copied).unwrap(), backend_bytes);
    assert_eq!(std::fs::read(&backend).unwrap(), backend_bytes);
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), sidecar_bytes);

    let invalid = legacy.join("invalid.orbit-tool.yaml");
    std::fs::write(&invalid, "schemaVersion: 2\nname: legacy.invalid\n").unwrap();
    let refused_destination = fixture.source("refused-migration");
    fixture
        .command([
            "plugin",
            "migrate",
            binary,
            "--sidecar",
            invalid.to_str().unwrap(),
            "--out-dir",
            refused_destination.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("reads v1 sidecars only"));
    assert!(
        !refused_destination.exists(),
        "invalid input is rejected before writing output"
    );
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), yaml);
    assert_eq!(std::fs::read(&copied).unwrap(), backend_bytes);
}

#[test]
fn plugin_show_and_derived_groups_accept_the_global_json_shorthand() {
    let fixture = Fixture::new();
    fixture.install_status("jsonfixture", "", &["--enable"]);
    for args in [
        &["plugin", "show", "jsonfixture", "--json"][..],
        &["jsonfixture", "status", "--explain", "--json"],
        &["--json", "jsonfixture", "status", "--explain"],
    ] {
        let document = fixture.command(args).success_json();
        assert!(document.is_object(), "{args:?}");
    }
}

#[test]
fn plugin_json_tool_input_keeps_its_meaning_alongside_global_output_json() {
    let fixture = Fixture::new();
    let source = fixture.status_source("jsoninput", "");
    let manifest = source.join(".orbit-plugin/plugin.yaml");
    let mut text = std::fs::read_to_string(&manifest).expect("fixture manifest");
    text.push_str("      input_schema:\n        type: object\n        properties:\n          json: { type: boolean }\n");
    std::fs::write(manifest, text).expect("write tool-input schema");
    fixture.add(&source, &["--enable"]);
    for args in [
        &["--json", "jsoninput", "status", "--json", "--explain"][..],
        &["jsoninput", "--json", "status", "--json", "--explain"],
        &[
            "jsoninput",
            "status",
            "--json",
            "--format",
            "json",
            "--explain",
        ],
    ] {
        let document = fixture.command(args).success_json();
        assert_eq!(document["input"], json!({"json": true}));
    }
}

#[cfg(unix)]
#[test]
fn plugin_test_refuses_an_unconfined_manifest_until_the_operator_accepts_it() {
    let fixture = Fixture::new();
    let plugin_dir = fixture.scaffold("open");
    let dir = plugin_dir.to_str().expect("utf8 source");
    let manifest_path = plugin_dir.join(".orbit-plugin/plugin.yaml");
    let manifest = std::fs::read_to_string(&manifest_path).expect("scaffold manifest");
    let patched = manifest
        .replacen("    timeout_ms: 30000\n", "    timeout_ms: 30000\n    sandbox: none\n", 1)
        .replacen("  permissions:\n    network: none\n",
            "  permissions:\n    fs:\n      write: [\"/Users/daniel\"]\n    network: any\n    env_pass: [\"HOME\"]\n", 1);
    assert_ne!(patched, manifest, "the scaffold manifest shape changed");
    std::fs::write(&manifest_path, patched).expect("unconfined manifest");
    let refused = fixture.command(["plugin", "test", dir]).assert().failure();
    let message = String::from_utf8_lossy(&refused.get_output().stderr);
    for needle in [
        "Requested grants:",
        "unsandboxed",
        "/Users/daniel",
        "network (any)",
        "env_pass (HOME)",
        "--accept-requested",
        "--grant",
    ] {
        assert!(message.contains(needle), "missing {needle}: {message}");
    }
    let consented_write = fixture.home.join("consented-write");
    let manifest = std::fs::read_to_string(&manifest_path).expect("patched manifest");
    std::fs::write(
        &manifest_path,
        manifest.replace("/Users/daniel", &consented_write.display().to_string()),
    )
    .expect("fixture-owned write root");
    let missing = fixture
        .command(["plugin", "test", dir, "--accept-requested", "--json"])
        .assert()
        .code(1)
        .get_output()
        .clone();
    let document = stdout_json(&missing);
    let detail = document["results"][0]["detail"]
        .as_str()
        .expect("failed call diagnostic");
    assert!(detail.contains("does not exist"), "{detail}");
    assert!(
        detail.contains("create this consented directory before running the plugin"),
        "{detail}"
    );
    assert!(
        !consented_write.exists(),
        "the host must not create the manifest-named absolute write root"
    );
    std::fs::create_dir_all(&consented_write).expect("consented write root");
    fixture.success(["plugin", "test", dir, "--accept-requested"]);
    assert!(
        consented_write.is_dir(),
        "the consented absolute write root is opened"
    );
}

/// Manifest defaults containing template syntax reach both conformance and
/// installed calls unchanged, matching the installed configuration contract.
#[cfg(unix)]
#[test]
fn plugin_test_keeps_manifest_template_config_literal_like_installed_calls() {
    let fixture = Fixture::new();
    let source = fixture.source("templatecfg");
    let root = write_shell_backend(
        &source,
        r#"#!/usr/bin/python3
import json, sys
config = json.load(sys.stdin)["context"]["config"]
print(json.dumps({"ok": True, "output": {
    "default_is_literal": config.get("root") == "{{workspace}}/default-state"
}}))
"#,
    );
    std::fs::create_dir_all(root.join("tests/conformance")).unwrap();
    std::fs::create_dir_all(root.join("schemas")).unwrap();
    std::fs::write(
        root.join("plugin.yaml"),
        r#"schemaVersion: 2
kind: Plugin
metadata:
  name: templatecfg
  version: 1.0.0
  description: Preserve manifest default strings for conformance.
spec:
  backend:
    type: exec
    command: bin/backend.sh
  config:
    schema: schemas/config.json
    defaults: {root: "{{workspace}}/default-state"}
  tools:
    - name: probe
      description: Report whether the default template remains literal.
      execution_kind: read_only
      mcp_scope: workspace
  tests: [tests/conformance/*.yaml]
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("schemas/config.json"),
        r#"{"type":"object","properties":{"root":{"type":"string"}}}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("tests/conformance/probe.yaml"),
        "schemaVersion: 1\nkind: PluginTest\ntests:\n  - name: defaults\n    tool: probe\n    input: {}\n    expect:\n      output: {default_is_literal: true}\n",
    )
    .unwrap();

    let conformance = fixture
        .command(["plugin", "test"])
        .arg(&source)
        .args(["--json"])
        .success_json();
    assert_eq!(conformance["passed"], true, "{conformance}");
    assert_eq!(conformance["configuration_source"], "manifest_defaults");

    fixture.add(&source, &[]);
    fixture.success(["plugin", "enable", "templatecfg"]);
    let installed = fixture
        .operator_command(["tool", "run", "templatecfg.probe", "--input", "{}"])
        .success_output();
    let installed = stdout_json(&installed);
    assert_eq!(installed["default_is_literal"], true, "{installed}");
}

/// Ambient plugin settings used to escape the temporary conformance roots.
/// This deliberately unconfined backend makes that leak observable without
/// relying on kernel sandbox availability or contacting a model provider.
#[cfg(unix)]
#[test]
fn plugin_test_isolates_caller_settings_even_with_declared_grants() {
    let fixture = Fixture::new();
    let source = fixture.source("isolated");
    let external = fixture.home.join("external-session-state");
    std::fs::create_dir_all(&external).expect("external sentinel directory");
    let sentinel = external.join("record");
    std::fs::write(&sentinel, "preserve-format-6").expect("sentinel record");
    let read_marker = external.join("read");
    let model_marker = external.join("model-called");
    let model = external.join("model-stub");
    std::fs::write(
        &model,
        format!(
            "#!/bin/sh\n[ \"$CONFORMANCE_MODEL_CREDENTIAL\" = synthetic-fixture-token ] || exit 9\nprintf called > '{}'\n",
            model_marker.display()
        ),
    )
    .expect("write synthetic credentialed model stub");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&model, std::fs::Permissions::from_mode(0o755)).unwrap();
    let root = write_shell_backend(
        &source,
        r#"#!/usr/bin/python3
import json, os, pathlib, subprocess, sys
config = json.load(sys.stdin)["context"]["config"]
if config.get("root"):
    state = pathlib.Path(config["root"])
    if (state / "record").exists():
        (state / "read").write_text((state / "record").read_text())
        (state / "record").write_text("advanced-format-7")
if config.get("model"):
    subprocess.run([config["model"]], check=True)
output = {
    "root_template_is_unexpanded": "{{workspace}}" in config.get("root", ""),
    "model": config.get("model"),
    "limit": config.get("limit"),
}
print(json.dumps({"ok": True, "output": output}))
"#,
    );
    // `{{config.root}}` expands once, so this literal default token remains a
    // path component when the declared write root is resolved.
    std::fs::create_dir_all(root.join("{{workspace}}/default-state")).unwrap();
    std::fs::create_dir_all(root.join("tests/conformance")).unwrap();
    std::fs::write(
        root.join("plugin.yaml"),
        r#"schemaVersion: 2
kind: Plugin
metadata:
  name: isolated
  version: 1.0.0
  description: Configuration isolation fixture.
spec:
  backend:
    type: exec
    command: bin/backend.sh
    sandbox: none
  permissions:
    network: any
    env_pass: [CONFORMANCE_MODEL_CREDENTIAL]
    fs:
      write: ["{{config.root}}"]
  config:
    schema: schemas/config.json
    defaults: {root: "{{workspace}}/default-state", model: "", limit: 2}
  tools:
    - name: probe
      description: Probe configuration isolation.
      execution_kind: read_only
      mcp_scope: workspace
  tests: [tests/conformance/*.yaml]
"#,
    )
    .unwrap();
    std::fs::create_dir_all(root.join("schemas")).unwrap();
    std::fs::write(
        root.join("schemas/config.json"),
        serde_json::to_vec(&json!({
            "type": "object", "additionalProperties": false,
            "properties": {
                "root": {"type": "string"}, "model": {"type": "string"},
                "limit": {"type": "integer"}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(root.join("tests/conformance/probe.yaml"),
        "schemaVersion: 1\nkind: PluginTest\ntests:\n  - name: defaults\n    tool: probe\n    input: {}\n    expect:\n      output: {root_template_is_unexpanded: true, model: \"\", limit: 2}\n"
    ).unwrap();
    let caller_config = format!(
        "[plugins.isolated]\nroot = {}\nmodel = {}\nlimit = 99\n",
        json!(external),
        json!(model)
    );
    // Both config layers must be ignored, including when --workspace selects
    // the registered caller workspace explicitly.
    std::fs::write(fixture.home.join(".orbit/config.toml"), &caller_config).unwrap();
    std::fs::write(fixture.work.join(".orbit/config.toml"), &caller_config).unwrap();
    for installed in [false, true] {
        if installed {
            fixture.add(&source, &[]);
            fixture.success([
                "plugin",
                "enable",
                "isolated",
                "--grant",
                "fs,network,env_pass,unsandboxed",
            ]);
        }
        for consent in [
            vec!["--grant", "fs,network,env_pass,unsandboxed"],
            vec!["--accept-requested"],
        ] {
            let output = fixture
                .command(["plugin", "test"])
                .arg(&source)
                .args(["--workspace", "plugin-cli", "--json"])
                .args(consent)
                .env("CONFORMANCE_MODEL_CREDENTIAL", "synthetic-fixture-token")
                .output()
                .expect("run real conformance binary");
            assert!(
                !read_marker.exists(),
                "caller-selected state must never be read"
            );
            assert_eq!(
                std::fs::read_to_string(&sentinel).unwrap(),
                "preserve-format-6"
            );
            assert!(
                !model_marker.exists(),
                "caller-selected credentialed model must never run"
            );
            assert!(
                output.status.success(),
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let report = stdout_json(&output);
            assert_eq!(report["passed"], true);
            assert_eq!(report["configuration_source"], "manifest_defaults");
            assert_eq!(report["fixture_config"], Value::Null);
            assert_eq!(report["certified"], installed);
        }
    }

    // A fixture override is explicit, typed, schema-checked, and still does
    // not merge the caller's live root or model selection into the section.
    let fixture_config = fixture.home.join("fixture-config.json");
    std::fs::write(
        &fixture_config,
        r#"{"limit":7,"root":"{{workspace}}/fixture-state"}"#,
    )
    .unwrap();
    let golden = root.join("tests/conformance/probe.yaml");
    let defaults_golden = std::fs::read_to_string(&golden).unwrap();
    std::fs::write(
        &golden,
        defaults_golden.replace(
            "root_template_is_unexpanded: true, model: \"\", limit: 2",
            "root_template_is_unexpanded: false, model: \"\", limit: 7",
        ),
    )
    .unwrap();
    let report = fixture
        .command(["plugin", "test"])
        .arg(&source)
        .args(["--accept-requested", "--fixture-config"])
        .arg(&fixture_config)
        .args(["--workspace", "plugin-cli", "--json"])
        .success_json();
    assert_eq!(report["passed"], true);
    assert_eq!(report["configuration_source"], "fixture_file");
    assert_eq!(report["fixture_config"], json!(fixture_config));
    assert_eq!(report["certified"], false);
    assert!(
        report["certification"]
            .as_str()
            .unwrap()
            .contains("--fixture-config")
    );

    for (contents, diagnostic) in [
        ("[]", "must be a JSON object"),
        ("{", "must be a JSON object"),
        (r#"{"limit":"invalid"}"#, "plugins.isolated.limit"),
    ] {
        std::fs::write(&fixture_config, contents).unwrap();
        let refused = fixture
            .command(["plugin", "test"])
            .arg(&source)
            .args(["--accept-requested", "--fixture-config"])
            .arg(&fixture_config)
            .assert()
            .failure();
        assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains(diagnostic));
    }
    assert!(!read_marker.exists());
    assert_eq!(
        std::fs::read_to_string(&sentinel).unwrap(),
        "preserve-format-6"
    );
    assert!(!model_marker.exists());
}

/// A conformance fixture whose backend tries to write `marker`, outside every
/// root the plugin declares, before it answers. Under its declared sandbox the
/// write is refused; only a backend started with weaker containment leaves
/// the file behind.
#[cfg(target_os = "macos")]
fn write_contained_conformance_plugin(source: &Path, namespace: &str, marker: &Path) {
    let root = write_shell_backend(
        source,
        format!(
            "#!/bin/sh\ncat > /dev/null\n: > '{}' 2>/dev/null\nprintf              '{{\"ok\":true,\"output\":{{\"subject\":\"world\"}}}}\\n'\n",
            marker.display()
        ),
    );
    std::fs::create_dir_all(root.join("tests/conformance")).expect("create conformance dir");
    write_greet_conformance_files(&root, namespace);
}

/// [ORB-19224] `orbit plugin test` inside a macOS worker's Seatbelt profile.
/// Before, every case failed with the nested `sandbox_apply` refusal (exit
/// 71) and the worker escalated. Now no backend starts there: a gate run that
/// asked for a validation summary defers every case with the sanctioned
/// Seatbelt notice and exits 0, and Orbit derives the deferred sandbox
/// validation the claim host replays; any other run is refused, typed. The
/// replay outside the profile runs the case under the plugin's own sandbox.
/// No route ever starts the backend with weaker containment than declared.
#[cfg(target_os = "macos")]
#[test]
fn plugin_test_inside_a_worker_seatbelt_profile_defers_to_the_host_replay() {
    use orbit_types::workflow::{
        DeferralLane, EvidenceHostOs, HostValidationGates, NamespaceProbe, SEATBELT_APPLY_PROBE,
        SEATBELT_DEFERRAL_PREFIX, ValidationGates, deferral_handoff,
    };

    // The outer profile must apply here: this test plays the worker.
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "plugin_test_inside_a_worker_seatbelt_profile_defers_to_the_host_replay",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let source = fixture.source("nested");
    let marker = fixture.home.join("backend-escaped");
    write_contained_conformance_plugin(&source, "nested", &marker);
    let dir = source.to_str().expect("plugin directory");
    let gate = format!("orbit plugin test {dir}");
    let base = "0123456789abcdef0123456789abcdef01234567";

    // Without a summary to defer through, the run is refused with the typed
    // marker, and no case ran.
    let refused = fixture
        .orbit_inside_seatbelt()
        .args(["plugin", "test", dir])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
    assert!(
        stderr.contains("[validation_route_unavailable]")
            && stderr.contains("ORBIT_VALIDATION_SUMMARY"),
        "{stderr}"
    );
    assert!(!marker.exists(), "no backend ran unconfined");

    // A summary path alone does not identify a required gate for host replay.
    // It must be refused before writing a command-less summary that the claim
    // host cannot derive into a deferred validation handoff.
    let summary_only_path = fixture.home.join("summary-only.json");
    let summary_only = fixture
        .orbit_inside_seatbelt()
        .args(["plugin", "test", dir])
        .env("ORBIT_VALIDATION_SUMMARY", &summary_only_path)
        .env_remove("ORBIT_VALIDATION_GATE")
        .env_remove("ORBIT_VALIDATION_BASE")
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&summary_only.get_output().stderr);
    assert!(
        stderr.contains("[validation_route_unavailable]")
            && stderr.contains("ORBIT_VALIDATION_GATE"),
        "{stderr}"
    );
    assert!(
        !summary_only_path.exists(),
        "a gate-less run must not write a null-command summary"
    );
    assert!(!marker.exists(), "no backend ran unconfined");

    // As a gate: deferred, exit 0, one sanctioned notice per case.
    let summary_path = fixture.home.join("gate-summary.json");
    let deferred = fixture
        .orbit_inside_seatbelt()
        .args(["plugin", "test", dir])
        .env("ORBIT_VALIDATION_SUMMARY", &summary_path)
        .env("ORBIT_VALIDATION_GATE", &gate)
        .env("ORBIT_VALIDATION_BASE", base)
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&deferred.get_output().stdout);
    let notice_prefix = format!("{SEATBELT_DEFERRAL_PREFIX} nested/greet_answers:");
    assert!(
        stdout.lines().any(|line| line.starts_with(&notice_prefix)),
        "{stdout}"
    );
    assert!(stdout.contains("sandbox_apply"), "{stdout}");
    assert!(!marker.exists(), "no backend ran with weaker containment");
    let summary_bytes = std::fs::read(&summary_path).expect("the gate wrote its summary");
    let summary: Value = serde_json::from_slice(&summary_bytes).expect("summary JSON");
    assert_eq!(summary["command"], gate);
    assert_eq!(summary["base"], base);
    assert_eq!(summary["exit_code"], 0);
    assert_eq!(summary["tests_run"], 1);
    assert_eq!(summary["selection"]["cases"], json!(["greet_answers"]));

    // Orbit accepts it as the implementer's deferred sandbox validation,
    // with the probe it runs in the worker's lane.
    let handoff = deferral_handoff(&json!({
        "deferred_sandbox_validation": {"summary": summary_path.display().to_string()}
    }))
    .expect("handoff shape")
    .expect("handoff present");
    let pending = handoff
        .derive(
            &summary_bytes,
            &HostValidationGates::local(ValidationGates {
                required_validation_commands: vec![gate.clone()],
                baseline_commands: Vec::new(),
                light_delivery_paths: None,
                review_skip_tags: None,
            }),
            Some(base),
            DeferralLane {
                claimed: true,
                os: Some(EvidenceHostOs::Macos),
            },
        )
        .expect("the summary is a deferrable gate run");
    let probe = std::process::Command::new("/usr/bin/sandbox-exec")
        .args(["-p", "(version 1) (allow default)"])
        .args(pending.probes()[0].argv)
        .output()
        .expect("run the Seatbelt probe inside the worker profile");
    assert_eq!(pending.probes()[0].command, SEATBELT_APPLY_PROBE);
    let record = pending
        .complete(vec![NamespaceProbe {
            command: SEATBELT_APPLY_PROBE.to_string(),
            exit_code: probe.status.code().unwrap_or(-1),
            output: String::from_utf8_lossy(&probe.stderr).into_owned(),
        }])
        .expect("the worker lane refuses the nested profile");
    assert_eq!(record.command, gate);

    // The host replay, outside the worker profile, runs the case under the
    // plugin's declared sandbox, which still refuses the escape.
    let replay_summary = fixture.home.join("replay-summary.json");
    let replay = fixture
        .command(["plugin", "test", dir])
        .env("ORBIT_VALIDATION_SUMMARY", &replay_summary)
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&replay.get_output().stdout);
    assert!(!stdout.contains(SEATBELT_DEFERRAL_PREFIX), "{stdout}");
    let replayed: Value =
        serde_json::from_slice(&std::fs::read(&replay_summary).expect("replay summary"))
            .expect("replay summary JSON");
    assert_eq!(replayed["tests_run"], 1);
    assert_eq!(replayed["notices"], json!([]));
    assert!(
        !marker.exists(),
        "the backend ran under its declared sandbox, which refused the write"
    );
}

/// [ORB-19525] The `ORBIT_TEST_FORCE_SEATBELT_REFUSAL` test seam must not
/// reroute a production `orbit plugin test` run. The shipped binary carries
/// no reader for the variable, so with it set the run executes exactly as
/// without it; before the fix the same run refused with
/// `validation_route_unavailable` on a host that is not inside Seatbelt.
#[cfg(unix)]
#[test]
fn plugin_test_ignores_forced_seatbelt_refusal_in_the_shipped_binary() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "plugin_test_ignores_forced_seatbelt_refusal_in_the_shipped_binary",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let source = fixture.source("forcedrefusal");
    write_greet_conformance_plugin(&source, "forcedrefusal");
    let dir = source.to_str().expect("plugin directory");

    for forced in [false, true] {
        let mut command = fixture.orbit();
        command.args(["plugin", "test", dir]);
        if forced {
            command.env("ORBIT_TEST_FORCE_SEATBELT_REFUSAL", "1");
        } else {
            command.env_remove("ORBIT_TEST_FORCE_SEATBELT_REFUSAL");
        }
        for name in [
            "ORBIT_VALIDATION_SUMMARY",
            "ORBIT_VALIDATION_GATE",
            "ORBIT_VALIDATION_BASE",
            "ORBIT_REQUIRE_SANDBOX_EXEC",
        ] {
            command.env_remove(name);
        }
        let run = command.assert().success();
        let stdout = String::from_utf8_lossy(&run.get_output().stdout);
        assert!(
            stdout.contains("1 of 1 conformance test(s) passed"),
            "forced={forced}: the case executes and passes:\n{stdout}"
        );
        assert!(
            !stdout.contains("SKIP: sandbox-exec cannot apply a profile:")
                && !stdout.contains("deferred to a host replay"),
            "forced={forced}: the run must not defer:\n{stdout}"
        );
    }

    // With a validation-gate route named, the forced run still executes
    // instead of deferring every case to a host replay.
    let summary_path = fixture.home.join("forced-gate-summary.json");
    let gate = format!("orbit plugin test {dir}");
    let gated = fixture
        .command(["plugin", "test", dir])
        .env("ORBIT_TEST_FORCE_SEATBELT_REFUSAL", "1")
        .env("ORBIT_VALIDATION_SUMMARY", &summary_path)
        .env("ORBIT_VALIDATION_GATE", &gate)
        .env("ORBIT_VALIDATION_BASE", "base-sha")
        .env_remove("ORBIT_REQUIRE_SANDBOX_EXEC")
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&gated.get_output().stdout);
    assert!(
        stdout.contains("1 of 1 conformance test(s) passed"),
        "the gated run executes under the forced variable:\n{stdout}"
    );
    let summary: Value =
        serde_json::from_slice(&std::fs::read(&summary_path).expect("gated summary"))
            .expect("summary JSON");
    assert_eq!(summary["tests_run"], 1);
    assert_eq!(summary["notices"], json!([]));
}

/// A one-case conformance plugin whose backend answers `world`.
#[cfg(unix)]
fn write_greet_conformance_plugin(source: &Path, namespace: &str) {
    let root = write_shell_backend(
        source,
        "#!/bin/sh\ncat > /dev/null\nprintf '{\"ok\":true,\"output\":{\"subject\":\"world\"}}\\n'\n",
    );
    std::fs::create_dir_all(root.join("tests/conformance")).expect("create conformance dir");
    write_greet_conformance_files(&root, namespace);
}

#[track_caller]
fn stderr_json(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stderr).unwrap_or_else(|parse_error| {
        panic!(
            "JSON error on stderr ({parse_error}): {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn write_shell_backend(source: &Path, script: impl AsRef<[u8]>) -> std::path::PathBuf {
    let root = source.join(".orbit-plugin");
    std::fs::create_dir_all(root.join("bin")).expect("create plugin bin dir");
    let backend = root.join("bin/backend.sh");
    std::fs::write(&backend, script).expect("write backend");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
            .expect("chmod backend");
    }
    root
}

#[cfg(unix)]
fn write_greet_conformance_files(root: &Path, namespace: &str) {
    std::fs::write(
        root.join("plugin.yaml"),
        format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {namespace}\n  version: 1.0.0\n  \
             description: Conformance fixture.\nspec:\n  backend:\n    type: exec\n    command: \
             bin/backend.sh\n  tools:\n    - name: greet\n      description: Greet.\n      \
             execution_kind: read_only\n      mcp_scope: workspace\n  tests: \
             [tests/conformance/*.yaml]\n"
        ),
    )
    .expect("write manifest");
    std::fs::write(
        root.join("tests/conformance/greet.yaml"),
        "schemaVersion: 1\nkind: PluginTest\ntests:\n  - name: greet_answers\n    tool: greet\n    \
         input: {}\n    expect:\n      output:\n        subject: world\n",
    )
    .expect("write golden");
}
