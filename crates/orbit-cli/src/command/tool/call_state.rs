use clap::Args;
use orbit_core::Core;
use orbit_core::app::tool::{self, Command};
use serde_json::Value;

use crate::command::{CommandOut, ExecuteCore, Payload};
use crate::output::common::table::{Cell, Column, Table};

/// Read what this run's host recorded for the run's keyed calls.
///
/// With `--key`, it shows that one call (pending, completed, unsettled, or
/// unresolved); without it, the run's newest keyed calls: key, tool, state,
/// claim time, execution (`--json` also includes `input_digest`).
///
/// No record for a key means that call's outcome is unknown: check its effect
/// before repeating it. Details: the installed orbit skill reference
/// `cli-command-help-details.md`, section `orbit tool call-state`.
#[derive(Args)]
pub struct ToolCallStateArgs {
    /// The key a lost answer named
    #[arg(long, value_name = "KEY")]
    pub key: Option<String>,
}

impl ExecuteCore for ToolCallStateArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let doc = tool::exec(
            core,
            Command::CallState {
                key: self.key.clone(),
            },
        )?
        .into_value()?;
        let calls = doc["calls"].as_array().cloned().unwrap_or_default();
        let empty = match &self.key {
            Some(key) => format!(
                "the host holds no record of key {key}: whether that call ran is unknown, so \
                 check its effect before calling again"
            ),
            None => "this run has no keyed calls on record".to_string(),
        };
        let mut table = Table::new(vec![
            Column::new("KEY").fixed(),
            Column::new("TOOL"),
            Column::new("STATE"),
            Column::new("CLAIMED").fixed(),
            Column::new("EXECUTION").fixed(),
        ])
        .empty_message(empty);
        for call in &calls {
            table.add_row(vec![
                Cell::new(text(call, "key")),
                Cell::new(text(call, "tool")),
                Cell::new(state(call)),
                Cell::new(text(call, "claimed_at")),
                Cell::new(text(call, "execution_id")),
            ]);
        }
        Ok(Payload::enveloped_list(doc, calls, table).into())
    }
}

fn text<'a>(call: &'a Value, field: &str) -> &'a str {
    call[field].as_str().unwrap_or_default()
}

/// A call's state as one line: a completed call names its status, and an
/// owner's finding when one resolved it. A claimed worker's owner, when asked,
/// adds what it recorded.
fn state(call: &Value) -> String {
    let own = claim_state(call);
    match call.get("owner") {
        Some(owner) if owner.is_object() => format!("{own}; owner: {}", claim_state(owner)),
        _ => own,
    }
}

fn claim_state(call: &Value) -> String {
    let status = call["status"].as_str();
    match (text(call, "state"), status, call["owner_finding"].as_str()) {
        ("unsettled", Some(status), _) => {
            format!("completed ({status}), with a step whose outcome is unknown")
        }
        ("completed", Some(status), Some(finding)) => {
            format!("completed ({status}), resolved by an owner as {finding}")
        }
        ("completed", Some(status), None) => format!("completed ({status})"),
        (state, ..) => state.to_string(),
    }
}
