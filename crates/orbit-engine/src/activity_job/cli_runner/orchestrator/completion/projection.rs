//! Completion contracts, invocation telemetry and output projection.

use orbit_agent::{
    ParsedStdout, antigravity_terminal_error_diagnostic, antigravity_terminal_rejects_model,
    assign_recorded_tool_calls, latest_assistant_message, muse_terminal_rejects_model,
    normalize_cli_stdout, project_cli_response, provider_long_prompt_requests,
};
use orbit_common::security::redaction::redact_all_json;
use orbit_types::workflow::activity_job::Provider;
use orbit_types::workflow::{
    LEGACY_MUSE_MODEL_ACCESS_OUTPUT_KEY, PROVIDER_MODEL_ACCESS_OUTPUT_KEY, ProviderModelAccess,
};
use serde_json::Value;

use super::ProviderExit;
use super::observation::{EnvelopeFacts, ProviderTerminal};
use super::{decision, failure};
use crate::activity_job::cli_runner::envelope::{
    parse_cli_invocation_trace_from, parse_cli_response_result_from,
};
use crate::activity_job::cli_runner::orchestrator::limit::{record_limit, record_usage_windows};
use crate::activity_job::cli_runner::orchestrator::{continuation, response_correction};
use crate::activity_job::cli_runner::response_diagnostics::bounded_diagnostic;
use crate::activity_job::cli_runner::spawn_diagnostics::linux_bwrap_failed_write_diagnostic;
use crate::activity_job::cli_runner::stdout_preview::{
    BoundedMessage, FINAL_MESSAGE_LIMIT_BYTES, STDOUT_TEXT_PREVIEW_LIMIT_BYTES, StdoutTextPreview,
    bounded_assistant_message, stdout_text_preview,
};
use crate::activity_job::dispatcher::{DispatchError, DispatchInvocationTrace, DispatchOutcome};
use crate::context::dispatch_contract::DECLARED_FAILURE_EVIDENCE_KEY;
use crate::context::{HostEnvironment, Recovery, ReviewGate, RunLifecycle};

/// Names this projection writes into step output.
///
/// An agent `result` cannot set one of these or have it listed in
/// `response_result_fields`. The drop below and every write share this slice,
/// so a new Orbit key cannot be offered as the agent's answer.
const ORBIT_OWNED_STEP_OUTPUT_KEYS: &[&str] = &[
    DECLARED_FAILURE_EVIDENCE_KEY,
    PROVIDER_MODEL_ACCESS_OUTPUT_KEY,
    // Still read from older records, so an agent must not write it.
    LEGACY_MUSE_MODEL_ACCESS_OUTPUT_KEY,
    "build_budget_waits",
    "timed_out",
    "stalled",
    continuation::REQUEST_OUTPUT_KEY,
    response_correction::REQUEST_OUTPUT_KEY,
    "print_timeout_ms",
    "effective_deadline_ms",
    "response_result_fields",
    "final_message",
    "final_message_truncated",
    "final_message_bytes",
    "provider",
    "argv_redacted",
    "stdin_blob_ref",
    "stdout_blob_ref",
    "stderr_blob_ref",
    "exit_code",
    "duration_ms",
    "response_envelope_required",
    "response_envelope_valid",
    "response_envelope_status",
    "response_envelope_error",
    "completion_envelope_required",
    "completion_envelope_satisfied",
    "completion_envelope_error",
    "sandbox_write_diagnostic",
    "stdout_text",
    "stdout_text_truncated",
    "stdout_text_original_bytes",
    "stdout_text_preview_bytes",
    "stdout_text_preview_limit_bytes",
    "stdout_text_captured_bytes",
    "stdout_capture_truncated",
    "stdout_capture_limit_bytes",
    "stderr_original_bytes",
    "stderr_captured_bytes",
    "stderr_capture_truncated",
    "stderr_capture_limit_bytes",
];

