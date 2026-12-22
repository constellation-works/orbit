use serde_json::Value;

use super::support::{joined, text};
use crate::output::common::payload::Block;
use crate::output::common::table::{Column, Table};

pub(super) fn block(value: &Value) -> Block {
    Block::table(list_table(value))
}

/// The `ndjson` records: every mandate, then each seat no mandate record
/// covers. A failed seat stays even when attached, because only the seat
/// record carries why it failed.
pub(super) fn records(value: &Value) -> Vec<Value> {
    let mandates = value["mandates"].as_array().map_or(&[][..], Vec::as_slice);
    let seats = value["seats"].as_array().into_iter().flatten();
    let uncovered = seats.filter(|seat| {
        seat["status"] == "fill_failed"
            || seat["task_id"].is_null()
            || mandates
                .iter()
                .all(|mandate| mandate["task_id"] != seat["task_id"])
    });
    mandates.iter().chain(uncovered).cloned().collect()
}

/// TASK, SEAT and STATE are identifiers and statuses, so a narrow terminal drops GOAL and the
/// other prose columns before it cuts the seat or its `fill failed` flag.
fn list_table(value: &Value) -> Table {
    let mut table = Table::new(vec![
        Column::new("TASK").fixed(),
        Column::new("SEAT").fixed(),
        Column::new("STATE").fixed(),
        Column::new("RIGHTS"),
        Column::new("WORKSPACES"),
        Column::new("REQUESTS"),
        Column::new("GOAL"),
    ])
    .empty_message("no resident mandates");
    for row in list_rows(value) {
        table.add_row(row);
    }
    table
}

/// One row per mandate, then one per seat the mandate rows do not already show. A seat whose
/// attached opening failed folds into its mandate's row, so the seat, the mandate and the
/// failure read together even while the mandate itself is not stalled.
pub(super) fn list_rows(value: &Value) -> Vec<Vec<String>> {
    let seats: &[Value] = value["seats"].as_array().map_or(&[], Vec::as_slice);
    let mandate_task_ids: Vec<&Value> = value["mandates"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| &row["task_id"])
        .collect();
    let shown_by_mandate =
        |task_id: &Value| !task_id.is_null() && mandate_task_ids.contains(&task_id);
    let attached_failure = |task_id: &Value| {
        seats.iter().position(|seat| {
            seat["status"] == "fill_failed" && !task_id.is_null() && seat["task_id"] == *task_id
        })
    };
    let mut rows = Vec::new();
    let mut folded = Vec::new();
    for row in value["mandates"].as_array().into_iter().flatten() {
        let failure = attached_failure(&row["task_id"]).map(|index| (index, &seats[index]));
        let mut flags = Vec::new();
        if failure.is_some() {
            flags.push("fill failed");
        }
        if row["stalled"] == true {
            flags.push("stalled");
        }
        let state = if flags.is_empty() {
            text(&row["state"])
        } else {
            format!("{} ({})", text(&row["state"]), flags.join(", "))
        };
        let goal = match failure.map(|(_, seat)| text(&seat["reason"])) {
            Some(reason) if !reason.is_empty() => format!("{} — {reason}", text(&row["goal"])),
            _ => text(&row["goal"]),
        };
        if let Some((index, _)) = failure {
            folded.push(index);
        }
        rows.push(vec![
            text(&row["task_id"]),
            text(&row["seat"]),
            state,
            joined(&row["rights"]),
            joined(&row["workspaces"]),
            text(&row["open_requests"]),
            goal,
        ]);
    }
    for (index, seat) in seats.iter().enumerate() {
        let attached = !seat["task_id"].is_null();
        if folded.contains(&index) || shown_by_mandate(&seat["task_id"]) {
            continue;
        }
        let state_label = match seat["status"].as_str() {
            Some("between_shifts") => "between shifts".to_string(),
            Some("fill_failed") if attached => "fill failed".to_string(),
            Some("fill_failed") => "fill failed (stalled)".to_string(),
            Some(other) => other.to_string(),
            None => "-".to_string(),
        };
        rows.push(vec![
            if attached {
                text(&seat["task_id"])
            } else {
                "-".to_string()
            },
            text(&seat["seat"]),
            state_label,
            "-".to_string(),
            text(&seat["seat"]),
            "0".to_string(),
            text(&seat["reason"]),
        ]);
    }
    rows
}
