use orbit_common::OrbitError;
use orbit_common::governance::notice::NoticeVerb;
use orbit_core::app::task::TaskArtifactRead;
use orbit_registry::hosts::HostEntry;
use serde_json::{Map, Value, json};
use std::path::PathBuf;

use crate::command::task::{open_decisions_error_text, terminal_safe_text};
use crate::command::tool::{self};
use crate::command::{Block, CommandOut, Payload};

pub(super) enum Render {
    TaskShow { fields: Vec<String> },
    TaskWrite { verb: &'static str },
    ArtifactGet { out: Option<PathBuf> },
    Notice { verb: NoticeVerb },
    DecisionRaise,
    ReviewReset,
    Requeue,
    Reconcile,
    Pilot,
    ToolRun(tool::ToolRunShape),
}

fn host_json(holder: &HostEntry) -> Value {
    json!({ "name": holder.name, "machine_id": holder.machine_id })
}

/// Name the answering host on an object answer.
fn with_host(mut value: Value, holder: &HostEntry) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.insert("host".into(), host_json(holder));
    }
    value
}

pub(super) fn render(render: Render, value: Value, holder: &HostEntry) -> CommandOut {
    match render {
        Render::Notice { verb } => Ok(crate::output::notice::render_notice(verb, value).into()),
        Render::DecisionRaise => {
            crate::command::decision::render_routed_raise(with_host(value, holder))
        }
        Render::TaskShow { fields } => {
            // The CLI's single-field JSON is the bare value. A current host
            // keys a `fields` projection by field name, so unwrap that key;
            // an older host's bare answer reaches here as MCP
            // structuredContent's `items`/`value` envelope, so undo that too.
            let value = if matches!(fields.as_slice(), [field] if field != "terminal")
                && value.as_object().is_some_and(|object| object.len() == 1)
            {
                value
                    .get("items")
                    .filter(|value| value.is_array())
                    .or_else(|| {
                        value
                            .get("value")
                            .filter(|value| !value.is_object() && !value.is_array())
                    })
                    .or_else(|| fields.first().and_then(|field| value.get(field)))
                    .cloned()
                    .unwrap_or(value)
            } else {
                value
            };
            let text = match fields.as_slice() {
                [] => task_summary(&value, holder),
                // Human field lines need keys even when the JSON value is an
                // object itself; terminal already has its documented key.
                [field] if field != "terminal" => {
                    field_lines(&json!({ field.as_str(): &value }), &fields)
                }
                _ => field_lines(&value, &fields),
            };
            // Routed text carries no styling of its own, so every control
            // sequence in it came from stored task text.
            let text = terminal_safe_text(&text);
            let doc = if fields.is_empty() {
                with_host(value, holder)
            } else {
                value
            };
            // Prose, like the local `task show`: a terminal word-wraps it.
            Ok(Payload::blocks(doc, vec![Block::prose(text)]).into())
        }
        Render::TaskWrite { verb } => {
            let id = value.get("id").and_then(Value::as_str).unwrap_or_default();
            let text = format!("{verb} task '{id}' on host '{}'", holder.name);
            Ok(Payload::detail(with_host(value, holder), text).into())
        }
        Render::ArtifactGet { out } => artifact_output(value, out, holder),
        Render::ReviewReset => Ok(Payload::detail(
            with_host(value, holder),
            crate::command::task::review_reset::REVIEW_RESET_TEXT,
        )
        .into()),
        Render::Requeue => {
            let text = crate::command::task::operation::requeue_text(&value);
            Ok(Payload::detail(with_host(value, holder), text).into())
        }
        Render::Pilot => Ok(Payload::document(with_host(value, holder)).into()),
        Render::Reconcile => {
            let text = crate::command::task::reconcile_review::reconciliation_text(&value);
            Ok(Payload::detail(with_host(value, holder), text).into())
        }
        Render::ToolRun(shape) => shape.render_tool_run_output(value),
    }
}

