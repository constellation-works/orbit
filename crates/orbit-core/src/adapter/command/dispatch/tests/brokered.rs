//! A run's plugin broker end to end: requests over its real socket, executed
//! by [`RunDispatch`] against fixture exec plugins and a stand-in `gh`, with
//! the audit rows and secret store read back. The client is this test
//! process, anchored by ancestry so no agent sandbox is needed.

mod call_key;

use orbit_common::OrbitError;
use orbit_common::test_env::ScopedEnv;
use orbit_engine::{PluginBrokerHandle, PluginBrokerRun};
use orbit_tools::plugin::BrokeredCaller;
use orbit_types::plugin::PluginSecretUpdateStatus;
use orbit_types::policy::ResolvedFsProfile;
use orbit_types::telemetry::{AuditEvent, AuditEventStatus};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

use crate::adapter::command::dispatch::brokered::RunDispatch;
use crate::adapter::command::dispatch::execute::ToolDispatchOutcome;
use crate::adapter::command::dispatch::execute::ToolEntryPoint;
use crate::adapter::command::{
    ToolCommandCall, execute_tool_command_dispatch,
    execute_tool_command_dispatch_with_session_context,
    execute_tool_command_dispatch_with_session_context_and_env,
};
use crate::app::audit::list_audit_events;
use crate::app::plugin::{
    PluginAddOptions, PluginEnableOptions, enable_plugin, install_plugin, set_plugin_secret,
};
use crate::app::resident;
use crate::app::task;
use crate::app::task::TaskAddParams;
use crate::runtime::Run;
use crate::runtime::plugin::broker::{
    BROKERED_RESIDENT_SHIP_TOOL, BrokerDispatch, BrokerRequest, PluginBroker,
};
use crate::runtime::plugin::secrets::{PluginSecretStore, PluginSecretValue};
use crate::runtime::run_input::ORBIT_MANAGED_RUN_CONTEXT_ENV;

const RUN_ID: &str = "jrun-broker-run";

const RUN_TASK: &str = "ORB-RUN-1";

/// Correlation the request and this process's environment claim. The run
/// record, not either of these, decides what the backend and audit row see.
const DECOY_TASK: &str = "ORB-DECOY-9";

const DECOY_RUN: &str = "jrun-decoy";

/// Echo the envelope back, so a test reads the call context the backend got.
const ECHO_BACKEND: &str =
    "#!/bin/sh\ninput=$(cat)\nprintf '{\"ok\":true,\"output\":{\"envelope\":%s}}\\n' \"$input\"\n";

/// Rotate `refresh_token` from the version the call was delivered.
const ROTATING_BACKEND: &str = r##"#!/bin/sh
input=$(cat)
version=$(printf '%s' "$input" | sed -n 's/.*"refresh_token":{"value":"[^"]*","version":"\([^"]*\)".*/\1/p')
printf '{"ok":true,"output":{"rotated":true},"secret_updates":{"refresh_token":{"value":"rotated-token-7d1","expected_version":"%s"}}}\n' "$version"
"##;

/// Fail with the listener's retryable `busy` code, which only the listener
/// may send.
const LISTENER_CODE_BACKEND: &str = r#"#!/bin/sh
cat >/dev/null
printf '%s\n' '{"ok":false,"error":{"code":"plugin_broker_busy","message":"x","retryable":true}}'
"#;

/// A stand-in `gh` that, like the real one, needs the host account's config:
/// without `~/.config/gh/hosts.yml` it prints the login prompt. Its one run's
/// title is the directory it ran in.
const GH_STUB: &str = r#"#!/bin/sh
[ -f "$HOME/.config/gh/hosts.yml" ] || { echo 'To get started with GitHub CLI, please run:  gh auth login' >&2; exit 4; }
printf '[{"databaseId":7,"number":3,"workflowName":"CI","displayTitle":"%s","status":"completed","conclusion":"success","event":"push","headBranch":"main","headSha":"abc123","url":"https://example.invalid/run/7"}]\n' "$(pwd -P)"
"#;

/// A sandboxed caller's MCP call: a family action is called through its
/// family, whose operation the broker then carries.
trait FamilyDispatch {
    fn execute_family_dispatch(
        &self,
        operation: &str,
        input: Value,
    ) -> Result<ToolDispatchOutcome, OrbitError>;
}

impl FamilyDispatch for Run {
    fn execute_family_dispatch(
        &self,
        operation: &str,
        input: Value,
    ) -> Result<ToolDispatchOutcome, OrbitError> {
        let (tool, input) = orbit_types::tool::tool_family_call(operation, input);
        let env = orbit_common::Env::capture();
        execute_tool_command_dispatch_with_session_context_and_env(
            self,
            &env,
            ToolCommandCall {
                name: &tool,
                input,
                agent_override: None,
                model_override: None,
                entry_point: ToolEntryPoint::Mcp,
                session_context: orbit_types::tool::ToolSessionContext::default(),
            },
        )
    }
}

