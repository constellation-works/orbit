//! Plugin environment admission through both public execution transports.
//! Guards the supplied-caller credential leak and the legacy authority-name
//! exclusion (ORB-14256, ORB-12768).

use orbit_tools::plugin::{
    McpBackend, McpExpectedTool, PluginBackend, PluginBackendSpec, PluginProgramGrants, PluginTool,
    PluginToolBinding,
};
use orbit_tools::{
    DeterministicStepPrograms, Tool, ToolCaller, ToolContext, WitnessedProgramGrant,
};
use orbit_types::plugin::{
    PluginExecutionKind, PluginGrant, PluginGrantSet, PluginPermissions, PluginProvenance,
    PluginSandbox,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// The child reports the environment it actually received. The exec and MCP
// protocols exercise their real launch paths, including callback stamping.
const BACKEND: &str = r#"#!/usr/bin/env python3
import json
import os
import sys

def environment():
    os.fstat(int(os.environ["ORBIT_PLUGIN_CALLBACK_FD"]))
    return dict(os.environ)

def send(value):
    print(json.dumps(value), flush=True)

if sys.argv[1] == "exec":
    json.load(sys.stdin)
    send({"ok": True, "output": environment()})
else:
    for line in sys.stdin:
        request = json.loads(line)
        method = request["method"]
        if method == "initialize":
            result = {"protocolVersion": request["params"]["protocolVersion"],
                      "capabilities": {"tools": {}},
                      "serverInfo": {"name": "env-fixture", "version": "1.0.0"}}
        elif method == "tools/list":
            result = {"tools": [{"name": "environment", "inputSchema": {"type": "object"}}]}
        elif method == "tools/call":
            result = {"content": [], "structuredContent": environment()}
        else:
            continue
        send({"jsonrpc": "2.0", "id": request["id"], "result": result})
"#;

const PROGRAM_BACKEND: &str = r#"#!/usr/bin/env python3
import json
import os
import shutil
import sys

def report():
    os.fstat(int(os.environ["ORBIT_PLUGIN_CALLBACK_FD"]))
    return {
        "PATH": os.environ.get("PATH", ""),
        "myprog": shutil.which("myprog") or "",
        "otherprog": shutil.which("otherprog") or "",
        "goneprog": shutil.which("goneprog") or "",
        "retargetedprog": shutil.which("retargetedprog") or "",
        "unresolvedprog": shutil.which("unresolvedprog") or "",
        "aliasprog": shutil.which("aliasprog") or "",
    }

def send(value):
    print(json.dumps(value), flush=True)

if sys.argv[1] == "exec":
    json.load(sys.stdin)
    send({"ok": True, "output": report()})
else:
    for line in sys.stdin:
        request = json.loads(line)
        method = request["method"]
        if method == "initialize":
            result = {"protocolVersion": request["params"]["protocolVersion"],
                      "capabilities": {"tools": {}},
                      "serverInfo": {"name": "env-fixture", "version": "1.0.0"}}
        elif method == "tools/list":
            result = {"tools": [{"name": "environment", "inputSchema": {"type": "object"}}]}
        elif method == "tools/call":
            result = {"content": [], "structuredContent": report()}
        else:
            continue
        send({"jsonrpc": "2.0", "id": request["id"], "result": result})
"#;

struct FollowFixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    link: PathBuf,
    original: PathBuf,
    updated: PathBuf,
    spec: PluginBackendSpec,
    ctx: ToolContext,
}

