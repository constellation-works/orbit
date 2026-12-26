//! `orbit task show` rendering, from the `orbit.task.show` answer.
//!
//! The record, its sidecars and its operator guidance (`next_step`,
//! `final_recovery`) all arrive in the tool's JSON. Two things are added here
//! for the human reader: the workspace the task was read from, and the status
//! of each relation target, a presentation lookup the tool's `relations`
//! projection does not carry. Both arrive with the answer, as does the run
//! that owns the task.

use orbit_cmd::task_owner::WorkspaceIdentity;
use orbit_common::OrbitError;
use orbit_core::app::task::{Outcome, Shown};
use orbit_types::task::{
    GITHUB_PR_EXTERNAL_REF_SYSTEM, NO_DRAIN_TAG, TaskComment, TaskHistoryEntry,
    history_note_summary,
};
use orbit_types::workflow::JobRun;
use serde_json::{Map, Value};
use std::fmt::Write as _;

use super::output::{
    format_task_history_event, is_human_visible_history_event, warn_unresolved_crew,
};
use super::pilot_comment::terminal_safe_text;
use super::support::attach_bound_workspace_identity;
use crate::command::{Block, CommandOut, Payload};
use crate::output::common::color::{Domain, bold, dimmed, text};
use crate::output::common::timestamp::{short_utc, short_utc_str};

pub(super) fn render(input: &Map<String, Value>, outcome: Outcome) -> CommandOut {
    match input.get("fields").map(strings) {
        Some(fields) => {
            let value = outcome.into_answer()?;
            // The tool's `fields` projection keys even one field; the CLI
            // keeps its bare single-field JSON, so unwrap that one key
            // before rendering either surface.
            let value = single_field_value(&value, &fields);
            let text = fields_text(&value, &fields)?;
            Ok(Payload::blocks(value, vec![Block::prose(text)]).into())
        }
        None => record(input, *outcome.into_shown()?),
    }
}

