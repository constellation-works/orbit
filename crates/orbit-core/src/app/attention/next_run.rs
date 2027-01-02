//! An attention item's next-step write call, run from the dashboard's
//! Attention page (operator acts §9, stage 6).
//!
//! An item whose `next` (or `also` alternative) names an active registered
//! write gets a Run button on the dashboard. A press first reads the call's
//! §3.1 card, then runs the call once as the operator through the guarded
//! tool entry an approved act's apply uses, with no act request.
//!
//! Each read and run derives the item again for its own workspace and kind,
//! whatever its rank against the list caps, so the operator acts on the live
//! condition rather than a stale list. The run refuses a call other than the
//! one the card showed, or an item that has cleared since the card was read,
//! with nothing run.

use orbit_common::OrbitError;
use orbit_tools::ToolExecutionKind;
use orbit_types::tool::{AttentionKind, AttentionNext};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use crate::Core;
use crate::app::exec::note_sent_name;
use crate::app::task::{call_card, operator_session};
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::Host;

/// A press of one attention item's next-step call: the item, the call its
/// card showed, and the inputs the step `needs`, typed at the press.
pub(super) struct AttentionNextPress<'a> {
    pub(super) item_id: &'a str,
    pub(super) kind: &'a str,
    pub(super) also: Option<usize>,
    pub(super) tool: &'a str,
    pub(super) input: &'a Value,
    pub(super) values: BTreeMap<String, String>,
}

/// Mark every item's `next` and `also` entries in an attention envelope with
/// `writes: true | false` according to `rt`'s tool registry, so the dashboard
/// gives Run buttons only to active registered writes and leaves reads as
/// links or commands.
pub(super) fn annotate_envelope_writes(rt: &Host, envelope: &mut Value) {
    let Some(items) = envelope.get_mut("items").and_then(Value::as_array_mut) else {
        return;
    };
    for item in items {
        if let Some(next) = item.get_mut("next") {
            annotate_next(rt, next);
        }
    }
}

fn annotate_next(rt: &Host, next: &mut Value) {
    let is_write = next
        .get("tool")
        .and_then(Value::as_str)
        .filter(|tool| !tool.trim().is_empty())
        .is_some_and(|tool| {
            let input = next.get("input").cloned().unwrap_or_else(|| json!({}));
            writes(rt, tool, &input)
        });
    if let Some(object) = next.as_object_mut() {
        object.insert("writes".into(), json!(is_write));
    }
    if let Some(also) = next.get_mut("also").and_then(Value::as_array_mut) {
        for entry in also {
            annotate_next(rt, entry);
        }
    }
}

/// Whether `tool` with `input` resolves to an active registered write tool.
fn writes(rt: &Host, tool: &str, input: &Value) -> bool {
    let registry = rt.tool_registry();
    registry
        .resolve_tool_call(tool, input.clone())
        .is_ok_and(|(operation, _)| {
            registry.is_active(&operation)
                && registry.execution_kind(&operation) != Some(ToolExecutionKind::ReadOnly)
        })
}

/// The §3.1 card a press shows for `item_id`'s next step (or `also` entry),
/// derived fresh from `core`'s workspace for `kind` alone.
pub(super) fn next_card(
    core: &Core,
    item_id: &str,
    kind: &str,
    also: Option<usize>,
) -> Result<Value, OrbitError> {
    let rt = core.run()?;
    let (next, tool, input) = current_call(core, item_id, kind, also)?;
    let dry_run = rt
        .dry_run_tool(&tool, &input, operator_session(rt.base()))
        .map(|mut admission| {
            admission
                .missing
                .retain(|field| !next.needs.iter().any(|need| need == field));
            admission
        });
    Ok(json!({
        "item_id": item_id,
        "kind": kind,
        "also": also,
        "summary": next.summary,
        "command": next.command,
        "tool": tool,
        "input": input,
        "needs": next.needs,
        "card": call_card(rt.host(), &tool, &input, dry_run),
    }))
}

