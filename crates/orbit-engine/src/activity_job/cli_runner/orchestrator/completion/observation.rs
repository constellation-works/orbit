//! Provider and envelope observations a finished invocation is judged on.
//!
//! The success verdict, the incomplete-work continuation, both response
//! corrections and the failure diagnostic read the same facts. They are
//! collected once here, so a new terminal shape is added to one value rather
//! than to each decision's boolean chain.

use orbit_agent::{
    DeclaredResponseFailure, ParsedStdout, muse_call_chain_server_exhausted,
    muse_terminal_failure_diagnostic,
};
use orbit_common::security::redaction::PatternRedactor;
use orbit_types::workflow::activity_job::{AgentLoopSpec, Provider};
use serde_json::Value;
use std::time::Duration;

use super::frames::{
    self, structured_provider_auth_error, structured_provider_quota_error,
    structured_provider_refusal,
};
use crate::activity_job::cli_runner::orchestrator::limit::structured_provider_limit;
use crate::activity_job::cli_runner::response_diagnostics::{
    bounded_diagnostic, completion_diagnostic, response_diagnostic,
};
use crate::activity_job::cli_runner::supervisor::CapturedOutput;

/// What the provider's own terminal frames reported, read once from the
/// retained protocol bytes.
pub(super) struct ProviderTerminal {
    /// [ORB-13941] An authentication failure frame.
    pub(super) auth_error: Option<String>,
    /// [ORB-24694] A quota/billing failure frame, whatever the exit code.
    pub(super) quota_error: Option<String>,
    /// [ORB-14266] A terminal refusal frame, whatever the exit code.
    pub(super) refusal: Option<String>,
    /// [ORB-14695] Claude's terminal error result for a usage limit.
    pub(super) limit: Option<String>,
    /// Claude's formatting-only terminal, absent on a truncated capture.
    pub(super) structured_output_exhaustion: Option<String>,
    /// [ORB-16597] A non-completed Muse terminal's own failure reason.
    pub(super) muse_failure: Option<String>,
    /// [F2026-12-346] A Muse terminal that says its call chain exhausted the
    /// wall-clock ceiling on server failures: the provider's server was down
    /// for the whole run, so the failure is provider-unavailable.
    pub(super) muse_call_chain_exhausted: bool,
    /// [ORB-24697] A provider `result` terminal's error subtype/reason, for
    /// naming a non-zero exit before its stderr tail.
    pub(super) result_terminal_error: Option<String>,
}

impl ProviderTerminal {
    pub(super) fn read(
        provider: &str,
        provider_enum: Provider,
        stdout: &CapturedOutput,
        redaction: &PatternRedactor,
    ) -> Self {
        let bytes = stdout.protocol_bytes();
        Self {
            auth_error: structured_provider_auth_error(provider, bytes),
            quota_error: structured_provider_quota_error(provider, bytes),
            refusal: structured_provider_refusal(provider, bytes),
            limit: structured_provider_limit(provider_enum, bytes),
            structured_output_exhaustion: (!stdout.truncated())
                .then(|| frames::claude_structured_output_exhaustion(provider, bytes))
                .flatten()
                .map(|diagnostic| bounded_diagnostic(&diagnostic, redaction)),
            muse_failure: muse_terminal_failure_diagnostic(provider_enum, bytes),
            muse_call_chain_exhausted: muse_call_chain_server_exhausted(provider_enum, bytes),
            result_terminal_error: frames::provider_result_terminal_error(provider, bytes),
        }
    }

    /// The provider ended the turn with an authentication, quota, refusal or
    /// usage-limit frame. No reply or exit code makes such a turn complete, and
    /// a corrected reply cannot change it.
    pub(super) fn classified_stop(&self) -> bool {
        self.auth_error.is_some()
            || self.quota_error.is_some()
            || self.refusal.is_some()
            || self.limit.is_some()
    }

    /// A classified stop, or a Muse terminal that did not complete.
    pub(super) fn turn_ended(&self) -> bool {
        self.classified_stop() || self.muse_failure.is_some()
    }

    /// The turn ended, or the provider's formatting terminal fired: no clean
    /// exit is a finished step.
    pub(super) fn blocks_completion(&self) -> bool {
        self.turn_ended() || self.structured_output_exhaustion.is_some()
    }
}

/// What the response and completion envelopes say, read once from the
/// envelope message and the parse of its result.
pub(super) struct EnvelopeFacts {
    /// The declared status, preferring the declared failure's own token.
    pub(super) status: Option<String>,
    pub(super) declared_failure: Option<DeclaredResponseFailure>,
    pub(super) response_valid: bool,
    /// The parser's rejection of a clean exit's reply, as the parser reported it.
    pub(super) parse_error: Option<String>,
    /// [`Self::parse_error`] redacted for display.
    pub(super) response_error: Option<String>,
    /// [ORB-10449] The step-completion protocol check on a clean exit. It is
    /// content-blind: it reads the envelope frame, never `result`/`error`.
    pub(super) completion_error: Option<String>,
    /// The activity requires the completion envelope and it is missing.
    pub(super) protocol_violation: bool,
    /// [ORB-10733] The required completion contract carries an explicit
    /// `failed`/`timeout` token.
    pub(super) status_failure: bool,
    /// [ORB-14683] A clean exit with no envelope that ran the whole provider
    /// print-timeout: a spent budget, not a yielded agent. [ORB-15206]
    pub(super) print_timeout_reached: bool,
}

impl EnvelopeFacts {
    pub(super) fn read(
        spec: &AgentLoopSpec,
        envelope: &ParsedStdout<'_>,
        parsed_result: Option<&Result<serde_json::Map<String, Value>, String>>,
        exit_success: bool,
        print_timeout: Option<Duration>,
        duration: Duration,
        redaction: &PatternRedactor,
    ) -> Self {
        let declared_failure = envelope.peek_declared_response_failure();
        let status = declared_failure
            .as_ref()
            .map(|failure| failure.status.clone())
            .or_else(|| envelope.peek_response_status());
        let parse_error = parsed_result
            .and_then(|result| result.as_ref().err())
            .cloned();
        let response_error = parse_error
            .as_ref()
            .map(|error| response_diagnostic(error, redaction));
        // Only meaningful on an otherwise-clean exit: a timeout or nonzero exit
        // already fails the step with a more specific message.
        let completion_error = exit_success
            .then(|| envelope.response_envelope_protocol_check())
            .and_then(Result::err)
            .map(|error| completion_diagnostic(&error.to_string(), redaction));
        let protocol_violation = spec.require_completion_envelope && completion_error.is_some();
        let print_timeout_reached = print_budget_exhausted(
            exit_success,
            completion_error.is_some(),
            print_timeout,
            duration,
        );
        // Only the token controls this; the envelope's result/error payload
        // stays advisory.
        let status_failure = spec.require_completion_envelope
            && completion_error.is_none()
            && matches!(status.as_deref(), Some("failed") | Some("timeout"));
        Self {
            status,
            declared_failure,
            response_valid: matches!(parsed_result, Some(Ok(_))),
            parse_error,
            response_error,
            completion_error,
            protocol_violation,
            status_failure,
            print_timeout_reached,
        }
    }
}

/// Inclusive provider-budget boundary, independent of envelope policy flags.
pub(in crate::activity_job::cli_runner::orchestrator) fn print_budget_exhausted(
    exit_success: bool,
    envelope_missing: bool,
    budget: Option<Duration>,
    elapsed: Duration,
) -> bool {
    exit_success && envelope_missing && budget.is_some_and(|budget| elapsed >= budget)
}