impl FollowFixture {
    fn new() -> Self {
        // Seatbelt grants write access to OS scratch, so keep the trusted
        // links outside it. Linux plugins have no ambient scratch write root.
        let temp = if cfg!(target_os = "macos") {
            tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("fixture outside scratch")
        } else {
            tempfile::tempdir().expect("fixture root")
        };
        let root = temp.path().canonicalize().expect("physical root");
        let plugin_root = root.join("plugin");
        std::fs::create_dir(&plugin_root).expect("create plugin directory");
        let backend = plugin_root.join("backend.py");
        let script = PROGRAM_BACKEND.replace(
            r#""aliasprog": shutil.which("aliasprog") or "","#,
            r#""aliasprog": __import__("subprocess").check_output(["aliasprog"], text=True).strip(),"#,
        );
        write_follow_exec(&backend, &script);
        let original = root.join("program-v1");
        let updated = root.join("program-v2");
        write_follow_exec(&original, "#!/bin/sh\nprintf 'original\n'\n");
        write_follow_exec(&updated, "#!/bin/sh\nprintf 'updated\n'\n");
        let bin = root.join("bin");
        std::fs::create_dir(&bin).expect("create PATH directory");
        let link = bin.join("aliasprog");
        std::os::unix::fs::symlink(&original, &link).expect("create program link");
        let spec = PluginBackendSpec {
            provenance: PluginProvenance {
                name: "env-fixture".into(),
                version: "1.0.0".into(),
                manifest_digest: "fixture".into(),
                grants: Vec::new(),
            },
            plugin_root,
            global_root: root.join("global"),
            state_dir: root.join("global/state/plugins/env-fixture"),
            command: backend,
            args: vec!["exec".into()],
            timeout_ms: None,
            sandbox: PluginSandbox::Default,
            permissions: PluginPermissions::default(),
            programs: vec!["aliasprog".into()],
            program_paths: BTreeMap::from([("aliasprog".into(), original.clone())]),
            followed_programs: BTreeMap::from([("aliasprog".into(), link.clone())]),
            program_grant_store: Default::default(),
            file_guard: Default::default(),
            config: Default::default(),
            grants: PluginGrantSet::default(),
            secrets: Default::default(),
        };
        let ctx = ToolContext {
            cwd: Some(root.to_string_lossy().into_owned()),
            workspace_root: Some(root.clone()),
            proc_spawn_environment: Some(vec![
                ("HOME".into(), root.to_string_lossy().into_owned()),
                ("PATH".into(), "/usr/bin:/bin".into()),
            ]),
            ..Default::default()
        };
        Self {
            _temp: temp,
            root,
            link,
            original,
            updated,
            spec,
            ctx,
        }
    }

    fn tool(spec: PluginBackendSpec, mcp: bool) -> PluginTool {
        let binding = PluginToolBinding {
            provenance: spec.provenance.clone(),
            execution_kind: PluginExecutionKind::ReadOnly,
            agent_callable: false,
            diagnostic: None,
        };
        let backend = if mcp {
            let mut spec = spec;
            spec.args = vec!["mcp".into()];
            PluginBackend::Mcp(Arc::new(McpBackend::new(
                Arc::new(spec),
                vec![McpExpectedTool {
                    verb: "environment".into(),
                    input_schema: None,
                }],
            )))
        } else {
            PluginBackend::Exec(Arc::new(spec))
        };
        PluginTool {
            name: "env-fixture.environment".into(),
            verb: "environment".into(),
            description: "report the declared program's output".into(),
            parameters: Vec::new(),
            input_schema: None,
            compiled_input_schema: None,
            output_schema: None,
            execution_kind: PluginExecutionKind::ReadOnly,
            binding: Arc::new(binding),
            backend,
        }
    }

    fn attested(&self, spec: &PluginBackendSpec) -> ToolContext {
        ToolContext {
            caller: ToolCaller::DeterministicStep(DeterministicStepPrograms {
                activity_allowed_programs: None,
                witnessed: Some(WitnessedProgramGrant {
                    plugin: spec.provenance.name.clone(),
                    programs: Ok(PluginProgramGrants {
                        programs: spec.program_paths.clone(),
                        followed_programs: spec.followed_programs.clone(),
                    }),
                }),
            }),
            ..self.ctx.clone()
        }
    }

    fn retarget(&self, target: &Path) {
        std::fs::remove_file(&self.link).expect("unlink old program");
        std::os::unix::fs::symlink(target, &self.link).expect("retarget program link");
    }
}

#[test]
fn the_step_to_follow_programs_is_a_command_only_when_a_shell_reads_it_right() {
    let step = |names: &[&str]| orbit_tools::plugin::follow_step("env", names.iter().copied());
    assert_eq!(
        step(&["uv", "-tool", "two words"]),
        "run `orbit plugin enable env --follow=uv --follow=-tool --follow='two words'`"
    );
    assert_eq!(
        step(&["uv", "odd\nname"]),
        "enable the plugin again and follow each of these programs: uv, odd\\nname"
    );
}

