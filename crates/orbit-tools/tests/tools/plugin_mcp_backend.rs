//! The `mcp` plugin backend's startup and session lifetime through its public
//! call path: paginated `tools/list`, protocol revision negotiation, one-shot
//! decision-apply children, and the action-level callback ceiling.

use orbit_tools::ToolContext;
use orbit_tools::plugin::{McpBackend, McpExpectedTool, PluginBackendSpec};
use orbit_types::plugin::{
    PluginGrant, PluginGrantSet, PluginPermissions, PluginProvenance, PluginSandbox,
};
use orbit_types::task::DecisionApplyProvenance;
use orbit_types::workflow::{ActivityToolDenyPolicy, RunBinding};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;

/// A stdio MCP server configured by `key=value` arguments, since the child's
/// environment is rebuilt by the host:
///
/// - `log=<path>` appends each method it receives, one per line;
/// - `version=<json>` answers `initialize` with that `protocolVersion`;
/// - `page=<n>` serves `tools/list` `n` tools per page behind a cursor;
/// - `cursor=repeat` always returns the same cursor, `cursor=endless` a new
///   empty page forever;
/// - `extra=<name>` advertises one undeclared tool on the last page.
///
/// `tools/call` of `report` answers with its pid, its `ORBIT_ALLOWED_TOOLS`
/// and the callback record it holds on descriptor 3; `fail` answers with a
/// JSON-RPC error.
const SERVER: &str = r#"#!/usr/bin/env python3
import json
import os
import sys

opts = dict(arg.split("=", 1) for arg in sys.argv[1:])
tools = [{"name": name, "inputSchema": {"type": "object"}}
         for name in ("report", "fail", "gamma")]
if "extra" in opts:
    tools.append({"name": opts["extra"], "inputSchema": {"type": "object"}})


def record(method):
    if "log" in opts:
        with open(opts["log"], "a") as log:
            log.write(f"{method}\n")


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def tools_page(params):
    mode = opts.get("cursor")
    if mode == "repeat":
        return {"tools": tools if "cursor" not in params else [], "nextCursor": "same"}
    if mode == "endless":
        at = int(params.get("cursor", "0"))
        return {"tools": tools if at == 0 else [], "nextCursor": str(at + 1)}
    size = int(opts.get("page", len(tools)))
    start = int(params.get("cursor", "0"))
    page = {"tools": tools[start:start + size]}
    if start + size < len(tools):
        page["nextCursor"] = str(start + size)
    return page


for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    record(method)
    if "id" not in request:
        continue
    params = request.get("params") or {}
    if method == "initialize":
        version = json.loads(opts["version"]) if "version" in opts else params["protocolVersion"]
        result = {"protocolVersion": version, "capabilities": {"tools": {}},
                  "serverInfo": {"name": "mcp-fixture", "version": "1.0.0"}}
    elif method == "tools/list":
        result = tools_page(params)
    elif method == "tools/call" and params.get("name") == "fail":
        send({"jsonrpc": "2.0", "id": request["id"],
              "error": {"code": -32603, "message": "deliberate failure"}})
        continue
    elif method == "tools/call":
        held = os.pread(3, 65536, 0).decode()
        result = {"structuredContent": {
            "pid": os.getpid(),
            "allowed": os.environ.get("ORBIT_ALLOWED_TOOLS", ""),
            "record": json.loads(held),
        }}
    else:
        continue
    send({"jsonrpc": "2.0", "id": request["id"], "result": result})
"#;

