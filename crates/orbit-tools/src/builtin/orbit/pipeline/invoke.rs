use orbit_common::OrbitError;
use orbit_types::tool::{ToolParam, ToolSchema};
use serde_json::{Value, json};

use crate::{OrbitBuiltinAction, Tool, ToolContext};

pub struct OrbitPipelineInvokeTool;

impl Tool for OrbitPipelineInvokeTool {
    fn schema(&self) -> ToolSchema {
        let mut parameters = vec![
            ToolParam {
                name: "job_name".to_string(),
                description: "Registered v2 job name.".to_string(),
                param_type: "string".to_string(),
                required: true,
                enum_values: Vec::new(),
            },
            ToolParam {
                name: "input".to_string(),
                description: "Input object (unless `default_input`).".to_string(),
                param_type: "object".to_string(),
                required: false,
                enum_values: Vec::new(),
            },
            ToolParam {
                name: "priority".to_string(),
                description: "Priority.".to_string(),
                param_type: "string".to_string(),
                required: false,
                enum_values: orbit_common::governance::task::TASK_PRIORITY_VALUES
                    .iter()
                    .map(|value| value.wire_name().to_string())
                    .collect(),
            },
        ];
        parameters.extend([
            crate::tool::tool_param(
                "workspace",
                orbit_common::governance::tool_schema::WORKSPACE_SELECTOR_DESCRIPTION,
                "string",
                false,
            ),
            crate::tool::tool_param(
                "default_input",
                "Run a catalog job with its default input.",
                "boolean",
                false,
            ),
        ]);

        ToolSchema {
            name: "orbit.pipeline.invoke".to_string(),
            description:
                "Submit a catalog pipeline job and return its run ID. Requires an operator, \
                a host-authorized child admission, or a resident with the jobs right in the target \
                workspace. Residents cannot invoke drain or resident cycle jobs."
                    .to_string(),
            parameters,
            builtin: true,
            additional_properties: None,
        }
    }

    fn input_schema(&self) -> Option<Value> {
        let mut schema = Value::Object(orbit_common::governance::tool_schema::tool_input_schema(
            &self.schema(),
        ));
        schema["allOf"] = json!([{
            "if": {
                "required": ["default_input"],
                "properties": {"default_input": {"const": true}}
            },
            "then": {
                "required": ["workspace"],
                "propertyNames": {"enum": ["workspace", "job_name", "default_input", "consensus"]}
            },
            "else": {"required": ["input"]}
        }]);
        Some(schema)
    }

    fn execute(&self, ctx: &ToolContext, mut input: Value) -> Result<Value, OrbitError> {
        if let Some(default_input) = input.get("default_input") {
            let enabled = default_input.as_bool().ok_or_else(|| {
                OrbitError::InvalidInput("default_input must be a boolean".into())
            })?;
            if enabled {
                if ctx.is_managed_run() {
                    return Err(OrbitError::CapabilityDenied(
                        "managed runs cannot submit catalog jobs".into(),
                    ));
                }
                orbit_common::protocol::tool_input::reject_unknown_tool_fields(
                    &input,
                    &["workspace", "job_name", "default_input", "model"],
                )?;
                orbit_common::protocol::tool_input::required_string(
                    &input,
                    &["workspace"],
                    "workspace",
                )?;
                let name = orbit_common::protocol::tool_input::required_string(
                    &input,
                    &["job_name"],
                    "job_name",
                )?;
                let model = input.get("model").cloned();
                input = json!({"workspace":input["workspace"], "name":name, "action":"run", "kind":"job"});
                if let Some(model) = model {
                    input["model"] = model;
                }
                return crate::builtin::orbit::execute_host_action(
                    ctx,
                    input,
                    OrbitBuiltinAction::DesktopAutomation,
                );
            }
        }
        if ctx.is_managed_run() && !has_pipeline_child_admission(ctx) {
            return Err(OrbitError::CapabilityDenied(
                "managed runs may invoke only a host-authorized child pipeline admission".into(),
            ));
        }
        crate::builtin::orbit::execute_host_action(ctx, input, OrbitBuiltinAction::PipelineInvoke)
    }
}

/// Whether host-owned invocation context records a sanctioned child admission.
/// Caller tool arguments are never consulted here; the application validates
/// the admission fields and parent identity before submitting the child.
pub fn has_pipeline_child_admission(ctx: &ToolContext) -> bool {
    ctx.reservation_owner
        .as_ref()
        .and_then(|owner| owner.owner_metadata.as_ref())
        .is_some_and(|metadata| metadata.child_admission().is_some())
}
