#![allow(missing_docs)]
// Integration fixtures exercise public behavior and unwrap setup invariants.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! Deterministic local command execution through the real v2 dispatch seam
//! [ORB-11294]. Every case here loads a `kind: Activity` asset, hands it to
//! `dispatch_v2_activity`, and asserts the dispatch outcome. The nonzero-exit
//! case also reads the audit sink and asserts the step's failure event. No
//! case calls the action directly.
//!
//! Runs under `cargo nextest run -p orbit-engine --test engine -E 'test(/^v2_local_shell::/)'`.

use orbit_agent::loop_engine::InMemorySink;
use orbit_engine::RuntimeHostRunSettings;
use orbit_engine::activity_job::load_activity_asset;
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{
    DispatchError, DispatchOutcome, ResolvedShellExecutor, V2AuditWriter, V2DispatchInput,
    V2SqliteSink, dispatch_v2_activity,
};
use orbit_types::workflow::activity_job::{V2AuditEvent, V2AuditEventKind};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct AuditedDispatch {
    result: Result<DispatchOutcome, DispatchError>,
    events: Vec<V2AuditEvent>,
}

struct ShellHost {
    root: PathBuf,
    sandbox: Option<orbit_engine::ResolvedSandbox>,
    observed: std::sync::Mutex<Vec<(String, Option<String>)>>,
}

impl ShellHost {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            sandbox: None,
            observed: std::sync::Mutex::new(Vec::new()),
        }
    }

    #[cfg(target_os = "linux")]
    fn with_sandbox(mut self, sandbox: orbit_engine::ResolvedSandbox) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    fn observed_executor(&self) -> Option<String> {
        self.observed
            .lock()
            .expect("lock")
            .first()
            .map(|(executor, _)| executor.clone())
    }

    fn observed_fs_profile(&self) -> Option<String> {
        self.observed
            .lock()
            .expect("lock")
            .first()
            .and_then(|(_, profile)| profile.clone())
    }
}

impl_test_host! {
    impl Dispatch for ShellHost {
        fn resolve_local_shell_executor(
            &self,
            _executor: &str,
        ) -> Result<ResolvedShellExecutor, DispatchError> {
            Ok(ResolvedShellExecutor::default())
        }

        fn resolve_executor_sandbox(
            &self,
            provider: &str,
            fs_profile: Option<&str>,
            _subprocess_cwd: Option<&Path>,
        ) -> Result<Option<orbit_engine::ResolvedSandbox>, DispatchError> {
            self.observed
                .lock()
                .expect("lock")
                .push((provider.to_string(), fs_profile.map(ToOwned::to_owned)));
            Ok(self.sandbox.clone())
        }
    }
}

impl_test_host! {
    impl HostEnvironment for ShellHost {
        fn agent_subprocess_environment(
            &self,
            _required_env_vars: &[&str],
        ) -> Vec<(String, String)> {
            vec![
                (
                    "PATH".to_string(),
                    std::env::var("PATH").unwrap_or_default(),
                ),
                ("ORBIT_BASELINE".to_string(), "from-policy".to_string()),
            ]
        }
    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for ShellHost {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            std::sync::Arc::new(orbit_engine::RunSettings {
                execution: orbit_engine::ExecutionSettings::resolve(&orbit_common::Env::capture()),
                orbit_registry_root: Some("/authoritative/registry".to_string()),
                orbit_workspace_selector: Some("ws_owner".to_string()),
                repo_root: Some(self.root.to_string_lossy().into_owned()),
                ..orbit_engine::RunSettings::default()
            })
        }
    }
}

impl_test_host! { impl RunLifecycle for ShellHost {} }

impl_test_host! { impl Recovery for ShellHost {} }

impl_test_host! { impl ReviewGate for ShellHost {} }

