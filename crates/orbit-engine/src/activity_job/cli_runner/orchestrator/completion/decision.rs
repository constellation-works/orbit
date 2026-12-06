//! Success, incomplete-work continuation and response-correction decisions.
//!
//! Each reads the same [`ProviderTerminal`] and [`EnvelopeFacts`] and shares
//! [`ProviderTerminal::classified_stop`]. What differs between them is the
//! admission each function states.

use orbit_agent::{
    IncompleteContinuationRequest, ParsedStdout, antigravity_background_task_diagnostic,
    antigravity_terminal_error_diagnostic, is_missing_envelope_violation,
    is_success_carrying_error_violation, provider_invocation_diagnostic,
};
use orbit_common::security::redaction::PatternRedactor;
use orbit_types::workflow::activity_job::{AgentLoopSpec, Provider};
use serde_json::Value;
use std::time::Duration;

use super::frames::{PROVIDER_FAILURE_PREDICATES, provider_reported, provider_reported_failure};
use super::observation::{EnvelopeFacts, ProviderTerminal};
use crate::activity_job::cli_runner::orchestrator::response_correction;
use crate::activity_job::cli_runner::stdout_preview::{
    FINAL_MESSAGE_LIMIT_BYTES, bounded_assistant_message, bounded_redacted_text,
};
use crate::activity_job::cli_runner::supervisor::CapturedOutput;

/// The process facts both response corrections read beside the shared
/// observations.
pub(super) struct ReplyFacts<'a> {
    pub(super) spec: &'a AgentLoopSpec,
    pub(super) provider: Provider,
    pub(super) stdout: &'a CapturedOutput,
    pub(super) stderr: &'a CapturedOutput,
    pub(super) stderr_text: &'a str,
    pub(super) trace_stdout_text: &'a str,
    pub(super) envelope: &'a ParsedStdout<'a>,
    pub(super) exit_code: Option<i32>,
    pub(super) timed_out: bool,
    pub(super) stalled: bool,
    pub(super) duration: Duration,
    pub(super) sandbox_write_diagnostic: Option<&'a str>,
    pub(super) redaction: &'a PatternRedactor,
}

/// The step succeeded: a clean exit no provider terminal, spent budget or
/// declared failure contradicts, and, where the activity requires it, a valid
/// response envelope.
///
/// Two orthogonal contracts. `require_completion_envelope` gates step
/// completion and its status outcome; `require_response_envelope` additionally
/// gates the envelope's *content* for activities whose downstream templates
/// consume it (ADR-0224 / L-0087); outside that opt-in, parsing stays advisory.
pub(super) fn succeeded(
    spec: &AgentLoopSpec,
    exit_success: bool,
    terminal: &ProviderTerminal,
    envelope: &EnvelopeFacts,
) -> bool {
    exit_success
        && !terminal.blocks_completion()
        && !envelope.protocol_violation
        && !envelope.print_timeout_reached
        && !envelope.status_failure
        && (!spec.require_response_envelope || envelope.response_valid)
}

/// [ORB-21837] The typed unfinished-work signal, read only when the declared
/// `failed` token is the step's sole failure: a clean exit with a complete
/// envelope and no provider, limit, refusal or budget failure. The continuation
/// loop in the dispatch entry decides admission.
pub(super) fn continuation_request(
    spec: &AgentLoopSpec,
    exit_success: bool,
    terminal: &ProviderTerminal,
    envelope: &EnvelopeFacts,
) -> Option<IncompleteContinuationRequest> {
    (spec.incomplete_continuation.is_some()
        && envelope.status_failure
        && exit_success
        && !terminal.blocks_completion()
        && !envelope.print_timeout_reached)
        .then(|| {
            envelope
                .declared_failure
                .as_ref()
                .and_then(|failure| failure.continuation.clone())
        })
        .flatten()
}

/// The request for a corrected reply, when one of the two correction paths
/// admits it. The correction loop in the dispatch entry decides admission.
pub(super) fn response_correction_request(
    facts: &ReplyFacts<'_>,
    terminal: &ProviderTerminal,
    envelope: &EnvelopeFacts,
) -> Option<Value> {
    formatting_terminal_correction(facts, terminal, envelope)
        .or_else(|| rejected_reply_correction(facts, terminal, envelope))
}

