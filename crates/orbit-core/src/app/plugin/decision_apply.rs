//! Plugin's side of the task-owned decision apply port
//! (`docs/design/human-decision-channel/2_design.md` §12.4).

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_tools::ToolContext;
use orbit_types::task::DecisionApplyProvenance;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::Value;

use crate::app::task::TaskPluginApplyPort;
use crate::runtime::Run;

/// Binds task's decision apply step to the current workspace runtime.
pub(crate) struct TaskPort<'a>(pub(crate) &'a Run);

impl TaskPluginApplyPort for TaskPort<'_> {
    fn plugin_enabled_in_workspace(&self, plugin: &str) -> Result<bool, OrbitError> {
        Ok(super::workspace_plugin_toggles(self.0.base())?.get(plugin) != Some(&false))
    }

    /// The same audited dispatch a deterministic `plugin.tool_call` step
    /// takes, from an unrestricted interactive context: the callback session
    /// the backend gets is the plugin's `permissions.orbit_tools` ∩ grant,
    /// with no writer label of its own.
    fn run_decision_apply_tool(
        &self,
        tool: &str,
        input: Value,
        decision: DecisionApplyProvenance,
    ) -> Result<Value, OrbitError> {
        let runtime = self.0;
        if runtime
            .host()
            .tool_registry()
            .plugin_binding(tool)
            .is_none()
        {
            return Err(OrbitError::decision_refused(
                DecisionRefusalCode::PluginUnavailable,
                format!("apply tool '{tool}' is not a plugin tool on this host"),
            ));
        }
        let root = runtime.base().paths().repo_root.clone();
        let mut session_context = ToolSessionContext {
            workspace_id: runtime.base().workspace_id().ok(),
            ..Default::default()
        };
        session_context
            .effective_capabilities
            .insert(McpCapability::Operator);
        let tool_context = ToolContext {
            cwd: Some(root.to_string_lossy().into_owned()),
            workspace_root: Some(root),
            session_context: session_context.clone(),
            proc_spawn_environment: Some(runtime.base().agent_environment(&[])),
            decision_apply: Some(decision.clone()),
            ..Default::default()
        };
        crate::adapter::command::with_decision_apply_attribution(decision, || {
            crate::adapter::command::execute_in_process_tool_dispatch(
                runtime.host(),
                tool,
                input,
                crate::adapter::command::ToolEntryPoint::Cli,
                session_context,
                |input| {
                    crate::adapter::tool_execution::run_tool_with_context(
                        runtime,
                        tool,
                        input,
                        tool_context,
                    )
                },
            )
            .map(|outcome| outcome.value)
        })
    }
}
