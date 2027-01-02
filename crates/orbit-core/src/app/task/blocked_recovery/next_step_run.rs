//! A blocked task's next step, run from the dashboard's "why stuck" panel
//! (operator acts §9, stage 6).
//!
//! A next step that is a registered write carries its tool and input
//! ([`super::next_step::BlockedNextCall`]). The panel lists every step; a
//! write gets a button, and a read or a step with no tool keeps its text. A
//! press first reads the step's card, the act card of §3.1 for that one call,
//! then runs the call at once as the operator, with no act request.
//!
//! The caller derives the step again for each read and run. The run refuses
//! a call other than the one the card showed, so the operator runs exactly
//! what they read, and a second press after the step landed finds a
//! different step and runs nothing. The call goes through the tool entry an
//! approved act's apply uses, under the same operator session, so every
//! guard in it still runs and can still refuse; its refusal reaches the
//! operator unchanged.

use orbit_common::OrbitError;
use orbit_tools::ToolExecutionKind;
use orbit_types::task::Task;
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::next_step::{BlockedNextCall, BlockedNextStep};
use crate::app::task::decision::{call_card, operator_session};
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::Host;

/// The steps of [`super::next_step::BlockedNextStep`], in the order the
/// panel lists them: the field holding each command and the one holding its
/// call.
const STEPS: [(&str, &str, &str); 2] = [
    ("resume", "resume_command", "resume"),
    ("requeue", "requeue_command", "requeue"),
];

/// A press of one next step: the step, the call its card showed, and the
/// inputs the step `needs`, typed at the press.
pub(crate) struct NextStepPress<'a> {
    /// The step pressed: `resume` or `requeue`.
    pub(crate) step: &'a str,
    /// The tool the card showed.
    pub(crate) tool: &'a str,
    /// The input the card showed.
    pub(crate) input: &'a Value,
    /// The inputs the step `needs`, by name; no other field can be added.
    pub(crate) values: BTreeMap<String, String>,
}

/// The name of `step` when it is one the panel lists.
pub(crate) fn next_step_name(step: &str) -> Option<&'static str> {
    STEPS
        .iter()
        .find(|(name, ..)| *name == step)
        .map(|(name, ..)| *name)
}

/// The tool that `step` of `next` calls.
pub(crate) fn next_step_tool<'a>(next: Option<&'a BlockedNextStep>, step: &str) -> Option<&'a str> {
    let call = match step {
        "resume" => next?.resume.as_ref()?,
        "requeue" => &next?.requeue,
        _ => return None,
    };
    Some(&call.tool)
}

/// The next steps the "why stuck" panel lists, from the task record's
/// `next_step`: each step's name and command and, when it has a call, its
/// tool, input and `needs` and whether that tool writes. Only a write is run
/// from the panel. Empty when the record has no next step.
pub(crate) fn why_stuck_next_steps(rt: &Host, next_step: Option<&Value>) -> Vec<Value> {
    let Some(next_step) = next_step.and_then(Value::as_object) else {
        return Vec::new();
    };
    STEPS
        .iter()
        .filter_map(|(step, command_field, call_field)| {
            let command = next_step.get(*command_field).and_then(Value::as_str)?;
            let mut shown = json!({ "step": step, "command": command, "writes": false });
            let call = next_step.get(*call_field).and_then(Value::as_object);
            if let Some(tool) = call
                .and_then(|call| call.get("tool"))
                .and_then(Value::as_str)
            {
                let input = call
                    .and_then(|call| call.get("input"))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                shown["writes"] = json!(writes(rt, tool, &input));
                shown["tool"] = json!(tool);
                shown["input"] = input;
                if let Some(needs) = call.and_then(|call| call.get("needs")) {
                    shown["needs"] = needs.clone();
                }
            }
            Some(shown)
        })
        .collect()
}

/// Whether `tool` resolves to an active registered tool that writes. A tool
/// this host cannot resolve is not run from the panel.
fn writes(rt: &Host, tool: &str, input: &Value) -> bool {
    let registry = rt.tool_registry();
    registry
        .resolve_tool_call(tool, input.clone())
        .is_ok_and(|(operation, _)| {
            registry.is_active(&operation)
                && registry.execution_kind(&operation) != Some(ToolExecutionKind::ReadOnly)
        })
}