struct Fixture {
    // Dropped first, so HOME and the decoys are restored before the tree goes.
    _env: ScopedEnv,
    _root: TempDir,
    global_root: PathBuf,
    workspace_root: PathBuf,
    worktree: PathBuf,
    sources: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        // The broker refuses a socket path longer than `sun_path` rather than
        // moving it, and the default macOS temp directory is too deep for the
        // run directory beneath it. Keep the root short, as the broker's own
        // fixtures do.
        let root = tempfile::Builder::new()
            .prefix("obk")
            .tempdir_in("/tmp")
            .expect("short broker test root");
        orbit_common::test_env::harden_dir_chain(root.path(), "global/state");
        let home = root.path().join("home");
        let global_root = root.path().join("global");
        let worktree = root.path().join("repo");
        let workspace_root = worktree.join(".orbit");
        let sources = root.path().join("sources");
        let bin = root.path().join("bin");
        let gh_config = home.join(".config/gh");
        for dir in [
            &home,
            &global_root,
            &workspace_root,
            &sources,
            &bin,
            &gh_config,
        ] {
            std::fs::create_dir_all(dir).expect("create fixture dir");
        }
        std::fs::write(gh_config.join("hosts.yml"), "github.com: {}\n").expect("gh config");
        std::fs::write(bin.join("gh"), GH_STUB).expect("write gh stub");
        std::fs::set_permissions(
            bin.join("gh"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .expect("chmod gh stub");
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .expect("PATH");
        let path = path.to_str().expect("utf8 PATH").to_string();
        let home = home.to_str().expect("utf8 HOME").to_string();
        let env = orbit_common::test_env::scoped([
            ("PATH", Some(path.as_str())),
            ("HOME", Some(home.as_str())),
            ("USERPROFILE", Some(home.as_str())),
            ("ORBIT_TASK_ID", Some(DECOY_TASK)),
            ("ORBIT_RUN_ID", Some(DECOY_RUN)),
            ("ORBIT_AGENT_NAME", None),
            ("ORBIT_AGENT_MODEL", None),
            ("ORBIT_OPERATOR", None),
            ("ORBIT_TASK_ACTOR_KIND", None),
            (ORBIT_MANAGED_RUN_CONTEXT_ENV, None),
            (orbit_tools::plugin::ORBIT_PLUGIN_CALLBACK_ENV, None),
            (orbit_tools::plugin::ORBIT_PLUGIN_CALLBACK_FD_ENV, None),
            ("ORBIT_PLUGIN_BROKER", None),
            ("ORBIT_ACTIVITY_TOOLS", None),
        ]);
        let worktree = worktree.canonicalize().expect("canonical worktree");
        Self {
            _env: env,
            _root: root,
            global_root,
            workspace_root,
            worktree,
            sources,
        }
    }

    fn runtime(&self) -> Run {
        crate::composition::from_roots(&self.global_root, &self.workspace_root).expect("runtime")
    }

    /// Install and enable a one-tool exec plugin `<name>.hello`.
    fn plugin(&self, name: &str, backend: &str, secrets: Option<&str>) {
        self.plugin_kind(name, backend, secrets, "exec");
    }

    fn plugin_kind(&self, name: &str, backend: &str, secrets: Option<&str>, kind: &str) {
        self.plugin_with(
            name,
            backend,
            secrets,
            kind,
            "execution_kind: read_only",
            &[],
        );
    }

    /// Install and enable a one-tool exec plugin `<name>.hello` whose tool
    /// changes state and may be called by an agent.
    fn mutating_plugin(&self, name: &str, backend: &str) {
        self.plugin_with(
            name,
            backend,
            None,
            "exec",
            "execution_kind: mutating\n      agent_callable: true",
            &["agent_tools"],
        );
    }

    fn plugin_with(
        &self,
        name: &str,
        backend: &str,
        secrets: Option<&str>,
        kind: &str,
        execution: &str,
        grants: &[&str],
    ) {
        let root = self
            .sources
            .join(name)
            .join(orbit_types::plugin::PLUGIN_DIR_NAME);
        std::fs::create_dir_all(root.join("bin")).expect("plugin bin dir");
        let script = root.join("bin/backend.sh");
        std::fs::write(&script, backend).expect("write backend");
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("chmod backend");
        let secrets = secrets
            .map(|entries| format!("  secrets:\n{entries}"))
            .unwrap_or_default();
        std::fs::write(
            root.join("plugin.yaml"),
            format!(
                "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {name}\n  version: 1.0.0\n  \
                 description: Fixture plugin.\nspec:\n  backend:\n    type: {kind}\n    command: \
                 bin/backend.sh\n  tools:\n    - name: hello\n      description: Say hello.\n      \
                 {execution}\n      mcp_scope: workspace\n      input_schema:\n        \
                 type: object\n        properties:\n          subject: {{ type: string, \
                 description: Who to greet. }}\n{secrets}"
            ),
        )
        .expect("write manifest");
        let runtime = self.runtime();
        install_plugin(
            runtime.host(),
            root.to_str().expect("utf8 source"),
            &PluginAddOptions::default(),
        )
        .expect("install plugin");
        enable_plugin(
            runtime.host(),
            name,
            &PluginEnableOptions {
                grants: grants.iter().map(ToString::to_string).collect(),
                ..PluginEnableOptions::default()
            },
        )
        .expect("enable plugin");
    }

    /// The record the step runner builds for a sandboxed run whose activity
    /// allows `allowed`.
    fn run(&self, allowed: &[&str]) -> PluginBrokerRun {
        PluginBrokerRun {
            envelope: orbit_engine::test_support::managed_run_envelope(RUN_ID, Some(RUN_TASK)),
            run_id: RUN_ID.to_string(),
            job_run_id: Some(RUN_ID.to_string()),
            task_id: Some(RUN_TASK.to_string()),
            activity_name: "agent_implement".to_string(),
            agent_name: Some("codex".to_string()),
            model_name: None,
            workspace: None,
            // An activity list names a family action as `family:action`.
            allowed_tools: allowed
                .iter()
                .map(|tool| orbit_types::tool::tool_call_name(tool).into_owned())
                .collect(),
            tool_deny_policy: None,
            caller: BrokeredCaller {
                worktree: self.worktree.clone(),
                fs_profile: ResolvedFsProfile {
                    name: "broker-e2e".to_string(),
                    read: vec!["/**".to_string()],
                    modify: vec![format!("{}/**", self.worktree.display())],
                    skip_rustdoc_env_pages: false,
                },
                proc_allowed_programs: Vec::new(),
                proc_disallowed_programs: None,
            },
        }
    }
}

/// A broker serving `run` for this process, and the runtime its calls audit to.
struct Serving {
    broker: PluginBroker,
    runtime: Run,
}

impl Serving {
    /// Send one §4.3 request and return the broker's response, framed by
    /// hand so the wire format itself is under test.
    fn call(&self, request: Value) -> Value {
        let mut stream = UnixStream::connect(self.broker.socket_path()).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .expect("read timeout");
        let body = request.to_string().into_bytes();
        stream
            .write_all(&u32::try_from(body.len()).expect("len").to_be_bytes())
            .expect("send length");
        stream.write_all(&body).expect("send body");
        let mut header = [0u8; 4];
        stream.read_exact(&mut header).expect("response length");
        let mut response = vec![0u8; u32::from_be_bytes(header) as usize];
        stream.read_exact(&mut response).expect("response body");
        serde_json::from_slice(&response).expect("response is JSON")
    }

    fn rows(&self, tool: &str) -> Vec<AuditEvent> {
        list_audit_events(
            self.runtime.stored(),
            None,
            Some(tool.to_string()),
            None,
            None,
            10,
        )
        .expect("audit events")
    }
}

/// The sandbox's view of a served run: `.orbit` is read-only for the nested
/// caller, as the cycle's `--ro-bind` makes it, and writable only while the
/// broker's host process runs a call.
struct HostWritableOrbit {
    dispatch: RunDispatch,
    orbit_dir: PathBuf,
}

impl HostWritableOrbit {
    fn set_mode(orbit_dir: &Path, mode: u32) {
        std::fs::set_permissions(
            orbit_dir,
            std::os::unix::fs::PermissionsExt::from_mode(mode),
        )
        .expect("chmod .orbit");
    }
}

impl BrokerDispatch for HostWritableOrbit {
    fn call(
        &self,
        request: BrokerRequest,
        peer_pid: u32,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Value, OrbitError> {
        self.call_with_action_key(request, peer_pid, cancelled).0
    }

    fn call_with_action_key(
        &self,
        request: BrokerRequest,
        peer_pid: u32,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> (Result<Value, OrbitError>, Option<String>) {
        Self::set_mode(&self.orbit_dir, 0o755);
        let result = self
            .dispatch
            .call_with_action_key(request, peer_pid, cancelled);
        Self::set_mode(&self.orbit_dir, 0o555);
        result
    }
}

/// Restores `.orbit` so the fixture's tree can be removed, however a test ends.
struct RestoreOrbitMode(PathBuf);

impl Drop for RestoreOrbitMode {
    fn drop(&mut self) {
        HostWritableOrbit::set_mode(&self.0, 0o755);
    }
}

fn serve(fixture: &Fixture, run: PluginBrokerRun) -> Serving {
    // The host owns the stores: compose it without the address an earlier
    // phase gave the nested caller, which would open it write-free.
    // SAFETY: the fixture's scoped environment holds the process-wide env
    // lock until it drops, and restores this variable when it does.
    unsafe {
        std::env::remove_var("ORBIT_PLUGIN_BROKER");
    }
    let runtime = fixture.runtime();
    let dispatch = Arc::new(RunDispatch::new(runtime.clone(), run));
    let broker = PluginBroker::start(&fixture.global_root, RUN_ID, dispatch).expect("start broker");
    broker.bind_own_process().expect("anchor this process");
    Serving { broker, runtime }
}

fn request(tool: &str, input: Value, cwd: &Path) -> Value {
    json!({
        "schema_version": 1,
        "tool": tool,
        "input": input,
        "cwd": cwd,
        "workspace": null,
        "entry_point": "cli",
        "dry_run": false,
    })
}

#[test]
fn a_request_outside_the_run_is_refused_before_the_backend_runs() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_request_outside_the_run_is_refused_before_the_backend_runs,
    )) {
        return;
    }
    let fixture = Fixture::new();
    fixture.plugin("demo", ECHO_BACKEND, None);
    let serving = serve(&fixture, fixture.run(&["demo.hello"]));
    let outside = fixture.global_root.clone();
    let escape = fixture.worktree.join("escape");
    std::os::unix::fs::symlink(&outside, &escape).expect("symlink out of the worktree");
    let missing = fixture.worktree.join("no-such-dir");

