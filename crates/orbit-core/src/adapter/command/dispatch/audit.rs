//! Audit correlation and agent identity: the trusted context and role label
//! a tool call is recorded under.

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_store::contract::{AuditCallKeyClaim, AuditCallState};
use orbit_tools::ReservationOwnerContext;
use orbit_types::identity::{
    normalize_agent_family_for_model, normalize_optional_attribution_label,
};
use orbit_types::task::ReservationOwnerMetadata;
use orbit_types::tool::ToolSessionContext;
use serde_json::Value;
use std::ffi::OsStr;

use super::execute::ToolEntryPoint;
use crate::app::exec::audit_role_label;
use crate::runtime::run_input::{
    managed_dispatch_context_from_env, managed_run_context_from_env,
    managed_run_context_run_id_from_env,
};

/// Trusted audit-correlation fields at the MCP/CLI dispatch seam.
#[derive(Debug, Default, Clone)]
pub struct AuditContext {
    pub session_id: Option<String>,
    pub task_id: Option<String>,
    pub job_run_id: Option<String>,
    pub activity_id: Option<String>,
    pub step_index: Option<i64>,
}

fn env_trimmed(value: Option<&OsStr>) -> Option<String> {
    value
        .and_then(OsStr::to_str)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn env_non_empty(value: Option<&OsStr>) -> Option<String> {
    value
        .and_then(OsStr::to_str)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn env_non_blank(value: Option<&OsStr>) -> Option<String> {
    value
        .and_then(OsStr::to_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned)
}

pub(super) fn resolve_audit_context(
    env: &EnvSnapshot,
    input: &Value,
    entry_point: ToolEntryPoint,
    session_context: Option<&ToolSessionContext>,
) -> AuditContext {
    fn input_str(input: &Value, key: &str) -> Option<String> {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    }

    if entry_point == ToolEntryPoint::Mcp {
        // The MCP entry point never reads model-authored tool JSON for
        // correlation; `session_context` is retained in the signature because
        // it is the trusted envelope the caller must hand over to reach it.
        let _ = session_context;
        return trusted_mcp_audit_context_with_env(env);
    }

    AuditContext {
        session_id: None,
        task_id: input_str(input, "task_id").or_else(|| env_trimmed(env.orbit_task_id())),
        job_run_id: input_str(input, "job_run_id")
            .or_else(|| input_str(input, "run_id"))
            .or_else(|| env_trimmed(env.orbit_run_id())),
        activity_id: input_str(input, "activity_id")
            .or_else(|| env_trimmed(env.orbit_activity_id())),
        step_index: input
            .get("step_index")
            .and_then(Value::as_i64)
            .or_else(|| env_trimmed(env.orbit_step_index()).and_then(|s| s.parse().ok())),
    }
}

/// Resolve MCP audit correlation exclusively from the managed process
/// envelope. Model-authored tool JSON and session audit metadata are not
/// correlation inputs.
pub fn trusted_mcp_audit_context(env: &orbit_common::EnvSnapshot) -> AuditContext {
    trusted_mcp_audit_context_with_env(env)
}

fn trusted_mcp_audit_context_with_env(env: &EnvSnapshot) -> AuditContext {
    if managed_dispatch_context_from_env(env) {
        AuditContext {
            session_id: env_trimmed(env.orbit_session_id()),
            task_id: env_trimmed(env.orbit_task_id()),
            job_run_id: managed_run_context_run_id_from_env(env),
            activity_id: env_trimmed(env.orbit_activity_id()),
            step_index: env_trimmed(env.orbit_step_index()).and_then(|value| value.parse().ok()),
        }
    } else {
        AuditContext::default()
    }
}

pub(super) fn reservation_owner_from_env(
    process_env: &orbit_common::EnvSnapshot,
) -> Option<ReservationOwnerContext> {
    managed_run_context_run_id_from_env(process_env).map(|owner_run_id| ReservationOwnerContext {
        owner_metadata: Some(ReservationOwnerMetadata {
            source: Some("orbit_cli".to_string()),
            ..Default::default()
        }),
        owner_run_id,
    })
}

pub(super) fn managed_run_context(process_env: &orbit_common::EnvSnapshot) -> bool {
    managed_run_context_from_env(process_env)
}

fn read_agent_identity_from_env(env: &EnvSnapshot) -> (Option<String>, Option<String>) {
    let agent = env_non_empty(env.orbit_agent_name());
    let model = env_non_empty(env.orbit_agent_model());
    (agent, model)
}

fn resolve_agent_identity(
    env: &EnvSnapshot,
    agent_override: Option<String>,
    model_override: Option<String>,
) -> Result<(Option<String>, Option<String>), OrbitError> {
    let (env_agent_name, env_model_name) = read_agent_identity_from_env(env);
    let has_override = agent_override
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
        || model_override
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
    let (agent, model) = if has_override {
        (agent_override, model_override)
    } else {
        (env_agent_name, env_model_name)
    };
    let agent = normalize_agent_family_for_model(agent.as_deref(), model.as_deref())?;
    // Preserve the dispatch-provided model separately from its normalized family.
    // Tool input is resolved later and cannot override this identity.
    Ok((agent, model))
}

pub(super) fn resolve_agent_identity_for_entry_point(
    env: &EnvSnapshot,
    entry_point: ToolEntryPoint,
    agent_override: Option<String>,
    model_override: Option<String>,
) -> Result<(Option<String>, Option<String>), OrbitError> {
    if entry_point == ToolEntryPoint::Mcp && !managed_run_context(env) {
        return Ok((None, None));
    }
    resolve_agent_identity(env, agent_override, model_override)
}

/// Resolve the audit role with the MCP trust boundary applied. Standalone MCP
/// calls are always `unverified`; an authenticated managed envelope may use
/// only its engine-provided identity and never caller JSON/flags.
pub fn audit_role_label_for_entry_point(
    env: &orbit_common::EnvSnapshot,
    input: &Value,
    agent_override: Option<&str>,
    model_override: Option<&str>,
    entry_point: ToolEntryPoint,
) -> String {
    audit_role_label_for_entry_point_with_env(
        env,
        input,
        agent_override,
        model_override,
        entry_point,
    )
}

pub(super) fn audit_role_label_for_entry_point_with_env(
    env: &EnvSnapshot,
    input: &Value,
    agent_override: Option<&str>,
    model_override: Option<&str>,
    entry_point: ToolEntryPoint,
) -> String {
    if entry_point != ToolEntryPoint::Mcp {
        return audit_role_label(env, input, agent_override, model_override);
    }
    if !managed_run_context(env) {
        return "unverified".to_string();
    }

    let env_agent = env_non_blank(env.orbit_agent_name());
    let env_model = env_non_blank(env.orbit_agent_model());
    let agent = normalize_agent_family_for_model(env_agent.as_deref(), env_model.as_deref())
        .ok()
        .flatten()
        .or(env_agent);
    normalize_optional_attribution_label(
        agent.as_deref().or(env_model.as_deref()),
        env_model.as_deref(),
    )
    .unwrap_or_else(|| "unverified".to_string())
}

/// Server-derived model recorded on an MCP tool audit row.
///
/// Order: the job's resolved model (a brokered run, else managed
/// `ORBIT_AGENT_MODEL`), else the session `--orchestrator` crew's configured
/// model, else MCP `clientInfo.name`. Tool-input `model` is not read. CLI
/// calls return `None`. The value is not an authenticated role.
pub(super) fn mcp_audit_session_model(
    env: &EnvSnapshot,
    entry_point: ToolEntryPoint,
    brokered_model: Option<&str>,
    orchestrator_model: Option<&str>,
    mcp_client_name: Option<&str>,
) -> Option<String> {
    if entry_point != ToolEntryPoint::Mcp {
        return None;
    }
    fn kept(value: Option<&str>) -> Option<String> {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    }
    if let Some(model) = kept(brokered_model) {
        return Some(model);
    }
    if managed_run_context(env) {
        let env_model = env.orbit_agent_model().and_then(OsStr::to_str);
        if let Some(model) = kept(env_model) {
            return Some(model);
        }
    }
    kept(orchestrator_model).or_else(|| kept(mcp_client_name))
}

/// The run's agent family as a brokered call carries it, taken from the
/// run's dispatch record rather than this process's environment. As for a
/// managed nested call, the family fills the model slot too.
pub(super) fn brokered_agent_identity(agent: Option<&str>, model: Option<&str>) -> Option<String> {
    normalize_agent_family_for_model(agent, model)
        .ok()
        .flatten()
        .or_else(|| agent.map(ToOwned::to_owned))
}

/// The audit role for a call a run's plugin broker executes, labelled from
/// the run's agent and model the way a managed envelope's identity is.
pub(super) fn brokered_role_label(agent: Option<&str>, model: Option<&str>) -> String {
    let family = brokered_agent_identity(agent, model);
    normalize_optional_attribution_label(family.as_deref().or(model), model)
        .unwrap_or_else(|| "agent".to_string())
}

/// What a host knows of one keyed call: the claim, and the state of the call
/// that holds it. A run's broker answers with it, and so does an owner asked
/// for a claimed worker's call.
pub(crate) fn call_claim_answer(claim: &AuditCallKeyClaim) -> Value {
    let mut call = serde_json::json!({
        "key": claim.key.key,
        "tool": claim.key.tool_name,
        "input_digest": claim.key.input_digest,
        "claimed_at": claim.claimed_at.to_rfc3339(),
        "execution_id": claim.execution_id,
        "state": claim.state.as_str(),
    });
    match &claim.state {
        AuditCallState::Completed {
            status,
            owner_finding,
        } => {
            call["status"] = serde_json::json!(status.to_string());
            if let Some(finding) = owner_finding {
                call["owner_finding"] = serde_json::json!(finding.as_str());
            }
        }
        AuditCallState::Unsettled { status } => {
            call["status"] = serde_json::json!(status.to_string());
        }
        AuditCallState::Pending | AuditCallState::Unresolved | AuditCallState::Unknown => {}
    }
    call
}
