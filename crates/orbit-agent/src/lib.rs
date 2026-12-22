//! Provider CLI runtimes, response projections and audit contracts for Orbit.

#![deny(clippy::print_stderr, clippy::print_stdout)]
// Existing provider APIs lack caller-facing docs, so this crate opts out of `missing_docs`.
#![allow(missing_docs)]
// Unit tests use unwrap/expect for fixture setup; production call sites remain linted.
#![cfg_attr(test, allow(clippy::expect_used, clippy::unwrap_used))]
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

mod agent;
pub mod loop_engine;
pub mod providers;
mod runtime;
mod types;

pub use agent::Agent;
pub use providers::{
    ANTIGRAVITY_THIRD_PARTY_FAMILIES, antigravity_background_task_diagnostic,
    antigravity_print_timeout_diagnostic, antigravity_terminal_error_diagnostic,
    antigravity_terminal_rejects_model, apply_antigravity_print_timeout,
    assign_recorded_tool_calls, latest_assistant_message, muse_call_chain_server_exhausted,
    muse_terminal_failure_diagnostic, muse_terminal_rejects_model, normalize_cli_stdout,
    project_cli_response, provider_long_prompt_requests, provider_supports_continuity,
    provider_usage_snapshot, provider_usage_windows, recorded_tool_calls,
};
pub use types::AgentConfig;
pub use types::{AgentRequest, AgentResponseStatus};
pub use types::{
    DeclaredResponseFailure, IMPLEMENTATION_INCOMPLETE_CODE, IncompleteContinuationRequest,
    ParsedStdout, is_missing_envelope_violation, is_success_carrying_error_violation,
    provider_authentication_failure, provider_capacity_exhausted, provider_content_refusal,
    provider_invocation_diagnostic, provider_quota_exceeded, provider_usage_limit,
    provider_usage_limit_details, response_envelope_json_schema, response_envelope_json_schema_arg,
};