    for (case, mut request) in [
        ("cwd", request("demo.hello", json!({}), &outside)),
        (
            "a symlink resolving outside the worktree",
            request("demo.hello", json!({}), &escape),
        ),
        (
            "a nonexistent cwd",
            request("demo.hello", json!({}), &missing),
        ),
        (
            "workspace",
            request("demo.hello", json!({}), &fixture.worktree),
        ),
        (
            "dry_run",
            request("demo.hello", json!({}), &fixture.worktree),
        ),
    ] {
        match case {
            "workspace" => request["workspace"] = json!("another-workspace"),
            "dry_run" => request["dry_run"] = json!(true),
            _ => {}
        }

        let response = serving.call(request);

        assert_eq!(
            response["error"]["code"], "plugin_broker_refused",
            "{case}: {response}"
        );
    }
    let rows = serving.rows("demo.hello");
    assert_eq!(rows.len(), 5, "each refusal is audited");
    assert!(
        rows.iter()
            .all(|row| row.status == AuditEventStatus::Denied && row.brokered)
    );
}

/// A registry naming this run's workspace `orbit` (`ws_run_own`) and another
/// one, and a runtime bound to the first whose task-partition id differs from
/// its logical id, as for any checkout bound before `workspace init` supplied
/// an id. Returns the runtime and that partition id.
fn bound_runtime(fixture: &Fixture) -> (Run, String) {
    use orbit_registry::workspace_registry;
    use orbit_types::workspace::{Workspace, WorkspaceStatus};

    let now = chrono::Utc::now();
    let workspace = |id: &str, name: &str| Workspace {
        id: id.to_string(),
        name: name.to_string(),
        retired_names: Vec::new(),
        owner_machine_id: Some("hm_00000000000000f1".to_string()),
        git_remote: None,
        ship_mode: None,
        base_branch: "main".to_string(),
        status: WorkspaceStatus::Active,
        created_at: now,
        updated_at: now,
    };
    let registry_path = workspace_registry::registry_path_for(&fixture.global_root);
    let mut registry = workspace_registry::load_registry_from(&registry_path).expect("registry");
    workspace_registry::register_workspace(&mut registry, workspace("ws_run_own", "orbit"))
        .expect("register own workspace");
    workspace_registry::register_workspace(&mut registry, workspace("ws_run_other", "elsewhere"))
        .expect("register other workspace");
    workspace_registry::save_registry_to(&registry, &registry_path).expect("save registry");
    let partition = fixture
        .runtime()
        .base()
        .workspace_id()
        .expect("partition id");
    assert_ne!(partition, "ws_run_own");
    let runtime = crate::composition::from_roots_with_binding(
        &fixture.global_root,
        &fixture.workspace_root,
        crate::runtime::WorkspaceRuntimeBinding {
            logical_workspace_id: "ws_run_own".to_string(),
            task_partition_id: partition.clone(),
            owner_machine_id: None,
            checkout_role: None,
            repo_root: fixture.worktree.clone(),
            ship_mode: crate::ShipMode::Pr,
            base_branch: Some("main".to_string()),
        },
    )
    .expect("bound runtime");
    (runtime, partition)
}

#[test]
fn brokered_task_add_inherits_the_authenticated_workspace() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &brokered_task_add_inherits_the_authenticated_workspace,
    )) {
        return;
    }
    let fixture = Fixture::new();
    let (runtime, _) = bound_runtime(&fixture);
    let serve_bound = |run: PluginBrokerRun| {
        let dispatch = Arc::new(RunDispatch::new(runtime.clone(), run));
        let broker = PluginBroker::start(&fixture.global_root, RUN_ID, dispatch).expect("broker");
        broker.bind_own_process().expect("anchor this process");
        Serving {
            broker,
            runtime: runtime.clone(),
        }
    };
    let input = json!({
        "title": "Broker workspace regression",
        "description": "Verify the authenticated workspace default.",
        "complexity": "low",
        "acceptance_criteria": ["The call succeeds"]
    });
    let mut run = fixture.run(&["orbit.task.add"]);
    run.workspace = Some("ws_run_own".to_string());
    let serving = serve_bound(run);
    let response = serving.call(request("orbit.task.add", input.clone(), &fixture.worktree));
    assert_eq!(response["ok"], true, "{response}");
    let id = response["output"]["id"].as_str().expect("created task id");
    assert!(
        task::get_task(runtime.stored(), id).is_ok(),
        "task must exist in run workspace"
    );

    let mut other = input.clone();
    other["workspace"] = json!("ws_run_other");
    let mut cross = request("orbit.task.add", other, &fixture.worktree);
    cross["workspace"] = json!("ws_run_other");
    let response = serving.call(cross);
    assert_eq!(
        response["error"]["code"], "plugin_broker_refused",
        "{response}"
    );
    drop(serving);

    let serving = serve_bound(fixture.run(&["orbit.task.add"]));
    let response = serving.call(request("orbit.task.add", input, &fixture.worktree));
    assert!(
        response["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("missing `workspace`")),
        "{response}"
    );
}

/// F2026-11-238: the run records its logical id while the nested `orbit`
/// forwards the store identity it resolved the caller's selector to, so the
/// broker must treat every spelling of the run's own workspace alike and still
/// refuse anything else.
#[test]
fn the_broker_admits_every_spelling_of_the_runs_own_workspace_and_nothing_else() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &the_broker_admits_every_spelling_of_the_runs_own_workspace_and_nothing_else,
    )) {
        return;
    }
    let fixture = Fixture::new();
    fixture.plugin("demo", ECHO_BACKEND, None);
    let (runtime, partition) = bound_runtime(&fixture);
    let outside = fixture.global_root.clone();
    let serve_bound = |run: PluginBrokerRun| {
        let dispatch = Arc::new(RunDispatch::new(runtime.clone(), run));
        let broker =
            PluginBroker::start(&fixture.global_root, RUN_ID, dispatch).expect("start broker");
        broker.bind_own_process().expect("anchor this process");
        Serving {
            broker,
            runtime: runtime.clone(),
        }
    };
    let mut own = fixture.run(&["demo.hello"]);
    own.workspace = Some("ws_run_own".to_string());
    let serving = serve_bound(own);

    for spelling in ["ws_run_own", "orbit", partition.as_str()] {
        let mut accepted = request("demo.hello", json!({}), &fixture.worktree);
        accepted["workspace"] = json!(spelling);
        let response = serving.call(accepted);
        assert_eq!(response["ok"], true, "{spelling}: {response}");
    }

    let refused = |serving: &Serving, case: &str, mut request: Value| {
        let response = serving.call(request.take());
        assert_eq!(
            response["error"]["code"], "plugin_broker_refused",
            "{case}: {response}"
        );
        response
    };
    let with = |tool: &str, cwd: &Path, workspace: Option<&str>, dry_run: bool| {
        let mut request = request(tool, json!({}), cwd);
        request["workspace"] = json!(workspace);
        request["dry_run"] = json!(dry_run);
        request
    };
    for (case, workspace) in [
        ("a different registered workspace by name", "elsewhere"),
        ("a different registered workspace by id", "ws_run_other"),
        ("an unregistered selector", "ws_never_registered"),
        ("a malformed selector", "../orbit"),
        ("a selector differing only in case", "ORBIT"),
    ] {
        let response = refused(
            &serving,
            case,
            with("demo.hello", &fixture.worktree, Some(workspace), false),
        );
        assert!(
            response.to_string().contains("this run's workspace"),
            "{case}: {response}"
        );
    }
    let response = refused(
        &serving,
        "a cwd outside the worktree",
        with("demo.hello", &outside, Some("orbit"), false),
    );
    let message = response["error"]["message"].to_string();
    assert!(
        message.contains(&fixture.worktree.display().to_string())
            && message.contains(&outside.display().to_string()),
        "the refusal names the worktree and the rejected cwd: {response}"
    );
    refused(
        &serving,
        "a dry run",
        with("demo.hello", &fixture.worktree, Some("orbit"), true),
    );
    refused(
        &serving,
        "a tool outside the allowlist",
        with("demo.other", &fixture.worktree, Some("orbit"), false),
    );

    let mut unrecorded = fixture.run(&["demo.hello"]);
    unrecorded.workspace = None;
    let unrecorded = serve_bound(unrecorded);
    for spelling in ["orbit", "ws_run_own", partition.as_str()] {
        refused(
            &unrecorded,
            "an explicit selector for a run with no recorded workspace",
            with("demo.hello", &fixture.worktree, Some(spelling), false),
        );
    }
}

