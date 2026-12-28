//! Tool-surface authorization and activity-policy denial recording on [`Host`].

use orbit_common::OrbitError;
use orbit_common::governance::authorization::{
    CallerCapabilities, CallerEnvelope, CapabilityResolution, OperationSurface,
    TASK_LINK_DELIVERY_OPERATION_ID, governed_plugin_tool, governed_tool,
};
use orbit_types::identity::{RecordActor, RecordActorKind};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::{McpCapability, ToolSessionContext};

use super::exec::tool_exec::CapabilityEnforcement;
use crate::base::managed_env;
use crate::base::policy::{
    DECISION_DIGEST_OPERATION_ID, DECISION_SUBMIT_OPERATION_ID, caller_envelope,
};
use crate::host::Host;
use crate::stored::Stored;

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

    /// The signals that decide a tool call made under `session`. An MCP
    /// session's authority is what its server was started with, so the
    /// process envelope never decides one.
    fn tool_caller_envelope(
        &self,
        session: &ToolSessionContext,
        enforcement: CapabilityEnforcement,
    ) -> CallerEnvelope {
        let envelope = caller_envelope(self.base().env(), session);
        match (enforcement, envelope.resolution) {
            (CapabilityEnforcement::McpSessionOnly, CapabilityResolution::ProcessEnvelope) => {
                CallerEnvelope::mcp_session(session)
            }
            _ => envelope,
        }
    }
}

impl Host {
    /// Whether this host's `machine.delivery.agent_link` setting opens the
    /// delivery link operation, and nothing else, to this caller: an
    /// identified agent session that holds `agent` authority. `actor` is how
    /// the write records the caller.
    ///
    /// A managed run, a follower's worker, a routine, a plugin backend, the
    /// dashboard and a session that does not report its agent and model are
    /// never admitted. A caller that holds `operator` answers `false`: the
    /// operation's own row decides it, as without the setting.
    pub fn delivery_link_open_to(
        &self,
        session: &ToolSessionContext,
        actor: &RecordActor,
    ) -> Result<bool, OrbitError> {
        let env = self.base().env();
        let envelope = caller_envelope(env, session);
        if !matches!(
            envelope.resolution,
            CapabilityResolution::ProcessEnvelope | CapabilityResolution::SessionOnly
        ) {
            return Ok(false);
        }
        let caller = CallerCapabilities::resolve(&envelope);
        if !caller.grants().contains(&McpCapability::Agent)
            || caller.grants().contains(&McpCapability::Operator)
        {
            return Ok(false);
        }
        let managed = session.worker_invocation.is_some()
            || actor.job_run_id.is_some()
            || env.orbit_managed_run_context().is_some()
            || managed_env::managed_run_context_run_id_from_env(env).is_some();
        let identified = actor.actor_kind == RecordActorKind::AgentSession
            && actor.provider.is_some()
            && actor.model.is_some();
        if managed || !identified {
            return Ok(false);
        }
        let global_root = self.base().global_root();
        if !orbit_config::load_machine_delivery_settings(&global_root)?.agent_link {
            return Ok(false);
        }
        Ok(matches!(
            orbit_tools::plugin::resolve_plugin_callback_session(env, &global_root)?,
            orbit_tools::plugin::CallbackResolution::None
        ))
    }

    /// [`Self::delivery_link_open_to`], recording the admission in the audit
    /// trail when the setting opens the operation.
    pub fn admit_delivery_link_by_setting(
        &self,
        session: &ToolSessionContext,
        actor: &RecordActor,
    ) -> Result<bool, OrbitError> {
        if !self.delivery_link_open_to(session, actor)? {
            return Ok(false);
        }
        let envelope = caller_envelope(self.base().env(), session);
        self.stored().record_authorization_event(
            TASK_LINK_DELIVERY_OPERATION_ID,
            OperationSurface::Tool,
            &CallerCapabilities::resolve(&envelope),
            AuditEventStatus::Success,
            Some("admitted by the machine.delivery.agent_link setting".to_string()),
            session.trace_id.as_deref(),
        );
        Ok(true)
    }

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
