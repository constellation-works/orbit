//! [ORB-10711, ADR-0351] Claim-gated remote command execution.

use orbit_common::OrbitError;
use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::runtime::Run;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

use super::run_support::insert_pending_run;
use super::tool_support::{
    invalid_input_message, managed_tool_env_guard, run_tool_as_operator, test_runtime,
    unmanaged_tool_env_guard,
};

/// Acquire the workspace claim as `actor` and return its token.
fn acquire_claim(runtime: &Run, actor: &str) -> String {
    let result = run_tool_as_operator(
        runtime,
        "orbit.workspace.claim.acquire",
        json!({ "model": actor }),
    )
    .expect("acquire workspace claim");
    assert_eq!(result["acquired"], json!(true));
    result["claim_token"]
        .as_str()
        .expect("claim grant carries a token")
        .to_string()
}

fn managed_run_environment_denies_command_exec() {
    let _env = managed_tool_env_guard("jrun-test-managed-command-exec");
    let (_root, runtime, repo_root) = test_runtime();

    let error = run_tool_as_operator(
        &runtime,
        "orbit.command.exec",
        json!({
            "argv": ["echo", "hello"],
            "working_directory": repo_root.display().to_string(),
            "model": "codex",
        }),
    )
    .expect_err("a managed run must not execute remote commands");

    assert!(
        matches!(error, OrbitError::CapabilityDenied(_)),
        "{error:?}"
    );
    assert!(error.to_string().contains("managed runs cannot execute"));
}

fn auth_family_env_is_excluded_from_child_and_not_leaked_in_persisted_output() {
    // [ORB-12508] AUTHKEY / AUTHN / XAUTH / GITHUB_OAUTH must not reach
    // orbit.command.exec's child environment, and GIT_AUTHOR_* identity
    // values must still pass through. Synthetic fixtures only.
    const AUTHKEY: &str = "SEC-AUTHKEY-ORB12508-CMD";
    const AUTHN: &str = "SEC-AUTHN-ORB12508-CMD";
    const XAUTH: &str = "SEC-XAUTH-ORB12508-CMD";
    const GITHUB_OAUTH: &str = "SEC-GHOAUTH-ORB12508-CMD";
    const AUTHOR_NAME: &str = "OrbitAuthorCmdFixture";
    const AUTHOR_EMAIL: &str = "orbit-author-cmd@example.test";
    let _env = orbit_common::test_env::scoped([
        ("ORBIT_MANAGED_RUN_CONTEXT", None),
        ("ORBIT_TASK_ID", None),
        ("ORBIT_ACTIVE_TASK_ID", None),
        ("ORBIT_AGENT_NAME", None),
        ("ORBIT_AGENT_MODEL", None),
        ("ORBIT_RUN_ID", None),
        ("ORBIT_ACTIVITY_ID", None),
        ("ORBIT_STEP_INDEX", None),
        ("AUTHKEY", Some(AUTHKEY)),
        ("AUTHN", Some(AUTHN)),
        ("XAUTH", Some(XAUTH)),
        ("GITHUB_OAUTH", Some(GITHUB_OAUTH)),
        ("GIT_AUTHOR_NAME", Some(AUTHOR_NAME)),
        ("GIT_AUTHOR_EMAIL", Some(AUTHOR_EMAIL)),
    ]);
    let (_root, runtime, repo_root) = test_runtime();
    let token = acquire_claim(&runtime, "claude");

    let result = run_tool_as_operator(
        &runtime,
        "orbit.command.exec",
        json!({
            "argv": [
                "sh",
                "-c",
                "printf 'AUTHKEY=%s\\nAUTHN=%s\\nXAUTH=%s\\nGITHUB_OAUTH=%s\\nGIT_AUTHOR_NAME=%s\\nGIT_AUTHOR_EMAIL=%s\\n' \
                 \"$AUTHKEY\" \"$AUTHN\" \"$XAUTH\" \"$GITHUB_OAUTH\" \"$GIT_AUTHOR_NAME\" \"$GIT_AUTHOR_EMAIL\""
            ],
            "working_directory": repo_root.display().to_string(),
            "claim_token": token,
            "model": "claude",
        }),
    )
    .expect("claim holder executes");

    assert_eq!(
        result["success"],
        json!(true),
        "unexpected result: {result}"
    );
    let stdout = result["stdout"].as_str().expect("stdout is a string");
    for secret in [AUTHKEY, AUTHN, XAUTH, GITHUB_OAUTH] {
        assert!(
            !stdout.contains(secret),
            "synthetic credential leaked into the child environment: {stdout}"
        );
    }
    assert!(
        stdout.contains(&format!("GIT_AUTHOR_NAME={AUTHOR_NAME}")),
        "GIT_AUTHOR_NAME must reach the child: {stdout}"
    );
    assert!(
        stdout.contains(&format!("GIT_AUTHOR_EMAIL={AUTHOR_EMAIL}")),
        "GIT_AUTHOR_EMAIL must reach the child: {stdout}"
    );

    let rendered = result.to_string();
    for secret in [AUTHKEY, AUTHN, XAUTH, GITHUB_OAUTH] {
        assert!(
            !rendered.contains(secret),
            "synthetic credential leaked into command.exec diagnostic output: {rendered}"
        );
    }
    assert!(
        rendered.contains(AUTHOR_NAME),
        "author name must remain intact in diagnostic output: {rendered}"
    );

    let events =
        orbit_core::app::audit::list_audit_events(runtime.stored(), None, None, None, None, 200)
            .expect("read audit events");
    let event = events
        .iter()
        .find(|event| event.command == "command.exec")
        .expect("command execution is audited");
    let raw_record = event.arguments_json.as_deref().unwrap_or_default();
    for secret in [AUTHKEY, AUTHN, XAUTH, GITHUB_OAUTH] {
        assert!(
            !raw_record.contains(secret),
            "synthetic credential leaked into the durable audit record: {raw_record}"
        );
    }
}