#[test]
fn a_brokered_rotation_is_stored_by_compare_and_swap_and_never_returned() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_brokered_rotation_is_stored_by_compare_and_swap_and_never_returned,
    )) {
        return;
    }
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "a_brokered_rotation_is_stored_by_compare_and_swap_and_never_returned",
    ) {
        return;
    }
    let fixture = Fixture::new();
    fixture.plugin(
        "demo",
        ROTATING_BACKEND,
        Some("    - name: refresh_token\n      rotatable: true\n"),
    );
    set_plugin_secret(
        fixture.runtime().stored(),
        "demo",
        "refresh_token",
        &PluginSecretValue::new("first-token-2a9".to_string()).expect("secret value"),
    )
    .expect("set refresh token");
    let store = PluginSecretStore::new(&fixture.global_root);
    let first_version = store
        .get("demo", "refresh_token")
        .expect("read")
        .expect("set")
        .version;
    let serving = serve(&fixture, fixture.run(&["demo.hello"]));

    let response = serving.call(request("demo.hello", json!({}), &fixture.worktree));

    assert_eq!(
        response,
        json!({"schema_version": 1, "ok": true, "output": {"rotated": true}}),
        "the response carries the output only"
    );
    let rotated = store
        .get("demo", "refresh_token")
        .expect("read")
        .expect("set");
    assert_eq!(rotated.value.expose(), "rotated-token-7d1");
    assert_ne!(rotated.version, first_version);
    let text = response.to_string();
    assert!(
        !text.contains("secret_updates")
            && !text.contains("rotated-token-7d1")
            && !text.contains("first-token-2a9"),
        "no secret leaves the host: {text}"
    );
    let rows = serving.rows("demo.hello");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].plugin_secret_updates.get("refresh_token"),
        Some(&PluginSecretUpdateStatus::Applied)
    );
}

/// The read-only `github.*` built-ins run on the host, with the host's `gh`
/// config, under the same run authority as a plugin tool. A built-in that
/// runs only in the caller is refused even when the activity allows it, and
/// so is a read the activity does not allow.
#[test]
fn the_broker_runs_the_github_reads_and_refuses_every_other_builtin() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &the_broker_runs_the_github_reads_and_refuses_every_other_builtin,
    )) {
        return;
    }
    let fixture = Fixture::new();
    let serving = serve(
        &fixture,
        fixture.run(&[
            "github.run.list",
            "github.tag.list",
            "github.pr.state",
            "github.pr.delivery",
            "github.ref.checks",
            "proc.spawn",
        ]),
    );
    let worktree = fixture.worktree.display().to_string();

    // A tag, a pull request's draft flag and delivery evidence and a branch's
    // required checks are read the same way, so a resident cycle sees them
    // without a login of its own [ORB-34696]. The stub fails without the
    // host's `gh` config.
    for (tool, input) in [
        ("github.tag.list", json!({"name": "v0.4.0"})),
        ("github.pr.state", json!({"number": 1044})),
        ("github.pr.delivery", json!({"number": 1044})),
        ("github.ref.checks", json!({"branch": "agent-main"})),
    ] {
        let response = serving.call(request(tool, input, &fixture.worktree));
        assert_eq!(response["ok"], true, "{tool}: {response}");
        let rows = serving.rows(tool);
        assert!(
            rows.len() == 1 && rows[0].brokered && rows[0].status == AuditEventStatus::Success,
            "{tool}: {rows:?}"
        );
    }

    for entry_point in ["cli", "mcp"] {
        let mut call = request("github.run.list", json!({}), &fixture.worktree);
        call["entry_point"] = json!(entry_point);
        let response = serving.call(call);
        assert_eq!(response["ok"], true, "{entry_point}: {response}");
        assert_eq!(
            response["output"]["runs"][0]["title"], worktree,
            "{entry_point}: gh ran on the host, in the run's worktree: {response}"
        );
    }

    let refusals = [
        // Allowlisted by the run, but run only by the caller.
        request("proc.spawn", json!({"program": "true"}), &fixture.worktree),
        // A brokered read the run's activity does not allow.
        request("github.pr.list", json!({}), &fixture.worktree),
        // A cwd outside the run's worktree.
        request("github.run.list", json!({}), &fixture.global_root),
    ];
    for call in refusals {
        let response = serving.call(call.clone());
        assert_eq!(
            response["error"]["code"], "plugin_broker_refused",
            "{call}: {response}"
        );
    }

    let rows = serving.rows("github.run.list");
    assert_eq!(rows.len(), 3, "one row per brokered call");
    assert!(rows.iter().all(|row| row.brokered), "{rows:?}");
    assert_eq!(
        rows.iter()
            .filter(|row| row.status == AuditEventStatus::Success)
            .count(),
        2
    );
    for tool in ["proc.spawn", "github.pr.list"] {
        let rows = serving.rows(tool);
        assert_eq!(rows.len(), 1, "{tool}");
        assert!(rows[0].brokered && rows[0].status == AuditEventStatus::Denied);
    }
}

/// A dispatched backend cannot pass for the listener: its `plugin_broker_busy`
/// reaches the nested caller as a non-retryable call failure, and the call
/// keeps the broker's row as its only one.
#[test]
fn a_backend_answering_with_a_listener_code_is_audited_once_by_the_broker() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_backend_answering_with_a_listener_code_is_audited_once_by_the_broker,
    )) {
        return;
    }
    let fixture = Fixture::new();
    fixture.plugin("demo", LISTENER_CODE_BACKEND, None);
    // The nested caller sends this process's cwd, which must lie in the run.
    let mut run = fixture.run(&["demo.hello"]);
    run.caller.worktree = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .expect("test cwd");
    let serving = serve(&fixture, run);
    // SAFETY: the fixture's scoped environment holds the process-wide env
    // lock until it drops, and restores this variable when it does.
    unsafe { std::env::set_var("ORBIT_PLUGIN_BROKER", serving.broker.socket_path()) };

    let error = execute_tool_command_dispatch(
        &fixture.runtime(),
        "demo.hello",
        json!({}),
        None,
        None,
        ToolEntryPoint::Cli,
    )
    .expect_err("the backend failed");

    let rows = serving.rows("demo.hello");
    assert_eq!(rows.len(), 1, "one audit row for the call: {rows:?}");
    assert!(rows[0].brokered && rows[0].status != AuditEventStatus::Success);
    let OrbitError::RemoteTool { code, payload, .. } = &error else {
        panic!("a structured broker error: {error:?}");
    };
    assert_eq!(code.as_str(), "plugin_broker_call_failed", "{payload}");
    assert_eq!(payload["retryable"], false, "{payload}");
}

