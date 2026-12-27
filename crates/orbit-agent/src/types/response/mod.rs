pub(in crate::types) mod envelope;
mod limit;
mod malformed;
pub(in crate::types) mod protocol_schema;
mod tool_calls;
mod trace;
pub(in crate::types) mod usage;
pub(in crate::types) mod wrapper;

use orbit_common::OrbitError;
use orbit_types::telemetry::ToolCallTrace;
use serde_json::Value;

pub use envelope::{
    DeclaredResponseFailure, IMPLEMENTATION_INCOMPLETE_CODE, IncompleteContinuationRequest,
    ParsedStdout, is_missing_envelope_violation, is_success_carrying_error_violation,
};
pub use limit::{provider_usage_limit, provider_usage_limit_details};
pub use protocol_schema::{response_envelope_json_schema, response_envelope_json_schema_arg};
pub(crate) use usage::request_usage;
pub use wrapper::provider_invocation_diagnostic;

/// Phrases a provider CLI prints in its own failure diagnostics when
/// it cannot authenticate. Lowercase, matched case-insensitively [ORB-13941].
const PROVIDER_AUTH_FAILURE_PHRASES: &[&str] = &[
    "authentication failed",
    "failed to authenticate",
    "authentication required",
    "authentication_error",
    "not authenticated",
    "unauthenticated",
    "not logged in",
    "not signed in",
    "please log in",
    "please login",
    "login required",
    "oauth session expired",
    "oauth token revoked",
    "token expired",
    "unauthorized",
    "no authentication information found",
    "invalid api key",
    "invalid_api_key",
    "api key not valid",
    "api key is not scoped to a workspace",
];

/// Phrases a provider CLI prints in its own failure diagnostics when the
/// selected model has no capacity to serve the turn. Lowercase, matched
/// case-insensitively. Codex: `Selected model is at capacity. Please try a
/// different model.` [ORB-14149]
const PROVIDER_CAPACITY_PHRASES: &[&str] = &["model is at capacity"];

/// Phrases a provider CLI prints in its own failure diagnostics when its
/// account is out of quota/billing credit. Lowercase, matched
/// case-insensitively. Codex: `Quota exceeded. Check your plan and billing
/// details.`; Claude Code: `Credit balance is too low` [ORB-24803]. Generic
/// quota errors can describe timed API limits or host disk exhaustion and do
/// not establish a billing failure.
const PROVIDER_QUOTA_PHRASES: &[&str] = &[
    "quota exceeded. check your plan and billing details.",
    "credit balance is too low",
];

/// Phrases a provider CLI prints in its own failure diagnostics when its
/// content policy refused the turn. Lowercase, matched case-insensitively.
/// Codex: `This content was flagged for possible cybersecurity risk.`; Claude
/// Code: `… appears to violate our Usage Policy …` [ORB-14266]
const PROVIDER_REFUSAL_PHRASES: &[&str] = &[
    "content was flagged",
    "prompt was flagged",
    "flagged for possible",
    "flagged as potentially violating",
    "violate our usage policy",
    "violates our usage policy",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInvocationSpec {
    pub program: String,
    pub args: Vec<String>,
    /// The prompt bytes the provider must receive: on stdin unless
    /// `prompt_file_flag` names a file transport.
    pub stdin: Vec<u8>,
    pub required_env_vars: &'static [&'static str],
    /// Environment entries the provider pins for every invocation. They are
    /// applied over the `[execution.env]` allowlist, so an outer process
    /// cannot forward a different value.
    pub fixed_env: &'static [(&'static str, &'static str)],
    /// For a CLI that cannot read its prompt from stdin: the flag that takes
    /// a prompt file path. The runner then writes `stdin` to a private
    /// regular file in the run's scratch directory, appends `<flag> <path>`
    /// to argv, sends nothing on stdin, and deletes the file when the
    /// invocation ends, so the prompt never reaches argv. [ORB-16577]
    pub prompt_file_flag: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentResponseStatus {
    Success,
    Failed,
    Timeout,
}

type ResponseParseResult = Result<
    (
        orbit_types::workflow::AgentResponseEnvelope,
        AgentResponseStatus,
        orbit_types::telemetry::InvocationTrace,
    ),
    OrbitError,
>;

type JsonMap = serde_json::Map<String, Value>;

#[derive(Default)]
struct ToolCallCollector {
    calls: Vec<ToolCallTrace>,
    by_id: std::collections::HashMap<String, usize>,
}

pub(crate) fn tool_calls_in_documents(documents: &[Value]) -> Vec<ToolCallTrace> {
    tool_calls::extract_tool_calls(documents)
}

/// Whether a provider's own failure text says it could not authenticate, so
/// the provider is unusable on this host until an operator signs it in again.
///
/// Pass only text the provider wrote about itself — its stderr, terminal
/// error or structured failure — never the agent's transcript, where a tool's own login failure
/// would read the same.
#[must_use]
pub fn provider_authentication_failure(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    PROVIDER_AUTH_FAILURE_PHRASES
        .iter()
        .any(|phrase| text.contains(phrase))
}

/// Whether a provider's own failure text says its account's quota/billing
/// is exhausted, so the provider is unavailable on that account until an
/// operator restores credit or billing.
///
/// Pass only text the provider wrote about itself, as for
/// [`provider_authentication_failure`]. This is distinct from
/// [`provider_usage_limit`]: an explicit usage-limit phrase takes precedence
/// over the billing diagnostic so its reset remains available to scheduling.
#[must_use]
pub fn provider_quota_exceeded(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    !provider_usage_limit(&text)
        && PROVIDER_QUOTA_PHRASES
            .iter()
            .any(|phrase| text.contains(phrase))
}

/// Whether a provider's own failure text says the selected model is at
/// capacity, so retrying the same model immediately cannot succeed.
///
/// Pass only text the provider wrote about itself, as for
/// [`provider_authentication_failure`].
#[must_use]
pub fn provider_capacity_exhausted(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    PROVIDER_CAPACITY_PHRASES
        .iter()
        .any(|phrase| text.contains(phrase))
}

/// Whether a provider's own failure text says its content policy refused
/// the turn, so the same provider would refuse a retry of the same task.
///
/// Pass only text the provider wrote about itself, as for
/// [`provider_authentication_failure`].
#[must_use]
pub fn provider_content_refusal(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    PROVIDER_REFUSAL_PHRASES
        .iter()
        .any(|phrase| text.contains(phrase))
}
