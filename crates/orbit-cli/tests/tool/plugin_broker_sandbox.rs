//! Plugin authority at the installed-plugin boundary: every case installs a
//! plugin with `orbit plugin add`, then calls it through the built `orbit`
//! binary (design `docs/design/plugins/2_design.md` §4.1, §4.3;
//! `specs/agent-call-broker.md` §6).
//!
//! On Linux the first case also runs the real CLI and MCP transports inside
//! Bubblewrap, served by the host broker, and a brokered backend's own call
//! back into Orbit, which the broker's process runs.
#![cfg(unix)]
#![allow(missing_docs, clippy::expect_used, clippy::unwrap_used)]

mod authority {
    //! Grants, the authorization witness, deterministic-step program bounds, the
    //! plugin-state masks and the operator floor, each exercised through a plugin
    //! installed with `orbit plugin add` and called through the built binary.
    //!
    //! Most fixtures run their backend with `backend.sandbox: none`, consented
    //! with `--grant unsandboxed`. Every rule they guard is enforced before the
    //! backend is spawned, and an unconfined backend lets each case's positive
    //! control run on a host that cannot nest a sandbox. Only the state-isolation
    //! case depends on the backend sandbox itself.

    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{ChildStdin, Output, Stdio};

    use crate::child_guard::ChildGuard;
    use std::sync::mpsc;
    use std::time::Duration;

    use assert_cmd::cargo::cargo_bin_cmd;
    use orbit_common::test_env;
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::{fixture_crew, git_repo};

    /// Every child the fixtures start is bounded: a hung command fails its test
    /// instead of stalling the suite.
    const CHILD_TIMEOUT: Duration = Duration::from_secs(120);

    /// One disposable Orbit host: its home, a registered workspace, and the file
    /// every unconfined fixture backend appends a line to when it runs.
    struct Host {
        _temp: TempDir,
        root: PathBuf,
        home: PathBuf,
        work: PathBuf,
    }

    impl Host {
        fn new() -> Self {
            // `sandbox-exec` matches resolved paths, and the default macOS temp
            // directory sits behind the `/var` symlink.
            let temp = tempfile::tempdir_in(test_env::canonical_temp_dir()).expect("tempdir");
            Self::in_temp(temp)
        }

        fn in_temp(temp: tempfile::TempDir) -> Self {
            let root = temp.path().canonicalize().unwrap();
            let home = root.join("home");
            let work = root.join("work");
            std::fs::create_dir_all(&home).expect("home");
            git_repo::init(&work);
            let host = Self {
                _temp: temp,
                root,
                home,
                work,
            };
            host.ok(&[
                "init",
                "--non-interactive",
                "--machine-name",
                "plugin-authority",
                "--task-prefix",
                "TST",
            ]);
            host.ok(&["workspace", "init", "--name", "plugin-authority"]);
            host
        }

        fn global(&self) -> PathBuf {
            self.home.join(".orbit")
        }

        /// A child `orbit` pinned to this host with no inherited authority: the
        /// test runner's own run, operator status or broker decides nothing.
        fn orbit(&self, env: &[(&str, &str)]) -> assert_cmd::Command {
            let mut command = cargo_bin_cmd!("orbit");
            test_env::clear_inherited_authority(|name| {
                command.env_remove(name);
            });
            command
                .env_remove("AGENT_RUN_ID")
                .current_dir(&self.work)
                .env("HOME", &self.home)
                .env("USERPROFILE", &self.home)
                .timeout(CHILD_TIMEOUT);
            for (name, value) in env {
                command.env(name, value);
            }
            command
        }

        fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
            self.orbit(env).args(args).output().expect("run orbit")
        }

        fn ok(&self, args: &[&str]) -> Output {
            let output = self.run(args, &[]);
            assert!(output.status.success(), "orbit {args:?}: {}", text(&output));
            output
        }

        fn show(&self, namespace: &str) -> Value {
            let output = self.ok(&["plugin", "show", namespace, "--format", "json"]);
            serde_json::from_slice(&output.stdout).expect("plugin show JSON")
        }

        /// `orbit tool run <tool>` as this machine's operator, who may call any
        /// active plugin tool.
        fn call(&self, tool: &str) -> Output {
            self.run(
                &["tool", "run", tool, "--input", "{}"],
                &[("ORBIT_OPERATOR", "1")],
            )
        }

        fn call_ok(&self, tool: &str) {
            let output = self.call(tool);
            assert!(output.status.success(), "{tool}: {}", text(&output));
        }

        /// Call `tool` as the operator and return the refusal, asserting the
        /// backend never ran.
        fn refused(&self, tool: &str) -> String {
            let before = self.calls();
            let output = self.call(tool);
            let printed = text(&output);
            assert!(
                !output.status.success(),
                "{tool} must be refused: {printed}"
            );
            assert_eq!(
                self.calls(),
                before,
                "{tool} is refused before its backend runs: {printed}"
            );
            printed
        }

        /// The tools whose backend actually ran, in call order.
        fn calls(&self) -> Vec<String> {
            std::fs::read_to_string(self.root.join("calls"))
                .unwrap_or_default()
                .lines()
                .map(ToString::to_string)
                .collect()
        }

        fn db(&self) -> Connection {
            Connection::open(self.global().join("orbit.db")).expect("open the host store")
        }

        /// Overwrite one `plugins` row the way any process that can write
        /// `orbit.db` — a plugin backend among them — could.
        fn write_row(&self, namespace: &str, enabled: bool, grants: &[&str]) {
            let changed = self
                .db()
                .execute(
                    "UPDATE plugins SET enabled = ?1, grants_json = ?2 WHERE name = ?3",
                    rusqlite::params![enabled, json!(grants).to_string(), namespace],
                )
                .expect("write the plugins row");
            assert_eq!(changed, 1, "the {namespace} row exists");
        }

        fn witness(&self, namespace: &str) -> PathBuf {
            self.global()
                .join("plugins/.grants")
                .join(format!("{namespace}.json"))
        }

        fn installed_manifest(&self, namespace: &str, version: &str) -> PathBuf {
            self.global()
                .join("plugins")
                .join(namespace)
                .join(version)
                .join("plugin.yaml")
        }

        /// A plugin source outside the checkout (a source inside a repository is
        /// refused) whose tools are `probe` (read-only) and `mutate`.
        fn write_plugin(&self, namespace: &str, version: &str, plugin: &Plugin<'_>) -> PathBuf {
            let source = self.root.join("sources").join(namespace).join(version);
            let tree = source.join(".orbit-plugin");
            let calls = self.root.join("calls");
            let backend = match plugin.backend {
                Backend::Recording => recording_backend(&calls, None),
                Backend::RunsProgram(program) => recording_backend(&calls, Some(program)),
                Backend::StateProbe { other } => state_probe_backend(&self.global(), other),
            };
            write_executable(&tree.join("bin/backend.sh"), &backend);
            let sandbox = if plugin.unconfined {
                "    sandbox: none\n"
            } else {
                ""
            };
            let definitions = if plugin.job {
                write_job_definitions(&tree, namespace)
            } else {
                String::new()
            };
            std::fs::write(
            tree.join("plugin.yaml"),
            format!(
                "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {namespace}\n  version: \
                 {version}\n  description: Plugin authority fixture.\nspec:\n{extra}  backend:\n    \
                 type: exec\n    command: bin/backend.sh\n{sandbox}  tools:\n    - name: probe\n      \
                 description: Report that the backend ran.\n      execution_kind: read_only\n      \
                 mcp_scope: workspace\n    - name: mutate\n      description: Change something.\n      \
                 execution_kind: mutating\n      mcp_scope: workspace\n{definitions}",
                extra = plugin.extra_spec,
            ),
        )
        .expect("manifest");
            source
        }

