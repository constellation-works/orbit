//! Source-path confinement and review-report validation for
//! `orbit.task.artifact.put`.

use orbit_common::OrbitError;
use orbit_tools::{OrbitBuiltinAction, OrbitTaskScope, OrbitToolHost, ToolContext, ToolRegistry};
use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct RecordingHost {
    calls: Arc<Mutex<usize>>,
}

impl OrbitToolHost for RecordingHost {
    fn execute(
        &self,
        _action: OrbitBuiltinAction,
        _input: serde_json::Value,
        _agent: Option<String>,
        _model: Option<String>,
        _reservation_owner: Option<orbit_tools::ReservationOwnerContext>,
    ) -> Result<serde_json::Value, OrbitError> {
        *self.calls.lock().expect("record call") += 1;
        Ok(json!({ "ok": true }))
    }

    fn task_scope(&self) -> OrbitTaskScope {
        OrbitTaskScope::default()
    }
}

fn assert_invalid_input(error: OrbitError) {
    assert!(
        matches!(error, OrbitError::InvalidInput(_)),
        "expected invalid_input, got {error}"
    );
}

#[test]
fn remote_agent_session_cannot_attach_a_host_secret_outside_the_workspace() {
    let workspace = tempfile::tempdir().expect("workspace");
    let orbit_home = tempfile::tempdir().expect("orbit home");
    let ssh_dir = orbit_home.path().join(".ssh");
    std::fs::create_dir_all(&ssh_dir).expect("ssh dir");
    let secret = ssh_dir.join("id_ed25519");
    std::fs::write(&secret, "PRIVATE KEY\n").expect("write host secret");

    let host = RecordingHost::default();
    let ctx = ToolContext {
        cwd: Some(workspace.path().to_string_lossy().into_owned()),
        workspace_root: Some(workspace.path().to_path_buf()),
        session_context: ToolSessionContext {
            transport: Some(McpTransport::SshMcp),
            effective_capabilities: BTreeSet::from([McpCapability::Agent]),
            caller_machine_id: Some("hm_caller".to_string()),
            ..ToolSessionContext::default()
        },
        orbit_host: Some(Arc::new(host.clone())),
        ..ToolContext::default()
    };

    let error = registry()
        .execute(
            "orbit.task.artifact.put",
            &ctx,
            json!({
                "id": "ORB-00001",
                "source_path": secret,
                "path": "id_ed25519",
                "model": "codex"
            }),
        )
        .expect_err("remote agent must not attach host secrets outside the workspace");

    assert_invalid_input(error);
    assert_eq!(*host.calls.lock().expect("host call"), 0);
}

#[cfg(unix)]
#[test]
fn remote_artifact_put_rejects_outside_symlink_after_cancelled_missing_parent() {
    let root = tempfile::tempdir().expect("temp root");
    let workspace = root.path().join("workspace");
    let outside = root.path().join("outside");
    std::fs::create_dir_all(&workspace).expect("workspace");
    std::fs::create_dir_all(&outside).expect("outside");
    let secret = outside.join("secret");
    std::fs::write(&secret, "PRIVATE KEY\n").expect("write outside secret");

    let escape_link = workspace.join("link");
    std::os::unix::fs::symlink(&outside, &escape_link).expect("outside symlink");
    let escaped_absolute = workspace.join("nonexistent/../link/secret");

    // Direct remote materialization path (runs without a policy engine and
    // depends solely on `confine_source_path` -> `resolve_symlinks`).
    let direct_error = orbit_tools::prepare_remote_task_artifact_put(
        json!({
            "id": "ORB-00001",
            "source_path": escaped_absolute,
            "path": "secret"
        }),
        Some(&workspace),
        Some(&workspace),
        Some(McpTransport::SshMcp),
    )
    .expect_err("prepare_remote_task_artifact_put must reject symlink after missing/..");
    assert!(
        direct_error.to_string().contains("outside workspace_root"),
        "expected workspace confinement error, got {direct_error}"
    );
    assert_invalid_input(direct_error);

    let relative_error = orbit_tools::prepare_remote_task_artifact_put(
        json!({
            "id": "ORB-00001",
            "source_path": "nonexistent/../link/secret",
            "path": "secret"
        }),
        Some(&workspace),
        Some(&workspace),
        Some(McpTransport::SshMcp),
    )
    .expect_err("relative missing/.. traversal through outside symlink must be rejected");
    assert!(
        relative_error
            .to_string()
            .contains("outside workspace_root"),
        "expected workspace confinement error, got {relative_error}"
    );
    assert_invalid_input(relative_error);

    let host = RecordingHost::default();
    let ctx = ToolContext {
        cwd: Some(workspace.to_string_lossy().into_owned()),
        workspace_root: Some(workspace.clone()),
        session_context: ToolSessionContext {
            transport: Some(McpTransport::SshMcp),
            effective_capabilities: BTreeSet::from([McpCapability::Agent]),
            caller_machine_id: Some("hm_caller".to_string()),
            ..ToolSessionContext::default()
        },
        orbit_host: Some(Arc::new(host.clone())),
        ..ToolContext::default()
    };
    let registry_error = registry()
        .execute(
            "orbit.task.artifact.put",
            &ctx,
            json!({
                "id": "ORB-00001",
                "source_path": escaped_absolute,
                "path": "secret",
                "model": "codex"
            }),
        )
        .expect_err("artifact.put builtin must reject symlink after missing/..");
    assert_invalid_input(registry_error);
    assert_eq!(*host.calls.lock().expect("host call"), 0);
}

