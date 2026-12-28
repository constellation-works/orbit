//! Provider CLI adapters and stdout projection helpers.
//!
//! Adapters build command descriptors and stdin envelopes that the engine
//! executes through `orbit-exec`.

pub(crate) mod antigravity;
pub(crate) mod claude;
pub(crate) mod codex;
mod common;
pub(crate) mod copilot;
pub(crate) mod gemini;
pub(crate) mod grok;
mod long_prompt;
pub(crate) mod muse;
pub(crate) mod ollama;
pub(crate) mod registry;
mod usage_window;

use orbit_types::telemetry::{InvocationTrace, ToolCallTrace};
use orbit_types::workflow::activity_job::Provider;
use serde_json::Value;
use std::borrow::Cow;

use crate::types::AgentInvocationSpec;

pub use antigravity::{
    ANTIGRAVITY_THIRD_PARTY_FAMILIES, antigravity_background_task_diagnostic,
    antigravity_print_timeout_diagnostic, antigravity_terminal_error_diagnostic,
    antigravity_terminal_rejects_model, apply_antigravity_print_timeout,
};
pub use long_prompt::provider_long_prompt_requests;
pub use muse::{
    muse_call_chain_server_exhausted, muse_terminal_failure_diagnostic, muse_terminal_rejects_model,
};
pub use usage_window::{ProviderUsageSnapshot, provider_usage_snapshot, provider_usage_windows};

/// Builds the `AgentInvocationSpec` for a provider, combining CLI args and stdin.
/// Every runtime shares this structure; callers set provider-specific env and
/// prompt-file fields afterward.
pub(crate) fn build_invocation_spec(
    required_env_vars: &'static [&'static str],
    command: String,
    args: Vec<String>,
    stdin: Vec<u8>,
) -> AgentInvocationSpec {
    AgentInvocationSpec {
        program: command,
        args,
        stdin,
        required_env_vars,
        fixed_env: &[],
        prompt_file_flag: None,
    }
}

/// Whether the provider's CLI runtime supports resuming a conversation from a
/// `conversation_ref`.
pub fn provider_supports_continuity(provider: Provider) -> bool {
    let registry = registry::ProviderRegistry::default();
    let name = provider.as_str();
    registry
        .factory_for_provider(name)
        .or_else(|_| registry.factory_for_cli(name))
        .and_then(|factory| {
            let config = crate::types::AgentConfig {
                command: name.to_string(),
                model: None,
                reasoning_effort: None,
                provider_key: factory.key(),
                provider_options: factory.options_from_config(&std::collections::HashMap::new())?,
            };
            registry::resolve_runtime(&registry, &config)
        })
        .is_ok_and(|runtime| runtime.supports_continuity())
}

/// Normalize a provider's raw stdout for invocation tracing and diagnostics.
///
/// Most providers emit their Orbit envelope directly and are returned
/// borrowed and unchanged. Provider adapters remove input echoes and
/// unsupported control-plane frames while retaining the provider-authored
/// material needed for telemetry. Response/status projection applies the
/// stricter [`project_cli_response`] boundary afterward.
/// [ORB-10946] [ORB-10945] [ORB-11295] [ORB-16577]
///
/// Normalization is a per-provider accommodation, and "read stdout as-is"
/// is what every provider without a named arm needs.
pub fn normalize_cli_stdout<'a>(provider: Provider, stdout: &'a [u8]) -> Cow<'a, [u8]> {
    match provider {
        // [ORB-14696] Claude's message stream reduces to its `result` frames
        // so per-message usage is never summed into the run's totals. When a
        // multi-result stream carries `model_usage_since_last_result`, all
        // `result` frames stay so trace extraction sums each result's delta;
        // otherwise only the terminal `result` stays.
        Provider::Claude => claude::normalize_claude_stdout(stdout)
            .map_or_else(|| Cow::Borrowed(stdout), Cow::Owned),
        Provider::Copilot => Cow::Owned(copilot::normalize_copilot_stdout(stdout)),
        Provider::Antigravity => Cow::Owned(antigravity::normalize_antigravity_stdout(stdout)),
        Provider::Muse => Cow::Owned(muse::normalize_muse_stdout(stdout)),
        // A streaming-json capture reduces to the `end` event's spend fields
        // so per-response `usage` lines are not added to that total. Tool
        // calls stay on the raw stream; [`assign_recorded_tool_calls`] reads
        // them. A json wrapper is unchanged.
        Provider::Grok => {
            grok::normalize_grok_stdout(stdout).map_or_else(|| Cow::Borrowed(stdout), Cow::Owned)
        }
        Provider::Codex
        | Provider::Gemini
        | Provider::Ollama
        | Provider::OpenaiCompat
        | Provider::Cursor
        | Provider::Pi
        | Provider::Opencode => Cow::Borrowed(stdout),
    }
}