fn secret_argv_reaches_child_but_is_redacted_in_the_audit_record() {
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();
    let token = acquire_claim(&runtime, "claude");
    let secret = "sk-abcdefghijklmnopqrstuvwxyz012345";

    let result = run_tool_as_operator(
        &runtime,
        "orbit.command.exec",
        json!({
            "argv": ["echo", secret],
            "working_directory": repo_root.display().to_string(),
            "claim_token": token,
            "model": "claude",
        }),
    )
    .expect("claim holder executes");

    assert!(
        result["stdout"]
            .as_str()
            .expect("stdout is a string")
            .contains(secret),
        "the raw secret must reach the controlled test child unchanged: {result}"
    );

    let events =
        orbit_core::app::audit::list_audit_events(runtime.stored(), None, None, None, None, 200)
            .expect("read audit events");
    let event = events
        .iter()
        .find(|event| event.command == "command.exec")
        .expect("command execution is audited");
    let payload: Value = event
        .arguments_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .expect("audit payload is recorded JSON");

    let argv = payload["argv"]
        .as_array()
        .expect("argv is recorded as an array");
    assert_eq!(argv[0], json!("echo"));
    assert_ne!(
        argv[1],
        json!(secret),
        "the raw secret must not be persisted in the durable audit record: {payload}"
    );
    assert!(
        argv[1]
            .as_str()
            .expect("redacted arg is a string")
            .contains("REDACTED"),
        "unexpected redacted argv value: {payload}"
    );

    let raw_record = event
        .arguments_json
        .as_deref()
        .expect("audit payload is recorded as raw JSON text");
    assert!(
        !raw_record.contains(secret),
        "the raw secret must not appear anywhere in the durable audit record: {raw_record}"
    );
}

fn exec_touch(runtime: &Run, cwd: &Path, marker: &Path) -> Result<Value, OrbitError> {
    run_tool_as_operator(
        runtime,
        "orbit.command.exec",
        json!({
            "argv": ["touch", marker.display().to_string()],
            "working_directory": cwd.display().to_string(),
            "model": "claude",
        }),
    )
}

fn assert_outside_workspace(error: OrbitError, runtime: &Run) -> String {
    let message = invalid_input_message::<Value>(Err(error));
    let checkout = runtime
        .base()
        .paths()
        .repo_root
        .canonicalize()
        .unwrap_or_else(|_| runtime.base().paths().repo_root.clone());
    assert!(
        message.contains("outside workspace"),
        "refusal must name the confinement: {message}"
    );
    assert!(
        message.contains("checkout"),
        "refusal must name the checkout: {message}"
    );
    assert!(
        message.contains(&checkout.display().to_string()),
        "refusal must name the root: {message}"
    );
    assert!(
        message.contains("working_directory"),
        "refusal must name the field: {message}"
    );
    assert!(
        message.contains("inside that checkout") && message.contains("worktrees"),
        "refusal must name the accepted form: {message}"
    );
    message
}

fn working_directory_in_a_sibling_checkout_is_refused() {
    let _env = unmanaged_tool_env_guard();
    let (root, runtime, _repo_root) = test_runtime();
    let sibling = root.path().join("sibling");
    std::fs::create_dir_all(&sibling).expect("sibling checkout");
    let marker = sibling.join("must-not-run");

    let error = exec_touch(&runtime, &sibling, &marker)
        .expect_err("a sibling workspace checkout is outside the selected checkout");
    assert_outside_workspace(error, &runtime);
    assert!(
        !marker.exists(),
        "a refused working_directory must not spawn the command"
    );
}