#[test]
fn caller_credentials_require_a_plugin_env_pass_request_and_grant_for_both_transports() {
    // A value available to the host but omitted by the caller's policy must
    // not be recovered from ambient state when an explicit snapshot exists.
    let _ambient =
        orbit_common::test_env::scoped([("DATABASE_URL", Some("synthetic-host-database"))]);
    let temp = tempfile::tempdir().expect("fixture root");
    let root = temp.path().canonicalize().expect("physical root");
    let command = root.join("backend.py");
    std::fs::write(&command, BACKEND).expect("write backend");
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755))
        .expect("executable backend");

    let baseline = [
        ("HOME", root.to_string_lossy().into_owned()),
        ("LANG", "C".into()),
        ("LC_ALL", "C".into()),
        ("LOGNAME", "fixture-user".into()),
        ("PATH", std::env::var("PATH").expect("interpreter PATH")),
        ("SHELL", "/bin/sh".into()),
        ("TERM", "dumb".into()),
        ("TMPDIR", root.to_string_lossy().into_owned()),
        ("TZ", "UTC".into()),
        ("USER", "fixture-user".into()),
    ];
    let requested = [
        "DATABASE_URL",
        "ORBIT_OPERATOR",
        "ORBIT_WORKSPACE_CLAIM_TOKEN",
    ];
    for transport in ["exec", "mcp"] {
        for (request, grant, caller_admits_database) in [
            (false, false, true),
            (false, true, true),
            (true, false, true),
            (true, true, true),
            (true, true, false),
        ] {
            let mut grants = PluginGrantSet::from_grants([PluginGrant::Unsandboxed]);
            if grant {
                grants =
                    PluginGrantSet::from_grants([PluginGrant::Unsandboxed, PluginGrant::EnvPass]);
            }
            let spec = Arc::new(PluginBackendSpec {
                provenance: PluginProvenance {
                    name: "env-fixture".into(),
                    version: "1.0.0".into(),
                    manifest_digest: "fixture".into(),
                    grants: grants.to_recorded(),
                },
                plugin_root: root.clone(),
                state_dir: root.join("state"),
                global_root: root.join("global"),
                command: command.clone(),
                args: vec![transport.into()],
                timeout_ms: Some(5_000),
                // Environment admission is independent of kernel sandbox
                // availability; the fixture holds the explicit opt-out grant.
                sandbox: PluginSandbox::None,
                permissions: PluginPermissions {
                    // Construct a legacy spec directly so excluded authority
                    // names reach the execution boundary despite validation.
                    env_pass: if request {
                        requested.iter().map(|name| (*name).into()).collect()
                    } else {
                        Vec::new()
                    },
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
            });
            let backend = match transport {
                "exec" => PluginBackend::Exec(Arc::clone(&spec)),
                "mcp" => PluginBackend::Mcp(Arc::new(McpBackend::new(
                    Arc::clone(&spec),
                    vec![McpExpectedTool {
                        verb: "environment".into(),
                        input_schema: None,
                    }],
                ))),
                _ => unreachable!(),
            };
            let tool = PluginTool {
                name: "env-fixture.environment".into(),
                verb: "environment".into(),
                description: "report synthetic environment".into(),
                parameters: Vec::new(),
                input_schema: None,
                execution_kind: PluginExecutionKind::ReadOnly,
                compiled_input_schema: None,
                output_schema: None,
                binding: Arc::new(PluginToolBinding {
                    provenance: spec.provenance.clone(),
                    execution_kind: PluginExecutionKind::ReadOnly,
                    agent_callable: false,
                    diagnostic: None,
                }),
                backend,
            };
            let mut parent: Vec<_> = baseline
                .iter()
                .map(|(key, value)| ((*key).to_string(), value.clone()))
                .collect();
            parent.extend(
                [
                    ("OPENAI_API_KEY", "synthetic-provider-credential"),
                    ("INTERNAL_SERVICE_URL", "synthetic-unrequested-endpoint"),
                    ("ORBIT_OPERATOR", "1"),
                    ("ORBIT_WORKSPACE_CLAIM_TOKEN", "synthetic-claim-token"),
                    ("ORBIT_RUN_ID", "fixture-run"),
                    ("ORBIT_ACTIVITY_ID", "fixture-activity"),
                    ("ORBIT_TOOL_NAME", "caller.tool"),
                    ("ORBIT_ALLOWED_TOOLS", "caller-authority"),
                    ("ORBIT_PROC_ALLOWED_PROGRAMS", "caller-program"),
                ]
                .map(|(key, value)| (key.to_string(), value.to_string())),
            );
            if caller_admits_database {
                parent.push(("DATABASE_URL".into(), "synthetic-caller-database".into()));
            }
            let ctx = ToolContext {
                cwd: Some(root.to_string_lossy().into_owned()),
                workspace_root: Some(root.clone()),
                proc_spawn_environment: Some(parent),
                ..Default::default()
            };
            let env = tool.execute(&ctx, json!({})).expect("child environment");
            let case = format!(
                "{transport}: request={request}, grant={grant}, caller_admits={caller_admits_database}"
            );
            for (key, value) in &baseline {
                assert_eq!(env[key], *value, "{case}: baseline {key}");
            }
            for key in [
                "OPENAI_API_KEY",
                "INTERNAL_SERVICE_URL",
                "ORBIT_OPERATOR",
                "ORBIT_WORKSPACE_CLAIM_TOKEN",
            ] {
                assert!(
                    env.get(key).is_none(),
                    "{case}: unrequested credentials and excluded authority must not reach the child ({key})"
                );
            }
            assert_eq!(
                env.get("DATABASE_URL"),
                (request && grant && caller_admits_database)
                    .then_some(&Value::String("synthetic-caller-database".into())),
                "{case}: env_pass requires both plugin consent and caller admission"
            );
            for (key, value) in [
                ("ORBIT_HOST_API", "1"),
                ("ORBIT_VERSION", env!("CARGO_PKG_VERSION")),
                ("ORBIT_PLUGIN", "env-fixture"),
                ("ORBIT_PLUGIN_VERSION", "1.0.0"),
                ("ORBIT_RUN_ID", "fixture-run"),
                ("ORBIT_ACTIVITY_ID", "fixture-activity"),
                ("ORBIT_ALLOWED_TOOLS", ""),
                ("ORBIT_PROC_ALLOWED_PROGRAMS", ""),
                ("ORBIT_PLUGIN_CALLBACK_FD", "3"),
            ] {
                assert_eq!(env[key], value, "{case}: runtime envelope {key}");
            }
            for key in [
                "ORBIT_PLUGIN_ROOT",
                "ORBIT_TOOL_CWD",
                "ORBIT_WORKSPACE_ROOT",
            ] {
                assert_eq!(env[key], root.to_string_lossy().as_ref(), "{case}: {key}");
            }
            assert_eq!(
                env["ORBIT_PLUGIN_STATE"],
                spec.state_dir.to_string_lossy().as_ref(),
                "{case}: plugin state"
            );
            assert_eq!(
                env.get("ORBIT_TOOL_NAME"),
                (transport == "exec").then_some(&Value::String(tool.name.clone())),
                "{case}: only the per-call exec child has a tool name"
            );
        }
    }
}

