use orbit_common::process::build_budget::BuildBudgetWaits;
use orbit_common::security::redaction::PatternRedactor;
use orbit_types::workflow::activity_job::{AgentLoopSpec, Provider};
use serde_json::json;
use std::time::Duration;

use crate::activity_job::V2AuditWriter;
use crate::activity_job::cli_runner::orchestrator::completion::{
    ProviderExit, print_budget_exhausted, project_completion,
};
use crate::activity_job::cli_runner::supervisor::CapturedOutput;
use crate::activity_job::cli_runner::tests::test_support::TestHost;

pub(super) fn project(stalled: bool, timed_out: bool) -> crate::DispatchOutcome {
    project_stdout("fixture", b"", false, stalled, timed_out)
}

pub(super) fn project_stdout(
    provider: &str,
    stdout: &[u8],
    exit_success: bool,
    stalled: bool,
    timed_out: bool,
) -> crate::DispatchOutcome {
    project_provider_output(provider, stdout, b"", exit_success, stalled, timed_out)
}

pub(super) fn project_provider_output(
    provider: &str,
    stdout: &[u8],
    stderr: &[u8],
    exit_success: bool,
    stalled: bool,
    timed_out: bool,
) -> crate::DispatchOutcome {
    project_provider_model_output(
        provider,
        None,
        stdout,
        stderr,
        exit_success,
        stalled,
        timed_out,
    )
}

/// [`project_provider_output`] for a run that named its model, which a
/// provider's model-access refusal is judged against.
pub(super) fn project_provider_model_output(
    provider: &str,
    model: Option<&str>,
    stdout: &[u8],
    stderr: &[u8],
    exit_success: bool,
    stalled: bool,
    timed_out: bool,
) -> crate::DispatchOutcome {
    let spec: AgentLoopSpec = serde_json::from_value(json!({})).expect("empty agent spec");
    let host = TestHost::default();
    let input = json!({});
    let redaction = PatternRedactor::http_default();
    let audit = V2AuditWriter::new(
        "run",
        "fixture",
        std::sync::Arc::new(orbit_agent::loop_engine::audit::NullSink),
    );
    project_completion(ProviderExit {
        audit: &audit,
        started_at: chrono::Utc::now(),
        finished_at: chrono::Utc::now(),
        host: &host,
        spec: &spec,
        input: &input,
        run_id: "run",
        provider: provider.to_string(),
        provider_enum: Provider::parse(provider).unwrap_or(Provider::Ollama),
        model: model.map(str::to_string),
        agent_execution_id: None,
        task_ids: &[],
        worktree_boundary: None,
        sandbox: None,
        subprocess_cwd: None,
        redaction: &redaction,
        timeout_seconds: 300,
        argv_redacted: Vec::new(),
        stdin_blob_ref: "stdin".to_string(),
        stdout_blob_ref: "stdout".to_string(),
        stderr_blob_ref: "stderr".to_string(),
        stdout: CapturedOutput::from_bytes(stdout),
        stderr: CapturedOutput::from_bytes(stderr),
        exit_code: Some(if exit_success { 0 } else { 1 }),
        duration: Duration::from_millis(700),
        timed_out,
        stalled,
        stall_window: Duration::from_secs(30),
        print_timeout: None,
        usage_context: Default::default(),
        build_budget_waits: BuildBudgetWaits::default(),
    })
    .expect("project a provider exit")
}

// Combinatorial budget/exit/envelope logic: exact hour-long boundaries cannot
// be exercised economically by a real provider process. [ORB-15206]
#[test]
fn only_a_clean_exit_without_an_envelope_at_the_injected_budget_is_a_timeout() {
    let mut argv = Vec::new();
    let budget = orbit_agent::apply_antigravity_print_timeout(
        Provider::Antigravity,
        &mut argv,
        Duration::from_secs(3600),
    );
    assert_eq!(budget, Some(Duration::from_secs(3570)));
    for (exit_success, missing, budget, elapsed_ms, expected) in [
        (true, true, budget, 3_569_999, false),
        (true, true, budget, 3_570_000, true),
        (true, true, budget, 3_570_001, true),
        (true, false, budget, 3_570_000, false),
        (false, true, budget, 3_570_000, false),
        (true, true, None, 3_570_000, false),
    ] {
        assert_eq!(
            print_budget_exhausted(
                exit_success,
                missing,
                budget,
                Duration::from_millis(elapsed_ms),
            ),
            expected,
            "ORB-15206: exit_success={exit_success}, missing={missing}, budget={budget:?}, elapsed={elapsed_ms}ms",
        );
    }
}
