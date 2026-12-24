//! Shared fixture and plugin writers for the `plugin_cli_group` tests: a
//! disposable Orbit home plus the source trees the scenarios install.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::Path;
use tempfile::TempDir;

use crate::git_repo;

/// Synthetic credentials the rendered-validation tests admit and must never
/// see disclosed. The short password is masked by environment name alone.
#[cfg(unix)]
pub(super) const CREDENTIALS: [(&str, &str); 2] = [
    ("SERVICE_API_TOKEN", "synthetic-service-credential-a8b92c6d"),
    ("SERVICE_PASSWORD", "xy"),
];

/// The profile standing in for a macOS worker's. A nested `sandbox-exec`
/// applying a different profile exits 71 with `sandbox_apply: Operation not
/// permitted`. This one denies something so that it differs from the deferral
/// probe's: macOS may accept a profile identical to the one already applied.
#[cfg(target_os = "macos")]
pub(super) const WORKER_SEATBELT_PROFILE: &str = "(version 1) (allow default) (deny network*)";

pub(super) struct Fixture {
    pub(super) _temp: TempDir,
    pub(super) home: std::path::PathBuf,
    pub(super) work: std::path::PathBuf,
}

impl Fixture {
    pub(super) fn new() -> Self {
        // Plugin commands report resolved paths (a plugin root, a skill link's
        // target, the workspace a render names), and the assertions compare
        // them with these, so root the fixture at a resolved temp directory.
        // The default macOS one sits behind the `/var` symlink. The prefix also
        // exercises path arguments with whitespace in every plugin scenario.
        let temp = tempfile::Builder::new()
            .prefix("temp with space ")
            .tempdir_in(test_env::canonical_temp_dir())
            .expect("tempdir");
        let home = temp.path().join("home");
        let work = temp.path().join("work");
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
    pub(super) fn orbit(&self) -> assert_cmd::Command {
        self.pinned(cargo_bin_cmd!("orbit"))
    }

    /// `orbit` started inside [`WORKER_SEATBELT_PROFILE`], as a macOS
    /// worker's agent runs it.
    #[cfg(target_os = "macos")]
    pub(super) fn orbit_inside_seatbelt(&self) -> assert_cmd::Command {
        let mut command = assert_cmd::Command::new("/usr/bin/sandbox-exec");
        command.args(["-p", WORKER_SEATBELT_PROFILE, env!("CARGO_BIN_EXE_orbit")]);
        self.pinned(command)
    }

    pub(super) fn pinned(&self, mut command: assert_cmd::Command) -> assert_cmd::Command {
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
    pub(super) fn orbit_as_operator(&self) -> assert_cmd::Command {
        let mut command = self.orbit();
        command.env("ORBIT_OPERATOR", "1");
        command
    }

    pub(super) fn source(&self, namespace: &str) -> std::path::PathBuf {
        self.home.join("plugin-sources").join(namespace)
    }

    pub(super) fn command(
        &self,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    ) -> assert_cmd::Command {
        let mut command = self.orbit();
        command.args(args);
        command
    }

    pub(super) fn operator_command(
        &self,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    ) -> assert_cmd::Command {
        let mut command = self.orbit_as_operator();
        command.args(args);
        command
    }

    #[track_caller]
    pub(super) fn success(
        &self,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    ) -> assert_cmd::assert::Assert {
        self.command(args).assert().success()
    }

    #[track_caller]
    pub(super) fn json(
        &self,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    ) -> Value {
        self.command(args).args(["--format", "json"]).success_json()
    }

    /// A whitespace-separated command line run as the operator.
    pub(super) fn op(&self, line: &str) -> assert_cmd::Command {
        self.operator_command(line.split_whitespace())
    }

    /// A whitespace-separated command line that must succeed.
    #[track_caller]
    pub(super) fn run(&self, line: &str) -> assert_cmd::assert::Assert {
        self.success(line.split_whitespace())
    }

    /// A whitespace-separated command line that must fail.
    #[track_caller]
    pub(super) fn refuse(&self, line: &str) -> assert_cmd::assert::Assert {
        self.command(line.split_whitespace()).assert().failure()
    }

    /// A whitespace-separated command line whose JSON result is returned.
    #[track_caller]
    pub(super) fn run_json(&self, line: &str) -> Value {
        self.json(line.split_whitespace())
    }

    #[track_caller]
    pub(super) fn add(&self, source: &Path, options: &[&str]) -> assert_cmd::assert::Assert {
        self.command(["plugin", "add"])
            .arg(source)
            .args(options)
            .assert()
            .success()
    }

    pub(super) fn status_source(&self, namespace: &str, extra_spec: &str) -> std::path::PathBuf {
        let source = self.source(namespace);
        write_status_plugin(&source, namespace, extra_spec);
        source
    }

    pub(super) fn install_status(&self, namespace: &str, extra_spec: &str, options: &[&str]) {
        self.add(&self.status_source(namespace, extra_spec), options);
    }

    pub(super) fn install_shapes(&self) {
        let source = self.source("shapes");
        write_fixture_plugin(&source);
        self.add(&source, &[]);
    }

    #[track_caller]
    pub(super) fn scaffold(&self, namespace: &str) -> std::path::PathBuf {
        let source = self.source(namespace);
        self.command(["plugin", "scaffold", namespace, "--dir"])
            .arg(&source)
            .assert()
            .success();
        source
    }

    /// Audit rows for one tool, as `(command, subcommand, target_type,
    /// target_id, status)`.
    pub(super) fn audit_rows(&self, tool: &str) -> Vec<(String, String, String, String, String)> {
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
pub(super) trait CheckedPluginOutput {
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

#[track_caller]
pub(super) fn write(path: &Path, contents: &str) {
    std::fs::write(path, contents).expect("write fixture file");
}

/// Rewrite the source's manifest.
#[track_caller]
pub(super) fn edit_manifest(source: &Path, edit: impl FnOnce(String) -> String) {
    let manifest = source.join(".orbit-plugin/plugin.yaml");
    let text = std::fs::read_to_string(&manifest).expect("read manifest");
    write(&manifest, &edit(text));
}

/// A plugin whose group and tool descriptions run to several sentences. The
/// group's first sentence is longer than a listing row may be; each second
/// sentence is the part only `--help` should print. Written into the source's
/// `.orbit-plugin/`.
pub(super) fn write_verbose_plugin(source: &Path) {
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
pub(super) fn write_fixture_plugin(source: &Path) {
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

/// A plugin whose parameter rows are hard to keep short: two share one long
/// `enum`, the longer-named one first, and two have descriptions of double-width
/// text. Written into the source's `.orbit-plugin/`.
pub(super) fn write_wide_row_plugin(source: &Path) {
    let root = write_shell_backend(
        source,
        "#!/bin/sh\nprintf '{\"ok\":true,\"output\":{}}\\n'\n",
    );
    let environments = "[development, integration, staging, production, disaster-recovery]";
    let prose = "Environment the release is read from or written to. ".repeat(3);
    let ideographs = "発行先の環境を指定します".repeat(10);
    let emoji = "⚠\u{fe0f}".repeat(80);
    std::fs::write(
        root.join("plugin.yaml"),
        format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: widerows\n  version: 0.1.0\n  \
             description: Long option rows.\nspec:\n  backend:\n    type: exec\n    \
             command: bin/backend.sh\n  tools:\n    - name: promote\n      \
             description: Promote a release.\n      execution_kind: read_only\n      \
             mcp_scope: workspace\n      input_schema:\n        type: object\n        \
             properties:\n          \
             source_environment_name: {{ type: string, enum: {environments}, description: \"{prose}\" }}\n          \
             to: {{ type: string, enum: {environments}, description: \"{prose}\" }}\n          \
             label: {{ type: string, description: \"{ideographs}\" }}\n          \
             notice: {{ type: string, description: \"{emoji}\" }}\n"
        ),
    )
    .expect("write manifest");
}

/// A plugin covering parameters without descriptions, a flag name wider than
/// the 100-column row cap, and enum parameters whose natural value headings
/// overflow the line. Written into the source's `.orbit-plugin/`.
pub(super) fn write_row_bounds_plugin(source: &Path) {
    let root = write_shell_backend(
        source,
        "#!/bin/sh\nprintf '{\"ok\":true,\"output\":{}}\\n'\n",
    );
    let environments = "[development, integration, staging, production, disaster-recovery]";
    let strategies = "[canary, blue, green, rolling, immediate]";
    std::fs::write(
        root.join("plugin.yaml"),
        format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: rowbounds\n  version: 0.1.0\n  \
             description: Option row bounds fixture.\nspec:\n  backend:\n    type: exec\n    \
             command: bin/backend.sh\n  tools:\n    - name: deploy\n      \
             description: Deploy a release.\n      execution_kind: read_only\n      \
             mcp_scope: workspace\n      input_schema:\n        type: object\n        \
             properties:\n          \
             target: {{ type: string }}\n          \
             force_apply: {{ type: boolean }}\n          \
             retries: {{ type: integer, description: \"   \" }}\n          \
             channel: {{ type: string, enum: [alpha, beta] }}\n          \
             very_long_plugin_flag_name_that_alone_fills_an_entire_one_hundred_column_help_row_all_by_itself_0123456789: {{ type: string, description: \"Flag whose full name alone exceeds the line cap.\" }}\n          \
             very_long_undescribed_flag_name_that_alone_fills_an_entire_one_hundred_column_help_row_by_itself_0123456789: {{ type: boolean }}\n          \
             deployment_target_environment_profile_name_for_production_rollout: {{ type: string, enum: {environments}, description: \"Environment profile whose natural value heading overflows the row.\" }}\n          \
             fallback_profile: {{ type: string, enum: {environments}, description: \"Fallback environment sharing the shortened value heading.\" }}\n          \
             very_long_second_enum_flag_name_that_alone_fills_an_entire_one_hundred_column_help_row_with_values_0123456789: {{ type: string, enum: {strategies} }}\n      \
             cli:\n        positional: [target]\n"
        ),
    )
    .expect("write manifest");
}

/// A one-tool plugin written into the source's `.orbit-plugin/`.
pub(super) fn write_status_plugin(source: &Path, namespace: &str, extra_spec: &str) {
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

#[track_caller]
pub(super) fn stdout_json(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "expected JSON on stdout: {error}\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[cfg(unix)]
pub(super) fn write_executable(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("program directory");
    }
    std::fs::write(path, body).expect("write program");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod program");
}

/// Every path beneath `root`, relative and sorted: what a tree holds, so a
/// write into it shows up as a difference.
pub(super) fn tree_listing(root: &Path) -> Vec<String> {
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

pub(super) fn copy_tree(from: &Path, to: &Path) {
    // Create directories owner-only (0o700 on Unix), whatever the caller's
    // umask: `create_dir_all` under umask 0002 would make the installed
    // plugin directories group-writable, which the product rightly refuses
    // (`<home>/.orbit/plugins` must be writable only by this user). This
    // mirrors the product installer's staging copy. File modes are
    // unaffected: `fs::copy` below keeps them, shim included.
    orbit_common::fs::io::create_private_dir_all(to).expect("create copy root");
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

#[track_caller]
pub(super) fn stderr_json(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stderr).unwrap_or_else(|parse_error| {
        panic!(
            "JSON error on stderr ({parse_error}): {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

pub(super) fn write_shell_backend(source: &Path, script: impl AsRef<[u8]>) -> std::path::PathBuf {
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

/// A one-case conformance plugin whose backend answers `world`.
#[cfg(unix)]
pub(super) fn write_greet_conformance_plugin(source: &Path, namespace: &str) {
    let root = write_shell_backend(
        source,
        "#!/bin/sh\ncat > /dev/null\nprintf '{\"ok\":true,\"output\":{\"subject\":\"world\"}}\\n'\n",
    );
    std::fs::create_dir_all(root.join("tests/conformance")).expect("create conformance dir");
    write_greet_conformance_files(&root, namespace);
}

#[cfg(unix)]
pub(super) fn write_greet_conformance_files(root: &Path, namespace: &str) {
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

#[cfg(unix)]
pub(super) fn write_rendered_program_source(source: &Path, extra_spec: &str, marker: &Path) {
    write_status_plugin(source, "linkkeep", extra_spec);
    let marker = marker.display();
    write_executable(
        &source.join(".orbit-plugin/bin/backend.sh"),
        &format!("#!/bin/sh\n: > '{marker}'\nprintf '{{\"ok\":true,\"output\":{{}}}}\\n'\n"),
    );
}

/// Admit the named variables to plugin backends in the fixture workspace.
#[cfg(unix)]
pub(super) fn admit_service_env(fixture: &Fixture, names: &[&str]) {
    let config = format!("[execution.env]\npass = {}\n", json!(names));
    write(&fixture.work.join(".orbit/config.toml"), &config);
}

/// Request an unsandboxed backend in the source manifest.
#[cfg(unix)]
pub(super) fn without_sandbox(source: &Path) {
    edit_manifest(source, |text| {
        text.replace("    type: exec\n", "    type: exec\n    sandbox: none\n")
    });
}

/// `plugin validate --render` of `source` with the synthetic credentials in
/// the caller's environment; no stream may carry the admitted token.
#[cfg(unix)]
#[track_caller]
pub(super) fn render_plugin_source(
    fixture: &Fixture,
    source: &Path,
    path_env: Option<&str>,
    workspace: &str,
    format: &str,
) -> std::process::Output {
    let mut command = fixture.command(["plugin", "validate"]);
    command
        .arg(source)
        .args(["--render", "--workspace", workspace, "--format", format])
        .envs(CREDENTIALS)
        .env("SERVICE_REGION", "fixture-east")
        .env("SERVICE_ECHO", CREDENTIALS[0].1);
    if let Some(path_env) = path_env {
        command.env("PATH", path_env);
    }
    let rendered = command.success_output();
    for bytes in [&rendered.stdout, &rendered.stderr] {
        assert!(
            !String::from_utf8_lossy(bytes).contains(CREDENTIALS[0].1),
            "{format} inspection must not disclose an admitted credential"
        );
    }
    rendered
}

/// The plain render masks each `redacted` variable and shows the region and
/// the workspace root.
#[cfg(unix)]
#[track_caller]
pub(super) fn assert_plain_render(
    rendered: &std::process::Output,
    workspace: &str,
    redacted: &[&str],
) {
    let text = String::from_utf8_lossy(&rendered.stdout);
    for name in redacted {
        assert!(text.contains(&format!("{name}=[REDACTED_ENV]")), "{text}");
    }
    assert!(text.contains("SERVICE_REGION=fixture-east"), "{text}");
    assert!(
        text.contains(&format!("ORBIT_WORKSPACE_ROOT={workspace}")),
        "{text}"
    );
}

#[cfg(unix)]
#[track_caller]
pub(super) fn assert_installed_program_unchanged(link: &Path, recorded: &Path) {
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
pub(super) fn assert_rendered_program_environment(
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
pub(super) fn assert_rendered_path(path: &str, link: &Path, programs_on_path: bool) {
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
pub(super) fn latest_plugin_test_row(fixture: &Fixture) -> Value {
    let rows = fixture.json(["audit", "list", "--limit", "1000", "--json"]);
    rows.as_array()
        .expect("audit rows")
        .iter()
        .filter(|row| row["command"] == "plugin" && row["subcommand"] == "test")
        .max_by_key(|row| row["id"].as_i64())
        .cloned()
        .expect("a plugin test audit row")
}

/// A conformance plugin whose one `probe` tool reads its configuration section
/// and whose single golden case, `defaults`, expects `expect` (YAML) back.
/// `extra_spec` is spliced in before the `config` block.
#[cfg(unix)]
pub(super) fn write_config_probe_plugin(
    source: &Path,
    name: &str,
    backend: &str,
    extra_spec: &str,
    defaults: &str,
    schema: &Value,
    expect: &str,
) -> std::path::PathBuf {
    let root = write_shell_backend(source, backend);
    for dir in ["tests/conformance", "schemas"] {
        std::fs::create_dir_all(root.join(dir)).expect("create plugin dir");
    }
    write(
        &root.join("plugin.yaml"),
        &format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {name}\n  version: 1.0.0\n  \
             description: Configuration fixture.\nspec:\n  backend:\n    type: exec\n    \
             command: bin/backend.sh\n{extra_spec}  config:\n    schema: schemas/config.json\n    \
             defaults: {defaults}\n  tools:\n    - name: probe\n      description: Probe \
             configuration.\n      execution_kind: read_only\n      mcp_scope: workspace\n  \
             tests: [tests/conformance/*.yaml]\n"
        ),
    );
    write(&root.join("schemas/config.json"), &schema.to_string());
    write(
        &root.join("tests/conformance/probe.yaml"),
        &format!(
            "schemaVersion: 1\nkind: PluginTest\ntests:\n  - name: defaults\n    tool: probe\n    \
             input: {{}}\n    expect:\n      output: {expect}\n"
        ),
    );
    root
}

/// A conformance fixture whose backend tries to write `marker`, outside every
/// root the plugin declares, before it answers. Under its declared sandbox the
/// write is refused; only a backend started with weaker containment leaves
/// the file behind.
#[cfg(target_os = "macos")]
pub(super) fn write_contained_conformance_plugin(source: &Path, namespace: &str, marker: &Path) {
    let root = write_shell_backend(
        source,
        format!(
            "#!/bin/sh\ncat > /dev/null\ntrue 2>/dev/null > '{}'\nprintf              '{{\"ok\":true,\"output\":{{\"subject\":\"world\"}}}}\\n'\n",
            marker.display()
        ),
    );
    std::fs::create_dir_all(root.join("tests/conformance")).expect("create conformance dir");
    write_greet_conformance_files(&root, namespace);
}