#[test]
fn granted_program_directories_are_put_on_child_path_with_restricted_caller_path() {
    let temp = tempfile::tempdir().expect("fixture root");
    let root = temp.path().canonicalize().expect("physical root");
    let command = root.join("backend.py");
    std::fs::write(&command, PROGRAM_BACKEND).expect("write backend");
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755))
        .expect("executable backend");
    let program_dir = root.join("program-bin");
    std::fs::create_dir(&program_dir).expect("program dir");
    for name in ["myprog", "otherprog"] {
        let program = program_dir.join(name);
        std::fs::write(&program, "#!/bin/sh\nexit 0\n").expect("write program");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .expect("executable program");
    }
    let program_dir = program_dir.canonicalize().expect("canonical program dir");
    let retarget_dir = root.join("retarget-bin");
    std::fs::create_dir(&retarget_dir).expect("retarget dir");
    std::os::unix::fs::symlink(
        program_dir.join("myprog"),
        retarget_dir.join("retargetedprog"),
    )
    .expect("retargeted program link");
    let retarget_dir = retarget_dir.canonicalize().expect("canonical retarget dir");
    let gone_dir = root.join("gone-bin");
    let grants = PluginGrantSet::from_grants([PluginGrant::Unsandboxed]);
    for transport in ["exec", "mcp"] {
        let spec = Arc::new(PluginBackendSpec {
            provenance: PluginProvenance {
                name: "env-fixture".into(),
                version: "1.0.0".into(),
                manifest_digest: "fixture".into(),
                grants: grants.to_recorded(),
            },
            plugin_root: root.clone(),
            state_dir: root.join("state"),
            global_root: root.join("global"),
            command: command.clone(),
            args: vec![transport.into()],
            timeout_ms: Some(5_000),
            sandbox: PluginSandbox::None,
            permissions: PluginPermissions::default(),
            programs: vec![
                "myprog".into(),
                "otherprog".into(),
                "goneprog".into(),
                "retargetedprog".into(),
                "unresolvedprog".into(),
            ],
            program_paths: std::collections::BTreeMap::from([
                ("myprog".into(), program_dir.join("myprog")),
                ("otherprog".into(), program_dir.join("otherprog")),
                ("goneprog".into(), gone_dir.join("goneprog")),
                ("retargetedprog".into(), retarget_dir.join("retargetedprog")),
            ]),
            followed_programs: Default::default(),
            program_grant_store: Default::default(),
            file_guard: Default::default(),
            config: Default::default(),
            grants: grants.clone(),
            secrets: Default::default(),
        });
        let backend = match transport {
            "exec" => PluginBackend::Exec(Arc::clone(&spec)),
            "mcp" => PluginBackend::Mcp(Arc::new(McpBackend::new(
                Arc::clone(&spec),
                vec![McpExpectedTool {
                    verb: "environment".into(),
                    input_schema: None,
                }],
            ))),
            _ => unreachable!(),
        };
        let tool = PluginTool {
            name: "env-fixture.environment".into(),
            verb: "environment".into(),
            description: "report program resolution".into(),
            parameters: Vec::new(),
            input_schema: None,
            execution_kind: PluginExecutionKind::ReadOnly,
            compiled_input_schema: None,
            output_schema: None,
            binding: Arc::new(PluginToolBinding {
                provenance: spec.provenance.clone(),
                execution_kind: PluginExecutionKind::ReadOnly,
                agent_callable: false,
                diagnostic: None,
            }),
            backend,
        };
        let parent = vec![
            ("HOME".into(), root.to_string_lossy().into_owned()),
            ("PATH".into(), "/usr/bin:/bin".into()),
        ];
        let ctx = ToolContext {
            cwd: Some(root.to_string_lossy().into_owned()),
            workspace_root: Some(root.clone()),
            proc_spawn_environment: Some(parent),
            ..Default::default()
        };
        let env = tool.execute(&ctx, json!({})).expect("child environment");
        // The host's link directory, one link per granted name, not the
        // recorded files' parent: a name reached through a link is not there.
        let link_dir = root
            .join("global")
            .join("plugins")
            .join(".programs")
            .join("env-fixture");
        let expected_path = format!("{}:/usr/bin:/bin", link_dir.display());
        assert_eq!(
            env["PATH"], expected_path,
            "{transport}: granted link dir prepended once"
        );
        assert_eq!(
            env["myprog"],
            link_dir.join("myprog").to_string_lossy().as_ref(),
            "{transport}: declared program resolves by name"
        );
        assert_eq!(
            env["otherprog"],
            link_dir.join("otherprog").to_string_lossy().as_ref(),
            "{transport}: second program resolves through its own link"
        );
        assert_eq!(
            env["goneprog"], "",
            "{transport}: missing program adds nothing"
        );
        assert_eq!(
            env["retargetedprog"], "",
            "{transport}: retargeted program adds nothing"
        );
        assert_eq!(
            env["unresolvedprog"], "",
            "{transport}: unresolved program adds nothing"
        );
    }
}

