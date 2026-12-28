//! The field-selection result policy of the task writes and `orbit.task.show`,
//! decided once below the transports.
//!
//! A task write omits `comments` and `history` unless its input's
//! `fields`/`field` projection asks for them, and `orbit.task.show` answers
//! its `field` alias with that field's bare value. A transport that selects
//! fields from the output (CLI `--fields`) passes its selection here and
//! keeps no copy of either rule. MCP callers put `fields` in the tool input,
//! so that transport never applies this policy.

use orbit_common::OrbitError;
use orbit_common::protocol::tool_input::optional_csv_or_string_list_alias;
use orbit_types::task::is_task_show_projection_field;
use serde_json::Value;

const TASK_SHOW_TOOL: &str = "orbit.task.show";

/// The operations whose default answer omits [`WRITE_SIDECAR_FIELDS`]: every
/// one that shapes its response with `write_response_fields` and serves the
/// compact write profile.
const TASK_WRITE_TOOLS: &[&str] = &["orbit.task.add", "orbit.task.update", "orbit.task.reject"];

const WRITE_SIDECAR_FIELDS: &[&str] = &["comments", "history"];

/// How one tool call answers a field selection, decided from its name and
/// input before the call so the input can move into it. A call to any other
/// tool is left alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFieldsResultPolicy(FieldsShape);

impl TaskFieldsResultPolicy {
    /// The policy for calling `tool_name` with `input`.
    pub fn for_call(tool_name: &str, input: &Value) -> Result<Self, OrbitError> {
        Ok(Self(if TASK_WRITE_TOOLS.contains(&tool_name) {
            FieldsShape::Write
        } else if tool_name == TASK_SHOW_TOOL && show_answers_bare_field(input)? {
            FieldsShape::BareField
        } else {
            FieldsShape::Unowned
        }))
    }

    /// Make a task write return the omitted fields named in `selected`, the
    /// fields the caller will keep from its output. The selection joins any
    /// projection the input already carries. Other tools' inputs, and a
    /// selection without an omitted field, are left alone.
    pub fn request_selected_fields(
        tool_name: &str,
        input: &mut Value,
        selected: &[String],
    ) -> Result<(), OrbitError> {
        if !TASK_WRITE_TOOLS.contains(&tool_name)
            || !selected
                .iter()
                .any(|field| WRITE_SIDECAR_FIELDS.contains(&field.as_str()))
        {
            return Ok(());
        }
        let mut merged =
            optional_csv_or_string_list_alias(input, &["fields", "field"])?.unwrap_or_default();
        for field in selected {
            if is_task_show_projection_field(field) && !merged.contains(field) {
                merged.push(field.clone());
            }
        }
        let object = input.as_object_mut().ok_or_else(|| {
            OrbitError::InvalidInput(
                "tool input must be a JSON object to request fields".to_string(),
            )
        })?;
        object.insert(
            "fields".to_string(),
            Value::Array(merged.into_iter().map(Value::String).collect()),
        );
        object.remove("field");
        Ok(())
    }

    /// Whether the call answers its single-field projection with the bare
    /// field value. An object answer is then that field's value, not a record
    /// to select fields from.
    pub fn answers_bare_field(&self) -> bool {
        self.0 == FieldsShape::BareField
    }

    /// Refuse a task write's `output` that lacks an omitted field `selected`
    /// names, so the selection never drops it silently.
    pub fn ensure_selected_fields(
        &self,
        selected: &[String],
        output: &Value,
    ) -> Result<(), OrbitError> {
        if self.0 != FieldsShape::Write {
            return Ok(());
        }
        let Value::Object(map) = output else {
            return Ok(());
        };
        for sidecar in WRITE_SIDECAR_FIELDS {
            if selected.iter().any(|field| field == sidecar) && !map.contains_key(*sidecar) {
                return Err(OrbitError::InvalidInput(missing_write_sidecar_message(
                    sidecar,
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FieldsShape {
    /// This policy has no rule for the call's answer.
    Unowned,
    /// A task write, which omits [`WRITE_SIDECAR_FIELDS`] by default.
    Write,
    /// An `orbit.task.show` call answering one field's bare value.
    BareField,
}

/// `orbit.task.show` answers bare only for the `field` alias, for every field
/// except `terminal`, which keeps its `{"terminal": …}` key. A `fields` array
/// takes precedence over `field` and always answers keyed by field name, even
/// for one field.
fn show_answers_bare_field(input: &Value) -> Result<bool, OrbitError> {
    if input.get("fields").is_some() {
        return Ok(false);
    }
    Ok(matches!(
        optional_csv_or_string_list_alias(input, &["field"])?.as_deref(),
        Some([field]) if field != "terminal"
    ))
}

fn missing_write_sidecar_message(field: &str) -> String {
    format!(
        "requested field `{field}` is not in the tool output. Task writes omit `comments` and \
         `history` by default; pass --input '{{\"fields\":[\"{field}\"]}}' (or \"field\":\"{field}\") \
         to request them from the tool."
    )
}
