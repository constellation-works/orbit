//! A brokered backend's call back into Orbit under `sandbox-exec`.
//!
//! The Linux counterpart runs inside the Bubblewrap agent fixture of
//! `plugin_broker_sandbox`. No such agent fixture exists for macOS, so the
//! caller here is a plain child the run's broker anchors to. What the case is
//! about is real: the broker spawns the backend under the profile it compiles
//! for a brokered caller, and that backend's nested `orbit` hands its call to
//! the broker's process, which runs and records it.
#![cfg(target_os = "macos")]

use orbit_core::test_support::fixture_engine::{PluginBrokerRun, RunLifecycle};
use orbit_tools::plugin::BrokeredCaller;
use orbit_types::policy::ResolvedFsProfile;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use super::fixture::sandbox_available;

/// Names the fixture root for the isolated child that hosts the broker.
const CHILD: &str = "ORBIT_HOST_ROUTE_BROKER_FIXTURE";

const FIXTURE: &str = "plugin_host_route::brokered::broker_fixture";

/// Files a task with a nested `orbit` and says whether it could write the
/// store that task went to. The call names its workspace because the
/// fixture's host runtime is bound to no checkout to take one from.
const BACKEND: &str = r#"#!/bin/sh
cat >/dev/null
st="$ORBIT_PLUGIN_STATE"
orbit tool run orbit.task.add --input "{\"workspace\":\"$ORBIT_WORKSPACE_ROOT\",\"title\":\"filed for a brokered backend\",\"description\":\"broker fixture\",\"complexity\":\"low\",\"model\":\"codex\"}" >"$st/out" 2>"$st/err"
echo $? >"$st/status"
if printf x >>"$HOME/.orbit/orbit.db" 2>/dev/null; then echo open >"$st/store"; else echo denied >"$st/store"; fi
printf '{"ok":true,"output":{}}\n'
"#;

const MANIFEST: &str = r#"schemaVersion: 2
kind: Plugin
metadata:
  name: callfixture
  version: 1.0.0
  description: Broker callback fixture.
spec:
  permissions:
    orbit_tools: [orbit.task.add]
    fs:
      write: ["{{plugin_state}}"]
  backend:
    type: exec
    command: bin/backend
  tools:
    - name: file
      description: File a task through the host.
      execution_kind: mutating
      agent_callable: true
      mcp_scope: workspace
      input_schema:
        type: object
"#;

/// A backend the run's broker spawned for a caller has its own call run by
/// the broker's process, under the plugin's name, and cannot write the store
/// that call changed.
#[test]
fn a_brokered_backends_call_is_run_by_the_broker_process() {
    if !sandbox_available("a_brokered_backends_call_is_run_by_the_broker_process") {
        return;
    }
    // Short enough for the broker's socket path, and outside the scratch
    // directories the plugin profile lets every backend write.
    let root = tempfile::Builder::new()
        .prefix("brk")
        .tempdir_in("/var/tmp")
        .expect("short fixture root");
    let root_path = root.path().canonicalize().expect("physical fixture root");
    let orbit_dir = Path::new(env!("CARGO_BIN_EXE_orbit"))
        .parent()
        .expect("binary directory");
    // Runtime bootstrap is isolated from the test runner's environment.
    let mut child = Command::new(std::env::current_exe().expect("test binary"));
    orbit_common::test_env::clear_inherited_authority(|name| {
        child.env_remove(name);
    });
    child
        .env(CHILD, &root_path)
        .env("PATH", format!("{}:/usr/bin:/bin", orbit_dir.display()))
        .env("HOME", root_path.join("home"))
        .env("USERPROFILE", root_path.join("home"))
        .args(["--ignored", "--exact", FIXTURE, "--nocapture"]);
    let output = orbit_common::test_env::run_child_test(&mut child, FIXTURE, &root_path);
    orbit_common::test_env::assert_child_test_passed(
        FIXTURE,
        output.status,
        &output.stdout,
        &output.stderr,
    );
}

fn orbit(work: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_orbit"));
    command.current_dir(work);
    command
}

fn cli(work: &Path, args: &[&str]) -> std::process::Output {
    let output = orbit(work).args(args).output().expect("fixture CLI");
    assert!(
        output.status.success(),
        "orbit {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
#[ignore = "isolated child of the sandbox-exec broker test"]
fn broker_fixture() {
    let Some(root) = std::env::var_os(CHILD) else {
        return;
    };
    let root = Path::new(&root);
    let home = root.join("home");
    let work = root.join("work");
    std::fs::create_dir_all(&home).expect("home");
    crate::git_repo::init(&work);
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
    let source = root.join("callfixture").join(".orbit-plugin");
    std::fs::create_dir_all(source.join("bin")).expect("plugin dirs");
    let backend = source.join("bin/backend");
    std::fs::write(&backend, BACKEND).expect("backend");
    std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755)).expect("executable");
    std::fs::write(source.join("plugin.yaml"), MANIFEST).expect("manifest");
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
        allowed_tools: vec!["callfixture.file".to_string(), "orbit.task.add".to_string()],
        tool_deny_policy: None,
        caller: BrokeredCaller {
            worktree: work.clone(),
            fs_profile: ResolvedFsProfile {
                name: "sandbox_probe".to_string(),
                read: vec!["/**".to_string()],
                modify: vec![format!("{}/**", root.display())],
                skip_rustdoc_env_pages: false,
            },
            proc_allowed_programs: Vec::new(),
            proc_disallowed_programs: None,
        },
    };
    let broker = orbit_core::test_support::EngineHost::new(&runtime)
        .start_plugin_broker(&run)
        .expect("start broker")
        .expect("Unix broker");
    let caller = orbit(&work)
        .args(["tool", "run", "callfixture.file", "--input", "{}"])
        .env("ORBIT_PLUGIN_BROKER", broker.socket_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("spawn the brokered caller");
    broker
        .bind_sandbox(caller.id())
        .expect("anchor the broker to its caller");
    // supervise_child bounds the test and tears down the caller's descendants.
    let output =
        orbit_exec::supervise_child(&orbit_common::Env::capture(), caller, Some(120_000), None)
            .expect("supervise the caller")
            .result;
    assert!(
        output.success,
        "brokered caller: {}\n{}",
        output.stdout, output.stderr
    );

    let state = global.join("state/plugins/callfixture");
    let said = |file: &str| std::fs::read_to_string(state.join(file)).unwrap_or_default();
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
    drop(broker);
}