/// The full record. The task may have been reached through the global
/// registry rather than the cwd, so it names where it was read from.
fn record(input: &Map<String, Value>, shown: Shown) -> CommandOut {
    let Shown {
        answer: value,
        workspace,
        relation_statuses: status_by_id,
        run,
    } = shown;
    let owner = workspace.map(|(id, name)| WorkspaceIdentity { id, name });
    let mut doc = attach_bound_workspace_identity(
        "orbit.task.show",
        &Value::Object(input.clone()),
        owner.as_ref(),
        value,
    )?;
    let object = doc.as_object_mut().ok_or_else(|| {
        OrbitError::Execution("task JSON projection did not produce an object".to_string())
    })?;
    // The guidance keys follow the workspace identity in the document.
    for key in ["next_step", "final_recovery"] {
        if let Some(guidance) = object.shift_remove(key) {
            object.insert(key.to_string(), guidance);
        }
    }
    warn_unresolved_crew(object);
    let task = &*object;

    let field = |key: &str| task.get(key).and_then(Value::as_str);
    let list = |key: &str| task.get(key).map(strings).unwrap_or_default();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} {}",
        bold("ID:"),
        terminal_safe_text(field("id").unwrap_or_default())
    );
    if let Some(url) = field("url") {
        let _ = writeln!(out, "{} {}", bold("URL:"), terminal_safe_text(url));
    }
    if let Some(owner) = &owner {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Workspace:"),
            terminal_safe_text(&owner.label())
        );
    }
    if let Some(parent_id) = field("parent_id") {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Parent Task:"),
            terminal_safe_text(parent_id)
        );
    }
    let _ = writeln!(
        out,
        "{} {}",
        bold("Title:"),
        terminal_safe_text(field("title").unwrap_or_default())
    );
    let _ = writeln!(
        out,
        "{} {}",
        bold("Status:"),
        text(
            &terminal_safe_text(field("status").unwrap_or_default()),
            Domain::TaskStatus
        )
    );
    if let Some(run) = run_summary(run, task) {
        let _ = writeln!(out, "{run}");
    }
    let pr = pr_summary(task);
    if let Some(pr) = &pr {
        let _ = writeln!(out, "{pr}");
    }
    let _ = writeln!(
        out,
        "{} {}",
        bold("Priority:"),
        text(
            &terminal_safe_text(field("priority").unwrap_or_default()),
            Domain::Priority
        )
    );
    if let Some(complexity) = field("complexity") {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Complexity:"),
            terminal_safe_text(complexity)
        );
    }
    if let Some(readiness) = task.get("readiness").and_then(readiness_text) {
        let _ = writeln!(out, "{} {readiness}", bold("Readiness:"));
    }
    let _ = writeln!(
        out,
        "{} {}",
        bold("Type:"),
        terminal_safe_text(field("type").unwrap_or_default())
    );
    if let Some(description) = field("description").filter(|value| !value.is_empty()) {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Description:"),
            terminal_safe_text(description)
        );
    }
    let criteria = list("acceptance_criteria");
    if !criteria.is_empty() {
        let _ = writeln!(out, "{}", bold("Acceptance Criteria:"));
        for criterion in criteria {
            let _ = writeln!(out, "  - {}", terminal_safe_text(criterion));
        }
    }
    if !list("dependencies").is_empty() {
        let _ = writeln!(out, "{}", bold("Dependencies:"));
        for dependency in list("resolved_dependencies") {
            let _ = writeln!(out, "  - {}", terminal_safe_text(dependency));
        }
    }
    let relations = task
        .get("relations")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if !relations.is_empty() {
        let _ = writeln!(out, "{}", bold("Relations:"));
        for relation in relations {
            let target = relation
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let status = relation
                .get("verification")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| status_by_id.get(target).map(ToString::to_string))
                .unwrap_or_else(|| "missing".to_string());
            let regression = relation
                .get("regression")
                .map(|regression| {
                    let part = |key| regression.get(key).and_then(Value::as_str);
                    let sites = regression
                        .get("sites")
                        .and_then(Value::as_array)
                        .map(|sites| {
                            let sites = sites.iter().filter_map(Value::as_str).collect::<Vec<_>>();
                            format!(", sites: {}", sites.join(", "))
                        })
                        .unwrap_or_default();
                    format!(
                        " (nature: {}, escape: {}, severity: {}, severity source: {}{sites})",
                        part("nature").unwrap_or_default(),
                        part("escape").unwrap_or_default(),
                        part("severity").unwrap_or_default(),
                        part("severity_source").unwrap_or_default()
                    )
                })
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  - {}: {} [{}]{}",
                terminal_safe_text(
                    relation
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                ),
                terminal_safe_text(target),
                terminal_safe_text(&status),
                terminal_safe_text(&regression)
            );
        }
    }
    let artifacts = task
        .get("artifacts")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if !artifacts.is_empty() {
        if artifacts.len() > 5 {
            let _ = writeln!(
                out,
                "{} {} total (showing first 5)",
                bold("Artifacts:"),
                artifacts.len()
            );
        } else {
            let _ = writeln!(out, "{} {}", bold("Artifacts:"), artifacts.len());
        }
        for artifact in artifacts.iter().take(5) {
            let _ = writeln!(out, "  - {}", artifact_label(artifact));
        }
    }
    let tags = list("tags");
    if !tags.is_empty() {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Tags:"),
            terminal_safe_text(&tags.join(", "))
        );
    }
    if let Some(hold) = task.get("hold").and_then(hold_text) {
        let _ = writeln!(out, "{} {hold}", bold("Hold:"));
    } else if tags.contains(&NO_DRAIN_TAG) {
        let _ = writeln!(out, "{} No hold recorded", bold("Hold:"));
    }
    if let Some(os) = task.get("os_requirement").filter(|value| value.is_object()) {
        let invalid = os.get("invalid").map(strings).unwrap_or_default();
        let runs_on = if invalid.is_empty()
            || matches!(
                os.get("state").and_then(Value::as_str),
                Some("unresolved" | "conflict")
            ) {
            terminal_safe_text(
                os.get("describe")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
        } else {
            format!(
                "no host until retagged ({})",
                terminal_safe_text(&invalid.join(", "))
            )
        };
        let _ = writeln!(out, "{} {runs_on}", bold("Runs on:"));
    }
    let requires_labels = list("requires_labels");
    if !requires_labels.is_empty() {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Requires Labels:"),
            terminal_safe_text(&requires_labels.join(", "))
        );
    }
    if let Some(wait) = task.get("placement_wait").and_then(Value::as_str) {
        let _ = writeln!(out, "{} {}", bold("Placement:"), terminal_safe_text(wait));
    }
    let required_tools = list("required_tools");
    if !required_tools.is_empty() {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Required Tools:"),
            terminal_safe_text(&required_tools.join(", "))
        );
    }
    let granted_tools = list("granted_tools");
    if !granted_tools.is_empty() {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Granted Tools:"),
            terminal_safe_text(&granted_tools.join(", "))
        );
    }
    let external_refs = task
        .get("external_refs")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let visible_external_refs = external_refs
        .iter()
        .filter(|external_ref| {
            pr.is_none()
                || external_ref.get("system").and_then(Value::as_str)
                    != Some(GITHUB_PR_EXTERNAL_REF_SYSTEM)
        })
        .collect::<Vec<_>>();
    if !visible_external_refs.is_empty() {
        let _ = writeln!(out, "{}", bold("External refs:"));
        for external_ref in visible_external_refs {
            let part = |key: &str| {
                external_ref
                    .get(key)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            };
            match external_ref.get("url").and_then(Value::as_str) {
                Some(url) => {
                    let _ = writeln!(
                        out,
                        "  - {}: {} [{}]",
                        terminal_safe_text(part("system")),
                        terminal_safe_text(part("id")),
                        terminal_safe_text(url)
                    );
                }
                None => {
                    let _ = writeln!(
                        out,
                        "  - {}: {}",
                        terminal_safe_text(part("system")),
                        terminal_safe_text(part("id"))
                    );
                }
            }
        }
    }
    if let Some(plan) = field("plan").filter(|value| !value.is_empty()) {
        let _ = writeln!(out, "{} {}", bold("Plan:"), terminal_safe_text(plan));
    }
    if let Some(summary) = field("execution_summary").filter(|value| !value.is_empty()) {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Execution Summary:"),
            terminal_safe_text(summary)
        );
    }
    let comments = sidecar::<TaskComment>(task.get("comments"))?;
    if !comments.is_empty() {
        let _ = writeln!(out, "{}", bold("Comments:"));
        for comment in &comments {
            let _ = writeln!(out, "  {}", comment_line(comment));
        }
    }
    out.push_str(&pilot_notes_block(task.get("pilot_notes")));
    let context_files = list("context_files");
    if !context_files.is_empty() {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Context:"),
            terminal_safe_text(&context_files.join(", "))
        );
    }
    let creator = task
        .get("actor")
        .and_then(crate::output::common::record_actor::read_actor);
    for (label, key) in [
        ("Created By:", "created_by"),
        ("Created By Model:", "created_by_model"),
        ("Planned By:", "planned_by"),
        ("Implemented By:", "implemented_by"),
        ("Execution Crew:", "crew"),
        ("Orchestrator:", "orchestrator"),
        ("Orchestrator Model:", "orchestrator_model"),
        ("Origin:", "origin"),
    ] {
        if let Some(actor) = &creator {
            if key == "created_by" {
                let _ = writeln!(
                    out,
                    "{} {}",
                    bold(label),
                    terminal_safe_text(&actor.to_string())
                );
                continue;
            }
            if key == "created_by_model" && actor.model.as_deref() == field(key) {
                continue;
            }
        }
        let Some(value) = field(key) else { continue };
        match field("orchestrator_model_source").filter(|_| key == "orchestrator_model") {
            Some(source) => {
                let _ = writeln!(
                    out,
                    "{} {} ({})",
                    bold(label),
                    terminal_safe_text(value),
                    terminal_safe_text(source)
                );
            }
            None => {
                let _ = writeln!(out, "{} {}", bold(label), terminal_safe_text(value));
            }
        }
    }
    let history = sidecar::<TaskHistoryEntry>(task.get("history"))?;
    let visible_history: Vec<_> = history
        .iter()
        .filter(|entry| is_human_visible_history_event(&entry.event))
        .collect();
    if !visible_history.is_empty() {
        let _ = writeln!(out, "{}", bold("History:"));
        for entry in visible_history {
            let _ = writeln!(out, "  {}", history_line(entry));
        }
    }
    // A run failure leaves the task `blocked`, which automation skips: say
    // what an operator does about it.
    if let Some(next) = task.get("next_step") {
        let _ = writeln!(out, "{} {}", bold("Next:"), next_step_text(next));
    }
    // The last automated final-recovery decision.
    if let Some(record) = task.get("final_recovery") {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Final Recovery:"),
            final_recovery_text(record)
        );
    }
    // The `completion.hold` rule that kept a `--complete` run's task here.
    if let Some(hold) = task.get("completion_hold") {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Completion Hold:"),
            completion_hold_text(hold)
        );
    }
    // Criteria the delivery owes until the deployed build is measured.
    if let Some(owed) = task.get("owed_criteria") {
        let _ = writeln!(out, "{}", bold("Owed After Deploy:"));
        for line in owed_criteria_lines(owed) {
            let _ = writeln!(out, "  {line}");
        }
    }
    if let Some(open_decisions) = open_decisions_error_text(task) {
        let _ = writeln!(out, "{} {open_decisions}", bold("Open Decisions:"));
    }
    if pr.is_none()
        && let Some(pr_status) = field("pr_status")
    {
        let _ = writeln!(
            out,
            "{} {}",
            bold("PR Status:"),
            terminal_safe_text(pr_status)
        );
    }
    if let Some(review) = task.get("review") {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Review:"),
            terminal_safe_text(&review.to_string())
        );
    }
    if let Some(source_task_id) = field("source_task_id") {
        let _ = writeln!(
            out,
            "{} {}",
            bold("Source Task:"),
            terminal_safe_text(source_task_id)
        );
    }
    for (label, key) in [
        ("Scheduled:", "not_before"),
        ("Actual start:", "started_at"),
    ] {
        if let Some(value) = field(key) {
            let _ = writeln!(out, "{} {}", bold(label), timestamp(value));
        }
    }
    let _ = writeln!(
        out,
        "{} {}",
        bold("Created:"),
        dimmed(&timestamp(field("created_at").unwrap_or_default()))
    );
    let _ = writeln!(
        out,
        "{} {}",
        bold("Updated:"),
        dimmed(&timestamp(field("updated_at").unwrap_or_default()))
    );
    // Prose: a terminal word-wraps each line to its width, keeping the indent;
    // pipes and `--format plain` keep the text whole.
    Ok(Payload::blocks(doc, vec![Block::prose(out)]).into())
}

