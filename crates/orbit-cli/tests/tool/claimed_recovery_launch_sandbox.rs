//! A claimed step-recovery agent's owner friction, through the launches it
//! makes for real: the engine's provider launch, the built `orbit` it runs
//! from the provider's shell, and a `proc.spawn` child that runs `orbit` again.
//!
//! The in-crate fixture (`orbit-core`, `claimed::tests::owner::launch_path`)
//! captures the environment the engine hands a provider and replays each hop
//! in process. It cannot show that a real nested `orbit` finds the run's
//! broker, because the agent sandbox that hosts an implementer's lane cannot
//! start the sandboxes, processes and sockets involved. This fixture does:
//! the engine launches a stand-in provider (CI has no provider credentials)
//! inside the platform agent sandbox, the provider runs the built `orbit`, and
//! the follower's runtime, bound to a claim whose owner is another machine,
//! answers through the run's real broker socket into a recording owner.
//!
//! The launch boundary is the one under test. The host hands the engine an
//! outer environment that already names another run's broker. The engine must
//! replace it with this run's own, exported only when its broker bound, so a
//! launch that drops the locator, or keeps the outer one, leaves the nested
//! `orbit` with no route to the owner and this fixture red. A control launch
//! whose broker did not bind shows the same assertions tell the two apart.
//!
//! Linux confines the provider with Bubblewrap and macOS with
//! `sandbox-exec`. A host that cannot run either defers loudly; a deferred
//! run is not a pass, and the pull request's CI run is the evidence.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use orbit_core::runtime::Run;
use orbit_core::runtime::plugin::sandbox_mask::prepare_plugin_mask;
use orbit_core::test_support::EngineHost;
use orbit_core::test_support::fixture_engine::test_support::impl_test_host;
use orbit_core::test_support::fixture_engine::{
    DispatchError, PluginBrokerHandle, PluginBrokerRun, ResolvedActivityTools, ResolvedCliExecutor,
    ResolvedSandbox, SandboxMask, V2AuditWriter, V2DispatchInput, dispatch_v2_activity,
};
use orbit_core::test_support::fixture_store::Store;
use orbit_types::policy::ResolvedFsProfile;
use orbit_types::task::ExecutionLocation;
use orbit_types::tool::{ToolSessionContext, WorkerInvocation};
use orbit_types::workflow::ExecutorSandboxKind;
use orbit_types::workflow::activity_job::{ActivityV2Spec, AgentLoopSpec, Provider};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

const CHILD: &str = "ORBIT_CLAIMED_RECOVERY_LAUNCH_FIXTURE";

/// The recovery activity a claimed leaf runs after a failed step.
const RECOVERY: &str = "step_failure_recovery";

/// The claimed task the leaf works.
const TASK: &str = "TSO-1";

/// The leaf run the claim is bound to.
const LEAF: &str = "jrun-leaf-1";

/// Another run's broker, which the host's outer environment still names.
const STALE_BROKER: &str = "/outer/stale/broker.sock";

const OWNER: &str = "hm_owner";

/// The owner's side of the claim route: records every call that reaches it.
#[derive(Default)]
struct RecordingOwner {
    calls: Mutex<Vec<(String, Value)>>,
}

impl RecordingOwner {
    fn bodies(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, input)| name == "orbit.friction.add" && input["during_task"] == TASK)
            .filter_map(|(_, input)| input["body"].as_str().map(str::to_string))
            .collect()
    }
}

impl orbit_tools::OwnerCoordinator for RecordingOwner {
    fn call(
        &self,
        name: &str,
        input: Value,
        _session: ToolSessionContext,
    ) -> Result<Value, orbit_common::OrbitError> {
        self.calls.lock().unwrap().push((name.to_string(), input));
        Ok(json!({"id": "FRC-1", "recorded": true}))
    }
}

/// Wraps the broker the real host started, to learn which socket the engine
/// exported to the provider.
struct ObservedBroker {
    inner: Box<dyn PluginBrokerHandle>,
}

