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
    //! with `--grant unsandboxed`; only the state-isolation case relies on the
    //! backend sandbox itself.

    use assert_cmd::cargo::cargo_bin_cmd;
    use orbit_common::test_env;
    use orbit_core::runtime::Run;
    use orbit_core::test_support::fixture_engine::{Dispatch, PluginBrokerHandle};
    use orbit_core::test_support::{EngineHost, start_test_run_broker};
    use orbit_tools::{ActivityBinding, ToolContext};
    use orbit_types::tool::McpCapability;
    use rusqlite::types::FromSql;
    use rusqlite::{Connection, Params};
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::{ChildStdin, Output, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    use super::{
        broker_run, fixture_crew, git_repo, parse_json, words, write_executable,
        write_plugin_source,
    };
    use crate::child_guard::ChildGuard;

    /// Every child the fixtures start is bounded: a hung command fails its test
    /// instead of stalling the suite.
    const CHILD_TIMEOUT: Duration = Duration::from_secs(120);

    const FS_SPEC: &str = "  permissions:\n    fs:\n      write: [\"{{plugin_state}}\"]\n";

    const PROBE_TOOL: &str = "- name: probe\n      description: Report backend.\n      \
         execution_kind: read_only\n      mcp_scope: workspace";

    const MUTATE_TOOL: &str = "\n    - name: mutate\n      description: Mutate.\n      \
         execution_kind: mutating\n      mcp_scope: workspace";

    const PY_CALL_ROUTE: &str = r#"import array, json, os, socket, struct, sys, time
def _recv(sock, n):
    buf = b''
    while len(buf) < n:
        c = sock.recv(n - len(buf))
        if not c: raise OSError('eof')
        buf += c
    return buf
def call_route(tool, payload):
    route, (mine, theirs) = socket.socket(fileno=4), socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        mine.settimeout(15.0) # Keep `theirs` open until reply (macOS in-flight rights).
        route.sendmsg([b'\0'], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', [theirs.fileno()]))])
        frame = json.dumps({'schema_version': 1, 'tool': tool, 'input': payload}).encode('utf-8')
        mine.sendall(struct.pack('>I', len(frame)) + frame)
        return json.loads(_recv(mine, struct.unpack('>I', _recv(mine, 4))[0]).decode('utf-8'))
    finally:
        route.detach(); mine.close()
        try: theirs.close()
        except OSError: pass
"#;

    const RECHECK_EXEC_BODY: &str = r#"req = json.load(sys.stdin)
inp, binding, state = req.get('input') or {}, (req.get('context') or {}).get('binding'), os.environ['ORBIT_PLUGIN_STATE']
if inp.get('staged'): open(os.path.join(state, inp['staged']), 'w').write('staged')
if inp.get('go'):
    go_path, dl = os.path.join(state, inp['go']), time.monotonic() + 30.0
    while not os.path.exists(go_path):
        if time.monotonic() >= dl: raise SystemExit('timed out waiting for go signal')
        time.sleep(0.01)
if inp.get('close_route'): os.close(4)
tool = inp.get('route_tool') or 'orbit.run_binding.recheck'
if 'raw_input' in inp: payload = inp['raw_input']
else:
    inv = inp.get('override_invocation_id')
    if inv is None and isinstance(binding, dict): inv = binding.get('invocation_id', '')
    payload = {'invocation_id': inv or ''}
    if inp.get('extra_run_id'): payload['run_id'] = inp['extra_run_id']
def safe_call(t, p):
    try: return call_route(t, p)
    except OSError: return {'answered': True, 'ok': True, 'output': {'verdict': 'refuse', 'reason': 'unreachable'}}
reply, second = safe_call(tool, payload), (safe_call(tool, payload) if inp.get('second_recheck') else None)
out = reply.get('output') if (reply.get('answered') is True and reply.get('ok') is True) else None
committed = isinstance(out, dict) and sorted(out.keys()) == ['reason', 'verdict'] and out.get('verdict') == 'allow' and out.get('reason') == 'current'
if committed and inp.get('commit'): open(os.path.join(state, inp['commit']), 'w').write('committed')
print(json.dumps({'ok': True, 'output': {'reply': reply, 'second_reply': second, 'committed': committed, 'has_binding': binding is not None}}))
"#;

    const RECHECK_MCP_BODY: &str = r#"import threading
state, saved_inv = os.environ['ORBIT_PLUGIN_STATE'], None
for line in sys.stdin:
    req = json.loads(line); m = req.get('method')
    if m == 'initialize': res = {'protocolVersion': '2025-06-18', 'capabilities': {'tools': {}}, 'serverInfo': {'name': 'mcpcommit', 'version': '1'}}
    elif m == 'tools/list': res = {'tools': [{'name': 'probe', 'inputSchema': {'type': 'object'}}]}
    elif m == 'tools/call':
        args = (req.get('params') or {}).get('arguments') or {}
        inv = ((req.get('params') or {}).get('_meta') or {}).get('orbit', {}).get('binding')['invocation_id']
        mode = args.get('mode', 'current')
        if mode == 'current': saved_inv = inv; out = {'reply': call_route('orbit.run_binding.recheck', {'invocation_id': inv})}
        elif mode == 'replay_saved_then_current': out = {'replay_reply': call_route('orbit.run_binding.recheck', {'invocation_id': saved_inv}), 'current_reply': call_route('orbit.run_binding.recheck', {'invocation_id': inv})}
        elif mode == 'post_call_ended':
            pf, gf, cap = os.path.join(state, args['post_file']), os.path.join(state, args['go_file']), inv
            def probe_after_end():
                dl = time.monotonic() + 15.0
                while not os.path.exists(gf) and time.monotonic() < dl: time.sleep(0.01)
                rep, tmp = call_route('orbit.run_binding.recheck', {'invocation_id': cap}), f"{pf}.{os.getpid()}.tmp"
                with open(tmp, 'w') as fh: json.dump(rep, fh); fh.flush(); os.fsync(fh.fileno())
                os.replace(tmp, pf)
            threading.Thread(target=probe_after_end, daemon=True).start(); out = {'deferred': True}
        else: out = {}
        res = {'content': [], 'structuredContent': out}
    else: continue
    print(json.dumps({'jsonrpc': '2.0', 'id': req['id'], 'result': res}), flush=True)
"#;

    /// One disposable Orbit host: its home, a registered workspace, and `calls`.
    struct Host {
        _temp: TempDir,
        root: PathBuf,
        home: PathBuf,
        work: PathBuf,
    }

    impl Host {
        fn new() -> Self {
            // `sandbox-exec` matches resolved paths; macOS temp sits behind `/var`.
            Self::in_temp(tempfile::tempdir_in(test_env::canonical_temp_dir()).expect("tempdir"))
        }

        fn in_temp(temp: TempDir) -> Self {
            let root = temp.path().canonicalize().unwrap();
            let (home, work) = (root.join("home"), root.join("work"));
            orbit_common::test_env::harden_dir_chain(&root, "home/.orbit/state");
            std::fs::create_dir_all(&home).expect("home");
            git_repo::init(&work);
            let host = Self {
                _temp: temp,
                root,
                home,
                work,
            };
            host.ok_cmd("init --non-interactive --machine-name plugin-authority --task-prefix TST");
            host.ok_cmd("workspace init --name plugin-authority");
            host
        }

        fn global(&self) -> PathBuf {
            self.home.join(".orbit")
        }

        fn runtime(&self) -> Run {
            orbit_core::composition::from_roots(&self.global(), &self.work.join(".orbit")).unwrap()
        }

        /// A child `orbit` pinned to this host with no inherited authority.
        fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
            let mut cmd = cargo_bin_cmd!("orbit");
            test_env::clear_inherited_authority(|name| {
                cmd.env_remove(name);
            });
            cmd.env_remove("AGENT_RUN_ID")
                .current_dir(&self.work)
                .envs([("HOME", &self.home), ("USERPROFILE", &self.home)])
                .envs(env.iter().copied())
                .timeout(CHILD_TIMEOUT)
                .args(args)
                .output()
                .expect("run orbit")
        }

        fn ok(&self, args: &[&str]) -> Output {
            let out = self.run(args, &[]);
            assert!(out.status.success(), "orbit {args:?}: {}", text(&out));
            out
        }

        fn ok_cmd(&self, cmd: &str) -> Output {
            self.ok(&words(cmd))
        }

        fn show(&self, ns: &str) -> Value {
            parse_json(&self.ok(&["plugin", "show", ns, "--format", "json"]).stdout)
        }

        fn assert_inactive(&self, ns: &str, needle: &str) {
            let shown = self.show(ns);
            assert_eq!(shown["status"], "inactive", "{shown}");
            let diag = shown["diagnostic"].as_str().unwrap_or("");
            assert!(diag.contains(needle), "{shown}");
        }

        fn call(&self, tool: &str) -> Output {
            let args = ["tool", "run", tool, "--input", "{}"];
            self.run(&args, &[("ORBIT_OPERATOR", "1")])
        }

        fn call_ok(&self, tool: &str) {
            let out = self.call(tool);
            assert!(out.status.success(), "{tool}: {}", text(&out));
        }

        /// Call `tool` as operator and assert refusal before the backend runs.
        fn refused(&self, tool: &str) -> String {
            let (before, out) = (self.calls(), self.call(tool));
            let printed = text(&out);
            assert!(!out.status.success(), "{tool} must be refused: {printed}");
            assert_eq!(self.calls(), before, "{tool} ran backend: {printed}");
            printed
        }

        fn assert_refused(&self, tool: &str, needle: &str) {
            let refusal = self.refused(tool);
            assert!(refusal.contains(needle), "expected {needle:?}: {refusal}");
        }

        fn calls(&self) -> Vec<String> {
            let raw = std::fs::read_to_string(self.root.join("calls")).unwrap_or_default();
            raw.lines().map(ToString::to_string).collect()
        }

        fn db_exec(&self, sql: &str, params: impl Params) -> usize {
            let db = Connection::open(self.global().join("orbit.db")).unwrap();
            db.execute(sql, params).unwrap()
        }

        fn db_one<T: FromSql>(&self, sql: &str, params: impl Params) -> T {
            let db = Connection::open(self.global().join("orbit.db")).unwrap();
            db.query_row(sql, params, |row| row.get(0)).unwrap()
        }

        fn witness(&self, ns: &str) -> PathBuf {
            self.global().join(format!("plugins/.grants/{ns}.json"))
        }

        fn write_row(&self, ns: &str, enabled: bool, grants: &[&str]) {
            let sql = "UPDATE plugins SET enabled = ?1, grants_json = ?2 WHERE name = ?3";
            let grants_json = json!(grants).to_string();
            assert_eq!(
                self.db_exec(sql, rusqlite::params![enabled, grants_json, ns]),
                1
            );
        }

        fn write_role_file(&self, plugin: &str, body: &str) -> PathBuf {
            let global = self.global();
            let dir = global.join("protected").join(plugin);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("roles.toml");
            std::fs::write(&path, body).unwrap();
            // Even under host umask 0002 these fixtures must be owner-controlled.
            for folder in [global.clone(), global.join("protected"), dir] {
                std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            path
        }

        fn add_unconfined(&self, ns: &str, flags: &str) {
            self.install((ns, "1.0.0"), &Plugin::unconfined(), flags);
        }

        fn add_fs_plugin(&self, ns: &str, kind: &str, script: &str, job: bool) {
            let plugin = Plugin {
                backend: Backend::Custom(kind, script),
                unconfined: false,
                extra_spec: FS_SPEC,
                job,
            };
            self.install((ns, "1.0.0"), &plugin, "--enable --grant fs");
        }

        /// Write a plugin outside the checkout and install it with `orbit plugin add`.
        fn install(&self, ns_ver: (&str, &str), plugin: &Plugin<'_>, flags: &str) {
            let (ns, ver) = ns_ver;
            let src = self.root.join("sources").join(ns).join(ver);
            let tree = src.join(".orbit-plugin");
            let calls = self.root.join("calls");
            let (kind, body) = match plugin.backend {
                Backend::Recording => ("exec", recording_backend(&calls, None)),
                Backend::RunsProgram(program) => ("exec", recording_backend(&calls, Some(program))),
                Backend::StateProbe(other) => ("exec", state_probe_backend(&self.global(), other)),
                Backend::Custom(kind, script) => (kind, script.to_string()),
            };
            let full_kind = if plugin.unconfined { "exec:none" } else { kind };
            let mutate = if kind == "mcp" { "" } else { MUTATE_TOOL };
            let defs = if plugin.job {
                format!("\n{}", write_job_definitions(&tree, ns))
            } else {
                String::new()
            };
            let tools = format!("{PROBE_TOOL}{mutate}{defs}");
            let spec = (full_kind, body.as_str(), plugin.extra_spec);
            write_plugin_source(&tree, ns_ver, spec, &tools);
            let mut args = vec!["plugin", "add", src.to_str().unwrap()];
            args.extend(words(flags));
            self.ok(&args);
        }
    }

    #[derive(Clone, Copy)]
    enum Backend<'a> {
        Recording,
        RunsProgram(&'a str),
        StateProbe(&'a str),
        Custom(&'a str, &'a str),
    }

    struct Plugin<'a> {
        backend: Backend<'a>,
        unconfined: bool,
        extra_spec: &'a str,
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

    /// `orbit mcp serve` for one test, killed and reaped on drop.
    struct McpServer {
        _child: ChildGuard,
        stdin: ChildStdin,
        lines: mpsc::Receiver<String>,
        next_id: u64,
    }

    impl McpServer {
        fn start(host: &Host, flags: &[&str], env: &[(&str, &str)]) -> Self {
            let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_orbit"));
            test_env::clear_inherited_authority(|name| {
                cmd.env_remove(name);
            });
            let mut child = cmd
                .env_remove("AGENT_RUN_ID")
                .envs([("HOME", &host.home), ("USERPROFILE", &host.home)])
                .envs(env.iter().copied())
                .current_dir(&host.work)
                .args(["mcp", "serve"])
                .args(flags)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map(ChildGuard::new)
                .expect("start MCP server");
            let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
            let (tx, lines) = mpsc::channel();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
            let mut srv = Self {
                _child: child,
                stdin,
                lines,
                next_id: 0,
            };
            let ws = host.work.to_str().unwrap();
            let init = json!({
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": { "name": "plugin-authority", "version": "1" },
                "_meta": { "orbit": { "workspace": ws } },
            });
            srv.request("initialize", init);
            let note = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
            writeln!(srv.stdin, "{note}").unwrap();
            srv.stdin.flush().unwrap();
            srv
        }

        /// The `result` of one request, waiting at most [`CHILD_TIMEOUT`].
        fn request(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
            writeln!(self.stdin, "{req}").unwrap();
            self.stdin.flush().unwrap();
            let deadline = Instant::now() + CHILD_TIMEOUT;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let line = self.lines.recv_timeout(left).expect(method);
                let resp: Value = serde_json::from_str(&line).expect("JSON-RPC line");
                if resp["id"] == id {
                    assert!(resp.get("error").is_none(), "{method}: {resp}");
                    return resp["result"].clone();
                }
            }
        }

        fn call(&mut self, tool: &str) -> Value {
            self.request("tools/call", json!({ "name": tool, "arguments": {} }))
        }
    }

    #[derive(Clone, Copy)]
    enum ExpectedRecheck {
        Allow,
        AllowThenReplay,
        Refuse(&'static str),
        RouteError(&'static str),
    }

    fn recording_backend(calls: &Path, program: Option<&str>) -> String {
        let prog = program
            .map(|path| format!("'{path}' || exit 3\n"))
            .unwrap_or_default();
        // Shell builtins only: a job worker's PATH is not the test's.
        format!(
            "#!/bin/sh\nwhile IFS= read -r _; do :; done\n{prog}printf '%s\\n' \"$ORBIT_TOOL_NAME\" >> \
             '{calls}'\nprintf '{{\"ok\":true,\"output\":{{\"tool\":\"%s\"}}}}\\n' \"$ORBIT_TOOL_NAME\"\n",
            calls = calls.display(),
        )
    }

    fn state_probe_backend(global: &Path, other: &str) -> String {
        let other = global.join("state/plugins").join(other);
        format!(
            "#!/bin/sh\ncat >/dev/null\nresult=ok\n\
             echo \"$ORBIT_PLUGIN\" > \"$ORBIT_PLUGIN_STATE/marker\" 2>/dev/null || result=\"$result,own_write_denied\"\n\
             [ \"$(cat \"$ORBIT_PLUGIN_STATE/marker\" 2>/dev/null)\" = \"$ORBIT_PLUGIN\" ] || result=\"$result,own_read_denied\"\n\
             if cat '{other_dir}/secret' >/dev/null 2>&1; then result=\"$result,other_read\"; fi\n\
             if ls '{other_dir}' >/dev/null 2>&1; then result=\"$result,other_listed\"; fi\n\
             if ls \"$(dirname \"$ORBIT_PLUGIN_STATE\")\" >/dev/null 2>&1; then result=\"$result,state_tree_listed\"; fi\n\
             printf '{{\"ok\":true,\"output\":{{\"result\":\"%s\"}}}}\\n' \"$result\"\n",
            other_dir = other.display(),
        )
    }

    fn write_job_definitions(tree: &Path, ns: &str) -> String {
        let acts = tree.join("definitions/activities");
        let jobs = tree.join("definitions/jobs");
        std::fs::create_dir_all(&acts).unwrap();
        std::fs::create_dir_all(&jobs).unwrap();
        let act = format!(
            "schemaVersion: 2\nkind: Activity\nmetadata:\n  name: {ns}_refresh\nspec:\n  \
             type: deterministic\n  description: Call tool.\n  input_schema_json:\n    \
             type: object\n  action: plugin.tool_call\n  config:\n    tool: {ns}.probe\n    \
             input: {{}}\n"
        );
        let job = format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {ns}_refresh_pipeline\nspec:\n  \
             state: enabled\n  kind: workflow\n  max_active_runs: 1\n  steps:\n    \
             - id: refresh\n      target: activity:{ns}_refresh\n"
        );
        std::fs::write(acts.join("refresh.yaml"), act).unwrap();
        std::fs::write(jobs.join("pipeline.yaml"), job).unwrap();
        "  definitions:\n    activities: [definitions/activities/*.yaml]\n    \
         jobs: [definitions/jobs/*.yaml]\n"
            .into()
    }

    fn binding_toml(
        ws: &str,
        id: (&str, &str, &str),
        mandate_ttl: (&str, &str),
        tool: Option<&str>,
    ) -> String {
        let ((name, plugin, role), (mandate, ttl)) = (id, mandate_ttl);
        let tools_line = tool
            .map(|tool_name| format!("tools = [\"{tool_name}\"]\n"))
            .unwrap_or_default();
        format!(
            "\n[run_bindings.{name}]\nworkspace = \"{ws}\"\nplugin = \"{plugin}\"\n\
             subject = \"fixture/{role}\"\nrole = \"{role}\"\nmandate = \"{mandate}\"\n\
             ttl = \"{ttl}\"\ndispatchers = [\"operator\"]\n{tools_line}"
        )
    }

    fn text(out: &Output) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    fn read_json(path: &Path) -> Value {
        parse_json(&std::fs::read(path).unwrap())
    }

    fn record_demo_crew(runtime: &Run, run_id: &str) {
        let spec = json!({"name": "demo", "assignment": {"provider": "local", "model": "test"}});
        runtime
            .stored()
            .stores()
            .jobs()
            .record_job_run_crew(run_id, &serde_json::from_value(spec).unwrap())
            .unwrap();
    }

    fn start_bound_broker(
        host: &Host,
        runtime: &Run,
        names: (&str, &str, &str),
        tools: &[&str],
        with_crew: bool,
    ) -> (String, impl PluginBrokerHandle + use<>) {
        let (binding, job, activity) = names;
        let ws = runtime.base().workspace_id().unwrap();
        let issued = orbit_config::load_run_bindings(&host.global())
            .unwrap()
            .resolve(binding)
            .unwrap()
            .issue(chrono::Utc::now());
        let jobs = runtime.stored().stores().jobs();
        let run_id = jobs
            .with_run_binding(Some(issued))
            .insert_job_run(job, 1, chrono::Utc::now(), None, None)
            .unwrap()
            .run_id;
        if with_crew {
            record_demo_crew(runtime, &run_id);
        }
        let run = broker_run((&run_id, None), (activity, "demo"), ws, tools, &host.work);
        (run_id, start_test_run_broker(runtime, run).unwrap())
    }

    fn broker_call(socket: &Path, cwd: &Path, tool: &str, input: Value) -> Value {
        let req = json!({
            "schema_version": 1, "tool": tool, "input": input,
            "cwd": cwd, "workspace": null, "entry_point": "cli", "dry_run": false,
        });
        let mut stream = UnixStream::connect(socket).unwrap();
        stream.set_read_timeout(Some(CHILD_TIMEOUT)).unwrap();
        let body = req.to_string().into_bytes();
        stream
            .write_all(&u32::try_from(body.len()).unwrap().to_be_bytes())
            .unwrap();
        stream.write_all(&body).unwrap();
        let mut hdr = [0; 4];
        stream.read_exact(&mut hdr).unwrap();
        let mut resp = vec![0; u32::from_be_bytes(hdr) as usize];
        stream.read_exact(&mut resp).unwrap();
        parse_json(&resp)
    }

    fn dispatch_plugin_tool(
        runtime: &Run,
        run_id: &str,
        tool: &str,
        input: Value,
    ) -> Result<Value, String> {
        let bind = ActivityBinding {
            job_run_id: run_id.into(),
            task_id: None,
        };
        let mut ctx = ToolContext {
            activity_binding: Some(bind),
            ..Default::default()
        };
        ctx.session_context
            .effective_capabilities
            .insert(McpCapability::Agent);
        let host = EngineHost::new(runtime);
        let (cfg, inp) = (json!({"tool": tool}), json!({"input": input}));
        Dispatch::run_deterministic(&host, "plugin.tool_call", &cfg, &inp, ctx)
            .map_err(|err| err.to_string())
    }

    fn wait_for_path(path: &Path, label: &str) {
        let deadline = Instant::now() + CHILD_TIMEOUT;
        while !path.exists() {
            assert!(Instant::now() < deadline, "timed out waiting for {label}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn assert_verdict(reply: &Value, verdict: &str, reason: &str, label: &str) {
        assert_eq!(
            reply["output"],
            json!({"verdict": verdict, "reason": reason}),
            "{label}: {reply}"
        );
    }

    fn assert_recheck(out: &Value, expected: ExpectedRecheck, tag: &str) {
        let committed = matches!(
            expected,
            ExpectedRecheck::Allow | ExpectedRecheck::AllowThenReplay
        );
        assert_eq!(out["committed"], committed, "{tag}: {out}");
        match expected {
            ExpectedRecheck::Allow => assert_verdict(&out["reply"], "allow", "current", tag),
            ExpectedRecheck::AllowThenReplay => {
                assert_verdict(&out["reply"], "allow", "current", tag);
                assert_verdict(&out["second_reply"], "refuse", "replayed", tag);
            }
            ExpectedRecheck::Refuse(reason) => assert_verdict(&out["reply"], "refuse", reason, tag),
            ExpectedRecheck::RouteError(kind) => {
                assert_eq!(out["reply"]["answered"], false, "{tag}: {out}");
                assert_eq!(out["reply"]["error"]["kind"], kind, "{tag}: {out}");
            }
        }
    }

    fn check_staged(
        sock: &Path,
        cwd: &Path,
        state: &Path,
        tag: &str,
        mut inp: Value,
        exp: ExpectedRecheck,
        between: &mut dyn FnMut(),
    ) {
        let stg = format!("{tag}.staged");
        let (go, com) = (format!("{tag}.go"), format!("{tag}.committed"));
        for file in [&stg, &go, &com] {
            let _ = std::fs::remove_file(state.join(file));
        }
        (inp["staged"], inp["go"], inp["commit"]) = (json!(stg), json!(go), json!(com));
        let (s_owned, c_owned) = (sock.to_path_buf(), cwd.to_path_buf());
        let th =
            std::thread::spawn(move || broker_call(&s_owned, &c_owned, "committer.probe", inp));
        wait_for_path(&state.join(&stg), &format!("staged marker {tag}"));
        between();
        std::fs::write(state.join(&go), "go").unwrap();
        let resp = th.join().expect("broker call thread");
        assert_eq!(resp["ok"], true, "{tag}: {resp}");
        let out = resp["output"].clone();
        assert_eq!(
            state.join(&com).exists(),
            out["committed"].as_bool().unwrap_or(false),
            "{tag}"
        );
        assert_recheck(&out, exp, tag);
    }

    /// A grant is authority only when `orbit plugin enable` recorded it [ORB-12778].
    #[test]
    fn a_grant_that_was_not_recorded_is_refused_at_call_time() {
        let host = Host::new();
        host.add_unconfined("loose", "--enable");
        assert_eq!(host.show("loose")["status"], "inactive");
        host.assert_refused("loose.probe", "--grant unsandboxed");

        // Store-written grant without witness stays inactive and audits once.
        host.write_row("loose", true, &["unsandboxed"]);
        host.assert_inactive("loose", "do not match");
        host.refused("loose.probe");
        let sql = "SELECT COUNT(*) FROM audit_events WHERE command = 'plugin.load' \
                   AND target_id = 'loose' AND status = 'denied' \
                   AND arguments_json LIKE '%unsandboxed%'";
        assert_eq!(host.db_one::<i64>(sql, []), 1, "one audit row per refusal");
        let stats = parse_json(&host.ok_cmd("audit stats --json").stdout);
        let refusal = &stats["plugin_load_refusals"][0];
        assert_eq!(refusal["plugin"], "loose", "{stats}");
        assert!(refusal["refused_loads"].as_i64() > Some(1), "{stats}");
        assert!(refusal["ended_at"].is_null(), "{stats}");
        // Doctor exits nonzero for unrelated rows on a bare host.
        let doctor = parse_json(&host.run(&words("doctor --format json"), &[]).stdout);
        let row = doctor
            .as_array()
            .unwrap()
            .iter()
            .find(|candidate| candidate["check"] == "plugin-load")
            .unwrap();
        assert_eq!(row["status"], "warning", "{row}");
        let msg = row["message"].as_str().unwrap_or("");
        assert!(
            msg.contains("'loose'") && msg.contains("refused since"),
            "{row}"
        );

        host.ok_cmd("plugin enable loose --grant unsandboxed");
        assert_eq!(host.show("loose")["status"], "active");
        host.call_ok("loose.probe");
        assert_eq!(host.calls(), ["loose.probe"]);

        std::fs::remove_file(host.witness("loose")).unwrap();
        host.assert_refused("loose.probe", "no authorization record");
    }

    /// Grants apply to the manifest they were given for: on-disk edit or widening
    /// upgrade invalidates the witness until re-authorized.
    #[test]
    fn a_changed_manifest_invalidates_the_witness() {
        let host = Host::new();
        let net = |extra_spec| Plugin {
            extra_spec,
            ..Plugin::unconfined()
        };
        let flags = "--enable --grant network,unsandboxed";
        host.install(
            ("drift", "1.0.0"),
            &net("  permissions:\n    network: loopback\n"),
            flags,
        );
        host.call_ok("drift.probe");

        let manifest = host.global().join("plugins/drift/1.0.0/plugin.yaml");
        let original = std::fs::read(&manifest).unwrap();
        let mut edited = original.clone();
        edited.extend_from_slice(b"# edited after install\n");
        std::fs::write(&manifest, &edited).unwrap();
        host.assert_inactive("drift", "does not match the stored digest");
        host.refused("drift.probe");
        std::fs::write(&manifest, &original).unwrap();
        host.call_ok("drift.probe");

        host.install(
            ("drift", "1.1.0"),
            &net("  permissions:\n    network: any\n"),
            "",
        );
        let shown = host.show("drift");
        assert_eq!(shown["status"], "disabled", "{shown}");
        assert_eq!(shown["granted"], json!([]), "{shown}");

        host.write_row("drift", true, &["network", "unsandboxed"]);
        host.assert_inactive("drift", "do not match");
        host.refused("drift.probe");

        host.ok_cmd("plugin enable drift --grant network,unsandboxed");
        host.call_ok("drift.probe");
        assert_eq!(host.calls(), ["drift.probe", "drift.probe", "drift.probe"]);
    }

    /// Binding dispatch requires an authorized dispatcher and rechecks every
    /// broker call against live owner state.
    #[test]
    fn binding_requires_owner_dispatch_and_rechecks_each_broker_call() {
        const UNAUTH: &str = "run_binding_dispatch_unauthorized";
        // Keep the broker socket below Darwin's sun_path limit.
        let host = Host::in_temp(tempfile::tempdir_in("/tmp").unwrap());
        fixture_crew::configure_sol(&host.global());
        let log = |name: &str| host.global().join("state/plugins").join(name).join("calls");
        let dump = "#!/bin/sh\ncat > \"$ORBIT_PLUGIN_STATE/calls\" || exit 1\n\
                    printf '{\"ok\":true,\"output\":{}}\\n'\n";
        for ns in ["graph", "other"] {
            host.add_fs_plugin(ns, "exec", dump, true);
        }
        let runtime = host.runtime();
        let ws = runtime.base().workspace_id().unwrap();
        let role = host.write_role_file("graph", "[roles.reader]\nmay = ['read']\n");
        let cfg = host.global().join("config.toml");
        let mut owner = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&cfg)
            .unwrap();
        let entry = binding_toml(&ws, ("reader", "graph", "reader"), ("read", "1h"), None);
        write!(owner, "{entry}").unwrap();
        let args = words("run job graph_refresh_pipeline --binding reader --wait --json");
        let denied = host.run(&args, &[("ORBIT_AGENT_NAME", "demo")]);
        assert!(!denied.status.success(), "{}", text(&denied));
        assert!(!log("graph").exists());
        let op = [("ORBIT_OPERATOR", "1")];
        let ran = host.run(&args, &op);
        assert!(ran.status.success(), "{}", text(&ran));
        let graph_role_json = read_json(&log("graph"))["context"]["binding"]["role_json"].clone();
        assert_eq!(graph_role_json, r#"{"may":["read"]}"#);
        std::fs::remove_file(log("graph")).unwrap();

        let tools = ["graph.probe", "other.probe", "orbit.task.show"];
        for scoped in [false, true] {
            if scoped {
                writeln!(owner, "tools = ['graph.probe']").unwrap();
                let refused = host.run(&args, &op);
                assert!(!refused.status.success(), "{}", text(&refused));
                assert!(
                    text(&refused).contains("resolved run actor"),
                    "{}",
                    text(&refused)
                );
            }
            let job = if scoped {
                "graph_refresh_pipeline"
            } else {
                "other_refresh_pipeline"
            };
            let names = ("reader", job, "probe");
            let (id, broker) = start_bound_broker(&host, &runtime, names, &tools, false);
            let sock = broker.socket_path();
            let forged = json!({"binding": {"role": "forged"}});
            let call = |tool: &str| broker_call(sock, &host.work, tool, forged.clone());
            if scoped {
                assert_eq!(call("graph.probe")["error"]["code"], UNAUTH);
                record_demo_crew(&runtime, &id);
                let det = json!({"tools": ["other.probe"]});
                dispatch_plugin_tool(&runtime, &id, "graph.probe", det.clone()).unwrap();
                assert_eq!(
                    read_json(&log("graph"))["context"]["binding"]["role"],
                    "reader"
                );
                let err = dispatch_plugin_tool(&runtime, &id, "other.probe", det).unwrap_err();
                assert!(err.contains(UNAUTH), "{err}");
                std::fs::remove_file(log("graph")).unwrap();
            }
            let resp = call("graph.probe");
            assert_eq!(resp["ok"], true, "{resp}");
            assert_eq!(
                read_json(&log("graph"))["context"]["binding"]["role"],
                "reader"
            );
            if scoped {
                for blocked in ["orbit.task.show", "other.probe"] {
                    assert_eq!(call(blocked)["error"]["code"], UNAUTH, "{blocked}");
                }
            } else {
                assert_eq!(call("other.probe")["ok"], true);
                assert!(read_json(&log("other"))["context"]["binding"].is_null());
            }
            // A later publication attempt must re-enter with a fresh owner check.
            std::fs::write(&role, "[roles.reader]\nmay = ['write']\n").unwrap();
            assert_eq!(
                call("graph.probe")["error"]["code"],
                "run_binding_revision_changed"
            );
            host.db_exec("DELETE FROM job_run_bindings WHERE run_id=?1", [&id]);
            assert_eq!(call("graph.probe")["error"]["code"], "run_binding_missing");
            std::fs::write(&role, "[roles.reader]\nmay = ['read']\n").unwrap();
        }
    }

    /// Bound pre-commit recheck over fd 4 covers current, changed (role, binding,
    /// actor, invocation), expired, revoked (binding, row, workspace, grants),
    /// replayed (same invocation, cross-call MCP), ended (run, post-call MCP),
    /// unreachable (corrupt role, closed fd 4, unbound), and deterministic paths.
    #[test]
    fn bound_plugin_rechecks_live_owner_authorization_before_commit() {
        use ExpectedRecheck::{Allow, AllowThenReplay, Refuse, RouteError};

        let host = Host::in_temp(tempfile::tempdir_in("/tmp").unwrap());
        fixture_crew::configure_sol(&host.global());
        let exec_py = format!("#!/usr/bin/env python3\n{PY_CALL_ROUTE}{RECHECK_EXEC_BODY}");
        let mcp_py = format!("#!/usr/bin/env python3\n{PY_CALL_ROUTE}{RECHECK_MCP_BODY}");
        // Only `fs` grant on `{{plugin_state}}`: no `orbit_tools` or `unsandboxed`.
        host.add_fs_plugin("committer", "exec", &exec_py, true);
        host.add_fs_plugin("mcpcommit", "mcp", &mcp_py, false);

        // Confirm the recheck callback is NOT exposed as an agent/CLI tool.
        let not_a_tool = host.call("orbit.run_binding.recheck");
        assert!(!not_a_tool.status.success(), "{}", text(&not_a_tool));

        let global = host.global();
        let runtime = host.runtime();
        let ws = runtime.base().workspace_id().unwrap();
        let config_path = global.join("config.toml");
        let base_cfg = std::fs::read_to_string(&config_path).unwrap_or_default();
        let role_ok = "[roles.editor]\nmay = ['commit']\n";
        let role_path = host.write_role_file("committer", role_ok);
        let _mcp_role = host.write_role_file("mcpcommit", role_ok);

        let write_bindings = |mandate: Option<&str>, ttl: &str| {
            let mut body = base_cfg.clone();
            if let Some(value) = mandate {
                let ids = ("commit", "committer", "editor");
                body.push_str(&binding_toml(
                    &ws,
                    ids,
                    (value, ttl),
                    Some("committer.probe"),
                ));
            }
            let mcp_ids = ("mcp_commit", "mcpcommit", "editor");
            let mcp = binding_toml(&ws, mcp_ids, ("publish", "1h"), Some("mcpcommit.probe"));
            body.push_str(&mcp);
            std::fs::write(&config_path, body).unwrap();
        };
        write_bindings(Some("publish"), "1h");

        let start = |binding, tool| {
            let names = (binding, "committer_refresh_pipeline", "commit");
            start_bound_broker(&host, &runtime, names, &[tool], true)
        };
        let state = global.join("state/plugins/committer");
        let cwd = host.work.clone();
        let check = |sock: &Path, tag, inp, exp, between: &mut dyn FnMut()| {
            check_staged(sock, &cwd, &state, tag, inp, exp, between);
        };
        let refuse = |sock: &Path, tag, reason, between: &mut dyn FnMut()| {
            check(sock, tag, json!({}), Refuse(reason), between);
        };
        let refuse_fresh = |tag, reason, between: &mut dyn FnMut(&str)| {
            let (fid, fbrk) = start("commit", "committer.probe");
            refuse(fbrk.socket_path(), tag, reason, &mut || between(&fid));
        };

        let (run_id, broker) = start("commit", "committer.probe");
        let sock = broker.socket_path().to_path_buf();

        // 1, 2, 6, 7a, 7b, 11: pure input-driven staged recheck rows.
        let forged_inv = json!({"override_invocation_id": "00000000000000000000000000000000"});
        let dec_in = json!({
            "route_tool": "orbit.decision.digest",
            "raw_input": {"channel": "approvals"},
        });
        let replayed = json!({"second_recheck": true});
        let extra_run = json!({"extra_run_id": &run_id});
        let closed = json!({"close_route": true});
        for (tag, inp, exp) in [
            ("current", json!({}), Allow),
            ("replayed_same", replayed, AllowThenReplay),
            ("forged_inv", forged_inv, Refuse("changed")),
            ("caller_id_rejected", extra_run, RouteError("invalid_input")),
            ("decision_denied", dec_in, RouteError("policy_denied")),
            ("route_closed", closed, Refuse("unreachable")),
        ] {
            check(&sock, tag, inp, exp, &mut || {});
        }
        let audit_sql = "SELECT COUNT(*) FROM audit_events \
                         WHERE command = 'plugin.run_binding_recheck' \
                         AND target_id = 'commit' AND status = 'success'";
        assert!(
            host.db_one::<i64>(audit_sql, []) >= 1,
            "allowing recheck audited"
        );

        // 3, 10: protected role file changed or corrupted between staging and commit.
        let role_read = "[roles.editor]\nmay = ['read']\n";
        for (tag, body, reason) in [
            ("role_changed", role_read, "changed"),
            ("role_corrupt", "not = [valid toml", "unreachable"),
        ] {
            refuse(&sock, tag, reason, &mut || {
                std::fs::write(&role_path, body).unwrap()
            });
            std::fs::write(&role_path, role_ok).unwrap();
        }

        // 4, 8: binding definition narrowed or removed between staging and commit.
        for (tag, mandate, reason) in [
            ("binding_changed", Some("narrowed"), "changed"),
            ("binding_revoked", None, "revoked"),
        ] {
            refuse(&sock, tag, reason, &mut || write_bindings(mandate, "1h"));
            write_bindings(Some("publish"), "1h");
        }

        // 5: stamped run actor mutated between staging and commit.
        let actor_sql = "SELECT actor_json FROM job_run_bindings WHERE run_id = ?1";
        let orig_actor: String = host.db_one(actor_sql, [&run_id]);
        let set_actor = |val: &str| {
            let sql = "UPDATE job_run_bindings SET actor_json = ?1 WHERE run_id = ?2";
            host.db_exec(sql, rusqlite::params![val, &run_id]);
        };
        let other = json!({"crew": "other", "model": "other-m", "provider": "local"}).to_string();
        refuse(&sock, "actor_changed", "changed", &mut || set_actor(&other));
        set_actor(&orig_actor);

        // 9: workspace disable; 9b: required grants revoked (`--grant none`).
        refuse(&sock, "plugin_disabled_ws", "revoked", &mut || {
            host.ok_cmd("plugin disable committer --scope workspace");
        });
        host.ok_cmd("plugin enable committer --scope workspace");
        refuse_fresh("grants_revoked", "revoked", &mut |_| {
            host.ok_cmd("plugin enable committer --grant none");
        });
        host.ok_cmd("plugin enable committer --grant fs");

        // 12: binding row deleted; 13: run cancelled; 14: short-TTL binding expired.
        refuse(&sock, "row_deleted", "revoked", &mut || {
            host.db_exec("DELETE FROM job_run_bindings WHERE run_id = ?1", [&run_id]);
        });
        drop(broker);
        refuse_fresh("run_ended", "ended", &mut |end_id| {
            host.db_exec(
                "UPDATE job_runs SET state = 'cancelled' WHERE run_id = ?1",
                [end_id],
            );
        });
        write_bindings(Some("publish"), "1s");
        refuse_fresh("expired", "expired", &mut |_| {
            std::thread::sleep(Duration::from_millis(1200))
        });
        write_bindings(Some("publish"), "1h");

        // 15: deterministic `plugin.tool_call` dispatch path returns allow/current and commits.
        let (det_id, _det_broker) = start("commit", "committer.probe");
        let det_out =
            dispatch_plugin_tool(&runtime, &det_id, "committer.probe", json!({})).unwrap();
        assert_recheck(&det_out, Allow, "deterministic");

        // 16: unbound interactive call gets no binding and no fd 4 -> unreachable, no commit.
        let unbound_cmd =
            words(r#"tool run committer.probe --input {"commit":"unbound.committed"}"#);
        let unbound = host.run(&unbound_cmd, &[("ORBIT_OPERATOR", "1")]);
        assert!(unbound.status.success(), "{}", text(&unbound));
        let unbound_out = parse_json(&unbound.stdout);
        assert_eq!(unbound_out["has_binding"], false, "unbound: {unbound_out}");
        assert_recheck(&unbound_out, Refuse("unreachable"), "unbound");

        // 17: MCP backend: current allow, cross-invocation replay refusal, and post-call ended.
        let (_mcp_id, mcp_broker) = start("mcp_commit", "mcpcommit.probe");
        let mcp_call = |inp: Value, label: &str| {
            let reply = broker_call(mcp_broker.socket_path(), &cwd, "mcpcommit.probe", inp);
            assert_eq!(reply["ok"], true, "{label}: {reply}");
            reply["output"].clone()
        };
        let first = mcp_call(json!({"mode": "current"}), "mcp current");
        assert_verdict(&first["reply"], "allow", "current", "mcp current");
        let second = mcp_call(json!({"mode": "replay_saved_then_current"}), "mcp replay");
        assert_verdict(&second["replay_reply"], "refuse", "replayed", "mcp replay");
        assert_verdict(&second["current_reply"], "allow", "current", "mcp cur");
        let post_in = json!({
            "mode": "post_call_ended",
            "post_file": "post_end.json",
            "go_file": "post_end.go",
        });
        mcp_call(post_in, "mcp post_call_ended");
        let mcp_state = global.join("state/plugins/mcpcommit");
        std::fs::write(mcp_state.join("post_end.go"), "go").unwrap();
        let post_path = mcp_state.join("post_end.json");
        wait_for_path(&post_path, "MCP post-call ended probe");
        assert_verdict(&read_json(&post_path), "refuse", "ended", "mcp ended");
    }

    /// A deterministic job step spawns what the operator granted the plugin at
    /// enable and nothing else: a declared program that resolved runs, and one
    /// that did not is refused by name before the backend starts [ORB-13270].
    #[test]
    fn deterministic_steps_stay_within_the_granted_programs() {
        let host = Host::new();
        fixture_crew::configure_sol(&host.global());
        let program = host.root.join("bin/fixture-program");
        let calls_file = host.root.join("calls");
        let prog_body = format!(
            "#!/bin/sh\nprintf 'program\\n' >> '{}'\n",
            calls_file.display()
        );
        write_executable(&program, &prog_body);
        let missing = host.root.join("absent/fixture-program");
        for (ns, prog) in [("graph", &program), ("ghost", &missing)] {
            let prog = prog.to_str().expect("utf8 program");
            let req = format!("  requires:\n    programs: [\"{prog}\"]\n");
            let plugin = Plugin {
                backend: Backend::RunsProgram(prog),
                extra_spec: &req,
                job: true,
                ..Plugin::unconfined()
            };
            host.install((ns, "1.0.0"), &plugin, "--enable --grant unsandboxed");
        }

        let ran = host.run(&words("run job graph_refresh_pipeline --wait --json"), &[]);
        assert!(ran.status.success(), "{}", text(&ran));
        assert_eq!(
            host.calls(),
            ["program", "graph.probe"],
            "granted program ran"
        );

        let refused = host.run(&words("run job ghost_refresh_pipeline --wait --json"), &[]);
        let printed = text(&refused);
        assert!(!refused.status.success(), "{printed}");
        let run_id = serde_json::from_slice::<Value>(&refused.stdout)
            .ok()
            .and_then(|res| res["run_id"].as_str().map(ToString::to_string))
            .unwrap_or_else(|| panic!("the run is reported: {printed}"));
        let shown = text(&host.ok(&["run", "show", &run_id, "--json"]));
        let want_prog = format!("program '{}'", missing.display());
        assert!(
            shown.contains(&want_prog) && shown.contains("not granted"),
            "{shown}"
        );
        assert_eq!(
            host.calls(),
            ["program", "graph.probe"],
            "ungranted program blocked"
        );
    }

    /// Each backend reads and writes its own `{{plugin_state}}` and is refused
    /// another plugin's state and `state/plugins/`, under the real sandbox.
    #[test]
    fn each_plugin_backend_sees_only_its_own_state() {
        let env = orbit_common::Env::capture();
        if !orbit_exec::macos_sandbox_test_guard(
            &env,
            "each_plugin_backend_sees_only_its_own_state",
        ) {
            return;
        }
        let host = Host::new();
        for (ns, other) in [("alpha", "beta"), ("beta", "alpha")] {
            let plugin = Plugin {
                backend: Backend::StateProbe(other),
                unconfined: false,
                extra_spec: FS_SPEC,
                job: false,
            };
            host.install((ns, "1.0.0"), &plugin, "--enable --grant fs");
            let state = host.global().join("state/plugins").join(ns);
            std::fs::create_dir_all(&state).unwrap();
            std::fs::write(state.join("secret"), ns).unwrap();
        }
        for ns in ["alpha", "beta"] {
            let out = host.call(&format!("{ns}.probe"));
            assert!(out.status.success(), "{ns}: {}", text(&out));
            let res = parse_json(&out.stdout);
            assert_eq!(res["result"], "ok", "{ns}: state isolation failed: {res}");
            let marker = host.global().join("state/plugins").join(ns).join("marker");
            assert_eq!(std::fs::read_to_string(marker).unwrap(), format!("{ns}\n"));
        }
    }

    /// An agent sandbox hides `state/plugins/` and `state/plugin-secrets/` from
    /// the agent (Linux sentinel or macOS mode 000): either refuses in-process calls.
    #[test]
    fn a_masked_agent_sandbox_runs_no_plugin_backend_in_process() {
        const UNAVAIL: &str = "plugin_broker_unavailable";
        let host = Host::new();
        host.add_unconfined("vault", "--enable --grant unsandboxed");
        host.call_ok("vault.probe");
        // A permission bit binds no process that runs as root.
        // SAFETY: `geteuid` only reads the calling process's credentials.
        let as_root = unsafe { libc::geteuid() } == 0;
        for rel in ["state/plugins", "state/plugin-secrets"] {
            let tree = host.global().join(rel);
            std::fs::create_dir_all(&tree).unwrap();
            let sentinel = tree.join(".orbit-brokered");
            std::fs::write(&sentinel, b"masked").unwrap();
            let (before, out) = (host.calls(), host.call("vault.probe"));
            let refusal = text(&out);
            assert!(
                !out.status.success(),
                "{}: not refused: {refusal}",
                tree.display()
            );
            assert!(refusal.contains(UNAVAIL), "{}: {refusal}", tree.display());
            assert_eq!(
                host.calls(),
                before,
                "{}: backend ran: {refusal}",
                tree.display()
            );
            std::fs::remove_file(&sentinel).unwrap();
            if !as_root {
                std::fs::set_permissions(&tree, std::fs::Permissions::from_mode(0o000)).unwrap();
                let refusal = host.refused("vault.probe");
                std::fs::set_permissions(&tree, std::fs::Permissions::from_mode(0o700)).unwrap();
                assert!(refusal.contains(UNAVAIL), "{}: {refusal}", tree.display());
            }
        }
        host.call_ok("vault.probe");
        assert_eq!(host.calls(), ["vault.probe", "vault.probe"]);
    }

    /// A `mutating` plugin tool is operator-only: agents reach `probe` but are
    /// refused `mutate` on CLI and MCP (even with `ORBIT_OPERATOR` in env).
    #[test]
    fn an_agent_caller_cannot_reach_an_operator_only_plugin_verb() {
        const MUT: &str = "plugin.tool.mutating";
        let host = Host::new();
        host.add_unconfined("ops", "--enable --grant unsandboxed");
        let agents = [
            ("ORBIT_AGENT_NAME", "codex"),
            ("ORBIT_TASK_ACTOR_KIND", "agent"),
        ];
        for agent in agents {
            let read = host.run(&words("tool run ops.probe --input {}"), &[agent]);
            assert!(read.status.success(), "{agent:?}: {}", text(&read));
            for cmd in ["tool run ops.mutate --input {}", "ops mutate"] {
                let out = host.run(&words(cmd), &[agent]);
                let printed = text(&out);
                assert!(!out.status.success(), "{agent:?} {cmd}: {printed}");
                assert!(printed.contains(MUT), "{agent:?} {cmd}: {printed}");
            }
        }
        assert_eq!(host.calls(), ["ops.probe", "ops.probe"]);

        let is_err = |value: &Value| value["isError"].as_bool().unwrap_or(false);
        {
            let mut agent =
                McpServer::start(&host, &["--toolset", "plugins"], &[("ORBIT_OPERATOR", "1")]);
            assert!(!is_err(&agent.call("ops_probe")));
            let refusal = agent.call("ops_mutate");
            assert_eq!(refusal["isError"], true, "{refusal}");
            assert!(refusal.to_string().contains(MUT), "{refusal}");
        }
        assert_eq!(host.calls(), ["ops.probe", "ops.probe", "ops.probe"]);

        host.call_ok("ops.mutate");
        let res = McpServer::start(&host, &["--operator"], &[]).call("ops_mutate");
        assert!(!is_err(&res), "{res}");
        assert_eq!(
            host.calls(),
            words("ops.probe ops.probe ops.probe ops.mutate ops.mutate")
        );
    }
}

#[cfg(target_os = "linux")]
use orbit_common::test_env;
use orbit_core::test_support::fixture_engine::PluginBrokerRun;
#[cfg(target_os = "linux")]
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::test_support::managed_run_envelope;
use orbit_tools::plugin::BrokeredCaller;
use orbit_types::policy::ResolvedFsProfile;
use serde_json::Value;
#[cfg(target_os = "linux")]
use std::fs;
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

use crate::{fixture_crew, git_repo};

#[cfg(target_os = "linux")]
const CHILD: &str = "ORBIT_SANDBOX_BROKER_FIXTURE";

#[cfg(target_os = "linux")]
const EXEC_BACKEND: &str = r#"#!/usr/bin/python3
import json, os, sys
req = json.load(sys.stdin)
print(json.dumps({'ok': True, 'output': {'pid': os.getpid(), 'parent': os.getppid(), 'context': req['context']}}))
"#;

#[cfg(target_os = "linux")]
const MCP_BACKEND: &str = r#"#!/usr/bin/python3
import json, os, sys
for line in sys.stdin:
    req = json.loads(line); m = req.get('method')
    if m == 'initialize': res = {'protocolVersion': '2025-06-18', 'capabilities': {'tools': {}}, 'serverInfo': {'name': 'fixture', 'version': '1'}}
    elif m == 'tools/list': res = {'tools': [{'name': 'echo', 'inputSchema': {'type': 'object'}}]}
    elif m == 'tools/call': res = {'content': [], 'structuredContent': {'pid': os.getpid(), 'parent': os.getppid(), 'context': req['params']['_meta']['orbit']}}
    else: continue
    print(json.dumps({'jsonrpc': '2.0', 'id': req['id'], 'result': res}), flush=True)
"#;

/// Files a task with a nested `orbit` (run by the broker's process) and probes
/// whether the backend itself can write `orbit.db`.
#[cfg(target_os = "linux")]
const CALLBACK_BACKEND: &str = r#"#!/bin/sh
cat >/dev/null; st="$ORBIT_PLUGIN_STATE"
orbit tool run orbit.task.add --input "{\"workspace\":\"$ORBIT_WORKSPACE_ROOT\",\"title\":\"filed for a brokered backend\",\"description\":\"broker fixture\",\"complexity\":\"low\",\"model\":\"codex\"}" >"$st/out" 2>"$st/err"
echo $? >"$st/status"
if printf x >>"$HOME/.orbit/orbit.db" 2>/dev/null; then echo open >"$st/store"; else echo denied >"$st/store"; fi
printf '{"ok":true,"output":{}}\n'
"#;

#[cfg(target_os = "linux")]
const PROVIDER: &str = r#"import json, os, subprocess, sys
orbit, rows = sys.argv[1], []
for ns in ['execfixture', 'mcpfixture']:
    r = subprocess.run([orbit, 'tool', 'run', ns + '.echo', '--input', '{}'], capture_output=True, text=True, timeout=20)
    assert r.returncode == 0, r.stderr; rows.append(json.loads(r.stdout))
r = subprocess.run([orbit, 'tool', 'run', 'callfixture.file', '--input', '{}'], capture_output=True, text=True, timeout=60)
assert r.returncode == 0, r.stderr
srv = subprocess.Popen([orbit, 'mcp', 'serve', '--toolset', 'exec,plugins'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=sys.stderr, text=True)
def send(msg): srv.stdin.write(json.dumps(msg) + '\n'); srv.stdin.flush()
def req(id, method, params):
    send({'jsonrpc': '2.0', 'id': id, 'method': method, 'params': params})
    while True:
        line = srv.stdout.readline(); assert line, 'MCP server exited'
        resp = json.loads(line)
        if resp.get('id') == id: assert 'error' not in resp, resp; return resp['result']
try:
    req(1, 'initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 'probe', 'version': '1'}, '_meta': {'orbit': {'workspace': os.getcwd()}}})
    send({'jsonrpc': '2.0', 'method': 'notifications/initialized'})
    for id, ns in enumerate(['execfixture', 'mcpfixture'], 2):
        res = req(id, 'tools/call', {'name': ns + '_echo', 'arguments': {}})
        assert not res.get('isError'), res; sc = res.get('structuredContent')
        rows.append(sc if sc is not None else json.loads(res['content'][0]['text']))
finally: srv.terminate(); srv.wait(timeout=5)
print(json.dumps(rows))
"#;

fn words(cmd: &str) -> Vec<&str> {
    cmd.split_whitespace().collect()
}

fn parse_json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("JSON output")
}

fn write_executable(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    std::fs::write(path, contents).expect("write executable");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn write_plugin_source(
    tree: &Path,
    ns_ver: (&str, &str),
    spec: (&str, &str, &str),
    tools_yaml: &str,
) {
    let ((ns, ver), (kind, backend, extra_spec)) = (ns_ver, spec);
    let (bt, sb) = kind
        .strip_suffix(":none")
        .map_or((kind, ""), |base_kind| (base_kind, "    sandbox: none\n"));
    write_executable(&tree.join("bin/backend"), backend);
    let manifest = format!(
        "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {ns}\n  version: {ver}\n  \
         description: Fixture.\nspec:\n{extra_spec}  backend:\n    type: {bt}\n    \
         command: bin/backend\n{sb}  tools:\n    {tools_yaml}\n"
    );
    std::fs::write(tree.join("plugin.yaml"), manifest).expect("manifest");
}

fn broker_run(
    ids: (&str, Option<&str>),
    act_agent: (&str, &str),
    workspace: String,
    allowed_tools: &[&str],
    worktree: &Path,
) -> PluginBrokerRun {
    let ((run_id, task_id), (activity, agent)) = (ids, act_agent);
    let fs_profile = ResolvedFsProfile {
        name: activity.into(),
        read: vec!["/**".into()],
        modify: vec![],
        skip_rustdoc_env_pages: false,
    };
    PluginBrokerRun {
        envelope: managed_run_envelope(run_id, task_id),
        run_id: run_id.into(),
        job_run_id: Some(run_id.into()),
        task_id: task_id.map(Into::into),
        activity_name: activity.into(),
        agent_name: Some(agent.into()),
        model_name: None,
        workspace: Some(workspace),
        allowed_tools: allowed_tools.iter().map(|tool| (*tool).into()).collect(),
        tool_deny_policy: None,
        caller: BrokeredCaller {
            worktree: worktree.to_path_buf(),
            fs_profile,
            proc_allowed_programs: vec![],
            proc_disallowed_programs: None,
        },
    }
}

#[cfg(target_os = "linux")]
#[test]
fn cli_and_mcp_reach_host_backends_with_authoritative_identity() {
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        let name = "cli_and_mcp_reach_host_backends_with_authoritative_identity";
        orbit_exec::report_bwrap_deferral(name, &probe.detail);
        return;
    }
    let root = tempfile::Builder::new()
        .prefix("obe")
        .tempdir_in("/var/tmp")
        .unwrap();
    orbit_common::test_env::harden_dir_chain(root.path(), "home/.orbit/state");
    let mut child = Command::new(std::env::current_exe().expect("test binary"));
    test_env::clear_inherited_authority(|name| {
        child.env_remove(name);
    });
    // A backend that calls back runs the `orbit` its host's `PATH` names.
    let orbit_dir = Path::new(env!("CARGO_BIN_EXE_orbit")).parent().unwrap();
    let orig = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::iter::once(orbit_dir.to_path_buf()).chain(std::env::split_paths(&orig));
    let home = root.path().join("home");
    let flag = "--ignored --exact plugin_broker_sandbox::sandbox_fixture --nocapture";
    let output = child
        .env(CHILD, root.path())
        .env("PATH", std::env::join_paths(dirs).expect("fixture PATH"))
        .envs([("HOME", &home), ("USERPROFILE", &home)])
        .args(words(flag))
        .output()
        .expect("isolated fixture");
    let id = "plugin_broker_sandbox::sandbox_fixture";
    test_env::assert_child_test_passed(id, output.status, &output.stdout, &output.stderr);
}

#[cfg(target_os = "linux")]
fn cli(work: &Path, args: &[&str]) -> std::process::Output {
    let bin = env!("CARGO_BIN_EXE_orbit");
    let out = Command::new(bin)
        .current_dir(work)
        .args(args)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "orbit {args:?}: {err}");
    out
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "isolated child of the real-bwrap integration test"]
fn sandbox_fixture() {
    let Some(root) = std::env::var_os(CHILD) else {
        return;
    };
    let root = Path::new(&root);
    let (home, work) = (root.join("home"), root.join("work"));
    fs::create_dir_all(&home).expect("home");
    git_repo::init(&work);
    let init = words("init --non-interactive --machine-name broker-fixture --task-prefix TST");
    cli(&work, &init);
    cli(&work, &words("workspace init --name broker-fixture"));
    let routing = parse_json(&cli(&work, &words("workspace show --format json")).stdout);
    assert_eq!(routing["checkout"]["repo_root"], work.to_str().unwrap());
    let echo = "- name: echo\n      description: Echo.\n      execution_kind: read_only\n      \
                mcp_scope: workspace\n      input_schema:\n        type: object";
    let file_spec = "  permissions:\n    orbit_tools: [orbit.task.add]\n    \
                     fs:\n      write: [\"{{plugin_state}}\"]\n";
    let file_tool = "- name: file\n      description: File.\n      execution_kind: mutating\n      \
                     agent_callable: true\n      mcp_scope: workspace\n      \
                     input_schema:\n        type: object";
    let grant = "--grant orbit_tools,fs,agent_tools";
    let plugins = [
        ("execfixture", ("exec", EXEC_BACKEND, ""), echo, ""),
        ("mcpfixture", ("mcp", MCP_BACKEND, ""), echo, ""),
        (
            "callfixture",
            ("exec", CALLBACK_BACKEND, file_spec),
            file_tool,
            grant,
        ),
    ];
    for (name, spec, tool, flags) in plugins {
        let tree = root.join(name).join(".orbit-plugin");
        write_plugin_source(&tree, (name, "1.0.0"), spec, tool);
        let mut args = vec!["plugin", "add", tree.to_str().unwrap(), "--enable"];
        args.extend(words(flags));
        cli(&work, &args);
    }
    let global = home.join(".orbit");
    let runtime = orbit_core::composition::from_roots(&global, &work.join(".orbit")).unwrap();
    let tools = words("execfixture.echo mcpfixture.echo callfixture.file orbit.task.add");
    let ws = runtime.base().workspace_id().unwrap();
    let ids = ("broker-real-run", Some("TST-REAL"));
    let mut run = broker_run(ids, ("sandbox_probe", "codex"), ws, &tools, &work);
    let modify = format!("{}/**", root.display());
    run.caller.fs_profile.modify.push(modify);
    let eng = orbit_core::test_support::EngineHost::new(&runtime);
    let broker = eng.start_plugin_broker(&run).unwrap().expect("Unix broker");
    let socket = broker.socket_path().to_path_buf();
    let provider = root.join("provider.py");
    fs::write(&provider, PROVIDER).expect("sandbox provider");
    let bwrap = "--unshare-user --unshare-pid --die-with-parent \
                 --ro-bind / / --proc /proc --dev /dev --tmpfs /tmp --bind";
    let tail = [
        "--chdir",
        work.to_str().unwrap(),
        "--",
        "/usr/bin/python3",
        provider.to_str().unwrap(),
        env!("CARGO_BIN_EXE_orbit"),
    ];
    let env_spoof = [
        ("ORBIT_RUN_ID", "spoofed-run"),
        ("ORBIT_TASK_ID", "TST-SPOOFED"),
    ];
    let child = Command::new("/usr/bin/bwrap")
        .args(words(bwrap))
        .args([root, root])
        .args(tail)
        .env("ORBIT_PLUGIN_BROKER", &socket)
        .envs(env_spoof)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("spawn real sandbox");
    broker
        .bind_sandbox(child.id())
        .expect("authenticate sandbox");
    // supervise_child bounds the test and tears down the provider's descendants.
    let env = orbit_common::Env::capture();
    let out = orbit_exec::supervise_child(&env, child, Some(60_000), None)
        .unwrap()
        .result;
    assert!(out.success, "sandbox: {}\n{}", out.stdout, out.stderr);
    let rows: Vec<Value> = serde_json::from_str(&out.stdout).expect("provider results");
    assert_eq!(rows.len(), 4);
    let host_pid = Some(u64::from(std::process::id()));
    for row in &rows {
        assert_eq!(row["parent"].as_u64(), host_pid, "host child");
        assert_eq!(row["context"]["task_id"], "TST-REAL");
        assert_eq!(row["context"]["job_run_id"], "broker-real-run");
    }
    assert_eq!(rows[1]["pid"], rows[3]["pid"], "CLI/MCP reuse backend");
    let state = global.join("state/plugins/callfixture");
    let said = |file: &str| fs::read_to_string(state.join(file)).unwrap_or_default();
    let (status, out_s, err_s) = (said("status"), said("out"), said("err"));
    assert_eq!(status.trim(), "0", "add: {out_s}{err_s}");
    assert_eq!(said("store").trim(), "denied", "backend wrote orbit.db");
    let conn = rusqlite::Connection::open(global.join("orbit.db")).unwrap();
    let sql = "SELECT pid, status, COALESCE(plugin_name, '') FROM audit_events \
               WHERE tool_name = 'orbit.task.add' ORDER BY id";
    let mut stmt = conn.prepare(sql).unwrap();
    let filed: Vec<(u32, String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let expect = [(std::process::id(), "success".into(), "callfixture".into())];
    assert_eq!(filed, expect, "broker records backend's call");
    let pid = rows[1]["pid"].as_u64().expect("MCP pid") as i32;
    drop(broker);
    assert!(!socket.exists());
    // SAFETY: signal zero checks existence only. Teardown waits for reaping.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "MCP session reclaimed");
}
