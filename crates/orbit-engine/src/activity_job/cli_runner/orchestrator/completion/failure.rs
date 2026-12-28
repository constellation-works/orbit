//! Ordered completion failure diagnostics.

use orbit_agent::{
    antigravity_background_task_diagnostic, antigravity_print_timeout_diagnostic,
    antigravity_terminal_error_diagnostic, provider_authentication_failure,
    provider_capacity_exhausted, provider_content_refusal, provider_invocation_diagnostic,
    provider_quota_exceeded, provider_usage_limit,
};
use orbit_common::security::child_env::DroppedPassCredentials;
use orbit_common::security::redaction::PatternRedactor;
use orbit_types::workflow::activity_job::{AgentLoopSpec, Provider};
use orbit_types::workflow::{
    CLI_PROVIDER_ERROR_SEPARATOR, CLI_STDERR_TAIL_SEPARATOR, ProviderFailureClass,
    ProviderLimitFailure, STALLED_MARKER, StepFailureCode, TRANSIENT_FAILURE_MARKER,
    provider_failure_text, with_failed_account,
};
use serde_json::Value;
use std::time::Duration;

use super::frames;
use super::observation::{EnvelopeFacts, ProviderTerminal};
use crate::activity_job::cli_runner::orchestrator::limit::reported_limit;
use crate::activity_job::cli_runner::response_diagnostics::{
    bounded_diagnostic, declared_failure_code, declared_failure_diagnostic,
    with_sandbox_write_attribution,
};
use crate::activity_job::cli_runner::spawn_diagnostics::{
    copilot_model_unavailable_diagnostic, macos_keychain_auth_diagnostic,
    macos_sandbox_apply_failure_diagnostic,
};
use crate::activity_job::cli_runner::supervisor::CapturedOutput;
use crate::activity_job::dispatcher::ResolvedSandbox;

pub(super) struct CompletionFailureInput<'a> {
    pub(super) home: Option<&'a std::ffi::OsStr>,
    pub(super) provider: Provider,
    pub(super) spec: &'a AgentLoopSpec,
    pub(super) input: &'a Value,
    pub(super) stdout: &'a CapturedOutput,
    pub(super) stderr: &'a CapturedOutput,
    pub(super) redaction: &'a PatternRedactor,
    pub(super) sandbox: Option<&'a ResolvedSandbox>,
    pub(super) trace_stdout_text: &'a str,
    pub(super) exit_success: bool,
    pub(super) exit_code: Option<i32>,
    pub(super) stalled: bool,
    pub(super) timed_out: bool,
    pub(super) stall_window: Duration,
    pub(super) timeout_seconds: u64,
    pub(super) duration: Duration,
    pub(super) terminal: &'a ProviderTerminal,
    /// The provider's own terminal error, when it refused the invoked model.
    pub(super) model_refusal: Option<&'a str>,
    pub(super) sandbox_write_diagnostic: &'a Option<String>,
    pub(super) print_timeout: Option<Duration>,
    pub(super) envelope: &'a EnvelopeFacts,
    /// The credentials of this provider the workspace's config file drops.
    pub(super) dropped_credentials: Option<&'a DroppedPassCredentials>,
}

pub(super) struct CompletionFailure {
    pub(super) message: Option<String>,
    pub(super) failure_class: Option<ProviderFailureClass>,
    pub(super) failure_code: Option<StepFailureCode>,
    pub(super) declared_failure_evidence: Option<String>,
    pub(super) observed_limit: Option<(ProviderLimitFailure, String)>,
}

