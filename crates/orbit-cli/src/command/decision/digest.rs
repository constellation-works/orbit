use orbit_core::app::task::Outcome;
use serde_json::Value;

use super::list::list_blocks;
use super::support::text;
use crate::command::{CommandOut, Payload};
use crate::output::common::payload::Block;
use crate::output::common::table::{Column, Table};

pub(super) fn render(outcome: Outcome) -> CommandOut {
    let value = outcome.into_answer()?;
    let rendered = digest_blocks(&value);
    Ok(Payload::blocks(value, rendered).into())
}

fn digest_blocks(value: &Value) -> Vec<Block> {
    let raised = value["raised"].as_array().map_or(0, Vec::len);
    let expiring = value["expiring"].as_array().map_or(0, Vec::len);
    let mut blocks = vec![Block::text(format!(
        "Digest: {raised} request(s) raised, {expiring} open request(s) expiring within 24 hours."
    ))];
    blocks.extend(list_blocks(value));
    blocks.extend(notice_blocks(value));
    blocks
}

/// The standing-notice section: one row per notice the digest carries, and
/// nothing when the channel's notice selection is empty or disabled.
fn notice_blocks(value: &Value) -> Vec<Block> {
    let Some(notices) = value["notices"].as_array().filter(|rows| !rows.is_empty()) else {
        return Vec::new();
    };
    let mut table = Table::new(vec![
        Column::new("NOTICE").fixed(),
        Column::new("TASK").fixed(),
        Column::new("AGE").fixed(),
        Column::new("TITLE"),
    ])
    .keep_all_columns();
    for notice in notices {
        table.add_row(vec![
            text(&notice["id"]),
            text(&notice["linked_task"]["id"]),
            notice["age_seconds"]
                .as_u64()
                .map(format_age)
                .unwrap_or_default(),
            text(&notice["title"]),
        ]);
    }
    vec![
        Block::text(format!("Standing notices ({}):", notices.len())),
        Block::table(table),
    ]
}

/// Whole seconds as the two largest nonzero units: `2d 3h`, `1h 5m`, `42s`.
fn format_age(seconds: u64) -> String {
    let (days, hours, minutes) = (
        seconds / 86_400,
        seconds % 86_400 / 3600,
        seconds % 3600 / 60,
    );
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{seconds}s"),
        (0, 0, _) => format!("{minutes}m"),
        (0, _, _) => format!("{hours}h {minutes}m"),
        _ => format!("{days}d {hours}h"),
    }
}