fn a_nonzero_exit_fails_the_activity_and_is_audited() {
    let repo = tempfile::tempdir().expect("tempdir");
    let host = ShellHost::new(repo.path());

    let audited = dispatch_with_audit(
        &shell_activity(json!({ "shell": "/bin/sh", "script": "echo command-failed; exit 9" })),
        json!({}),
        &host,
    );
    let error = audited.result.expect_err("nonzero exit fails the activity");

    match &error {
        DispatchError::LocalShellFailed { output, message } => {
            assert_eq!(output["exit_code"], 9);
            assert_eq!(output["log_tail"], "command-failed\n");
            assert!(
                output.get("stdout").is_none(),
                "failed diagnostics retain only the bounded summary"
            );
            assert!(message.contains("exited with status 9"), "{message}");
        }
        other => panic!("unexpected dispatch error: {other:?}"),
    }

    let finished: Vec<&V2AuditEvent> = audited
        .events
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                V2AuditEventKind::ActivityFinished { activity_name, .. }
                    if activity_name == "local_shell_case"
            )
        })
        .collect();
    assert_eq!(
        finished.len(),
        1,
        "the audit sink must record exactly one finished event for the failed step: {:?}",
        audited
            .events
            .iter()
            .map(|event| event.envelope.event_type.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        matches!(
            &finished[0].kind,
            V2AuditEventKind::ActivityFinished { outcome, .. } if outcome == "error"
        ),
        "removing the failure audit event must fail this test: {:?}",
        finished[0]
    );
    assert_eq!(finished[0].envelope.event_type, "activity.finished");
    assert_eq!(finished[0].envelope.run_id, "jrun-local-shell");
}

fn a_missing_executable_fails_the_activity() {
    let repo = tempfile::tempdir().expect("tempdir");
    let host = ShellHost::new(repo.path());

    let error = dispatch(
        &shell_activity(json!({ "command": "/nonexistent/orbit-local-shell-probe" })),
        json!({}),
        &host,
    )
    .expect_err("missing executable fails the activity");

    assert!(
        error.to_string().contains("orbit-local-shell-probe"),
        "{error}"
    );
}

fn a_timed_out_step_is_terminated_and_reported() {
    let repo = tempfile::tempdir().expect("tempdir");
    let host = ShellHost::new(repo.path());
    let started = std::time::Instant::now();

    let outcome = dispatch(
        &shell_activity(json!({
            "shell": "/bin/sh",
            "script": "sleep 30",
            "timeout_ms": 400,
            "allow_nonzero_exit": true,
        })),
        json!({}),
        &host,
    )
    .expect("dispatch returns an outcome");

    assert_eq!(outcome.output["timed_out"], json!(true));
    assert_eq!(outcome.output["success"], json!(false));
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
}

/// The dispatcher injects `run_id` and the step id into deterministic input.
/// Neither may become part of the child's argv.
fn dispatch_input_never_reaches_argv() {
    let repo = tempfile::tempdir().expect("tempdir");
    let host = ShellHost::new(repo.path());

    let outcome = dispatch(
        &shell_activity(json!({ "command": "/bin/echo", "args": ["configured"] })),
        json!({ "command": "/bin/sh", "args": ["-c", "echo injected"] }),
        &host,
    )
    .expect("dispatch succeeds");

    assert_eq!(outcome.output["argv"], json!(["/bin/echo", "configured"]));
    assert_eq!(outcome.output["stdout"], json!("configured\n"));
}

/// The activity's `fsProfile` travels to sandbox resolution, so a shell step is
/// scoped by the same filesystem policy as the activity that declared it.
fn the_activity_fs_profile_reaches_sandbox_resolution() {
    let repo = tempfile::tempdir().expect("tempdir");
    let host = ShellHost::new(repo.path());

    // `true` lives in /usr/bin on every supported host; /bin/true exists only
    // where /bin is a link to /usr/bin, which macOS is not.
    let yaml = shell_activity_with_profile(json!({ "command": "/usr/bin/true" }), Some("reviewer"));
    let _outcome = dispatch(&yaml, json!({}), &host).expect("dispatch succeeds");

    assert_eq!(
        host.observed_fs_profile().as_deref(),
        Some("reviewer"),
        "sandbox resolution must see the activity's fsProfile"
    );
    assert_eq!(host.observed_executor().as_deref(), Some("local-shell"));
}

/// A shell step is not an agent: its environment is the host's policy
/// baseline plus the step's explicit `env` entries. Nothing ambient reaches it,
/// and neither does the Orbit registry or workspace identity the host carries,
/// so a nested `orbit` call cannot inherit the run's authority the way a
/// dispatched CLI agent deliberately does.
fn a_shell_step_gets_only_the_policy_baseline_and_its_explicit_env() {
    let repo = tempfile::tempdir().expect("tempdir");
    let host = ShellHost::new(repo.path());
    assert!(host.run_settings().orbit_registry_root.is_some());
    assert!(host.run_settings().orbit_workspace_selector.is_some());
    assert!(
        std::env::var_os("CARGO_MANIFEST_DIR").is_some(),
        "the probe needs an ambient variable cargo exports to test processes"
    );

    let outcome = dispatch(
        &shell_activity(json!({
            "shell": "/bin/sh",
            "script": "echo \"$ORBIT_BASELINE|$ORBIT_EXPLICIT|[$CARGO_MANIFEST_DIR][$ORBIT_REGISTRY_ROOT][$ORBIT_WORKSPACE]\"",
            "env": { "ORBIT_EXPLICIT": "from-config" },
        })),
        json!({}),
        &host,
    )
    .expect("dispatch succeeds");

    assert_eq!(
        outcome.output["stdout"],
        json!("from-policy|from-config|[][][]\n")
    );
}