/// The supported record bound, 8 KiB, which the host measures with the
/// widest pid and start time a bound record can carry.
const MAX_SESSION_BYTES: usize = 8 * 1024;

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    command: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("fixture root");
        let root = temp.path().canonicalize().expect("physical root");
        let command = root.join("server.py");
        std::fs::write(&command, SERVER).expect("write server");
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755))
            .expect("executable server");
        Self {
            _temp: temp,
            root,
            command,
        }
    }

    fn spec(&self, args: &[String], orbit_tools: &[&str]) -> Arc<PluginBackendSpec> {
        let grants =
            PluginGrantSet::from_grants([PluginGrant::Unsandboxed, PluginGrant::OrbitTools]);
        Arc::new(PluginBackendSpec {
            provenance: PluginProvenance {
                name: "mcpfixture".into(),
                version: "1.0.0".into(),
                manifest_digest: "fixture".into(),
                grants: grants.to_recorded(),
            },
            plugin_root: self.root.clone(),
            state_dir: self.root.join("state"),
            global_root: self.root.join("global"),
            command: self.command.clone(),
            args: args.to_vec(),
            timeout_ms: Some(10_000),
            // The fixture writes its method log outside any sandbox root; it
            // holds the explicit opt-out grant.
            sandbox: PluginSandbox::None,
            permissions: PluginPermissions {
                orbit_tools: orbit_tools.iter().map(|tool| (*tool).to_string()).collect(),
                ..Default::default()
            },
            programs: Vec::new(),
            program_paths: Default::default(),
            followed_programs: Default::default(),
            program_grant_store: Default::default(),
            file_guard: Default::default(),
            config: Default::default(),
            grants,
            secrets: Default::default(),
        })
    }

    fn backend(&self, args: &[String], orbit_tools: &[&str]) -> McpBackend {
        McpBackend::new(
            self.spec(args, orbit_tools),
            ["report", "fail", "gamma"]
                .map(|verb| McpExpectedTool {
                    verb: verb.into(),
                    input_schema: Some(json!({ "type": "object" })),
                })
                .to_vec(),
        )
    }

    fn ctx(&self) -> ToolContext {
        ToolContext {
            cwd: Some(self.root.to_string_lossy().into_owned()),
            workspace_root: Some(self.root.clone()),
            proc_spawn_environment: Some(vec![
                ("HOME".into(), self.root.to_string_lossy().into_owned()),
                (
                    "PATH".into(),
                    std::env::var("PATH").expect("interpreter PATH"),
                ),
            ]),
            ..Default::default()
        }
    }

    fn log(&self) -> PathBuf {
        self.root.join("methods.log")
    }

    fn log_arg(&self) -> String {
        format!("log={}", self.log().display())
    }

    fn methods(&self) -> Vec<String> {
        std::fs::read_to_string(self.log())
            .unwrap_or_default()
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }

    fn callback_records(&self) -> usize {
        std::fs::read_dir(self.root.join("global/state/plugin-callbacks"))
            .map(|entries| entries.count())
            .unwrap_or(0)
    }
}

fn call(backend: &McpBackend, ctx: &ToolContext, verb: &str) -> Result<Value, String> {
    backend
        .call(ctx, &format!("mcpfixture.{verb}"), verb, json!({}))
        .map_err(|error| error.to_string())
}

