//! Task-id routing consumes the routing metadata each builtin tool
//! declares at its own definition site, resolved by orbit-tools into
//! `McpToolRules::id_route`.

use orbit_common::OrbitError;
use orbit_common::governance::task::{
    TASK_ID_WIRE_ALIAS, TASK_OPERATIONS, normalize_task_id_alias, task_id_alias_str,
};
use orbit_types::tool::{McpIdRoute, tool_family, tool_operation_name};
use serde_json::Value;

/// A decision raise can only address tasks owned by one machine.
#[derive(Debug)]
pub enum DecisionOwnerError<E, O> {
    /// Resolving an owner failed.
    Resolve(E),
    /// Two targets have different owners.
    Mixed { primary: O, other: O, index: usize },
    /// The requested host differs from the task owner.
    Requested { primary: O, requested: O },
}

/// Whether `name` is an id-routed task tool.
pub fn is_id_routed_tool(name: &str) -> bool {
    orbit_tools::builtin_mcp_rules(name).id_route == McpIdRoute::Task
}

/// The resolved operation name when `name` is a plain tool or a family call
/// carrying a known `action`. A family call without a valid `action` returns
/// `None` so it never triggers id routing or alias normalization before its
/// `action` is validated.
fn resolved_operation_name<'a>(name: &'a str, input: &Value) -> Option<&'a str> {
    let operation = tool_operation_name(name, input);
    (tool_family(name).is_none() || operation != name).then_some(operation)
}

/// Whether `operation` accepts `task_id` as an unadvertised wire alias for `id`.
fn accepts_task_id_alias(operation: &str) -> bool {
    is_id_routed_tool(operation)
        || TASK_OPERATIONS.iter().any(|op| {
            op.tool_name == operation
                && op
                    .wire_params()
                    .any(|param| param.name == "id" && param.aliases.contains(&TASK_ID_WIRE_ALIAS))
        })
}

/// Canonicalize `task_id` to `id` before routing or dispatching to a
/// destination, so an owner serving the preceding `id`-only wire contract
/// receives `id`, while a conflicting (`id` + `task_id`) pair fails before
/// dispatch.
pub(super) fn normalize_task_id_alias_if_accepted(
    name: &str,
    input: &mut Value,
) -> Result<(), OrbitError> {
    if !resolved_operation_name(name, input).is_some_and(accepts_task_id_alias) {
        return Ok(());
    }
    if let Some(object) = input.as_object_mut() {
        normalize_task_id_alias(object)?;
    }
    Ok(())
}

/// The task id an id-routed call addresses when it carries no explicit
/// selector, else `None`.
///
/// A blank or null `workspace` names nothing and counts as absent, matching
/// the v1 server's own reading. A non-string `workspace` is left for the
/// destination to refuse rather than read as absent, so a malformed selector
/// never turns into a prefix route.
///
/// Accepts `task_id` when `id` is absent (`orbit_common::governance::task::TASK_ID_WIRE_ALIAS`
/// — ORB-26989 exception to `#8734`); returns `None` when both are present.
pub fn id_only_task_target<'a>(name: &str, input: &'a Value) -> Option<&'a str> {
    if !resolved_operation_name(name, input).is_some_and(is_id_routed_tool) {
        return None;
    }
    match input.get("workspace") {
        None | Some(Value::Null) => {}
        Some(Value::String(selector)) if selector.trim().is_empty() => {}
        Some(_) => return None,
    }
    task_id_alias_str(input)
}

/// Whether `(name, input)` resolves to `orbit.decision.raise`.
pub fn is_decision_raise_call(name: &str, input: &Value) -> bool {
    resolved_operation_name(name, input) == Some("orbit.decision.raise")
}

/// Non-empty `host` requested on `orbit.decision.raise`, if any.
pub fn decision_raise_requested_host(input: &Value) -> Option<&str> {
    input
        .get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|host| !host.is_empty())
}

/// Whether any option in `orbit.decision.raise` carries at least one act.
pub fn decision_raise_has_proposed_acts(input: &Value) -> bool {
    input
        .get("options")
        .and_then(Value::as_array)
        .is_some_and(|options| {
            options.iter().any(|option| {
                option
                    .get("acts")
                    .and_then(Value::as_array)
                    .is_some_and(|acts| !acts.is_empty())
            })
        })
}

/// Distinct task IDs addressed by an `orbit.decision.raise` call: its own
/// `task_id` first, followed by any task IDs named in `orbit` acts whose tool
/// routes by task ID.
pub fn decision_raise_task_targets(input: &Value) -> Vec<String> {
    let mut targets = Vec::new();
    let mut push = |candidate: &str| {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() && !targets.iter().any(|existing| existing == trimmed) {
            targets.push(trimmed.to_string());
        }
    };
    if let Some(task_id) = input.get("task_id").and_then(Value::as_str) {
        push(task_id);
    }
    if let Some(options) = input.get("options").and_then(Value::as_array) {
        for option in options {
            let Some(acts) = option.get("acts").and_then(Value::as_array) else {
                continue;
            };
            for act in acts {
                if act.get("kind").and_then(Value::as_str).map(str::trim) != Some("orbit") {
                    continue;
                }
                let Some(tool) = act
                    .get("tool")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|tool| !tool.is_empty())
                else {
                    continue;
                };
                let Some(act_input) = act.get("input").filter(|value| value.is_object()) else {
                    continue;
                };
                let operation = tool_operation_name(tool, act_input);
                if is_id_routed_tool(operation)
                    && let Some(id) = task_id_alias_str(act_input)
                {
                    push(id);
                }
            }
        }
    }
    targets
}

/// Compare task owners before selecting a destination. The caller supplies
/// transport-specific owner facts and renders failures for its own surface.
pub fn decision_raise_owner<O: Clone + Eq, E>(
    targets: &[String],
    mut owner: impl FnMut(&str) -> Result<O, E>,
    requested: impl FnOnce() -> Result<Option<O>, E>,
) -> Result<Option<O>, DecisionOwnerError<E, O>> {
    let Some(first) = targets.first() else {
        return Ok(None);
    };
    let primary = owner(first).map_err(DecisionOwnerError::Resolve)?;
    for (index, task) in targets.iter().enumerate().skip(1) {
        let other = owner(task).map_err(DecisionOwnerError::Resolve)?;
        if other != primary {
            return Err(DecisionOwnerError::Mixed {
                primary,
                other,
                index,
            });
        }
    }
    if let Some(requested) = requested().map_err(DecisionOwnerError::Resolve)?
        && requested != primary
    {
        return Err(DecisionOwnerError::Requested { primary, requested });
    }
    Ok(Some(primary))
}