#[cfg(target_os = "linux")]
fn with_managed_linux_bwrap(body: impl FnOnce()) {
    if orbit_exec::probe_bwrap().available {
        body();
    } else {
        orbit_engine::test_support::with_post_run_guard_without_user_namespace(body);
    }
}

/// A managed Linux worktree permits non-subtree `denyModify` patterns (such as
/// `**/.env`) because Bubblewrap compilation takes a post-run guard. A
/// `local_shell` step creating a newly matching path must fail even on a zero
/// exit or with `allow_nonzero_exit: true`, while allowed writes succeed.
#[cfg(target_os = "linux")]
fn managed_linux_post_run_guard_rejects_new_deny_modify_match() {
    with_managed_linux_bwrap(|| {
        let repo = tempfile::tempdir().expect("tempdir");
        let workspace = repo.path().canonicalize().expect("canonical workspace");
        let sandbox = orbit_engine::ResolvedSandbox {
            kind: orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap,
            fs_profile: orbit_types::policy::ResolvedFsProfile {
                name: "implementer".to_string(),
                read: vec!["/**".to_string()],
                modify: vec![
                    format!("{}/**", workspace.display()),
                    format!("!{}/**/.env", workspace.display()),
                ],
                skip_rustdoc_env_pages: false,
            },
            workspace_write_scope: None,
            allow_fallback: false,
            managed_worktree: true,
            runtime_write_authority: Vec::new(),
            mask: None,
        };
        let host = ShellHost::new(&workspace).with_sandbox(sandbox);

        let allowed = dispatch(
            &shell_activity(json!({ "shell": "/bin/sh", "script": "printf ok > allowed.txt" })),
            json!({}),
            &host,
        )
        .expect("allowed write in managed worktree succeeds");
        assert_eq!(allowed.output["success"], json!(true));
        assert!(workspace.join("allowed.txt").is_file());

        let audited = dispatch_with_audit(
            &shell_activity(json!({ "shell": "/bin/sh", "script": "printf secret > .env" })),
            json!({}),
            &host,
        );
        let error = audited
            .result
            .expect_err("new denyModify match must fail local_shell");
        match &error {
            DispatchError::DeterministicActionFailed { action, message } => {
                assert_eq!(action, "local_shell");
                assert!(
                    message.contains("denyModify"),
                    "guard failure must name denyModify: {message}"
                );
            }
            other => panic!("unexpected dispatch error: {other:?}"),
        }
        let finished: Vec<&V2AuditEvent> = audited
            .events
            .iter()
            .filter(|event| {
                matches!(
                    &event.kind,
                    V2AuditEventKind::ActivityFinished { activity_name, .. }
                        if activity_name == "local_shell_case"
                )
            })
            .collect();
        assert_eq!(finished.len(), 1);
        assert!(
            matches!(
                &finished[0].kind,
                V2AuditEventKind::ActivityFinished { outcome, .. } if outcome == "error"
            ),
            "guard rejection must be audited as error: {:?}",
            finished[0]
        );

        let bypassed = dispatch(
            &shell_activity(json!({
                "shell": "/bin/sh",
                "script": "mkdir -p nested && printf secret > nested/.env; exit 1",
                "allow_nonzero_exit": true,
            })),
            json!({}),
            &host,
        )
        .expect_err("allow_nonzero_exit must not mask a denyModify post-run guard failure");
        assert!(
            bypassed.to_string().contains("denyModify"),
            "guard failure must name denyModify: {bypassed}"
        );
    });
}

fn dispatch(yaml: &str, input: Value, host: &ShellHost) -> Result<DispatchOutcome, DispatchError> {
    dispatch_with_audit(yaml, input, host).result
}

