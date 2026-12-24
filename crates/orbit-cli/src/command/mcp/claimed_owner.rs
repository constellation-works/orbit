//! A claimed worker's MCP owner calls go where its CLI calls go.
//!
//! A managed worker's MCP server runs inside the agent sandbox, which masks
//! the SSH credentials its owner route needs. Its owner coordination calls are
//! handed to the run's broker, or refused, exactly as `orbit tool run` hands
//! or refuses them; every other call reaches the wrapped host unchanged.

use orbit_common::OrbitError;
use orbit_core::app::task::{TaskListResultPolicy, TaskListResultProfile};
use orbit_core::app::tool::{
    ClaimedOwnerCall, ClaimedOwnerRoute, GlobalCallEffect, GlobalToolCall, ToolEntryPoint,
    bridge_claimed_owner_call, execute_global_in_process_tool_dispatch,
};
use orbit_mcp::McpHost;
use orbit_types::tool::{McpToolDefinition, ToolSessionContext, tool_family_operation_call};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

/// Wraps a worker's MCP host with the claimed-owner route.
pub(super) struct ClaimedOwnerBridge {
    pub(super) inner: Arc<dyn McpHost>,
    pub(super) global_root: PathBuf,
    pub(super) process_machine_id: String,
    /// The startup environment the server was composed with.
    pub(super) env: orbit_common::EnvSnapshot,
}

impl McpHost for ClaimedOwnerBridge {
    fn list_mcp_tool_definitions(&self) -> Result<Vec<McpToolDefinition>, OrbitError> {
        self.inner.list_mcp_tool_definitions()
    }

    fn dynamic_mcp_tool_definitions(
        &self,
    ) -> Result<Option<Arc<Vec<McpToolDefinition>>>, OrbitError> {
        self.inner.dynamic_mcp_tool_definitions()
    }

    fn friction_tag_taxonomy(
        &self,
        session_context: &ToolSessionContext,
    ) -> Result<Option<Vec<(String, String)>>, OrbitError> {
        self.inner.friction_tag_taxonomy(session_context)
    }

    fn hidden_tool_names(&self, session_context: &ToolSessionContext) -> BTreeSet<String> {
        self.inner.hidden_tool_names(session_context)
    }

    fn call_tool(
        &self,
        name: &str,
        input: Value,
        session_context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        let cwd = std::env::current_dir()?;
        // The owner's handler reads the same compact hint the local MCP
        // transport stamps; it carries no leading underscore, so the
        // broker's internal-field refusal does not trip on it.
        let mut forwarded_input = input.clone();
        TaskListResultPolicy::for_call(name, &input, TaskListResultProfile::Default)
            .apply_compact_hint(&mut forwarded_input);
        if let Some(route) = bridge_claimed_owner_call(
            &self.env,
            &self.global_root,
            ClaimedOwnerCall {
                binding: session_context.worker_invocation.as_ref(),
                process_machine_id: Some(&self.process_machine_id),
                name,
                input: &forwarded_input,
                cwd: &cwd,
                workspace_root: &cwd,
                entry_point: ToolEntryPoint::Mcp,
            },
        ) {
            return match route {
                // The owner's answer bypasses the wrapped host, so it gets
                // the same result policy here.
                ClaimedOwnerRoute::Forwarded(result) => {
                    let list_policy = TaskListResultPolicy::for_call(
                        name,
                        &input,
                        TaskListResultProfile::Default,
                    );
                    result.map(|value| list_policy.finalize(value))
                }
                ClaimedOwnerRoute::Refused(error) => {
                    // The inner ServerMcpHost is deliberately bypassed for a
                    // bridged owner call. Persist adapter-side refusals and
                    // transport failures here, with this MCP session's caller
                    // and call identity; a broker response already owns its
                    // audit row and is returned above without a duplicate.
                    // Audit rows record the operation a family action runs,
                    // as the CLI's refusal does [ORB-23280].
                    let (operation, input) = tool_family_operation_call(name, input);
                    execute_global_in_process_tool_dispatch(
                        &self.env,
                        GlobalToolCall {
                            opener: orbit_core::app::workspace::store_opener(),
                            global_root: &self.global_root,
                            name: &operation,
                            input,
                            entry_point: ToolEntryPoint::Mcp,
                            session_context,
                        },
                        GlobalCallEffect::Refusal,
                        move |_| Err(error),
                    )
                    .map(|outcome| outcome.value)
                }
            };
        }
        self.inner.call_tool(name, input, session_context)
    }

    fn call_internal_drain(
        &self,
        name: &str,
        input: Value,
        context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        self.inner.call_internal_drain(name, input, context)
    }

    fn refuse_internal_drain(
        &self,
        name: &str,
        input: Value,
        context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        self.inner.refuse_internal_drain(name, input, context)
    }

    fn federated_workspace_selectors(&self) -> bool {
        self.inner.federated_workspace_selectors()
    }
}
