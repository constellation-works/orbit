//! The environment the engine hands a recovery provider, captured from a real
//! provider launch rather than rebuilt by the fixture.
//!
//! The engine starts a run's broker only for a provider under an agent
//! sandbox, and exports its socket to the provider as `ORBIT_PLUGIN_BROKER`
//! (`provider/execution.rs`). This module drives that launch with a stand-in
//! broker handle over the fixture's real broker socket and a fake provider
//! that records the environment it was started with. Without an applicable
//! platform sandbox the launch cannot run, so the capture defers.

use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_common::security::child_env::PLUGIN_BROKER_ENV;
use orbit_config::ExecutionEnvPolicy;
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{
    DispatchError, PluginBrokerHandle, PluginBrokerRun, ResolvedCliExecutor, ResolvedSandbox,
    V2AuditWriter, V2DispatchInput, dispatch_v2_activity,
};
use orbit_store::Store;
use orbit_types::policy::ResolvedFsProfile;
use orbit_types::workflow::ExecutorSandboxKind;
use orbit_types::workflow::activity_job::{ActivityV2Spec, AgentLoopSpec, Provider};
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A broker the host started: it serves the fixture's socket and anchors
/// nothing, since the fixture's broker is already anchored to this process.
struct StandInBroker(PathBuf);

impl PluginBrokerHandle for StandInBroker {
    fn socket_path(&self) -> &Path {
        &self.0
    }

    fn bind_sandbox(&self, _sandbox_pid: u32) -> Result<(), OrbitError> {
        Ok(())
    }
}

/// The host side of one launch. `socket` is what its broker start returns;
/// `None` is a host whose broker did not bind.
struct LaunchHost {
    command: PathBuf,
    worktree: PathBuf,
    sandbox: ResolvedSandbox,
    socket: Option<PathBuf>,
    broker_runs: Mutex<Vec<PluginBrokerRun>>,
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
        /// The crew's allowlist over an outer environment that already holds
        /// another run's broker, which the engine must replace.
        fn agent_subprocess_environment(
            &self,
            required_env_vars: &[&str],
        ) -> Vec<(String, String)> {
            let outer = Env::from_vars([
                ("HOME", "/home/agent"),
                ("PATH", "/usr/bin:/bin"),
                (PLUGIN_BROKER_ENV, "/outer/stale/broker.sock"),
            ]);
            ExecutionEnvPolicy::new(&outer).crew_agent_subprocess_env(&[], required_env_vars)
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for LaunchHost {} }

impl_test_host! {
    impl RunLifecycle for LaunchHost {
        fn start_plugin_broker(
            &self,
            run: &PluginBrokerRun,
        ) -> Result<Option<Box<dyn PluginBrokerHandle>>, OrbitError> {
            self.broker_runs.lock().unwrap().push(run.clone());
            Ok(self
                .socket
                .clone()
                .map(|socket| Box::new(StandInBroker(socket)) as Box<dyn PluginBrokerHandle>))
        }
    }
}

impl_test_host! {
    impl Recovery for LaunchHost {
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

impl_test_host! { impl RuntimeHostProcessEnvironment for LaunchHost {} }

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
    #[cfg(not(target_os = "linux"))]
    {
        orbit_exec::macos_sandbox_test_guard(&orbit_common::Env::capture(), test)
            .then_some(ExecutorSandboxKind::MacosSandboxExec)
    }
}

/// Launch a recovery provider through the engine and return the environment
/// it started with. `socket` is the broker the host started for the run, or
/// `None` for a host whose broker did not bind. `None` is returned when the
/// host has no agent sandbox the launch could apply.
pub(super) fn engine_provider_env(
    test: &str,
    socket: Option<&Path>,
) -> Option<Vec<(String, String)>> {
    let kind = platform_sandbox(test)?;
    // Bubblewrap mounts a private tmpfs over /tmp, so the provider's record
    // lives on disk elsewhere.
    let dir = tempfile::Builder::new()
        .prefix("elaunch")
        .tempdir_in("/var/tmp")
        .unwrap();
    let root = dir.path().canonicalize().unwrap();
    let results = root.join("results");
    fs::create_dir(&results).unwrap();
    let command = root.join("codex");
    fs::write(
        &command,
        format!(
            "#!/bin/sh\n\
             env > '{results}/env'\n\
             cat > /dev/null\n\
             printf '%s\\n' '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{}},\"error\":null}}'\n",
            results = results.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&command, fs::Permissions::from_mode(0o755)).unwrap();

    let host = LaunchHost {
        command,
        worktree: root.clone(),
        sandbox: ResolvedSandbox {
            kind,
            fs_profile: ResolvedFsProfile {
                name: "recovery-launch".into(),
                read: vec!["/**".into()],
                modify: vec![format!("{}/**", results.display())],
            },
            workspace_write_scope: None,
            allow_fallback: false,
            managed_worktree: false,
            runtime_write_authority: Vec::new(),
            mask: None,
        },
        socket: socket.map(Path::to_path_buf),
        broker_runs: Mutex::new(Vec::new()),
    };
    let audit = V2AuditWriter::with_disk_sinks(
        &root.join("audit"),
        Store::open_in_memory().unwrap(),
        "ws-launch",
        "recovery-launch",
        "codex".to_string(),
        None,
    )
    .unwrap();
    let spec = ActivityV2Spec::AgentLoop(AgentLoopSpec::for_provider(
        "recovery launch".to_string(),
        Provider::Codex,
        30,
    ));
    let outcome = dispatch_v2_activity(V2DispatchInput {
        activity_name: "step_failure_recovery",
        spec: &spec,
        fs_profile: None,
        input: serde_json::json!({"prompt": "recover"}),
        audit,
        run_id: "recovery-launch",
        host: Some(&host),
    })
    .unwrap();
    assert!(outcome.success, "{outcome:?}");
    assert_eq!(
        host.broker_runs.lock().unwrap().len(),
        1,
        "the sandboxed launch starts one broker"
    );
    let recorded = fs::read_to_string(results.join("env")).unwrap();
    Some(
        recorded
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
    )
}