impl PluginBrokerHandle for ObservedBroker {
    fn socket_path(&self) -> &Path {
        self.inner.socket_path()
    }

    fn bind_sandbox(&self, sandbox_pid: u32) -> Result<(), orbit_common::OrbitError> {
        self.inner.bind_sandbox(sandbox_pid)
    }
}

/// The host side of one launch: the follower's real runtime, bound to the
/// claim, supplies the broker, the worker registration and the crew
/// environment; the provider, its sandbox and the outer environment are the
/// fixture's. `bind_broker` is false for the control launch, whose broker
/// does not bind.
struct LaunchHost {
    runtime: Run,
    command: PathBuf,
    worktree: PathBuf,
    sandbox: ResolvedSandbox,
    bind_broker: bool,
    seen: Arc<Mutex<Vec<PathBuf>>>,
}

impl_test_host! {
    impl Dispatch for LaunchHost {
        fn run_deterministic(
            &self,
            _action: &str,
            _config: &Value,
            _input: &Value,
            _tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            Err(DispatchError::DeterministicActionNotRegistered(
                "unused".into(),
            ))
        }

        fn resolve_cli_executor(
            &self,
            _provider: &str,
        ) -> Result<ResolvedCliExecutor, DispatchError> {
            Ok(ResolvedCliExecutor {
                command: self.command.display().to_string(),
                args: Vec::new(),
                inspection_args: None,
                image_input: None,
            })
        }

        fn resolve_executor_sandbox(
            &self,
            _provider: &str,
            _fs_profile: Option<&str>,
            _cwd: Option<&Path>,
        ) -> Result<Option<ResolvedSandbox>, DispatchError> {
            Ok(Some(self.sandbox.clone()))
        }
    }
}