/// The operator-facing run summary belongs only on active and review tasks,
/// which is when the answer carries the run. A run that could not be read
/// shows as unknown.
fn run_summary(run: Option<Option<JobRun>>, task: &Map<String, Value>) -> Option<String> {
    let run = run?;
    let run_id = task.get("job_run_id").and_then(Value::as_str)?;
    let state = run
        .as_ref()
        .map(|run| format!("{:?}", run.state).to_ascii_lowercase())
        .unwrap_or_else(|| "unknown".to_string());
    let task_machine = task.get("job_run_machine").and_then(location_label);
    let run_machine = run
        .as_ref()
        .and_then(|run| run.executed_on.as_ref())
        .and_then(|location| {
            location_label_parts(
                Some(location.machine_id.as_str()),
                location.machine_name.as_deref(),
            )
        });
    let machine = task_machine
        .or(run_machine)
        .unwrap_or_else(|| "unknown host".to_string());
    Some(format!(
        "Run: {} on {} ({})",
        terminal_safe_text(run_id),
        terminal_safe_text(&machine),
        terminal_safe_text(&state)
    ))
}

fn location_label(location: &Value) -> Option<String> {
    location_label_parts(
        location.get("machine_id").and_then(Value::as_str),
        location.get("machine_name").and_then(Value::as_str),
    )
}