#[cfg(unix)]
fn working_directory_symlink_that_escapes_is_refused() {
    let _env = unmanaged_tool_env_guard();
    let (root, runtime, repo_root) = test_runtime();
    let outside = root.path().join("outside");
    std::fs::create_dir_all(&outside).expect("outside dir");
    let link = repo_root.join("escape");
    std::os::unix::fs::symlink(&outside, &link).expect("escaping symlink");
    let marker = outside.join("must-not-run");

    let error = exec_touch(&runtime, &link, &marker)
        .expect_err("a symlink resolving outside the checkout is refused");
    assert_outside_workspace(error, &runtime);
    assert!(
        !marker.exists(),
        "a refused working_directory must not spawn the command"
    );
}

/// Whether `pid` still names a process that can run (a zombie awaiting its
/// reaper does not count).
#[cfg(unix)]
fn process_is_alive(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(')')
            .and_then(|(_, tail)| tail.split_whitespace().next().map(|state| state != "Z"))
            .unwrap_or(false),
        // No procfs: fall back to a signal-0 probe.
        Err(_) => unsafe { libc::kill(pid, 0) == 0 },
    }
}

#[cfg(unix)]
fn command_past_its_timeout_is_killed_with_its_process_group() {
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();
    let token = acquire_claim(&runtime, "claude");
    let pid_file = repo_root.join("grandchild.pid");

    let started = std::time::Instant::now();
    let result = run_tool_as_operator(
        &runtime,
        "orbit.command.exec",
        json!({
            // The grandchild shares the command's process group; the shell
            // waits on it, so only a group kill ends both.
            "argv": [
                "sh",
                "-c",
                format!("sleep 600 & echo $! > '{}'; wait", pid_file.display()),
            ],
            "working_directory": repo_root.display().to_string(),
            "claim_token": token,
            "timeout_ms": 500,
            "model": "claude",
        }),
    )
    .expect("a timed-out command is a result, not a tool error");
    let elapsed = started.elapsed();

    assert_eq!(result["timed_out"], json!(true), "{result}");
    assert_eq!(result["success"], json!(false), "{result}");
    assert!(
        result["exit_code"].is_null(),
        "a killed command has no exit code: {result}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "the call must return near its 500ms bound, took {elapsed:?}"
    );

    let event = command_exec_audit_event(&runtime);
    assert_eq!(event.status.to_string(), "failure");
    assert_ne!(event.exit_code, 0, "{event:?}");
    assert!(event.duration_ms >= 400, "measured duration: {event:?}");
    let message = event
        .error_message
        .as_deref()
        .expect("timeout has a message");
    assert!(message.contains("timed out"), "{message}");

    let grandchild: i32 = std::fs::read_to_string(&pid_file)
        .expect("the command recorded its background child")
        .trim()
        .parse()
        .expect("pid");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while process_is_alive(grandchild) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        !process_is_alive(grandchild),
        "pid {grandchild} survived in the command's process group"
    );
}

/// Call a tool through the audited MCP dispatch, as an operator session,
/// so a mutating call is reserved and records its steps.
fn run_audited_as_operator(runtime: &Run, tool: &str, input: Value) -> Result<Value, OrbitError> {
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime,
        tool,
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        },
    )
    .map(|outcome| outcome.value)
}

/// The child process the newest dispatched call of `tool` recorded before
/// starting it, with its outcome and receipt. The step belongs to the
/// dispatched call, whose row is not the tool's own `command.exec` row.
fn child_process_step(
    runtime: &Run,
    tool: &str,
) -> (
    String,
    orbit_store::contract::AuditStepOutcome,
    Option<String>,
) {
    let events =
        orbit_core::app::audit::list_audit_events(runtime.stored(), None, None, None, None, 200)
            .expect("read audit events");
    let snapshot = runtime
        .stored()
        .stores()
        .host_store()
        .read()
        .expect("read the host store");
    let call = events
        .iter()
        .find(|event| event.tool_name.as_deref() == Some(tool) && event.command == "tool")
        .expect("the dispatched call is audited");
    let children: Vec<_> = snapshot
        .audit_step()
        .list(&call.execution_id)
        .expect("list the call's steps")
        .into_iter()
        .filter(|step| step.kind == "child_process")
        .collect();
    assert_eq!(children.len(), 1, "one child process: {children:?}");
    let child = children.into_iter().next().expect("one child process");
    (
        child.target.unwrap_or_default(),
        child.outcome,
        child.receipt,
    )
}

/// The newest `command.exec` audit row.
fn command_exec_audit_event(runtime: &Run) -> orbit_types::telemetry::AuditEvent {
    orbit_core::app::audit::list_audit_events(runtime.stored(), None, None, None, None, 200)
        .expect("read audit events")
        .into_iter()
        .find(|event| event.command == "command.exec")
        .expect("command execution is audited")
}

fn completed_command_audit_records_its_real_exit_code_and_duration() {
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();
    let token = acquire_claim(&runtime, "claude");

    run_tool_as_operator(
        &runtime,
        "orbit.command.exec",
        json!({
            "argv": ["sh", "-c", "sleep 0.2; exit 3"],
            "working_directory": repo_root.display().to_string(),
            "claim_token": token,
            "model": "claude",
        }),
    )
    .expect("a non-zero exit is a result");

    let event = command_exec_audit_event(&runtime);
    assert_eq!(event.status.to_string(), "success");
    assert_eq!(event.exit_code, 3);
    assert!(event.duration_ms >= 100, "measured duration: {event:?}");
    assert!(event.error_message.is_none(), "{event:?}");
}