impl_test_host! {
    impl HostEnvironment for LaunchHost {
        /// The crew's allowlist, plus the outer run's broker, which the engine
        /// must replace.
        fn agent_subprocess_environment(
            &self,
            required_env_vars: &[&str],
        ) -> Vec<(String, String)> {
            let mut env =
                EngineHost::new(&self.runtime).agent_subprocess_environment(required_env_vars);
            env.retain(|(key, _)| key != "ORBIT_PLUGIN_BROKER");
            env.push(("ORBIT_PLUGIN_BROKER".to_string(), STALE_BROKER.to_string()));
            env
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for LaunchHost {} }

impl_test_host! {
    impl RunLifecycle for LaunchHost {
        fn start_plugin_broker(
            &self,
            run: &PluginBrokerRun,
        ) -> Result<Option<Box<dyn PluginBrokerHandle>>, orbit_common::OrbitError> {
            let started = EngineHost::new(&self.runtime).start_plugin_broker(run)?;
            let Some(inner) = started.filter(|_| self.bind_broker) else {
                return Ok(None);
            };
            self.seen.lock().unwrap().push(inner.socket_path().to_path_buf());
            Ok(Some(Box::new(ObservedBroker { inner })))
        }

        fn register_worker_pid_namespace(
            &self,
            pid: u32,
        ) -> Result<(), orbit_common::OrbitError> {
            EngineHost::new(&self.runtime).register_worker_pid_namespace(pid)
        }

        fn register_worker_process(&self, pid: u32) -> Result<(), orbit_common::OrbitError> {
            EngineHost::new(&self.runtime).register_worker_process(pid)
        }

        fn worker_claim(&self) -> Option<orbit_core::test_support::fixture_engine::WorkerClaim> {
            EngineHost::new(&self.runtime).worker_claim()
        }
    }
}

impl_test_host! {
    impl Recovery for LaunchHost {
        fn resolve_activity_tool_denials(
            &self,
            _run_id: Option<&str>,
            _task_ids: &[String],
            _activity: &str,
            _disallow_list: &[String],
        ) -> Result<ResolvedActivityTools, DispatchError> {
            Ok(ResolvedActivityTools::default())
        }

        fn tool_context_for_activity(
            &self,
            _run_id: Option<&str>,
            _fs_profile: Option<&str>,
            _fs_audit: Option<Arc<dyn orbit_tools::FsAuditLogger>>,
            _proc_allowed_programs: Option<&[String]>,
        ) -> orbit_tools::ToolContext {
            orbit_tools::ToolContext {
                workspace_root: Some(self.worktree.clone()),
                ..Default::default()
            }
        }
    }
}

impl_test_host! { impl ReviewGate for LaunchHost {} }

/// What one launch left behind.
struct Launch {
    locator: String,
    cli_code: i32,
    cli_err: String,
    /// The `proc.spawn` call's own report: its child's exit status, not the
    /// call's.
    spawn: Value,
    sockets: Vec<PathBuf>,
}

#[test]
fn claimed_recovery_friction_reaches_the_owner_from_each_real_launch() {
    const TEST: &str = "claimed_recovery_friction_reaches_the_owner_from_each_real_launch";
    let Some(_) = platform_sandbox(TEST) else {
        return;
    };
    // Short and outside the per-user temp directory, which the sandbox may
    // replace with its own; canonical, because a macOS profile names real
    // paths and `/var` is a link there.
    let root = tempfile::Builder::new()
        .prefix("orl")
        .tempdir_in("/var/tmp")
        .expect("sandbox-visible fixture root");
    orbit_common::test_env::harden_dir_chain(root.path(), "home/.orbit/state");
    let base = root.path().canonicalize().expect("resolve fixture root");
    let mut child = Command::new(std::env::current_exe().expect("test binary"));
    orbit_common::test_env::clear_inherited_authority(|name| {
        child.env_remove(name);
    });
    let path = std::env::join_paths(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ))
    .expect("PATH");
    let home = base.join("home");
    child
        .env(CHILD, &base)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("PATH", path)
        .current_dir(&base)
        .args([
            "--ignored",
            "--exact",
            "claimed_recovery_launch_sandbox::sandbox_fixture",
            "--nocapture",
        ]);
    let output = orbit_common::test_env::run_child_test(
        &mut child,
        "claimed_recovery_launch_sandbox::sandbox_fixture",
        &base,
    );
    orbit_common::test_env::assert_child_test_passed(
        "claimed_recovery_launch_sandbox::sandbox_fixture",
        output.status,
        &output.stdout,
        &output.stderr,
    );
}

/// The platform's agent sandbox, or `None` after reporting why this host
/// cannot run one.
fn platform_sandbox(test: &str) -> Option<ExecutorSandboxKind> {
    #[cfg(target_os = "linux")]
    {
        let probe = orbit_exec::probe_bwrap();
        if !probe.available {
            orbit_exec::report_bwrap_deferral(test, &probe.detail);
            return None;
        }
        Some(ExecutorSandboxKind::LinuxBwrap)
    }
    #[cfg(target_os = "macos")]
    {
        orbit_exec::macos_sandbox_test_guard(&orbit_common::Env::capture(), test)
            .then_some(ExecutorSandboxKind::MacosSandboxExec)
    }
}

fn orbit(work: &Path, args: &[&str]) {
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
}

/// The provider's shell script. It records the broker locator it was started
/// with, then makes the friction call from its own shell with the nested
/// `orbit` and again through a `proc.spawn` child that runs `orbit`, writing
/// each exit status and output beside it.
fn provider_script(results: &Path) -> String {
    let orbit = env!("CARGO_BIN_EXE_orbit");
    let friction =
        |body: &str| json!({"action": "add", "body": body, "during_task": TASK}).to_string();
    let spawn = json!({
        "program": orbit,
        "args": ["tool", "run", "orbit.friction", "--input", friction("recovery proc.spawn")],
        "timeout_ms": 60_000,
    })
    .to_string();
    format!(
        "#!/bin/sh\n\
         results='{results}'\n\
         cat > /dev/null\n\
         printf '%s' \"${{ORBIT_PLUGIN_BROKER-unset}}\" > \"$results/locator\"\n\
         '{orbit}' tool run orbit.friction --input '{cli}' \
           > \"$results/cli.out\" 2> \"$results/cli.err\"\n\
         echo $? > \"$results/cli.code\"\n\
         '{orbit}' tool run proc.spawn --input '{spawn}' \
           > \"$results/spawn.out\" 2> \"$results/spawn.err\"\n\
         echo $? > \"$results/spawn.code\"\n\
         printf '%s\\n' '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{}},\"error\":null}}'\n",
        results = results.display(),
        cli = friction("recovery cli"),
    )
}

/// Launch the recovery provider through the engine, as a claimed leaf's step
/// does, and read back what it recorded. `bind_broker` false is a host whose
/// broker did not bind.
fn launch(
    runtime: &Run,
    kind: ExecutorSandboxKind,
    root: &Path,
    work: &Path,
    name: &str,
    bind_broker: bool,
) -> Launch {
    let dir = root.join(name);
    let results = dir.join("results");
    fs::create_dir_all(&results).expect("results");
    let command = dir.join("codex");
    fs::write(&command, provider_script(&results)).expect("provider");
    fs::set_permissions(&command, fs::Permissions::from_mode(0o755)).expect("executable");

    // The agent sandbox hides the plugin store as a managed launch does.
    let prepared = prepare_plugin_mask(&root.join("home/.orbit")).expect("plugin mask");
    let host = LaunchHost {
        runtime: runtime.clone(),
        command,
        worktree: work.to_path_buf(),
        sandbox: ResolvedSandbox {
            kind,
            fs_profile: ResolvedFsProfile {
                name: "claimed-recovery-launch".into(),
                read: vec!["/**".into()],
                modify: vec![format!("{}/**", root.display())],
                skip_rustdoc_env_pages: false,
            },
            workspace_write_scope: None,
            allow_fallback: false,
            managed_worktree: false,
            runtime_write_authority: Vec::new(),
            mask: Some(SandboxMask {
                sentinel: prepared.sentinel,
                targets: prepared.trees,
                files: Vec::new(),
            }),
        },
        bind_broker,
        seen: Arc::new(Mutex::new(Vec::new())),
    };
    let audit = V2AuditWriter::with_disk_sinks(
        &dir.join("audit"),
        Store::open_in_memory().expect("audit store"),
        "ws-launch",
        LEAF,
        "codex".to_string(),
        None,
    )
    .expect("audit writer");
    let mut agent =
        AgentLoopSpec::for_provider("recovery launch".to_string(), Provider::Codex, 120);
    // A claimed recovery runs in deny mode; the nested `proc.spawn` may run
    // the built `orbit`, as the managed activities allow their own CLI.
    agent.tool_disallow_list = Some(vec!["orbit.command.exec".to_string()]);
    agent.proc_allowed_programs = Some(vec![env!("CARGO_BIN_EXE_orbit").to_string()]);
    let outcome = dispatch_v2_activity(V2DispatchInput {
        activity_name: RECOVERY,
        spec: &ActivityV2Spec::AgentLoop(agent),
        fs_profile: None,
        input: json!({"prompt": "recover", "task_id": TASK}),
        audit,
        run_id: LEAF,
        host: Some(&host),
    })
    .expect("dispatch the recovery provider");
    assert!(outcome.success, "{name}: {outcome:?}");

    let read = |file: &str| {
        fs::read_to_string(results.join(file))
            .unwrap_or_else(|error| panic!("{name}: the provider recorded no {file}: {error}"))
    };
    let cli_err = read("cli.err");
    Launch {
        locator: read("locator"),
        cli_code: read("cli.code").trim().parse().expect("exit status"),
        cli_err,
        spawn: serde_json::from_str(&read("spawn.out"))
            .unwrap_or_else(|error| panic!("{name}: proc.spawn report: {error}")),
        sockets: host.seen.lock().unwrap().clone(),
    }
}

#[test]
#[ignore = "isolated child of the real-sandbox claimed recovery launch test"]
fn sandbox_fixture() {
    let Some(base) = std::env::var_os(CHILD) else {
        return;
    };
    let base = PathBuf::from(base);
    let Some(kind) = platform_sandbox("claimed_recovery_launch_sandbox::sandbox_fixture") else {
        panic!("the parent test probed the sandbox before starting this child");
    };
    let home = base.join("home");
    let work = base.join("work");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&work).expect("work");
    let git = Command::new("git")
        .args(["init", "--quiet", "-b", "main"])
        .current_dir(&work)
        .status()
        .expect("git init");
    assert!(git.success());
    orbit(
        &work,
        &[
            "init",
            "--non-interactive",
            "--skip-host-prerequisites",
            "--machine-name",
            "recovery-launch",
            "--task-prefix",
            "TSF",
        ],
    );
    orbit(&work, &["workspace", "init", "--name", "recovery-launch"]);

    // The follower: a leaf bound to a claim another machine owns, whose owner
    // route records what reaches it.
    let global = home.join(".orbit");
    let machine = orbit_mcp::mcp_server_identity(
        &global,
        None,
        orbit_mcp::McpSessionAuthority::Agent,
        &orbit_common::Env::default(),
    )
    .expect("machine identity")
    .process_machine_id;
    let owner = Arc::new(RecordingOwner::default());
    let runtime = orbit_core::runtime::with_worker_invocation(
        orbit_core::runtime::with_automation_machine_identity(
            orbit_core::composition::from_roots(&global, &work.join(".orbit"))
                .expect("follower runtime"),
            Some(machine.clone()),
        ),
        WorkerInvocation {
            owner_machine_id: OWNER.into(),
            owner_workspace_id: "ws_owner".into(),
            owner_destination: format!("{OWNER}/ws_owner"),
            task_id: TASK.into(),
            claim_id: "claim-1".into(),
            execution: ExecutionLocation {
                machine_id: machine,
                machine_name: None,
            },
            bound_run_id: LEAF.into(),
        },
        owner.clone(),
    )
    .expect("bind the leaf to its claim");

    let bound = launch(&runtime, kind, &base, &work, "bound", true);
    assert_eq!(
        bound.sockets.len(),
        1,
        "the sandboxed launch starts one broker: {:?}",
        bound.sockets
    );
    assert_eq!(
        Path::new(&bound.locator),
        bound.sockets[0],
        "the provider starts with this run's broker, not the outer one \
         ({STALE_BROKER}): {}",
        bound.locator
    );
    assert_eq!(
        bound.cli_code, 0,
        "the nested orbit's friction reaches the owner: {}",
        bound.cli_err
    );
    assert_eq!(
        bound.spawn["exit_code"], 0,
        "the proc.spawn child's friction reaches the owner: {}",
        bound.spawn
    );
    let mut bodies = owner.bodies();
    bodies.sort();
    assert_eq!(
        bodies,
        ["recovery cli", "recovery proc.spawn"],
        "each launch's friction is recorded on the owner, during the claimed task"
    );

    // The control: the same launch whose broker did not bind hands the
    // provider no locator at all, and neither nested `orbit` reaches the owner.
    let unbound = launch(&runtime, kind, &base, &work, "unbound", false);
    assert_eq!(
        unbound.locator, "unset",
        "an unbound broker leaves the provider without a locator"
    );
    assert_ne!(unbound.cli_code, 0, "{}", unbound.cli_err);
    assert_ne!(unbound.spawn["exit_code"], 0, "{}", unbound.spawn);
    assert_eq!(
        owner.bodies().len(),
        2,
        "a launch without the locator records nothing more on the owner"
    );
}