pub(super) fn completion_failure(input: CompletionFailureInput<'_>) -> CompletionFailure {
    let CompletionFailureInput {
        home,
        provider,
        spec,
        input,
        stdout,
        stderr,
        redaction,
        sandbox,
        trace_stdout_text,
        exit_success,
        exit_code,
        stalled,
        timed_out,
        stall_window,
        timeout_seconds,
        duration,
        terminal,
        model_refusal,
        sandbox_write_diagnostic,
        print_timeout,
        envelope,
        dropped_credentials,
    } = input;
    let ProviderTerminal {
        auth_error: provider_auth_error,
        quota_error: provider_quota_error,
        refusal: provider_refusal,
        limit: provider_limit,
        structured_output_exhaustion,
        muse_failure: muse_terminal_failure,
        muse_call_chain_exhausted,
        result_terminal_error: provider_result_terminal_error,
    } = terminal;
    let EnvelopeFacts {
        status: envelope_status,
        declared_failure,
        response_error: response_envelope_error,
        completion_error: completion_envelope_error,
        protocol_violation: completion_protocol_violation,
        print_timeout_reached,
        ..
    } = envelope;
    let completion_protocol_violation = *completion_protocol_violation;
    let print_timeout_reached = *print_timeout_reached;
    let muse_call_chain_exhausted = *muse_call_chain_exhausted;
    // [ORB-14695] The usage limit the failure reports, with the provider's
    // own words, for the host's provider-limit store.
    let mut failure_class = None;
    // An authentication failure where the workspace drops the provider's
    // credential names that cause after the provider's own words.
    let auth_detail = |detail: &str| match dropped_credentials {
        Some(dropped) => format!(
            "{detail} (likely cause: {}. {})",
            dropped.cause(),
            dropped.fix()
        ),
        None => detail.to_string(),
    };
    let mut declared_failure_evidence = None;
    let mut observed_limit: Option<(ProviderLimitFailure, String)> = None;
    let mut limit_failure = |text: &str, prefix: &str| {
        let reported = bounded_diagnostic(text, redaction);
        let limit = reported_limit(
            provider.as_str(),
            text,
            stdout.protocol_bytes(),
            spec.model.as_deref(),
            chrono::Utc::now(),
        );
        let message = limit.text(
            provider.as_str(),
            &format!("{prefix}{provider} provider reported a usage limit: {reported}"),
        );
        observed_limit = Some((limit, reported));
        message
    };
    // [ORB-15243] An exit 0 with no envelope whose stream last reported a
    // background task still running: the agent ended its turn without waiting
    // for work it started. Only a step that already fails for the missing
    // envelope is reworded; the exit code and a persisted summary are no
    // evidence either way.
    let background_task_diagnostic = (exit_success
        && completion_envelope_error.is_some()
        && (spec.require_completion_envelope || spec.require_response_envelope))
        .then(|| {
            antigravity_background_task_diagnostic(
                provider,
                stdout.protocol_bytes(),
                duration,
                |text| bounded_diagnostic(text, redaction),
            )
        })
        .flatten();
    let message = if stalled {
        Some(format!(
            "{TRANSIENT_FAILURE_MARKER} {STALLED_MARKER} provider process produced no output and used no CPU for {}s",
            stall_window.as_secs()
        ))
    } else if timed_out {
        Some(format!(
            "cli subprocess exceeded {}s wall-clock timeout",
            timeout_seconds
        ))
    } else if let Some(diagnostic) = model_refusal {
        // Muse can report HTTP 403 for model access. The failed terminal
        // identifies this model's refusal even when the shared auth reader
        // sees that status.
        let reason = bounded_diagnostic(diagnostic, redaction);
        Some(match exit_code.filter(|code| *code != 0) {
            Some(code) => format!("cli subprocess exited with code {code} {reason}"),
            None => reason,
        })
    } else if let Some(diagnostic) = provider_auth_error {
        failure_class = Some(ProviderFailureClass::Unavailable);
        Some(provider_failure_text(
            ProviderFailureClass::Unavailable,
            provider.as_str(),
            &auth_detail(&bounded_diagnostic(diagnostic, redaction)),
        ))
    } else if let Some(limit) = provider_limit.as_deref() {
        // A timed usage limit takes precedence over a billing diagnostic
        // from another provider-owned frame; retain its reset for scheduling.
        Some(limit_failure(limit, ""))
    } else if let Some(diagnostic) = provider_quota_error {
        // [ORB-24694] A quota/billing exhaustion is unavailable like an
        // authentication failure: no rerun on the account can succeed.
        failure_class = Some(ProviderFailureClass::Unavailable);
        Some(provider_failure_text(
            ProviderFailureClass::Unavailable,
            provider.as_str(),
            &bounded_diagnostic(diagnostic, redaction),
        ))
    } else if let Some(refusal) = provider_refusal {
        failure_class = Some(ProviderFailureClass::Refusal);
        Some(provider_failure_text(
            ProviderFailureClass::Refusal,
            provider.as_str(),
            &format!(
                "{provider} provider refused the request: {}",
                bounded_diagnostic(refusal, redaction)
            ),
        ))
    } else if !exit_success {
        let stderr_text = String::from_utf8_lossy(stderr.protocol_bytes());
        let exit_message = || match exit_code {
            Some(code) => format!("cli subprocess exited with code {code}"),
            // No exit status means the OS ended the process with a signal.
            None => {
                "cli subprocess was terminated by a signal and reported no exit code".to_string()
            }
        };
        let mut result_terminal_diagnostic = false;
        // [F2026-12-346] Set only when Muse's own terminal reason is the
        // diagnostic: an earlier, more specific diagnostic keeps its message.
        let mut muse_call_chain_diagnostic = false;
        let diagnostic = sandbox_write_diagnostic
            .clone()
            // Ordered first among the provider-output diagnostics: when
            // sandbox-exec itself could not apply the profile the provider
            // never ran, so no marker any later branch keys on can be
            // genuine. [DANI-10509]
            .or_else(|| {
                macos_sandbox_apply_failure_diagnostic(
                    provider.as_str(),
                    sandbox,
                    exit_code,
                    stderr_text.as_ref(),
                )
                .map(|diagnostic| format!("{} {diagnostic}", exit_message()))
            })
            // Copilot reports an unavailable explicit model only on
            // stderr. Join it to the resolved crew before the generic
            // exit-code path loses the configuration source.
            .or_else(|| {
                input
                    .get("crew")
                    .and_then(Value::as_str)
                    .and_then(|crew| {
                        copilot_model_unavailable_diagnostic(
                            provider.as_str(),
                            crew,
                            stderr_text.as_ref(),
                        )
                    })
                    .map(|diagnostic| {
                        format!(
                            "{} {}",
                            exit_message(),
                            bounded_diagnostic(&diagnostic, redaction)
                        )
                    })
            })
            // A Keychain-backed provider login reads as "expired" whether it
            // really expired or the sandbox hid the credential. Orbit
            // compiled the profile, so it is the layer that can say which
            // one this was — and the provider's own message cannot.
            // [ORB-10929]
            .or_else(|| {
                macos_keychain_auth_diagnostic(
                    home,
                    provider.as_str(),
                    sandbox,
                    &format!("{trace_stdout_text}\n{stderr_text}"),
                )
                .map(|diagnostic| format!("{} {diagnostic}", exit_message()))
            })
            // [ORB-10746] A bare exit code cannot distinguish "this CLI
            // has no --json-schema" from "the provider rejected Orbit's
            // schema" from any other nonzero exit, and the first two are
            // configuration faults an operator can act on immediately.
            .or_else(|| {
                provider_invocation_diagnostic(trace_stdout_text, stderr_text.as_ref())
                    .map(|diagnostic| bounded_diagnostic(&diagnostic, redaction))
            })
            .or_else(|| {
                structured_output_exhaustion
                    .as_ref()
                    .map(|diagnostic| format!("{} {diagnostic}", exit_message()))
            })
            // [ORB-24697] A provider result terminal that the strict
            // structured-output reader above rejects (a real terminal's
            // ordinary fields, say) still names the failure; the stderr
            // tail below stays as secondary detail.
            .or_else(|| {
                provider_result_terminal_error.as_ref().map(|diagnostic| {
                    result_terminal_diagnostic = true;
                    format!(
                        "{} {}",
                        exit_message(),
                        bounded_diagnostic(diagnostic, redaction)
                    )
                })
            })
            // Antigravity writes terminal `ERROR` on stdout and often
            // leaves stderr empty. Read the raw capture: normalization
            // drops failed terminals so they cannot satisfy completion.
            // [ORB-11337]
            .or_else(|| {
                antigravity_terminal_error_diagnostic(provider, stdout.protocol_bytes()).map(
                    |diagnostic| {
                        format!(
                            "{} {}",
                            exit_message(),
                            bounded_diagnostic(&diagnostic, redaction)
                        )
                    },
                )
            })
            // [ORB-16597] Muse likewise writes its failure reason only in
            // its terminal frame and often leaves stderr empty.
            .or_else(|| {
                muse_terminal_failure.as_ref().map(|diagnostic| {
                    muse_call_chain_diagnostic = muse_call_chain_exhausted;
                    format!(
                        "{} {}",
                        exit_message(),
                        bounded_diagnostic(diagnostic, redaction)
                    )
                })
            });
        let generic_diagnostic = diagnostic.is_none();
        let diagnostic = diagnostic.unwrap_or_else(exit_message);
        // [ORB-13941] A provider that could not authenticate is unusable on
        // this host, not a failed attempt at the work. Only text the provider
        // wrote about itself is read, never the agent's transcript; the typed
        // marker lets a pull drain release the claim instead of failing it.
        let terminal_error =
            antigravity_terminal_error_diagnostic(provider, stdout.protocol_bytes());
        if provider_authentication_failure(&stderr_text)
            || terminal_error
                .as_deref()
                .is_some_and(provider_authentication_failure)
            || muse_terminal_failure
                .as_deref()
                .is_some_and(provider_authentication_failure)
        {
            failure_class = Some(ProviderFailureClass::Unavailable);
            Some(provider_failure_text(
                ProviderFailureClass::Unavailable,
                provider.as_str(),
                &auth_detail(&diagnostic),
            ))
        } else if let Some(limit) = frames::provider_reported(
            provider.as_str(),
            stdout.protocol_bytes(),
            stderr_text.as_ref(),
            terminal_error.as_deref(),
            provider_usage_limit,
        ) {
            // A usage limit keeps its reported reset even when another
            // stderr line or provider frame also carries a billing error.
            Some(limit_failure(&limit, &format!("{diagnostic}: ")))
        } else if let Some(quota) = frames::provider_reported(
            provider.as_str(),
            stdout.protocol_bytes(),
            stderr_text.as_ref(),
            terminal_error.as_deref(),
            provider_quota_exceeded,
        ) {
            // [ORB-24694] Same quota classification when it reaches this
            // branch only as provider stderr/terminal text on a failed exit.
            failure_class = Some(ProviderFailureClass::Unavailable);
            Some(provider_failure_text(
                ProviderFailureClass::Unavailable,
                provider.as_str(),
                &format!(
                    "{diagnostic}: {provider} provider quota exceeded: {}",
                    bounded_diagnostic(&quota, redaction)
                ),
            ))
        } else if let Some(capacity) = frames::provider_reported(
            provider.as_str(),
            stdout.protocol_bytes(),
            stderr_text.as_ref(),
            terminal_error.as_deref(),
            provider_capacity_exhausted,
        ) {
            failure_class = Some(ProviderFailureClass::Capacity);
            // [ORB-14149] Nor can a repair agent, or an immediate rerun of the
            // same model, change a provider's capacity. Read only from a
            // failed exit: a provider that reports capacity mid-turn and then
            // finishes is not unavailable.
            Some(provider_failure_text(
                ProviderFailureClass::Capacity,
                provider.as_str(),
                &format!(
                    "{diagnostic}: {provider} provider reported the selected model at capacity: {}",
                    bounded_diagnostic(&capacity, redaction)
                ),
            ))
        } else if let Some(refusal) = frames::provider_reported(
            provider.as_str(),
            stdout.protocol_bytes(),
            stderr_text.as_ref(),
            terminal_error.as_deref(),
            provider_content_refusal,
        ) {
            failure_class = Some(ProviderFailureClass::Refusal);
            // [ORB-14266] Nor does either change the provider's content
            // policy: Codex's content filter ends the turn with its own
            // `error` and `turn.failed` frames and a failed exit.
            Some(provider_failure_text(
                ProviderFailureClass::Refusal,
                provider.as_str(),
                &format!(
                    "{diagnostic}: {provider} provider refused the request: {}",
                    bounded_diagnostic(&refusal, redaction)
                ),
            ))
        } else if muse_call_chain_diagnostic {
            // [F2026-12-346] Muse's call chain used its wall-clock ceiling
            // while its server kept failing: the provider is unavailable on
            // this host, so the hold excludes it instead of re-dispatching
            // into the same outage. Ordered after the classes above, which
            // keep theirs.
            failure_class = Some(ProviderFailureClass::Unavailable);
            Some(provider_failure_text(
                ProviderFailureClass::Unavailable,
                provider.as_str(),
                &diagnostic,
            ))
        } else if generic_diagnostic || result_terminal_diagnostic {
            // Unknown provider-owned errors are evidence, not a new failure
            // class. Keep their prose ahead of startup-only stderr without
            // allowing quoted markers to change existing accounting.
            let diagnostic = if generic_diagnostic {
                frames::provider_failure_diagnostic(provider.as_str(), stdout.protocol_bytes())
                    .map(|cause| {
                        format!(
                            "{diagnostic}{CLI_PROVIDER_ERROR_SEPARATOR}{}",
                            bounded_diagnostic(&cause, redaction)
                        )
                    })
                    .unwrap_or(diagnostic)
            } else {
                diagnostic
            };
            // Context only: classify the unchanged exit message, never words,
            // typed markers or check-repair phrases a provider happens to
            // quote on stderr (`failure_classification_text`).
            let mut tail: Vec<_> = stderr_text
                .lines()
                .rev()
                .filter(|line| !line.trim().is_empty())
                .take(4)
                .collect();
            tail.reverse();
            let tail = bounded_diagnostic(&tail.join("\n"), redaction);
            Some(if tail.is_empty() {
                diagnostic
            } else {
                format!("{diagnostic}{CLI_STDERR_TAIL_SEPARATOR}{tail}")
            })
        } else {
            Some(diagnostic)
        }
    } else if let Some(diagnostic) = structured_output_exhaustion {
        Some(with_sandbox_write_attribution(
            diagnostic.clone(),
            sandbox_write_diagnostic.as_deref(),
        ))
    } else if let Some(budget) = print_timeout.filter(|_| print_timeout_reached) {
        Some(with_sandbox_write_attribution(
            format!(
                "{TRANSIENT_FAILURE_MARKER} {}",
                antigravity_print_timeout_diagnostic(budget, duration),
            ),
            sandbox_write_diagnostic.as_deref(),
        ))
    } else if let Some(diagnostic) = background_task_diagnostic {
        Some(with_sandbox_write_attribution(
            diagnostic,
            sandbox_write_diagnostic.as_deref(),
        ))
    } else if let Some(diagnostic) = muse_terminal_failure {
        // [ORB-16597] Exit 0 with a non-completed terminal: the provider's
        // own reason, not the generic missing-envelope diagnostic.
        let diagnostic = with_sandbox_write_attribution(
            bounded_diagnostic(diagnostic, redaction),
            sandbox_write_diagnostic.as_deref(),
        );
        if muse_call_chain_exhausted {
            // [F2026-12-346] The same server exhaustion on a clean exit is
            // still the provider's outage, not a failed attempt at the work.
            failure_class = Some(ProviderFailureClass::Unavailable);
            Some(provider_failure_text(
                ProviderFailureClass::Unavailable,
                provider.as_str(),
                &diagnostic,
            ))
        } else {
            Some(diagnostic)
        }
    } else if (spec.require_completion_envelope || spec.require_response_envelope)
        && matches!(envelope_status.as_deref(), Some("failed") | Some("timeout"))
    {
        // Reaching this branch means the envelope itself supplied the failure.
        // Keep its evidence separate from provider errors and timeout envelopes.
        if let Some(failure) = declared_failure.as_ref()
            && failure.status == "failed"
            && let Some(error) = &failure.error
        {
            declared_failure_evidence = Some(bounded_diagnostic(&error.message, redaction));
        }
        Some(with_sandbox_write_attribution(
            declared_failure_diagnostic(
                envelope_status.as_deref().unwrap_or("unknown"),
                declared_failure.as_ref(),
                redaction,
            ),
            sandbox_write_diagnostic.as_deref(),
        ))
    } else if spec.require_response_envelope
        && let Some(error) = response_envelope_error.clone()
    {
        Some(with_sandbox_write_attribution(
            error,
            sandbox_write_diagnostic.as_deref(),
        ))
    } else if completion_protocol_violation {
        // Ordered last on purpose: an activity that opted into the content
        // contract already produced a strictly more specific diagnostic above,
        // and the two conditions largely overlap. This branch is what the
        // remaining activities — the ones that only ever had the advisory
        // parse — now report instead of silently checkpointing success.
        completion_envelope_error
            .clone()
            .map(|error| with_sandbox_write_attribution(error, sandbox_write_diagnostic.as_deref()))
    } else {
        None
    };
    // [ORB-17288] A crew that sets `env` is its own provider account: its
    // provider failure names that account, so the hold or exclusion it
    // places stays on that crew.
    let account = spec.crew_account.as_deref();
    let message = match account {
        Some(account) => message.map(|message| with_failed_account(&message, account)),
        None => message,
    };

    if observed_limit.is_some() {
        failure_class = Some(ProviderFailureClass::Limit);
    }
    CompletionFailure {
        message,
        failure_class,
        failure_code: if model_refusal.is_some() {
            Some(if provider == Provider::Antigravity {
                StepFailureCode::AntigravityModelAccessRefused
            } else {
                StepFailureCode::MuseModelAccessRefused
            })
        } else {
            declared_failure_code(declared_failure.as_ref()).filter(|code| {
                !matches!(
                    code,
                    StepFailureCode::MuseModelAccessRefused
                        | StepFailureCode::AntigravityModelAccessRefused
                        | StepFailureCode::ClaimedPrimaryCheckoutMoved
                        | StepFailureCode::ImageNotSeen
                )
            })
        },
        declared_failure_evidence,
        observed_limit,
    }
}
