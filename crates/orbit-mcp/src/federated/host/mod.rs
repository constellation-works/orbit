//! The federated mux host: one MCP surface over many configured destinations.

mod routing;
mod surface;

use orbit_common::governance::authorization::{
    self, CallerCapabilities, CallerEnvelope, OperationSurface,
};
use orbit_common::protocol::tool_input::TOOL_INPUT_TRANSPORT_WRAPPER_KEYS;
use orbit_common::{HostRegistryCode, OrbitError};
use orbit_registry::hosts::{HostEntry, TaskPrefixRoute, TaskPrefixTable, unknown_task_prefix};
use orbit_types::tool::{
    McpToolAnnotations, McpToolDefinition, McpToolScope, ToolSchema, ToolSessionContext,
    mcp_advertised_tool_name, tool_operation_name,
};
use orbit_types::workspace::WorkspaceStatus;
use serde_json::{Map, Value, json};
use std::str::FromStr;
use std::sync::Arc;

use super::config::{Destination, MachineQualifiedSelector};
use super::descriptor::WorkspaceDescriptor;
use super::probe::{DestinationProbe, DestinationSnapshot, RoutedSession};
use super::task_route::{
    DecisionOwnerError, decision_raise_has_proposed_acts, decision_raise_owner,
    decision_raise_requested_host, decision_raise_task_targets, id_only_task_target,
    is_decision_raise_call,
};
use surface::{
    delivery_unreachable, destination_arguments, ensure_on_public_surface,
    federated_act_show_definition, federated_workspace_list_definition, listed_workspaces,
    rewrite_decision_raise_host,
};

pub use routing::HostWorkspaceSelector;
pub(super) use surface::{confirm_pinned_identity, tool_on_surface, workspace_selector};

/// Federated discovery stays session-unbound and is answered by the mux.
///
/// Every other advertised tool is delivered to the destination encoded in the
/// caller's host-qualified selector.
pub const FEDERATED_WORKSPACE_LIST_TOOL: &str = "orbit.workspace.list";

/// Arguments the mux rewrites or every destination accepts, so the
/// destination's advertised schema is not consulted for them. The transport
/// wrapper keys in `TOOL_INPUT_TRANSPORT_WRAPPER_KEYS` (among them
/// `task_list_compact`, which the mux stamps into a routed task-list call) are
/// exempt as well.
const MUX_OWNED_ARGUMENTS: [&str; 3] = ["workspace", "model", "action"];

/// Top-level keys marking a host-owned worker projection. Their fields are
/// the projection's, not the public schema's, and the destination
/// authenticates them. This mirrors the keys `check_worker_host_input`
/// (`orbit-runtime`) and `execute_worker_projection` (`orbit-core`) enforce;
/// no other `_`-prefixed key (including the `_meta` transport wrapper) is a
/// projection.
const HOST_OWNED_WORKER_PROJECTION_KEYS: [&str; 3] =
    ["_worker_read", "_worker_update", "_worker_steering"];

/// Names the local workspace holding a mirror of a task id, if one exists.
///
/// Routing never reads that mirror itself; the name only tells a caller whose
/// owner did not answer how to read it explicitly.
pub type LocalMirrorHint = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// An MCP host that aggregates operator-configured destinations.
pub struct FederatedMcpHost {
    destinations: Vec<Destination>,
    probe: Arc<dyn DestinationProbe>,
    /// Present when id-only task calls route by prefix. Without it every
    /// workspace-scoped call needs a host-qualified selector, which is the
    /// owner route a claimed worker or pull drain uses.
    task_prefixes: Option<TaskPrefixTable>,
    local_mirror: Option<LocalMirrorHint>,
    attention: super::attention_aggregate::AttentionFanout,
    #[cfg(feature = "test-support")]
    attention_clock: Option<super::attention_hop::FanoutClock>,
}

impl FederatedMcpHost {
    pub fn new(destinations: Vec<Destination>, probe: Arc<dyn DestinationProbe>) -> Self {
        Self {
            destinations,
            probe,
            task_prefixes: None,
            local_mirror: None,
            attention: super::attention_aggregate::AttentionFanout::default(),
            #[cfg(feature = "test-support")]
            attention_clock: None,
        }
    }

