//! The audit `role` label a tool invocation is recorded under.

use orbit_common::EnvSnapshot;
use orbit_types::identity::{
    normalize_agent_family_for_model, normalize_optional_attribution_label,
};
use serde_json::Value;
use std::ffi::OsStr;

/// Resolve the audit `role` label for a tool invocation.
///
/// Runtime envelope identity (`ORBIT_AGENT_*`) is authoritative for agent
/// activities and overwrites any self-reported `model` field in tool JSON; an
/// explicit `--agent`/`--model` flag overrides the envelope, as in
/// `resolve_agent_identity`, and still outranks tool JSON. Manual CLI/MCP
/// calls without an envelope keep the legacy input/flag precedence (tool JSON
/// `model`, then flags).
pub fn audit_role_label(
    env: &EnvSnapshot,
    input: &Value,
    agent_override: Option<&str>,
    model_override: Option<&str>,
) -> String {
    let (input_agent, input_model) = read_input_identity(input);
    let env_agent = env_non_blank(env.orbit_agent_name());
    let env_model = env_non_blank(env.orbit_agent_model());
    let has_input_identity = input_agent.is_some() || input_model.is_some();
    let flag_agent = trimmed_non_blank(agent_override);
    let flag_model = trimmed_non_blank(model_override);
    let has_flag_identity = flag_agent.is_some() || flag_model.is_some();
    let has_env_identity = env_agent.is_some() || env_model.is_some();
    let (agent, model) = if has_env_identity && !has_flag_identity {
        let agent = normalize_agent_family_for_model(env_agent.as_deref(), env_model.as_deref())
            .ok()
            .flatten()
            .or(env_agent);
        (agent.clone(), agent)
    } else if has_flag_identity && (has_env_identity || !has_input_identity) {
        (flag_agent, flag_model)
    } else if has_input_identity {
        (input_agent, input_model)
    } else {
        (env_agent, env_model)
    };
    finalize_audit_role_label(agent, model)
}

fn env_non_blank(value: Option<&OsStr>) -> Option<String> {
    value
        .and_then(OsStr::to_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned)
}

fn trimmed_non_blank(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn finalize_audit_role_label(agent: Option<String>, model: Option<String>) -> String {
    let agent = normalize_agent_family_for_model(agent.as_deref(), model.as_deref())
        .ok()
        .flatten()
        .or(agent);

    normalize_optional_attribution_label(model.as_deref().or(agent.as_deref()), model.as_deref())
        .unwrap_or_else(|| "agent".to_string())
}

fn read_input_identity(input: &Value) -> (Option<String>, Option<String>) {
    if let Value::Object(map) = input {
        let model = map
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        (None, model)
    } else {
        (None, None)
    }
}
