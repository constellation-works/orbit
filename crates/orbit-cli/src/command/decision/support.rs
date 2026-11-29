use orbit_common::OrbitError;
use serde_json::Value;

pub(super) fn serialize<T: serde::Serialize>(value: &T) -> Result<Value, OrbitError> {
    serde_json::to_value(value)
        .map_err(|error| OrbitError::Execution(format!("serialize decision channels: {error}")))
}

pub(super) fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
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
        line.push_str(&format!(" ({code})"));
    }
    if let Some(summary) = apply.get("summary").and_then(Value::as_str) {
        line.push_str(&format!(" — {summary}"));
    }
    Some(line)
}
