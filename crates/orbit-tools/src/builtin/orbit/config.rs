//! `orbit.config.set`: the operator, or an approved `orbit` act, sets one key.

use orbit_common::OrbitError;
use orbit_common::governance::tool_schema::WORKSPACE_SELECTOR_DESCRIPTION;
use orbit_types::tool::ToolSchema;
use serde_json::Value;

use crate::builtin::orbit::execute_host_action;
use crate::tool::tool_param;
use crate::{OrbitBuiltinAction, Tool, ToolContext};

/// Set one configuration key in the workspace's own file.
pub struct OrbitConfigSetTool;

impl Tool for OrbitConfigSetTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: OrbitBuiltinAction::ConfigSet.tool_name().to_string(),
            description: "Set one configuration key in a workspace's config file. Needs an \
                operator; a resident raises the call as an `orbit` act, which only the operator \
                approves. `old_value` binds the call: it is refused as lapsed when the key \
                changed. A key on the resident settings floor is refused."
                .to_string(),
            parameters: vec![
                tool_param("key", "Dotted configuration key.", "string", true),
                tool_param(
                    "value",
                    "The new value as JSON text, such as `\"main\"`, `true` or `[\"a\"]`.",
                    "string",
                    true,
                ),
                tool_param(
                    "old_value",
                    "The key's current effective value as JSON text, or `null` when unset. The \
                     call is refused as lapsed when the key has changed.",
                    "string",
                    true,
                ),
                tool_param("workspace", WORKSPACE_SELECTOR_DESCRIPTION, "string", false),
            ],
            builtin: true,
            additional_properties: None,
        }
    }

    fn execute(&self, ctx: &ToolContext, input: Value) -> Result<Value, OrbitError> {
        execute_host_action(ctx, input, OrbitBuiltinAction::ConfigSet)
    }
}
