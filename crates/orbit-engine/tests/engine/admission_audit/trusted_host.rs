//! Refusal of removed trusted-host execution at the CLI-runner boundary.
//!
//! Neither a legacy activity flag (with a malformed or well-formed stored
//! admission) nor a stored admission on an ordinary activity can bypass or
//! drop the host's declared sandbox.

use orbit_agent::loop_engine::audit::NullSink;
use orbit_engine::activity_job::audit_writer::V2AuditWriter;
use orbit_engine::activity_job::cli_runner::run_cli_backend;
use orbit_engine::test_support::with_bwrap_probe_unavailable;
use orbit_engine::{DispatchError, ResolvedSandbox};
use orbit_types::policy::ResolvedFsProfile;
use orbit_types::workflow::ExecutorSandboxKind;
use orbit_types::workflow::activity_job::{
    TRUSTED_HOST_ADMISSION_KEY, TrustedHostAdmission, V2AuditEventKind,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::tempdir;

use super::cli_support::{TestHost, persisted_writer, test_agent_loop_spec_for, write_executable};

fn admitted_input() -> serde_json::Value {
    let admission = TrustedHostAdmission {
        authorized_by: "hm_mac".to_string(),
        authorizer_provenance: "session".to_string(),
        caller_machine_id: Some("hm_mac".to_string()),
        authorized_at: "2026-09-06T00:00:00Z".to_string(),
        workspace_path: "/checkout".to_string(),
        cwd: "/checkout".to_string(),
    };
    serde_json::json!({
        "prompt": "why is this host slow",
        TRUSTED_HOST_ADMISSION_KEY: serde_json::to_value(admission).expect("encode admission"),
    })
}

fn echoing_provider(dir: &Path) -> (String, PathBuf) {
    let script = dir.join("codex");
    let ran = dir.join("provider-ran");
    let quoted_ran = format!(
        "'{}'",
        ran.to_str().expect("UTF-8 path").replace('\'', "'\"'\"'")
    );
    write_executable(
        &script,
        &format!(
            "#!/bin/sh\n: > {quoted_ran}\ncat > /dev/null\nprintf '%s\\n' \
             '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{\"summary\":\"ok\"}},\"error\":null}}'\n"
        ),
    );
    (script.display().to_string(), ran)
}

fn declared_bwrap_sandbox(root: &Path, allow_fallback: bool) -> ResolvedSandbox {
    ResolvedSandbox {
        kind: ExecutorSandboxKind::LinuxBwrap,
        fs_profile: ResolvedFsProfile {
            name: "implementer".to_string(),
            read: vec!["/**".to_string()],
            modify: vec![format!("{}/**", root.display())],
            skip_rustdoc_env_pages: false,
        },
        workspace_write_scope: None,
        allow_fallback,
        managed_worktree: false,
        runtime_write_authority: Vec::new(),
        mask: None,
    }
}

fn assert_removed_trusted_host_refused(job_id: &str, input: &serde_json::Value) {
    let temp = tempdir().expect("tempdir");
    let (provider, ran) = echoing_provider(temp.path());
    let host = TestHost::with_command(provider);
    let mut spec = test_agent_loop_spec_for("codex", Duration::from_secs(10));
    spec.trusted_host_execution = true;
    let audit = Arc::new(V2AuditWriter::new(
        job_id,
        "codex:gpt-5.5",
        Arc::new(NullSink),
    ));

    let error = run_cli_backend(&host, &spec, "agent_invoke", job_id, audit, input, None)
        .expect_err("removed trusted-host execution must be refused");
    match error {
        DispatchError::CliInvocationPermanent(message) => assert_eq!(
            message,
            "activity `agent_invoke` requests removed trusted host execution; use a task workflow"
        ),
        other => panic!("expected permanent CLI refusal, got {other:?}"),
    }
    assert!(
        !ran.exists(),
        "refused trusted-host dispatch must not start the provider"
    );
}

/// A malformed admission with the legacy flag is refused with the removal error.
fn a_forged_admission_value_does_not_admit_the_mode() {
    if !super::run_isolated(concat!(
        module_path!(),
        "::a_forged_admission_value_does_not_admit_the_mode"
    )) {
        return;
    }

    assert_removed_trusted_host_refused(
        "job-trusted-forged",
        &serde_json::json!({ TRUSTED_HOST_ADMISSION_KEY: true }),
    );
}

/// Even a well-formed persisted admission cannot authorize the removed flag.
fn a_stored_admission_does_not_admit_removed_trusted_host_execution() {
    if !super::run_isolated(concat!(
        module_path!(),
        "::a_stored_admission_does_not_admit_removed_trusted_host_execution"
    )) {
        return;
    }

    assert_removed_trusted_host_refused("job-trusted-admitted", &admitted_input());
}

/// A stored admission on an ordinary activity does not drop the sandbox the
/// host declares: mandatory sandboxing still refuses to fall back to bare exec,
/// and an explicitly allowed fallback still records the declared sandbox probe.
fn an_admission_alone_does_not_remove_an_ordinary_activitys_sandbox() {
    if !super::run_isolated(concat!(
        module_path!(),
        "::an_admission_alone_does_not_remove_an_ordinary_activitys_sandbox"
    )) {
        return;
    }

    let spec = test_agent_loop_spec_for("codex", Duration::from_secs(10));
    assert!(!spec.trusted_host_execution);

    // 1. With a mandatory sandbox (`allow_fallback: false`), forcing the probe
    // unavailable must fail dispatch closed rather than letting the stored
    // admission drop the sandbox and run the provider bare.
    let mandatory_dir = tempdir().expect("tempdir");
    let (mandatory_provider, mandatory_ran) = echoing_provider(mandatory_dir.path());
    let mandatory_host = TestHost::with_command(mandatory_provider)
        .with_sandbox(declared_bwrap_sandbox(mandatory_dir.path(), false));
    let mandatory_audit = Arc::new(V2AuditWriter::new(
        "job-untrusted-mandatory-sandbox",
        "codex:gpt-5.5",
        Arc::new(NullSink),
    ));

    let error = with_bwrap_probe_unavailable(|| {
        run_cli_backend(
            &mandatory_host,
            &spec,
            "agent_implement",
            "job-untrusted-mandatory-sandbox",
            mandatory_audit,
            &admitted_input(),
            None,
        )
    })
    .expect_err("a stored admission must not drop a mandatory declared sandbox");
    match error {
        DispatchError::CliInvocationPermanent(message) => {
            assert!(
                message.contains("Bubblewrap capability probe failed")
                    && message.contains("declare allow_fallback: true to permit bare exec"),
                "expected declared-sandbox refusal, got: {message}"
            );
        }
        other => panic!("expected permanent sandbox refusal, got {other:?}"),
    }
    assert!(
        !mandatory_ran.exists(),
        "provider must not run when the host's mandatory sandbox is unavailable"
    );

    // 2. When the declared sandbox explicitly permits fallback, the ordinary
    // activity still runs and its started event records the declared sandbox's
    // fallback metadata rather than an unconfigured (`None`) host sandbox.
    let fallback_dir = tempdir().expect("tempdir");
    let (fallback_provider, fallback_ran) = echoing_provider(fallback_dir.path());
    let fallback_host = TestHost::with_command(fallback_provider)
        .with_sandbox(declared_bwrap_sandbox(fallback_dir.path(), true));
    let audit = persisted_writer(
        &fallback_dir.path().join("audit"),
        "job-untrusted-with-admission",
        "codex:gpt-5.5",
    );

    let outcome = with_bwrap_probe_unavailable(|| {
        run_cli_backend(
            &fallback_host,
            &spec,
            "agent_implement",
            "job-untrusted-with-admission",
            audit.clone(),
            &admitted_input(),
            None,
        )
    })
    .expect("an ordinary activity with allow_fallback still runs");
    assert!(outcome.success);
    assert!(fallback_ran.exists());

    let events = audit.events_snapshot().expect("events snapshot");
    let (backend, probe_outcome) = events
        .iter()
        .find_map(|event| match &event.kind {
            V2AuditEventKind::CliInvocationStarted {
                sandbox_backend,
                sandbox_probe_outcome,
                ..
            } => Some((sandbox_backend.clone(), sandbox_probe_outcome.clone())),
            _ => None,
        })
        .expect("started event");
    assert_eq!(backend.as_deref(), Some("bare-fallback"));
    assert!(
        probe_outcome
            .as_deref()
            .is_some_and(|detail| detail.contains("forced unavailable by the test seam")),
        "expected declared sandbox probe outcome, got: {probe_outcome:?}"
    );
}

#[test]
fn trusted_host_authority_contracts() {
    super::run_family(
        concat!(module_path!(), "::trusted_host_authority_contracts"),
        module_path!(),
        &[
            (
                "a_forged_admission_value_does_not_admit_the_mode",
                a_forged_admission_value_does_not_admit_the_mode,
            ),
            (
                "a_stored_admission_does_not_admit_removed_trusted_host_execution",
                a_stored_admission_does_not_admit_removed_trusted_host_execution,
            ),
            (
                "an_admission_alone_does_not_remove_an_ordinary_activitys_sandbox",
                an_admission_alone_does_not_remove_an_ordinary_activitys_sandbox,
            ),
        ],
    );
}