fn spawn_failure_audit_records_failure_with_a_message() {
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();
    let token = acquire_claim(&runtime, "claude");

    run_tool_as_operator(
        &runtime,
        "orbit.command.exec",
        json!({
            "argv": ["orbit-no-such-program-for-audit"],
            "working_directory": repo_root.display().to_string(),
            "claim_token": token,
            "model": "claude",
        }),
    )
    .expect_err("a missing program fails to spawn");

    let event = command_exec_audit_event(&runtime);
    assert_eq!(event.status.to_string(), "failure");
    assert_ne!(event.exit_code, 0, "{event:?}");
    let message = event
        .error_message
        .as_deref()
        .expect("failure has a message");
    assert!(message.contains("spawn"), "{message}");
    assert!(!message.contains('\n'), "{message}");
}

/// A dispatched call's child process is a step of that call: recorded
/// before it starts and settled by its exit, a kill at the deadline or a
/// failure to start.
fn a_dispatched_calls_child_is_a_step_settled_by_its_exit() {
    use orbit_store::contract::AuditStepOutcome;

    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();
    let token = acquire_claim(&runtime, "claude");
    let exec = |argv: Value, timeout_ms: u64| {
        run_audited_as_operator(
            &runtime,
            "orbit.command.exec",
            json!({
                "argv": argv,
                "working_directory": repo_root.display().to_string(),
                "claim_token": token,
                "timeout_ms": timeout_ms,
                "model": "claude",
            }),
        )
    };

    exec(json!(["sh", "-c", "exit 3"]), 10_000).expect("a non-zero exit is a result");
    assert_eq!(
        child_process_step(&runtime, "orbit.command.exec"),
        (
            format!(
                "sh in {}",
                std::fs::canonicalize(&repo_root)
                    .expect("canonical repo root")
                    .display()
            ),
            AuditStepOutcome::Committed,
            Some("exited with code 3".to_string()),
        )
    );
    exec(json!(["sh", "-c", "sleep 30"]), 300).expect("a timed-out command is a result");
    assert_eq!(
        child_process_step(&runtime, "orbit.command.exec")
            .2
            .as_deref(),
        Some("killed at its timeout")
    );
    exec(json!(["orbit-no-such-program-for-audit"]), 10_000)
        .expect_err("a missing program fails to spawn");
    let (_, outcome, receipt) = child_process_step(&runtime, "orbit.command.exec");
    assert_eq!(outcome, AuditStepOutcome::Aborted);
    assert!(
        receipt
            .as_deref()
            .is_some_and(|receipt| receipt.starts_with("not started")),
        "{receipt:?}"
    );

    run_audited_as_operator(
        &runtime,
        "proc.spawn",
        json!({ "program": "sh", "args": ["-c", "exit 4"], "model": "claude" }),
    )
    .expect("a non-zero exit is a result");
    assert_eq!(
        child_process_step(&runtime, "proc.spawn"),
        (
            "sh".to_string(),
            AuditStepOutcome::Committed,
            Some("exited with code 4".to_string()),
        )
    );
}

fn zero_timeout_is_refused_before_the_command_runs() {
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();
    let marker = repo_root.join("must-not-run");

    let error = run_tool_as_operator(
        &runtime,
        "orbit.command.exec",
        json!({
            "argv": ["touch", marker.display().to_string()],
            "working_directory": repo_root.display().to_string(),
            "timeout_ms": 0,
            "model": "claude",
        }),
    )
    .expect_err("a zero deadline cannot be honoured");
    assert!(
        invalid_input_message::<Value>(Err(error)).contains("timeout_ms"),
        "refusal must name the field"
    );
    assert!(
        !marker.exists(),
        "a refused call must not spawn the command"
    );
}

/// Call a tool through the audited MCP dispatch, as an operator session.
fn audited_exec_refusal(runtime: &Run, input: Value) -> String {
    let error = orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime,
        "orbit.command.exec",
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        },
    )
    .expect_err("a zero deadline cannot be honoured");
    invalid_input_message::<Value>(Err(error))
}

/// The audit row a refused `orbit.command.exec` call left behind.
fn refused_exec_audit_arguments(runtime: &Run) -> String {
    let events =
        orbit_core::app::audit::list_audit_events(runtime.stored(), None, None, None, None, 200)
            .expect("read audit events");
    events
        .iter()
        .find(|event| {
            event.command == "tool" && event.tool_name.as_deref() == Some("orbit.command.exec")
        })
        .expect("the refused call is audited")
        .arguments_json
        .clone()
        .expect("an invalid-input refusal records its arguments")
}

