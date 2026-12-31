use orbit_core::app::task::Outcome;
use serde_json::Value;

use super::support::text;
use crate::command::{CommandOut, Payload};
use crate::output::common::payload::Block;
use crate::output::common::table::{Column, Table};

pub(super) fn render(outcome: Outcome) -> CommandOut {
    let value = outcome.into_answer()?;
    let rendered = list_blocks(&value);
    let records = value["requests"].as_array().cloned().unwrap_or_default();
    Ok(Payload::blocks(value, rendered)
        .with_records(records)
        .into())
}

pub(super) fn list_blocks(value: &Value) -> Vec<Block> {
    // GATE, RISK and EXPIRES are optional under width pressure; REQUEST,
    // TASK and STATE stay whole.
    let mut table = Table::new(vec![
        Column::new("REQUEST").fixed(),
        Column::new("TASK").fixed(),
        Column::new("GATE").fixed().optional(),
        Column::new("STATE").fixed(),
        Column::new("RISK").fixed().optional(),
        Column::new("CATEGORY"),
        Column::new("ANSWERS"),
        Column::new("EXPIRES").fixed().optional(),
    ])
    .empty_message("no decision requests");
    for request in value["requests"].as_array().into_iter().flatten() {
        // A summary row names only the chosen answer, not the offered ones.
        let answers = match request["answers"].as_array() {
            Some(answers) => answers
                .iter()
                .filter_map(|answer| answer["id"].as_str())
                .collect::<Vec<_>>()
                .join(", "),
            None => text(&request["answer"]["id"]),
        };
        table.add_row(vec![
            text(&request["id"]),
            text(&request["task_id"]),
            text(&request["gate"]),
            text(&request["state"]),
            text(&request["risk_tier"]),
            text(&request["category"]),
            answers,
            text(&request["expires_at"]),
        ]);
    }
    if value["truncated"].as_bool() == Some(true) {
        table = table.trailing_notice(format!(
            "showing {} of {} matching requests; use --offset or --limit for more",
            value["count"], value["total"],
        ));
    }
    for warning in value["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        table = table.trailing_notice(format!("warning: {warning}"));
    }
    vec![Block::table(table)]
}
