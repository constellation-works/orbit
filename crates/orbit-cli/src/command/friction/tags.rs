use orbit_types::plugin::escape_terminal_control;
use serde_json::Value;

use crate::command::{CommandOut, Payload};

pub(super) fn render(value: &Value) -> CommandOut {
    let Some(tags) = value.as_array() else {
        return Ok(Payload::document(value.clone()).into());
    };
    let lines = tags
        .iter()
        .map(|tag| match tag {
            Value::String(name) => escape_terminal_control(name).into_owned(),
            Value::Object(object) => {
                let name = object
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let description = object
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if description.is_empty() {
                    escape_terminal_control(name).into_owned()
                } else {
                    format!(
                        "{}\t{}",
                        escape_terminal_control(name),
                        escape_terminal_control(description)
                    )
                }
            }
            other => escape_terminal_control(&other.to_string()).into_owned(),
        })
        .collect::<Vec<_>>();
    Ok(Payload::detail(value.clone(), lines.join("\n")).into())
}