/// A CLI reached through a symlink whose target basename is not the declared
/// name (`~/.local/bin/claude` -> `…/versions/2.1.318`). The child's `PATH`
/// neither names the symlink's directory nor the target's, yet the declared
/// name still runs the recorded file, and the link never follows a new target.
#[test]
fn declared_program_reached_through_symlink_runs_recorded_file_by_name() {
    let temp = tempfile::tempdir().expect("fixture root");
    let root = temp.path().canonicalize().expect("physical root");
    let command = root.join("backend.py");
    std::fs::write(&command, PROGRAM_BACKEND).expect("write backend");
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755))
        .expect("executable backend");
    let versions = root.join("versions");
    std::fs::create_dir(&versions).expect("versions dir");
    let recorded = versions.join("2.1.318");
    std::fs::write(&recorded, "#!/bin/sh\necho ran-recorded\n").expect("write recorded program");
    std::fs::set_permissions(&recorded, std::fs::Permissions::from_mode(0o755))
        .expect("executable recorded program");
    let linked_dir = root.join("linkbin");
    std::fs::create_dir(&linked_dir).expect("link dir");
    std::os::unix::fs::symlink(&recorded, linked_dir.join("aliasprog")).expect("alias link");
    let grants = PluginGrantSet::from_grants([PluginGrant::Unsandboxed]);
    let spec = Arc::new(PluginBackendSpec {
        provenance: PluginProvenance {
            name: "env-fixture".into(),
            version: "1.0.0".into(),
            manifest_digest: "fixture".into(),
            grants: grants.to_recorded(),
        },
        plugin_root: root.clone(),
        state_dir: root.join("state"),
        global_root: root.join("global"),
        command: command.clone(),
        args: vec!["exec".into()],
        timeout_ms: Some(5_000),
        sandbox: PluginSandbox::None,
        permissions: PluginPermissions::default(),
        programs: vec!["aliasprog".into()],
        program_paths: std::collections::BTreeMap::from([("aliasprog".into(), recorded.clone())]),
        followed_programs: Default::default(),
        program_grant_store: Default::default(),
        file_guard: Default::default(),
        config: Default::default(),
        grants: grants.clone(),
        secrets: Default::default(),
    });
    let tool = PluginTool {
        name: "env-fixture.environment".into(),
        verb: "environment".into(),
        description: "report program resolution".into(),
        parameters: Vec::new(),
        input_schema: None,
        execution_kind: PluginExecutionKind::ReadOnly,
        compiled_input_schema: None,
        output_schema: None,
        binding: Arc::new(PluginToolBinding {
            provenance: spec.provenance.clone(),
            execution_kind: PluginExecutionKind::ReadOnly,
            agent_callable: false,
            diagnostic: None,
        }),
        backend: PluginBackend::Exec(Arc::clone(&spec)),
    };
    let ctx = ToolContext {
        cwd: Some(root.to_string_lossy().into_owned()),
        workspace_root: Some(root.clone()),
        proc_spawn_environment: Some(vec![
            ("HOME".into(), root.to_string_lossy().into_owned()),
            ("PATH".into(), "/usr/bin:/bin".into()),
        ]),
        ..Default::default()
    };
    let env = tool.execute(&ctx, json!({})).expect("child environment");

    let child_path = env["PATH"].as_str().expect("child PATH");
    let path_dirs: Vec<&str> = child_path.split(':').collect();
    assert!(
        !path_dirs.contains(&linked_dir.to_string_lossy().as_ref())
            && !path_dirs.contains(&versions.to_string_lossy().as_ref()),
        "the child PATH must not depend on the symlink's or the target's directory: {child_path}"
    );
    let link = root
        .join("global")
        .join("plugins")
        .join(".programs")
        .join("env-fixture")
        .join("aliasprog");
    assert_eq!(
        env["aliasprog"],
        link.to_string_lossy().as_ref(),
        "the declared name resolves to its program link"
    );
    assert_eq!(
        link.canonicalize().expect("link target"),
        recorded,
        "the link resolves to exactly the recorded, granted file"
    );
    let output = std::process::Command::new(&link)
        .output()
        .expect("run the declared program by its link");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "ran-recorded",
        "the declared name runs the recorded file"
    );

    // Retargeting the CLI after consent: the recorded path is still what the
    // grant names, and the new target is reported, never followed.
    let upgraded = versions.join("2.1.322");
    std::fs::write(&upgraded, "#!/bin/sh\necho ran-upgraded\n").expect("write upgraded program");
    std::fs::set_permissions(&upgraded, std::fs::Permissions::from_mode(0o755))
        .expect("executable upgraded program");
    std::fs::remove_file(linked_dir.join("aliasprog")).expect("remove old alias");
    std::os::unix::fs::symlink(&upgraded, linked_dir.join("aliasprog")).expect("retarget alias");
    let env = tool
        .execute(&ctx, json!({}))
        .expect("child environment after retarget");
    assert_eq!(
        env["aliasprog"],
        link.to_string_lossy().as_ref(),
        "the grant still resolves the recorded file's link after a retarget"
    );
    let output = std::process::Command::new(&link)
        .output()
        .expect("run the declared program after retarget");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "ran-recorded",
        "a changed symlink target is never followed silently"
    );
}