/// A cycle's `dispatch` grant on `fixture`'s workspace, as a served run record
/// whose worktree is this process's cwd (a nested caller sends it). The run is
/// a live `resident_cycle_pipeline` run holding `rights`.
fn resident_cycle_run(fixture: &Fixture, runtime: &Run, rights: &[&str]) -> PluginBrokerRun {
    use crate::app::task::{TaskAddParams, TaskUpdateParams};
    use orbit_types::task::TaskArtifact;
    use orbit_types::tool::{McpCapability, ToolSessionContext};

    let mandate = task::add_task(
        runtime,
        TaskAddParams {
            title: "[orchestration]: broker - sol".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .expect("assignment")
    .id
    .to_string();
    let workspace = runtime.base().workspace_id().expect("workspace id");
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Ship the leaf",
        "exit_criteria": ["The leaf is done"],
        "workspaces": [workspace],
        "watch": {"tasks": [], "tags": []},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        runtime,
        &mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .expect("mandate");
    execute_tool_command_dispatch_with_session_context(
        runtime,
        "orbit.resident.grant",
        json!({"task_id": mandate, "add": rights, "workspaces": [workspace]}),
        None,
        None,
        ToolEntryPoint::Mcp,
        ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        },
    )
    .expect("grant");
    let jobs =
        orbit_runtime::JobRuns::shared(runtime.stored().sqlite_store().expect("store"), workspace);
    let orbit_store::contract::KeyedJobRunAdmission::Admitted(job_run) = jobs
        .insert_automation_job_run(
            "resident_cycle_pipeline",
            json!({"task_ids": [mandate]}),
            &format!("broker-{}", rights.join("-")),
        )
        .expect("cycle run")
    else {
        panic!("a fresh run key admits its run");
    };
    resident::begin_resident_cycle(runtime, &job_run.run_id, chrono::Utc::now())
        .expect("begin cycle");
    let mut run = fixture.run(&[BROKERED_RESIDENT_SHIP_TOOL]);
    run.job_run_id = Some(job_run.run_id);
    run.task_id = Some(mandate);
    run.activity_name = "resident_cycle".to_string();
    run.caller.worktree = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .expect("test cwd");
    run
}

/// A sandboxed cycle's ship reaches the host through its broker [ORB-21968], so
/// the leaf's worker starts beside the cycle's read-only sandbox. The broker
/// serves a cycle's run alone, for the run it was started for, and the cycle
/// guard still decides the right there.
#[test]
fn a_sandboxed_resident_ship_is_decided_by_the_cycle_guard_on_the_host() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_sandboxed_resident_ship_is_decided_by_the_cycle_guard_on_the_host,
    )) {
        return;
    }
    let fixture = Fixture::new();
    let runtime = fixture.runtime();
    let ship = json!({"task_ids": ["ORB-1"], "mode": "local", "model": "codex"});

    // A run that is no cycle gets no ship, whatever the request says: its
    // call is an ordinary one, and a ship needs operator authority.
    let serving = serve(&fixture, fixture.run(&[BROKERED_RESIDENT_SHIP_TOOL]));
    let refused = serving.call(request(
        BROKERED_RESIDENT_SHIP_TOOL,
        ship.clone(),
        &fixture.worktree,
    ));
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("capability denied:")),
        "{refused}"
    );

    // The nested caller forwards, as the cycle's process envelope names it.
    let dispatching = resident_cycle_run(&fixture, &runtime, &["dispatch"]);
    let served = resident_cycle_run(&fixture, &runtime, &["promote"]);
    let cycle = served.job_run_id.clone().expect("cycle run");
    let serving = serve(&fixture, served);
    // SAFETY: the fixture's scoped environment holds the process-wide env
    // lock until it drops, and restores these variables when it does.
    unsafe {
        std::env::set_var("ORBIT_PLUGIN_BROKER", serving.broker.socket_path());
        std::env::set_var(ORBIT_MANAGED_RUN_CONTEXT_ENV, "1");
        std::env::set_var("ORBIT_RUN_ID", &cycle);
    }
    let error = runtime
        .execute_family_dispatch(BROKERED_RESIDENT_SHIP_TOOL, ship)
        .expect_err("promote does not dispatch")
        .to_string();
    assert!(error.contains("resident_right_refused"), "{error}");
    let rows = serving.rows(BROKERED_RESIDENT_SHIP_TOOL);
    assert_eq!(rows.len(), 2, "the broker audits each call: {rows:?}");
    assert!(rows.iter().all(|row| row.brokered), "{rows:?}");

    // With the right, the guard admits it and the submission itself judges the
    // request: here, that the named task does not exist.
    let cycle = dispatching.job_run_id.clone().expect("cycle run");
    let serving = serve(&fixture, dispatching);
    // SAFETY: the fixture's ScopedEnv holds the process-wide env lock until it drops,
    // so no other guarded test mutates the environment; on drop it restores
    // ORBIT_PLUGIN_BROKER and ORBIT_RUN_ID to their prior values.
    unsafe {
        std::env::set_var("ORBIT_PLUGIN_BROKER", serving.broker.socket_path());
        std::env::set_var("ORBIT_RUN_ID", &cycle);
    }
    let error = runtime
        .execute_family_dispatch(
            BROKERED_RESIDENT_SHIP_TOOL,
            json!({"task_ids": ["ORB-1"], "mode": "local", "model": "codex"}),
        )
        .expect_err("the named task does not exist")
        .to_string();
    assert!(
        !error.contains("refused") && !error.contains("capability denied"),
        "the grant admits the ship: {error}"
    );
    assert!(error.contains("ORB-1"), "{error}");
}

