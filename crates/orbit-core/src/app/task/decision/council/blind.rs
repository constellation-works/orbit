//! What a council member's own reads show (operator acts §6.3, "Blind" and
//! the sealed ballot).
//!
//! A member judges the call, not who asked or how the others voted. Every
//! Orbit tool response to a council run therefore loses the council's own
//! record (who sat, each ballot, the tally) and every field that names a
//! crew, model, provider or writer, on the record and in JSON a record
//! carries as text. Free text a person or agent wrote is left as it is.

use orbit_types::task::{ACT_COUNCIL_BALLOT_EVENT, ACT_COUNCIL_SEATED_EVENT};
use serde_json::{Value, json};

const HIDDEN: &str = "hidden";

/// Project one tool response for the council run that asked for it.
///
/// `field` is the call's singular selector (see [`singular_field`]). Such a
/// read answers that field's bare value with no key to judge it by, so the
/// selector names it.
pub(crate) fn council_member_read(shown: &mut Value, field: Option<&str>) {
    if let (Value::String(_), Some(field)) = (&*shown, field) {
        let mut keyed = json!({ field: shown.take() });
        project(&mut keyed);
        *shown = keyed.get_mut(field).map(Value::take).unwrap_or_default();
    } else {
        project(shown);
    }
}

/// The one field a call asked for with the singular `field` selector, when
/// no `fields` list keys the answer by name.
pub(crate) fn singular_field(requested: &Value) -> Option<String> {
    if requested
        .get("fields")
        .is_some_and(|fields| !fields.is_null())
    {
        return None;
    }
    let mut names = match requested.get("field")? {
        Value::String(text) => text.split(',').map(str::trim).map(str::to_owned).collect(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(|name| name.trim().to_owned()))
            .collect(),
        _ => Vec::new(),
    };
    names.retain(|name: &String| !name.is_empty());
    (names.len() == 1).then(|| names.remove(0))
}

fn project(shown: &mut Value) {
    match shown {
        Value::Array(items) => {
            items.retain(|item| {
                !matches!(
                    item.get("event").and_then(Value::as_str),
                    Some(ACT_COUNCIL_BALLOT_EVENT | ACT_COUNCIL_SEATED_EVENT)
                )
            });
            items.iter_mut().for_each(project);
        }
        Value::Object(fields) => {
            fields.remove("act_council");
            for (field, value) in fields.iter_mut() {
                if names_identity(field) {
                    if !value.is_null() {
                        *value = json!(HIDDEN);
                    }
                } else if let Some(mut record) = value.as_str().and_then(record_in_text) {
                    project(&mut record);
                    *value = json!(record.to_string());
                } else {
                    project(value);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// A record a field carries as JSON text, as a history note does.
fn record_in_text(text: &str) -> Option<Value> {
    let text = text.trim_start();
    if !(text.starts_with('{') || text.starts_with('[')) {
        return None;
    }
    serde_json::from_str(text).ok()
}

/// Whether `field` names a crew, model, provider or writer.
fn names_identity(field: &str) -> bool {
    matches!(
        field,
        "actor"
            | "agent"
            | "agent_family"
            | "agent_name"
            | "by"
            | "created_by"
            | "created_by_model"
            | "crew"
            | "crew_model"
            | "crew_provider"
            | "effort"
            | "filer"
            | "model"
            | "implemented_by"
            | "model_name"
            | "orchestrator"
            | "orchestrator_model"
            | "planned_by"
            | "provider"
            | "reader_family"
            | "reasoning_effort"
            | "requested_crew"
            | "requester_family"
            | "resolved_crew"
            | "same_family"
    )
}