/// The card a press shows for `step` of `task`, whose next step `next` was
/// derived now: the step and its command, the call, the inputs the operator
/// types at the press (`needs`), and Orbit's account of the call (§3.1). A
/// required input the operator types is not reported missing by the dry run.
pub(crate) fn next_step_card(
    rt: &Host,
    tools: &dyn ToolInvocationPort,
    task: &Task,
    next: Option<BlockedNextStep>,
    step: &str,
) -> Result<Value, OrbitError> {
    let (command, call) = current_call(rt, task, next, step)?;
    let dry_run = tools
        .dry_run_tool(&call.tool, &call.input, operator_session(rt.base()))
        .map(|mut admission| {
            admission
                .missing
                .retain(|field| !call.needs.iter().any(|need| need == field));
            admission
        });
    Ok(json!({
        "task_id": task.id,
        "step": step,
        "command": command,
        "tool": call.tool,
        "input": call.input,
        "needs": call.needs,
        "card": call_card(rt, &call.tool, &call.input, dry_run),
    }))
}

/// Run the pressed step of `task` once, as the operator, when its call
/// (from `next`, derived now) is still the one the card showed. Answers the
/// call as made and the tool's own answer. A tool's refusal is returned as it
/// is, and a step that moved runs nothing.
pub(crate) fn run_next_step(
    rt: &Host,
    tools: &dyn ToolInvocationPort,
    task: &Task,
    next: Option<BlockedNextStep>,
    press: NextStepPress<'_>,
) -> Result<Value, OrbitError> {
    let NextStepPress {
        step,
        tool,
        input: shown_input,
        values,
    } = press;
    let task_id = &task.id;
    let (_, call) = current_call(rt, task, next, step)?;
    if call.tool != tool || call.input != *shown_input {
        return Err(OrbitError::InvalidInput(format!(
            "the `{step}` step of {task_id} changed since its card was read: it is now `{}` with {}. Nothing ran; read the card again",
            call.tool, call.input
        )));
    }
    let mut input = call.input;
    let Some(fields) = input.as_object_mut() else {
        return Err(OrbitError::InvalidInput(format!(
            "the `{step}` step of {task_id} has no input object; nothing ran"
        )));
    };
    // The audit keeps this text, so it does not repeat the sent name.
    if values
        .keys()
        .any(|name| !call.needs.iter().any(|need| need == name))
    {
        return Err(OrbitError::InvalidInput(format!(
            "a value was sent for an input the `{step}` step does not ask for; nothing ran"
        )));
    }
    for need in &call.needs {
        let value = values.get(need).map(|value| value.trim()).unwrap_or("");
        if value.is_empty() {
            return Err(OrbitError::InvalidInput(format!(
                "the `{step}` step needs `{need}`; nothing ran"
            )));
        }
        fields.insert(need.clone(), json!(value));
    }
    let output = tools.run_tool_command_with_session(
        &call.tool,
        input.clone(),
        None,
        None,
        operator_session(rt.base()),
    )?;
    Ok(json!({
        "task_id": task_id,
        "step": step,
        "tool": call.tool,
        "input": input,
        "output": output,
    }))
}

/// `step`'s command and call from `task`'s next step `next`, or why it has
/// none a press can run.
fn current_call(
    rt: &Host,
    task: &Task,
    next: Option<BlockedNextStep>,
    step: &str,
) -> Result<(String, BlockedNextCall), OrbitError> {
    if next_step_name(step).is_none() {
        return Err(OrbitError::InvalidInput(
            "unknown next step; a blocked task's steps are `resume` and `requeue`".to_string(),
        ));
    }
    let id = &task.id;
    let next = next.ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "{id} has no next step to run now: it is {}, and only a task a run blocked has one",
            task.status
        ))
    })?;
    let (command, call) = match step {
        "resume" => match (next.resume_command, next.resume) {
            (Some(command), Some(call)) => (command, call),
            _ => {
                return Err(OrbitError::InvalidInput(format!(
                    "{id} has no `resume` step now: the run that blocked it cannot be resumed"
                )));
            }
        },
        _ => (next.requeue_command, next.requeue),
    };
    if !writes(rt, &call.tool, &call.input) {
        return Err(OrbitError::InvalidInput(format!(
            "the `{step}` step of {id} calls `{}`, which is not a registered write here; it stays a command to read",
            call.tool
        )));
    }
    Ok((command, call))
}
