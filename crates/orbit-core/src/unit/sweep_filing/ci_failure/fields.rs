//! Snapshot field readers shared across CI failure filing.

use orbit_common::text::floor_char_boundary;
use orbit_types::workflow::CiRunSummary;
use serde_json::Value;

/// Display a known text field using the same trimming as the legacy receipts.
pub(super) fn text(value: Option<&str>) -> &str {
    value.unwrap_or_default().trim()
}

/// Display a scalar from legacy errors or a generated filing report.
pub(super) fn value_string(value: &Value, key: &str) -> String {
    scalar_text(value.get(key))
}

pub(super) fn scalar_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

pub(super) fn run_order(run: &CiRunSummary) -> (&str, u64) {
    (
        text(run.created_at.as_deref()),
        run.run_id.as_u64().unwrap_or_default(),
    )
}

pub(super) fn truncate_bytes(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let end = floor_char_boundary(value, max_bytes);
    format!(
        "{}\n[... truncated at {max_bytes} B for the task description; the full excerpt is in \
         the sweep run's step output ...]",
        &value[..end]
    )
}