fn location_label_parts(machine_id: Option<&str>, machine_name: Option<&str>) -> Option<String> {
    machine_name
        .filter(|name| !name.is_empty())
        .or_else(|| machine_id.filter(|id| !id.is_empty()))
        .map(ToOwned::to_owned)
}

/// The PR's stored review status moves beside its number in the summary.
/// The show record orders `external_refs` with the latest recorded `github-pr`
/// first, so the first match is the task's current delivery (a requeued task
/// that opened a fresh pull request no longer reports the closed earlier one).
fn pr_summary(task: &Map<String, Value>) -> Option<String> {
    let pull_request = task
        .get("external_refs")
        .and_then(Value::as_array)?
        .iter()
        .find(|external_ref| {
            external_ref.get("system").and_then(Value::as_str)
                == Some(GITHUB_PR_EXTERNAL_REF_SYSTEM)
        })?;
    let number = pull_request.get("id").and_then(Value::as_str)?;
    let state = task
        .get("pr_status")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    Some(format!(
        "PR: #{} ({})",
        terminal_safe_text(number),
        terminal_safe_text(state)
    ))
}

/// Unwrap a one-field projection to its bare value, for the CLI's
/// single-field JSON. `terminal` alone stays keyed, as the tool
/// answers it; anything already bare is left as it is.
fn single_field_value(value: &Value, fields: &[&str]) -> Value {
    let [field] = fields else {
        return value.clone();
    };
    if *field == "terminal" {
        return value.clone();
    }
    value.get(field).cloned().unwrap_or_else(|| value.clone())
}