/// A sandboxed cycle's landing and move to `done` read the forge with the host's
/// credentials, through its broker: the nested process has none, so its guard
/// could not tell an open pull request from an unreachable forge. The host's cycle
/// guard decides them, and only those task updates are forwarded.
#[test]
fn a_sandboxed_resident_landing_and_completion_are_decided_on_the_host() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_sandboxed_resident_landing_and_completion_are_decided_on_the_host,
    )) {
        return;
    }
    use crate::runtime::plugin::broker::BROKERED_RESIDENT_LAND_TOOL;
    use orbit_types::workflow::ActivityToolDenyPolicy;

    const UPDATE: &str = "orbit.task.update";
    let fixture = Fixture::new();
    let runtime = fixture.runtime();
    let workspace = runtime.base().workspace_id().expect("workspace id");
    let land = json!({"workspace": workspace, "task_id": "ORB-1", "model": "codex"});

    // A run that is no cycle gets no landing, whatever the request says: its
    // call is an ordinary one, and a landing needs operator authority.
    let mut not_a_cycle = fixture.run(&[BROKERED_RESIDENT_LAND_TOOL, UPDATE]);
    not_a_cycle.workspace = Some(workspace.clone());
    let refused = serve(&fixture, not_a_cycle).call(request(
        BROKERED_RESIDENT_LAND_TOOL,
        land.clone(),
        &fixture.worktree,
    ));
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("capability denied:")),
        "{refused}"
    );

    let mut cycle = resident_cycle_run(&fixture, &runtime, &["promote"]);
    cycle.workspace = Some(workspace.clone());
    cycle.allowed_tools = Vec::new();
    cycle.tool_deny_policy = Some(ActivityToolDenyPolicy {
        activity: "resident_cycle".to_string(),
        disallow_list: vec!["orbit.command.exec".to_string()],
    });
    let mut merging = resident_cycle_run(&fixture, &runtime, &["merge"]);
    merging.workspace = Some(workspace.clone());
    merging.allowed_tools = Vec::new();
    merging.tool_deny_policy = Some(ActivityToolDenyPolicy {
        activity: "resident_cycle".to_string(),
        disallow_list: vec!["orbit.command.exec".to_string()],
    });
    let merging_run = merging.job_run_id.clone().expect("cycle run");
    let delivered = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Delivered".into(),
            status: Some(orbit_types::task::TaskStatus::Review),
            ..Default::default()
        },
    )
    .expect("task")
    .id
    .to_string();
    let run_id = cycle.job_run_id.clone().expect("cycle run");
    let serving = serve(&fixture, cycle);
    // SAFETY: the fixture's scoped environment holds the process-wide env lock
    // until it drops, and restores these variables when it does.
    unsafe {
        std::env::set_var("ORBIT_PLUGIN_BROKER", serving.broker.socket_path());
        std::env::set_var(ORBIT_MANAGED_RUN_CONTEXT_ENV, "1");
        std::env::set_var("ORBIT_RUN_ID", &run_id);
    }

    for (tool, input) in [
        (BROKERED_RESIDENT_LAND_TOOL, land),
        (
            UPDATE,
            json!({"id": "ORB-1", "status": "done", "model": "codex"}),
        ),
    ] {
        let error = runtime
            .execute_family_dispatch(tool, input)
            .expect_err("the grant holds no merge right")
            .to_string();
        assert!(error.contains("resident_right_refused"), "{tool}: {error}");
        let rows = serving.rows(tool);
        assert!(rows[0].brokered, "the broker carried {tool}: {rows:?}");
    }

    // Any other task update is an ordinary call, which the host decides as
    // the cycle would in process: a cycle hands work off by checkpoint.
    let refused = serving.call(request(
        UPDATE,
        json!({"id": "ORB-1", "status": "review", "model": "codex"}),
        &std::env::current_dir()
            .and_then(std::fs::canonicalize)
            .expect("test cwd"),
    ));
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("resident_handoff_by_checkpoint")),
        "{refused}"
    );

    // With the right, the same forwarded calls run: a task with no pull request
    // completes, and has nothing to land.
    let serving = serve(&fixture, merging);
    // SAFETY: the fixture's ScopedEnv holds the process-wide env lock until it drops,
    // so no other guarded test mutates the environment; on drop it restores
    // ORBIT_PLUGIN_BROKER and ORBIT_RUN_ID to their prior values.
    unsafe {
        std::env::set_var("ORBIT_PLUGIN_BROKER", serving.broker.socket_path());
        std::env::set_var("ORBIT_RUN_ID", &merging_run);
    }
    let error = runtime
        .execute_family_dispatch(
            BROKERED_RESIDENT_LAND_TOOL,
            json!({"workspace": workspace, "task_id": delivered, "model": "codex"}),
        )
        .expect_err("no pull request to land")
        .to_string();
    assert!(error.contains("task_landing_refused"), "{error}");
    let env = orbit_common::Env::capture();
    let completed = execute_tool_command_dispatch_with_session_context_and_env(
        &runtime,
        &env,
        ToolCommandCall {
            name: UPDATE,
            input: json!({"id": delivered, "status": "done", "execution_summary": "Delivered.",
                   "model": "codex"}),
            agent_override: None,
            model_override: None,
            entry_point: ToolEntryPoint::Mcp,
            session_context: orbit_types::tool::ToolSessionContext::default(),
        },
    )
    .expect("the host completes the task")
    .value;
    assert!(completed["resident_action_key"].is_string(), "{completed}");
    assert_eq!(
        task::get_task(runtime.stored(), &delivered)
            .expect("task")
            .status,
        orbit_types::task::TaskStatus::Done
    );
}

/// A sandboxed cycle's raise takes its workspace raise lock on the host, through
/// its broker: the nested process cannot create that lock on its read-only
/// `.orbit`, which left a resident's escalation as a plain comment. The host
/// still judges the target, and files the request under the run's own identity.
#[test]
fn a_sandboxed_resident_raise_creates_the_request_through_its_broker() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_sandboxed_resident_raise_creates_the_request_through_its_broker,
    )) {
        return;
    }
    use crate::app::task::TaskAddParams;
    use orbit_types::task::DecisionGate;
    use orbit_types::workflow::ActivityToolDenyPolicy;

    const RAISE: &str = "orbit.decision.raise";
    let fixture = Fixture::new();
    std::fs::write(
        fixture.workspace_root.join("config.toml"),
        "[crews.dk]\nkind = \"human\"\ndescription = \"Daniel's own work\"\n",
    )
    .expect("human crew");
    let runtime = fixture.runtime();
    let raise_on = |crew: &str, title: &str| {
        task::add_task(
            &runtime,
            TaskAddParams {
                title: title.into(),
                description: "Which export format ships first?".into(),
                acceptance_criteria: vec!["Decided".into()],
                crew: Some(crew.into()),
                ..Default::default()
            },
        )
        .expect("task")
        .id
        .to_string()
    };
    let human_task = raise_on("dk", "Decide the export format");
    let agent_task = raise_on("sol", "Build the export");
    let workspace = runtime.base().workspace_id().expect("workspace id");
    let raise = |task_id: &str| {
        json!({
            "workspace": workspace,
            "task_id": task_id,
            // The run record names the filer, whatever the input claims.
            "model": "gemini",
            "question": "Which export format ships first?",
            "options": [
                {"label": "CSV", "consequence": "The export writes CSV.", "recommended": true},
                {"label": "JSON", "consequence": "The export writes JSON."},
            ],
        })
    };

    // Served as the step runner serves a cycle: the activity's deny list, with
    // the nested caller named by its process envelope.
    let mut cycle = resident_cycle_run(&fixture, &runtime, &["promote"]);
    cycle.workspace = Some(workspace.clone());
    cycle.allowed_tools = Vec::new();
    cycle.tool_deny_policy = Some(ActivityToolDenyPolicy {
        activity: "resident_cycle".to_string(),
        disallow_list: vec!["orbit.command.exec".to_string()],
    });
    let run_id = cycle.job_run_id.clone().expect("cycle run");
    let dispatch = Arc::new(HostWritableOrbit {
        dispatch: RunDispatch::new(runtime.clone(), cycle),
        orbit_dir: fixture.workspace_root.clone(),
    });
    let broker = PluginBroker::start(&fixture.global_root, RUN_ID, dispatch).expect("start broker");
    broker.bind_own_process().expect("anchor this process");
    let serving = Serving {
        broker,
        runtime: runtime.clone(),
    };
    // SAFETY: the fixture's scoped environment holds the process-wide env lock
    // until it drops, and restores these variables when it does.
    unsafe {
        std::env::set_var("ORBIT_PLUGIN_BROKER", serving.broker.socket_path());
        std::env::set_var(ORBIT_MANAGED_RUN_CONTEXT_ENV, "1");
        std::env::set_var("ORBIT_RUN_ID", &run_id);
    }
    let restore = RestoreOrbitMode(fixture.workspace_root.clone());
    HostWritableOrbit::set_mode(&fixture.workspace_root, 0o555);

    let raised = runtime
        .execute_family_dispatch(RAISE, raise(&human_task))
        .expect("the host raises the request")
        .value;

    assert_eq!(raised["task_id"], human_task.as_str(), "{raised}");
    assert!(raised["resident_action_key"].is_string(), "{raised}");
    let requests = task::list_decision_requests(
        &runtime,
        Some(DecisionGate::AgentRequest),
        Some(&human_task),
        false,
    )
    .expect("decision requests");
    assert_eq!(
        requests.len(),
        1,
        "the operator's views show it: {requests:?}"
    );
    assert_eq!(requests[0].filer.as_deref(), Some("codex"));
    let rows = serving.rows(RAISE);
    assert_eq!(rows[0].status, AuditEventStatus::Success, "{rows:?}");
    assert!(rows[0].brokered, "the broker ran the raise: {rows:?}");

    // The host applies the same refusal to a task no human crew holds.
    let error = runtime
        .execute_family_dispatch(RAISE, raise(&agent_task))
        .expect_err("not a human-crew task")
        .to_string();
    assert!(error.contains("not assigned to a human crew"), "{error}");
    assert!(
        task::list_decision_requests(
            &runtime,
            Some(DecisionGate::AgentRequest),
            Some(&agent_task),
            false
        )
        .expect("decision requests")
        .is_empty(),
        "nothing was written"
    );

    // A run that is no cycle raises through its broker as an ordinary call,
    // as it would in process: off the cycle's ledger.
    drop(restore);
    let mut not_a_cycle = fixture.run(&[RAISE]);
    not_a_cycle.workspace = Some(workspace.clone());
    let serving = serve(&fixture, not_a_cycle);
    let raised = serving.call(request(RAISE, raise(&human_task), &fixture.worktree));
    assert_eq!(raised["ok"], true, "{raised}");
    assert!(
        raised["output"].get("resident_action_key").is_none(),
        "{raised}"
    );
}