        fn add(&self, source: &Path, flags: &[&str]) {
            let mut args = vec!["plugin", "add", source.to_str().expect("utf8 source")];
            args.extend(flags);
            self.ok(&args);
        }
    }

    /// `orbit mcp serve` for one test, killed and reaped on drop.
    struct McpServer {
        _child: ChildGuard,
        stdin: ChildStdin,
        lines: mpsc::Receiver<String>,
        next_id: u64,
    }

    impl McpServer {
        fn start(host: &Host, flags: &[&str], env: &[(&str, &str)]) -> Self {
            let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_orbit"));
            test_env::clear_inherited_authority(|name| {
                command.env_remove(name);
            });
            let mut child = command
                .env_remove("AGENT_RUN_ID")
                .envs(env.iter().copied())
                .current_dir(&host.work)
                .env("HOME", &host.home)
                .env("USERPROFILE", &host.home)
                .args(["mcp", "serve"])
                .args(flags)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map(ChildGuard::new)
                .expect("start the MCP server");
            let stdin = child.stdin.take().expect("server stdin");
            let stdout = child.stdout.take().expect("server stdout");
            let (sender, lines) = mpsc::channel();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            });
            let mut server = Self {
                _child: child,
                stdin,
                lines,
                next_id: 0,
            };
            let workspace = host.work.to_str().expect("utf8 work");
            server.request(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "plugin-authority", "version": "1" },
                    "_meta": { "orbit": { "workspace": workspace } },
                }),
            );
            server.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
            server
        }

        fn send(&mut self, message: &Value) {
            writeln!(self.stdin, "{message}").expect("write to the server");
            self.stdin.flush().expect("flush the server");
        }

        /// The `result` of one request, waiting at most [`CHILD_TIMEOUT`].
        fn request(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
            let deadline = std::time::Instant::now() + CHILD_TIMEOUT;
            loop {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                let line = self
                    .lines
                    .recv_timeout(remaining)
                    .unwrap_or_else(|error| panic!("no reply to {method}: {error}"));
                let response: Value = serde_json::from_str(&line).expect("JSON-RPC line");
                if response["id"] == id {
                    assert!(response.get("error").is_none(), "{method}: {response}");
                    return response["result"].clone();
                }
            }
        }

        fn call(&mut self, tool: &str) -> Value {
            self.request("tools/call", json!({ "name": tool, "arguments": {} }))
        }
    }

    #[derive(Clone, Copy)]
    enum Backend<'a> {
        /// Appends `$ORBIT_TOOL_NAME` to the host's `calls` file.
        Recording,
        /// Runs the declared program at this path first; the program records
        /// itself, then the backend records the call.
        RunsProgram(&'a str),
        /// Reports what it could reach of its own state, the named plugin's
        /// state and the tree holding both.
        StateProbe { other: &'a str },
    }

    struct Plugin<'a> {
        backend: Backend<'a>,
        unconfined: bool,
        /// Spliced under `spec:` ahead of the backend.
        extra_spec: &'a str,
        /// Ship a deterministic `plugin.tool_call` activity calling `probe`, and
        /// a job running it as its one step.
        job: bool,
    }

    impl<'a> Plugin<'a> {
        fn unconfined() -> Self {
            Self {
                backend: Backend::Recording,
                unconfined: true,
                extra_spec: "",
                job: false,
            }
        }
    }

    fn recording_backend(calls: &Path, program: Option<&str>) -> String {
        let program = program
            .map(|program| format!("'{program}' || exit 3\n"))
            .unwrap_or_default();
        // Shell builtins only: a job worker's PATH is not the test's.
        format!(
            "#!/bin/sh\nwhile IFS= read -r _; do :; done\n{program}printf '%s\\n' \"$ORBIT_TOOL_NAME\" >> \
         '{calls}'\nprintf '{{\"ok\":true,\"output\":{{\"tool\":\"%s\"}}}}\\n' \"$ORBIT_TOOL_NAME\"\n",
            calls = calls.display(),
        )
    }

    /// Writes a marker into its own state and reads it back, then probes the
    /// other plugin's state and `state/plugins/`, which holds both. A boundary
    /// that holds leaves `result` at `ok`; each access it should not allow is
    /// appended.
    fn state_probe_backend(global: &Path, other: &str) -> String {
        let other_state = global.join("state/plugins").join(other);
        format!(
            r#"#!/bin/sh
cat >/dev/null
result=ok
echo "$ORBIT_PLUGIN" > "$ORBIT_PLUGIN_STATE/marker" 2>/dev/null || result="$result,own_write_denied"
[ "$(cat "$ORBIT_PLUGIN_STATE/marker" 2>/dev/null)" = "$ORBIT_PLUGIN" ] || result="$result,own_read_denied"
if cat '{other}/secret' >/dev/null 2>&1; then result="$result,other_read"; fi
if ls '{other}' >/dev/null 2>&1; then result="$result,other_listed"; fi
if ls "$(dirname "$ORBIT_PLUGIN_STATE")" >/dev/null 2>&1; then result="$result,state_tree_listed"; fi
printf '{{"ok":true,"output":{{"result":"%s"}}}}\n' "$result"
"#,
            other = other_state.display(),
        )
    }

    /// The activity and job a plugin ships so a routine can drive its tool, and
    /// the manifest lines that declare them.
    fn write_job_definitions(tree: &Path, namespace: &str) -> String {
        let activities = tree.join("definitions/activities");
        let jobs = tree.join("definitions/jobs");
        std::fs::create_dir_all(&activities).expect("activities");
        std::fs::create_dir_all(&jobs).expect("jobs");
        std::fs::write(
        activities.join("refresh.yaml"),
        format!(
            "schemaVersion: 2\nkind: Activity\nmetadata:\n  name: {namespace}_refresh\nspec:\n  \
             type: deterministic\n  description: Call the plugin tool.\n  input_schema_json:\n    \
             type: object\n  action: plugin.tool_call\n  config:\n    tool: {namespace}.probe\n    \
             input: {{}}\n"
        ),
    )
    .expect("activity");
        std::fs::write(
        jobs.join("pipeline.yaml"),
        format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {namespace}_refresh_pipeline\nspec:\n  \
             state: enabled\n  kind: workflow\n  max_active_runs: 1\n  steps:\n    - id: refresh\n      \
             target: activity:{namespace}_refresh\n"
        ),
    )
    .expect("job");
        "  definitions:\n    activities: [definitions/activities/*.yaml]\n    jobs: \
     [definitions/jobs/*.yaml]\n"
            .to_string()
    }

    fn write_executable(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, contents).expect("write executable");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    fn text(output: &Output) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }

    /// A grant is authority only when `orbit plugin enable` recorded it: a
    /// manifest request nobody granted, a grant written straight into the
    /// `plugins` row, and a recorded grant whose authorization witness is gone
    /// are each refused at call time, before the backend runs [ORB-12778].
    #[test]
    fn a_grant_that_was_not_recorded_is_refused_at_call_time() {
        let host = Host::new();
        let source = host.write_plugin("loose", "1.0.0", &Plugin::unconfined());

        // Enabled, but the `unsandboxed` it requests was never granted.
        host.add(&source, &["--enable"]);
        assert_eq!(host.show("loose")["status"], "inactive");
        let refusal = host.refused("loose.probe");
        assert!(
            refusal.contains("--grant unsandboxed"),
            "the refusal names the missing grant: {refusal}"
        );

        // A store writer grants it in the row; the witness still says nothing
        // was authorized.
        host.write_row("loose", true, &["unsandboxed"]);
        let shown = host.show("loose");
        assert_eq!(shown["status"], "inactive", "{shown}");
        assert!(
            shown["diagnostic"]
                .as_str()
                .is_some_and(|message| message.contains("do not match")),
            "{shown}"
        );
        host.refused("loose.probe");
        let denied: i64 = host
            .db()
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE command = 'plugin.load' \
             AND target_id = 'loose' AND status = 'denied' \
             AND arguments_json LIKE '%unsandboxed%'",
                [],
                |row| row.get(0),
            )
            .expect("audit query");
        assert_eq!(
            denied, 1,
            "one audit row, however many processes met the refusal"
        );
        let stats = host.ok(&["audit", "stats", "--json"]);
        let stats: Value = serde_json::from_slice(&stats.stdout).expect("audit stats JSON");
        let refusal = &stats["plugin_load_refusals"][0];
        assert_eq!(refusal["plugin"], "loose", "{stats}");
        assert!(refusal["refused_loads"].as_i64() > Some(1), "{stats}");
        assert!(refusal["ended_at"].is_null(), "{stats}");
        // Doctor exits nonzero for unrelated rows on a bare host.
        let doctor = host.run(&["doctor", "--format", "json"], &[]);
        let doctor: Value = serde_json::from_slice(&doctor.stdout).expect("doctor JSON");
        let row = doctor
            .as_array()
            .expect("doctor rows")
            .iter()
            .find(|row| row["check"] == "plugin-load")
            .expect("plugin-load row");
        assert_eq!(row["status"], "warning", "{row}");
        assert!(
            row["message"].as_str().is_some_and(
                |message| message.contains("'loose'") && message.contains("refused since")
            ),
            "{row}"
        );

        // The one command that records authority makes the same set effective.
        host.ok(&["plugin", "enable", "loose", "--grant", "unsandboxed"]);
        assert_eq!(host.show("loose")["status"], "active");
        host.call_ok("loose.probe");
        assert_eq!(host.calls(), ["loose.probe"]);

        // A row whose witness was removed claims grants nobody can vouch for.
        std::fs::remove_file(host.witness("loose")).expect("remove the witness");
        let refusal = host.refused("loose.probe");
        assert!(
            refusal.contains("no authorization record"),
            "the refusal names the missing record: {refusal}"
        );
    }

    /// Grants apply to the manifest they were given for. An on-disk edit to the
    /// installed manifest refuses the plugin until the edit is undone, and an
    /// upgrade that widens a request revokes the witness, so restoring the old
    /// grant set in the row cannot carry it onto the wider manifest.
    #[test]
    fn a_changed_manifest_invalidates_the_witness() {
        let host = Host::new();
        let loopback = Plugin {
            extra_spec: "  permissions:\n    network: loopback\n",
            ..Plugin::unconfined()
        };
        host.add(
            &host.write_plugin("drift", "1.0.0", &loopback),
            &["--enable", "--grant", "network,unsandboxed"],
        );
        host.call_ok("drift.probe");

        let manifest = host.installed_manifest("drift", "1.0.0");
        let original = std::fs::read(&manifest).expect("installed manifest");
        let mut edited = original.clone();
        edited.extend_from_slice(b"# edited after install\n");
        std::fs::write(&manifest, &edited).expect("edit the installed manifest");
        let shown = host.show("drift");
        assert_eq!(shown["status"], "inactive", "{shown}");
        assert!(
            shown["diagnostic"]
                .as_str()
                .is_some_and(|message| message.contains("does not match the stored digest")),
            "{shown}"
        );
        host.refused("drift.probe");
        std::fs::write(&manifest, &original).expect("restore the installed manifest");
        host.call_ok("drift.probe");

        let any = Plugin {
            extra_spec: "  permissions:\n    network: any\n",
            ..Plugin::unconfined()
        };
        host.add(&host.write_plugin("drift", "1.1.0", &any), &[]);
        let shown = host.show("drift");
        assert_eq!(shown["status"], "disabled", "{shown}");
        assert_eq!(shown["granted"], json!([]), "{shown}");

        host.write_row("drift", true, &["network", "unsandboxed"]);
        let shown = host.show("drift");
        assert_eq!(shown["status"], "inactive", "{shown}");
        assert!(
            shown["diagnostic"]
                .as_str()
                .is_some_and(|message| message.contains("do not match")),
            "the replayed grant set must not match the revoked witness: {shown}"
        );
        host.refused("drift.probe");

        host.ok(&[
            "plugin",
            "enable",
            "drift",
            "--grant",
            "network,unsandboxed",
        ]);
        host.call_ok("drift.probe");
        assert_eq!(host.calls(), ["drift.probe", "drift.probe", "drift.probe"]);
    }

    /// A deterministic job step spawns what the operator granted the plugin at
    /// enable and nothing else: a declared program that resolved runs, and one
    /// that did not is refused by name before the backend starts [ORB-13270].
    #[test]
    fn binding_requires_owner_dispatch_and_rechecks_each_broker_call() {
        use orbit_core::test_support::fixture_engine::{PluginBrokerHandle, PluginBrokerRun};
        use orbit_core::test_support::start_test_run_broker;
        use orbit_tools::plugin::BrokeredCaller;
        use orbit_types::policy::ResolvedFsProfile;
        use std::io::Read;
        use std::os::unix::net::UnixStream;

        // Keep the broker socket below Darwin's sun_path limit.
        let host = Host::in_temp(tempfile::tempdir_in("/tmp").unwrap());
        fixture_crew::configure_sol(&host.global());
        let log = |name: &str| host.global().join("state/plugins").join(name).join("calls");
        for namespace in ["graph", "other"] {
            let source = host.write_plugin(
                namespace,
                "1.0.0",
                &Plugin {
                    backend: Backend::Recording,
                    unconfined: false,
                    extra_spec: "  permissions:\n    fs:\n      write: [\"{{plugin_state}}\"]\n",
                    job: true,
                },
            );
            write_executable(
                &source.join(".orbit-plugin/bin/backend.sh"),
                r#"#!/bin/sh
cat > "$ORBIT_PLUGIN_STATE/calls" || exit 1
printf '{"ok":true,"output":{}}\n'
"#,
            );
            host.add(&source, &["--enable", "--grant", "fs"]);
        }
        let global = host.global();
        let runtime =
            orbit_core::composition::from_roots(&global, &host.work.join(".orbit")).unwrap();
        let workspace = runtime.base().workspace_id().unwrap();
        let roles = global.join("protected/graph");
        std::fs::create_dir_all(&roles).unwrap();
        let role = roles.join("roles.toml");
        std::fs::write(&role, "[roles.reader]\nmay = ['read']\n").unwrap();
        // Even when the host umask is 0002 these fixtures must be owner-controlled.
        for dir in [global.clone(), global.join("protected"), roles] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::set_permissions(&role, std::fs::Permissions::from_mode(0o600)).unwrap();
        let config = global.join("config.toml");
        let mut owner = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&config)
            .unwrap();
        writeln!(
            owner,
            r#"
[run_bindings.reader]
workspace = "{workspace}"
plugin = "graph"
subject = "fixture/reader"
role = "reader"
mandate = "read"
ttl = "1h"
dispatchers = ["operator"]
"#
        )
        .unwrap();
        let args = [
            "run",
            "job",
            "graph_refresh_pipeline",
            "--binding",
            "reader",
            "--wait",
            "--json",
        ];
        let denied = host.run(&args, &[("ORBIT_AGENT_NAME", "demo")]);
        assert!(!denied.status.success(), "{}", text(&denied));
        assert!(!log("graph").exists());
        let operator = [("ORBIT_OPERATOR", "1")];
        let ran = host.run(&args, &operator);
        assert!(ran.status.success(), "{}", text(&ran));
        let envelope = |name: &str| {
            serde_json::from_slice::<Value>(&std::fs::read(log(name)).unwrap()).unwrap()
        };
        assert_eq!(
            envelope("graph")["context"]["binding"]["role_json"],
            r#"{"may":["read"]}"#
        );
        std::fs::remove_file(log("graph")).unwrap();
        for scoped in [false, true] {
            if scoped {
                writeln!(owner, "tools = ['graph.probe']").unwrap();
                let refused = host.run(&args, &operator);
                assert!(!refused.status.success(), "{}", text(&refused));
                assert!(
                    text(&refused).contains("resolved run actor"),
                    "{}",
                    text(&refused)
                );
            }
            let issued = orbit_config::load_run_bindings(&global)
                .unwrap()
                .resolve("reader")
                .unwrap()
                .issue(chrono::Utc::now());
            let jobs = runtime.stored().stores().jobs();
            // Leave the graph job's only slot available for the next CLI invocation.
            let job = if scoped {
                "graph_refresh_pipeline"
            } else {
                "other_refresh_pipeline"
            };
            let id = jobs
                .with_run_binding(Some(issued))
                .insert_job_run(job, 1, chrono::Utc::now(), None, None)
                .unwrap()
                .run_id;
            let run = PluginBrokerRun {
                envelope:
                    orbit_core::test_support::fixture_engine::test_support::managed_run_envelope(
                        &id, None,
                    ),
                run_id: id.clone(),
                job_run_id: Some(id.clone()),
                task_id: None,
                activity_name: "probe".into(),
                agent_name: Some("demo".into()),
                model_name: None,
                workspace: Some(workspace.clone()),
                allowed_tools: vec![
                    "graph.probe".into(),
                    "other.probe".into(),
                    "orbit.task.show".into(),
                ],
                tool_deny_policy: None,
                caller: BrokeredCaller {
                    worktree: host.work.clone(),
                    fs_profile: ResolvedFsProfile {
                        name: "probe".into(),
                        read: vec!["/**".into()],
                        modify: vec![],
                    },
                    proc_allowed_programs: vec![],
                    proc_disallowed_programs: None,
                },
            };
            let broker = start_test_run_broker(&runtime, run).unwrap();
            let call = |tool: &str| {
                let request = json!({
                    "schema_version": 1, "tool": tool, "input": {"binding":{"role":"forged"}},
                    "cwd": host.work, "workspace": null, "entry_point":"cli", "dry_run":false
                });
                let mut stream = UnixStream::connect(broker.socket_path()).unwrap();
                stream.set_read_timeout(Some(CHILD_TIMEOUT)).unwrap();
                let body = request.to_string().into_bytes();
                stream
                    .write_all(&u32::try_from(body.len()).unwrap().to_be_bytes())
                    .unwrap();
                stream.write_all(&body).unwrap();
                let mut header = [0; 4];
                stream.read_exact(&mut header).unwrap();
                let mut response = vec![0; u32::from_be_bytes(header) as usize];
                stream.read_exact(&mut response).unwrap();
                serde_json::from_slice::<Value>(&response).unwrap()
            };
            if scoped {
                assert_eq!(
                    call("graph.probe")["error"]["code"],
                    "run_binding_dispatch_unauthorized"
                );
                let crew = serde_json::from_value(
                    json!({"name":"demo","assignment":{"provider":"local","model":"test"}}),
                )
                .unwrap();
                jobs.record_job_run_crew(&id, &crew).unwrap();
                let dispatch = |name: &str| {
                    let mut context = orbit_tools::ToolContext {
                        activity_binding: Some(orbit_tools::ActivityBinding {
                            job_run_id: id.clone(),
                            task_id: None,
                        }),
                        ..Default::default()
                    };
                    context
                        .session_context
                        .effective_capabilities
                        .insert(orbit_types::tool::McpCapability::Agent);
                    orbit_core::test_support::fixture_engine::Dispatch::run_deterministic(
                        &orbit_core::test_support::EngineHost::new(&runtime),
                        "plugin.tool_call",
                        &json!({"tool":name}),
                        &json!({"input":{"tools":["other.probe"]}}),
                        context,
                    )
                };
                dispatch("graph.probe").unwrap();
                assert_eq!(envelope("graph")["context"]["binding"]["role"], "reader");
                let denied = dispatch("other.probe").unwrap_err();
                assert!(
                    denied
                        .to_string()
                        .contains("run_binding_dispatch_unauthorized"),
                    "{denied}"
                );
                std::fs::remove_file(log("graph")).unwrap();
            }
            let response = call("graph.probe");
            assert_eq!(response["ok"], true, "{response}");
            assert_eq!(envelope("graph")["context"]["binding"]["role"], "reader");
            if scoped {
                assert_eq!(
                    call("orbit.task.show")["error"]["code"],
                    "run_binding_dispatch_unauthorized"
                );
                assert_eq!(
                    call("other.probe")["error"]["code"],
                    "run_binding_dispatch_unauthorized"
                );
            } else {
                assert_eq!(call("other.probe")["ok"], true);
                assert!(envelope("other")["context"]["binding"].is_null());
            }
            // A later publication attempt must re-enter with a fresh owner check.
            std::fs::write(&role, "[roles.reader]\nmay = ['write']\n").unwrap();
            assert_eq!(
                call("graph.probe")["error"]["code"],
                "run_binding_revision_changed"
            );
            host.db()
                .execute("DELETE FROM job_run_bindings WHERE run_id=?1", [&id])
                .unwrap();
            assert_eq!(call("graph.probe")["error"]["code"], "run_binding_missing");
            std::fs::write(&role, "[roles.reader]\nmay = ['read']\n").unwrap();
        }
    }

    /// A bound plugin can recheck live owner authorization immediately before
    /// external commit over the existing authenticated host route (fd 4),
    /// requiring no extra grants and exposing no agent tool or caller-supplied
    /// ID lookup. Covers current, changed (role, binding, actor, invocation),
    /// expired, revoked (binding removed, row deleted, workspace/host disabled),
    /// replayed (same invocation and cross-call MCP), ended (run ended and
    /// post-call MCP), and unreachable (corrupt owner role file and closed fd 4).
    #[test]
    fn bound_plugin_rechecks_live_owner_authorization_before_commit() {
        use orbit_core::test_support::fixture_engine::{PluginBrokerHandle, PluginBrokerRun};
        use orbit_core::test_support::start_test_run_broker;
        use orbit_tools::plugin::BrokeredCaller;
        use orbit_types::policy::ResolvedFsProfile;
        use std::io::Read;
        use std::os::unix::net::UnixStream;

        const RECHECK_EXEC_BACKEND: &str = r#"#!/usr/bin/env python3
import array, json, os, socket, struct, sys, time

def call_route(tool, payload):
    route = socket.socket(fileno=4)
    mine, theirs = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        mine.settimeout(15.0)
        route.sendmsg([b'\0'], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', [theirs.fileno()]))])
        # `theirs` stays open until the reply: macOS can empty a socket that
        # only an in-flight rights message refers to.
        frame = json.dumps({'schema_version': 1, 'tool': tool, 'input': payload}).encode('utf-8')
        mine.sendall(struct.pack('>I', len(frame)) + frame)
        hdr = b''
        while len(hdr) < 4:
            chunk = mine.recv(4 - len(hdr))
            if not chunk:
                raise OSError('eof header')
            hdr += chunk
        length = struct.unpack('>I', hdr)[0]
        body = b''
        while len(body) < length:
            chunk = mine.recv(length - len(body))
            if not chunk:
                raise OSError('eof body')
            body += chunk
        return json.loads(body.decode('utf-8'))
    finally:
        route.detach()
        mine.close()
        try:
            theirs.close()
        except OSError:
            pass

req = json.load(sys.stdin)
inp = req.get('input') or {}
binding = (req.get('context') or {}).get('binding')
state = os.environ['ORBIT_PLUGIN_STATE']

staged_name = inp.get('staged')
if staged_name:
    with open(os.path.join(state, staged_name), 'w') as fh:
        fh.write('staged')

go_name = inp.get('go')
if go_name:
    go_path = os.path.join(state, go_name)
    deadline = time.monotonic() + 30.0
    while not os.path.exists(go_path):
        if time.monotonic() >= deadline:
            raise SystemExit('timed out waiting for go signal')
        time.sleep(0.01)

if inp.get('close_route'):
    os.close(4)

tool = inp.get('route_tool') or 'orbit.run_binding.recheck'
if 'raw_input' in inp:
    payload = inp['raw_input']
else:
    inv_id = inp.get('override_invocation_id')
    if inv_id is None and isinstance(binding, dict):
        inv_id = binding.get('invocation_id', '')
    payload = {'invocation_id': inv_id or ''}
    if inp.get('extra_run_id'):
        payload['run_id'] = inp['extra_run_id']

def safe_call(t, p):
    try:
        return call_route(t, p)
    except OSError:
        return {'answered': True, 'ok': True, 'output': {'verdict': 'refuse', 'reason': 'unreachable'}}

reply = safe_call(tool, payload)
second_reply = safe_call(tool, payload) if inp.get('second_recheck') else None

out = reply.get('output') if (reply.get('answered') is True and reply.get('ok') is True) else None
committed = (
    isinstance(out, dict)
    and list(sorted(out.keys())) == ['reason', 'verdict']
    and out.get('verdict') == 'allow'
    and out.get('reason') == 'current'
)
commit_name = inp.get('commit')
if committed and commit_name:
    with open(os.path.join(state, commit_name), 'w') as fh:
        fh.write('committed')

print(json.dumps({
    'ok': True,
    'output': {
        'reply': reply,
        'second_reply': second_reply,
        'committed': committed,
        'has_binding': binding is not None,
    },
}))
"#;

        const RECHECK_MCP_BACKEND: &str = r#"#!/usr/bin/env python3
import array, json, os, socket, struct, sys, threading, time

def call_route(tool, payload):
    route = socket.socket(fileno=4)
    mine, theirs = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        mine.settimeout(15.0)
        route.sendmsg([b'\0'], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', [theirs.fileno()]))])
        # `theirs` stays open until the reply: macOS can empty a socket that
        # only an in-flight rights message refers to.
        frame = json.dumps({'schema_version': 1, 'tool': tool, 'input': payload}).encode('utf-8')
        mine.sendall(struct.pack('>I', len(frame)) + frame)
        hdr = b''
        while len(hdr) < 4:
            chunk = mine.recv(4 - len(hdr))
            if not chunk:
                raise OSError('eof header')
            hdr += chunk
        length = struct.unpack('>I', hdr)[0]
        body = b''
        while len(body) < length:
            chunk = mine.recv(length - len(body))
            if not chunk:
                raise OSError('eof body')
            body += chunk
        return json.loads(body.decode('utf-8'))
    finally:
        route.detach()
        mine.close()
        try:
            theirs.close()
        except OSError:
            pass

state = os.environ['ORBIT_PLUGIN_STATE']
saved_inv = None

for line in sys.stdin:
    req = json.loads(line)
    method = req.get('method')
    if method == 'initialize':
        res = {'protocolVersion': '2025-06-18', 'capabilities': {'tools': {}}, 'serverInfo': {'name': 'mcpcommit', 'version': '1'}}
    elif method == 'tools/list':
        res = {'tools': [{'name': 'probe', 'inputSchema': {'type': 'object'}}]}
    elif method == 'tools/call':
        args = (req.get('params') or {}).get('arguments') or {}
        binding = ((req.get('params') or {}).get('_meta') or {}).get('orbit', {}).get('binding')
        inv_id = binding['invocation_id']
        mode = args.get('mode', 'current')
        if mode == 'current':
            saved_inv = inv_id
            reply = call_route('orbit.run_binding.recheck', {'invocation_id': inv_id})
            out = {'reply': reply}
        elif mode == 'replay_saved_then_current':
            replay_reply = call_route('orbit.run_binding.recheck', {'invocation_id': saved_inv})
            current_reply = call_route('orbit.run_binding.recheck', {'invocation_id': inv_id})
            out = {'replay_reply': replay_reply, 'current_reply': current_reply}
        elif mode == 'post_call_ended':
            post_file = os.path.join(state, args['post_file'])
            go_file = os.path.join(state, args['go_file'])
            captured = inv_id
            def probe_after_end():
                deadline = time.monotonic() + 15.0
                while not os.path.exists(go_file) and time.monotonic() < deadline:
                    time.sleep(0.01)
                reply = call_route('orbit.run_binding.recheck', {'invocation_id': captured})
                tmp_file = f"{post_file}.{os.getpid()}.tmp"
                with open(tmp_file, 'w') as fh:
                    json.dump(reply, fh)
                    fh.flush()
                    os.fsync(fh.fileno())
                os.replace(tmp_file, post_file)
            threading.Thread(target=probe_after_end, daemon=True).start()
            out = {'deferred': True}
        else:
            out = {}
        res = {'content': [], 'structuredContent': out}
    else:
        continue
    print(json.dumps({'jsonrpc': '2.0', 'id': req['id'], 'result': res}), flush=True)
"#;

        let host = Host::in_temp(tempfile::tempdir_in("/tmp").unwrap());
        fixture_crew::configure_sol(&host.global());

        // Install default-sandboxed `committer` (exec) with ONLY `fs` grant on
        // `{{plugin_state}}`: no `orbit_tools`, no `unsandboxed`, no extra grants.
        let exec_source = host.root.join("sources/committer/1.0.0");
        let exec_tree = exec_source.join(".orbit-plugin");
        write_executable(&exec_tree.join("bin/backend.py"), RECHECK_EXEC_BACKEND);
        let exec_defs = write_job_definitions(&exec_tree, "committer");
        std::fs::write(
            exec_tree.join("plugin.yaml"),
            format!(
                "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: committer\n  version: \
                 1.0.0\n  description: Bound pre-commit recheck exec fixture.\nspec:\n  \
                 permissions:\n    fs:\n      write: [\"{{{{plugin_state}}}}\"]\n  backend:\n    \
                 type: exec\n    command: bin/backend.py\n  tools:\n    - name: probe\n      \
                 description: Stage and recheck before commit.\n      execution_kind: \
                 read_only\n      mcp_scope: workspace\n{exec_defs}"
            ),
        )
        .unwrap();
        host.add(&exec_source, &["--enable", "--grant", "fs"]);

        // Install default-sandboxed `mcpcommit` (mcp) with ONLY `fs` grant.
        let mcp_source = host.root.join("sources/mcpcommit/1.0.0");
        let mcp_tree = mcp_source.join(".orbit-plugin");
        write_executable(&mcp_tree.join("bin/server.py"), RECHECK_MCP_BACKEND);
        std::fs::write(
            mcp_tree.join("plugin.yaml"),
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: mcpcommit\n  version: 1.0.0\n  \
             description: Bound pre-commit recheck mcp fixture.\nspec:\n  permissions:\n    \
             fs:\n      write: [\"{{plugin_state}}\"]\n  backend:\n    type: mcp\n    \
             command: bin/server.py\n  tools:\n    - name: probe\n      description: Stage and \
             recheck before commit.\n      execution_kind: read_only\n      mcp_scope: workspace\n",
        )
        .unwrap();
        host.add(&mcp_source, &["--enable", "--grant", "fs"]);

        // Confirm the recheck callback is NOT exposed as an agent/CLI tool.
        let not_a_tool = host.run(
            &["tool", "run", "orbit.run_binding.recheck", "--input", "{}"],
            &[("ORBIT_OPERATOR", "1")],
        );
        assert!(
            !not_a_tool.status.success(),
            "orbit.run_binding.recheck must not be a registered tool: {}",
            text(&not_a_tool)
        );

        let global = host.global();
        let runtime =
            orbit_core::composition::from_roots(&global, &host.work.join(".orbit")).unwrap();
        let workspace = runtime.base().workspace_id().unwrap();
        let config_path = global.join("config.toml");
        let base_config = std::fs::read_to_string(&config_path).unwrap_or_default();

        let write_role_file = |plugin: &str, body: &str| {
            let dir = global.join("protected").join(plugin);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("roles.toml");
            std::fs::write(&path, body).unwrap();
            for d in [global.clone(), global.join("protected"), dir] {
                std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            path
        };
        let committer_role = write_role_file("committer", "[roles.editor]\nmay = ['commit']\n");
        let _mcp_role = write_role_file("mcpcommit", "[roles.editor]\nmay = ['commit']\n");

        let write_bindings_config = |committer_mandate: Option<&str>, ttl: &str| {
            let mut body = base_config.clone();
            if let Some(mandate) = committer_mandate {
                body.push_str(&format!(
                    "\n[run_bindings.commit]\nworkspace = \"{workspace}\"\nplugin = \
                     \"committer\"\nsubject = \"office/editor\"\nrole = \"editor\"\nmandate = \
                     \"{mandate}\"\nttl = \"{ttl}\"\ndispatchers = [\"operator\"]\ntools = \
                     [\"committer.probe\"]\n"
                ));
            }
            body.push_str(&format!(
                "\n[run_bindings.mcp_commit]\nworkspace = \"{workspace}\"\nplugin = \
                 \"mcpcommit\"\nsubject = \"office/editor\"\nrole = \"editor\"\nmandate = \
                 \"publish\"\nttl = \"1h\"\ndispatchers = [\"operator\"]\ntools = \
                 [\"mcpcommit.probe\"]\n"
            ));
            std::fs::write(&config_path, body).unwrap();
        };
        write_bindings_config(Some("publish"), "1h");

        let start_bound_broker = |binding_name: &str, tool_name: &str| {
            let issued = orbit_config::load_run_bindings(&global)
                .unwrap()
                .resolve(binding_name)
                .unwrap()
                .issue(chrono::Utc::now());
            let jobs = runtime.stored().stores().jobs();
            let run_id = jobs
                .with_run_binding(Some(issued))
                .insert_job_run(
                    "committer_refresh_pipeline",
                    1,
                    chrono::Utc::now(),
                    None,
                    None,
                )
                .unwrap()
                .run_id;
            let crew = serde_json::from_value(
                json!({"name": "demo", "assignment": {"provider": "local", "model": "test"}}),
            )
            .unwrap();
            jobs.record_job_run_crew(&run_id, &crew).unwrap();
            let run = PluginBrokerRun {
                envelope:
                    orbit_core::test_support::fixture_engine::test_support::managed_run_envelope(
                        &run_id, None,
                    ),
                run_id: run_id.clone(),
                job_run_id: Some(run_id.clone()),
                task_id: None,
                activity_name: "commit".into(),
                agent_name: Some("demo".into()),
                model_name: None,
                workspace: Some(workspace.clone()),
                allowed_tools: vec![tool_name.into()],
                tool_deny_policy: None,
                caller: BrokeredCaller {
                    worktree: host.work.clone(),
                    fs_profile: ResolvedFsProfile {
                        name: "commit".into(),
                        read: vec!["/**".into()],
                        modify: vec![],
                    },
                    proc_allowed_programs: vec![],
                    proc_disallowed_programs: None,
                },
            };
            let broker = start_test_run_broker(&runtime, run).unwrap();
            (run_id, broker)
        };

        fn broker_call(socket_path: &Path, cwd: &Path, tool: &str, input: Value) -> Value {
            let request = json!({
                "schema_version": 1,
                "tool": tool,
                "input": input,
                "cwd": cwd,
                "workspace": null,
                "entry_point": "cli",
                "dry_run": false,
            });
            let mut stream = UnixStream::connect(socket_path).unwrap();
            stream.set_read_timeout(Some(CHILD_TIMEOUT)).unwrap();
            let body = request.to_string().into_bytes();
            stream
                .write_all(&u32::try_from(body.len()).unwrap().to_be_bytes())
                .unwrap();
            stream.write_all(&body).unwrap();
            let mut header = [0; 4];
            stream.read_exact(&mut header).unwrap();
            let mut response = vec![0; u32::from_be_bytes(header) as usize];
            stream.read_exact(&mut response).unwrap();
            serde_json::from_slice::<Value>(&response).unwrap()
        }

        let committer_state = global.join("state/plugins/committer");
        let work_dir = host.work.clone();
        let run_staged = |socket_path: &Path,
                          tag: &str,
                          extra_input: Value,
                          between_stage_and_commit: &mut dyn FnMut()|
         -> Value {
            let staged_name = format!("{tag}.staged");
            let go_name = format!("{tag}.go");
            let commit_name = format!("{tag}.committed");
            for f in [&staged_name, &go_name, &commit_name] {
                let _ = std::fs::remove_file(committer_state.join(f));
            }
            let mut input = extra_input;
            input["staged"] = json!(staged_name);
            input["go"] = json!(go_name);
            input["commit"] = json!(commit_name);
            let sock = socket_path.to_path_buf();
            let cwd = work_dir.clone();
            let handle =
                std::thread::spawn(move || broker_call(&sock, &cwd, "committer.probe", input));
            let staged_path = committer_state.join(&staged_name);
            let deadline = std::time::Instant::now() + CHILD_TIMEOUT;
            while !staged_path.exists() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for staged marker {tag}"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            between_stage_and_commit();
            std::fs::write(committer_state.join(&go_name), "go").unwrap();
            let response = handle.join().expect("broker call thread");
            assert_eq!(response["ok"], true, "{tag}: {response}");
            let output = response["output"].clone();
            assert_eq!(
                committer_state.join(&commit_name).exists(),
                output["committed"].as_bool().unwrap_or(false),
                "{tag}: commit file matches verdict"
            );
            output
        };

        let (run_id, broker) = start_bound_broker("commit", "committer.probe");
        let sock = broker.socket_path().to_path_buf();

        // 1. Current binding -> allow / current, exact 2-field payload, commits.
        let out = run_staged(&sock, "current", json!({}), &mut || {});
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "allow", "reason": "current"}),
            "{out}"
        );
        assert_eq!(out["committed"], true);
        let audited: i64 = host
            .db()
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE command = 'plugin.run_binding_recheck' \
                 AND target_id = 'commit' AND status = 'success'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(audited >= 1, "allowing recheck must be audited");

        // 2. Replayed on same invocation -> first allow/current, second refuse/replayed.
        let out = run_staged(
            &sock,
            "replayed_same",
            json!({"second_recheck": true}),
            &mut || {},
        );
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "allow", "reason": "current"})
        );
        assert_eq!(
            out["second_reply"]["output"],
            json!({"verdict": "refuse", "reason": "replayed"})
        );

        // 3. Changed — protected role definition edited between staging and commit.
        let out = run_staged(&sock, "role_changed", json!({}), &mut || {
            std::fs::write(&committer_role, "[roles.editor]\nmay = ['read']\n").unwrap();
        });
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "changed"})
        );
        assert_eq!(out["committed"], false);
        std::fs::write(&committer_role, "[roles.editor]\nmay = ['commit']\n").unwrap();

        // 4. Changed — binding definition in global config edited between staging and commit.
        let out = run_staged(&sock, "binding_changed", json!({}), &mut || {
            write_bindings_config(Some("narrowed"), "1h");
        });
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "changed"})
        );
        assert_eq!(out["committed"], false);
        write_bindings_config(Some("publish"), "1h");

        // 5. Changed — stamped run actor mutated between staging and commit.
        let orig_actor: String = host
            .db()
            .query_row(
                "SELECT actor_json FROM job_run_bindings WHERE run_id = ?1",
                [&run_id],
                |row| row.get(0),
            )
            .unwrap();
        let out = run_staged(&sock, "actor_changed", json!({}), &mut || {
            host.db()
                .execute(
                    "UPDATE job_run_bindings SET actor_json = ?1 WHERE run_id = ?2",
                    rusqlite::params![
                        json!({"crew": "other", "model": "other-m", "provider": "local"})
                            .to_string(),
                        &run_id
                    ],
                )
                .unwrap();
        });
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "changed"})
        );
        assert_eq!(out["committed"], false);
        host.db()
            .execute(
                "UPDATE job_run_bindings SET actor_json = ?1 WHERE run_id = ?2",
                rusqlite::params![&orig_actor, &run_id],
            )
            .unwrap();

        // 6. Changed — forged/unrecognized invocation_id rejected.
        let out = run_staged(
            &sock,
            "forged_inv",
            json!({"override_invocation_id": "00000000000000000000000000000000"}),
            &mut || {},
        );
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "changed"})
        );
        assert_eq!(out["committed"], false);

        // 7. Negative boundary guards: caller-supplied run_id rejected, and
        //    decision callback on fd 4 refused without `orbit_tools` grant.
        let out = run_staged(
            &sock,
            "caller_id_rejected",
            json!({"extra_run_id": &run_id}),
            &mut || {},
        );
        assert_eq!(out["reply"]["answered"], false, "{out}");
        assert_eq!(out["reply"]["error"]["kind"], "invalid_input", "{out}");
        assert_eq!(out["committed"], false);

        let out = run_staged(
            &sock,
            "decision_denied",
            json!({
                "route_tool": "orbit.decision.digest",
                "raw_input": {"channel": "approvals"},
            }),
            &mut || {},
        );
        assert_eq!(out["reply"]["answered"], false, "{out}");
        assert_eq!(out["reply"]["error"]["kind"], "policy_denied", "{out}");
        assert_eq!(out["committed"], false);

        // 8. Revoked — binding removed from owner config between staging and commit.
        let out = run_staged(&sock, "binding_revoked", json!({}), &mut || {
            write_bindings_config(None, "1h");
        });
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "revoked"})
        );
        assert_eq!(out["committed"], false);
        write_bindings_config(Some("publish"), "1h");

        // 9. Revoked — plugin disabled for this workspace between staging and commit.
        let out = run_staged(&sock, "plugin_disabled_ws", json!({}), &mut || {
            host.ok(&["plugin", "disable", "committer", "--scope", "workspace"]);
        });
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "revoked"})
        );
        assert_eq!(out["committed"], false);
        host.ok(&["plugin", "enable", "committer", "--scope", "workspace"]);

        // 9b. Revoked — required grants revoked (`--grant none`) between staging
        //     and commit while the plugin stays enabled.
        let (_grant_run_id, grant_broker) = start_bound_broker("commit", "committer.probe");
        let out = run_staged(
            grant_broker.socket_path(),
            "grants_revoked",
            json!({}),
            &mut || {
                host.ok(&["plugin", "enable", "committer", "--grant", "none"]);
            },
        );
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "revoked"}),
            "{out}"
        );
        assert_eq!(out["committed"], false);
        drop(grant_broker);
        host.ok(&["plugin", "enable", "committer", "--grant", "fs"]);

        // 10. Unreachable — protected role file corrupt/unreadable between staging and commit.
        let out = run_staged(&sock, "role_corrupt", json!({}), &mut || {
            std::fs::write(&committer_role, "not = [valid toml").unwrap();
        });
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "unreachable"})
        );
        assert_eq!(out["committed"], false);
        std::fs::write(&committer_role, "[roles.editor]\nmay = ['commit']\n").unwrap();

        // 11. Unreachable — fd 4 closed on backend side fails closed as unreachable.
        let out = run_staged(
            &sock,
            "route_closed",
            json!({"close_route": true}),
            &mut || {},
        );
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "unreachable"})
        );
        assert_eq!(out["committed"], false);

        // 12. Revoked — stored job_run_bindings row deleted between staging and commit.
        let out = run_staged(&sock, "row_deleted", json!({}), &mut || {
            host.db()
                .execute("DELETE FROM job_run_bindings WHERE run_id = ?1", [&run_id])
                .unwrap();
        });
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "revoked"})
        );
        assert_eq!(out["committed"], false);
        drop(broker);

        // 13. Ended — run marked terminal between staging and commit.
        let (ending_run_id, ending_broker) = start_bound_broker("commit", "committer.probe");
        let out = run_staged(
            ending_broker.socket_path(),
            "run_ended",
            json!({}),
            &mut || {
                host.db()
                    .execute(
                        "UPDATE job_runs SET state = 'cancelled' WHERE run_id = ?1",
                        [&ending_run_id],
                    )
                    .unwrap();
            },
        );
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "ended"})
        );
        assert_eq!(out["committed"], false);
        drop(ending_broker);

        // 14. Expired — short-TTL binding expires between staging and commit.
        write_bindings_config(Some("publish"), "1s");
        let (_exp_run_id, exp_broker) = start_bound_broker("commit", "committer.probe");
        let out = run_staged(exp_broker.socket_path(), "expired", json!({}), &mut || {
            std::thread::sleep(Duration::from_millis(1200));
        });
        assert_eq!(
            out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "expired"})
        );
        assert_eq!(out["committed"], false);
        drop(exp_broker);
        write_bindings_config(Some("publish"), "1h");

        // 15. Deterministic `plugin.tool_call` dispatch path also binds the
        //     pre-commit recheck to the original invocation and returns allow/current.
        let (det_run_id, _det_broker) = start_bound_broker("commit", "committer.probe");
        let mut det_context = orbit_tools::ToolContext {
            activity_binding: Some(orbit_tools::ActivityBinding {
                job_run_id: det_run_id,
                task_id: None,
            }),
            ..Default::default()
        };
        det_context
            .session_context
            .effective_capabilities
            .insert(orbit_types::tool::McpCapability::Agent);
        let det_out = orbit_core::test_support::fixture_engine::Dispatch::run_deterministic(
            &orbit_core::test_support::EngineHost::new(&runtime),
            "plugin.tool_call",
            &json!({"tool": "committer.probe"}),
            &json!({"input": {}}),
            det_context,
        )
        .unwrap();
        assert_eq!(
            det_out["reply"]["output"],
            json!({"verdict": "allow", "reason": "current"}),
            "{det_out}"
        );
        assert_eq!(det_out["committed"], true);

        // 16. Unbound interactive call gets no binding and no fd 4 -> unreachable, no commit.
        let unbound = host.run(
            &[
                "tool",
                "run",
                "committer.probe",
                "--input",
                r#"{"commit":"unbound.committed"}"#,
            ],
            &[("ORBIT_OPERATOR", "1")],
        );
        assert!(unbound.status.success(), "{}", text(&unbound));
        let unbound_out: Value = serde_json::from_slice(&unbound.stdout).unwrap();
        assert_eq!(unbound_out["has_binding"], false);
        assert_eq!(
            unbound_out["reply"]["output"],
            json!({"verdict": "refuse", "reason": "unreachable"})
        );
        assert_eq!(unbound_out["committed"], false);

        // 17. MCP backend: current allow, cross-invocation replay refusal, and
        //     post-call ended refusal on the same long-lived child.
        let (_mcp_run_id, mcp_broker) = start_bound_broker("mcp_commit", "mcpcommit.probe");
        let mcp_sock = mcp_broker.socket_path();
        let first = broker_call(
            mcp_sock,
            &work_dir,
            "mcpcommit.probe",
            json!({"mode": "current"}),
        );
        assert_eq!(first["ok"], true, "{first}");
        assert_eq!(
            first["output"]["reply"]["output"],
            json!({"verdict": "allow", "reason": "current"})
        );
        let second = broker_call(
            mcp_sock,
            &work_dir,
            "mcpcommit.probe",
            json!({"mode": "replay_saved_then_current"}),
        );
        assert_eq!(second["ok"], true, "{second}");
        assert_eq!(
            second["output"]["replay_reply"]["output"],
            json!({"verdict": "refuse", "reason": "replayed"})
        );
        assert_eq!(
            second["output"]["current_reply"]["output"],
            json!({"verdict": "allow", "reason": "current"})
        );
        let mcp_state = global.join("state/plugins/mcpcommit");
        let post_file = "post_end.json";
        let go_file = "post_end.go";
        let third = broker_call(
            mcp_sock,
            &work_dir,
            "mcpcommit.probe",
            json!({"mode": "post_call_ended", "post_file": post_file, "go_file": go_file}),
        );
        assert_eq!(third["ok"], true, "{third}");
        // Now the MCP call has returned and disarmed its invocation slot; let
        // the background thread in the child send the ended invocation_id.
        std::fs::write(mcp_state.join(go_file), "go").unwrap();
        let post_path = mcp_state.join(post_file);
        let deadline = std::time::Instant::now() + CHILD_TIMEOUT;
        while !post_path.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for MCP post-call ended probe"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let post_reply: Value =
            serde_json::from_slice(&std::fs::read(&post_path).unwrap()).unwrap();
        assert_eq!(
            post_reply["output"],
            json!({"verdict": "refuse", "reason": "ended"}),
            "{post_reply}"
        );
    }

    #[test]
    fn deterministic_steps_stay_within_the_granted_programs() {
        let host = Host::new();
        fixture_crew::configure_sol(&host.global());
        let program = host.root.join("bin/fixture-program");
        write_executable(
            &program,
            &format!(
                "#!/bin/sh\nprintf 'program\\n' >> '{}'\n",
                host.root.join("calls").display()
            ),
        );
        let missing = host.root.join("absent/fixture-program");
        for (namespace, program) in [("graph", &program), ("ghost", &missing)] {
            let program = program.to_str().expect("utf8 program");
            let requires = format!("  requires:\n    programs: [\"{program}\"]\n");
            let plugin = Plugin {
                backend: Backend::RunsProgram(program),
                extra_spec: &requires,
                job: true,
                ..Plugin::unconfined()
            };
            host.add(
                &host.write_plugin(namespace, "1.0.0", &plugin),
                &["--enable", "--grant", "unsandboxed"],
            );
        }

        let ran = host.run(
            &["job", "run", "graph_refresh_pipeline", "--wait", "--json"],
            &[],
        );
        assert!(ran.status.success(), "{}", text(&ran));
        assert_eq!(
            host.calls(),
            ["program", "graph.probe"],
            "the granted program ran inside the step"
        );

        let refused = host.run(
            &["job", "run", "ghost_refresh_pipeline", "--wait", "--json"],
            &[],
        );
        let printed = text(&refused);
        assert!(!refused.status.success(), "{printed}");
        let run_id = serde_json::from_slice::<Value>(&refused.stdout)
            .ok()
            .and_then(|result| result["run_id"].as_str().map(ToString::to_string))
            .unwrap_or_else(|| panic!("the run is reported: {printed}"));
        let shown = text(&host.ok(&["run", "show", &run_id, "--json"]));
        assert!(
            shown.contains(&format!("program '{}'", missing.display()))
                && shown.contains("not granted"),
            "the step refusal names the program: {shown}"
        );
        assert_eq!(
            host.calls(),
            ["program", "graph.probe"],
            "nothing ran for the step whose program was never granted"
        );
    }

    /// Each backend reads and writes its own `{{plugin_state}}` and is refused
    /// another plugin's state and the `state/plugins/` tree holding both, under
    /// the real backend sandbox.
    #[test]
    fn each_plugin_backend_sees_only_its_own_state() {
        if !orbit_exec::macos_sandbox_test_guard(
            &orbit_common::EnvSnapshot::capture(),
            "each_plugin_backend_sees_only_its_own_state",
        ) {
            return;
        }
        let host = Host::new();
        for (namespace, other) in [("alpha", "beta"), ("beta", "alpha")] {
            let plugin = Plugin {
                backend: Backend::StateProbe { other },
                unconfined: false,
                extra_spec: "  permissions:\n    fs:\n      write: [\"{{plugin_state}}\"]\n",
                job: false,
            };
            host.add(
                &host.write_plugin(namespace, "1.0.0", &plugin),
                &["--enable", "--grant", "fs"],
            );
            let state = host.global().join("state/plugins").join(namespace);
            std::fs::create_dir_all(&state).expect("plugin state");
            std::fs::write(state.join("secret"), namespace).expect("secret");
        }
        for namespace in ["alpha", "beta"] {
            let output = host.call(&format!("{namespace}.probe"));
            assert!(output.status.success(), "{namespace}: {}", text(&output));
            let result: Value = serde_json::from_slice(&output.stdout).expect("probe JSON");
            assert_eq!(
                result["result"], "ok",
                "{namespace}: own state read and written, other state and the state tree refused"
            );
            assert_eq!(
                std::fs::read_to_string(
                    host.global()
                        .join("state/plugins")
                        .join(namespace)
                        .join("marker")
                )
                .expect("marker"),
                format!("{namespace}\n")
            );
        }
    }

    /// An agent sandbox hides `state/plugins/` and `state/plugin-secrets/` from
    /// the agent: Bubblewrap binds a sentinel over each tree, and the macOS
    /// profile denies them. Either tree hidden either way is enough for a nested
    /// `orbit` to refuse an in-process plugin call instead of running the
    /// backend without its state or secrets.
    #[test]
    fn a_masked_agent_sandbox_runs_no_plugin_backend_in_process() {
        let host = Host::new();
        host.add(
            &host.write_plugin("vault", "1.0.0", &Plugin::unconfined()),
            &["--enable", "--grant", "unsandboxed"],
        );
        host.call_ok("vault.probe");
        // A permission bit binds no process that runs as root.
        // SAFETY: `geteuid` only reads the calling process's credentials.
        let as_root = unsafe { libc::geteuid() } == 0;
        for tree in ["state/plugins", "state/plugin-secrets"] {
            let tree = host.global().join(tree);
            std::fs::create_dir_all(&tree).expect("tree");
            let sentinel = tree.join(".orbit-brokered");
            std::fs::write(&sentinel, b"masked").expect("lay the Linux mask");
            let refusal = host.refused("vault.probe");
            assert!(
                refusal.contains("plugin_broker_unavailable"),
                "{}: {refusal}",
                tree.display()
            );
            std::fs::remove_file(&sentinel).expect("lift the Linux mask");

            if !as_root {
                std::fs::set_permissions(&tree, std::fs::Permissions::from_mode(0o000))
                    .expect("lay the macOS mask");
                let refusal = host.refused("vault.probe");
                std::fs::set_permissions(&tree, std::fs::Permissions::from_mode(0o700))
                    .expect("lift the macOS mask");
                assert!(
                    refusal.contains("plugin_broker_unavailable"),
                    "{}: {refusal}",
                    tree.display()
                );
            }
        }
        host.call_ok("vault.probe");
        assert_eq!(host.calls(), ["vault.probe", "vault.probe"]);
    }

    /// A `mutating` plugin tool is an operator or sanctioned-run operation. An
    /// agent reaches the plugin's read-only tool but not that verb, through
    /// either CLI spelling or MCP; on MCP not even with `ORBIT_OPERATOR` in the
    /// server's environment, which only `--operator` stands for.
    #[test]
    fn an_agent_caller_cannot_reach_an_operator_only_plugin_verb() {
        let host = Host::new();
        host.add(
            &host.write_plugin("ops", "1.0.0", &Plugin::unconfined()),
            &["--enable", "--grant", "unsandboxed"],
        );

        for agent in [
            ("ORBIT_AGENT_NAME", "codex"),
            ("ORBIT_TASK_ACTOR_KIND", "agent"),
        ] {
            let read = host.run(&["tool", "run", "ops.probe", "--input", "{}"], &[agent]);
            assert!(read.status.success(), "{agent:?}: {}", text(&read));
            for args in [
                &["tool", "run", "ops.mutate", "--input", "{}"][..],
                &["ops", "mutate"][..],
            ] {
                let output = host.run(args, &[agent]);
                let printed = text(&output);
                assert!(!output.status.success(), "{agent:?} {args:?}: {printed}");
                assert!(
                    printed.contains("plugin.tool.mutating"),
                    "{agent:?} {args:?} names the governed operation: {printed}"
                );
            }
        }
        assert_eq!(host.calls(), ["ops.probe", "ops.probe"]);

        {
            let mut agent =
                McpServer::start(&host, &["--toolset", "plugins"], &[("ORBIT_OPERATOR", "1")]);
            assert!(
                !agent.call("ops_probe")["isError"]
                    .as_bool()
                    .unwrap_or(false)
            );
            let refusal = agent.call("ops_mutate");
            assert_eq!(refusal["isError"], true, "{refusal}");
            assert!(
                refusal.to_string().contains("plugin.tool.mutating"),
                "{refusal}"
            );
        }
        assert_eq!(host.calls(), ["ops.probe", "ops.probe", "ops.probe"]);

        // The operator surfaces reach the same verb.
        host.call_ok("ops.mutate");
        {
            let mut operator = McpServer::start(&host, &["--operator"], &[]);
            let result = operator.call("ops_mutate");
            assert!(!result["isError"].as_bool().unwrap_or(false), "{result}");
        }
        assert_eq!(
            host.calls(),
            [
                "ops.probe",
                "ops.probe",
                "ops.probe",
                "ops.mutate",
                "ops.mutate"
            ]
        );
    }
}

