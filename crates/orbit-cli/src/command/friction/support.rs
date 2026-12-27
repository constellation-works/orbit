use orbit_types::plugin::escape_terminal_control;
use serde_json::Value;

use crate::command::{CommandOut, Payload};
use crate::output::common::render;

pub(super) fn record_payload(value: &Value) -> CommandOut {
    if !value.is_object() {
        return Ok(Payload::document(value.clone()).into());
    }

    let mut lines = vec![
        format!("ID: {}", safe_field(value, "id")),
        format!("Status: {}", safe_field(value, "status")),
    ];
    if let Some(actor) = crate::output::common::record_actor::read_actor(&value["actor"]) {
        lines.push(format!(
            "Reported by: {}",
            escape_terminal_control(&actor.to_string())
        ));
    } else {
        lines.push(format!("Model: {}", safe_field(value, "model")));
    }
    let tags = safe_field_list(value, "tags");
    if !tags.is_empty() {
        lines.push(format!("Tags: {tags}"));
    }
    let task = safe_field(value, "during_task");
    if !task.is_empty() {
        lines.push(format!("Task: {task}"));
    }
    let rehome_to = safe_field(value, "rehome_to");
    if !rehome_to.is_empty() {
        lines.push(format!("Re-home to: {rehome_to}"));
    }
    // `orbit friction rehome` answers with the resolved source record plus
    // the copy it created in the owning workspace.
    if let Some(moved) = value.get("rehomed_as") {
        lines.push(format!("Re-homed as: {}", safe_field(moved, "id")));
    }
    let dropped = safe_field_list(value, "dropped_tags");
    if !dropped.is_empty() {
        lines.push(format!("Dropped tags: {dropped}"));
    }
    // ADR-0345: `path` is the legacy evidence file an imported record came
    // from. Records written after the SQLite cutover carry `null` and render
    // no row rather than a location nothing could open.
    let path = safe_field(value, "path");
    if !path.is_empty() {
        lines.push(format!("Legacy file: {path}"));
    }
    let body = value_string(value, "body");
    if !body.is_empty() {
        lines.push(format!("\n{}", render::escape_multiline_control(&body)));
    }
    Ok(Payload::detail(value.clone(), lines.join("\n")).into())
}

fn safe_field(value: &Value, key: &str) -> String {
    escape_terminal_control(&value_string(value, key)).into_owned()
}

fn safe_field_list(value: &Value, key: &str) -> String {
    escape_terminal_control(&value_string_list(value, key)).into_owned()
}

pub(super) fn value_string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub(super) fn value_string_list(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}