    /// The deadline, cursor lifetime and host names the attention fan-out uses.
    pub fn with_attention_fanout(
        mut self,
        fanout: super::attention_aggregate::AttentionFanout,
    ) -> Self {
        self.attention = fanout;
        self
    }

    /// Override the clock used for attention fan-out deadlines in deterministic
    /// boundary tests, draining hop progress until every hop finishes instead
    /// of timing out on wall-clock time.
    #[cfg(feature = "test-support")]
    pub fn with_attention_fanout_clock_for_test(
        mut self,
        clock: Arc<dyn Fn() -> std::time::Instant + Send + Sync>,
    ) -> Self {
        self.attention_clock = Some(clock);
        self
    }

    /// Route id-only task calls to the host their prefix names.
    pub fn with_task_prefix_routing(mut self, table: TaskPrefixTable) -> Self {
        self.task_prefixes = Some(table);
        self
    }

    /// Name a local mirror in the error when a prefix's host does not answer.
    pub fn with_local_mirror_hint(mut self, hint: LocalMirrorHint) -> Self {
        self.local_mirror = Some(hint);
        self
    }

    #[cfg(feature = "test-support")]
    pub(super) fn attention_clock(&self) -> Option<&super::attention_hop::FanoutClock> {
        self.attention_clock.as_ref()
    }

    pub(super) fn attention_fanout(&self) -> &super::attention_aggregate::AttentionFanout {
        &self.attention
    }

    pub(super) fn probe(&self) -> Arc<dyn DestinationProbe> {
        Arc::clone(&self.probe)
    }

    /// The configured destinations, in configured order.
    pub(super) fn destinations(&self) -> &[Destination] {
        &self.destinations
    }
}

impl crate::McpHost for FederatedMcpHost {
    fn list_mcp_tool_definitions(&self) -> Result<Vec<McpToolDefinition>, OrbitError> {
        let mut definitions = crate::canonical_mcp_tool_definitions()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        for definition in &mut definitions {
            if definition.schema.name == FEDERATED_WORKSPACE_LIST_TOOL {
                *definition = federated_workspace_list_definition();
            } else if definition.schema.name == crate::ACT_SHOW_TOOL {
                *definition = federated_act_show_definition();
            }
        }
        Ok(definitions)
    }

    fn call_tool(
        &self,
        name: &str,
        mut input: Value,
        session_context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        if let Some(canonical) = crate::internal_drain_name(name) {
            return self.refuse_internal_drain(canonical, input, session_context);
        }
        if name == FEDERATED_WORKSPACE_LIST_TOOL {
            return self.list_workspaces(&input);
        }
        if name == crate::ACT_SHOW_TOOL {
            return self.route_act_show(input, session_context);
        }
        orbit_tools::validate_family_action(name, &input)?;
        super::task_route::normalize_task_id_alias_if_accepted(name, &mut input)?;
        if let Some(task_id) = self
            .prefix_routed_task(name, &input, &session_context)
            .map(str::to_string)
        {
            return self.route_task_call(name, &task_id, input, session_context);
        }
        if let Some(raised) = self.route_decision_raise_call(name, &mut input, &session_context) {
            return raised;
        }
        // The named fan-out read. `host`, `all`, and a workspace — including a
        // host-qualified selector — read every in-scope destination. Only a
        // bare call whose session is already bound to one host-qualified
        // workspace is routed like any other workspace call.
        if let Some(aggregated) = self.aggregate_attention(name, &input, &session_context) {
            return aggregated;
        }
        if let Some(aggregated) =
            self.aggregate_notice_list(name, input.clone(), session_context.clone())
        {
            return aggregated;
        }
        self.route_workspace_call(name, input, session_context, false)
    }

    fn refuse_internal_drain(
        &self,
        name: &str,
        input: Value,
        context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        self.probe.refuse_internal_drain(name, input, context)
    }

    fn federated_workspace_selectors(&self) -> bool {
        true
    }
}

impl orbit_tools::OwnerCoordinator for FederatedMcpHost {
    fn call(
        &self,
        name: &str,
        mut input: Value,
        session: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        if session.worker_invocation.is_none() {
            return Err(OrbitError::PolicyDenied(
                "owner route requires worker binding".into(),
            ));
        }
        orbit_tools::validate_family_action(name, &input)?;
        super::task_route::normalize_task_id_alias_if_accepted(name, &mut input)?;
        self.route_workspace_call(name, input, session, false)
    }
}
