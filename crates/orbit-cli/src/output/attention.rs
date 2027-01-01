//! Human and structured output for `orbit attention` and `orbit attention wait`:
//! a labelled block per item on a terminal, and one tab-separated record per
//! item in plain mode.

use orbit_common::OrbitError;
use orbit_common::governance::attention::short::{
    attention_primary_ref_str, attention_single_line_reason,
};
use orbit_core::app::attention::{AttentionWaitOutcome, AttentionWaitStatus};
use orbit_types::plugin::escape_terminal_control;
use serde_json::{Value, json};

use crate::output::common::payload::{Block, CommandOutput, Payload};
use crate::output::common::sink::{OutputMode, OutputSink};
use crate::output::common::table::escape_plain;

/// Exit code when the wait ended with an empty delta and unchanged `degraded` set.
const WAIT_EXIT_TIMEOUT: i32 = 3;

/// Exit code when the delta is empty but the `degraded` set changed.
const WAIT_EXIT_DEGRADED_CHANGED: i32 = 4;

/// Exit code when the final read before the deadline failed, so the current state is unknown.
const WAIT_EXIT_UNREADABLE: i32 = 5;

/// The values used to render one operator attention item in human output.
#[derive(Debug)]
struct AttentionRow {
    severity: String,
    kind: String,
    host: Option<String>,
    workspace: String,
    reference: String,
    age: String,
    reason: String,
    next_command: String,
}

impl AttentionRow {
    /// The tab-separated plain-form header for `rows`: one label per field
    /// that [`Self::plain_fields`] emits, so the global `--header` labels
    /// attention the way it labels every other plain table.
    fn plain_header(rows: &[AttentionRow]) -> String {
        let mut labels = vec!["SEVERITY", "KIND"];
        if rows.iter().any(|row| row.host.is_some()) {
            labels.push("HOST");
        }
        labels.extend(["WORKSPACE", "REF", "AGE", "REASON"]);
        if rows.iter().any(|row| !row.next_command.is_empty()) {
            labels.push("NEXT");
        }
        labels.join("\t")
    }

    /// Format a labeled item block for terminal display.
    fn terminal_text(&self) -> String {
        let mut heading = format!(
            "{} {}",
            escape_terminal_control(&self.severity),
            escape_terminal_control(&self.kind),
        );
        if let Some(host) = self.host.as_ref().filter(|host| !host.is_empty()) {
            heading.push_str(&format!(" on {}", escape_terminal_control(host)));
        }
        if !self.workspace.is_empty() {
            heading.push_str(&format!(" — {}", escape_terminal_control(&self.workspace)));
        }
        if !self.reference.is_empty() {
            heading.push_str(&format!(" ({})", escape_terminal_control(&self.reference)));
        }
        if !self.age.is_empty() {
            heading.push_str(&format!(" [{}]", escape_terminal_control(&self.age)));
        }

        let mut text = format!(
            "{heading}\n  Reason: {}",
            escape_terminal_control(&self.reason)
        );
        if !self.next_command.is_empty() {
            text.push_str(&format!(
                "\n  Next: {}",
                escape_terminal_control(&self.next_command)
            ));
        }
        text
    }

    /// Fields for the stable plain record form, omitting an absent next action.
    fn plain_fields(&self) -> Vec<&str> {
        let mut fields = vec![
            self.severity.as_str(),
            self.kind.as_str(),
            self.workspace.as_str(),
            self.reference.as_str(),
            self.age.as_str(),
            self.reason.as_str(),
        ];
        if let Some(host) = self.host.as_deref() {
            fields.insert(2, host);
        }
        if !self.next_command.is_empty() {
            fields.push(self.next_command.as_str());
        }
        fields
    }
}

#[derive(Debug)]
struct ShortAttentionRow {
    severity: String,
    kind: String,
    workspace: String,
    reference: String,
    age: String,
    reason: String,
}

impl ShortAttentionRow {
    fn terminal_line(&self) -> String {
        let mut head = format!(
            "{} {}",
            escape_terminal_control(&self.severity),
            escape_terminal_control(&self.kind),
        );
        if !self.workspace.is_empty() {
            head.push(' ');
            head.push_str(&escape_terminal_control(&self.workspace));
        }
        if !self.reference.is_empty() {
            head.push(' ');
            head.push_str(&escape_terminal_control(&self.reference));
        }
        if !self.age.is_empty() {
            head.push_str(&format!(" [{}]", escape_terminal_control(&self.age)));
        }
        format!("{head} — {}", escape_terminal_control(&self.reason))
    }

    fn plain_fields(&self) -> [&str; 6] {
        [
            self.severity.as_str(),
            self.kind.as_str(),
            self.workspace.as_str(),
            self.reference.as_str(),
            self.age.as_str(),
            self.reason.as_str(),
        ]
    }
}

