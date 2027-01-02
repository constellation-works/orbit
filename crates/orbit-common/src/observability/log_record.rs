//! The form of one JSONL log line, for the writer and for every reader.
//!
//! A line has these keys at its top level: `timestamp`, `level`, `host`,
//! `source`, `target` and `message`, and `trace_id`, `workspace_id`, `task_id`
//! and `run_id` when known. Everything else an event says stands under
//! `fields`, and a shortened line also says `truncated`. Lines written by
//! earlier versions kept the message and the IDs under `fields` and named
//! neither host nor source; [`reader_form`] lets a reader treat both alike.

use serde_json::{Map, Value};

use super::trace::TraceContext;

/// The name a run ID has among an event's fields.
const RUN_FIELD: &str = "job_run_id";

/// IDs that stand at the top level under the name they have as a field.
const LIFTED_IDS: [&str; 2] = ["workspace_id", "task_id"];

const MAX_ID_BYTES: usize = 128;

/// Bytes [`lift`] can add to a line: an empty message and its separators.
pub(super) const LIFT_RESERVE: usize = 16;

/// Add what the running action knows to a line that still has every event
/// value under `fields`. The action's trace ID goes straight to the top level,
/// out of reach of the cut that shortens `fields`.
pub(super) fn add_context(line: &mut Map<String, Value>, context: &TraceContext) {
    line.insert(
        "trace_id".to_string(),
        Value::String(context.trace_id().as_str().to_string()),
    );
    let Some(Value::Object(fields)) = line.get_mut("fields") else {
        return;
    };
    let has_run = fields.contains_key(RUN_FIELD) || fields.contains_key("run_id");
    for (key, id, known) in [
        ("workspace_id", context.workspace_id(), false),
        ("task_id", context.task_id(), false),
        (RUN_FIELD, context.run_id(), has_run),
    ] {
        if let Some(id) = id
            && !known
            && !fields.contains_key(key)
        {
            fields.insert(key.to_string(), Value::String(id.to_string()));
        }
    }
}

/// Move the message and the IDs from `fields` to the top level.
pub(super) fn lift(mut line: Map<String, Value>) -> Map<String, Value> {
    let mut fields = match line.shift_remove("fields") {
        Some(Value::Object(fields)) => fields,
        _ => Map::new(),
    };
    let mut lifted = Map::new();
    for key in ["timestamp", "level", "host", "source", "target"] {
        if let Some(value) = line.shift_remove(key) {
            lifted.insert(key.to_string(), value);
        }
    }
    lifted.insert(
        "message".to_string(),
        fields
            .shift_remove("message")
            .unwrap_or_else(|| Value::String(String::new())),
    );
    if let Some(id) = line
        .shift_remove("trace_id")
        .or_else(|| take_id(&mut fields, "trace_id"))
    {
        lifted.insert("trace_id".to_string(), id);
    }
    for key in LIFTED_IDS {
        if let Some(id) = take_id(&mut fields, key) {
            lifted.insert(key.to_string(), id);
        }
    }
    // With both names present a differing `run_id` is another fact and stays.
    let run = take_id(&mut fields, RUN_FIELD);
    if fields.get("run_id") == run.as_ref() {
        fields.shift_remove("run_id");
    }
    if let Some(id) = run.or_else(|| take_id(&mut fields, "run_id")) {
        lifted.insert("run_id".to_string(), id);
    }
    lifted.insert("fields".to_string(), Value::Object(fields));
    lifted.append(&mut line);
    lifted
}

/// Give a stored line the shape its readers work with: the message and the IDs
/// among the event's `fields`, the run as `job_run_id`. A line of the older
/// form already has it and passes through unchanged.
pub fn reader_form(mut event: Value) -> Value {
    let Some(line) = event.as_object_mut() else {
        return event;
    };
    let mut lifted = Vec::new();
    if let Some(message) = line
        .shift_remove("message")
        .filter(|message| message.as_str() != Some(""))
    {
        lifted.push(("message", message));
    }
    for (key, field) in [
        ("trace_id", "trace_id"),
        ("workspace_id", "workspace_id"),
        ("task_id", "task_id"),
        ("run_id", RUN_FIELD),
    ] {
        if let Some(id) = line.shift_remove(key) {
            lifted.push((field, id));
        }
    }
    if lifted.is_empty() {
        return event;
    }
    if let Value::Object(fields) = line
        .entry("fields")
        .or_insert_with(|| Value::Object(Map::new()))
    {
        for (key, value) in lifted {
            fields.insert(key.to_string(), value);
        }
    }
    event
}

/// Take a field that holds an ID. Any other text stays where it was, so a
/// top-level ID can be relied on to be one.
fn take_id(fields: &mut Map<String, Value>, key: &str) -> Option<Value> {
    fields
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(is_plain_id)
        .then(|| fields.shift_remove(key))
        .flatten()
}

fn is_plain_id(value: &str) -> bool {
    (1..=MAX_ID_BYTES).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}