/// The text of a `--fields` projection: one field's value bare, several each
/// under a `Field:` heading.
fn fields_text(value: &Value, fields: &[&str]) -> Result<String, OrbitError> {
    let mut text = String::new();
    if let [field] = fields {
        // `terminal` alone stays keyed as an object.
        let value = if *field == "terminal" {
            value.get("terminal").unwrap_or(&Value::Null)
        } else {
            value
        };
        write_field(value, field, &mut text)?;
        return Ok(text);
    }
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        let _ = writeln!(text, "{} {}", bold("Field:"), terminal_safe_text(field));
        write_field(value.get(*field).unwrap_or(&Value::Null), field, &mut text)?;
    }
    Ok(text)
}

fn write_field(value: &Value, field: &str, text: &mut String) -> Result<(), OrbitError> {
    match field {
        "comments" => {
            for comment in sidecar::<TaskComment>(Some(value))? {
                let _ = writeln!(text, "{}", comment_line(&comment));
            }
        }
        "history" => {
            for entry in sidecar::<TaskHistoryEntry>(Some(value))? {
                if is_human_visible_history_event(&entry.event) {
                    let _ = writeln!(text, "{}", history_line(&entry));
                }
            }
        }
        "acceptance_criteria" => {
            for criterion in strings(value) {
                let _ = writeln!(text, "- {}", terminal_safe_text(criterion));
            }
        }
        "dependencies"
        | "resolved_dependencies"
        | "tags"
        | "required_tools"
        | "granted_tools"
        | "requires_labels"
        | "context_files" => {
            for item in strings(value) {
                let _ = writeln!(text, "{}", terminal_safe_text(item));
            }
        }
        "relations" => {
            for relation in value.as_array().map_or(&[][..], Vec::as_slice) {
                let _ = writeln!(text, "{}", terminal_safe_text(&relation.to_string()));
            }
        }
        "readiness" => {
            if let Some(readiness) = readiness_text(value) {
                text.push_str(&readiness);
            }
        }
        "hold" => {
            if let Some(hold) = hold_text(value) {
                text.push_str(&hold);
            }
        }
        "artifacts" => {
            for (index, artifact) in value
                .as_array()
                .map_or(&[][..], Vec::as_slice)
                .iter()
                .enumerate()
            {
                if index > 0 {
                    text.push('\n');
                }
                let _ = writeln!(text, "{} {}", bold("Artifact:"), artifact_label(artifact));
            }
        }
        _ => match value {
            Value::String(value) => text.push_str(&terminal_safe_text(value)),
            Value::Null => {}
            // JSON encoding escapes C0 controls but leaves DEL and C1 raw.
            value => text.push_str(&terminal_safe_text(&value.to_string())),
        },
    }
    Ok(())
}

fn hold_text(value: &Value) -> Option<String> {
    let field = |name| value.get(name)?.as_str();
    Some(format!(
        "{} — release when {} (set by {} at {})",
        terminal_safe_text(field("reason")?),
        terminal_safe_text(field("until")?),
        terminal_safe_text(field("set_by")?),
        terminal_safe_text(field("set_at")?),
    ))
}

