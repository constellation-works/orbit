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
pub(crate) fn council_member_read(shown: &mut Value) {
    match shown {
        Value::Array(items) => {
            items.retain(|item| {
                !matches!(
                    item.get("event").and_then(Value::as_str),
                    Some(ACT_COUNCIL_BALLOT_EVENT | ACT_COUNCIL_SEATED_EVENT)
                )
            });
            items.iter_mut().for_each(council_member_read);
        }
        Value::Object(fields) => {
            fields.remove("act_council");
            for (field, value) in fields.iter_mut() {
                if names_identity(field) {
                    if !value.is_null() {
                        *value = json!(HIDDEN);
                    }
                } else if let Some(mut record) = value.as_str().and_then(record_in_text) {
                    council_member_read(&mut record);
                    *value = json!(record.to_string());
                } else {
                    council_member_read(value);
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
            | "model_name"
            | "orchestrator"
            | "orchestrator_model"
            | "provider"
            | "reader_family"
            | "reasoning_effort"
            | "requested_crew"
            | "requester_family"
            | "resolved_crew"
            | "same_family"
    )
}
