//! What a refused or denied call records: its message and its redacted
//! arguments.

use orbit_common::security::redaction::redact_all_json_with_keys;
use orbit_common::{NotFoundKind, OrbitError};
use serde_json::Value;

use crate::adapter::command::dispatch::execute::entry::ToolEntryPoint;
use crate::app::exec::typed_refusal_message;

/// Largest serialized redacted argument payload an invalid-input refusal row
/// stores. Past it the row keeps only the top-level key names that fit (see
/// [`refused_key_names_json`]).
const REFUSED_ARGUMENTS_MAX_BYTES: usize = 4096;

/// The unredacted message of a tool call's refusal recorded as `denied`, or
/// `None` for an ordinary failure. The shared typed refusals apply to every
/// surface; a plugin switched off in this workspace is an operator decision
/// refused before the tool ran, and an unknown tool over MCP is a refused
/// request. A tool-side `AuthorizationDenied` stays a failure.
pub(super) fn tool_refusal_message(
    error: &OrbitError,
    entry_point: ToolEntryPoint,
) -> Option<String> {
    typed_refusal_message(error).or_else(|| match error {
        OrbitError::PluginDisabledInWorkspace { .. } => Some(error.to_string()),
        OrbitError::NotFound {
            kind: NotFoundKind::Tool,
            ..
        } if entry_point == ToolEntryPoint::Mcp => Some(error.to_string()),
        _ => None,
    })
}

/// The `arguments_json` of a routine control call that names a routine: its
/// action, the routine and the requested `enabled` state, redacted. `None`
/// for a call that names none, such as `list`.
pub(super) fn routine_control_arguments(input: &Value) -> Option<String> {
    input.get("name")?;
    let fields: serde_json::Map<String, Value> = ["action", "name", "enabled"]
        .into_iter()
        .filter_map(|field| Some((field.to_string(), input.get(field)?.clone())))
        .collect();
    Some(refused_arguments_json(Value::Object(fields)))
}

/// The `arguments_json` of a denied registered-tool call: the family action
/// the operation is, the mode (kept only when it is the drain `status`
/// selector; every other mode is recorded as `null`), and whether the
/// resident-cycle liveness check passed. No other field of `input` is copied.
pub(super) fn denied_registered_tool_arguments(
    name: &str,
    input: &Value,
    resident_cycle_liveness: bool,
    authorization_refusal: bool,
) -> String {
    let (action, mode) = requested_family_action_and_mode(name, input);
    serde_json::json!({
        "action": action,
        "mode": mode,
        "resident_cycle_liveness": resident_cycle_liveness,
        "denial_correlation_version": 1,
        "authorization_refusal": authorization_refusal,
    })
    .to_string()
}

/// Family action from the registry, and the caller's mode when this
/// operation carries one. A family operation's own `action` travels as
/// `mode` on the call and is put back into `action` before the audit sees
/// the input. Only the drain status selector is retained; arbitrary mode
/// values may contain secrets even when they look like identifiers.
fn requested_family_action_and_mode(
    name: &str,
    input: &Value,
) -> (Option<&'static str>, Option<String>) {
    let Some((_, action)) = orbit_types::tool::tool_family_of_operation(name) else {
        return (None, None);
    };
    let mode_value = if action.takes_mode {
        input.get(orbit_types::tool::TOOL_ACTION_FIELD)
    } else {
        input.get(orbit_types::tool::TOOL_MODE_FIELD)
    };
    let mode = match (name, mode_value.and_then(Value::as_str)) {
        ("orbit.workflow.auto", Some("status")) => Some("status".to_string()),
        _ => None,
    };
    (Some(action.action), mode)
}

/// The `arguments_json` of an invalid-input refusal: the refused call's
/// arguments after secret redaction (property names included, since the
/// caller chooses them), or just their top-level key names, as a
/// JSON array, when the redacted JSON exceeds [`REFUSED_ARGUMENTS_MAX_BYTES`].
pub(in crate::adapter::command::dispatch) fn refused_arguments_json(arguments: Value) -> String {
    let redacted = redact_all_json_with_keys(arguments);
    let serialized = redacted.to_string();
    if serialized.len() <= REFUSED_ARGUMENTS_MAX_BYTES {
        return serialized;
    }
    let keys: Vec<String> = redacted
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default();
    refused_key_names_json(&keys)
}

/// The key names as a JSON array no longer than [`REFUSED_ARGUMENTS_MAX_BYTES`].
/// Names are kept in order while they fit; each one that does not fit is left
/// out and counted by a trailing `+N more` entry, so a single oversized name
/// cannot push the summary past the limit.
fn refused_key_names_json(keys: &[String]) -> String {
    let whole = Value::Array(keys.iter().cloned().map(Value::String).collect()).to_string();
    if whole.len() <= REFUSED_ARGUMENTS_MAX_BYTES {
        return whole;
    }
    // The marker is sized for the full key count, which has at least as many
    // digits as the omitted count, so the marker always fits the reservation.
    // Its separator comma is included.
    let marker_room = json_string_len(&format!("+{} more", keys.len())) + 1;
    // The array's brackets are two bytes.
    let names_budget = REFUSED_ARGUMENTS_MAX_BYTES - 2 - marker_room;
    let mut kept: Vec<Value> = Vec::new();
    let mut used = 0;
    for key in keys {
        let separator = usize::from(!kept.is_empty());
        let element = json_string_len(key) + separator;
        if used + element <= names_budget {
            used += element;
            kept.push(Value::String(key.clone()));
        }
    }
    let omitted = keys.len() - kept.len();
    kept.push(Value::String(format!("+{omitted} more")));
    Value::Array(kept).to_string()
}

/// Serialized length of `text` as a JSON string, quotes and escapes included.
fn json_string_len(text: &str) -> usize {
    Value::String(text.to_owned()).to_string().len()
}