/// A pre-approved line whose entry is for residents (`by = "resident"`)
/// settles at the raise when a resident cycle raises it through its broker:
/// the broker's ledger key names the cycle's mandate in this workspace.
/// Unit-level check of the invariant also covered from the crate-root suites
/// via `start_test_run_broker` plus `resident::begin_resident_cycle`:
/// only an authenticated, granted resident call releases such an entry.
#[test]
fn a_resident_raise_of_a_pre_approved_line_settles_as_act_allow() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_resident_raise_of_a_pre_approved_line_settles_as_act_allow,
    )) {
        return;
    }
    use orbit_types::task::{ACT_ALLOW_ACTOR, DecisionGate, DecisionRequestState};

    const RAISE: &str = "orbit.decision.raise";
    let fixture = Fixture::new();
    std::fs::write(
        fixture.workspace_root.join("config.toml"),
        "[crews.dk]\nkind = \"human\"\ndescription = \"Daniel's own work\"\n",
    )
    .expect("human crew");
    let checkout = fixture.worktree.canonicalize().expect("checkout");
    std::fs::write(
        fixture.global_root.join("config.toml"),
        format!(
            "[[acts.allow]]\nline = \"true\"\ncwd = {:?}\nby = \"resident\"\n",
            checkout.display().to_string()
        ),
    )
    .expect("allow list");
    // The settlement starts the act's run; this worker records nothing.
    crate::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let runtime = fixture.runtime();
    let workspace = runtime.base().workspace_id().expect("workspace id");
    let raise = json!({
        "workspace": workspace,
        "model": "gemini",
        "question": "Run the pre-approved line?",
        "options": [{
            "label": "Run it",
            "consequence": "The line runs once.",
            "acts": [{"kind": "free_form", "command": "true", "cwd": checkout,
                "reason": "Fixture work."}],
        }],
    });

    let mut cycle = resident_cycle_run(&fixture, &runtime, &["promote"]);
    cycle.workspace = Some(workspace.clone());
    cycle.allowed_tools = Vec::new();
    cycle.tool_deny_policy = Some(orbit_types::workflow::ActivityToolDenyPolicy {
        activity: "resident_cycle".to_string(),
        disallow_list: vec!["orbit.command.exec".to_string()],
    });
    let serving = serve(&fixture, cycle);
    // The cycle calls from its own worktree, as the step runner starts it.
    let caller_cwd = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .expect("test cwd");
    let raised = serving.call(request(RAISE, raise, &caller_cwd));
    let output = &raised["output"];
    assert!(output["resident_action_key"].is_string(), "{raised}");
    assert_eq!(output["state"], "answered", "{raised}");
    assert_eq!(
        output["resolution"]["answered_by"], ACT_ALLOW_ACTOR,
        "{raised}"
    );
    assert_eq!(
        output["resolution"]["allowed"]["words"],
        json!(["true"]),
        "{raised}"
    );
    let requests =
        task::list_decision_requests(&runtime, Some(DecisionGate::ActRequest), None, true)
            .expect("decision requests");
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].state, DecisionRequestState::Answered);
}

/// ORB-25284: a ledgered write refused after admission (`PolicyDenied`)
/// and one failing with a non-`RemoteTool` error each carry their stored
/// key in the broker envelope's `action_key`; a pre-admission denial and
/// a successful reply carry none.
#[test]
fn brokered_resident_failed_and_refused_replies_carry_their_action_key() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &brokered_resident_failed_and_refused_replies_carry_their_action_key,
    )) {
        return;
    }
    use crate::app::task::TaskAddParams;
    use orbit_types::workflow::{ActivityToolDenyPolicy, RESIDENT_ACTION_EVENT, ResidentActionRow};

    const RAISE: &str = "orbit.decision.raise";
    let fixture = Fixture::new();
    std::fs::write(
        fixture.workspace_root.join("config.toml"),
        "[crews.dk]\nkind = \"human\"\ndescription = \"Daniel's own work\"\n",
    )
    .expect("human crew");
    let runtime = fixture.runtime();
    let add = |crew: &str, title: &str| {
        task::add_task(
            &runtime,
            TaskAddParams {
                title: title.into(),
                description: "Which export format ships first?".into(),
                acceptance_criteria: vec!["Decided".into()],
                crew: Some(crew.into()),
                ..Default::default()
            },
        )
        .expect("task")
        .id
        .to_string()
    };
    let human_task = add("dk", "Decide the export format");
    let agent_task = add("sol", "Build the export");
    let workspace = runtime.base().workspace_id().expect("workspace id");
    let raise = |task_id: &str| {
        json!({
            "workspace": workspace,
            "task_id": task_id,
            "question": "Which export format ships first?",
            "options": [
                {"label": "CSV", "consequence": "The export writes CSV.", "recommended": true},
                {"label": "JSON", "consequence": "The export writes JSON."},
            ],
        })
    };
    let cwd = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .expect("test cwd");

    let mut cycle = resident_cycle_run(&fixture, &runtime, &["dispatch"]);
    cycle.workspace = Some(workspace.clone());
    cycle.allowed_tools = Vec::new();
    cycle.tool_deny_policy = Some(ActivityToolDenyPolicy {
        activity: "resident_cycle".to_string(),
        disallow_list: vec!["orbit.command.exec".to_string()],
    });
    let mandate = cycle.task_id.clone().expect("mandate");
    let serving = serve(&fixture, cycle);
    let ledger_keys = |tool: &str| -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        for row in task::get_task_history(serving.runtime.stored(), &mandate)
            .expect("history")
            .iter()
            .filter(|entry| entry.event == RESIDENT_ACTION_EVENT)
            .filter_map(|entry| {
                serde_json::from_str::<ResidentActionRow>(entry.note.as_deref()?).ok()
            })
            .filter(|row| row.tool == tool)
        {
            if !keys.contains(&row.key) {
                keys.push(row.key);
            }
        }
        keys
    };

    // Post-admission refusal: the guard ledgers the raise, then the
    // handler refuses it with `PolicyDenied`.
    let refused = serving.call(request(RAISE, raise(&agent_task), &cwd));
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(
        refused["error"]["code"], "plugin_broker_refused",
        "{refused}"
    );
    assert_eq!(refused["error"]["retryable"], false, "{refused}");
    let raise_keys = ledger_keys(RAISE);
    assert_eq!(raise_keys.len(), 1, "{raise_keys:?}");
    assert_eq!(refused["action_key"], raise_keys[0], "{refused}");
    assert_eq!(refused["error"]["action_key"], raise_keys[0], "{refused}");

    // Post-admission non-RemoteTool failure: the guard ledgers the ship,
    // then submission fails for the missing task.
    let failed = serving.call(request(
        BROKERED_RESIDENT_SHIP_TOOL,
        json!({"task_ids": ["ORB-1"], "mode": "local", "model": "codex"}),
        &cwd,
    ));
    assert_eq!(failed["ok"], false, "{failed}");
    assert_eq!(
        failed["error"]["code"], "plugin_broker_call_failed",
        "{failed}"
    );
    let ship_keys = ledger_keys(BROKERED_RESIDENT_SHIP_TOOL);
    assert_eq!(ship_keys.len(), 1, "{ship_keys:?}");
    assert_eq!(failed["action_key"], ship_keys[0], "{failed}");

    // Pre-admission denial (cwd outside the worktree): no key was
    // assigned, so the envelope carries no `action_key`.
    let denied = serving.call(request(RAISE, raise(&human_task), &fixture.global_root));
    assert_eq!(denied["ok"], false, "{denied}");
    assert!(denied.get("action_key").is_none(), "{denied}");
    assert!(denied["error"].get("action_key").is_none(), "{denied}");
    assert_eq!(ledger_keys(RAISE).len(), 1, "no new ledger row");

    // A successful reply keeps its key in the output, not the envelope.
    let raised = serving.call(request(RAISE, raise(&human_task), &cwd));
    assert_eq!(raised["ok"], true, "{raised}");
    assert!(raised.get("action_key").is_none(), "{raised}");
    assert!(
        raised["output"]["resident_action_key"].is_string(),
        "{raised}"
    );
}

