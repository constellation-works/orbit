//! Tool schema, family, invocation and MCP toolset/rules; imports `identity` and `task` only.

mod attention;
mod definition;
mod error;
mod family;
mod invocation;
mod mcp_rules;
mod mcp_toolset;

pub use attention::*;
pub use definition::{
    AgentSessionMetadata, ExecutionResult, McpCapability, McpToolAnnotations, McpToolDefinition,
    McpToolDefinitionError, McpToolScope, McpTransport, StoredTool, ToolParam, ToolSchema,
    ToolSessionContext, is_exact_canonical_tool_name, mcp_advertised_tool_name,
    record_session_field, validate_mcp_tool_definitions,
};
pub use error::{McpToolsetError, WorkerBindingError};
pub use family::{
    TOOL_ACTION_FIELD, TOOL_ACTION_SEPARATOR, TOOL_FAMILIES, TOOL_MODE_FIELD, ToolFamily,
    ToolFamilyAction, family_action_tool_names, is_tool_family_operation, pre_family_tool_name,
    tool_call_name, tool_family, tool_family_action, tool_family_call, tool_family_of_operation,
    tool_family_operation_call, tool_operation_name, tool_policy_operations, tool_requirement_name,
};
pub use invocation::{
    AGENT_CONTRACT_TOOLS, CLAIMED_MODE_DENIED_TOOLS, CLAIMED_OWNER_TOOLS, WorkerInvocation,
    is_call_key, is_claimed_leaf_reachable_tool, is_claimed_owner_tool,
};
pub use mcp_rules::{
    McpIdRoute, McpIdRouteDeclaration, McpInputCondition, McpInputDecoration, McpPresentationRead,
    McpToolRules, McpWorkspaceEcho,
};
pub use mcp_toolset::{McpRole, McpToolset, McpToolsetSelection};