/// [ORB-22426] [ORB-22427] The reply the parser rejected, read only when that
/// rejection is the step's sole failure. A parse error exists only for a clean
/// exit. Any failure frame the provider wrote, even one no reader recognizes,
/// rules it out: the turn may have ended for that reason rather than for its
/// formatting.
fn rejected_reply_correction(
    facts: &ReplyFacts<'_>,
    terminal: &ProviderTerminal,
    envelope: &EnvelopeFacts,
) -> Option<Value> {
    let admitted = facts.spec.response_correction.is_some()
        && facts.spec.require_response_envelope
        && !terminal.turn_ended()
        && !envelope.print_timeout_reached
        && !envelope.status_failure
        && !provider_reported_failure(facts.provider.as_str(), facts.stdout.protocol_bytes());
    if !admitted {
        return None;
    }
    let error = envelope.parse_error.as_deref()?;
    let (rejection, reply, truncated) = if is_success_carrying_error_violation(error) {
        if envelope.protocol_violation {
            return None;
        }
        let reply = facts.envelope.peek_response_envelope()?.to_string();
        let reply =
            bounded_redacted_text(&reply, facts.redaction, false, FINAL_MESSAGE_LIMIT_BYTES);
        (
            response_correction::CONTRADICTORY_REPLY,
            reply.text,
            reply.truncated,
        )
    } else {
        // The generic refusal alone is not enough: the reply below must be what
        // ended the turn, not what a lost capture, a denied write or a provider
        // failure left behind.
        let clean_omission = is_missing_envelope_violation(error)
            && !facts.stdout.truncated()
            && facts.sandbox_write_diagnostic.is_none()
            && !provider_reported_ending(facts);
        if !clean_omission {
            return None;
        }
        let reply = bounded_assistant_message(
            facts.provider,
            facts.stdout.protocol_bytes(),
            facts.redaction,
            FINAL_MESSAGE_LIMIT_BYTES,
        )
        .filter(|reply| !is_provider_frame(&reply.text))?;
        (
            response_correction::MISSING_ENVELOPE,
            reply.text,
            reply.truncated,
        )
    };
    Some(serde_json::json!({
        "rejection": rejection,
        "rejected_reply": reply,
        "rejected_reply_truncated": truncated,
    }))
}

/// A failed process remains failed. Only this provider-owned formatting
/// terminal may ask the existing read-only loop for a fresh answer. Do not
/// project prior StructuredOutput tool arguments, or treat a partial stream as
/// proof that nothing else ended the invocation.
///
/// Unlike the rejected-reply path it requires exit 1 with an intact stderr
/// and the terminal itself, and it does not ask whether the provider reported a
/// failure: the terminal is that report.
fn formatting_terminal_correction(
    facts: &ReplyFacts<'_>,
    terminal: &ProviderTerminal,
    envelope: &EnvelopeFacts,
) -> Option<Value> {
    let admitted = facts.spec.response_correction.is_some()
        && facts.spec.require_response_envelope
        && facts.exit_code == Some(1)
        && !facts.timed_out
        && !facts.stalled
        && !facts.stderr.truncated()
        && !facts.stderr_text.to_ascii_lowercase().contains("api error")
        && facts.sandbox_write_diagnostic.is_none()
        && !terminal.classified_stop()
        && !envelope.status_failure;
    let diagnostic = terminal
        .structured_output_exhaustion
        .as_ref()
        .filter(|_| admitted)?;
    if provider_reported_ending(facts)
        || provider_invocation_diagnostic(facts.trace_stdout_text, facts.stderr_text).is_some()
    {
        return None;
    }
    Some(serde_json::json!({
        "rejection": response_correction::STRUCTURED_OUTPUT_EXHAUSTED,
        "rejected_reply": diagnostic,
        // There is no accepted answer to copy: the terminal diagnostic is
        // all this request carries, and the whole result must be supplied.
        "rejected_reply_truncated": true,
    }))
}

/// Did the provider say why an exit 0 ended without an envelope, in text no
/// failure frame carries [ORB-22427]? A corrected reply cannot change any of
/// these, so they keep their own failure.
fn provider_reported_ending(facts: &ReplyFacts<'_>) -> bool {
    let provider = facts.provider;
    let stdout = facts.stdout.protocol_bytes();
    antigravity_terminal_error_diagnostic(provider, stdout).is_some()
        || antigravity_background_task_diagnostic(provider, stdout, facts.duration, str::to_string)
            .is_some()
        || PROVIDER_FAILURE_PREDICATES.into_iter().any(|matches| {
            provider_reported(provider.as_str(), stdout, facts.stderr_text, None, matches).is_some()
        })
}

/// Is `message` a provider's own frame rather than anything the agent wrote?
/// The assistant-message reader falls back to the whole document when a wrapper
/// holds no answer [ORB-22427].
fn is_provider_frame(message: &str) -> bool {
    serde_json::from_str::<Value>(message).is_ok_and(|value| value.get("type").is_some())
}
