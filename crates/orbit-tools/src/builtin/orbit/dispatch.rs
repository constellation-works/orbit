use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationInput;
use orbit_common::protocol::tool_input::reject_unknown_tool_fields;
use orbit_types::tool::ToolSchema;
use serde_json::Value;

use super::identity::resolve_identity;
use crate::{OrbitBuiltinAction, ToolContext};

pub(super) fn reject_agent_field(input: &Value, tool_name: &str) -> Result<(), OrbitError> {
    if input
        .as_object()
        .is_some_and(|object| object.contains_key("agent"))
    {
        return Err(OrbitError::InvalidInput(format!(
            "{tool_name} no longer accepts `agent`; attribution comes from the session, not an `agent` input"
        )));
    }
    Ok(())
}

pub(super) fn reject_unknown_tool_arguments(
    input: &Value,
    schema: &ToolSchema,
) -> Result<(), OrbitError> {
    let allowed = schema
        .parameters
        .iter()
        .map(|param| param.name.as_str())
        .collect::<Vec<_>>();
    reject_unknown_tool_fields(input, &allowed)
}

/// Format how the caller invokes `operation` on its surface: the public family
/// tool and action rather than only the internal operation id.
fn public_unknown_field_tool_label(ctx: &ToolContext, operation: &str) -> String {
    let mcp = ctx.session_context.origin_session_id.is_some();
    match orbit_types::tool::tool_family_of_operation(operation) {
        Some((family, action)) => {
            let public_name = if mcp {
                orbit_types::tool::mcp_advertised_tool_name(family.name)
            } else {
                family.name.to_string()
            };
            format!("`{public_name}` action `{}`", action.action)
        }
        None => {
            if mcp {
                format!(
                    "`{}`",
                    orbit_types::tool::mcp_advertised_tool_name(operation)
                )
            } else {
                format!("`{operation}`")
            }
        }
    }
}

/// Warn about and audit each undeclared field a Warn-mode operation call carried.
///
/// Returns the formatted warning lines so the tool entry can attach them to the
/// call's JSON object response too. The call goes ahead even when the audit row
/// cannot be written.
pub(super) fn report_unknown_fields(
    ctx: &ToolContext,
    tool_name: &str,
    input: &OperationInput,
    suggest: impl Fn(&str) -> Option<&'static str>,
) -> Vec<String> {
    let fields = input.unknown_fields();
    if fields.is_empty() {
        return Vec::new();
    }
    let public_label = public_unknown_field_tool_label(ctx, tool_name);
    let mut warnings = Vec::with_capacity(fields.len());
    for field in fields {
        let hint = suggest(field)
            .map(|suggestion| format!(" (did you mean '{suggestion}'?)"))
            .unwrap_or_default();
        let warning = format!(
            "{public_label} ignored unknown input field `{field}`{hint}; it will be refused in a later release"
        );
        tracing::warn!(
            tool = public_label.as_str(),
            operation = tool_name,
            field = field.as_str(),
            "{warning}"
        );
        warnings.push(warning);
    }
    let actor = resolve_identity(ctx, input.as_value())
        .ok()
        .and_then(|identity| identity.actor_label);
    if let Some(host) = ctx.orbit_host.as_deref()
        && let Err(error) = host.record_unknown_input_fields(tool_name, fields, actor.as_deref())
    {
        tracing::warn!(
            tool = public_label.as_str(),
            operation = tool_name,
            error = %error,
            "could not audit unknown input fields"
        );
    }
    warnings
}

/// Attach unknown-field warnings to a Warn-mode JSON object result so callers
/// see ignored fields in the response itself, not only on server stderr.
/// Non-object payloads (such as legacy array responses) keep their wire shape.
pub(super) fn attach_unknown_field_warnings(output: &mut Value, warnings: Vec<String>) {
    if warnings.is_empty() {
        return;
    }
    let Some(object) = output.as_object_mut() else {
        return;
    };
    match object.get_mut("warnings") {
        Some(Value::Array(existing)) => {
            for warning in warnings {
                if !existing.iter().any(|item| item.as_str() == Some(&warning)) {
                    existing.push(Value::String(warning));
                }
            }
        }
        _ => {
            object.insert(
                "warnings".to_string(),
                Value::Array(warnings.into_iter().map(Value::String).collect()),
            );
        }
    }
}

pub(super) fn execute_host_action(
    ctx: &ToolContext,
    input: Value,
    action: OrbitBuiltinAction,
) -> Result<Value, OrbitError> {
    let identity = resolve_identity(ctx, &input)?;
    let host = require_orbit_host(ctx)?;
    match ctx.trusted_actor_label.as_deref() {
        Some(actor_label) => host.execute_with_trusted_actor(
            action,
            input,
            actor_label.to_string(),
            ctx.reservation_owner.clone(),
        ),
        None => host.execute(
            action,
            input,
            identity.agent,
            identity.model,
            ctx.reservation_owner.clone(),
        ),
    }
}

fn require_orbit_host(ctx: &ToolContext) -> Result<&dyn crate::OrbitToolHost, OrbitError> {
    ctx.orbit_host.as_deref().ok_or_else(|| {
        OrbitError::Execution(
            "orbit builtin requires an Orbit runtime host in ToolContext".to_string(),
        )
    })
}