/// Tool calls the answer and usage reductions drop.
///
/// `None` leaves the calls parsed from normalized stdout in place. Codex
/// `file_change` frames are in that stdout, so Codex returns `None`.
pub fn recorded_tool_calls(provider: Provider, stdout: &[u8]) -> Option<Vec<ToolCallTrace>> {
    match provider {
        Provider::Claude => claude::recorded_claude_tool_calls(stdout),
        Provider::Muse => muse::recorded_muse_tool_calls(stdout),
        Provider::Grok => grok::recorded_grok_tool_calls(stdout),
        Provider::Antigravity | Provider::Gemini => {
            antigravity::recorded_antigravity_tool_calls(stdout)
        }
        Provider::Codex
        | Provider::Copilot
        | Provider::Ollama
        | Provider::OpenaiCompat
        | Provider::Cursor
        | Provider::Pi
        | Provider::Opencode => None,
    }
}

/// Replace `trace.tool_calls` when [`recorded_tool_calls`] has a provider
/// reading. Usage, model and cost on `trace` stay as normalized stdout
/// parsed them.
pub fn assign_recorded_tool_calls(provider: Provider, stdout: &[u8], trace: &mut InvocationTrace) {
    if let Some(calls) = recorded_tool_calls(provider, stdout) {
        trace.tool_calls = calls;
    }
}

/// Expose only provider-attributed assistant answer content to Orbit's
/// response-envelope projection.
///
/// Invocation traces and diagnostics continue to use [`normalize_cli_stdout`]
/// so usage, tool traffic, and provider failures remain observable. Codex,
/// Copilot, and Grok need a narrower view because their provider wrappers can
/// carry reasoning and tool payloads that may quote an unrelated Orbit
/// envelope. Other providers retain their existing normalized response
/// boundary.
/// [ORB-11348]
pub fn project_cli_response<'a>(provider: Provider, stdout: &'a [u8]) -> Cow<'a, [u8]> {
    match provider {
        Provider::Codex => {
            codex::project_codex_response(stdout).map_or_else(|| Cow::Borrowed(stdout), Cow::Owned)
        }
        Provider::Copilot => Cow::Owned(copilot::project_copilot_response(stdout)),
        Provider::Grok => {
            grok::project_grok_response(stdout).map_or_else(|| Cow::Borrowed(stdout), Cow::Owned)
        }
        // [ORB-16597] Only a completed terminal's text is Muse's answer; a
        // failed terminal's text is failure prose for diagnostics, never an
        // envelope.
        Provider::Muse => Cow::Owned(muse::project_muse_response(stdout)),
        // [ORB-14696] Claude's answer projection always keeps only the
        // terminal `result` frame, even when trace normalization retained
        // earlier `result` frames to sum `model_usage_since_last_result`.
        Provider::Claude => claude::project_claude_response(stdout)
            .map_or_else(|| Cow::Borrowed(stdout), Cow::Owned),
        Provider::Gemini
        | Provider::Ollama
        | Provider::OpenaiCompat
        | Provider::Antigravity
        | Provider::Cursor
        | Provider::Pi
        | Provider::Opencode => normalize_cli_stdout(provider, stdout),
    }
}

/// The newest assistant message `stdout` carries, or `None` when it has none.
///
/// Starts from the provider's answer projection, so tool traffic, reasoning,
/// and input echoes never count as a message. Claude's message stream is the
/// exception: it is read whole, since only its `assistant` text and `result`
/// frames are recognized. Within it, the newest recognized
/// frame wins: an Orbit response envelope (returned verbatim), a `result`
/// wrapper, or an `assistant` message's text blocks. Output that is not JSON
/// at all is itself the message. The text is unbounded; callers bound it.
pub fn latest_assistant_message(provider: Provider, stdout: &[u8]) -> Option<String> {
    // [ORB-14696] Claude's answer projection keeps only the terminal `result`,
    // which a running agent has not written yet; its assistant messages are
    // the newest text until then.
    let answer = if provider == Provider::Claude {
        Cow::Borrowed(stdout)
    } else {
        project_cli_response(provider, stdout)
    };
    let text = String::from_utf8_lossy(answer.as_ref());
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    // A single wrapper document (`--output-format json`), or a projection that
    // already reduced the stream to the answer text.
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return Some(message_from_document(&value, text).unwrap_or_else(|| text.to_string()));
    }
    let mut saw_json = false;
    for line in text.lines().rev() {
        let line = line.trim();
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        saw_json = true;
        if let Some(message) = message_from_document(&value, line) {
            return Some(message);
        }
    }
    (!saw_json).then(|| text.to_string())
}

fn message_from_document(value: &Value, raw: &str) -> Option<String> {
    let object = value.as_object()?;
    if object.contains_key("schemaVersion") && object.contains_key("status") {
        return Some(raw.to_string());
    }
    match object.get("type").and_then(Value::as_str)? {
        "result" => object
            .get("result")
            .and_then(Value::as_str)
            .filter(|result| !result.trim().is_empty())
            .map(str::to_string)
            .or_else(|| {
                object
                    .get("structured_output")
                    .filter(|output| output.is_object())
                    .map(Value::to_string)
            }),
        "assistant" => {
            let text = object
                .get("message")
                .and_then(|message| message.get("content"))
                .and_then(Value::as_array)?
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            (!text.trim().is_empty()).then_some(text)
        }
        _ => None,
    }
}