fn invalid_input_refusal_records_redacted_arguments() {
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();
    let secret = "sk-abcdefghijklmnopqrstuvwxyz012345";

    audited_exec_refusal(
        &runtime,
        json!({
            "argv": ["echo", secret],
            "working_directory": repo_root.display().to_string(),
            "timeout_ms": 0,
            "model": "claude",
        }),
    );

    let raw = refused_exec_audit_arguments(&runtime);
    assert!(
        !raw.contains(secret),
        "the raw secret must not be persisted on a refusal row: {raw}"
    );
    let payload: Value = serde_json::from_str(&raw).expect("refusal arguments are JSON");
    assert_eq!(payload["timeout_ms"], json!(0));
    assert_eq!(payload["argv"][0], json!("echo"));
    assert!(
        payload["argv"][1]
            .as_str()
            .expect("redacted arg is a string")
            .contains("REDACTED"),
        "unexpected redacted argv value: {payload}"
    );
}

fn oversized_refusal_arguments_are_stored_as_top_level_key_names() {
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();

    audited_exec_refusal(
        &runtime,
        json!({
            "argv": ["echo", "x".repeat(8192)],
            "working_directory": repo_root.display().to_string(),
            "timeout_ms": 0,
            "model": "claude",
        }),
    );

    let raw = refused_exec_audit_arguments(&runtime);
    assert!(raw.len() <= 4096, "key names stay under the cap: {raw}");
    let mut keys: Vec<String> = serde_json::from_str(&raw).expect("key names are a JSON array");
    keys.sort();
    assert_eq!(keys, ["argv", "model", "timeout_ms", "working_directory"]);
}

fn oversized_key_name_alone_is_summarized_within_the_storage_limit() {
    // A single 4,096-byte property name needs 4,100 bytes as a one-element key
    // list, so the names cannot be stored whole. The row must still be valid
    // JSON within the limit and keep the names that fit.
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();
    let long_name = "z".repeat(4096);
    let mut input = json!({
        "argv": ["echo", "ok"],
        "working_directory": repo_root.display().to_string(),
        "timeout_ms": 0,
        "model": "claude",
    });
    input
        .as_object_mut()
        .expect("refusal input is a JSON object")
        .insert(long_name.clone(), json!(true));

    audited_exec_refusal(&runtime, input);

    let raw = refused_exec_audit_arguments(&runtime);
    assert!(
        raw.len() <= 4096,
        "the refusal summary must stay within 4096 bytes, got {} bytes",
        raw.len()
    );
    let keys: Vec<String> =
        serde_json::from_str(&raw).expect("key summary is a JSON array of strings");
    for name in ["argv", "working_directory", "timeout_ms", "model"] {
        assert!(
            keys.iter().any(|key| key == name),
            "{name} fits and must stay in the summary: {raw}"
        );
    }
    assert!(
        !raw.contains(&long_name),
        "the oversized name must not be stored whole"
    );
}

fn credential_shaped_property_name_is_redacted_on_a_refusal_row() {
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();
    let secret = "sk-abcdefghijklmnopqrstuvwxyz012345";
    let mut input = json!({
        "argv": ["echo", "ok"],
        "working_directory": repo_root.display().to_string(),
        "timeout_ms": 0,
        "model": "claude",
    });
    input
        .as_object_mut()
        .expect("refusal input is a JSON object")
        .insert(secret.to_string(), json!(true));

    audited_exec_refusal(&runtime, input);

    let raw = refused_exec_audit_arguments(&runtime);
    assert!(
        !raw.contains(secret),
        "a credential used as a property name must not be persisted: {raw}"
    );
    let payload: Value = serde_json::from_str(&raw).expect("refusal arguments are JSON");
    assert_eq!(
        payload.as_object().map(|object| object.len()),
        Some(5),
        "the redacted member must still be recorded: {payload}"
    );
}

fn credential_shaped_property_name_is_redacted_in_the_key_list_fallback() {
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();
    let secret = "sk-abcdefghijklmnopqrstuvwxyz012345";
    let mut input = json!({
        "argv": ["echo", "x".repeat(8192)],
        "working_directory": repo_root.display().to_string(),
        "timeout_ms": 0,
        "model": "claude",
    });
    input
        .as_object_mut()
        .expect("refusal input is a JSON object")
        .insert(secret.to_string(), json!(true));

    audited_exec_refusal(&runtime, input);

    let raw = refused_exec_audit_arguments(&runtime);
    assert!(
        !raw.contains(secret),
        "a credential used as a property name must not reach the key list: {raw}"
    );
    let keys: Vec<String> = serde_json::from_str(&raw).expect("key names are a JSON array");
    assert_eq!(keys.len(), 5, "every member keeps one entry: {raw}");
}