/// [ORB-23898] The terminal assistant message of a truncated capture, when the
/// answer projection holds no response envelope (or malformed envelope) yet
/// that message does.
///
/// A truncated capture keeps only a head and a tail, and the answer projection
/// reads one terminal frame. When that frame is absent from the kept bytes, the
/// projection is empty even though the newest assistant message in the tail
/// carries the agent's envelope (valid or malformed). Returns that message only
/// when it holds an envelope frame or a malformed envelope candidate; the
/// caller validates it like any other envelope (frame, status/error
/// consistency, exit alignment), so the recovery admits nothing the normal
/// parser would refuse while preserving malformed-JSON diagnostics.
///
/// [ORB-23924] A retained Claude `result` is that terminal even when its
/// `result` text is null or empty. The assistant-message reader skips such a
/// frame and would otherwise return an earlier assistant envelope. Do not
/// replace the retained terminal with that earlier text. Error, refusal, and
/// timeout endings stay on the projection the caller already reads.
fn truncated_terminal_envelope_message(
    provider: Provider,
    protocol_bytes: &[u8],
    answer_text: &str,
    answer_parsed: &ParsedStdout<'_>,
) -> Option<String> {
    if answer_parsed.peek_response_envelope().is_some()
        || answer_parsed.has_malformed_response_envelope()
    {
        return None;
    }
    if retained_claude_terminal_result(provider, answer_text) {
        return None;
    }
    let message = latest_assistant_message(provider, protocol_bytes)?;
    let parsed = ParsedStdout::parse(&message);
    (parsed.peek_response_envelope().is_some() || parsed.has_malformed_response_envelope())
        .then_some(message)
}

/// Claude's answer projection is the last `result` line when the retained
/// stream has one, and empty when it does not. A parsed `result` object is a
/// terminal the turn already ended on.
fn retained_claude_terminal_result(provider: Provider, answer_text: &str) -> bool {
    if provider != Provider::Claude {
        return false;
    }
    let text = answer_text.trim();
    if text.is_empty() {
        return false;
    }
    serde_json::from_str::<Value>(text)
        .ok()
        .is_some_and(|value| value.get("type").and_then(Value::as_str) == Some("result"))
}

/// Record one Orbit-owned step-output field, replacing any agent value.
#[track_caller]
fn insert_orbit_owned_output(
    output: &mut serde_json::Map<String, Value>,
    key: &'static str,
    value: Value,
) {
    debug_assert!(
        ORBIT_OWNED_STEP_OUTPUT_KEYS.contains(&key),
        "step-output key `{key}` is written without being reserved"
    );
    output.insert(key.to_string(), value);
}

/// The provider's own terminal error when it refuses `model`, the model this
/// run invoked. A successful terminal never does, whatever its answer quotes.
fn model_refusal_diagnostic(
    provider: Provider,
    terminal: &ProviderTerminal,
    protocol_bytes: &[u8],
    model: &str,
) -> Option<String> {
    match provider {
        Provider::Muse => terminal
            .muse_failure
            .clone()
            .filter(|_| muse_terminal_rejects_model(protocol_bytes, model)),
        Provider::Antigravity => antigravity_terminal_rejects_model(protocol_bytes, model)
            .then(|| antigravity_terminal_error_diagnostic(provider, protocol_bytes))
            .flatten(),
        _ => None,
    }
}