/// The human view of a routed `task show`: the task's own fields and where
/// they were read, without the local-only sidecars a remote answer lacks.
/// `Next:` and `Final Recovery:` use the same words as the local show.
fn task_summary(task: &Value, holder: &HostEntry) -> String {
    let text = |key: &str| task.get(key).and_then(Value::as_str).unwrap_or_default();
    let mut lines = vec![format!("ID: {}", text("id"))];
    if !text("url").is_empty() {
        lines.push(format!("URL: {}", text("url")));
    }
    lines.push(format!("Host: {} ({})", holder.name, holder.machine_id));
    if let Some(workspace) = task.get("workspace").and_then(Value::as_object) {
        let field = |key: &str| {
            workspace
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
        };
        lines.push(format!("Workspace: {} ({})", field("name"), field("id")));
    }
    for (label, key) in [
        ("Title", "title"),
        ("Status", "status"),
        ("Priority", "priority"),
        ("Complexity", "complexity"),
        ("Type", "type"),
        ("Description", "description"),
    ] {
        if !text(key).is_empty() {
            lines.push(format!("{label}: {}", text(key)));
        }
    }
    let list = |key: &str| {
        task.get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let criteria = list("acceptance_criteria");
    if !criteria.is_empty() {
        lines.push("Acceptance Criteria:".into());
        lines.extend(criteria.iter().map(|criterion| format!("  - {criterion}")));
    }
    let tags = list("tags");
    if !tags.is_empty() {
        lines.push(format!("Tags: {}", tags.join(", ")));
    }
    if let Some(next) = task.get("next_step") {
        lines.push(format!(
            "Next: {}",
            crate::command::task::next_step_text(next)
        ));
    }
    if let Some(record) = task.get("final_recovery") {
        lines.push(format!(
            "Final Recovery: {}",
            crate::command::task::final_recovery_text(record)
        ));
    }
    if let Some(hold) = task.get("completion_hold") {
        lines.push(format!(
            "Completion Hold: {}",
            crate::command::task::completion_hold_text(hold)
        ));
    }
    if let Some(owed) = task.get("owed_criteria") {
        lines.push("Owed After Deploy:".into());
        lines.extend(
            crate::command::task::owed_criteria_lines(owed)
                .into_iter()
                .map(|line| format!("  {line}")),
        );
    }
    if let Some(object) = task.as_object()
        && let Some(open_decisions) = open_decisions_error_text(object)
    {
        lines.push(format!("Open Decisions: {open_decisions}"));
    }
    lines.join("\n")
}

fn field_lines(value: &Value, fields: &[String]) -> String {
    let object = value.as_object().cloned().unwrap_or_else(Map::new);
    fields
        .iter()
        .map(|field| match object.get(field) {
            Some(Value::String(text)) => format!("{field}: {text}"),
            Some(other) => format!("{field}: {other}"),
            None => format!("{field}:"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A routed `task artifact get`. `--out` writes the answer's bytes exactly as
/// a local export does; without it only text prints, and any other payload is
/// read on the host that holds it.
fn artifact_output(value: Value, out: Option<PathBuf>, holder: &HostEntry) -> CommandOut {
    let read = TaskArtifactRead::from_answer(&value);
    let written_to = out.as_ref().map(|out| out.display().to_string());
    let mut doc = read.json(written_to.as_deref());
    doc["host"] = host_json(holder);
    let TaskArtifactRead { id, path, size, .. } = &read;
    if let Some(out) = out {
        read.export_to(&out)?;
        let text = format!(
            "Wrote {size} bytes of '{path}' from host '{}' to {}",
            holder.name,
            out.display()
        );
        return Ok(Payload::detail(doc, text).into());
    }
    let Some(content) = read.printable_text() else {
        return Err(OrbitError::InvalidInput(format!(
            "artifact '{path}' on task '{id}' is not text; read it on host '{}': `ssh {} orbit \
             task artifact get {id} {path} --out <FILE>`",
            holder.name, holder.ssh
        )));
    };
    Ok(Payload::detail(doc, content.to_string()).into())
}
