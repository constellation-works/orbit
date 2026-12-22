//! Tool-surface authorization and activity-policy denial recording on [`Host`].

use orbit_common::OrbitError;
use orbit_common::governance::authorization::{
    CallerCapabilities, CallerEnvelope, OperationSurface, governed_plugin_tool, governed_tool,
};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::ToolSessionContext;

use super::exec::tool_exec::CapabilityEnforcement;
use crate::base::policy::{DECISION_DIGEST_OPERATION_ID, DECISION_SUBMIT_OPERATION_ID};
use crate::host::Host;
use crate::stored::Stored;

impl crate::Host {
    /// Refuse a caller without the operation, leaving the success row to the
    /// handler that records its own decision. A denial is still recorded.
    pub fn refuse_tool_operation(
        &self,
        tool_name: &str,
        session_context: &ToolSessionContext,
        capability_enforcement: CapabilityEnforcement,
    ) -> Result<(), OrbitError> {
        self.authorize_tool_operation_recording(
            tool_name,
            session_context,
            capability_enforcement,
            false,
            None,
        )
    }
}

impl Stored {
    /// Keep activity-policy refusals queryable through the same authorization
    /// predicate as capability refusals, including tools with no governed row.
    pub fn record_activity_tool_policy_denial(
        &self,
        name: &str,
        reason: &str,
        session: &ToolSessionContext,
        enforcement: CapabilityEnforcement,
    ) {
        let envelope = self.tool_caller_envelope(session, enforcement);
        self.record_authorization_event(
            name,
            OperationSurface::Tool,
            &CallerCapabilities::resolve(&envelope),
            AuditEventStatus::Denied,
            Some(reason.to_string()),
            session.trace_id.as_deref(),
        );
    }

    /// The signals that decide a tool call made under `session`.
    ///
    /// A worker's session is the run dispatcher's and counts alone. A call
    /// this host answers for a plugin backend's child is the child's: this
    /// process's operator override, terminal and agent envelope are the
    /// spawning caller's and never decide it, and the routed session
    /// carries no grant, so plugin tool authorization alone names its
    /// caller an agent.
    fn tool_caller_envelope(
        &self,
        session: &ToolSessionContext,
        enforcement: CapabilityEnforcement,
    ) -> CallerEnvelope {
        if session.worker_invocation.is_some() {
            return CallerEnvelope::mcp_session(session);
        }
        if orbit_tools::plugin::answering_host_routed_callback() {
            return CallerEnvelope::routed_plugin_callback(session);
        }
        match enforcement {
            CapabilityEnforcement::Enforce => {
                CallerEnvelope::from_process_env(self.base().env(), session)
            }
            CapabilityEnforcement::McpSessionOnly => CallerEnvelope::mcp_session(session),
        }
    }
}

impl Host {
    /// Authorize a governed tool call.
    ///
    /// Called from `run_tool_with_context`, which every tool caller
    /// traverses: CLI `tool run`, the CLI's admin `run_tool` bypass, MCP
    /// `tools/call`, the dashboard, the v2 deterministic dispatcher, and agent
    /// loops. There is deliberately no second tool-side guard anywhere.
    ///
    /// An ungoverned tool has no operation-specific check, on any transport. A
    /// session that arrived over SSH is not a special case: it holds what its
    /// argv asked for, which is at least `agent` [ORB-12564].
    pub fn authorize_tool_operation(
        &self,
        tool_name: &str,
        session_context: &ToolSessionContext,
        capability_enforcement: CapabilityEnforcement,
    ) -> Result<(), OrbitError> {
        self.authorize_tool_operation_recording(
            tool_name,
            session_context,
            capability_enforcement,
            true,
            None,
        )
    }

    pub(crate) fn authorize_tool_operation_recording(
        &self,
        tool_name: &str,
        session_context: &ToolSessionContext,
        capability_enforcement: CapabilityEnforcement,
        record_success: bool,
        act_target: Option<&str>,
    ) -> Result<(), OrbitError> {
        // A plugin tool is authorized by the generic row for its manifest's
        // execution kind; every other tool by its own row, if it has one.
        let operation = match self.tool_registry().plugin_binding(tool_name) {
            Some(binding) => governed_plugin_tool(
                binding.execution_kind == orbit_types::plugin::PluginExecutionKind::Mutating,
                binding.agent_callable,
            ),
            None => match governed_tool(tool_name) {
                Some(operation) => operation,
                None => return Ok(()),
            },
        };
        // The broker executes an authenticated resident's right-gated operations
        // directly on the tool host. Every caller here must satisfy the row.
        // The decision channel's submission and digest (design
        // `docs/design/human-decision-channel/2_design.md` §3.3, §7):
        // their governed rows are operator-only, but the caller the rows
        // exist for — a registered channel plugin's backend — holds no
        // capability, only a host-issued callback session. An *identified*
        // callback passes this row and is decided by the checks that can
        // actually judge it: the callback allowlist at the tool entry (the
        // plugin must be granted this tool, under its session ceiling) and
        // the handler's registration binding (and, for submission, token
        // verification). Every other caller, agent sessions included, is
        // held to the row.
        if matches!(
            tool_name,
            DECISION_SUBMIT_OPERATION_ID | DECISION_DIGEST_OPERATION_ID
        ) && session_context.worker_invocation.is_none()
            && matches!(
                orbit_tools::plugin::resolve_plugin_callback_session(
                    self.base().env(),
                    &self.base().global_root()
                )?,
                orbit_tools::plugin::CallbackResolution::Identified(_)
            )
        {
            return Ok(());
        }
        let envelope = self
            .stored()
            .tool_caller_envelope(session_context, capability_enforcement);
        self.stored()
            .decide_recording(operation, envelope, record_success, act_target)
    }
}
