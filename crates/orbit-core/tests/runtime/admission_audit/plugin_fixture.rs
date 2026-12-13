//! Shared plugin fixtures: a real Orbit root, and plugin directories written
//! outside it so `add` exercises the ordinary global-install path.

use orbit_core::runtime::OrbitRuntime;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const ISOLATED_CHILD_ENV: &str = "ORBIT_TEST_PLUGIN_FIXTURE_CHILD";

/// The line prefixes a passing test prints when it did not run a path this
/// host cannot confine (`docs/development/testing.md`). The launcher captures
/// the child's output, so it repeats these lines on its own stderr, past
/// libtest's capture, or a passing child would hide its skip from the gate.
const HOST_NOTICE_PREFIXES: [&str; 4] = ["SKIP:", "DEFERRED:", "skipping:", "skipping "];

/// Run a mutable plugin test in an exact child of the test binary. The parent
/// never changes its environment or opens a fixture runtime.
pub(crate) fn enter_isolated_child(module: &str, test: &str) -> bool {
    let module = module
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(module);
    let exact_test = format!("{module}::{test}");
    if std::env::var(ISOLATED_CHILD_ENV).ok().as_deref() == Some(&exact_test) {
        return true;
    }

    let home = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("isolated plugin fixture home");
    let mut child = Command::new(std::env::current_exe().expect("test executable"));
    clear_child_authority(&mut child);
    let output = child
        .args(["--exact", &exact_test, "--nocapture", "--test-threads=1"])
        .env(ISOLATED_CHILD_ENV, &exact_test)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path())
        .output()
        .expect("run isolated plugin fixture");
    assert_child_passed(&output, &exact_test);
    false
}

/// Clear the authority inherited by any re-executed plugin test before its
/// deliberate fixture variables are set. The worker requirement, plugin
/// broker socket, and managed scratch path are separate from the shared list.
pub(crate) fn clear_child_authority(child: &mut Command) {
    orbit_common::test_env::clear_inherited_authority(|name| {
        child.env_remove(name);
    });
    child.env_remove("ORBIT_WORKER_CONTEXT_REQUIRED");
    child.env_remove("ORBIT_PLUGIN_BROKER");
    child.env_remove("ORBIT_SCRATCH_DIR");
}

pub(crate) fn assert_child_passed(output: &Output, exact_test: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "isolated plugin test `{exact_test}` failed:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains(&format!("test {exact_test} ... ok"))
            && stdout.contains("test result: ok. 1 passed;"),
        "isolated plugin child must execute exactly `{exact_test}`:\n{stdout}\n{stderr}"
    );
    forward_host_notices(&stdout, &stderr);
}

pub(crate) struct PluginFixture {
    // Keep HOME inside the disposable child while add/enable/sync tests run.
    _home_env: orbit_common::test_env::ScopedEnv,
    pub(crate) _root: TempDir,
    pub(crate) global_root: PathBuf,
    pub(crate) workspace_root: PathBuf,
    pub(crate) repo_root: PathBuf,
    /// Somewhere outside the repository to write plugin sources.
    pub(crate) sources: PathBuf,
    pub(crate) runtime: OrbitRuntime,
}

impl PluginFixture {
    pub(crate) fn new() -> Self {
        Self::build(false)
    }

