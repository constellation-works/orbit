//! The field-selection result policy of the task writes and `orbit.task.show`,
//! decided once below the transports.
//!
//! A task write omits `comments` and `history` unless its input's
//! `fields`/`field` projection asks for them, and `orbit.task.show` answers
//! its `field` alias with that field's bare value, unless the selection
//! answers with a response of its own. A transport that selects fields from
//! the output (CLI `--fields`) passes its selection here and keeps no copy of
//! either rule. MCP callers put `fields` in the tool input,
//! so that transport never applies this policy.

use orbit_common::OrbitError;
use orbit_common::protocol::tool_input::optional_csv_or_string_list_alias;
use orbit_types::task::{TASK_SHOW_DELIVERY_FIELD, is_task_show_projection_field};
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
pub struct TaskFieldsResultPolicy {
    write: bool,
    bare_field: Option<String>,
    guarded_write: bool,
}

impl TaskFieldsResultPolicy {
    /// The policy for calling `tool_name` with `input`. It never refuses the
    /// input: a malformed projection is left for the tool's own validation, so
    /// the refusal keeps its audited diagnostics.
    pub fn for_call(tool_name: &str, input: &Value) -> Self {
        let write = TASK_WRITE_TOOLS.contains(&tool_name);
        let bare_field = (write || tool_name == TASK_SHOW_TOOL)
            .then(|| bare_field_name(input, write))
            .flatten();
        Self {
            write,
            bare_field,
            guarded_write: write && input.get("request_id").is_some(),
        }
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
        // A malformed selection stays in the input for the tool's own validation to refuse.
        let Ok(projection) = projection_list(input, &["fields", "field"]) else {
            return Ok(());
        };
        let mut merged = projection.unwrap_or_default();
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
        self.bare_field.is_some()
    }

    /// The `field` name the call projects bare, when it does. A transport
    /// that filters by its own selection keys the bare value under this
    /// name before filtering, so a mismatched selection drops it instead
    /// of mislabeling it.
    pub fn bare_field_name(&self) -> Option<&str> {
        self.bare_field.as_deref()
    }

    /// Guarded writes return complete outcome receipts on conflict, refusal or
    /// accepted writes whose response could not be refreshed.
    pub fn is_guarded_outcome(&self, output: &Value) -> bool {
        self.guarded_write
            && (output.get("conflict").is_some()
                || output.get("mutation_applied") == Some(&Value::Bool(false))
                || output.get("accepted") == Some(&Value::Bool(true)))
    }

    /// Refuse a task write's `output` that lacks an omitted field `selected`
    /// names, so the selection never drops it silently.
    pub fn ensure_selected_fields(
        &self,
        selected: &[String],
        output: &Value,
    ) -> Result<(), OrbitError> {
        if !self.write {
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

/// Writes return `terminal` bare too, unlike task show. Task show also answers
/// two selections with an object that is not the named field's value: the
/// delivery observation, and a snapshot that adds a `note` about its ignored
/// `limit`. A malformed `field` is not bare here; the tool's input validation
/// refuses it.
fn bare_field_name(input: &Value, write: bool) -> Option<String> {
    if has_projection_key(input, "fields") {
        return None;
    }
    match projection_list(input, &["field"]).ok().flatten() {
        Some(fields) if fields.len() == 1 => {
            let field = fields.into_iter().next()?;
            let own_response = !write
                && (field == "terminal"
                    || field == TASK_SHOW_DELIVERY_FIELD
                    || is_annotated_snapshot(input));
            (!own_response).then_some(field)
        }
        _ => None,
    }
}

/// Whether task show answers with a snapshot annotated for an ignored `limit`.
fn is_annotated_snapshot(input: &Value) -> bool {
    input.get("snapshot") == Some(&Value::Bool(true)) && has_projection_key(input, "limit")
}

/// The list under the first of `keys` that the input carries with a value.
/// JSON `null` is an absent key, as `OperationSpec::parse_input_fields` treats it.
fn projection_list(input: &Value, keys: &[&str]) -> Result<Option<Vec<String>>, OrbitError> {
    match keys.iter().find(|key| has_projection_key(input, key)) {
        Some(key) => optional_csv_or_string_list_alias(input, &[*key]),
        None => Ok(None),
    }
}

fn has_projection_key(input: &Value, key: &str) -> bool {
    input.get(key).is_some_and(|value| !value.is_null())
}

fn missing_write_sidecar_message(field: &str) -> String {
    format!(
        "requested field `{field}` is not in the tool output. Task writes omit `comments` and \
         `history` by default; pass --input '{{\"fields\":[\"{field}\"]}}' (or \"field\":\"{field}\") \
         to request them from the tool."
    )
}