/// The human readiness readout of a `proposed` or `backlog` task: `ready` or
/// `not ready`, then one indented line per gap with its fix, marking a gap an
/// operator waived. `None` for any
/// other status, whose record carries no readiness.
fn readiness_text(readiness: &Value) -> Option<String> {
    let ready = readiness.get("ready")?.as_bool()?;
    let mut text = String::from(if ready { "ready" } else { "not ready" });
    for gap in readiness
        .get("gaps")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
    {
        let part = |key: &str| gap.get(key).and_then(Value::as_str).unwrap_or_default();
        let waived = if gap.get("waived").and_then(Value::as_bool) == Some(true) {
            ", waived"
        } else {
            ""
        };
        let _ = write!(
            text,
            "\n  - {} [{}{waived}]: {} Fix: {}.",
            terminal_safe_text(part("code")),
            terminal_safe_text(part("severity")),
            terminal_safe_text(part("message")),
            terminal_safe_text(part("fix"))
        );
    }
    Some(text)
}

/// An artifact's path, media type, size and recorded writer. The full record names the size
/// `size_bytes`; the `artifacts` projection names it `size`.
fn artifact_label(artifact: &Value) -> String {
    let part = |key: &str| {
        artifact
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let size = artifact
        .get("size_bytes")
        .or_else(|| artifact.get("size"))
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let mut label = format!(
        "{} ({}, {size} bytes)",
        terminal_safe_text(part("path")),
        terminal_safe_text(part("media_type"))
    );
    if let Some(actor) = artifact
        .get("actor")
        .and_then(crate::output::common::record_actor::read_actor)
    {
        let _ = write!(label, " · {}", terminal_safe_text(&actor.to_string()));
    }
    label
}

/// The `Pilot notes:` block under the pilot's summary: one label and its text
/// per note, empty when the assessment has none. A note is a model's text, so
/// control characters other than newline and tab never reach the terminal.
fn pilot_notes_block(notes: Option<&Value>) -> String {
    let mut out = String::new();
    let notes = notes
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if notes.is_empty() {
        return out;
    }
    let _ = writeln!(out, "{}", bold("Pilot notes:"));
    for note in notes {
        let part = |key: &str| note.get(key).and_then(Value::as_str).unwrap_or_default();
        let text = terminal_safe_text(part("text"));
        let mut lines = text.lines();
        let _ = writeln!(
            out,
            "  - {}: {}",
            terminal_safe_text(part("label")),
            lines.next().unwrap_or_default()
        );
        for line in lines {
            let _ = writeln!(out, "    {line}");
        }
    }
    out
}

fn comment_line(comment: &TaskComment) -> String {
    let writer = terminal_safe_text(
        &comment
            .actor
            .as_deref()
            .map_or_else(|| comment.by.clone(), ToString::to_string),
    );
    format!(
        "{} {}: {}",
        dimmed(&format!("[{}]", short_utc(comment.at))),
        writer,
        super::pilot_comment::comment_presentation(comment)
    )
}

fn history_line(entry: &TaskHistoryEntry) -> String {
    let stamp = dimmed(&format!("[{}]", short_utc(entry.at)));
    let provenance = match (entry.surface, entry.caller.as_deref()) {
        (Some(surface), Some(caller)) => {
            format!(
                " [{} · {}]",
                terminal_safe_text(&surface.to_string()),
                terminal_safe_text(caller)
            )
        }
        (Some(surface), None) => {
            format!(" [{}]", terminal_safe_text(&surface.to_string()))
        }
        (None, Some(caller)) => format!(" [{}]", terminal_safe_text(caller)),
        (None, None) => String::new(),
    };
    let writer = terminal_safe_text(
        &entry
            .actor
            .as_deref()
            .map_or_else(|| entry.by.clone(), ToString::to_string),
    );
    let event = terminal_safe_text(&format_task_history_event(entry));
    match &entry.note {
        Some(note) => {
            let summary = terminal_safe_text(&history_note_summary(note));
            format!("{stamp} {}{provenance}: {} ({summary})", writer, event)
        }
        None => format!("{stamp} {}{provenance}: {}", writer, event),
    }
}

/// The words after `Next:` on a task show. Local and routed text both use this.
pub(crate) fn next_step_text(next: &Value) -> String {
    let part = |key: &str| next.get(key).and_then(Value::as_str).unwrap_or_default();
    let requeue = terminal_safe_text(part("requeue_command"));
    if let Some(resume) = next.get("resume_command").and_then(Value::as_str) {
        let resume = terminal_safe_text(resume);
        return format!(
            "run `{resume}` to retry the failed work, or move the task back to backlog with `{requeue}`"
        );
    }
    if requeue.starts_with("orbit run cancel ") {
        format!("stop the live run with `{requeue}` before moving the task back to backlog")
    } else {
        format!("move the task back to backlog with `{requeue}` to run it again")
    }
}

/// The words after `Final Recovery:` on a task show, and an indented
/// `Fault:` line when the decision recorded one (an older decision reads as
/// `unknown` with no evidence and prints none). Local and routed text both
/// use this.
pub(crate) fn final_recovery_text(record: &Value) -> String {
    let part = |key: &str| record.get(key).and_then(Value::as_str).unwrap_or_default();
    let mut text = format!(
        "{} ({}) by run {} at {}",
        terminal_safe_text(part("decision")),
        terminal_safe_text(part("outcome")),
        terminal_safe_text(part("run_id")),
        timestamp(part("at"))
    );
    let fault = terminal_safe_text(part("fault"));
    let evidence = terminal_safe_text(part("fault_evidence"));
    if !fault.is_empty() && (fault != "unknown" || !evidence.is_empty()) {
        text.push_str(&format!("\n  Fault: {fault}"));
        if !evidence.is_empty() {
            text.push_str(&format!(" ({evidence})"));
        }
    }
    text
}

/// The words after `Completion Hold:` on a task show: the rule, the field
/// and value that matched and what they matched, and the run it held. Local
/// and routed text both use this.
pub(crate) fn completion_hold_text(hold: &Value) -> String {
    let part = |key: &str| hold.get(key).and_then(Value::as_str).unwrap_or_default();
    let task = match part("matched_task_id") {
        "" => String::new(),
        id => format!(" (bundled task {})", terminal_safe_text(id)),
    };
    format!(
        "held for review: {} {} matched {}{task} (rule {}, run {})",
        terminal_safe_text(part("field")),
        terminal_safe_text(part("pattern")),
        terminal_safe_text(part("matched")),
        terminal_safe_text(part("rule")),
        terminal_safe_text(part("run_id"))
    )
}

/// One line per owed criterion on a task show: its state, host, command and
/// target. Local and routed text both use this.
pub(crate) fn owed_criteria_lines(owed: &Value) -> Vec<String> {
    owed.as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            let part = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default();
            format!(
                "{}. [{}] on {}: `{}` (target {})",
                entry
                    .get("criterion")
                    .and_then(Value::as_u64)
                    .unwrap_or_default(),
                terminal_safe_text(part("state")),
                terminal_safe_text(part("host")),
                terminal_safe_text(part("command")),
                terminal_safe_text(part("target"))
            )
        })
        .collect()
}

/// The words after `Open Decisions:` on a task show when unreadable pilot
/// evidence prevented determining whether a pending pilot-admission decision
/// is open. Local and routed text both use this.
pub(crate) fn open_decisions_error_text(task: &Map<String, Value>) -> Option<String> {
    let error = task.get("open_decisions_error").and_then(Value::as_str)?;
    let has_open = task
        .get("open_decisions")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty());
    let safe = terminal_safe_text(error);
    if has_open {
        Some(format!(
            "incomplete — pilot-backed decisions could not be determined ({safe})"
        ))
    } else {
        Some(format!("unknown — could not be determined ({safe})"))
    }
}

/// A sidecar the tool serialized from its typed records.
fn sidecar<T: serde::de::DeserializeOwned>(value: Option<&Value>) -> Result<Vec<T>, OrbitError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|error| OrbitError::Execution(format!("task show sidecar: {error}"))),
    }
}

fn timestamp(value: &str) -> String {
    terminal_safe_text(&short_utc_str(value))
}

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}