/// Render an attention envelope, local or merged by the federated client.
/// A federated envelope (one with `hosts`) includes the host in each item.
/// A `view: "short"` projection renders one line per item plus a one-line summary.
pub(crate) fn envelope_output(value: Value) -> Result<CommandOutput, OrbitError> {
    if is_short_response(&value) {
        Ok(attention_short_payload(value).into())
    } else {
        Ok(attention_payload(value, None).into())
    }
}

fn is_short_response(value: &Value) -> bool {
    value.get("filters").is_none()
        && value.get("message").is_none()
        && value.get("items").is_some_and(Value::is_array)
        && value.get("counts").is_some()
}

fn short_summary_line(value: &Value, row_count: usize, escape: impl Fn(&str) -> String) -> String {
    let counts = &value["counts"];
    let returned = counts["returned"].as_u64().unwrap_or(row_count as u64);
    let matching = counts["matching"].as_u64().unwrap_or(returned);
    let truncated = counts["truncated"].as_bool().unwrap_or(false);
    let head = if truncated {
        format!("{returned}/{matching} items")
    } else if returned == 1 {
        "1 item".to_string()
    } else {
        format!("{returned} items")
    };
    let mut details = Vec::new();
    for sev in ["critical", "high", "medium", "low"] {
        if let Some(count) = counts["by_severity"][sev].as_u64().filter(|n| *n > 0) {
            details.push(format!("{sev}: {count}"));
        }
    }
    if truncated {
        details.push("truncated".to_string());
    }
    let counts_text = if details.is_empty() {
        head
    } else {
        format!("{head} ({})", details.join(", "))
    };
    let degraded = value["degraded"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if degraded.is_empty() {
        format!("{counts_text}; degraded: 0")
    } else {
        let entries = degraded
            .iter()
            .map(|entry| {
                let scope = escape(entry["scope"].as_str().unwrap_or_default());
                let kind = escape(entry["kind"].as_str().unwrap_or_default());
                let code = escape(entry["code"].as_str().unwrap_or_default());
                format!("{scope} {kind}:{code}")
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("{counts_text}; degraded: {} ({entries})", degraded.len())
    }
}

fn attention_short_payload(value: Value) -> Payload {
    let mut records = value["items"].as_array().cloned().unwrap_or_default();
    let rows = records
        .iter()
        .map(|item| {
            let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
            ShortAttentionRow {
                severity: text(&item["severity"]),
                kind: text(&item["kind"]),
                workspace: text(&item["workspace"]),
                reference: text(&item["ref"]),
                age: item["age_s"]
                    .as_u64()
                    .map(|age| format!("{}h", age / 3600))
                    .unwrap_or_default(),
                reason: attention_single_line_reason(item["reason"].as_str().unwrap_or_default()),
            }
        })
        .collect::<Vec<_>>();
    let terminal_summary = short_summary_line(&value, rows.len(), |s| {
        escape_terminal_control(s).into_owned()
    });
    let plain_summary = short_summary_line(&value, rows.len(), escape_plain);
    let mut summary = json!({
        "counts": value["counts"],
        "cursor": value["cursor"],
        "degraded": value["degraded"],
    });
    if let Some(wait_grant) = value.get("wait_grant") {
        summary["wait_grant"] = wait_grant.clone();
    }
    records.push(json!({"summary": summary}));
    let block = Block::custom(move |sink| {
        if sink.mode() == OutputMode::Table {
            for row in &rows {
                println!("{}", sink.wrap_prose(&row.terminal_line()));
            }
            println!("{}", sink.wrap_prose(&terminal_summary));
        } else {
            if sink.plain_header() && !rows.is_empty() {
                println!("SEVERITY\tKIND\tWORKSPACE\tREF\tAGE\tREASON");
            }
            for row in &rows {
                let fields = row
                    .plain_fields()
                    .into_iter()
                    .map(escape_plain)
                    .collect::<Vec<_>>()
                    .join("\t");
                println!("{fields}");
            }
            println!("{plain_summary}");
        }
    });
    Payload::blocks(value, vec![block]).with_records(records)
}

/// Render a finished wait: the envelope plus a `wait` record naming why it
/// returned, with the exit code that tells a shell caller the same.
pub(crate) fn wait_output(outcome: AttentionWaitOutcome) -> Result<CommandOutput, OrbitError> {
    let (label, exit_code) = match outcome.status {
        AttentionWaitStatus::Changed => ("changed", 0),
        AttentionWaitStatus::DegradedChanged => ("degraded_changed", WAIT_EXIT_DEGRADED_CHANGED),
        AttentionWaitStatus::TimedOut => ("timeout", WAIT_EXIT_TIMEOUT),
        AttentionWaitStatus::Unreadable => ("unreadable", WAIT_EXIT_UNREADABLE),
    };
    let degraded_count = outcome
        .response
        .as_ref()
        .and_then(|response| response["degraded"].as_array())
        .map_or(0, Vec::len);
    let mut wait = json!({
        "status": label,
        "exit_code": exit_code,
        "waited_seconds": outcome.waited_seconds,
        // An empty `degraded` is the only all-clear a timeout can claim.
        "all_sources_readable": outcome.response.is_some() && degraded_count == 0,
    });
    if let Some(error) = &outcome.error {
        wait["error"] = json!(error);
    }
    let note = match outcome.status {
        AttentionWaitStatus::Changed => "attention changed".to_string(),
        AttentionWaitStatus::DegradedChanged => "the set of unreadable sources changed".to_string(),
        AttentionWaitStatus::TimedOut if degraded_count == 0 => {
            "timed out; nothing changed".to_string()
        }
        AttentionWaitStatus::TimedOut => format!(
            "timed out; nothing changed, but {degraded_count} source(s) were unreadable, so this is not all-clear"
        ),
        AttentionWaitStatus::Unreadable => format!(
            "attention could not be read: {}",
            escape_terminal_control(outcome.error.as_deref().unwrap_or("unknown error"))
        ),
    };
    let Some(mut response) = outcome.response else {
        let payload = Payload::detail(json!({"wait": wait}), note);
        return Ok(payload
            .with_exit_code(exit_code)
            .with_audit_message(label)
            .into());
    };
    response["wait"] = wait;
    Ok(attention_payload(response, Some(note))
        .with_exit_code(exit_code)
        .with_audit_message(label)
        .into())
}

fn attention_payload(value: Value, note: Option<String>) -> Payload {
    let federated = value["hosts"]
        .as_array()
        .is_some_and(|hosts| !hosts.is_empty());
    let mut blocks: Vec<Block> = note.map(Block::text).into_iter().collect();
    blocks.push(Block::text(
        escape_terminal_control(value["message"].as_str().unwrap_or_default()).into_owned(),
    ));
    let mut records = value["items"].as_array().cloned().unwrap_or_default();
    let mut rows = Vec::with_capacity(records.len());
    for item in &records {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        let reference =
            attention_primary_ref_str(item["kind"].as_str().unwrap_or_default(), &item["refs"])
                .unwrap_or_default();
        rows.push(AttentionRow {
            severity: text(&item["severity"]),
            kind: text(&item["kind"]),
            host: federated.then(|| text(&item["host"]["name"])),
            workspace: text(&item["workspace"]["name"]),
            reference,
            age: item["age_seconds"]
                .as_u64()
                .map(|age| format!("{}h", age / 3600))
                .unwrap_or_default(),
            reason: text(&item["reason"]),
            next_command: text(&item["next"]["command"]),
        });
    }
    if !rows.is_empty() {
        blocks.push(attention_rows_block(rows));
    }
    for host in value["acknowledged"].as_array().into_iter().flatten() {
        if let (Some(name), Some(reason)) = (host["name"].as_str(), host["reason"].as_str()) {
            blocks.push(Block::text(format!(
                "{} acknowledged offline: {}",
                escape_terminal_control(name),
                escape_terminal_control(reason),
            )));
        }
    }
    for degraded in value["degraded"].as_array().into_iter().flatten() {
        blocks.push(Block::text(format!(
            "{} {}: {}",
            escape_terminal_control(degraded["scope"].as_str().unwrap_or_default()),
            escape_terminal_control(degraded["kind"].as_str().unwrap_or_default()),
            escape_terminal_control(degraded["message"].as_str().unwrap_or_default()),
        )));
    }
    let mut summary = json!({
        "counts": value["counts"],
        "cursor": value["cursor"],
        "degraded": value["degraded"],
    });
    if let Some(acknowledged) = value.get("acknowledged") {
        summary["acknowledged"] = acknowledged.clone();
    }
    if let Some(wait) = value.get("wait") {
        summary["wait"] = wait.clone();
    }
    records.push(json!({"summary": summary}));
    Payload::blocks(value, blocks).with_records(records)
}

fn attention_rows_block(rows: Vec<AttentionRow>) -> Block {
    Block::custom(move |sink| emit_attention_rows(&rows, sink))
}

fn emit_attention_rows(rows: &[AttentionRow], sink: &OutputSink) {
    if sink.mode() == OutputMode::Table {
        for row in rows {
            println!("{}", sink.wrap_prose(&row.terminal_text()));
        }
    } else {
        if sink.plain_header() && !rows.is_empty() {
            println!("{}", AttentionRow::plain_header(rows));
        }
        for row in rows {
            let fields = row
                .plain_fields()
                .into_iter()
                .map(escape_plain)
                .collect::<Vec<_>>()
                .join("\t");
            println!("{fields}");
        }
    }
}