fn dispatch_with_audit(yaml: &str, input: Value, host: &ShellHost) -> AuditedDispatch {
    let asset = load_activity_asset(yaml).expect("activity asset loads");
    let audit_root = tempfile::tempdir().expect("tempdir");
    let blob_dir = audit_root.path().join("blobs");
    std::fs::create_dir_all(&blob_dir).expect("create blob dir");
    let sink = Arc::new(InMemorySink::new(blob_dir));
    let envelope = Arc::new(V2SqliteSink::for_audit_root(
        orbit_store::Store::open_in_memory().expect("audit store"),
        "ws_local_shell",
        "jrun-local-shell",
        audit_root.path(),
    ));
    let writer =
        Arc::new(V2AuditWriter::new("jrun-local-shell", "test", sink).with_envelope_sink(envelope));
    let result = dispatch_v2_activity(V2DispatchInput {
        activity_name: &asset.name,
        spec: &asset.spec.spec,
        fs_profile: asset.spec.fs_profile.as_deref(),
        input,
        audit: writer.clone(),
        run_id: "jrun-local-shell",
        host: Some(host),
    });
    let events = writer
        .events_snapshot()
        .expect("the audit sink persists the step envelope");
    AuditedDispatch { result, events }
}

fn shell_activity(config: Value) -> String {
    shell_activity_with_profile(config, None)
}

fn shell_activity_with_profile(config: Value, fs_profile: Option<&str>) -> String {
    let asset = json!({
        "schemaVersion": 2,
        "kind": "Activity",
        "metadata": { "name": "local_shell_case" },
        "spec": {
            "type": "deterministic",
            "description": "local_shell integration case",
            "fsProfile": fs_profile,
            "action": "local_shell",
            "config": config,
        }
    });
    serde_json::to_string(&asset).expect("serialize activity asset")
}

/// [ORB-45195] A misspelled key is refused by name. Without the check the
/// step would run `/bin/echo` with the default timeout and exit status.
fn an_unsupported_config_key_is_refused_by_name() {
    let repo = tempfile::tempdir().expect("tempdir");
    let host = ShellHost::new(repo.path());

    let error = dispatch(
        &shell_activity(json!({ "command": "/bin/echo", "timeout": 100 })),
        json!({}),
        &host,
    )
    .expect_err("an unsupported config key refuses the activity");

    assert!(error.to_string().contains("config.timeout"), "{error}");
    assert!(
        error.to_string().contains("timeout_ms"),
        "the refusal lists the supported keys: {error}"
    );
}

/// [ORB-45195] A config that is not an object names no program, so it is
/// refused rather than read as an empty config that falls back to defaults.
fn a_non_object_config_is_refused() {
    let repo = tempfile::tempdir().expect("tempdir");
    let host = ShellHost::new(repo.path());

    let error = dispatch(
        &shell_activity(json!("/bin/echo configured")),
        json!({}),
        &host,
    )
    .expect_err("a non-object config refuses the activity");

    assert!(
        error
            .to_string()
            .contains("local_shell config must be an object"),
        "{error}"
    );
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn shell_dispatch_contracts_1() {
    crate::git_fixture::isolated(module_path!(), "shell_dispatch_contracts_1", || {
        crate::git_fixture::run_scenarios(&[
            (
                "a_nonzero_exit_fails_the_activity_and_is_audited",
                a_nonzero_exit_fails_the_activity_and_is_audited,
            ),
            (
                "a_missing_executable_fails_the_activity",
                a_missing_executable_fails_the_activity,
            ),
            (
                "a_timed_out_step_is_terminated_and_reported",
                a_timed_out_step_is_terminated_and_reported,
            ),
            (
                "an_unsupported_config_key_is_refused_by_name",
                an_unsupported_config_key_is_refused_by_name,
            ),
            (
                "a_non_object_config_is_refused",
                a_non_object_config_is_refused,
            ),
        ]);
    });
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn shell_dispatch_contracts_2() {
    crate::git_fixture::isolated(module_path!(), "shell_dispatch_contracts_2", || {
        crate::git_fixture::run_scenarios(&[
            (
                "dispatch_input_never_reaches_argv",
                dispatch_input_never_reaches_argv,
            ),
            (
                "the_activity_fs_profile_reaches_sandbox_resolution",
                the_activity_fs_profile_reaches_sandbox_resolution,
            ),
            (
                "a_shell_step_gets_only_the_policy_baseline_and_its_explicit_env",
                a_shell_step_gets_only_the_policy_baseline_and_its_explicit_env,
            ),
            #[cfg(target_os = "linux")]
            (
                "managed_linux_post_run_guard_rejects_new_deny_modify_match",
                managed_linux_post_run_guard_rejects_new_deny_modify_match,
            ),
        ]);
    });
}
