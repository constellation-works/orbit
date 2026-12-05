use serde_json::Value;

use super::support::{joined, text};
use crate::output::common::payload::Block;
use crate::output::common::table::{Column, Table};

pub(super) fn block(value: &Value) -> Block {
    Block::table(list_table(value))
}

fn list_table(value: &Value) -> Table {
    let mut table = Table::new(vec![
        Column::new("TASK").fixed(),
        Column::new("SEAT"),
        Column::new("STATE"),
        Column::new("RIGHTS"),
        Column::new("WORKSPACES"),
        Column::new("REQUESTS"),
        Column::new("GOAL"),
    ])
    .empty_message("no resident mandates");
    for row in value["mandates"].as_array().into_iter().flatten() {
        table.add_row(vec![
            text(&row["task_id"]),
            text(&row["seat"]),
            if row["stalled"] == true {
                format!("{} (stalled)", text(&row["state"]))
            } else {
                text(&row["state"])
            },
            joined(&row["rights"]),
            joined(&row["workspaces"]),
            text(&row["open_requests"]),
            text(&row["goal"]),
        ]);
    }
    for seat in value["seats"].as_array().into_iter().flatten() {
        if !seat["task_id"].is_null() {
            continue;
        }
        let state_label = match seat["status"].as_str() {
            Some("between_shifts") => "between shifts".to_string(),
            Some("fill_failed") => "fill failed (stalled)".to_string(),
            Some(other) => other.to_string(),
            None => "-".to_string(),
        };
        table.add_row(vec![
            "-".to_string(),
            text(&seat["seat"]),
            state_label,
            "-".to_string(),
            text(&seat["seat"]),
            "0".to_string(),
            text(&seat["reason"]),
        ]);
    }
    table
}