/// Inspection (`orbit plugin show`/`doctor`) reports a bare name that now
/// reaches a different file than the recorded one (an auto-updated CLI), and
/// keeps granting the recorded file. A name that resolves to the recorded file
/// or not at all is not drift.
#[test]
fn bare_program_name_reaching_another_file_is_reported_and_not_followed() {
    let temp = tempfile::tempdir().expect("fixture root");
    let root = temp.path().canonicalize().expect("physical root");
    let versions = root.join("versions");
    std::fs::create_dir(&versions).expect("versions dir");
    let write_program = |path: &std::path::Path| {
        std::fs::write(path, "#!/bin/sh\nexit 0\n").expect("write program");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("executable program");
    };
    let recorded = versions.join("2.1.318");
    let upgraded = versions.join("2.1.322");
    write_program(&recorded);
    write_program(&upgraded);
    let bin = root.join("bin");
    std::fs::create_dir(&bin).expect("bin dir");
    let link = bin.join("claude");
    std::os::unix::fs::symlink(&recorded, &link).expect("cli link");
    let global = root.join("global");
    let state = root.join("state");
    let declared = vec!["claude".to_string(), "goneprog".to_string()];
    let recorded_paths = std::collections::BTreeMap::from([
        ("claude".to_string(), recorded.clone()),
        ("goneprog".to_string(), root.join("gone").join("goneprog")),
    ]);
    let search = Some(bin.as_os_str());

    let mut statuses =
        orbit_tools::plugin::program_statuses(&declared, &recorded_paths, &global, &state);
    orbit_tools::plugin::mark_resolution_drift(&mut statuses, search);
    assert!(statuses[0].granted(), "the recorded file is granted");
    assert_eq!(
        statuses[0].resolves_to, None,
        "a name that still reaches the recorded file is not drift"
    );
    assert_eq!(
        statuses[1].resolves_to, None,
        "a name that does not resolve is not drift"
    );

    std::fs::remove_file(&link).expect("remove cli link");
    std::os::unix::fs::symlink(&upgraded, &link).expect("auto-updated cli link");
    let mut statuses =
        orbit_tools::plugin::program_statuses(&declared, &recorded_paths, &global, &state);
    orbit_tools::plugin::mark_resolution_drift(&mut statuses, search);
    assert_eq!(
        statuses[0].path.as_deref(),
        Some(recorded.as_path()),
        "the grant still names the recorded file"
    );
    assert!(
        statuses[0].granted(),
        "drift does not revoke the recorded grant"
    );
    assert_eq!(
        statuses[0].resolves_to.as_deref(),
        Some(upgraded.as_path()),
        "the name's new file is reported, not followed"
    );
}