/// Whether `pid` no longer names a process: the child was killed and reaped.
fn process_is_gone(pid: u32) -> bool {
    let pid = libc::pid_t::try_from(pid).expect("pid");
    // SAFETY: signal 0 only checks that the process exists.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    !alive && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[test]
fn a_multi_page_tools_list_matching_the_manifest_starts() {
    let fixture = Fixture::new();
    let backend = fixture.backend(&["page=1".into(), fixture.log_arg()], &[]);
    let ctx = fixture.ctx();
    call(&backend, &ctx, "report").expect("every page together matches the manifest");
    let listed = fixture
        .methods()
        .iter()
        .filter(|method| *method == "tools/list")
        .count();
    assert_eq!(listed, 3, "one request per page of one tool");
}

#[test]
fn a_mismatch_on_a_later_tools_list_page_still_refuses_the_plugin() {
    let fixture = Fixture::new();
    let backend = fixture.backend(&["page=2".into(), "extra=undeclared".into()], &[]);
    let error = call(&backend, &fixture.ctx(), "report").expect_err("a later page disagrees");
    assert!(
        error.contains("'undeclared'") && error.contains("does not declare"),
        "{error}"
    );
    let again = call(&backend, &fixture.ctx(), "report").expect_err("refusal is permanent");
    assert!(again.contains("refused to start"), "{again}");
}

#[test]
fn tools_list_traversal_stops_on_a_repeated_cursor_and_at_its_page_bound() {
    let fixture = Fixture::new();
    let backend = fixture.backend(&["cursor=repeat".into()], &[]);
    let error = call(&backend, &fixture.ctx(), "report").expect_err("a repeated cursor");
    assert!(error.contains("repeated the tools/list cursor"), "{error}");

    let backend = fixture.backend(&["cursor=endless".into(), fixture.log_arg()], &[]);
    let error = call(&backend, &fixture.ctx(), "report").expect_err("an endless list");
    assert!(
        error.contains("did not finish tools/list within"),
        "{error}"
    );
    let listed = fixture
        .methods()
        .iter()
        .filter(|method| *method == "tools/list")
        .count();
    assert_eq!(listed, 64, "traversal is bounded");
}

#[test]
fn an_unsupported_or_non_string_protocol_revision_is_refused_before_initialized() {
    for (version, expected) in [
        (
            r#""2024-11-05""#,
            "selected MCP protocol revision '2024-11-05'",
        ),
        ("null", "not a revision string"),
        ("20250618", "not a revision string"),
    ] {
        let fixture = Fixture::new();
        let backend = fixture.backend(&[format!("version={version}"), fixture.log_arg()], &[]);
        let error = call(&backend, &fixture.ctx(), "report")
            .expect_err("the host cannot speak that revision");
        assert!(error.contains(expected), "{version}: {error}");
        assert_eq!(
            fixture.methods(),
            ["initialize"],
            "{version}: neither initialized nor tools/list is sent"
        );
    }

    let fixture = Fixture::new();
    let backend = fixture.backend(&[r#"version="2025-06-18""#.into(), fixture.log_arg()], &[]);
    call(&backend, &fixture.ctx(), "report").expect("the supported revision starts");
    assert_eq!(
        fixture.methods()[..3],
        ["initialize", "notifications/initialized", "tools/list"]
    );
}

fn decision(request_id: &str) -> DecisionApplyProvenance {
    DecisionApplyProvenance {
        request_id: request_id.into(),
        answered_by: "operator".into(),
        via: "dashboard".into(),
    }
}

/// Distinct dashboard answers each get a child carrying their own decision
/// provenance, and each child, its callback record, its readers and its
/// startup entry are released when the apply settles, on success and on
/// error. An ordinary caller's session is still reused across calls.
#[test]
fn one_shot_decision_children_are_released_and_ordinary_sessions_reused() {
    let fixture = Fixture::new();
    let backend = fixture.backend(&[], &[]);

    for (request, verb) in [
        ("dreq-1", "report"),
        ("dreq-2", "report"),
        ("dreq-3", "fail"),
    ] {
        let ctx = ToolContext {
            decision_apply: Some(decision(request)),
            ..fixture.ctx()
        };
        match call(&backend, &ctx, verb) {
            Ok(output) => {
                assert_eq!(
                    output["record"]["spawning_caller"]["decision"]["request_id"], request,
                    "the child carries its own answer's provenance"
                );
                let pid = output["pid"].as_u64().expect("pid") as u32;
                assert!(
                    process_is_gone(pid),
                    "{request}: the child is reaped on return"
                );
            }
            Err(error) => assert!(error.contains("deliberate failure"), "{error}"),
        }
        assert_eq!(
            backend.retained_entries(),
            (0, 0),
            "{request}: no session or startup entry outlives the apply"
        );
        assert_eq!(backend.child_pid(&ctx), None);
        assert_eq!(
            fixture.callback_records(),
            0,
            "{request}: the callback record is removed"
        );
    }

    let ctx = fixture.ctx();
    let first = call(&backend, &ctx, "report").expect("ordinary call");
    let second = call(&backend, &ctx, "report").expect("ordinary call again");
    assert_eq!(
        first["pid"], second["pid"],
        "an ordinary session reuses its child"
    );
    assert_eq!(backend.retained_entries(), (1, 1));
    assert!(backend.is_running());
}

/// A manifest family meets a caller that allows only some of its actions:
/// the ceiling keeps exactly those actions, in the child's environment, its
/// minted callback record and (through it) its session key.
#[test]
fn a_partly_allowed_manifest_family_keeps_its_permitted_actions() {
    let fixture = Fixture::new();
    let spec = fixture.spec(&[], &["orbit.run", "orbit.task.list"]);

    let caller = ToolContext {
        allowed_tools: vec![
            "orbit.run:show".into(),
            "orbit.run:list".into(),
            "orbit.task.list".into(),
        ],
        ..fixture.ctx()
    };
    assert_eq!(
        spec.allowed_tools(&caller),
        ["orbit.run:list", "orbit.run:show", "orbit.task.list"]
    );

    let denying = ToolContext {
        tool_deny_policy: Some(ActivityToolDenyPolicy {
            activity: "fixture".into(),
            disallow_list: vec!["orbit.run:resume".into()],
        }),
        ..fixture.ctx()
    };
    assert_eq!(
        spec.allowed_tools(&denying),
        [
            "orbit.run:list",
            "orbit.run:show",
            "orbit.run:observe",
            "orbit.task.list"
        ],
        "a family the disallow list covers only partly loses just that action"
    );

    let bound = ToolContext {
        run_binding: Some(run_binding(&["orbit.run:observe"])),
        ..fixture.ctx()
    };
    assert_eq!(spec.allowed_tools(&bound), ["orbit.run:observe"]);

    let whole = ToolContext {
        allowed_tools: vec!["orbit.run".into()],
        ..fixture.ctx()
    };
    assert_eq!(
        spec.allowed_tools(&whole),
        ["orbit.run"],
        "a whole family stays whole"
    );

    let backend = fixture.backend(&[], &["orbit.run", "orbit.task.list"]);
    let output = call(&backend, &caller, "report").expect("call under the narrowed ceiling");
    assert_eq!(
        output["allowed"],
        "orbit.run:list,orbit.run:show,orbit.task.list"
    );
    assert_eq!(
        output["record"]["effective_tools"],
        json!(["orbit.run:list", "orbit.run:show", "orbit.task.list"])
    );
    let other = ToolContext {
        allowed_tools: vec!["orbit.run:show".into()],
        ..fixture.ctx()
    };
    let narrower = call(&backend, &other, "report").expect("call under another ceiling");
    assert_ne!(
        output["pid"], narrower["pid"],
        "a different action-level ceiling is a different session"
    );
    assert_eq!(
        narrower["record"]["effective_tools"],
        json!(["orbit.run:show"])
    );
}

fn run_binding(tools: &[&str]) -> RunBinding {
    RunBinding {
        tools: Some(tools.iter().map(|tool| (*tool).to_string()).collect()),
        checkout_none: false,
        id: "binding".into(),
        revision: "1".into(),
        actor: None,
        workspace: "workspace".into(),
        plugin: "mcpfixture".into(),
        subject: "subject".into(),
        role: "role".into(),
        mandate: "mandate".into(),
        issued_at: chrono::Utc::now(),
        expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
    }
}

/// A ceiling padded so the record measures `pad` more bytes than `base`.
fn padded_tools(pad: usize) -> Vec<String> {
    vec![
        format!("pad.{}", "x".repeat(pad)),
        "orbit.task.list".to_string(),
    ]
}

/// Launch through the common path with a ceiling of padding `pad`, returning
/// the widest size the host measured when it refused.
fn refused_size(fixture: &Fixture, pad: usize) -> Option<usize> {
    let tools = padded_tools(pad);
    let tools: Vec<&str> = tools.iter().map(String::as_str).collect();
    let backend = fixture.backend(&[], &tools);
    let error = call(&backend, &fixture.ctx(), "report").err()?;
    let measured = error
        .split("would take ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .and_then(|bytes| bytes.parse().ok());
    assert!(
        measured.is_some(),
        "only the bound refuses this launch: {error}"
    );
    measured
}

/// A record exactly at the bound, measured with its widest identity, is
/// minted and still readable by the child after the real pid is bound; one
/// byte more is refused before any record is published.
#[test]
fn callback_records_at_the_bound_stay_readable_and_one_byte_over_is_refused() {
    let fixture = Fixture::new();
    // Mint measures the bare record and the spawn-context binding the full
    // one, so shrink the padding by each reported excess until it launches:
    // the full record then measures exactly the bound at its widest.
    let mut at_bound = MAX_SESSION_BYTES;
    let mut refusals = 0;
    while let Some(measured) = refused_size(&fixture, at_bound) {
        assert!(
            measured > MAX_SESSION_BYTES,
            "{measured} bytes were refused"
        );
        assert_eq!(
            fixture.callback_records(),
            0,
            "a refused launch publishes nothing"
        );
        at_bound -= measured - MAX_SESSION_BYTES;
        refusals += 1;
        assert!(refusals <= 3, "the padding converges");
    }

    assert_eq!(
        refused_size(&fixture, at_bound + 1),
        Some(MAX_SESSION_BYTES + 1),
        "one byte over the bound is refused"
    );
    assert_eq!(
        fixture.callback_records(),
        0,
        "a refused mint publishes nothing"
    );

    let tools = padded_tools(at_bound);
    let tools: Vec<&str> = tools.iter().map(String::as_str).collect();
    let backend = fixture.backend(&[], &tools);
    let output = call(&backend, &fixture.ctx(), "report").expect("a record at the bound");
    let record = &output["record"];
    assert_eq!(
        record["pid"], output["pid"],
        "the child's own identity is bound"
    );
    assert_ne!(record["starttime"], 0);
    let written = serde_json::to_vec(record).expect("record bytes").len();
    assert!(written <= MAX_SESSION_BYTES, "{written} bytes");
}
