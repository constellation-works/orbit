use serde_json::Value;

use super::support::text;
use crate::output::common::payload::Block;
use crate::output::common::table::{Column, Table};
use crate::output::common::timestamp::short_utc_str;

pub(super) fn blocks(value: &Value) -> Vec<Block> {
    vec![Block::table(list_table(value))]
}

fn list_table(value: &Value) -> Table {
    let mut table = Table::new(vec![
        Column::new("ID").fixed(),
        Column::new("NAME"),
        Column::new("STATUS"),
        Column::new("MODE"),
        Column::new("SEGMENT").number(),
        Column::new("ARMS"),
        // Fixed, so the stamp is never cut: flex columns give their width
        // to the others instead.
        Column::new("UPDATED").fixed(),
    ])
    .empty_message("no experiments");
    for experiment in value["experiments"].as_array().into_iter().flatten() {
        table.add_row(vec![
            text(&experiment["id"]),
            text(&experiment["name"]),
            text(&experiment["status"]),
            text(&experiment["mode"]),
            text(&experiment["segment"]),
            arm_summary(&experiment["arms"]),
            // As recorded when not a timestamp, as `text` would show it.
            experiment["updated_at"]
                .as_str()
                .map_or_else(|| text(&experiment["updated_at"]), short_utc_str),
        ]);
    }
    table
}

/// `name:weight` per active arm, the control marked `*`.
fn arm_summary(arms: &Value) -> String {
    arms.as_array()
        .into_iter()
        .flatten()
        .filter(|arm| arm["retired_segment"].is_null())
        .map(|arm| {
            let marker = if arm["control"] == Value::Bool(true) {
                "*"
            } else {
                ""
            };
            format!("{}{marker}:{}", text(&arm["name"]), text(&arm["weight"]))
        })
        .collect::<Vec<_>>()
        .join(" ")
}