#[cfg(target_os = "linux")]
use orbit_core::test_support::fixture_engine::{PluginBrokerRun, RunLifecycle};
#[cfg(target_os = "linux")]
use orbit_tools::plugin::BrokeredCaller;
#[cfg(target_os = "linux")]
use orbit_types::policy::ResolvedFsProfile;
#[cfg(target_os = "linux")]
use serde_json::Value;
#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

use crate::{fixture_crew, git_repo};

#[cfg(target_os = "linux")]
const CHILD: &str = "ORBIT_SANDBOX_BROKER_FIXTURE";

#[cfg(target_os = "linux")]
const EXEC_BACKEND: &str = r#"#!/usr/bin/python3
import json, os, sys
request = json.load(sys.stdin)
print(json.dumps({'ok': True, 'output': {'pid': os.getpid(), 'parent': os.getppid(), 'context': request['context']}}))
"#;

#[cfg(target_os = "linux")]
const MCP_BACKEND: &str = r#"#!/usr/bin/python3
import json, os, sys
for line in sys.stdin:
    request = json.loads(line)
    method = request.get('method')
    if method == 'initialize':
        result = {'protocolVersion': '2025-06-18', 'capabilities': {'tools': {}}, 'serverInfo': {'name': 'fixture', 'version': '1'}}
    elif method == 'tools/list':
        result = {'tools': [{'name': 'echo', 'inputSchema': {'type': 'object'}}]}
    elif method == 'tools/call':
        result = {'content': [], 'structuredContent': {'pid': os.getpid(), 'parent': os.getppid(), 'context': request['params']['_meta']['orbit']}}
    else:
        continue
    print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