fn colliding_credential_property_names_and_literal_suffixes_are_preserved_on_refusal() {
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();
    let secrets = [
        "sk-abcdefghijklmnopqrstuvwxyz012345a",
        "sk-abcdefghijklmnopqrstuvwxyz012345b",
        "sk-abcdefghijklmnopqrstuvwxyz012345c",
    ];
    let mut input = json!({
        "argv": ["echo", "ok"],
        "working_directory": repo_root.display().to_string(),
        "timeout_ms": 0,
        "model": "claude",
    });
    let object = input
        .as_object_mut()
        .expect("refusal input is a JSON object");
    object.insert("[REDACTED_SECRET]#2".to_string(), json!("literal-two"));
    object.insert(secrets[0].to_string(), json!("first"));
    object.insert(secrets[1].to_string(), json!("second"));
    object.insert(secrets[2].to_string(), json!("third"));
    object.insert(
        "[REDACTED_SECRET]#3".to_string(),
        json!("literal-three-after"),
    );

    audited_exec_refusal(&runtime, input);

    let raw = refused_exec_audit_arguments(&runtime);
    for secret in secrets {
        assert!(
            !raw.contains(secret),
            "colliding credential property name must not be persisted: {raw}"
        );
    }
    let payload: Value = serde_json::from_str(&raw).expect("refusal arguments are JSON");
    let recorded = payload
        .as_object()
        .expect("refusal arguments are recorded as a JSON object");
    assert_eq!(
        recorded.len(),
        9,
        "every colliding and literal-suffix member must be preserved: {payload}"
    );
    assert_eq!(recorded.get("[REDACTED_SECRET]"), Some(&json!("first")));
    assert_eq!(
        recorded.get("[REDACTED_SECRET]#2"),
        Some(&json!("literal-two"))
    );
    assert_eq!(recorded.get("[REDACTED_SECRET]#3"), Some(&json!("second")));
    assert_eq!(recorded.get("[REDACTED_SECRET]#4"), Some(&json!("third")));
    assert_eq!(
        recorded.get("[REDACTED_SECRET]#3#2"),
        Some(&json!("literal-three-after"))
    );
}

#[cfg(unix)]
fn oversized_argv_reports_actionable_size_limit() {
    // [ORB-20181] E2BIG at spawn must explain the OS size limit without echoing values.
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, repo_root) = test_runtime();
    let token = acquire_claim(&runtime, "claude");
    let marker = repo_root.join("must-not-run");
    // A single 2 MiB argument exceeds Linux MAX_ARG_STRLEN (128 KiB) and macOS
    // ARG_MAX (1 MiB), so both refuse spawn with E2BIG. `touch` names an
    // existing program so the kernel reports size, not a missing program.
    let oversized = "x".repeat(2 * 1024 * 1024);
    let marker_arg = marker.display().to_string();

    let error = run_tool_as_operator(
        &runtime,
        "orbit.command.exec",
        json!({
            "argv": ["touch", marker_arg, oversized],
            "working_directory": repo_root.display().to_string(),
            "claim_token": token,
            "model": "claude",
        }),
    )
    .expect_err("oversized argv must fail at spawn");

    let message = match &error {
        OrbitError::Execution(message) => message.clone(),
        other => panic!("expected an execution failure, got {other:?}"),
    };
    assert!(
        message.contains("size limit"),
        "E2BIG must name the OS size limit: {message}"
    );
    assert!(
        message.contains("reduce") && message.contains("file") && message.contains("stdin"),
        "E2BIG must say how to reduce or move input: {message}"
    );
    assert!(
        !message.contains("touch"),
        "E2BIG must not echo the program: {message}"
    );
    assert!(
        !message.contains(&marker_arg),
        "E2BIG must not echo argument values: {message}"
    );
    assert!(
        !message.contains(&oversized[..64]),
        "E2BIG must not echo argument values: {message}"
    );
    assert!(
        !message.contains(&repo_root.display().to_string()),
        "E2BIG must not echo paths: {message}"
    );
    assert!(
        !marker.exists(),
        "a spawn refusal must not start the command"
    );
}