fn write_follow_exec(path: &Path, script: &str) {
    std::fs::write(path, script).expect("write fixture executable");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .expect("make fixture executable");
}

#[test]
fn followed_program_runs_updated_file_for_agent_and_deterministic_calls() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "followed_program_runs_updated_file_for_agent_and_deterministic_calls",
    ) {
        return;
    }
    let fixture = FollowFixture::new();
    let exec = FollowFixture::tool(fixture.spec.clone(), false);
    let mcp = FollowFixture::tool(fixture.spec.clone(), true);
    let step = fixture.attested(&fixture.spec);
    for tool in [&exec, &mcp] {
        assert_eq!(
            tool.execute(&step, json!({})).expect("initial call")["aliasprog"],
            "original"
        );
    }

    fixture.retarget(&fixture.updated);
    for tool in [&exec, &mcp] {
        assert_eq!(
            tool.execute(&step, json!({})).expect("retargeted call")["aliasprog"],
            "updated"
        );
    }
    std::fs::remove_file(&fixture.original).expect("updater removed old executable");
    for tool in [&exec, &mcp] {
        for ctx in [&step, &fixture.ctx] {
            assert_eq!(
                tool.execute(ctx, json!({})).expect("updated call")["aliasprog"],
                "updated"
            );
        }
    }
    assert_eq!(
        std::fs::read_link(
            fixture
                .root
                .join("global/plugins/.programs/env-fixture/aliasprog")
        )
        .expect("published program link"),
        fixture.updated,
    );
}

#[test]
fn unfollowed_program_refuses_after_the_original_executable_is_removed() {
    let fixture = FollowFixture::new();
    let mut spec = fixture.spec.clone();
    spec.followed_programs.clear();
    let step = fixture.attested(&spec);
    fixture.retarget(&fixture.updated);
    std::fs::remove_file(&fixture.original).expect("updater removed old executable");

    let error = FollowFixture::tool(spec, false)
        .execute(&step, json!({}))
        .expect_err("pinned grant must refuse");
    assert!(error.to_string().contains(
        "program 'aliasprog' is not granted to plugin 'env-fixture' for a deterministic step: its recorded path"
    ), "{error}");
    assert!(
        error
            .to_string()
            .contains("re-run `orbit plugin enable env-fixture`"),
        "{error}"
    );
}

#[test]
fn followed_program_refuses_a_plugin_writable_link_or_symlink_hop() {
    let fixture = FollowFixture::new();
    let mut spec = fixture.spec.clone();
    spec.grants = PluginGrantSet::from_grants([PluginGrant::Fs]);
    let grants = PluginProgramGrants {
        programs: spec.program_paths.clone(),
        followed_programs: spec.followed_programs.clone(),
    };
    spec.permissions.fs.write = vec![fixture.root.join("bin").to_string_lossy().into_owned()];
    let error = spec
        .validate_followed_programs(&fixture.ctx.env, Some(&fixture.root), &grants)
        .expect_err("refuse follow consent in a writable directory");
    assert!(error.to_string().contains("is plugin-writable"), "{error}");
    assert!(
        error
            .to_string()
            .contains("orbit plugin enable env-fixture --follow=aliasprog"),
        "{error}"
    );

    let writable = fixture.root.join("writable");
    std::fs::create_dir(&writable).expect("create writable directory");
    let hop = writable.join("hop");
    std::os::unix::fs::symlink(&fixture.updated, &hop).expect("create writable hop");
    fixture.retarget(&hop);
    spec.permissions.fs.write = vec![writable.to_string_lossy().into_owned()];
    let error = FollowFixture::tool(spec, false)
        .execute(&fixture.ctx, json!({}))
        .expect_err("refuse resolution through a writable directory");
    assert!(error.to_string().contains("is plugin-writable"), "{error}");
}