#[test]
fn a_review_report_is_validated_on_attach_naming_the_mismatched_field() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = RecordingHost::default();
    let ctx = ToolContext {
        cwd: Some(workspace.path().to_string_lossy().into_owned()),
        workspace_root: Some(workspace.path().to_path_buf()),
        orbit_host: Some(Arc::new(host.clone())),
        ..ToolContext::default()
    };
    let source = workspace.path().join("report.json");
    let put = |report: serde_json::Value| {
        std::fs::write(&source, report.to_string()).expect("write report");
        registry().execute(
            "orbit.task.artifact.put",
            &ctx,
            json!({"id": "ORB-00001", "source_path": source, "path": "review-report.json"}),
        )
    };

    let error = put(json!({
        "schema_version": 1,
        "attempt_id": "rvw-1",
        "verdict": "looks_good",
        "summary": "",
    }))
    .expect_err("an unknown verdict is refused");
    assert!(error.to_string().contains("verdict"), "{error}");
    assert_invalid_input(error);
    assert_eq!(*host.calls.lock().expect("host call"), 0);

    put(json!({
        "attempt_id": "rvw-1",
        "verdict": "Passed Without Repairs",
        "summary": "Clean.",
        "findings": null,
        "validation": [{"command": "make ci-fast", "outcome": "pass"}],
    }))
    .expect("benign drift attaches");
    assert_eq!(*host.calls.lock().expect("host call"), 1);
}

#[test]
fn a_negative_control_that_passed_is_refused_on_attach_naming_its_record() {
    let workspace = tempfile::tempdir().expect("workspace");
    let host = RecordingHost::default();
    let ctx = ToolContext {
        cwd: Some(workspace.path().to_string_lossy().into_owned()),
        workspace_root: Some(workspace.path().to_path_buf()),
        orbit_host: Some(Arc::new(host.clone())),
        ..ToolContext::default()
    };
    let source = workspace.path().join("report.json");
    let put = |outcome: &str| {
        let report = json!({
            "schema_version": 1,
            "attempt_id": "rvw-1",
            "verdict": "accept",
            "summary": "Clean.",
            "validation": [{
                "command": "cargo test guard",
                "outcome": outcome,
                "role": "expected_failure",
                "control": "counterfactual",
                "sources": ["tests/guard.rs"],
                "note": "the control exited 101",
            }],
        });
        std::fs::write(&source, report.to_string()).expect("write report");
        registry().execute(
            "orbit.task.artifact.put",
            &ctx,
            json!({"id": "ORB-00001", "source_path": source, "path": "review-report.json"}),
        )
    };

    let error = put("passed").expect_err("an expected_failure record that passed is refused");
    let message = error.to_string();
    assert!(
        message.contains("validation[0]") && message.contains("cargo test guard"),
        "{message}"
    );
    assert_invalid_input(error);
    assert_eq!(*host.calls.lock().expect("host call"), 0);

    put("failed").expect("a negative control that failed attaches");
    assert_eq!(*host.calls.lock().expect("host call"), 1);
}

fn registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    registry
}