/// [ORB-31190] A `family:action` name on the `tool run` dispatch is refused
/// with the family call that reaches the operation. The `tool run` entry
/// point resolves through the same `resolve_tool_call` refusal as `tool show`
/// and the dotted operation name (regression of ORB-23754, which gave the
/// colon name that guidance everywhere but here).
fn tool_run_refuses_a_family_action_name_with_the_family_call() {
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, _repo_root) = test_runtime();
    let agent = || ToolSessionContext {
        effective_capabilities: BTreeSet::from([McpCapability::Agent]),
        ..ToolSessionContext::default()
    };
    let dispatch = |runtime: &Run, name: &str| {
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            runtime,
            name,
            json!({}),
            None,
            None,
            ToolEntryPoint::Cli,
            agent(),
        )
        .expect_err("a family:action name is not an executable tool")
        .to_string()
    };

    // An agent caller copying the family:action spelling gets the family call.
    for (name, family, action) in [
        ("orbit.auto_task:list", "orbit.auto_task", "list"),
        ("orbit.task.artifact:get", "orbit.task.artifact", "get"),
        // An operator-only action stays refused: the hint names the family
        // call, whose own refusal still applies below.
        ("orbit.run:observe", "orbit.run", "observe"),
    ] {
        let message = dispatch(&runtime, name);
        assert!(
            message.contains(&format!("tool not found: {name}")),
            "{name}: the refusal must name the called name: {message}"
        );
        assert!(
            message.contains(&format!("(call {family} with action \"{action}\")")),
            "{name}: the refusal must name the family call: {message}"
        );
    }
    // The dotted operation name keeps its existing guidance text.
    let message = dispatch(&runtime, "orbit.workflow.run.observe");
    assert!(
        message.contains("(call orbit.run with action \"observe\")"),
        "a dotted operation name keeps its family-call guidance: {message}"
    );

    // The refused family call behind the hint still refuses an agent caller.
    // The input is valid observable run input: the same call succeeds for an
    // operator, so only authorization can explain the agent's refusal.
    let run = insert_pending_run(&runtime, "observe-authorization");
    let observe_input = || json!({ "action": "observe", "id": run.run_id });
    let observed = run_tool_as_operator(&runtime, "orbit.run", observe_input())
        .expect("an operator observes the stored run through the family call");
    assert_eq!(observed["run_id"], json!(run.run_id), "{observed}");
    let error = orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        &runtime,
        "orbit.run",
        observe_input(),
        None,
        None,
        ToolEntryPoint::Cli,
        agent(),
    )
    .expect_err("the operator-only observe action stays refused for agents");
    assert!(
        matches!(error, OrbitError::CapabilityDenied(_)),
        "an agent's observe is a typed authorization refusal: {error:?}"
    );
    assert!(
        !error.to_string().contains("(call "),
        "the family call's own refusal carries no further hint: {error}"
    );

    // Every refused colon call is audited under the name the caller gave,
    // with a failure status: no colon name executes.
    let events =
        orbit_core::app::audit::list_audit_events(runtime.stored(), None, None, None, None, 200)
            .expect("read audit events");
    for name in [
        "orbit.auto_task:list",
        "orbit.task.artifact:get",
        "orbit.run:observe",
    ] {
        let event = events
            .iter()
            .find(|event| event.command == "tool" && event.tool_name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("the refused {name} call must be audited: {events:#?}"));
        assert_eq!(
            event.status.to_string(),
            "failure",
            "{name}: the refused call audits as a failure: {event:?}"
        );
    }
}

/// [ORB-31190] Names the family table does not know keep the generic
/// `tool not found` refusal on the `tool run` dispatch: an unknown action of
/// a known family, and an unknown family.
fn tool_run_keeps_the_generic_refusal_for_unknown_names() {
    let _env = unmanaged_tool_env_guard();
    let (_root, runtime, _repo_root) = test_runtime();
    for name in ["orbit.run:bogus", "orbit.nonexistent:list"] {
        let error =
            orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
                &runtime,
                name,
                json!({}),
                None,
                None,
                ToolEntryPoint::Cli,
                ToolSessionContext::default(),
            )
            .expect_err("an unknown tool name must be refused");
        let message = error.to_string();
        assert!(
            message.contains(&format!("tool not found: {name}; see `orbit tool list`")),
            "{name}: the refusal must stay generic: {message}"
        );
        assert!(
            !message.contains("(call "),
            "{name}: an unknown name names no family call: {message}"
        );
    }
}

fn child_env_pairs(stdout: &str) -> Vec<(String, String)> {
    stdout
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .map(|entry| match entry.split_once('=') {
            Some((name, value)) => (name.to_string(), value.to_string()),
            None => (entry.to_string(), String::new()),
        })
        .collect()
}