    fn build(behind_symlink: bool) -> Self {
        assert!(
            std::env::var_os(ISOLATED_CHILD_ENV).is_some(),
            "mutable plugin fixtures must run through enter_isolated_child"
        );
        let root =
            tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).expect("create fixture HOME");
        let home_str = home.to_str().expect("utf8 fixture HOME");
        let home_env = orbit_common::test_env::scoped([
            ("HOME", Some(home_str)),
            ("USERPROFILE", Some(home_str)),
        ]);
        let base = if behind_symlink {
            let real = root.path().join("real");
            std::fs::create_dir_all(&real).expect("create real fixture root");
            let linked = root.path().join("linked");
            #[cfg(unix)]
            std::os::unix::fs::symlink(&real, &linked).expect("link the fixture root");
            linked
        } else {
            root.path().to_path_buf()
        };
        let global_root = base.join("global");
        let repo_root = base.join("repo");
        let workspace_root = repo_root.join(".orbit");
        let sources = base.join("sources");
        for dir in [&global_root, &workspace_root, &sources] {
            std::fs::create_dir_all(dir).expect("create fixture dir");
        }
        let runtime = orbit_core::composition::from_roots(&global_root, &workspace_root)
            .expect("build runtime");
        Self {
            _home_env: home_env,
            _root: root,
            global_root,
            workspace_root,
            repo_root,
            sources,
            runtime,
        }
    }

    /// Rebuild the runtime so a newly installed plugin reaches the registry,
    /// exactly as the next `orbit` invocation would.
    pub(crate) fn reopen(&self) -> OrbitRuntime {
        orbit_core::composition::from_roots(&self.global_root, &self.workspace_root)
            .expect("reopen runtime")
    }

    /// Call one plugin tool through the audited dispatch this runtime uses,
    /// with the activity allowlist pinned to that tool so a managed
    /// executor's inherited envelope cannot decide the outcome.
    pub(crate) fn call(
        &self,
        runtime: &OrbitRuntime,
        tool: &str,
    ) -> Result<serde_json::Value, orbit_common::OrbitError> {
        self.call_with_input(runtime, tool, serde_json::json!({}))
    }

    /// Same audited dispatch as [`Self::call`], with a caller-supplied input.
    pub(crate) fn call_with_input(
        &self,
        runtime: &OrbitRuntime,
        tool: &str,
        input: serde_json::Value,
    ) -> Result<serde_json::Value, orbit_common::OrbitError> {
        // `execute_tool_command` builds an empty session and reads the process
        // envelope. CI has no TTY and no agent identity, so that caller
        // resolves as `unknown` and the identification floor refuses even a
        // read-only plugin tool. Name the caller here — `agent` is the floor
        // `plugin.tool.read_only` already admits — rather than depending on
        // the runner's environment.
        orbit_core::adapter::command::execute_tool_command_with_session_context(
            runtime.run(),
            tool,
            input,
            None,
            None,
            ToolSessionContext {
                effective_capabilities: BTreeSet::from([McpCapability::Agent]),
                ..ToolSessionContext::default()
            },
        )
    }

    /// A minimal working plugin directory under `sources`.
    pub(crate) fn write_plugin(&self, spec: PluginSpecFixture<'_>) -> PathBuf {
        let root = self.sources.join(spec.dir);
        write_plugin_at(&root, spec)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PluginSpecFixture<'a> {
    pub(crate) dir: &'a str,
    pub(crate) name: &'a str,
    pub(crate) version: &'a str,
    /// `spec.requires.orbit`, when the fixture pins one.
    pub(crate) requires_orbit: Option<&'a str>,
    pub(crate) requires_host_api: Option<u32>,
    /// `spec.requires.programs`, as a YAML flow list.
    pub(crate) requires_programs: Option<&'a str>,
    pub(crate) verb: &'a str,
    /// A `spec.permissions:` block, indented for the manifest.
    pub(crate) permissions: Option<&'a str>,
    /// `spec.backend.sandbox`, when the fixture declares one.
    pub(crate) sandbox: Option<&'a str>,
    /// Replacement backend script; the default echoes its envelope back.
    pub(crate) backend: Option<&'a str>,
    /// The tool's `output_schema` body, indented for the manifest.
    pub(crate) output_schema: Option<&'a str>,
    /// `spec.secrets` entries, indented for the manifest.
    pub(crate) secrets: Option<&'a str>,
}