/// Decide the step outcome from the provider's exit and its stdout envelope,
/// run the post-provider worktree check, and project the step output.
pub(in crate::activity_job::cli_runner::orchestrator) fn project_completion<H>(
    exit: ProviderExit<'_, H>,
) -> Result<DispatchOutcome, DispatchError>
where
    H: HostEnvironment + Recovery + ReviewGate + RunLifecycle + ?Sized,
{
    let ProviderExit {
        audit,
        started_at,
        finished_at,
        host,
        spec,
        input,
        run_id,
        provider,
        provider_enum,
        model,
        agent_execution_id,
        task_ids,
        worktree_boundary,
        sandbox,
        subprocess_cwd,
        redaction,
        timeout_seconds,
        argv_redacted,
        stdin_blob_ref,
        stdout_blob_ref,
        stderr_blob_ref,
        stdout,
        stderr,
        exit_code,
        duration,
        timed_out,
        stalled,
        stall_window,
        print_timeout,
        usage_context,
        build_budget_waits,
    } = exit;

    // Provider output is not the system of record for artifact-backed
    // activities: task state, review threads, git state, and deterministic
    // downstream gates are. Parse response envelopes to project useful fields
    // and diagnostics, but only make them authoritative when the activity
    // explicitly declares that downstream templates require them.
    let exit_success = !timed_out && !stalled && matches!(exit_code, Some(0));
    // Attribution is deliberately not gated on the exit code. An agent that
    // hits a policy-denied write mid-turn can still exit 0 — it narrates the
    // denial and stops without emitting a terminating envelope — and that
    // exit-0 shape is precisely the one that reached an operator with no path
    // and no rule. Deriving the diagnostic here costs a substring scan of
    // stderr (the helper skips any line without an EROFS marker) and keeps the
    // Orbit-owned attribution available to every failure branch below.
    let sandbox_write_diagnostic = match sandbox {
        Some(sandbox) if sandbox.kind == orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap => {
            linux_bwrap_failed_write_diagnostic(
                &sandbox.fs_profile,
                stderr.protocol_bytes(),
                subprocess_cwd,
            )
            .map_err(|error| DispatchError::CliInvocationPermanent(error.to_string()))?
            .map(|diagnostic| bounded_diagnostic(&diagnostic, redaction))
        }
        _ => None,
    };
    // A truncated capture retains the final complete JSONL events separately
    // from its diagnostic prefix. Protocol parsing must use that tail so a
    // verbose provider's final Orbit envelope remains authoritative.
    //
    // Keep invocation telemetry distinct from answer projection. Provider
    // JSONL carries usage, tool traffic, failures, reasoning, and command
    // output; those frames belong in the trace and diagnostics, but only
    // provider-attributed assistant answer content may supply Orbit response
    // fields or completion status. [ORB-10946] [ORB-11348]
    let trace_stdout = normalize_cli_stdout(provider_enum, stdout.protocol_bytes());
    let answer_stdout = project_cli_response(provider_enum, stdout.protocol_bytes());
    let answer_text = String::from_utf8_lossy(answer_stdout.as_ref());
    let trace_stdout_text = String::from_utf8_lossy(trace_stdout.as_ref());
    let answer_parsed = ParsedStdout::parse(answer_text.as_ref());
    // [ORB-23898] Envelope decisions read the recovered terminal message when a
    // truncated capture lost the answer's envelope frame; trace reads keep the
    // answer projection, which carries the usage frames.
    let recovered_message = stdout
        .truncated()
        .then(|| {
            truncated_terminal_envelope_message(
                provider_enum,
                stdout.protocol_bytes(),
                answer_text.as_ref(),
                &answer_parsed,
            )
        })
        .flatten();
    let envelope_parsed =
        ParsedStdout::parse(recovered_message.as_deref().unwrap_or(answer_text.as_ref()));
    // The operator-facing preview stays on the *raw* capture: normalization
    // drops the session control plane, and that is where a provider puts the
    // policy and authentication failures an operator needs to see.
    let raw_stdout_text = String::from_utf8_lossy(stdout.protocol_bytes());
    let stderr_text = String::from_utf8_lossy(stderr.protocol_bytes());
    let stdout_preview =
        stdout_text_preview(raw_stdout_text.as_ref(), redaction, stdout.truncated());
    let parsed_result = exit_success.then(|| {
        parse_cli_response_result_from(
            &envelope_parsed,
            stderr.protocol_bytes(),
            exit_code,
            duration.as_millis() as u64,
            true,
        )
    });
    // [ORB-14683] [ORB-10449] [ORB-10733] The envelope facts every outcome
    // below reads, and the provider's terminal frames beside them.
    let envelope = EnvelopeFacts::read(
        spec,
        &envelope_parsed,
        parsed_result.as_ref(),
        exit_success,
        print_timeout,
        duration,
        redaction,
    );
    let terminal = ProviderTerminal::read(&provider, provider_enum, &stdout, redaction);
    let model_refusal = model
        .as_deref()
        .filter(|_| !timed_out && !stalled && sandbox_write_diagnostic.is_none())
        .and_then(|model| {
            model_refusal_diagnostic(provider_enum, &terminal, stdout.protocol_bytes(), model)
        });
    let model_refused = model_refusal.is_some();
    let success = !model_refused && decision::succeeded(spec, exit_success, &terminal, &envelope);
    let continuation_request =
        decision::continuation_request(spec, exit_success, &terminal, &envelope);
    let response_correction_request = decision::response_correction_request(
        &decision::ReplyFacts {
            spec,
            provider: provider_enum,
            stdout: &stdout,
            stderr: &stderr,
            stderr_text: &stderr_text,
            trace_stdout_text: trace_stdout_text.as_ref(),
            envelope: &envelope_parsed,
            exit_code,
            timed_out,
            stalled,
            duration,
            sandbox_write_diagnostic: sandbox_write_diagnostic.as_deref(),
            redaction,
        },
        &terminal,
        &envelope,
    );

    // A conflict-recovery provider repairs files only. Once its process has
    // satisfied the activity completion contract, the host-side boundary
    // independently revalidates live ownership, stages the resolved conflict
    // set with every companion edit, and continues the checkpointed rebase.
    // No response result field is consulted. Ordinary providers retain the
    // same post-run integrity check, and an implementer's or recovery
    // agent's changed paths widen its task's selectors.
    if let Some(boundary) = worktree_boundary {
        boundary.verify_after_provider(
            host,
            success,
            input.get("failed_step_id").and_then(Value::as_str),
            task_ids,
        )?;
    }

    let trace = if trace_stdout.as_ref() == answer_stdout.as_ref() {
        parse_cli_invocation_trace_from(
            &answer_parsed,
            stderr.protocol_bytes(),
            exit_code,
            duration.as_millis() as u64,
            success,
        )
    } else {
        let trace_parsed = ParsedStdout::parse(trace_stdout_text.as_ref());
        parse_cli_invocation_trace_from(
            &trace_parsed,
            stderr.protocol_bytes(),
            exit_code,
            duration.as_millis() as u64,
            success,
        )
    }
    .or_else(|| {
        spec.response_correction.map(|_| {
            // A provider formatting failure has no valid Orbit envelope, but
            // its invocation still belongs in the correction's trace history.
            ParsedStdout::parse(trace_stdout_text.as_ref())
                .cli_invocation_trace(duration.as_millis() as u64)
        })
    });
    // [ORB-19680] Prompt-size price tiers key on each request's own prompt,
    // which the totals above cannot show. Codex identifies its rollout from
    // thread.started and turn.started, which can live in the redacted retained
    // prefix after truncation. The collector excludes earlier rollout turns
    // before assigning requests to this invocation; pricing adds their premiums
    // to this invocation's totals. Answer projection stays on protocol_bytes().
    // Usage stays on the reduced document. Claude's and Muse's reductions
    // drop the tool frames, and Grok's streaming-json reduction keeps only
    // the end event, so the calls are read from the raw capture.
    let trace = trace.map(|mut trace| {
        assign_recorded_tool_calls(provider_enum, stdout.protocol_bytes(), &mut trace);
        // [ORB-20572] Every reading above is of the retained suffix, whose
        // calls are numbered from its first complete line. A capture that
        // dropped its middle must not pass that suffix off as the whole trace.
        trace.tool_calls_incomplete = stdout.truncated();
        trace.long_prompt_requests = provider_long_prompt_requests(
            provider_enum,
            stdout.bytes(),
            !stdout.truncated(),
            usage_context.codex_home.as_deref(),
            trace.provider_model.as_deref().or(model.as_deref()),
            chrono::Utc::now(),
        );
        trace
    });
    let dropped_credentials = host
        .run_settings()
        .dropped_credentials
        .as_ref()
        .and_then(|dropped| dropped.for_provider(&provider, &spec.crew_env));
    let failure::CompletionFailure {
        message,
        failure_class,
        failure_code,
        declared_failure_evidence,
        observed_limit,
    } = failure::completion_failure(failure::CompletionFailureInput {
        home: host
            .run_settings()
            .execution
            .launcher
            .home
            .as_deref()
            .map(std::path::Path::as_os_str),
        provider: provider_enum,
        spec,
        input,
        stdout: &stdout,
        stderr: &stderr,
        redaction,
        sandbox,
        trace_stdout_text: trace_stdout_text.as_ref(),
        exit_success,
        exit_code,
        stalled,
        timed_out,
        stall_window,
        timeout_seconds,
        duration,
        terminal: &terminal,
        model_refusal: model_refusal.as_deref(),
        sandbox_write_diagnostic: &sandbox_write_diagnostic,
        print_timeout,
        envelope: &envelope,
        dropped_credentials: dropped_credentials.as_ref(),
    });
    let account = spec.crew_account.as_deref();
    audit.emit_lossy(
        orbit_types::workflow::V2AuditEventKind::ProviderInvocationObserved {
            provider: provider.clone(),
            crew: spec.crew_name.clone(),
            account: spec.crew_account.clone(),
            started_at,
            finished_at,
            success,
            failure_class,
        },
    );
    // [ORB-14696] The windows first, so a limit failure observed in the same
    // run is the newer observation of its window.
    let crew = input.get("crew").and_then(Value::as_str);
    record_usage_windows(
        host,
        provider_enum,
        stdout.bytes(),
        &usage_context,
        run_id,
        crew,
        account,
    );
    if let Some((limit, detail)) = &observed_limit {
        record_limit(host, &provider, limit, detail, run_id, crew, account);
    }

    let StdoutTextPreview {
        text: stdout_text,
        truncated: stdout_text_truncated,
        preview_bytes: stdout_text_preview_bytes,
    } = stdout_preview;
    // [ORB-13899] What the agent last said, for an operator reading the run.
    // Taken from the answer projection, so it never quotes tool traffic.
    let final_message = bounded_assistant_message(
        provider_enum,
        stdout.protocol_bytes(),
        redaction,
        FINAL_MESSAGE_LIMIT_BYTES,
    );
    let mut output = parsed_result.and_then(Result::ok).unwrap_or_default();
    // Drop reserved names before listing the agent's keys. A name this
    // invocation does not write (no continuation or correction request) is
    // still not the agent's answer.
    output.retain(|key, _| !ORBIT_OWNED_STEP_OUTPUT_KEYS.contains(&key.as_str()));
    // The envelope `result` keys that are not invocation metadata, so a
    // reader can tell the agent's answer from Orbit's record of the run.
    let response_result_fields = if envelope.response_valid {
        serde_json::json!(output.keys().collect::<Vec<_>>())
    } else {
        Value::Null
    };
    if ProviderModelAccess::is_reported_by(provider_enum)
        && let Some(model) = &model
        && (model_refused || (success && envelope.response_valid))
    {
        insert_orbit_owned_output(
            &mut output,
            PROVIDER_MODEL_ACCESS_OUTPUT_KEY,
            serde_json::json!(ProviderModelAccess {
                provider: provider_enum,
                model: model.clone(),
                crew_account: spec.crew_account.clone(),
                started_at,
                finished_at,
                refused: model_refused,
            }),
        );
    }
    // These are supervisor observations, so an agent result cannot override
    // them or make a spent provider budget appear complete.
    insert_orbit_owned_output(
        &mut output,
        "build_budget_waits",
        serde_json::json!(build_budget_waits),
    );
    insert_orbit_owned_output(
        &mut output,
        "timed_out",
        Value::Bool(timed_out || envelope.print_timeout_reached),
    );
    insert_orbit_owned_output(&mut output, "stalled", Value::Bool(stalled));
    if let Some(evidence) = declared_failure_evidence {
        insert_orbit_owned_output(
            &mut output,
            DECLARED_FAILURE_EVIDENCE_KEY,
            Value::String(evidence),
        );
    }
    if spec.incomplete_continuation.is_some() {
        insert_orbit_owned_output(
            &mut output,
            continuation::REQUEST_OUTPUT_KEY,
            continuation_request.map_or(
                Value::Null,
                |request| serde_json::json!({ "remaining_work": request.remaining_work }),
            ),
        );
    }
    if spec.response_correction.is_some() {
        insert_orbit_owned_output(
            &mut output,
            response_correction::REQUEST_OUTPUT_KEY,
            response_correction_request.unwrap_or(Value::Null),
        );
    }
    insert_orbit_owned_output(
        &mut output,
        "print_timeout_ms",
        print_timeout.map_or(Value::Null, |budget| {
            serde_json::json!(budget.as_millis() as u64)
        }),
    );
    insert_orbit_owned_output(
        &mut output,
        "effective_deadline_ms",
        serde_json::json!(
            timeout_seconds
                .saturating_mul(1000)
                .saturating_add(build_budget_waits.deadline_extension_ms)
        ),
    );
    let (final_message_text, final_message_truncated, final_message_bytes) = match final_message {
        Some(BoundedMessage {
            text,
            truncated,
            original_bytes,
        }) => (
            Value::String(text),
            truncated,
            serde_json::json!(original_bytes),
        ),
        None => (Value::Null, false, Value::Null),
    };
    for (key, value) in [
        ("response_result_fields", response_result_fields),
        ("final_message", final_message_text),
        (
            "final_message_truncated",
            Value::Bool(final_message_truncated),
        ),
        ("final_message_bytes", final_message_bytes),
        ("provider", Value::String(provider.clone())),
        ("argv_redacted", serde_json::json!(argv_redacted)),
        ("stdin_blob_ref", Value::String(stdin_blob_ref.clone())),
        ("stdout_blob_ref", Value::String(stdout_blob_ref.clone())),
        ("stderr_blob_ref", Value::String(stderr_blob_ref.clone())),
        ("exit_code", serde_json::json!(exit_code)),
        (
            "duration_ms",
            serde_json::json!(duration.as_millis() as u64),
        ),
        (
            "response_envelope_required",
            Value::Bool(spec.require_response_envelope),
        ),
        (
            "response_envelope_valid",
            Value::Bool(envelope.response_valid),
        ),
        (
            "response_envelope_status",
            envelope.status.map_or(Value::Null, Value::String),
        ),
        (
            "response_envelope_error",
            envelope.response_error.map_or(Value::Null, Value::String),
        ),
        (
            "completion_envelope_required",
            Value::Bool(spec.require_completion_envelope),
        ),
        (
            "completion_envelope_satisfied",
            Value::Bool(!exit_success || envelope.completion_error.is_none()),
        ),
        (
            "completion_envelope_error",
            envelope.completion_error.map_or(Value::Null, Value::String),
        ),
        (
            "sandbox_write_diagnostic",
            sandbox_write_diagnostic.map_or(Value::Null, Value::String),
        ),
        ("stdout_text", Value::String(stdout_text)),
        (
            "stdout_text_truncated",
            Value::Bool(stdout.truncated() || stdout_text_truncated),
        ),
        (
            "stdout_text_original_bytes",
            serde_json::json!(stdout.observed_bytes()),
        ),
        (
            "stdout_text_preview_bytes",
            serde_json::json!(stdout_text_preview_bytes),
        ),
        (
            "stdout_text_preview_limit_bytes",
            serde_json::json!(STDOUT_TEXT_PREVIEW_LIMIT_BYTES),
        ),
        (
            "stdout_text_captured_bytes",
            serde_json::json!(stdout.bytes().len()),
        ),
        ("stdout_capture_truncated", Value::Bool(stdout.truncated())),
        (
            "stdout_capture_limit_bytes",
            serde_json::json!(stdout.capture_limit_bytes()),
        ),
        (
            "stderr_original_bytes",
            serde_json::json!(stderr.observed_bytes()),
        ),
        (
            "stderr_captured_bytes",
            serde_json::json!(stderr.bytes().len()),
        ),
        ("stderr_capture_truncated", Value::Bool(stderr.truncated())),
        (
            "stderr_capture_limit_bytes",
            serde_json::json!(stderr.capture_limit_bytes()),
        ),
    ] {
        insert_orbit_owned_output(&mut output, key, value);
    }

    Ok(DispatchOutcome {
        implementer_session: None,
        success,
        // Results become downstream step input and durable pipeline state.
        // Scrub the parsed fields as well as the bounded stdout preview.
        output: redact_all_json(Value::Object(output)),
        message,
        failure_code,
        invocation: trace.map(|trace| DispatchInvocationTrace {
            agent_execution_id,
            provider,
            model,
            account: spec.crew_account.clone(),
            trace,
        }),
    })
}
