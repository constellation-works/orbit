use orbit_common::OrbitError;
use orbit_common::governance::tool_schema::WORKSPACE_SELECTOR_DESCRIPTION;
use orbit_types::tool::ToolSchema;
use serde_json::Value;

use crate::builtin::orbit::execute_host_action;
use crate::builtin::orbit::operation::preview_identifier;
use crate::tool::tool_param;
use crate::{OrbitBuiltinAction, Tool, ToolContext};

pub struct OrbitPipelineCancelTool;

impl Tool for OrbitPipelineCancelTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: OrbitBuiltinAction::PipelineCancel.tool_name().to_string(),
            description: "Cancel a pipeline run. Requires an operator or a resident with the jobs \
                right in the run's workspace. Residents cannot cancel drain or resident cycle runs."
                .to_string(),
            parameters: vec![
                tool_param("run_id", "Pipeline run ID.", "string", true),
                tool_param("confirm", "Set to true to cancel the run.", "boolean", true),
                tool_param("workspace", WORKSPACE_SELECTOR_DESCRIPTION, "string", false),
            ],
            builtin: true,
            additional_properties: None,
        }
    }

    fn preview(&self, input: &Value) -> Option<String> {
        let run = preview_identifier(input.get("run_id")?.as_str()?)?;
        (input.get("confirm")?.as_bool()?).then(|| format!("Cancels pipeline run {run}."))
    }

    fn execute(&self, ctx: &ToolContext, input: Value) -> Result<Value, OrbitError> {
        execute_host_action(ctx, input, OrbitBuiltinAction::PipelineCancel)
    }
}