impl<'a> PluginSpecFixture<'a> {
    pub(crate) fn new(dir: &'a str, name: &'a str) -> Self {
        Self {
            dir,
            name,
            version: "1.0.0",
            requires_orbit: None,
            requires_host_api: None,
            requires_programs: None,
            verb: "hello",
            permissions: None,
            sandbox: None,
            backend: None,
            output_schema: None,
            secrets: None,
        }
    }

    /// Declare `spec.secrets` (list entries indented four spaces).
    pub(crate) fn declaring_secrets(mut self, entries: &'a str) -> Self {
        self.secrets = Some(entries);
        self
    }

    /// Request `fs.write` under the plugin's own state directory.
    pub(crate) fn requesting_fs_write(mut self) -> Self {
        self.permissions = Some("  permissions:\n    fs:\n      write: [\"{{plugin_state}}\"]\n");
        self
    }
}

/// Write a plugin whose backend echoes its input back, so a test can prove the
/// call reached the process. `source` is the plugin source; the plugin goes in
/// its `.orbit-plugin/`, and that plugin root is returned.
pub(crate) fn write_plugin_at(source: &Path, spec: PluginSpecFixture<'_>) -> PathBuf {
    let root = &orbit_types::plugin::plugin_root_in(source);
    std::fs::create_dir_all(root.join("bin")).expect("create plugin bin dir");
    let backend = root.join("bin/backend.sh");
    std::fs::write(
        &backend,
        spec.backend.unwrap_or(
            "#!/bin/sh\ninput=$(cat)\nprintf '{\"ok\":true,\"output\":{\"plugin\":\"%s\",\"envelope\":%s}}\\n' \"$ORBIT_PLUGIN\" \"$input\"\n",
        ),
    )
    .expect("write backend");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
            .expect("chmod backend");
    }
    let mut requires = String::new();
    if let Some(range) = spec.requires_orbit {
        requires.push_str(&format!("    orbit: \"{range}\"\n"));
    }
    if let Some(host_api) = spec.requires_host_api {
        requires.push_str(&format!("    host_api: {host_api}\n"));
    }
    if let Some(programs) = spec.requires_programs {
        requires.push_str(&format!("    programs: {programs}\n"));
    }
    let requires_block = if requires.is_empty() {
        String::new()
    } else {
        format!("  requires:\n{requires}")
    };
    let sandbox = spec
        .sandbox
        .map(|sandbox| format!("    sandbox: {sandbox}\n"))
        .unwrap_or_default();
    let manifest = format!(
        "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {name}\n  version: {version}\n  description: Fixture plugin.\nspec:\n{requires_block}  backend:\n    type: exec\n    command: bin/backend.sh\n{sandbox}{permissions}  tools:\n    - name: {verb}\n      description: Say hello.\n      execution_kind: read_only\n      mcp_scope: workspace\n      input_schema:\n        type: object\n        properties:\n          subject: {{ type: string, description: Who to greet. }}\n",
        name = spec.name,
        version = spec.version,
        verb = spec.verb,
        permissions = spec.permissions.unwrap_or_default(),
    );
    let manifest = match spec.output_schema {
        Some(schema) => format!("{manifest}      output_schema:\n{schema}"),
        None => manifest,
    };
    let manifest = match spec.secrets {
        Some(entries) => format!("{manifest}  secrets:\n{entries}"),
        None => manifest,
    };
    std::fs::write(root.join("plugin.yaml"), manifest).expect("write manifest");
    root.clone()
}

#[expect(
    clippy::disallowed_methods,
    reason = "a child's skip notice must bypass test output capture"
)]
fn forward_host_notices(stdout: &str, stderr: &str) {
    use std::io::Write;
    let mut sink = std::io::stderr();
    for line in stdout.lines().chain(stderr.lines()) {
        let line = line.trim_start();
        if HOST_NOTICE_PREFIXES
            .iter()
            .any(|prefix| line.starts_with(prefix))
        {
            let _ = writeln!(sink, "{line}");
        }
    }
}
