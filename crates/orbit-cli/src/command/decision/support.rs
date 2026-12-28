use orbit_common::OrbitError;
use orbit_types::plugin::escape_terminal_control;
use serde_json::Value;
use std::borrow::Cow;

pub(super) fn serialize<T: serde::Serialize>(value: &T) -> Result<Value, OrbitError> {
    serde_json::to_value(value)
        .map_err(|error| OrbitError::Execution(format!("serialize decision channels: {error}")))
}

/// Visibly escape C0, DEL, C1, bidirectional and invisible formatting
/// characters so untrusted text cannot rewrite or hide terminal output.
pub(super) fn safe_str(value: &str) -> Cow<'_, str> {
    escape_terminal_control(value)
}

/// Read a JSON string field with terminal control and formatting characters
/// visibly escaped for human display.
pub(super) fn text(value: &Value) -> String {
    safe_str(value.as_str().unwrap_or_default()).into_owned()
}

/// Render a JSON value as compact JSON with DEL, C1, bidirectional and
/// invisible formatting characters visibly escaped (`serde_json` escapes C0
/// only).
pub(super) fn safe_json(value: &Value) -> String {
    safe_str(&value.to_string()).into_owned()
}

/// `apply: <state> (<code>) — <summary>` for an answered plugin request,
/// read from the answer's `apply` block; `None` for any other request.
pub(super) fn apply_line(request: &Value) -> Option<String> {
    let apply = request["resolution"]["apply"].as_object()?;
    let mut line = format!(
        "apply: {}",
        apply.get("state").map(text).unwrap_or_default()
    );
    if let Some(code) = apply.get("code").and_then(Value::as_str) {
        line.push_str(&format!(" ({})", safe_str(code)));
    }
    if let Some(summary) = apply.get("summary").and_then(Value::as_str) {
        line.push_str(&format!(" — {}", safe_str(summary)));
    }
    Some(line)
}