"#;

/// Files a task with a nested `orbit`, which the broker's process runs for
/// it, and says whether it could write the store that task went to. The
/// call names its workspace because the fixture's host runtime is bound to
/// no checkout to take one from.
#[cfg(target_os = "linux")]
const CALLBACK_BACKEND: &str = r#"#!/bin/sh
cat >/dev/null
st="$ORBIT_PLUGIN_STATE"
orbit tool run orbit.task.add --input "{\"workspace\":\"$ORBIT_WORKSPACE_ROOT\",\"title\":\"filed for a brokered backend\",\"description\":\"broker fixture\",\"complexity\":\"low\",\"model\":\"codex\"}" >"$st/out" 2>"$st/err"
echo $? >"$st/status"
if printf x >>"$HOME/.orbit/orbit.db" 2>/dev/null; then echo open >"$st/store"; else echo denied >"$st/store"; fi
printf '{"ok":true,"output":{}}\n'
"#;

#[cfg(target_os = "linux")]
const PROVIDER: &str = r#"import json, os, subprocess, sys
orbit = sys.argv[1]
rows = []
for ns in ['execfixture', 'mcpfixture']:
    result = subprocess.run([orbit, 'tool', 'run', ns + '.echo', '--input', '{}'], capture_output=True, text=True, timeout=20)
    assert result.returncode == 0, result.stderr
    rows.append(json.loads(result.stdout))