#[test]
fn plugin_input_refusal_keeps_caller_data_out_of_the_persisted_audit_row() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &plugin_input_refusal_keeps_caller_data_out_of_the_persisted_audit_row,
    )) {
        return;
    }
    let fixture = Fixture::new();
    fixture.plugin("demo", ECHO_BACKEND, None);
    fixture.mutating_plugin("writer", ECHO_BACKEND);
    let serving = serve(&fixture, fixture.run(&["demo.hello", "writer.hello"]));

    let caller_value = "caller-ordinary-value-7c31";
    let undeclared_key = "undeclared_key_9f3a";
    let caller_model = "caller-model-canary-4e11";
    let caller_task = "ORB-CALLER-CANARY-99";
    let caller_run = "jrun-caller-canary-88";
    let caller_activity = "caller-activity-canary-77";
    let caller_step = 987654321;
    let refused_input = json!({
        "subject": 42,
        undeclared_key: caller_value,
        "model": caller_model,
        "task_id": caller_task,
        "run_id": caller_run,
        "activity_id": caller_activity,
        "step_index": caller_step,
        "id": "caller-target-canary-55",
    });
    let assert_clean_row = |label: &str, row: &AuditEvent| {
        assert_eq!(
            row.arguments_json, None,
            "{label}: refused plugin input must not populate arguments_json"
        );
        let serialized = serde_json::to_string(row).expect("serialize audit event");
        for forbidden in [
            caller_value,
            undeclared_key,
            caller_model,
            caller_task,
            caller_run,
            caller_activity,
            "987654321",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "{label}: audit row leaked '{forbidden}': {serialized}"
            );
        }
        assert!(
            row.error_message.as_deref().is_some_and(
                |message| message.contains("argument 'subject' must be of type string")
            ),
            "{label}: expected schema-derived error message: {:?}",
            row.error_message
        );
    };

    // 1. Brokered plugin input refusal through the dispatcher.
    let brokered = serving.call(request(
        "demo.hello",
        refused_input.clone(),
        &fixture.worktree,
    ));
    assert_eq!(brokered["ok"], false, "{brokered}");
    let rows = serving.rows("demo.hello");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let brokered_row_id = rows[0].id;
    assert_clean_row("brokered refusal", &rows[0]);

    // 2. Non-brokered CLI plugin input refusal through the dispatcher.
    // SAFETY: the fixture's scoped environment holds the process-wide env lock
    // until it drops, and restores `ORBIT_OPERATOR` when it does.
    unsafe { std::env::set_var("ORBIT_OPERATOR", "1") };
    let cli_runtime = fixture.runtime();
    let error = execute_tool_command_dispatch(
        &cli_runtime,
        "demo.hello",
        refused_input.clone(),
        None,
        None,
        ToolEntryPoint::Cli,
    )
    .expect_err("invalid plugin input refused");
    assert!(matches!(error, OrbitError::InvalidInput(_)), "{error}");
    let rows = serving.rows("demo.hello");
    assert_eq!(rows.len(), 2, "{rows:?}");
    let cli_row = rows
        .iter()
        .find(|row| row.id != brokered_row_id)
        .expect("non-brokered audit row");
    assert_clean_row("cli refusal", cli_row);
    assert_eq!(cli_row.task_id.as_deref(), Some(DECOY_TASK));
    assert_eq!(cli_row.job_run_id.as_deref(), Some(DECOY_RUN));

    // 3. Accepted plugin call is unchanged.
    let ok = serving.call(request(
        "demo.hello",
        json!({"subject": "world"}),
        &fixture.worktree,
    ));
    assert_eq!(ok["ok"], true, "{ok}");
    let rows = serving.rows("demo.hello");
    assert_eq!(rows.len(), 3, "{rows:?}");
    let ok_row = rows
        .iter()
        .find(|row| row.status == AuditEventStatus::Success)
        .expect("accepted audit row");
    assert_eq!(ok_row.arguments_json, None);

    // 4. Non-plugin InvalidInput refusal keeps its redacted arguments_json.
    let other_error = execute_tool_command_dispatch(
        &cli_runtime,
        "orbit.task.show",
        json!({"note_canary": "non-plugin-ordinary-value"}),
        None,
        None,
        ToolEntryPoint::Cli,
    )
    .expect_err("non-plugin invalid input refused");
    assert!(
        matches!(other_error, OrbitError::InvalidInput(_)),
        "{other_error}"
    );
    let other_rows = serving.rows("orbit.task.show");
    assert_eq!(other_rows.len(), 1, "{other_rows:?}");
    let other_args = other_rows[0]
        .arguments_json
        .as_deref()
        .expect("non-plugin InvalidInput retains redacted arguments_json");
    assert!(
        other_args.contains("non-plugin-ordinary-value"),
        "{other_args}"
    );

    // 5. A mutating plugin reserves its record before it runs. A refused call
    // settles into a clean row, and when that row cannot be written, what
    // stays is a reservation without the caller's data.
    let call_writer = |input: Value, brokered: bool| {
        if brokered {
            let reply = serving.call(request("writer.hello", input, &fixture.worktree));
            assert_eq!(reply["ok"], false, "{reply}");
        } else {
            execute_tool_command_dispatch(
                &cli_runtime,
                "writer.hello",
                input,
                None,
                None,
                ToolEntryPoint::Cli,
            )
            .expect_err("refused plugin call");
        }
    };
    let database = rusqlite::Connection::open(fixture.global_root.join("orbit.db"))
        .expect("open the audit database");
    let take_reservations = || {
        let held = cli_runtime
            .stored()
            .held_audit_reservations()
            .expect("held reservations")
            .iter()
            .map(|held| format!("{:?}", held.reservation))
            .collect::<Vec<_>>();
        database
            .execute("DELETE FROM audit_reservations", [])
            .expect("clear reservations");
        held
    };
    for brokered in [true, false] {
        call_writer(refused_input.clone(), brokered);
    }
    let rows = serving.rows("writer.hello");
    assert_eq!(rows.len(), 2, "{rows:?}");
    for row in &rows {
        assert_clean_row("mutating refusal", row);
    }
    assert!(take_reservations().is_empty(), "each call settled");

    database
        .execute_batch(
            "CREATE TRIGGER fail_row BEFORE INSERT ON audit_events
             BEGIN SELECT RAISE(ABORT, 'no row'); END;",
        )
        .expect("fail every final row");
    for brokered in [true, false] {
        call_writer(refused_input.clone(), brokered);
        let held = take_reservations();
        assert_eq!(held.len(), 1, "brokered={brokered}: {held:?}");
        assert!(held[0].contains("writer.hello"), "{held:?}");
        for forbidden in [
            caller_value,
            undeclared_key,
            caller_model,
            caller_task,
            caller_run,
            caller_activity,
            "caller-target-canary-55",
        ] {
            assert!(
                !held[0].contains(forbidden),
                "brokered={brokered}: the reservation holds '{forbidden}': {held:?}"
            );
        }
    }
}
