//! Caller identity and input parsing for resident authority grants.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::authorization::agent_context_declared;
use orbit_common::governance::operation::OperationInput;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::ResidentRight;

use super::authority::ResidentGrantParams;
use crate::runtime::authorization::resolved_caller_capabilities;

/// What the tool layer knows about a grant caller. Whether it may widen
/// directly is decided here, never from input.
#[derive(Debug, Clone, Default)]
pub struct ResidentGrantCaller {
    /// The calling session; its capabilities, transport and worker binding
    /// decide whether the caller is the operator.
    pub session: ToolSessionContext,
    /// Agent identity the call carried.
    pub agent: Option<String>,
    /// Model the call carried.
    pub model: Option<String>,
    /// Orchestrator crew the session acts for.
    pub orchestrator: Option<String>,
}

impl ResidentGrantCaller {
    /// Whether this caller is the human operator on this host. An MCP
    /// session never is: a relay through a session is a request, whatever
    /// capability the session holds.
    pub(crate) fn is_native_operator(&self, env: &orbit_common::EnvSnapshot) -> bool {
        self.agent.is_none()
            && self.model.is_none()
            && self.orchestrator.is_none()
            && self.session.transport.is_none()
            && self.session.origin_session_id.is_none()
            && self.session.worker_invocation.is_none()
            && !agent_context_declared(env)
            && resolved_caller_capabilities(env, &self.session).contains(&McpCapability::Operator)
    }
}

/// `orbit.resident.grant`'s parsed input as one grant call's change.
pub(crate) fn resident_grant_params_from_input(
    input: &OperationInput,
) -> Result<ResidentGrantParams, OrbitError> {
    let deadline = input
        .optional_string("deadline")?
        .map(|value| {
            DateTime::parse_from_rfc3339(&value)
                .map(|at| at.with_timezone(&Utc))
                .map_err(|_| {
                    OrbitError::InvalidInput("`deadline` must be an RFC 3339 timestamp".into())
                })
        })
        .transpose()?;
    Ok(ResidentGrantParams {
        task_id: input.required_string("task_id")?,
        add: resident_rights_input(input, "add")?,
        workspaces: input
            .optional_string_list("workspaces")?
            .unwrap_or_default(),
        remove: resident_rights_input(input, "remove")?,
        drop_workspaces: input
            .optional_string_list("drop_workspaces")?
            .unwrap_or_default(),
        deadline,
        quote: input.optional_raw_string("quote")?,
    })
}

fn resident_rights_input(
    input: &OperationInput,
    field: &str,
) -> Result<Vec<ResidentRight>, OrbitError> {
    input
        .optional_string_list(field)?
        .unwrap_or_default()
        .iter()
        .map(|name| {
            ResidentRight::parse(name).ok_or_else(|| {
                OrbitError::InvalidInput(format!(
                    "unknown right `{name}` in `{field}`; rights are {}",
                    ResidentRight::NAMES
                ))
            })
        })
        .collect()
}