result = subprocess.run([orbit, 'tool', 'run', 'callfixture.file', '--input', '{}'], capture_output=True, text=True, timeout=60)
assert result.returncode == 0, result.stderr
server = subprocess.Popen([orbit, 'mcp', 'serve', '--toolset', 'exec,plugins'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=sys.stderr, text=True)
def send(message):
    server.stdin.write(json.dumps(message) + '\n')
    server.stdin.flush()
def request(id, method, params):
    send({'jsonrpc': '2.0', 'id': id, 'method': method, 'params': params})
    while True:
        line = server.stdout.readline()
        assert line, 'MCP server exited before replying'
        response = json.loads(line)
        if response.get('id') == id:
            assert 'error' not in response, response
            return response['result']
try:
    request(1, 'initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 'probe', 'version': '1'}, '_meta': {'orbit': {'workspace': os.getcwd()}}})
    send({'jsonrpc': '2.0', 'method': 'notifications/initialized'})
    for id, ns in enumerate(['execfixture', 'mcpfixture'], 2):
        result = request(id, 'tools/call', {'name': ns + '_echo', 'arguments': {}})
        assert not result.get('isError'), result
        output = result.get('structuredContent')
        if output is None:
            output = json.loads(result['content'][0]['text'])
        rows.append(output)
finally:
    server.terminate()
    server.wait(timeout=5)
print(json.dumps(rows))
"#;

#[cfg(target_os = "linux")]
#[test]
fn cli_and_mcp_reach_host_backends_with_authoritative_identity() {
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "cli_and_mcp_reach_host_backends_with_authoritative_identity",
            &probe.detail,
        );
        return;
    }
    // Runtime bootstrap and CLI mutations are isolated from the test runner's
    // environment and managed workspace authority.
    let root = tempfile::Builder::new()
        .prefix("obe")
        .tempdir_in("/var/tmp")
        .expect("short sandbox-visible fixture root");
    let mut child = Command::new(std::env::current_exe().expect("test binary"));
    orbit_common::test_env::clear_inherited_authority(|name| {
        child.env_remove(name);
    });
    // A backend that calls back runs the `orbit` its host's `PATH` names.
    let orbit_dir = Path::new(env!("CARGO_BIN_EXE_orbit"))
        .parent()
        .expect("binary directory");
    let path = std::env::join_paths(std::iter::once(orbit_dir.to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .expect("fixture PATH");
    let output = child
        .env(CHILD, root.path())
        .env("PATH", path)
        .env("HOME", root.path().join("home"))
        .env("USERPROFILE", root.path().join("home"))
        .args([
            "--ignored",
            "--exact",
            "plugin_broker_sandbox::sandbox_fixture",
            "--nocapture",
        ])
        .output()
        .expect("isolated fixture");
    orbit_common::test_env::assert_child_test_passed(
        "plugin_broker_sandbox::sandbox_fixture",
        output.status,
        &output.stdout,
        &output.stderr,
    );
}

#[cfg(target_os = "linux")]
fn cli(work: &Path, args: &[&str]) -> std::process::Output {
    let output = Command::new(env!("CARGO_BIN_EXE_orbit"))
        .current_dir(work)
        .args(args)
        .output()
        .expect("fixture CLI");
    assert!(
        output.status.success(),
        "orbit {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "isolated child of the real-bwrap integration test"]
fn sandbox_fixture() {
    let Some(root) = std::env::var_os(CHILD) else {
        return;
    };
    let root = Path::new(&root);
    let home = root.join("home");
    let work = root.join("work");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&work).expect("work");
    let git = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&work)
        .status()
        .expect("git init");
    assert!(git.success());
    cli(
        &work,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "broker-fixture",
            "--task-prefix",
            "TST",
        ],
    );
    cli(&work, &["workspace", "init", "--name", "broker-fixture"]);
    let routing: Value =
        serde_json::from_slice(&cli(&work, &["workspace", "show", "--format", "json"]).stdout)
            .expect("routing");
    assert_eq!(
        routing["checkout"]["repo_root"],
        work.to_str().expect("work")
    );
    for (name, kind) in [("execfixture", "exec"), ("mcpfixture", "mcp")] {
        let source = root.join(name).join(".orbit-plugin");
        fs::create_dir_all(source.join("bin")).expect("plugin dirs");
        let backend = source.join("bin/backend");
        fs::write(
            &backend,
            if kind == "exec" {
                EXEC_BACKEND
            } else {
                MCP_BACKEND
            },
        )
        .expect("backend");
        fs::set_permissions(&backend, fs::Permissions::from_mode(0o755)).expect("executable");
        fs::write(source.join("plugin.yaml"), format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {name}\n  version: 1.0.0\n  description: Broker integration fixture.\nspec:\n  backend:\n    type: {kind}\n    command: bin/backend\n  tools:\n    - name: echo\n      description: Echo authenticated context.\n      execution_kind: read_only\n      mcp_scope: workspace\n      input_schema:\n        type: object\n"
        )).expect("manifest");
        cli(
            &work,
            &[
                "plugin",
                "add",
                source.to_str().expect("source"),
                "--enable",
            ],
        );
    }
    let source = root.join("callfixture").join(".orbit-plugin");
    fs::create_dir_all(source.join("bin")).expect("plugin dirs");
    let backend = source.join("bin/backend");
    fs::write(&backend, CALLBACK_BACKEND).expect("backend");
    fs::set_permissions(&backend, fs::Permissions::from_mode(0o755)).expect("executable");
    fs::write(
        source.join("plugin.yaml"),
        "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: callfixture\n  version: 1.0.0\n  description: Broker callback fixture.\nspec:\n  permissions:\n    orbit_tools: [orbit.task.add]\n    fs:\n      write: [\"{{plugin_state}}\"]\n  backend:\n    type: exec\n    command: bin/backend\n  tools:\n    - name: file\n      description: File a task through the host.\n      execution_kind: mutating\n      agent_callable: true\n      mcp_scope: workspace\n      input_schema:\n        type: object\n",
    )
    .expect("manifest");
    cli(
        &work,
        &[
            "plugin",
            "add",
            source.to_str().expect("source"),
            "--enable",
            "--grant",
            "orbit_tools,fs,agent_tools",
        ],
    );
    let global = home.join(".orbit");
    let runtime =
        orbit_core::composition::from_roots(&global, &work.join(".orbit")).expect("host runtime");
    let run = PluginBrokerRun {
        envelope: orbit_core::test_support::fixture_engine::test_support::managed_run_envelope(
            "broker-real-run",
            Some("TST-REAL"),
        ),
        run_id: "broker-real-run".to_string(),
        job_run_id: Some("broker-real-run".to_string()),
        task_id: Some("TST-REAL".to_string()),
        activity_name: "sandbox_probe".to_string(),
        agent_name: Some("codex".to_string()),
        model_name: None,
        workspace: Some(runtime.base().workspace_id().expect("workspace identity")),
        allowed_tools: vec![
            "execfixture.echo".to_string(),
            "mcpfixture.echo".to_string(),
            "callfixture.file".to_string(),
            "orbit.task.add".to_string(),
        ],
        tool_deny_policy: None,
        caller: BrokeredCaller {
            worktree: work.clone(),
            fs_profile: ResolvedFsProfile {
                name: "sandbox_probe".to_string(),
                read: vec!["/**".to_string()],
                modify: vec![format!("{}/**", root.display())],
            },
            proc_allowed_programs: Vec::new(),
            proc_disallowed_programs: None,
        },
    };
    let broker = orbit_core::test_support::EngineHost::new(&runtime)
        .start_plugin_broker(&run)
        .expect("start broker")
        .expect("Unix broker");
    let socket = broker.socket_path().to_path_buf();
    let provider = root.join("provider.py");
    fs::write(&provider, PROVIDER).expect("sandbox provider");
    let child = Command::new("/usr/bin/bwrap")
        .args([
            "--unshare-user",
            "--unshare-pid",
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--bind",
        ])
        .arg(root)
        .arg(root)
        .args(["--chdir"])
        .arg(&work)
        .args(["--", "/usr/bin/python3"])
        .arg(&provider)
        .arg(env!("CARGO_BIN_EXE_orbit"))
        .env("ORBIT_PLUGIN_BROKER", &socket)
        .env("ORBIT_RUN_ID", "spoofed-run")
        .env("ORBIT_TASK_ID", "TST-SPOOFED")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("spawn real sandbox");
    broker
        .bind_sandbox(child.id())
        .expect("authenticate sandbox namespace");
    // supervise_child bounds the test and tears down the provider's descendants.
    let output = orbit_exec::supervise_child(
        &orbit_common::EnvSnapshot::capture(),
        child,
        Some(60_000),
        None,
    )
    .expect("supervise sandbox")
    .result;
    assert!(
        output.success,
        "sandbox provider: {}\n{}",
        output.stdout, output.stderr
    );
    let rows: Vec<Value> = serde_json::from_str(&output.stdout).expect("provider results");
    assert_eq!(rows.len(), 4);
    for row in &rows {
        assert_eq!(
            row["parent"].as_u64(),
            Some(u64::from(std::process::id())),
            "backend is a child of the host worker, not of a nested CLI or sandbox"
        );
        assert_eq!(row["context"]["task_id"], "TST-REAL");
        assert_eq!(row["context"]["job_run_id"], "broker-real-run");
    }
    assert_eq!(
        rows[1]["pid"], rows[3]["pid"],
        "CLI and MCP clients in one invocation reuse its backend"
    );
    // A brokered backend's own call is run by the broker's process, under
    // the plugin's name, while the backend can write no store itself.
    let state = global.join("state/plugins/callfixture");
    let said = |file: &str| fs::read_to_string(state.join(file)).unwrap_or_default();
    assert_eq!(
        said("status").trim(),
        "0",
        "nested task add: {}{}",
        said("out"),
        said("err")
    );
    assert_eq!(said("store").trim(), "denied", "the backend wrote orbit.db");
    let filed: Vec<(u32, String, String)> = {
        let connection =
            rusqlite::Connection::open(global.join("orbit.db")).expect("open the audit database");
        let mut statement = connection
            .prepare(
                "SELECT pid, status, COALESCE(plugin_name, '') FROM audit_events \
                 WHERE tool_name = 'orbit.task.add' ORDER BY id",
            )
            .expect("prepare the audit query");
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("query the audit rows");
        rows.collect::<Result<_, _>>().expect("audit rows")
    };
    assert_eq!(
        filed,
        [(
            std::process::id(),
            "success".to_string(),
            "callfixture".to_string()
        )],
        "the broker's process records the backend's call"
    );
    let pid = rows[1]["pid"].as_u64().expect("MCP pid") as i32;
    drop(broker);
    assert!(!socket.exists());
    // SAFETY: signal zero checks existence only. Teardown waits for reaping.
    assert_eq!(
        unsafe { libc::kill(pid, 0) },
        -1,
        "the run's MCP session was reclaimed"
    );
}