/// Overlapping calls for one plugin namespace share the host's link directory.
/// A call that arrives while another reconciles it must wait for that writer
/// (bounded advisory lock), then both get a usable `PATH` link; a staging link
/// left by a crashed writer is pruned rather than reused.
#[test]
fn overlapping_child_environment_calls_serialize_program_link_publication() {
    let temp = tempfile::tempdir().expect("fixture root");
    let root = temp.path().canonicalize().expect("physical root");
    let program = root.join("aliasprog");
    std::fs::write(&program, "#!/bin/sh\nexit 0\n").expect("write program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("executable program");
    let grants = PluginGrantSet::from_grants([PluginGrant::Unsandboxed]);
    let spec = Arc::new(PluginBackendSpec {
        provenance: PluginProvenance {
            name: "link-race".into(),
            version: "1.0.0".into(),
            manifest_digest: "fixture".into(),
            grants: grants.to_recorded(),
        },
        plugin_root: root.clone(),
        state_dir: root.join("state"),
        global_root: root.join("global"),
        command: root.join("unused"),
        args: Vec::new(),
        timeout_ms: Some(5_000),
        sandbox: PluginSandbox::None,
        permissions: PluginPermissions::default(),
        programs: vec!["aliasprog".into()],
        program_paths: std::collections::BTreeMap::from([("aliasprog".into(), program.clone())]),
        followed_programs: Default::default(),
        program_grant_store: Default::default(),
        file_guard: Default::default(),
        config: Default::default(),
        grants,
        secrets: Default::default(),
    });
    let link_dir = root
        .join("global")
        .join("plugins")
        .join(".programs")
        .join("link-race");
    // A crashed writer's leftover staging link.
    std::fs::create_dir_all(&link_dir).expect("link dir");
    std::os::unix::fs::symlink(&program, link_dir.join(".aliasprog.staging.1.1"))
        .expect("stale staging link");
    let ctx = ToolContext {
        cwd: Some(root.to_string_lossy().into_owned()),
        workspace_root: Some(root.clone()),
        proc_spawn_environment: Some(vec![("PATH".into(), "/usr/bin:/bin".into())]),
        ..Default::default()
    };

    // Another writer owns the namespace lock: both calls queue behind it.
    let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let holder_dir = link_dir.clone();
    let holder = std::thread::spawn(move || {
        orbit_common::fs::io::with_exclusive_file_lock::<_, std::io::Error, _>(
            &holder_dir,
            "test holder",
            || {
                held_tx.send(()).expect("announce lock");
                hold_rx.recv().expect("release signal");
                Ok(())
            },
        )
        .expect("hold namespace lock");
    });
    held_rx.recv().expect("lock held");

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let callers: Vec<_> = (0..2)
        .map(|_| {
            let spec = Arc::clone(&spec);
            let ctx = ctx.clone();
            let done_tx = done_tx.clone();
            let cwd = root.to_string_lossy().into_owned();
            std::thread::spawn(move || {
                done_tx
                    .send(spec.child_environment(&ctx, &cwd, None))
                    .expect("report result");
            })
        })
        .collect();
    assert!(
        done_rx
            .recv_timeout(std::time::Duration::from_millis(300))
            .is_err(),
        "a call must wait while another writer holds the namespace lock"
    );
    hold_tx.send(()).expect("release lock");
    holder.join().expect("holder thread");
    for _ in 0..2 {
        let env = done_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("call finished after the lock was released")
            .expect("valid grant yields a child environment");
        let path = env
            .iter()
            .find(|(key, _)| key == "PATH")
            .map(|(_, value)| value.as_str())
            .expect("PATH");
        assert!(
            path.starts_with(&format!("{}:", link_dir.display())),
            "link dir prepended: {path}"
        );
    }
    for caller in callers {
        caller.join().expect("caller thread");
    }
    assert_eq!(
        std::fs::read_link(link_dir.join("aliasprog")).expect("published link"),
        program
    );
    let leftovers: Vec<_> = std::fs::read_dir(&link_dir)
        .expect("read link dir")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(
        leftovers,
        vec![std::ffi::OsString::from("aliasprog")],
        "stale staging link pruned, no other entries"
    );
}

#[test]
fn binding_limits_the_callback_session_intersection() {
    let mut fixture = FollowFixture::new();
    fixture.spec.grants = PluginGrantSet::from_grants([PluginGrant::OrbitTools]);
    fixture.spec.permissions.orbit_tools = vec!["orbit.run:show".into(), "orbit.run:resume".into()];
    fixture.ctx.run_binding = Some(
        serde_json::from_value(json!({
            "id":"reader", "revision":"fixture", "workspace":"demo", "plugin":"demo",
            "subject":"office", "role":"reader", "mandate":"read",
            "issued_at":"2026-01-01T00:00:00Z", "expires_at":"2026-01-01T01:00:00Z",
            "tools":["orbit.run:show"]
        }))
        .unwrap(),
    );
    fixture.ctx.allowed_tools.clear();
    assert_eq!(fixture.spec.allowed_tools(&fixture.ctx), ["orbit.run:show"]);
    fixture.ctx.allowed_tools = vec!["orbit.run:resume".into()];
    assert!(fixture.spec.allowed_tools(&fixture.ctx).is_empty());
}