/// Run the pressed next-step call once as the operator, when the fresh read
/// of `item_id` for `kind` still names the exact call the card showed.
pub(super) fn run_next(core: &Core, press: AttentionNextPress<'_>) -> Result<Value, OrbitError> {
    let rt = core.run()?;
    let AttentionNextPress {
        item_id,
        kind,
        also,
        tool,
        input: shown_input,
        values,
    } = press;
    if tool.trim().is_empty() || !shown_input.is_object() {
        return Err(OrbitError::InvalidInput(format!(
            "an attention next-step run names the `tool` and `input` the card for `{item_id}` showed; nothing ran"
        )));
    }
    let (next, current_tool, mut input) = current_call(core, item_id, kind, also)?;
    if current_tool == tool {
        note_sent_name("tool");
    }
    if current_tool != tool || input != *shown_input {
        return Err(OrbitError::InvalidInput(format!(
            "the next step of `{item_id}` changed since its card was read: it is now `{current_tool}` with {input}. Nothing ran; read the card again"
        )));
    }
    let Some(fields) = input.as_object_mut() else {
        return Err(OrbitError::InvalidInput(format!(
            "the next step of `{item_id}` has no input object; nothing ran"
        )));
    };
    // The audit keeps this text, so it does not repeat the sent name.
    if values
        .keys()
        .any(|name| !next.needs.iter().any(|need| need == name))
    {
        return Err(OrbitError::InvalidInput(
            "a value was sent for an input this next step does not ask for; nothing ran".into(),
        ));
    }
    for need in &next.needs {
        let value = values.get(need).map(|value| value.trim()).unwrap_or("");
        if value.is_empty() {
            return Err(OrbitError::InvalidInput(format!(
                "this next step needs `{need}`; nothing ran"
            )));
        }
        // A dotted need names a field of a nested input object.
        let Some((object, field)) = need.split_once('.') else {
            fields.insert(need.clone(), json!(value));
            continue;
        };
        let Some(nested) = fields
            .entry(object)
            .or_insert_with(|| json!({}))
            .as_object_mut()
        else {
            return Err(OrbitError::InvalidInput(format!(
                "the next step of `{item_id}` has no `{object}` object for `{need}`; nothing ran"
            )));
        };
        nested.insert(field.into(), json!(value));
    }
    let output = rt.run_tool_command_with_session(
        &current_tool,
        input.clone(),
        None,
        None,
        operator_session(rt.base()),
    )?;
    Ok(json!({
        "item_id": item_id,
        "kind": kind,
        "also": also,
        "command": next.command,
        "tool": current_tool,
        "input": input,
        "output": output,
    }))
}

fn current_call(
    core: &Core,
    item_id: &str,
    kind: &str,
    also: Option<usize>,
) -> Result<(AttentionNext, String, Value), OrbitError> {
    let rt = core.run()?;
    let item_id = item_id.trim();
    if item_id.is_empty() {
        return Err(OrbitError::InvalidInput(
            "attention item id must not be empty; nothing ran".into(),
        ));
    }
    let kind = kind.trim();
    if !AttentionKind::NAMES.contains(&kind) {
        return Err(OrbitError::InvalidInput(format!(
            "unknown attention kind `{kind}`; nothing ran"
        )));
    }
    let session = operator_session(rt.base());
    let item = super::query::attention_item(rt, kind, item_id, &session)?.ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "attention item `{item_id}` is no longer open in this workspace; nothing ran. Refresh Attention to read the current list"
        ))
    })?;
    let next = match also {
        None => item.next,
        Some(index) => item.next.also.into_iter().nth(index).ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "attention item `{item_id}` has no alternative action #{index} now; nothing ran. Refresh Attention to read the current list"
            ))
        })?,
    };
    let Some(tool) = next.tool.clone().filter(|tool| !tool.trim().is_empty()) else {
        return Err(OrbitError::InvalidInput(format!(
            "attention item `{item_id}` names no tool to run now; it stays a command. Nothing ran"
        )));
    };
    let input = next.input.clone().unwrap_or_else(|| json!({}));
    if !writes(rt.host(), &tool, &input) {
        return Err(OrbitError::InvalidInput(format!(
            "attention item `{item_id}` calls `{tool}`, which is not a registered write here; it stays a link or command. Nothing ran"
        )));
    }
    Ok((next, tool, input))
}