fn child_env_value<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn command_exec_child_receives_only_the_allowlisted_environment() {
    // [ORB-23049] The child is composed from the allowlist, not filtered by a
    // denylist. Synthetic fixtures only; assertion messages name variables,
    // never the fixture values.
    const HOME: &str = "/home/command-exec-allowlist";
    const AUTHOR_NAME: &str = "OrbitAuthorAllowlist";
    const AUTHOR_EMAIL: &str = "orbit-author-allowlist@example.test";
    const COMMITTER_NAME: &str = "OrbitCommitterAllowlist";
    const COMMITTER_EMAIL: &str = "orbit-committer-allowlist@example.test";
    let _env = orbit_common::test_env::scoped([
        ("ORBIT_MANAGED_RUN_CONTEXT", None),
        ("ORBIT_TASK_ID", None),
        ("ORBIT_ACTIVE_TASK_ID", None),
        ("ORBIT_AGENT_NAME", None),
        ("ORBIT_AGENT_MODEL", None),
        ("ORBIT_RUN_ID", None),
        ("ORBIT_ACTIVITY_ID", None),
        ("ORBIT_STEP_INDEX", None),
        ("ORBIT_OPERATOR", Some("1")),
        (
            "ORBIT_WORKSPACE_CLAIM_TOKEN",
            Some("claim-token-not-forwarded"),
        ),
        (
            "SSH_AUTH_SOCK",
            Some("/tmp/orbit-command-exec-not-a-socket"),
        ),
        ("MCP_MANAGED_SECRET", Some("managed-fixture")),
        ("DATABASE_URL", Some("postgres://svc:hunter2@db.internal")),
        ("BILLING_ENDPOINT", Some("https://billing.internal.example")),
        ("HOME", Some(HOME)),
        ("GIT_AUTHOR_NAME", Some(AUTHOR_NAME)),
        ("GIT_AUTHOR_EMAIL", Some(AUTHOR_EMAIL)),
        ("GIT_COMMITTER_NAME", Some(COMMITTER_NAME)),
        ("GIT_COMMITTER_EMAIL", Some(COMMITTER_EMAIL)),
    ]);
    let (_root, runtime, repo_root) = test_runtime();
    let token = acquire_claim(&runtime, "claude");

    let result = run_tool_as_operator(
        &runtime,
        "orbit.command.exec",
        json!({
            "argv": ["env", "-0"],
            "working_directory": repo_root.display().to_string(),
            "claim_token": token,
            "model": "claude",
        }),
    )
    .expect("claim holder executes");

    assert_eq!(
        result["success"],
        json!(true),
        "env -0 must run so the child environment can be read: {result}"
    );
    let stdout = result["stdout"].as_str().expect("stdout is a string");
    let pairs = child_env_pairs(stdout);
    let names: Vec<&str> = pairs.iter().map(|(name, _)| name.as_str()).collect();

    for absent in [
        "ORBIT_OPERATOR",
        "ORBIT_WORKSPACE_CLAIM_TOKEN",
        "SSH_AUTH_SOCK",
        "MCP_MANAGED_SECRET",
        "DATABASE_URL",
        "BILLING_ENDPOINT",
    ] {
        assert!(
            child_env_value(&pairs, absent).is_none(),
            "{absent} must not reach the command.exec child"
        );
    }
    assert!(
        names.iter().all(|name| !name.starts_with("MCP_MANAGED_")),
        "MCP_MANAGED_* must not reach the command.exec child"
    );
    assert_eq!(
        child_env_value(&pairs, "HOME"),
        Some(HOME),
        "baseline HOME must reach the command.exec child"
    );
    assert!(
        child_env_value(&pairs, "PATH").is_some(),
        "baseline PATH must reach the command.exec child"
    );
    assert_eq!(
        child_env_value(&pairs, "GIT_AUTHOR_NAME"),
        Some(AUTHOR_NAME)
    );
    assert_eq!(
        child_env_value(&pairs, "GIT_AUTHOR_EMAIL"),
        Some(AUTHOR_EMAIL)
    );
    assert_eq!(
        child_env_value(&pairs, "GIT_COMMITTER_NAME"),
        Some(COMMITTER_NAME)
    );
    assert_eq!(
        child_env_value(&pairs, "GIT_COMMITTER_EMAIL"),
        Some(COMMITTER_EMAIL)
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    managed_run_environment_denies_command_exec_scenarios,
    managed_run_environment_denies_command_exec,
    auth_family_env_is_excluded_from_child_and_not_leaked_in_persisted_output,
    secret_argv_reaches_child_but_is_redacted_in_the_audit_record,
    completed_command_audit_records_its_real_exit_code_and_duration,
    spawn_failure_audit_records_failure_with_a_message,
    a_dispatched_calls_child_is_a_step_settled_by_its_exit,
    working_directory_in_a_sibling_checkout_is_refused,
    zero_timeout_is_refused_before_the_command_runs,
    invalid_input_refusal_records_redacted_arguments,
    oversized_refusal_arguments_are_stored_as_top_level_key_names,
    oversized_key_name_alone_is_summarized_within_the_storage_limit,
    credential_shaped_property_name_is_redacted_on_a_refusal_row,
    credential_shaped_property_name_is_redacted_in_the_key_list_fallback,
    colliding_credential_property_names_and_literal_suffixes_are_preserved_on_refusal
);

crate::scenario_table!(
    command_exec_allowlist_scenarios,
    command_exec_child_receives_only_the_allowlisted_environment
);

// [ORB-31190] The `tool run` dispatch refuses `family:action` names with the
// family call; unknown names keep the generic refusal.
crate::scenario_table!(
    tool_run_family_action_name_scenarios,
    tool_run_refuses_a_family_action_name_with_the_family_call,
    tool_run_keeps_the_generic_refusal_for_unknown_names
);

#[cfg(unix)]
crate::scenario_table!(
    working_directory_symlink_that_escapes_is_refused_scenarios,
    working_directory_symlink_that_escapes_is_refused,
    command_past_its_timeout_is_killed_with_its_process_group,
    oversized_argv_reports_actionable_size_limit
);
